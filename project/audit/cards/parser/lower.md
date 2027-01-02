# 审计卡：pkg/parser/sqlparser_bridge/lower.rs

- **包/层级**：T1 · `sealdb-parser`
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读 + E2 扫描，Phase 2 / Wave 4）
- **抽样依据**：Wave 4 队列；25,778 行；**126 处 `__sealdb` 合成符号**；`SEALDB_DBG_STMT`
- **关联账本**：AU-004, AU-025

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/parser/parser.y`（goyacc 生成的完整 TiDB/MySQL 文法）+ `pkg/parser/ast/*.go` | `pkg/parser/sqlparser_bridge/lower.rs`（25,778 行，`sqlparser-rs` 方言 → 自建 `ast::*` 的降级桥） |
| 关键函数 | yacc 文法规则直接构建 AST；`parser.Parse` | `parse_sql`（:814）→ **88 个生产 `fn rewrite_*`（另 1 个测试函数；含少量非字符串辅助）与约 75 处流水线调用** → `sqlparser::parse_sql` → `lower_statement`（:2076）→ 从线程局部取回被剥离信息补齐 AST |
| 语法覆盖 | 完整 MySQL 8 / TiDB 扩展语法 | 依赖 sqlparser-rs 支持面，缺失处通过**字符串改写/占位语句/哨兵标记**补齐 |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| 解析架构 | 单一 LR 文法，语法规则与 AST 构造一体化 | 前置文本改写流水线（88 个生产函数）+ 第三方 parser + lowering + 后补丁 | **S2**（解析器桥接替代，非等价移植）/ D3 | 架构级替换；文本改写绕过文法，正确性依赖手写扫描器 |
| 文本改写规模 | — | `parse_sql` 流水线约 75 处改写调用（:849-960+）：`rewrite_begin_pessimistic`、`rewrite_numeric_prefixed_identifiers`、`quote_definer_accounts`、`rewrite_set_assign_operator`、`rewrite_tidb_clustered_comment`、`rewrite_mysql_version_comments`、`rewrite_integer_type_aliases`、`rewrite_national_types`（:2640）、`rewrite_zerofill`、`rewrite_binary_column_attribute`、`rewrite_real_type_precision`、`rewrite_mysql_bit_literals`、`rewrite_charset_function`、`rewrite_char_using_charset`、`rewrite_mod_operator`、`rewrite_interval_function`、`rewrite_qualified_column_names`、`rewrite_enum_set_double_quotes`、`rewrite_comment_double_quotes`、`rewrite_alter_table_comment`、`rewrite_hypo_ddl`、`rewrite_mysql_cast_charset`、`rewrite_alter_index_visibility`、`rewrite_alter_constraint`、`rewrite_alter_drop_key`、`rewrite_auto_random_option`、`rewrite_primary_key_nonclustered`、`strip_tidb_create_table_options`、`rewrite_insert_partition_columns`、`rewrite_foreign_key_expression_columns`、`rewrite_mysql_bang`、`rewrite_next_value_for`、`rewrite_extract_composite_units`、`rewrite_weight_string_padding`、`rewrite_mysql_paren_from`、`rewrite_dml_ignore` 等 | **S2 / D11** | 每个函数是独立的引号/注释感知扫描器；多处重复实现同类词法扫描（如 `rewrite_national_types`、`rewrite_integer_type_aliases` 各自维护 quote 状态机） |
| 语法缺口补齐 | 文法原生支持 | 把 sqlparser 不支持的语句改写为 `SET NAMES __sealdb_role__`/`__sealdb_user__`/`__sealdb_binding__`/`__sealdb_misc__`/`__sealdb_seq__`/`__sealdb_load__` 占位，随后 `is_placeholder`（:2068）替换回真实 `Statement`（:1254-1288）；`SHOW GRANT` 等 16 个显式 `SHOW_*_SCHEMA` 标记 schema（`__sealdb_*__`，:2613-2629；含 grant/其他标记共 20+，:2608-2630）；`ADMIN` 降为 `DO 0` + `PENDING_ADMIN_OP` | **S2/S3 边界** | 占位语句/伪 schema 充当“解析协议”，依赖规范化后的 AST 形状；`SHOW` 各种形式经伪 schema 识别 |
| 跨阶段隐式状态 | parser 返回值即全部语法信息 | **历史：2 个 `thread_local!` 块共 16 个静态状态**（:43-105 共 14 个 + :265 的 2 个 `ORACLE_*`；其中 12 个 `PENDING_*`）：`ALLOW_ARRAY_CAST`、`PENDING_SHARD_ROW_ID_BITS`、`PENDING_PRE_SPLIT_REGIONS`、`PENDING_AUTO_ID_CACHE`、`PENDING_AUTO_RANDOM_BASE`、`PENDING_SHOW_OPEN_TABLES`、`PENDING_PARTIAL_INDEX_PREDICATES`、`PENDING_GROUP_BY_ORDER`、`PENDING_ADMIN_RELOAD`、`PENDING_ADMIN_OP`、`PENDING_CREATE_CHECKS`、`PENDING_DROP_GLOBAL_TEMP`、`PROJECTION_TEXT_SOURCE`、`PENDING_SHOW_NEXT_ROW_ID`；DDL/session 通过 `take_pending_*` 取回。**2026-12-31 起已收敛为显式 `ParseContext`（15 个活跃字段，删除无消费者的 `PENDING_CREATE_CHECKS`；见 §7 / ADR-0018）** | **S2 / D2,D7（已缓解）** | 解析产出的语义原寄存于线程局部，调用方必须按序消费；并发/嵌套解析或异常路径若未清理将串味。现由调用方显式持有上下文并经改写/降级调用链传递，`parse_sql` 兼容入口创建一次性上下文 |
| 合成函数 | 内置函数表固定 | `__sealdb_bang`（:7346）、`__sealdb_charset`（:7348）、`__sealdb_cast_charset`（:7350）、`__sealdb_char_using`（:7353）、`__sealdb_interval_fn`（:2805）、`__sealdb_interval`（:23223）、`__sealdb_interval_composite`（:22856/:24122）；原 `__sealdb_default_expr__` 哨兵已删除（ADR-0021），列默认值改由 `ColumnDefault { text, is_expr }` 表达 | S2 / D1 | 属 AU-004/AU-008 合成符号族；改写后解析再靠下游识别 |
| 错误位置还原 | 文法给出精确位置 | `parser_error_offset`（:444）、`parser_error_found_token`（:494）等基于**改写后文本**反推原始文本偏移；多处提前在原始文本上校验（`reject_describe_column_syntax`、`reject_overflow_limit_offset`、`validate_create_table_clustered_suffix`、`reject_dot_numeric_alias_trailing`、`validate_temporal_precision_calls`） | S2 / D9 | 文本被多次改写后，错误列号/提示需专门还原逻辑，脆弱 |
| 投影名重算 | TiDB `Field.Text()` 来自原始投影文本 | `capture_select_projections(&name_sql)`（:829 注释）与 `PROJECTION_TEXT_SOURCE` 保存原始 SQL 文本，lowering 后 `attach_projection_texts`（:1290+）回填 `SelectField::orig_text` | S2 / D1 | 与 AST 字段耦合（见 AST 卡） |
| 调试开关 | — | `SEALDB_DBG_STMT`（:2598）在 unsupported 错误中附带 Debug 文本 | S1 / D11 | P3 |

### 2.1 关键信号核实（E1）

- `parse_sql`（:814-960+）线性串联改写函数；`rewrite_*` 共 89 个定义（88 生产 + 1 测试）。
- 2 个 `thread_local!` 块共 16 个静态状态（14 个定义于 :43-105 + 2 个 `ORACLE_*` 于 :265），取用函数 `take_pending_create_checks`（:117）、`take_admin_*`、`take_group_by_order_seen`、`take_partial_index_predicate` 等。
- `SHOW_*_SCHEMA` 常量 16 个显式定义（:2613-2629，命名 `__sealdb_*__`；含 grant/其他标记共 20+）。
- `is_placeholder`（:2068-2074）：匹配 `SET NAMES <marker>`。
- 文件内原 126 处 `__sealdb` 提及：含 16 个显式 `SHOW_*_SCHEMA` 伪 schema 常量（`__sealdb_*__`）、多个 DDL/索引标记常量（`CLUSTERED_MARKER`、`NONCLUSTERED_MARKER`、`AUTO_RANDOM_MARKER_PREFIX`、`ALTER_INDEX_MARKER`、`ALTER_CHECK_MARKER`、`ADD_COLUMN_IF_NOT_EXISTS_MARKER`、`DESC_COL_MARKER`、`GLOBAL_INDEX_MARKER`、`INVISIBLE_INDEX_MARKER`、`HYPO_INDEX_MARKER`、`LOCK_OF_MARKER`、`RENAME_INDEX_MARKER`、`BINARY_ATTR_COMMENT_MARKER`、`ZEROFILL_COMMENT_MARKER` 等）与 7 个合成函数名。

## 3. 性能设计评述（非语言本身）

- **解析 O(文本长度 × 改写次数)**：每条 SQL 在真正解析前被约 75 处改写器各遍历一遍（多数先 `to_ascii_lowercase()` 再全文扫），即使简单 `SELECT 1` 也串行扫描全文本数遍——常数因子显著高于单次 yacc 解析。
- **内存**：每步改写生成新的 `String`（`rewrite_*` 返回 `String`），短生命周期分配压力大；`PROJECTION_TEXT_SOURCE` 复制整条 SQL。
- **实测建议**：Phase 4 对比 `SELECT 1` / 典型点查的解析延迟与 TiDB parser 基准；统计空载解析吞吐。
- **可预测性**：文本改写与注释/引号边界处理需自证正确，性能不是主要矛盾，正确性与维护成本更高。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| 解析器桥接采用 88 个生产 `rewrite_*`（含辅助）+ 第三方 parser + lowering，而非 TiDB 文法移植 | `lower.rs:814-960+`、89 个 `fn rewrite_*`（含 1 测试） | S2 / D3 | P1 | E1（AU-025） |
| 16 个显式 `SHOW_*_SCHEMA` 伪 schema 常量（`__sealdb_*__`）等标记与 6 个 `SET NAMES __sealdb_*__` 占位语句作为解析协议 | `lower.rs:1254-1288,2068-2074,2608-2630` | S2 / D1,D8 | P1 | E1（AU-025） |
| 2 块 16 个 `thread_local!` 静态状态（12 个 `PENDING_*`）携带被剥离语法信息，下游按序 `take_pending_*` 取回 | `lower.rs:43-105,117-232` | S2 / D2,D7 | P1 | E1 |
| 合成函数 `__sealdb_bang/charset/cast_charset/char_using/interval*` 改写后交由表达式层识别 | `lower.rs:2805,7346-7353,22856,23223,24122` | S2 / D1 | P2 | E1 |
| 错误位置基于改写文本反推 + 多处原始文本前置校验 | `lower.rs:444-520,829-846` | S2 / D9 | P2 | E1 |
| 每条 SQL 预处理多次全文扫描/分配（性能常数因子） | `lower.rs:849-960+` | S2 / D5 | P2 | E1 |
| `SEALDB_DBG_STMT` 调试分支 | `lower.rs:2598` | S1 / D11 | P3 | E1 |

## 5. 结论

- **模块结论**：`simplified`（架构级替换 + 文本改写桥接）
- **置信度**：高（架构与机制 E1 确认；25,778 行中逐改写器语义未全量逐行核）
- **未覆盖分支 / 下一步**：
  1. 抽取代表性 TiDB 语法（`/*!50100 */` 版本注释、`NEXT VALUE FOR`、`INTERVAL` 复合单位、CTE 物化提示、窗口函数等）验证改写器边界。
  2. 检测文本改写是否可能在字符串/注释上下文误触发（如 `rewrite_*` 引号状态机遗漏反引号/双引号转义）。
  3. Phase 4：解析吞吐与错误位置精确度基准。

## 6. 修复记录（2026-12-30，AU-007 / AU-008 / AU-025 部分）

- 已删除 `SEALDB_DBG_STMT` 调试分支（unsupported 错误不再附带环境变量控制的 Debug 文本）。
- **AU-008（已修复）**：新增 `pkg/parser/ast/internal.rs` 合成函数注册表（`REWRITER_FUNCTIONS`/`LOWERING_FUNCTIONS`/`FOLD_BARRIERS` 与查询辅助）；`lower.rs` 的 `parse_sql`/`parse_expr` 前置 `reject_internal_function_calls` 并在 `lower_function` 双重拦截，用户直接调用任意内部合成函数（含反引号/双引号/库限定/内联注释/空白变体）返回 TiDB 兼容 1305 `ER_UNKNOWN_FUNCTION`；`FuncCallExpr::restore` 补齐 `TRIM(... FROM ...)`、`LIKE ... ESCAPE`、`CHAR(... USING ...)`、`INTERVAL`、`@v`、`@v := expr` 还原，不再泄漏合成名；原 7 个合成函数名常量全部迁入注册表并由 lowering/rewriter 经 `internal::*` 引用。
- AU-025 的解析器桥接架构改造（88 个 `rewrite_*`、伪 schema 协议、`parser.rs` 会话模式 thread_local）仍 open；`lower.rs` 的 `thread_local` 状态见 §7。

## 7. 修复记录（2026-12-31，AU-025 部分：显式 `ParseContext`）

- `pkg/parser/sqlparser_bridge/lower.rs`：删除原 2 块 `thread_local!` 静态状态，新增 `ParseContext` 显式承载 15 个活跃槽位（`allow_array_cast`、`shard_row_id_bits`、`pre_split_regions`、`auto_id_cache`、`auto_random_base`、`show_open_tables`、`partial_index_predicates`、`group_by_order`、`admin_reload`、`admin_op`、`drop_global_temp`、`projection_text_source`、`show_next_row_id`、`oracle_dup_derived`、`oracle_dup_counter`）；无消费者的 `PENDING_CREATE_CHECKS` 槽位及 `take_pending_create_checks()` 删除；新增 `parse_sql_with_context`。
- 改写/降级调用链显式传递 `&ParseContext`；`pkg/parser/parser.rs` 新增 `Parser::parse_sql_with_context` / `parse_one_stmt_with_context` 与 `test_parse_context_isolates_pending_state`；`pkg/session/session.rs` 在 `execute_all` 与预编译 `EXECUTE` 路径持有局部上下文，并将 `admin_op` 暂存于会话自身的 `Mutex<Option<AdminOp>>` 供 `Statement::Do`/SUPER 校验消费。
- 演进路线（阶段 2 结构化前处理/词法收敛、阶段 3 dialect/grammar 评估）见 `project/decisions/0018-parser-evolution-parse-context.md`；本修复不宣称 AU-025 全量完成（88 个 `rewrite_*`、伪 schema/占位与 `parser.rs` 会话模式 thread_local 仍 open；后者见 §9）。

## 8. 修复记录（2026-12-31，AU-004 / AU-021 部分，ADR-0021）

- 删除 `DEFAULT_EXPR_MARKER`（`__sealdb_default_expr__`）及 `DEFAULT` 子句的哨兵前缀注入：`default_value_text`/`lower_column_default`/`lower_add_column_default`/`lower_column_option_default` 直接返回 `ColumnDefault { text, is_expr }`（裸函数调用或括号表达式为 `is_expr = true`，裸 `CURRENT_TIMESTAMP` 等时间默认保持字面量）。DDL 与执行器改为消费结构字段，不再解析文本哨兵。

## 9. 修复记录（2026-12-31，AU-025 阶段 2，ADR-0022）

- **`pkg/parser/parser.rs` 线程局部清零**：删除全部 8 组 `thread_local!` 与对应 `set_*`/`with_*` 入口（`HIGH_NOT_PRECEDENCE`、`ORACLE_MODE`、`NO_ZERO_DATE`/`NO_ZERO_IN_DATE`、`ALLOW_DERIVED_WITHOUT_ALIAS`、`DERIVED_UPDATE_ALIASES`、`PRESERVE_IN_LIST`、`CLIENT_CHARSET`、`ANSI_QUOTES`）；`pkg/parser/lib.rs` 移除对应重导出。生产 `pkg/parser` 不再含解析/会话 `thread_local!`。
- **`ParseContext` 承载会话模式**：`lower.rs` 的 `ParseContext` 新增上述解析期槽位与公开 setter；`parse_sql_with_context` 按上下文解码字符集，`lower_select`/`lower_table`/`lower_typed_string`/`lower_from`/`lower_update`/`update` 逗号连接改写/一元 `IN` 折叠全部消费上下文；`UPDATE` 派生表别名写入上下文并由 `lower_update` 取走，`reset_pending` 清空。
- **会话与执行器边界**：`Session::execute_all` 按 `sql_mode`/`character_set_client` 配置 `ParseContext`；`CREATE/DROP/SET BINDING` 与 binding key 解析分别构造显式上下文（`preserve_in_list` / `allow_derived_without_alias`）；`ShowExec::render_create_table` 改读 `sealdb_expression::sql_mode_flag("ANSI_QUOTES")`（执行期 `with_sql_mode` 范围）。
- **测试与残余**：新增 `test_parse_context_carries_session_modes_without_thread_locals` 锁定上下文隔离；AU-025 仍为 partial，残余为 88 个生产 `rewrite_*`、16 个伪 schema 与 `SET NAMES` 占位协议（见 ADR-0018 阶段 2/3 路线）。

## 10. 修复记录（2027-01-01，AU-019 / AU-025 部分：`INTO OUTFILE` 标记消除）

- **问题**：`SELECT … INTO OUTFILE|DUMPFILE` 通过 `rewrite_into_outfile` 把查询包成派生表并注入别名 `__sealdb_into_outfile`，会话在重序列化 `SelectStmt::text` 中扫描该标记以检查 `FILE` 权限；标记会出现在 AST 文本/恢复输出中。
- **修复**：
  - `pkg/parser/ast/dml.rs`：`SelectStmt` 新增 `into_outfile: bool`。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `INTO_OUTFILE_MARKER`；`rewrite_into_outfile` 改为返回 `(String, bool)`，剥离 `INTO OUTFILE|DUMPFILE '<path>'`（含尾部选项文本）并报告是否命中；`parse_sql` 将标志落到顶层 `Statement::Select` 或 `Statement::SetOpr.first` 的首臂。
  - `pkg/parser/lib.rs`：移除 `INTO_OUTFILE_MARKER` 重导出。
  - `pkg/session/session.rs`：`check_privilege` 改读结构化 `into_outfile` 标志统一检查全局 `FILE`（含 SET 操作）；新增 `check_statement_view_privileges`/`check_select_cluster_privileges`，为 `Statement::SetOpr` 所有分支补齐表级/列级/视图级与 `CLUSTER_*` CONFIG/PROCESS 鉴权。
  - 新增 parser 单测 `into_outfile_is_structured_not_marker_alias` 与会话单测 `test_setopr_and_into_outfile_privileges`，覆盖 OUTFILE/DUMPFILE、UNION 首臂、引号误触发与旧标记字符串普通语义。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`、会话态线程局部广播与 34k 行单体仍 open。

## 11. 修复记录（2027-01-01，AU-019 / AU-025 部分：`ZEROFILL`/`BINARY` 列属性标记消除）

- **问题**：MySQL `ZEROFILL` 与 `BINARY` 列属性不在 sqlparser 列文法内，桥接改写为其注入 `COMMENT '__sealdb_zerofill__'` / `COMMENT '__sealdb_binary_attr__'` 标记注释；这两个常量导出给 DDL，`pkg/ddl/create_table.rs` 通过比较 `col.comment` 恢复属性，标记会残留在 AST 注释与 `ALTER TABLE ADD COLUMN` 存储的列注释中。
- **修复**：
  - `pkg/parser/ast/ddl.rs`：`ColumnDef` 与 `AlterTableSpec::{ChangeColumn,ModifyColumn}` 新增 `zerofill: bool` / `binary_attr: bool` 结构化字段，`restore()` 输出 ` BINARY` / ` ZEROFILL`。
  - `pkg/parser/sqlparser_bridge/lower.rs`：`ZEROFILL_COMMENT_MARKER` / `BINARY_ATTR_COMMENT_MARKER` 改为私有；新增 `is_column_marker_comment` 并在 `lower_column_comment`/`lower_column_option_comment` 过滤全部标记注释；新增 `lower_column_*_{zerofill,binary_attr}` 从注释选项解析标志，填充 `CREATE TABLE`、`ALTER TABLE ADD/MODIFY/CHANGE COLUMN` 四处降级结果；`rewrite_binary_column_attribute` 扩展到 `ALTER TABLE` 列定义（此前仅 `CREATE TABLE`）。
  - `pkg/ddl/create_table.rs` / `pkg/ddl/alter.rs`：列构建改为消费 `zerofill` / `binary_attr` 字段（`ZEROFILL` 置 unsigned + zerofill flag，`BINARY` 按 charset `_bin` 覆盖排序规则），不再检查或写入标记注释；`ADD COLUMN` 补齐此前缺失的两种属性处理，`MODIFY`/`CHANGE` 同步支持。
  - 新增 parser 单测 `column_attribute_flags::zerofill_and_binary_attributes_are_structured` 与会话单测 `test_zerofill_and_binary_attributes`，覆盖 CREATE/ADD/MODIFY/CHANGE、restore 无标记泄漏、元数据无标记注释。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`、会话态线程局部广播与 34k 行单体仍 open。

## 12. 修复记录（2027-01-01，AU-019 / AU-025 部分：`AS OF TIMESTAMP` 别名标记消除）

- **问题**：`FROM t AS OF TIMESTAMP <expr>` 不在 sqlparser MySQL 文法内，桥接把子句改写成反引号别名 `` `__sealdb_asof:<expr>` ``，lowering 再按前缀还原为 `TableName::as_of_ts`；标记别名会残留在 `SelectStmt::text` 等序列化文本中，且用户同名别名可能误触发。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：`TiDBDialect` 包装 `MySqlDialect` 并委派所有覆盖方法，仅开启 `supports_table_versioning()`；覆盖 `dialect()` 返回 `MySqlDialect` 的 `TypeId` 以保持 sqlparser 内部 `dialect_of!` 走 MySQL 路径。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `AS_OF_ALIAS_PREFIX`（`__sealdb_asof:`）；`rewrite_as_of_timestamp` 将 `AS OF TIMESTAMP <expr>` 改写为 sqlparser 原生 `TIMESTAMP AS OF <expr>` 并记录 `ParseContext.pending_as_of_count`；新增 `take_table_version_as_of`，`table_factor`/`table_factor_item` 从 `TableVersion::TimestampAsOf` 结构化写入 `TableName::as_of_ts`，仅放行改写产生的子句，用户直写 `TIMESTAMP AS OF` 或其他 version 子句返回 1064。
  - 新增 parser 单测 `stale_read_as_of::as_of_timestamp_lowers_to_table_name_field` 与 `user_written_table_version_clause_is_rejected`，覆盖变量表达式、`NOW(6) - INTERVAL`、无标记文本与直写版本子句拒绝。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`、会话态线程局部广播与 34k 行单体仍 open。

## 13. 修复记录（2027-01-01，AU-019 / AU-025 部分：`AUTO_RANDOM` / `ZEROFILL` / `BINARY` 列属性结构化解析）

- **问题**：`AUTO_RANDOM[(shard[, range])]`、`ZEROFILL` 与 `BINARY` 列属性不在 sqlparser MySQL 列文法内，桥接分别用 `COMMENT '__sealdb_auto_random_*__'`、`COMMENT '__sealdb_zerofill__'`、`COMMENT '__sealdb_binary_attr__'` 标记注释并依赖三个文本改写器注入；标记与用户 `COMMENT` 共用选项通道，需要额外过滤且文本改写多一次全文扫描。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：`TiDBDialect` 新增 `parse_column_option`，在 MySQL 选项前识别 `ZEROFILL`、`BINARY` 与 `AUTO_RANDOM[(shard_bits[, range_bits])]`，解析为 `ColumnOption::DialectSpecific` token（AUTO_RANDOM 保留数字 token 供 lowering 校验）。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `AUTO_RANDOM_MARKER_PREFIX`、`ZEROFILL_COMMENT_MARKER`、`BINARY_ATTR_COMMENT_MARKER` 常量及 `rewrite_auto_random_option` / `rewrite_zerofill` / `rewrite_binary_column_attribute` 三个改写器（同步移除 `parse_sql` 流水线调用与不再使用的 `find_keyword`）；`lower_*_{auto_random,auto_random_range,zerofill,binary_attr}` 改从结构化 `DialectSpecific` tokens 解码，`is_column_marker_comment` 仅保留 `CLUSTERED`/`NONCLUSTERED`/`GLOBAL_INDEX` 标记；`ALTER TABLE MODIFY/CHANGE COLUMN` 的选项校验接受受支持的 dialect 属性并拒绝其他 `DialectSpecific` 选项。
  - 新增 parser 单测 `auto_random_is_structured_and_keeps_column_comment`，覆盖裸 `AUTO_RANDOM`（默认 5 bit）、`AUTO_RANDOM(3)`、`AUTO_RANDOM(4, 64)`、`/*T![auto_rand] AUTO_RANDOM(2) */`、显式 `COMMENT` 保留、restore 无 `__sealdb` 标记，以及 `ALTER TABLE MODIFY/CHANGE COLUMN` 的结构化降级。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`、会话态线程局部广播与 34k 行单体仍 open。

## 14. 修复记录（2027-01-01，AU-025 部分：`MOD` 中缀运算符结构化解析）

- **问题**：MySQL/TiDB 的 `expr MOD expr` 中缀运算符不在 sqlparser MySQL 文法内，桥接通过 `rewrite_mod_operator` 做全文逐字符扫描把 `MOD` 改写成 `%`（还需自行维护引号状态并跳过函数形式 `MOD(a, b)`）；该扫描会把 `SELECT a AS mod` 之类别名场景误改写，且每条 SQL 多一次全文扫描与分配。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：`TiDBDialect` 覆盖 `get_next_precedence` 与 `parse_infix`，遇到未加引号的 `MOD` 时以 `Precedence::MulDivModOp`（与 `*`/`/`/`%` 同级）消费并返回 `Expr::BinaryOp { op: BinaryOperator::Modulo }`；前缀位置的 `MOD(a, b)` 仍走普通函数调用，`DIV` 等 MySQL 既有中缀行为保持委派 `MySqlDialect`。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_mod_operator` 全文改写器及 `parse_sql` 流水线调用；中缀 `MOD` 直接由 sqlparser 解析成既有的 `BinaryOperator::Modulo` → `Op::Mod`，无需额外 lowering 分支。
  - 新增 parser 单测 `mod_operator_parse`，覆盖 `13 MOD 12`、小写/小数 `2.4 mod 1.30`、函数形式 `MOD(13, 12)`、`1 + 3 MOD 2` 优先级（低优先级加法左操作数下 `MOD` 先算）、`-13 MOD 2` 一元负号绑定、`CAST(1 AS UNSIGNED) MOD (5)` 括号右操作数。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`、会话态线程局部广播与 34k 行单体仍 open。

## 15. 修复记录（2027-01-01，AU-025 部分：`!` 一元运算符结构化解析）

- **问题**：MySQL/TiDB 一元 `!`（TiDB `opcode.Not2`）不在 sqlparser MySQL 前缀文法内，桥接通过 `rewrite_mysql_bang` 全文逐字符扫描把 `!(...)` 改写成合成函数 `__sealdb_bang(...)`、把裸 `! expr` 改写成 `NOT`；前者残留合成函数协议，后者还使 `!` 的优先级降为 `NOT` 级别（`!1 * 2` / `!1 + 2` 与 TiDB `%prec neg` 不一致），且每条 SQL 多一次全文扫描与分配。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：`TiDBDialect` 覆盖 `parse_prefix`，遇到 `Token::ExclamationMark` 时消费 token，并以 `prec_value(Precedence::MulDivModOp)`（与 sqlparser 一元 `-` 相同的 `neg` 绑定强度）解析操作数，返回 `Expr::UnaryOp { op: UnaryOperator::BangNot }`；`!=` 仍由 tokenizer 识别为 `Token::Neq`，字符串/注释/MySQL 版本注释中的 `!` 由词法器自然区分。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_mysql_bang` 全文扫描改写器及 `parse_sql` 流水线调用；`lower_unary_op` 将 `UnaryOperator::BangNot` 映射为 `Op::Not2`；删除 `__sealdb_bang` 的 lowering 合成函数分支。
  - `pkg/parser/ast/internal.rs`：删除 `BANG` 常量与 `REWRITER_FUNCTIONS` 中的 `__sealdb_bang` 注册。
  - 新增/扩展 `bang_not2_tests`，覆盖 `!(1 + 2)` restore、`!1`/`!0`/`!null`/`!dayname(...)`、`!1 * 2` 与 `!1 + 2`（算术在 `!` 外层）、`!(1 = 2)` 括号复合子表达式及 `!=` 保持 `Op::Ne`；内部函数命名空间测试改用仍在使用的 `__sealdb_cast_charset`。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`、会话态线程局部广播与 34k 行单体仍 open。

## 16. 修复记录（2027-01-01，AU-025 部分：`CHARSET()` / `INTERVAL()` / `CHAR(… USING …)` 结构化解析）

- **问题**：`CHARSET(expr)`、`INTERVAL(N, …)` 与 `CHAR(expr … USING charset)` 三个函数调用在 sqlparser MySQL 文法中分别是保留字/缺失 `USING` 子句，桥接通过 `rewrite_charset_function`、`rewrite_interval_function`、`rewrite_char_using_charset` 三个全文字符扫描改写器分别替换为合成函数 `__sealdb_charset`、`__sealdb_interval_fn` 与 `__sealdb_char_using`；`CHAR(... USING ...)` 把 charset 混入参数列表并依赖标记协议，`INTERVAL (` 的粗粒度改写还会误伤 `INTERVAL (expr) DAY` 区间字面量（被改写成函数调用别名）。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：`TiDBDialect::parse_prefix` 新增结构化前缀解析——`CHARSET(` 直接调用 `Parser::parse_function` 生成名为 `charset` 的普通函数；`INTERVAL(` 在匹配右括号后不是时间单位关键字时解析为 `interval` 函数，否则回落给 sqlparser 的区间字面量解析（`INTERVAL (1 + 2) DAY` 保持区间语义）；`CHAR(` 在顶层括号内含 `USING` 时直接解析参数列表、`USING` 与字符集名，构造内部 `__char_using` 函数调用节点并以尾随字符串携带字符集。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_charset_function`、`rewrite_char_using_charset`、`rewrite_interval_function` 与 `split_char_using` 及 `parse_sql` 流水线调用；移除 `CHARSET_FN`/`INTERVAL_FN` 的 lowering 名称映射；`CHAR_USING` 分支直接消费解析器构造的内部调用（并在通用内部函数拒绝检查中放行该节点，用户直写仍由解析前扫描以 1305 拒绝）；RANGE 分区 `INTERVAL (…)` 提取不再接受已删除的 `__sealdb_interval_fn` 标记。
  - `pkg/parser/ast/internal.rs`：删除 `CHARSET_FN`、`INTERVAL_FN`、`CHAR_USING_MARKER` 常量及 `REWRITER_FUNCTIONS` 注册（`INTERVAL_COMPOSITE` 已在第 17 节、`CAST_CHARSET` 已在第 18 节删除，`REWRITER_FUNCTIONS` 现为空）。
  - 新增 parser 单测 `charset_interval_and_char_using_parse_structurally`，覆盖 `CHARSET('a')`、`INTERVAL(3, 1, 2)`、`INTERVAL (1 + 2) DAY` 区间字面量、`CHAR(77, 78 USING UTF8MB4)` 参数/字符集/restore 无内部标记泄漏、未知字符集报错；内部函数命名空间拒绝用例改用 `__sealdb_cast_charset`。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`、会话态线程局部广播与 34k 行单体仍 open。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`、会话态线程局部广播与 34k 行单体仍 open。

## 17. 修复记录（2027-01-01，AU-025 部分：复合 `INTERVAL` 单位与 `EXTRACT` 结构化解析）

- **问题**：MySQL 复合时间单位（`SECOND_MICROSECOND`、`DAY_SECOND`、`MINUTE_SECOND` 等 11 种）不在 sqlparser 的 `DateTimeField`/区间文法中；桥接通过 `rewrite_mysql_interval_minute_second`（把 `INTERVAL <value> <unit>` 改写成 `INTERVAL __sealdb_interval_composite(<value>, '<unit>') MICROSECOND`）与 `rewrite_extract_composite_units`（把 `EXTRACT(<unit> FROM <expr>)` 改写成 `extract('<unit>', <expr>)`）两个全文字符扫描改写器绕过，并在 `lower_interval_parts`、RANGE 窗口帧与标记函数族中保留 `__sealdb_interval_composite` 合成函数及已无写入方的 `SEALDB_MS:` 前缀恢复分支。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：`TiDBDialect::parse_prefix` 直接结构化解析——`INTERVAL` 后非 `(` 时向前扫描值表达式（跳过括号嵌套、字符串 token、在单字段单位/逗号/分号/右括号处终止）遇到复合单位即消费并构造 `Expr::Interval { leading_field: Some(DateTimeField::Custom(Ident(<UNIT>))) }`；`EXTRACT(` 后首个 token 为复合单位时直接解析 `FROM <expr>` 并构造 `Expr::Extract { field: DateTimeField::Custom(...), syntax: From }`；标准 `INTERVAL 1 DAY`、`INTERVAL (1 + 2) DAY` 与 `INTERVAL(N, …)` 仍走原有路径。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_mysql_interval_minute_second`、`rewrite_extract_composite_units`、`composite_extract_unit`、`find_composite_interval_unit`、`COMPOSITE_INTERVAL_UNITS` 与 `parse_sql` 流水线调用；`lower_interval_parts` 与窗口帧 `lower_frame_offset` 直接取 `leading_field` 字符串并统一大写（顺带修正此前窗口帧用 `Debug` 输出 `Some(...)` 拼单位的问题）；移除 `__sealdb_interval_composite` 与 `SEALDB_MS:` 恢复分支。
  - `pkg/parser/ast/internal.rs`：删除 `INTERVAL_COMPOSITE` 常量及 `REWRITER_FUNCTIONS` 注册（`CAST_CHARSET` 在第 18 节删除，`REWRITER_FUNCTIONS` 现为空）。
  - 新增 parser 单测 `composite_interval_and_extract_parse_structurally`，覆盖 `INTERVAL 2.2 MINUTE_SECOND`、`INTERVAL -2.2 DAY_SECOND`、`EXTRACT(DAY_SECOND FROM …)`、`EXTRACT(YEAR_MONTH FROM t)` restore 无内部标记、`DATE_ADD(d, INTERVAL 1 DAY)` 与 `INTERVAL(1 + 2) DAY` 回归，以及复合单位窗口帧解析。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy -p sealdb-parser --all-targets --quiet`；`cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -t expression/time -s memory`（`PASS: memory=1`）及全量 `-s memory`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_national_types` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 18. 修复记录（2027-01-01，AU-025 部分：`CAST(… AS CHAR CHARSET cs)` 结构化解析）

- **问题**：MySQL/TiDB 的 `CAST(expr AS CHAR CHARSET cs)` / `CAST(expr AS CHAR CHARACTER SET cs)` / `CAST(expr AS CHAR(n) CHARSET cs ARRAY)` 在 sqlparser 的 CAST 文法中缺失 `CHARSET`/`CHARACTER SET` 子句；桥接通过 `rewrite_mysql_cast_charset` 全文字符扫描器（含 `split_cast_charset`）把整个 CAST 改写为合成函数 `__sealdb_cast_charset(expr, 'cs')`，lowering 再依据 `CAST_CHARSET` 标记与字符串后缀恢复 `cast.target = "char charset cs"`，并由 `parse_sql` 与 `parse_expr` 两处流水线调用；`REWRITER_FUNCTIONS` 因此仍保留唯一标记。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：`TiDBDialect::parse_prefix` 在 `CAST(` 的前置 token 扫描发现顶层 `CHARSET`/`CHARACTER` 时，以 `Parser::maybe_parse` 尝试直接解析 `CAST(expr AS CHAR[(n)] [CHARSET|CHARACTER SET] cs [ARRAY])`——校验类型为 `DataType::Char`、消费字符集名与可选 `ARRAY`，构造 `Expr::Cast { data_type: DataType::Custom(cast_charset_type(), vec![charset, "ARRAY"?]) }`；普通 CAST 因 `maybe_parse` 回退仍走 sqlparser 原生 CAST 文法。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_mysql_cast_charset`、`split_cast_charset` 及 `parse_sql`/`parse_expr` 调用；删除 `lower_function` 中 `CAST_CHARSET` 标记分支；`data_type_name` 识别 `CHAR.CHARSET` 自定义类型并生成原有 `char charset <cs> [array]` 目标串（保留 charset 大小写与 ARRAY 标记）。
  - `pkg/parser/ast/internal.rs`：删除 `CAST_CHARSET` 常量与 `REWRITER_FUNCTIONS` 条目，`REWRITER_FUNCTIONS` 现为空（无文本改写注入合成函数）；更新模块注释。
  - 扩展 `cast_charset_round_trips` 单测，断言 `CHARACTER SET`/`CHARSET` 两种写法的 `cast.target`、多值索引 `CHAR(10) CHARSET gbk ARRAY` 目标串及普通 `CAST(a AS CHAR(10))` 仍解析；内部函数命名空间拒绝用例改用仍在使用的 `__sealdb_interval`/`__sealdb_trim_both`。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -t new_character_set -s memory`（`PASS: memory=1`）及全量 `-s memory`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_national_types`、`rewrite_integer_type_aliases` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 19. 修复记录（2027-01-01，AU-025 部分：`MEMBER OF` 结构化解析）

- **问题**：`expr MEMBER OF (json)` 在 sqlparser 0.63 已有原生文法（`Expr::MemberOf`，`Like` 优先级），但桥接仍通过 `rewrite_member_of` 全文字符扫描器手工回退左操作数并改写为 `json_memberof(cast(left AS json), rhs)`；该扫描只支持数字/标识符/引号字面量/括号调用等主表达式，`a + 1 MEMBER OF (...)` 等复合左操作数无法识别，且每条 SQL 多一次全文扫描与分配。
- **修复**：
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_member_of` 及 `parse_sql` 流水线调用；`lower_expr` 新增 `Expr::MemberOf` 分支，直接降级为 `json_memberof(cast(value AS json), array)` 函数调用（目标串 `JSON` 与既有 `cast(x AS json)` 一致），EXPLAIN 与求值器继续沿用既有 `json_memberof` 路径。
  - `pkg/expression/evaluator.rs`：更新 `eval_json_memberof` 注释中“rewrite”措辞为 lowering。
  - 新增 parser 单测 `member_of_lowers_to_json_memberof` 与 `member_of_accepts_compound_operands`，覆盖字符串字面量针脚/`cast` 目标串、复合左操作数、`NOT (a MEMBER OF (b))` 谓词与 `JSON_ARRAY` 右操作数。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy -p sealdb-parser --all-targets`；`cargo test -p sealdb-parser --lib`（111 passed）；`./tests/integrationtest/run-tests.sh -t expression/json -s memory`、`-t planner/core/casetest/pushdown/push_down -s memory`；全量 `-s memory` 与 `audit_gate.py` 见提交前验证。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_national_types`、`rewrite_integer_type_aliases` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 20. 修复记录（2027-01-01，AU-025 部分：`TRIM(... FROM ...)` 省略模式结构化解析）

- **问题**：MySQL/TiDB 的 `TRIM([BOTH|LEADING|TRAILING] FROM <expr>)` 省略去除字符（默认单空格）；sqlparser 的 `parse_trim_expr` 在 `FROM` 前强制要求表达式，桥接通过 `rewrite_trim_missing_pattern` 全文字符扫描器在每个 `TRIM(` 前插入 `' '` 模式并跳过字符串/标识符，每条 SQL 多一次全文扫描与分配。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：`TiDBDialect::parse_prefix` 在 `TRIM(` 后（可选方向词之后）紧跟顶层 `FROM` 时直接解析为 `Expr::Trim { trim_where, trim_what: Some(' '), expr }`，与改写后 sqlparser 解析出的 AST 完全一致；带显式模式的 `TRIM(LEADING 'x' FROM a)` 仍走 sqlparser 原生文法。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_trim_missing_pattern` 全文扫描器及 `parse_sql` 流水线调用；新增 parser 单测 `trim_without_pattern_parses_structurally`、`trim_with_pattern_still_uses_native_grammar`、`trim_restores_user_syntax`，覆盖无方向/`LEADING`/`TRAILING`/`BOTH`、复合表达式、显式模式与 restore 无内部标记泄漏。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy -p sealdb-parser --all-targets`；`cargo test -p sealdb-parser --lib`（114 passed）；`./tests/integrationtest/run-tests.sh -t expression/builtin -s memory`、`-t executor/issues -s memory`、`-t expression/charset_and_collation -s memory`；全量 `-s memory` 与 `audit_gate.py` 见提交前验证。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_national_types`、`rewrite_integer_type_aliases` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 21. 修复记录（2027-01-01，AU-025 部分：`INDEX ... FOR JOIN|ORDER BY|GROUP BY` 原生解析）

- **问题**：`rewrite_index_hint_for` 全文扫描 `USE|FORCE|IGNORE INDEX FOR JOIN|ORDER BY|GROUP BY` 并删除 `FOR ...` 作用域，理由是旧版 sqlparser MySQL 方言不支持该文法；sqlparser 0.63 已在 `parse_table_index_hints` 原生解析 `TableIndexHintForClause`，该扫描使每条 SQL 多一次全文遍历与分配，且会误改字符串/注释中类似文本的语义。
- **修复**：
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_index_hint_for` 及其在 `parse_sql_with_context` 的调用；现有 lowering 继续忽略 `for_clause`（按表级 `USE/FORCE`、`IGNORE` 收集索引名，行为与改写后一致）。
  - 将 `clustered_suffix_tests::temp_index_hint_for` 改为 `index_hint_for_clause_parses_natively`，校验 `USE INDEX FOR JOIN`、`FORCE INDEX FOR ORDER BY`、`IGNORE INDEX FOR GROUP BY` 的索引列表/标志、`SelectStmt.text` 保留 `FOR ...` 子句，以及空列表、`KEY` 形式与 JOIN 两侧提示均可解析。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（115 passed）；`./tests/integrationtest/run-tests.sh -t executor/executor -s memory`；全量 `-s memory` 与 `audit_gate.py` 见提交前验证。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_national_types`、`rewrite_integer_type_aliases` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 22. 修复记录（2027-01-01，AU-025 部分：MySQL 二进制字面量结构化解析）

- **问题**：MySQL/TiDB 二进制字面量 `0b101` 不在 sqlparser 词法/值文法内；MySQL 方言开启 `supports_numeric_prefix` 后 tokenizer 会把它折叠成数字开头的 `Word`（按列名处理），桥接因此通过 `rewrite_mysql_bit_literals` 全文扫描把所有 `0b…`/`0B…` 改写成左补齐后的 `X'05'`，每条 SQL 多一次全文扫描与分配，且 `parse_expr` 直接调用 sqlparser 时无法使用该改写。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：`TiDBDialect::parse_prefix` 识别未加引号的 `Word` 形态 `0b[01]+`/`0B[01]+`（1–128 位），消费 token 并直接返回等值字节对齐的 `Expr::Value(Value::HexStringLiteral(hex))`（与 `X'05'` 的 `Datum::Bit` 字节语义一致）；位数/字符不合法时回退原路径；`parse_expr` 与表达式上下文（SET/INSERT 等）自动生效。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_mysql_bit_literals`、`bit_string_hex` 及 `parse_sql` 流水线调用；`ENUM`/`SET` 成员内的 `0b…` 继续由 `rewrite_enum_set_bit_members` 独立处理且字节结果等价。
  - 新增 parser 单测 `mysql_bit_literal_tests::binary_literals_parse_structurally_as_bits` 与 `binary_literal_expressions_lower_and_other_uses`，覆盖 `0b`/`0B`、1 位、字节对齐、128 位上界、`SELECT` 表达式降级、字符串内不误改、SET/INSERT 路径。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（116 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_national_types`、`rewrite_integer_type_aliases` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 23. 修复记录（2027-01-01，AU-025 部分：`BEGIN/START TRANSACTION PESSIMISTIC|OPTIMISTIC` 结构化解析）

- **问题**：`rewrite_begin_pessimistic` 全文逐字节扫描所有 `BEGIN PESSIMISTIC|OPTIMISTIC` 与 `START TRANSACTION PESSIMISTIC|OPTIMISTIC`，删除模式词并把布尔序列交给 `parse_sql` 按 `Statement::Begin` 顺序消费；扫描不跳过字符串/注释（`SELECT 'BEGIN PESSIMISTIC'` 会被改写），且标记与语句对齐依赖消费顺序，每条 SQL 还多一次全文遍历与分配。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：`TiDBDialect::parse_statement` 在 token 层拦截 `BEGIN PESSIMISTIC|OPTIMISTIC [TRANSACTION|WORK|TRAN] [modes]` 与 `START TRANSACTION PESSIMISTIC|OPTIMISTIC [modes]`，调用 `Parser::parse_transaction_modes` 构造 `Statement::StartTransaction`；PESSIMISTIC 以 `modifier = Immediate` + `has_end_keyword = true` 内部传递（简单 `BEGIN` 不会置位后者，避免与用户 `BEGIN IMMEDIATE` 冲突），OPTIMISTIC 不带标记；未匹配修饰词时回退原解析路径，字符串/注释中的文本由 tokenizer 自然区分。
  - `pkg/parser/sqlparser_bridge/lower.rs`：`lower_statement` 从 `modifier`/`has_end_keyword` 计算 `BeginStmt.pessimistic`；删除 `rewrite_begin_pessimistic`、`pessimistic_flags` 队列与 `parse_sql` 流水线调用，首条改写直接基于原始 `sql`。
  - 扩展 parser 单测 `test_parse_for_update_and_begin_pessimistic`，覆盖正反序混合语句（`BEGIN PESSIMISTIC; BEGIN`）、两种 `OPTIMISTIC` 写法、`BEGIN PESSIMISTIC WORK`、`BEGIN PESSIMISTIC READ ONLY` 与字符串字面量不被改写。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（116 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_national_types`、`rewrite_integer_type_aliases` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 24. 修复记录（2027-01-01，AU-025 部分：`SET @v := expr` 赋值运算符结构化解析）

- **问题**：MySQL `SET @v := expr` 的赋值运算符 `:=` 不在 sqlparser 的 SET 文法内（`parse_set_assignment` 只接受 `=`/`TO`）；桥接通过 `rewrite_set_assign_operator` 全文拆分语句并调用 `replace_assign_operator` 扫描每个 SET 语句的所有 `:=` 替换为 `=`，既多一次全文扫描/分配，又把右值表达式中的 `:=`（如 `SET @a = @b := 1`）一并拍平为 `=` 语义。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：`TiDBDialect::parse_statement` 在 token 层识别语句起始 `SET` 且当前语句顶层存在 `Token::Assignment` 时，直接按 MySQL 赋值文法解析单/多赋值（支持 `GLOBAL`/`SESSION`/`LOCAL` 作用域、`parse_object_name` 变量名与 `=`/`:=`/`TO` 运算符），分别构造 `Set::SingleAssignment` / `Set::MultipleAssignments`；右值仍由 `parse_expr` 解析，嵌套 `:=` 保持 `BinaryOperator::Assignment` 语义，字符串/注释中的 `:=` 不受影响。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_set_assign_operator`、`replace_assign_operator`、`statement_is_set` 及 `parse_sql` 流水线调用。
  - 新增 parser 单测 `set_assign_tests`，覆盖 `SET @a := 1`、逗号多赋值、`NOW()` 右值、嵌套 `SET @a = @b := 1`、字符串内 `:=` 不误改以及 `SELECT @v := 1` 非 SET 表达式保持赋值运算符。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（118 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -t ddl/default_as_expression|session/common|planner/core/plan_cache -s memory` 与全量 `-s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_national_types`、`rewrite_integer_type_aliases` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 25. 修复记录（2027-01-01，AU-025 部分：列选项 `CHARSET <name>` 结构化解析）

- **问题**：MySQL 列定义中的 `CHARSET <name>` 简写不在 sqlparser 列选项文法内（仅支持 `CHARACTER SET`），桥接通过 `rewrite_mysql_column_charset` 全文逐字符扫描把任意 `CHARSET`（除后跟 `=`/`(`）替换成 `CHARACTER SET`，每条 SQL 多一次全文扫描与分配，且会改写表达式/其他上下文中的同名文本。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：`TiDBDialect::parse_column_option` 识别未加引号 `CHARSET` 且下一 token 非 `=`/`(` 时，消费并调用 `parse_object_name` 构造 `ColumnOption::CharacterSet`，与 sqlparser 原生 `CHARACTER SET` 路径一致；表选项 `CHARSET`/`CHARACTER SET` 与 `CHARSET(expr)` 函数仍走各自原生路径。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_mysql_column_charset` 全文扫描改写器及 `parse_sql` 流水线调用。
  - 新增 parser 单测 `column_charset_tests`，覆盖 `CREATE TABLE` 中 `CHARSET`/`CHARACTER SET` 并列、列 `charset` 字段、`ALTER TABLE MODIFY COLUMN ... charset`、表选项 `CHARSET utf8mb4` 与 `CHARSET('a')` 函数调用。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（121 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_national_types`、`rewrite_integer_type_aliases` 等）、会话态线程局部广播与 34k 行单体仍 open。


## 26. 修复记录（2027-01-01，AU-025 部分：`NEXT VALUE FOR <sequence>` 结构化解析）

- **问题**：TiDB 的序列取值语法 `NEXT VALUE FOR <sequence>` 不在 sqlparser 表达式文法内，桥接通过 `rewrite_next_value_for` 全文逐字符扫描（含引号/注释跳过与 `sequence_ref_end`/`ident_part_end` 标识符扫描）把 `NEXT VALUE FOR seq` 改写成 `nextval(seq)`，每条含该语法的 SQL 多一次全文扫描与分配。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：`TiDBDialect::parse_prefix` 识别未加引号 `NEXT` + `VALUE` + `FOR` 前缀后，消费三个 token 并调用 `parse_object_name(false)` 解析序列名（支持 `seq`、`db.seq`、反引号），直接构造等价的 `Expr::Function`（`nextval(<arg>)`）——单段名为 `Expr::Identifier`、多段名为 `Expr::CompoundIdentifier`，与 sqlparser 解析 `nextval(seq)`/`nextval(db.seq)` 得到的 AST 完全一致；`NEXT` 作为普通列名（如 `SELECT next value FROM t`）不受影响。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_next_value_for`、`sequence_ref_end`、`ident_part_end` 全文扫描改写器及其 `parse_sql` 流水线调用。
  - 新增 parser 单测 `next_value_for_tests`，对比 `SELECT`/`INSERT`/`CREATE TABLE ... DEFAULT` 中 `NEXT VALUE FOR` 与 `nextval(...)` 的 lowering 结果一致（忽略投影 `orig_text`），并验证普通 `next` 标识符不被误改。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（123 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_national_types`、`rewrite_integer_type_aliases` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 27. 修复记录（2027-01-01，AU-025 部分：复数 `DROP TABLES` 结构化解析）

- **问题**：MySQL/TiDB 接受复数对象关键字 `DROP TABLES …`，而 sqlparser 的 `parse_drop` 只认 `TABLE`；桥接通过 `rewrite_drop_tables` 逐字符扫描把 `DROP TABLES` 替换为 `DROP TABLE`，每条 SQL 多一次全文扫描与分配。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：`TiDBDialect::parse_statement` 在语句起始 token 为 `DROP` + `TABLES` 时，直接消费两个关键字并解析 `IF EXISTS`、逗号表名、`CASCADE`/`RESTRICT`/`PURGE` 与可选 `ON`，构造 `Statement::Drop { object_type: ObjectType::Table, .. }`（与 `parse_drop` 的 `DROP TABLE` 结果一致，`CASCADE`+`RESTRICT` 并存报错）。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_drop_tables` 全文扫描改写器与 `parse_sql` 流水线调用。
  - 新增 parser 单测 `drop_tables_tests`，覆盖 `DROP TABLES IF EXISTS t1, t2` / `drop tables t` 与 `DROP TABLE` lowering 完全一致，以及多语句场景下的识别。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（124 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_national_types`、`rewrite_integer_type_aliases` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 28. 修复记录（2027-01-01，AU-025 部分：`UPDATE/DELETE IGNORE` 结构化解析）

- **问题**：MySQL/TiDB 的 `UPDATE IGNORE …` / `DELETE IGNORE …` 修饰符不在 sqlparser DML 文法内，桥接通过 `rewrite_dml_ignore` + `rewrite_one_dml_ignore` 按语句切分、取前导词并把 `IGNORE` 替换成优化器提示注释 `/*+ SEALDB_DML_IGNORE */`，每条 SQL 多一次顶层语句切分扫描与文本分配。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：`TiDBDialect::parse_statement` 在语句起始未加引号 `UPDATE`/`DELETE` 且下一 token 为未加引号 `IGNORE` 时，消费两个 token 并直接调用 `Parser::parse_update` / `Parser::parse_delete` 解析剩余语句，再把结构化 `OptimizerHint` 标记插入 `optimizer_hints` 头部（`DML_IGNORE_HINT` 定义提升为 `pub(crate)`）；lowering 仍由 `has_dml_ignore_hint` 读取为 `UpdateStmt.ignore` / `DeleteStmt.ignore`。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_dml_ignore`、`rewrite_one_dml_ignore`、`word_start_offset`、`is_sql_space` 及 `parse_sql` 流水线调用。
  - 新增 parser 单测 `dml_ignore_tests`，覆盖 `UPDATE IGNORE`、`DELETE IGNORE`、无 `IGNORE` 时标志为 false 以及多表 `DELETE IGNORE t1, t2 FROM …`。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（125 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_national_types`、`rewrite_integer_type_aliases` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 29. 修复记录（2027-01-01，AU-025 部分：MySQL 类型别名 token 级规范化）

- **问题**：TiDB/MySQL 类型别名 `INT1`…`INT4`/`SERIAL`、`UNSIGNED|SIGNED INT`、`NATIONAL CHAR`/`NATIONAL VARCHAR` 与 `REAL(M,D)` 不在 sqlparser 类型文法内；桥接用 `rewrite_integer_type_aliases`、`rewrite_unsigned_int_type`、`rewrite_national_types`、`rewrite_real_type_precision` 四个独立的引号状态机逐字节全文扫描并改写 SQL 文本，每条 SQL 多次全文遍历与字符串分配，且四处重复词法逻辑、注释内文本处理不一致。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `parse_sql_statements`，用 `Tokenizer` 一次性完成词法分析，再在 token 流上按原改写顺序做类型别名规范化（`normalize_type_alias_tokens`）：`INT1`…`INT4` 映射为 `TINYINT`/`SMALLINT`/`MEDIUMINT`/`INT`，`SERIAL` 展开为 `BIGINT UNSIGNED NOT NULL AUTO_INCREMENT UNIQUE`，`UNSIGNED|SIGNED INT` 改写 `INT` 为 `INTEGER`，`NATIONAL CHAR|CHARACTER [VARYING]|VARCHAR` 归一为 `CHAR`/`VARCHAR`，`REAL(` 改写为 `DOUBLE(`；替换 token 保留原 `Span`，经 `Parser::with_tokens_with_locations` 交给 sqlparser 解析。引号标识符、字符串与注释由 tokenizer 天然区分，不再需要手写引号状态机。
  - `pkg/parser/sqlparser_bridge/lower.rs`：主 `parse_sql` 改调用 `parse_sql_statements`；删除 `rewrite_integer_type_aliases`、`rewrite_unsigned_int_type`、`rewrite_national_types`、`rewrite_real_type_precision` 四个全文扫描改写器及流水线调用。
  - 新增 parser 单测 `type_alias_tests`，对比 `INT1`/`INT2 UNSIGNED`/`INT3`/`INT4`/`SERIAL`、`NATIONAL CHAR`/`CHARACTER VARYING`/`VARCHAR`、`REAL(M,D)` 与 `CAST(... AS UNSIGNED/SIGNED INT)` 与规范类型的 lowering 结果一致（含 `UNSIGNED INT4` 交叉顺序），并验证反引号标识符与字符串字面量不被改写。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（129 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_lock_in_share_mode`、`rewrite_group_by_order`、`rewrite_tablesample` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 30. 修复记录（2027-01-01，AU-025 部分：DML/查询/字面量 token 级规范化）

- **问题**：`rewrite_delete_star_targets`、`rewrite_lock_in_share_mode`、`rewrite_group_by_order`、`rewrite_tablesample`、`rewrite_backslash_null` 五个改写器分别用字符/字节状态机在原始 SQL 文本上扫描：`DELETE t1.* FROM …` 的 `.*` 剥离（含 `split_top_level_statements`/`top_level_word_position`/`take_leading_word`/`is_word_byte` 辅助扫描器）、`LOCK IN SHARE MODE` → `FOR SHARE` 全文替换（不跳过字符串）、`GROUP BY expr ASC|DESC` 去排序词并写 `pending_group_by_order`、`TABLESAMPLE` → `ROW(0|1 ROWS)` 规范化、`\N` → `NULL` 字面量替换；每条 SQL 多次全文遍历与文本分配，且各自维护引号/注释处理。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：在既有 `Tokenizer` 单次词法分析后的 token 流上新增五个规范化 pass——`strip_delete_star_targets_tokens`（仅语句起始 `DELETE` 到顶层 `FROM` 之间的 `.*`）、`normalize_lock_in_share_mode_tokens`（`LOCK IN SHARE MODE` → `FOR SHARE`）、`normalize_group_by_order_tokens`（删除 `GROUP BY` 项内 `ASC`/`DESC` 并返回是否出现过）、`normalize_tablesample_tokens`（各形式规范化为 `TABLESAMPLE ROW(0|1 ROWS)`）、`normalize_backslash_null_tokens`（非字符串 `\N` → `NULL`）；`parse_sql_statements` 改返回 `(Vec<Statement>, bool)` 以传递 group-by-order 标志。引号标识符/字符串/注释由 tokenizer 天然区分，替换 token 保留原 Span。
  - `pkg/parser/sqlparser_bridge/lower.rs`：`parse_sql` 接收 `group_by_order_seen` 并写入 `ctx.pending_group_by_order`；删除 `rewrite_delete_star_targets`、`rewrite_one_delete_star_targets`、`top_level_word_position`、`split_top_level_statements`、`take_leading_word`、`is_word_byte`、`rewrite_lock_in_share_mode`、`rewrite_group_by_order`、`rewrite_tablesample`、`rewrite_backslash_null` 及其流水线调用。
  - 新增 parser 单测 `token_normalization_tests`，覆盖 `LOCK IN SHARE MODE` 与 `FOR SHARE` 等价及字符串不误改、`DELETE t1.*, t2.*` 等价与非法字面量不被剥离、`GROUP BY … DESC/ASC` 丢弃与 `ORDER BY`/字符串不受影响、`TABLESAMPLE REGIONS()` 置位与其它方法 8128 拒绝、`\N` NULL 字面量与字符串保留。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（134 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
## 31. 修复记录（2027-01-01，AU-025 部分：ALTER `DROP KEY` 与 SHOW catalog 语句 token 级规范化）

- **问题**：`rewrite_alter_drop_key` 用逐字节扫描把 `ALTER … DROP KEY` 改写为 `DROP INDEX`；`rewrite_show_engines`、`rewrite_show_master_status`、`rewrite_show_privileges` 分别用 `keyword_at`/`push_sql_char` 全文扫描把三条 catalog SHOW 语句改写为伪 schema 的 `SHOW TABLES FROM <marker>`。这些扫描器不区分字符串/注释/引号标识符，亦未限制语句起始位置，且重复实现词法处理。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：在单次 `Tokenizer` 输出的 token 流新增两个规范化 pass——`normalize_alter_drop_key_tokens`（仅语句起始 `ALTER` 语句内将 `DROP KEY` 改写为 `DROP INDEX`，保留原 `Span`）与 `normalize_show_catalog_tokens`（仅语句起始 `SHOW` 后随 `ENGINES`/`MASTER STATUS`/`PRIVILEGES` 时规范化为 `SHOW TABLES FROM <marker>` 由 lowering 解码）；将三个 `SHOW_*_SCHEMA` 常量移至 `dialect.rs` 以 `pub(crate)` 共享；字符串/注释/引号标识符由 tokenizer 区分。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_alter_drop_key`、`rewrite_show_engines`、`rewrite_show_master_status`、`rewrite_show_privileges` 四个文本扫描改写器及流水线调用，改为引用共享常量。
  - 扩展 parser 单测 `token_normalization_tests`：`alter_drop_key_normalizes_to_drop_index`（比较 `DROP KEY`/`DROP INDEX` lowering 结果与字符串字面量不被改写）、`show_catalog_statements_decode_kinds`（三条 SHOW 解码为对应 `ShowStmtKind` 且清空 `db_name`，字符串不误改）。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（136 passed）；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
## 32. 修复记录（2027-01-01，AU-025 部分：SHOW 诊断/统计语句 token 级规范化）

- **问题**：`rewrite_show_warnings`、`rewrite_show_errors`、`rewrite_show_builtins`、`rewrite_show_table_status`、`rewrite_show_stats_topn`、`rewrite_show_stats_buckets`、`rewrite_show_stats_histograms` 七个独立全文扫描改写器分别把对应 `SHOW` 语句改写为伪 schema 的 `SHOW TABLES FROM <marker>`，各自重复词法处理、不区分字符串/注释且未限制语句起始位置。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：将 `normalize_show_catalog_tokens` 扩展为表驱动的 `SHOW_MARKER_FORMS`（覆盖 `ENGINES`、`MASTER STATUS`、`PRIVILEGES`、`WARNINGS`、`ERRORS`、`BUILTINS`、`TABLE STATUS`、`STATS_TOPN`、`STATS_BUCKETS`、`STATS_HISTOGRAMS`），仅在语句起始 `SHOW` 处匹配并保留后续 `WHERE`/`LIKE` token；迁移七个 `SHOW_*_SCHEMA` 常量为 `pub(crate)` 共享。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除上述七个全文扫描改写器与流水线调用，保留各自的 `decode_show_*` 解码函数；扩展 `token_normalization_tests::show_catalog_statements_decode_kinds` 覆盖全部十种 `SHOW` 形态及 `SHOW STATS_TOPN WHERE …` 过滤器保留。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（136 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
## 33. 修复记录（2027-01-01，AU-025 部分：`FOR UPDATE|SHARE OF t1, t2` token 级规范化）

- **问题**：`rewrite_lock_of_list` 用逐字节扫描器（含引号/注释状态机与 `parse_lock_obj_end`/`parse_list` 辅助解析器）在 SQL 文本中查找 `FOR UPDATE|SHARE OF` 的多目标列表并改写为伪标识符标记；与 tokenizer 重复词法处理。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：在单次 `Tokenizer` 输出的 token 流新增 `normalize_lock_of_list_tokens`，识别 `FOR` + 未加引号 `UPDATE|SHARE` + `OF`，在 token 层解析逗号分隔的标识符列表（支持反引号与 `db.t` 限定名），仅当目标数量大于 1 时将列表编码为携带 `LOCK_OF_MARKER` 的引号标识符（`LOCK_OF_MARKER`/`LOCK_OF_SEP` 常量迁入并 `pub(crate)` 共享），单目标保留原生对象名解析路径。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_lock_of_list` 及其内部字节扫描器与流水线调用；`lower_select_lock` 保持读取标记的既有解码逻辑。
  - 扩展 parser 单测 `token_normalization_tests`：新增 `lock_of_list_encodes_multiple_targets` 覆盖 JOIN 后 `FOR UPDATE OF t1, t2`、`FOR SHARE OF \`t1\`, db.t2 NOWAIT` 的 `lock_of`/`lock_wait`、单目标原生路径与字符串字面量不被改写。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（137 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`rewrite_table_statements` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 34. 修复记录（2027-01-01，AU-025 部分：ALTER 索引/约束语句 token 级规范化）

- **问题**：`rewrite_rename_index`（`RENAME INDEX|KEY old TO new`）、`rewrite_alter_constraint`（`ALTER CONSTRAINT name [NOT] ENFORCED`）、`rewrite_alter_index_visibility`（`ALTER INDEX name [IN]VISIBLE`）三个独立全文扫描改写器分别把对应 ALTER 子句改写为带标记的 `RENAME COLUMN` 文本；各自重复 `read_ident`/`skip_ws` 词法处理、不区分字符串/注释、未限制语句上下文，且 `strip_tidb_create_table_options` 会在后续文本遍历中抢先吞掉 `ALTER INDEX … INVISIBLE` 的可见性关键字。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：在单次 `Tokenizer` 输出的 token 流新增 `normalize_alter_spec_tokens`，识别 `RENAME INDEX|KEY <old> TO <new>`、`ALTER CONSTRAINT <name> [NOT] ENFORCED`、`ALTER INDEX <name> [IN]VISIBLE`（未加引号 `PRIMARY` 留给前置校验）并统一规范化为带标记的 `RENAME COLUMN`（`RENAME_INDEX_MARKER`/`RENAME_INDEX_SEP`/`ALTER_CHECK_MARKER`/`ALTER_INDEX_MARKER` 常量迁入并 `pub(crate)` 共享），保留原 Span；字符串/注释/引号标识符由 tokenizer 区分。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_rename_index`、`rewrite_alter_constraint`、`rewrite_alter_index_visibility` 三个文本扫描改写器及流水线调用；`rewrite_alter_index_visibility` 中 `PRIMARY` 语法错误分支改为只做校验的 `validate_alter_index_primary`（在原始 SQL 上保持 TiDB 列号/`near` 文本）；`strip_tidb_create_table_options` 增加 `out_ends_with_alter_index_name` 判断，保留 `ALTER INDEX <name> [IN]VISIBLE` 中的可见性关键字供 token pass 识别。
  - 扩展 parser 单测 `token_normalization_tests`：新增 `alter_spec_forms_normalize_at_token_level` 覆盖 `RENAME INDEX|KEY`、`ALTER CONSTRAINT … [NOT] ENFORCED`、`ALTER INDEX … INVISIBLE`、`PRIMARY` 报错与字符串字面量不被改写。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（138 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`rewrite_table_statements`、`rewrite_alter_add_columns_paren` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 35. 修复记录（2027-01-01，AU-025 部分：SHOW 扩展语句与 `DESC tbl col` token 级规范化）

- **问题**：`rewrite_show_bindings`、`rewrite_show_create_database`、`rewrite_show_index`、`rewrite_describe_column` 四个独立文本扫描改写器分别处理 `SHOW BINDINGS`、`SHOW CREATE DATABASE|SCHEMA`、`SHOW INDEX|INDEXES|KEYS [FROM|IN] tbl` 与 `DESC|DESCRIBE|EXPLAIN tbl col`；各自重复词法状态机、不区分字符串/注释、未限制语句起始位置，且 `rewrite_describe_column` 依赖 `describe_column_tokens` 专用字节解析器。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：将 `SHOW BINDINGS` 加入 `SHOW_MARKER_FORMS`；新增 `normalize_show_extended_tokens`（仅在语句起始 `SHOW` 处将 `SHOW CREATE DATABASE|SCHEMA <name>` 规范化为带 `SHOW_CREATE_DB_SCHEMA` 标记 schema 的 `SHOW CREATE TABLE`，将 `SHOW INDEX|INDEXES|KEYS [FROM|IN] [db.]tbl` 规范化为带 `SHOW_INDEX_SCHEMA` 标记 schema 的 `SHOW COLUMNS FROM`）与 `normalize_describe_column_tokens`（语句末尾 `EXPLAIN|DESC|DESCRIBE tbl[.db] col` 规范化为 `SHOW COLUMNS FROM`，列名写入 `DESC_COL_MARKER` schema 槽位）；将 `SHOW_CREATE_DB_SCHEMA`/`SHOW_INDEX_SCHEMA`/`SHOW_BINDINGS_SCHEMA`/`DESC_COL_MARKER` 常量和 `starts_statement` 迁入 `dialect.rs` 共享，替换 token 保留原 Span。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_show_bindings`、`rewrite_show_create_database`、`rewrite_show_index`、`rewrite_describe_column`、`describe_column_tokens` 及流水线调用和重复常量/`starts_statement`，`decode_*` 解码逻辑保持不变；因不再使用删除 `escape_backticks`。
  - 扩展 parser 单测：`show_catalog_statements_decode_kinds` 增加 `SHOW BINDINGS` 及 `WHERE` 过滤；新增 `show_extended_and_describe_normalize_at_token_level` 覆盖 `SHOW CREATE DATABASE|SCHEMA`、四种 `SHOW INDEX|INDEXES|KEYS` 目标（含限定名）、三种 `DESC|DESCRIBE|EXPLAIN tbl col`（含限定名与反引号）、`DESC TABLE t` 仍为 EXPLAIN 以及字符串字面量不被改写。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（139 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`rewrite_table_statements`、`rewrite_alter_add_columns_paren` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 36. 修复记录（2027-01-01，AU-025 部分：`ADD COLUMN (…)` 与 `IF NOT EXISTS` token 级规范化）

- **问题**：`rewrite_alter_add_columns_paren` 用字节扫描器 + `matching_paren`/`split_top_level_commas` 在 SQL 文本中查找 `ADD COLUMN`，展开 `ADD COLUMN (c1 def, c2 def)` 列表并把 `ADD COLUMN IF NOT EXISTS` 的 `IF NOT EXISTS` 子句改写为列名前缀标记；不区分字符串/注释、未限制 `ALTER` 语句上下文，且标记直接拼在文本列名前（带引号列名会被错误拆分）。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_alter_add_columns_tokens`，仅在语句起始为 `ALTER` 的 token 流中识别 `ADD COLUMN [IF NOT EXISTS]`：括号定义列表按顶层逗号（含 `Token::LParen`/`RParen` 深度）拆分为逐个 `ADD COLUMN`/`ADD`（索引/约束定义保留 `ADD`），每个列定义若带 `IF NOT EXISTS` 则在首个标识符 token 上附加 `ADD_COLUMN_IF_NOT_EXISTS_MARKER`（保留原引号风格与 Span）；非括号形式删除 `IF NOT EXISTS` 并同样标记列名（修复带引号列名场景）。`ADD_COLUMN_IF_NOT_EXISTS_MARKER` 常量迁入 `dialect.rs` 以 `pub(crate)` 共享。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_alter_add_columns_paren`、`split_top_level_commas` 及流水线调用，改为共享常量；`lower_alter_spec` 的列名标记解码保持不变。
  - 扩展 parser 单测 `token_normalization_tests`：新增 `alter_add_columns_normalize_at_token_level` 覆盖括号混合列/索引/主键定义列表、`ADD COLUMN IF NOT EXISTS` 单列（含反引号列名）与括号列表、以及字符串字面量不被改写。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（140 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`rewrite_table_statements`、`rewrite_explain_format` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 37. 修复记录（2027-01-01，AU-025 部分：`TABLE t` / `EXPLAIN TABLE t` token 级规范化）

- **问题**：`rewrite_table_statements` 用字节扫描器处理语句起始 `TABLE t`、`EXPLAIN|DESC|DESCRIBE TABLE t` 以及 CTE 体、括号查询（`FROM (TABLE t) x`）、集合运算/查询表达式后随的 `TABLE t`，改写为 `SELECT * FROM`/`EXPLAIN SELECT * FROM`；不区分字符串/注释、需从输出文本反推前一词与是否位于 `ALTER` 语句。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_table_statement_tokens`，在 token 流上跟踪语句起始、是否位于 `ALTER` 语句及前一个有效 token：语句起始 `EXPLAIN|DESC|DESCRIBE TABLE` 规范化为 `EXPLAIN SELECT * FROM`，语句起始 `TABLE` 规范化为 `SELECT * FROM`；非语句起始仅当前有效 token 为 `(`/`)`/`,` 或关键词 `AS|UNION|ALL|WITH`（且非 `ALTER` 语句）且下一 token 为可作表名的标识符时替换 `TABLE` 为 `SELECT * FROM`；新增 `push_select_star_from`/`token_starts_table_name` 辅助，`*` 使用 `Token::Mul`，替换保留原 Span，字符串/注释由 tokenizer 天然隔离。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_table_statements` 与流水线调用；`lower_statement` 仍将 `TABLE t` 经解析后的 `Select` 正常 lowering。
  - 扩展 parser 单测 `token_normalization_tests`：新增 `table_statements_normalize_at_token_level` 覆盖 `TABLE t`/限定名、三种 `EXPLAIN|DESC|DESCRIBE TABLE t`、括号派生表/CTE/`INSERT … WITH … TABLE … FOR UPDATE OF`/集合运算、`CREATE TABLE` 与 `DESC t c` 不受影响、字符串与注释不被改写。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（141 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`rewrite_explain_format`、`rewrite_cte_materialized` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 38. 修复记录（2027-01-01，AU-025 部分：`SHOW OPEN TABLES` 与 `SHOW TABLE … NEXT_ROW_ID` token 级规范化）

- **问题**：`rewrite_show_open_tables` 与 `rewrite_show_next_row_id` 两个独立文本扫描改写器分别处理 `SHOW OPEN TABLES [FROM|IN db]` 和 `SHOW TABLE [db.]tbl NEXT_ROW_ID`，改写为伪 schema 的 `SHOW TABLES FROM <marker>` 并把可选数据库/表名写入 `ParseContext.pending_show_open_tables`/`pending_show_next_row_id`；重复词法处理、不区分字符串/注释、未限制语句起始位置，且多语句共享 pending 槽位存在消费错位风险。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：在 `normalize_show_extended_tokens` 的语句起始 `SHOW` 分支新增 `SHOW OPEN TABLES [FROM|IN db]` 与 `SHOW TABLE [db.]tbl NEXT_ROW_ID` 识别，统一规范化为 `SHOW TABLES FROM` 标记 schema；可选数据库/表名以 `SHOW_MARKER_SEP` 编码进 schema 标识符负载（`SHOW_OPEN_TABLES_SCHEMA`/`SHOW_NEXT_ROW_ID_SCHEMA` 常量迁入并 `pub(crate)` 共享），保留后续 token 与 Span，字符串/注释/引号标识符由 tokenizer 区分。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_show_open_tables`、`rewrite_show_next_row_id` 与流水线调用，移除 `ParseContext.pending_show_open_tables`/`pending_show_next_row_id` 槽位与重置；`decode_show_open_tables`/`decode_show_next_row_id` 改为从标记 schema 负载解码数据库/限定表名（新增 `strip_marker_schema` 前缀辅助），不再依赖 pending 状态。
  - 扩展 parser 单测 `token_normalization_tests`：新增 `show_open_tables_and_next_row_id_normalize_at_token_level` 覆盖 `SHOW OPEN TABLES`、`IN`/`FROM` 可选库、`SHOW TABLE t NEXT_ROW_ID`（裸名/限定名/大小写）、以及同一 SQL 多语句独立解码。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（142 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`rewrite_explain_format`、`rewrite_cte_materialized` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 39. 修复记录（2027-01-01，AU-025 部分：`ALTER TABLE … COMMENT` token 级规范化）

- **问题**：`rewrite_alter_table_comment` 用字节扫描器在 SQL 文本中匹配整条 `ALTER TABLE t COMMENT [=] '<text>'`，再拼接为 `SET (sealdb_table_comment = '<text>')`；需手工处理表名拆分、单引号转义与整句校验，且不区分字符串/注释；此外 `extract_alter_partitions` 的整句表选项快路径会先把纯 `COMMENT` 吞成 `TableOption`，与 `TableComment` spec 语义不一致。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_alter_table_comment_tokens`，仅在语句起始 `ALTER TABLE` 且整条语句唯一子句为 `COMMENT [=] '<text>'` 时（支持限定名、反引号、`=` 可选、以分号/末尾结束）将其改写为 `SET (sealdb_table_comment = <string token>)`，原字符串 token 与 Span 保留，尾随其他 spec 时保持原样；新增 `alter_table_comment_value` 匹配辅助。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_alter_table_comment` 与流水线调用；`extract_alter_partitions` 的整句表选项快路径跳过单引号纯 `COMMENT` 选项（交由 token 规范化与 `SetOptionsParens` 解码，保留双引号等既有选项行为）。
  - 扩展 parser 单测 `token_normalization_tests`：新增 `alter_table_comment_normalizes_at_token_level` 覆盖 `'hello'`、限定名 + `=` + 转义引号、小写写法、多条语句互不影响、字符串字面量不被改写，以及混写 `ADD COLUMN` 仍报错。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（143 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`rewrite_explain_format`、`rewrite_cte_materialized`、`rewrite_alter_table_mixed_options` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 40. 修复记录（2027-01-01，AU-025 部分：CTE `AS [NOT] MATERIALIZED` token 级规范化）

- **问题**：`rewrite_cte_materialized` 用字节扫描器在 SQL 文本中查找 `AS MATERIALIZED|(NOT) MATERIALIZED (` 并删除修饰词，同时用 `cte_name_before` 反向扫描还原 CTE 名称列表；不区分字符串/注释、需手工处理反引号/引号/列清单与括号配对，且改写与 lowering 之间仅靠名称队列匹配。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_cte_materialized_tokens`，在 token 流中识别 `AS` 后随 `MATERIALIZED` 或 `NOT MATERIALIZED` 再接 `(`，删除修饰词 token 与中间空白并通过 `prev_non_trivia_token`/`cte_name_before_token` 提取 CTE 名称（支持列清单 `cte(col, …)` 与带引号名），按出现顺序返回提示列表；`parse_sql_statements` 改为返回 `ParsedStatements { statements, group_by_order_seen, cte_materialize_hints }` 结构体。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_cte_materialized`、`cte_materialize_at`、`cte_name_before` 与流水线调用，lowering 从 `ParsedStatements.cte_materialize_hints` 取得提示并继续通过 `apply_cte_materialize` 应用；导入 `CteMaterialize` 保持 AST 不变。
  - 扩展 parser 单测 `token_normalization_tests`：新增 `cte_materialized_normalizes_at_token_level` 覆盖 `AS MATERIALIZED`、`AS NOT MATERIALIZED`、列清单与多 CTE 混合、`EXPLAIN` 包裹与字符串字面量不被改写。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（144 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`rewrite_explain_format`、`rewrite_alter_table_mixed_options` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 41. 修复记录（2027-01-01，AU-025 部分：`SELECT … INTO OUTFILE|DUMPFILE` token 级规范化）

- **问题**：`rewrite_into_outfile` 用字节扫描器（含引号/注释状态机）在 SQL 文本中查找首语句 `SELECT` 后的 `INTO OUTFILE|DUMPFILE '<path>'`，截取前后文本再拼接并返回布尔标志；不区分字符串/注释、不限制括号深度与语句边界，且返回的标志与语句队列的消费顺序松散耦合。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_into_outfile_tokens`，仅当首个有效 token 为未加引号 `SELECT` 时，在括号深度 0 且首语句 `;` 之前识别 `INTO` + `OUTFILE|DUMPFILE` + 字符串字面量 token，删除该子句 token 并返回标志；`ParsedStatements` 增加 `into_outfile` 字段，由 `parse_sql_statements` 一并返回。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_into_outfile` 与流水线调用，lowering 改用 `parsed.into_outfile`；`SelectStmt` / `SetOpr` 首臂的标志赋值逻辑不变。
  - 扩展 parser 单测 `token_normalization_tests`：新增 `into_outfile_normalizes_at_token_level` 覆盖尾随子句、`INTO` 位于 `FROM` 之前并保留 `WHERE`、块注释内关键字不计入、字符串字面量不被改写。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（145 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`rewrite_explain_format`、`rewrite_alter_table_mixed_options` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 42. 修复记录（2027-01-01，AU-025 部分：`EXPLAIN … FORMAT` token 级规范化）

- **问题**：`rewrite_explain_format` 用手写字节扫描器（自带引号/注释状态机）在 SQL 文本中识别 `EXPLAIN|DESCRIBE|DESC [ANALYZE] FORMAT [=] <value>`，用另一套 `take_explain_format`/`map_explain_format_kw` 手工解析值，并拼接文本返回 `Vec<Option<ExplainFormat>>` 侧信道；与 tokenizer 语义重复。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_explain_format_tokens`，在 token 流上识别未加引号的 `EXPLAIN|DESCRIBE|DESC`，`DESC[RIBE]` 无 `FORMAT` 时保持表描述语义不改写；有 `FORMAT` 时将 `DESC[RIBE]` 规范化为 `EXPLAIN`，跳过可选 `ANALYZE` 后定位 `FORMAT [=] <string|word>`：`Strip(fmt)` 删除 `FORMAT … value` token 并记录覆盖格式，`Keyword(kw)` 改写为 `FORMAT <kw>`，其余保留原 token 并记录 `None`；迁移 `ExplainFormatRewrite`/`map_explain_format_kw`，新增 `explain_format_value`；`ParsedStatements` 增加 `explain_formats` 字段。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_explain_format`、流水线调用及重复的 `ExplainFormatRewrite`/`map_explain_format_kw`（保留仍被 `PREPARE` 路径复用的 `take_explain_format`），lowering 改用 `parsed.explain_formats`。
  - 扩展 parser 单测 `token_normalization_tests`：新增 `explain_format_normalizes_at_token_level` 覆盖 `brief` 覆盖格式、`json` 关键字规范化、`DESC FORMAT=…` 改名为 `EXPLAIN`、`ORDER BY … DESC` 不受影响、字符串字面量内关键字不被改写。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（146 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`rewrite_alter_table_mixed_options`、`rewrite_show_grants` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 43. 修复记录（2027-01-01，AU-025 部分：`DROP GLOBAL TEMPORARY TABLE` token 级规范化）

- **问题**：`rewrite_drop_global_temporary` 用字节扫描器在 SQL 文本中查找语句起始 `DROP [GLOBAL] TEMPORARY|TEMP TABLE`，手工跳过空白/注释后改写为 `DROP TEMPORARY TABLE`，并依赖 `ParseContext.pending_drop_global_temp` 可变槽位按顺序传递 GLOBAL 标志。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_drop_global_temporary_tokens`，在 token 流上按语句起始跟踪 `DROP [GLOBAL] TEMPORARY|TEMP TABLE`（`next_non_trivia_token` 跳过空白与注释），统一规范化为 `DROP TEMPORARY TABLE` 并按语句顺序返回 GLOBAL 标志列表；`ParsedStatements` 增加 `drop_global_temporary` 字段。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_drop_global_temporary`、`take_drop_global_temp_flag` 与流水线调用，移除 `ParseContext.pending_drop_global_temp` 槽位；lowering 顶层语句循环按 `Statement::DropTable` 临时表顺序消费 `parsed.drop_global_temporary` 设置 `global_temporary`。
  - 扩展 parser 单测 `token_normalization_tests`：新增 `drop_global_temporary_normalizes_at_token_level` 覆盖 `DROP GLOBAL TEMPORARY TABLE`、`DROP TEMPORARY TABLE`、`DROP TEMP TABLE`、多语句标志对齐与普通 `DROP TABLE` 不受影响。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（147 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`rewrite_alter_table_mixed_options`、`rewrite_show_grants` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 44. 修复记录（2027-01-01，AU-025 部分：`WEIGHT_STRING(… AS CHAR|BINARY(n))` token 级规范化）

- **问题**：`rewrite_weight_string_padding` 先 `to_ascii_lowercase` 得到全文副本，再用字节扫描器手工处理引号/嵌套括号查找 `WEIGHT_STRING(... AS CHAR|BINARY(n))` 并生成小写 `weight_string(expr, 'CHAR', n)` 文本；不区分字符串/注释（字符串字面量内的 `WEIGHT_STRING(...)` 也会被改写），且丢失函数名原始大小写。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_weight_string_padding_tokens` 与 `weight_string_padding_positions`，在 token 流上定位未加引号 `WEIGHT_STRING` + `(`，仅当调用括号内顶层（相对深度 0）末尾为 `AS CHAR|BINARY (n)` 且长度括号紧邻调用右括号时，删除 `AS` 与 `CHAR|BINARY` 包裹并改写为 `WEIGHT_STRING(expr, 'CHAR', n)` 形式（保留原函数名拼写与 Span，`CAST(x AS DATE)` 等嵌套 AS 不受影响）。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_weight_string_padding`、`weight_string_padding_args` 与流水线调用。
  - 扩展 parser 单测 `token_normalization_tests`：新增 `weight_string_padding_normalizes_at_token_level` 覆盖 `AS CHAR(3)`、`AS binary(5)`、嵌套 `CAST(a AS DATE)` 不加参数、字符串字面量内关键字不被改写。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（148 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`rewrite_alter_table_mixed_options`、`rewrite_show_grants` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 45. 修复记录（2027-01-01，AU-025 部分：`PRIMARY KEY [CLUSTERED|NONCLUSTERED]` token 级规范化）

- **问题**：`rewrite_primary_key_nonclustered` 用字节扫描器（含引号状态机）在全文查找 `PRIMARY KEY [name] (...) CLUSTERED|NONCLUSTERED` 与列级 `PRIMARY KEY CLUSTERED|NONCLUSTERED`，把标记拼进首个索引列（或列级 `COMMENT` 选项）文本；`strip_tidb_create_table_options` 的 `GLOBAL` 分支还会在 token 化前静默删除同一批关键字，两处文本谓词耦合且依赖改写顺序。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_primary_key_clustered_tokens` 与 `matching_token_paren`，在 token 流识别 `PRIMARY KEY` + 可选索引名 + 括号列清单 + 尾部 `CLUSTERED|NONCLUSTERED`（列级为 `PRIMARY KEY` 后直接跟关键字 → 改写为 `COMMENT '<marker>'`），表级把标记拼进首个键列标识符（保留反引号/引号风格与 Span），表达式键列仍消费关键字交由 `lower_primary_key` 报 3756；`NONCLUSTERED_MARKER`/`CLUSTERED_MARKER` 迁入 `dialect.rs` 共享。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_primary_key_nonclustered`、废弃的 `skip_index_name` 与流水线调用；`strip_tidb_create_table_options` 的 `GLOBAL` 分支新增 `item_mentions_primary_key` 判定，仅保留 PRIMARY KEY 上的 `CLUSTERED|NONCLUSTERED` 供 token 规范化，其余位置维持原删除行为。
  - 扩展 parser 单测 `token_normalization_tests`：新增 `primary_key_clustered_normalizes_at_token_level` 覆盖表级 `NONCLUSTERED`/`CLUSTERED`、带索引名与反引号首列、列级后缀与普通 `PRIMARY KEY`、字符串字面量不受影响。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（149 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`rewrite_alter_table_mixed_options` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 46. 修复记录（2027-01-02，AU-025 部分：`SHOW GRANTS` token 级规范化）

- **问题**：`rewrite_show_grants` 以字节扫描器在全文任意位置匹配 `SHOW GRANTS [FOR user|CURRENT_USER] [USING role_list]`（包括多语句与字符串/注释中），手写用户名/主机名解析并构造 `DESC \`marker\`` 文本再交给 sqlparser；`SHOW_GRANT_*` 标记与 `encode_marker_part` 位于 `lower.rs`。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_show_grants_tokens`，仅在语句起始（`;` 后重置）识别未加引号 `SHOW GRANTS`；`show_grants_marker_tokens` 解析可选 `FOR CURRENT_USER[()]`、`FOR user[@host]`（主机缺省 `%`）与可选 `USING role[, role]*` 身份列表，将 marker 编码进 `DESC \`marker\`` 的引号标识符 token（保留原关键字 Span）；`parse_user_identity_tokens`/`parse_identity_part_tokens` 在 token 层读取 `'u'@'%'`、`u`、反引号角色等；无法解析身份时保持原 token 交 parser 报错；`SHOW_GRANT_MARKER`/`SHOW_GRANT_CURRENT_MARKER`/`SHOW_GRANT_PREFIX`/`SHOW_GRANT_USING_MARKER` 与 `encode_marker_part` 迁入 `dialect.rs` 共享。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_show_grants`、`parse_user_identity_bytes`、本地 `encode_marker_part` 与常量定义、流水线调用，改为从 `dialect` 导入标记常量；`decode_show_grants` 保持从 `DESC` 标记解码。
  - 扩展 parser 单测 `token_normalization_tests`：新增 `show_grants_normalizes_at_token_level` 覆盖 `FOR 'u'@'%' USING 'r1'@'%', 'r2'@'localhost'`、无参数 `SHOW GRANTS`、`CURRENT_USER()`、裸用户名默认 `%`、多语句批量重写与反引号角色名。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（150 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`rewrite_alter_table_mixed_options` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 47. 修复记录（2027-01-02，AU-025 部分：TiDB 假设索引/假设 TiFlash 副本 DDL token 级规范化）

- **问题**：`rewrite_hypo_ddl` 对整段 SQL 文本做前缀判断与字节/字符串扫描：`CREATE INDEX … TYPE HYPO` 在整个文本（含后续语句与字面量）中查找 `type hypo` 并删除后追加索引 `COMMENT` 标记（丢失语句边界），`DROP HYPO INDEX` 仅在整串以 `drop ` 开头时改写，`ALTER TABLE … SET HYPO TIFLASH REPLICA n` 仅匹配整条语句且丢弃原始限定表名 token/空格；`HYPO_INDEX_MARKER` 常量位于 `lower.rs`。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_hypo_ddl_tokens`，按语句分段（`;` 分隔，先定位每条语句起止再处理），在 token 流上分别处理：`ALTER TABLE <qualified name> SET HYPO TIFLASH REPLICA <u8>` 规范化为 `ALTER TABLE <name> SET (sealdb_hypo_tiflash_replica = <number>)`（仅当数字后无其他有效 token 且值可解析为 `u8`，保留原数字 token 与表名 token）；`DROP HYPO INDEX` 删除 `HYPO` token；`CREATE [UNIQUE|FULLTEXT|SPATIAL] INDEX … TYPE HYPO` 在括号深度 0 定位 `TYPE HYPO` token 对并删除，在语句末尾追加 `COMMENT 'sealdb_hypo_index'`（保留原 Span）；`qualified_ident_tokens_end` 处理 `db.table`/反引号限定名；`HYPO_INDEX_MARKER` 迁入 `dialect.rs` 共享。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_hypo_ddl`、`HYPO_INDEX_MARKER` 常量定义与流水线调用，改为从 `dialect` 导入标记；并移除残留的孤立 `ALTER TABLE t COMMENT` 文档注释。
  - 扩展 parser 单测 `token_normalization_tests`：新增 `hypo_ddl_normalizes_at_token_level` 覆盖 `CREATE INDEX`/`CREATE UNIQUE INDEX` `TYPE HYPO`、`DROP HYPO INDEX`、`ALTER TABLE [db.]t SET HYPO TIFLASH REPLICA 0|1`、越界计数（256）不改写、多语句独立重写与字符串字面量不受影响。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（151 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`rewrite_alter_table_mixed_options` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 48. 修复记录（2027-01-02，AU-025 部分：`COMMENT "…"` 与 `ENUM/SET` 成员 token 级规范化）

- **问题**：`rewrite_comment_double_quotes` 与 `rewrite_enum_set_double_quotes` 以逐字节扫描器处理引号状态机，`rewrite_enum_set_bit_members` 又在拼回的文本上再扫一遍 `b'101'`/`0b101`/`0x61`/`X'61'` 并手工转义引号/反斜杠；三者串联且对 `"` 成员丢失反斜杠转义语义（`COMMENT "a\"b"`）、把 `0X61` 误当普通词处理，`BINARY_ELEM_MARKER` 与辅助函数位于 `lower.rs`。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_comment_double_quotes_tokens`（未加引号 `COMMENT` 后紧随的 `DoubleQuotedString` token 改为 `SingleQuotedString`，保留 Span）与 `normalize_enum_set_tokens`（语句内未加引号 `ENUM`/`SET` 后 `(` 匹配区间内：`DoubleQuotedString` 改 `SingleQuotedString`；`b'101'`/`b"101"`/`X'61'`/`0x61` 转小写字节序列字面量（`BINARY_ELEM_MARKER` 前缀）；TiDB 方言下 `0b101`/`0X61` 作为数字前缀 `Word` token 解析并转换；`0x` 前缀 token 后紧贴标识符时不改写以保持原文本错误行为；单引号成员保持原样）；`BINARY_ELEM_MARKER`、`bit_member_bytes`、`hex_member_bytes` 迁入 `dialect.rs`（`lower.rs` 以 `pub use` 保持导出路径）。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_comment_double_quotes`、`rewrite_enum_set_double_quotes`、`rewrite_enum_set_bit_members`、`rewrite_bit_literal_members`、`enum_member_paren`、`bit_member_bytes`、`hex_member_bytes` 与本地 `BINARY_ELEM_MARKER` 定义及流水线调用，并移除孤立注释。
  - 扩展 parser 单测 `token_normalization_tests`：新增 `comment_double_quotes_normalize_at_token_level` 与 `enum_set_members_normalize_at_token_level` 覆盖 `COMMENT` 列/索引/表选项与内含单引号、`ENUM`/`SET` 双引号成员、`b'…'`/`b"…"`/`0b…`/`0X…`/`X'…'`/`0x…` 字节序列等价、单引号成员内嵌双引号与字符串字面量不受影响。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（153 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`（49 test binaries ok）；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`rewrite_alter_table_mixed_options` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 49. 修复记录（2027-01-02，AU-025 部分：`INSERT … PARTITION (…) (cols)` token 级规范化）

- **问题**：`rewrite_insert_partition_columns` 以 `find_word` 在全文小写文本中查找首个 `insert`/`into`（可能命中字符串、注释或其他语句中的词），手写扫描反引号表名与括号配对，再把 `PARTITION (…) (cols)` 重新拼成格式化文本 `"… {cols} PARTITION (parts){rest}"`，丢失原始表名/序列化细节且不校验语句起始。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_insert_partition_columns_tokens`，按语句分段（`;` 后重置）仅在语句起始未加引号 `INSERT` 处识别（允许 `INSERT IGNORE`/`LOW_PRIORITY`/`OR …` 等词性修饰符直至 `INTO`），`qualified_ident_tokens_end` 读取 `[db.]table`/反引号表名，要求其后依次为 `PARTITION (…)` 与 `(cols)` 两个括号组，再将 `(cols)` token 区间整体移到 `PARTITION (…)` 之前（保留原 token 与 Span，括号内字符串/注释由 tokenizer 区分）；不满足形态（已按 sqlparser 顺序、无列清单）时保持原样。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_insert_partition_columns` 文本扫描改写器与流水线调用。
  - 扩展 parser 单测 `token_normalization_tests`：新增 `insert_partition_columns_normalize_at_token_level` 覆盖多分区与列清单 `INSERT INTO t PARTITION (p0, p1) (a, b) VALUES`、限定表名 `INSERT INTO db.t … SELECT`、`INSERT IGNORE`、已规范顺序与无列清单、以及字符串字面量内含 `PARTITION (x) (y)` 不被误交换。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（154 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`（49 test binaries ok）；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`rewrite_alter_table_mixed_options` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 50. 修复记录（2027-01-02，AU-025 部分：`CREATE DATABASE … PLACEMENT POLICY` token 级规范化）

- **问题**：`rewrite_create_database_placement` 以字节扫描器在全文任意位置匹配 `CREATE DATABASE`（未校验语句起始，可能命中子查询文本或注释/字符串之外的任意片段），再调用 `strip_database_placement` 扫描整条语句并在任意深度匹配 `PLACEMENT POLICY` 后截断；`skip_comment_or_literal`/`stmt_end` 手写边界处理。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_create_database_placement_tokens`，按语句分段（`;` 后重置）仅在语句起始未加引号 `CREATE` 且次关键字为 `DATABASE` 时处理；`rewrite_create_database_placement_tokens` 在括号深度 0 定位未加引号 `PLACEMENT` + `POLICY` token 对，截断至该 token 并回收前置空白 token（等价于原 `trim_end`）；字符串/注释/反引号标识符由 tokenizer 区分（`` `PLACEMENT` `` 表名不受影响）。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_create_database_placement`、`strip_database_placement` 及流水线调用。
  - 扩展 parser 单测 `token_normalization_tests`：新增 `create_database_placement_normalizes_at_token_level` 覆盖 `CREATE DATABASE db2 PLACEMENT POLICY x`、带 `CHARACTER SET` 前缀与 `=` 形式、多语句分隔、字符串字面量内含该子句、反引号 `` `PLACEMENT` `` 表名。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（155 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`（49 test binaries ok）；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`rewrite_alter_table_mixed_options` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 51. 修复记录（2027-01-02，AU-025 部分：`[db.]table.column` 限定列名 token 级规范化）

- **问题**：`rewrite_qualified_column_names` 以逐字节扫描器在全文任意位置匹配 `CREATE`/`ALTER`（未限制语句边界），`read_name_chain`/`note_name_chain`/`scan_create_table_column_names`/`scan_alter_table_column_names` 手写引号/注释/括号配对与 `CREATE [OR REPLACE] [TEMPORARY] TABLE [IF [NOT] EXISTS]` 头解析，再把点分列名拼回反引号文本（`QUALIFIED_COLUMN_SEP` 常量位于 `lower.rs`）。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_qualified_column_names_tokens`，仅在 token 流上匹配 `CREATE [OR REPLACE] [TEMPORARY] TABLE [IF [NOT] EXISTS] <name> (`（`create_table_column_list_open`）与 `ALTER TABLE <name> …` 语句（`alter_table_statement_end` 按 `;` 界定）；`collect_create_table_column_edits` 在列清单深度 1 的定义起始处（跳过表级约束关键字 token）调用 `qualified_column_chain`；`collect_alter_table_column_edits` 处理顶层 `MODIFY [COLUMN]` 与 `CHANGE [COLUMN] old new` 两个名称位；点分链（支持未加引号/反引号/引号标识符与点两侧空白）合并为单个反引号标识符 token，内容以 `QUALIFIED_COLUMN_SEP` 连接并保留首个 token 的 Span；悬空点或点后非标识符时不改写；字符串/注释由 tokenizer 区分；`QUALIFIED_COLUMN_SEP` 常量迁入 `dialect.rs`（`lower.rs` 以 `pub use` 保持公开导出路径）。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_qualified_column_names`、`read_name_chain`、`note_name_chain`、`is_column_list_constraint`、`scan_create_table_column_names`、`scan_alter_table_column_names` 与流水线调用。
  - 扩展 parser 单测 `token_normalization_tests`：新增 `qualified_column_names_normalize_at_token_level` 覆盖 `CREATE TABLE t (db.tbl.a bigint, b int)`、点两侧空白与反引号部件、`ALTER TABLE … MODIFY COLUMN db.t.c`、`CHANGE a.b c.d`、表级约束起始不被误判、字符串字面量中的点分文本不受影响。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（156 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`（49 test binaries ok）；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`rewrite_alter_table_mixed_options` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 52. 修复记录（2027-01-02，AU-025 部分：`FOREIGN KEY` 表达式列 token 级规范化）

- **问题**：`rewrite_foreign_key_expression_columns` 以 `find_word` 在全文小写文本中查找 `foreign`/`key`（可能命中字符串字面量或注释），手写 `skip_ident_or_quoted`/括号配对与顶层逗号拆分，再把内层清单拼回 `", "` 文本；未命名外键回退名依赖字节偏移 `search`。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_foreign_key_expression_columns_tokens`，在 token 流上匹配未加引号 `FOREIGN`+`KEY`（字符串/注释由 tokenizer 区分），读取可选约束名 token（`Word`/双引号/单引号按原样保留引号语义）、定位 `(` 与其匹配 `)`；`rewrite_foreign_key_inner_tokens` 按顶层逗号切分键列区间，仅当存在非标识符键部时重建内层清单：标识符（单 token 的 `Word`/`Number` 且值仅含字母数字/`_`/`$`，保留原 token 与 Span）保持原样，表达式键部替换为单个 `_V$_<fk>_<pos>` 标识符 token（Span 取该键部首 token），逗号/空格分隔保留；全部为标识符时返回 `None` 不改动原 token；未命名外键回退 `fk_<token 索引>`。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_foreign_key_expression_columns` 与流水线调用；`find_word` 不再被使用，一并删除。
  - 扩展 parser 单测 `token_normalization_tests`：新增 `foreign_key_expression_columns_normalize_at_token_level` 覆盖表达式键列 `((cast(doc->'$[*]' as signed array)))` → `_V$_fk_user_id_0`、纯标识符/反引号混合清单保持原样、标识符与表达式混合清单、未命名外键回退名、字符串字面量中的 `FOREIGN KEY` 不受影响。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（157 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`（49 test binaries ok）；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`rewrite_alter_table_mixed_options` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 53. 修复记录（2027-01-02，AU-025 部分：`AS OF TIMESTAMP` token 级规范化）

- **问题**：`rewrite_as_of_timestamp` 与 `strip_set_txn_as_of` 两个前置文本改写器分别手写引号/注释状态机与 `AS OF` 表达式边界扫描，对 `FROM t AS OF TIMESTAMP <expr>` 原地拼接 `TIMESTAMP AS OF <expr>` 文本，并对 `SET TRANSACTION … AS OF TIMESTAMP <expr>` 二次裁剪文本；计数经 `ctx.pending_as_of_count` 传给 lowering。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_as_of_timestamp_tokens`，在 token 流上按 `;` 分段识别语句起始 `SET [SESSION|GLOBAL] TRANSACTION`；对 `AS` + `OF` + `TIMESTAMP` 未加引号关键字序列，`SET TRANSACTION` 语句内按 `as_of_expr_end_tokens`（支持 unary 符号、括号/字面量/变量/点分名/函数调用 primary 及 `±` 与 `INTERVAL <n> <unit>` 链）删除整个子句 token，其余语句改写为 `TIMESTAMP AS OF` 保留后续表达式原 token 与 Span；返回改写计数；`ParsedStatements` 增加 `as_of_count` 字段。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_as_of_timestamp`、`strip_set_txn_as_of` 与流水线调用；`parse_sql_with_context` 将 `parsed.as_of_count` 写入 `ctx.pending_as_of_count`（`extract_begin_as_of` 与共享 `scan_as_of_*` 仍保留用于 `START TRANSACTION` 原始操作数回传）。
  - 扩展 parser 单测 `token_normalization_tests`：新增 `as_of_timestamp_normalizes_at_token_level` 覆盖 `@a`、`NOW(6) - INTERVAL 0.05 SECOND` 与 `SET TRANSACTION READ ONLY AS OF TIMESTAMP …` 子句删除。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（158 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`（49 test binaries ok）；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`rewrite_mysql_paren_from`、`extract_begin_as_of` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 54. 修复记录（2027-01-02，AU-025 部分：`ALTER TABLE` 混合表选项 token 级规范化）

- **问题**：`rewrite_alter_table_mixed_options` 前置文本改写器手工按引号/括号状态机切分 `ALTER TABLE` spec 列表，再对每个项复用文本 `parse_alter_table_options` 与 `split_table_token`，把混在 DDL 子句中的表选项（`MODIFY COLUMN …, COMMENT = 'x', CHARSET = utf8mb4`）改写成 `SET (sealdb_alter_option_…)` 文本并重新拼接整条语句；仅当整段 SQL 以 `ALTER TABLE` 开头且单语句时生效，且与其它文本扫描重复做引号/逗号切分。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_alter_table_mixed_options_tokens`，在 token 流上按 `;` 分段、在语句起始识别未加引号 `ALTER` `TABLE` `[db.]table`，按顶层逗号（括号内逗号不切分）切出 spec 项，逐项调用 token 级 `parse_alter_table_options_tokens`（镜像文本解析语义：可选 `DEFAULT`、`CHARACTER SET`→`CHARSET`、可选 `=`、引号字符串/括号清单/裸 token 值，支持单个项内空白分隔的多个选项）；命中的选项项改写为内部 `SET (sealdb_alter_option_<lower(name)> = '<value>')` 标记（保留原值拼写与 Span），非选项项保留 trim 后的原 token；仅当至少两个 spec 且存在命中项时重建整条语句。
  - `ALTER_TABLE_OPTION_KEYWORDS` 迁入 `dialect.rs`（`lower.rs` 改为导入共享常量）。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_alter_table_mixed_options`、`split_table_token`、已无用的 `is_ident_char` 与流水线调用；`lower_alter_table_operation` 中标记来源注释同步更新（文本 `parse_alter_table_options` 保留供 `extract_alter_partitions` 整句选项快路径使用）。
  - 扩展 parser 单测 `token_normalization_tests`：新增 `alter_table_mixed_options_normalize_at_token_level` 覆盖混合 `MODIFY COLUMN` + `COMMENT` + `CHARSET`、单项多选项（`DEFAULT`/`CHARACTER SET`/`COLLATE`）、多语句作用域与字符串字面量内不误改。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（159 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`（49 test binaries ok）；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`rewrite_mysql_paren_from`、`extract_begin_as_of` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 55. 修复记录（2027-01-02，AU-025 部分：`((SELECT…) UNION [ALL] (SELECT…))` 派生表 token 级规范化）

- **问题**：`rewrite_mysql_union_derived_parens` 前置文本改写器手写三引号/反引号状态机与 `try_unwrap_union_derived`（基于 `skip_balanced`/`skip_ws_and_comments` 的文本切片）把 `((SELECT …) UNION [ALL|DISTINCT] (SELECT …))` 改写为 `(SELECT … union [all] SELECT …)` 并重拼字符串；其位置必须在 `rewrite_mysql_paren_from` 之前，否则后者会误拆外层派生表括号。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_mysql_union_derived_parens_tokens`，扫描 `(` token 并用 `matching_token_paren`/`next_non_trivia_token` 匹配 `((SELECT …) UNION [ALL|DISTINCT] (SELECT …))` 结构（两侧 arm 首 token 必须为未加引号 `SELECT`，arm2 之后再无非平凡 token 直到外层 `)`），仅移除 arm 冗余括号与操作符两侧注释/空白，arm 原 token 与 Span 保留，`UNION` token 原样复用；`DISTINCT` 丢弃。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_mysql_union_derived_parens`、`try_unwrap_union_derived` 与流水线调用；`rewrite_mysql_paren_from` 在 `FROM`/`JOIN` 括号组判断中新增 `top_level_union_keyword`（把原 `top_level_join_keyword` 抽成 `top_level_keyword(inner, keywords)` 共享），保持联合查询外层括号不被拆掉。
  - 扩展 parser 单测 `token_normalization_tests`：新增 `mysql_union_derived_parens_normalize_at_token_level` 覆盖 `FROM ((SELECT 4 AS a) UNION ALL (SELECT 33 AS a)) t`、`JOIN ((…) UNION (…))`、`UNION DISTINCT` 与字符串字面量不误改；更新既有 `unwraps_union_derived_arm_parens` 直接校验 `parse_sql`。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（160 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`（49 test binaries ok）；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`rewrite_mysql_paren_from`、`extract_begin_as_of` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 56. 修复记录（2027-01-02，AU-025 部分：`WITH [CASCADED|LOCAL] CHECK OPTION` token 级规范化）

- **问题**：`extract_view_check_option`/`strip_view_check_option` 两个前置文本改写器在原始文本上扫描 `CREATE ... VIEW` 语句（未处理引号/注释，`VIEW` 匹配可能命中字符串内文本），再对整条语句做大小写不敏感的后缀 `ends_with` 裁剪并重建文本，按语句序把 `Option<String>` 列表返回给 lowering。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_view_check_option_tokens`，按 `;` 分段在语句起始识别 `CREATE`，语句切片内出现未加引号 `VIEW` 即视为 `CREATE VIEW`（每个 `CREATE VIEW` 语句都追加一条结果，保持与 lowering 的顺序对齐）；`trailing_view_check_option` 用 token 反查尾部 `WITH [CASCADED|LOCAL] CHECK OPTION`（裸 `WITH CHECK OPTION` 记为 `CASCADED`），`strip_view_check_option_tokens` 删除该后缀 token 及前置空白（字符串/注释由 tokenizer 区分，注释后缀不匹配、交由 parser 报错）；`ParsedStatements` 增加 `view_check_options` 字段。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `extract_view_check_option`、`strip_view_check_option` 与流水线调用，lowering 改用 `parsed.view_check_options`。
  - 扩展 parser 单测 `token_normalization_tests`：新增 `view_check_option_normalizes_at_token_level` 覆盖 `LOCAL`、裸 `WITH CHECK OPTION`、多语句混合（有/无选项对齐）及字符串字面量内文本不误判。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（161 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`（49 test binaries ok）；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`rewrite_mysql_paren_from`、`extract_begin_as_of` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 57. 修复记录（2027-01-02，AU-025 部分：MySQL `/*!NNNNN … */` 版本注释与索引 `[IN]VISIBLE` token 级规范化）

- **问题**：`rewrite_mysql_version_comments` 以手写引号/反引号状态机把 `/*!NNNNN … */` 展开为纯文本，而 sqlparser 的 MySQL tokenizer 本身已支持 multiline comment hint 展开（`supports_multiline_comment_hints` + `tokenize_comment_hints`）；`strip_tidb_create_table_options` 中文本层面把 `[IN]VISIBLE` 改写为索引 `COMMENT` 标记，依赖版本注释先被展开，并用 `out_ends_with_alter_index_name` 手工排除 `ALTER INDEX`。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_index_visibility_tokens`（放在 `normalize_alter_spec_tokens` 之后，后者已把 `ALTER TABLE … ALTER INDEX … [IN]VISIBLE` 消费为标记）：未加引号 `INVISIBLE` 改写为 `COMMENT 'sealdb_invisible_index'`，`VISIBLE` 丢弃为空白 token；`INVISIBLE_INDEX_MARKER` 常量迁入 `dialect.rs` 共享。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_mysql_version_comments` 及流水线调用（版本注释交由 tokenizer 展开），删除 `strip_tidb_create_table_options` 中的 `invisible`/`visible` 文本分支、`out_ends_with_alter_index_name` 与本地标记常量；`lower.rs` 改为导入共享 `INVISIBLE_INDEX_MARKER`。
  - 扩展 parser 单测 `token_normalization_tests`：新增 `mysql_version_comments_expand_at_token_level` 覆盖 SELECT 内版本注释表达式、`/*!50100 PARTITION BY … */`、`/*!80000 INVISIBLE */`（含 PARTITION 组合）、裸 `CREATE UNIQUE INDEX … INVISIBLE` 与 `/*!80000 VISIBLE */`。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（162 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`（643 passed / 0 failed）；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`rewrite_mysql_paren_from`、`extract_begin_as_of` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 58. 修复记录（2027-01-02，AU-025 部分：`DEFINER = user@host` 账号 token 级规范化）

- **问题**：`quote_definer_accounts` 以手写引号/反引号/注释状态机在全文任意位置匹配 `DEFINER`（未限制语句与 token 边界），自行扫描 `=`、可选引号用户名/主机名与 `@`，再把未加引号账号拼回反引号文本；原因在于 MySQL tokenizer 会把 `user@host` 折叠成单个 `Word`、把 `` `user`@host `` 的 `@` 折进主机 `Word("@host")`，而 `user@%` 会在 `%` 前断开。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_definer_accounts_tokens`，在 token 流上仅匹配未加引号 `DEFINER` `=` 后的账号 token（字符串/注释由 tokenizer 区分）；递归处理折叠形态：单个含 `@` 的未加引号 `Word` 按 `@` 拆成 `用户`/`@`/`主机`，尾部 `@`（`user@'h'`、`user@%`）与折进主机词的 `@host`（`'user'@host`、`` `user`@host ``、`user @host`）补齐 `AtSign` token；未加引号账号部件统一转为反引号 `Word` 并保留 Span；连续无空白的主机片段（`127.0.0.1`、`%`）经 `definer_account_continuation` 拼接；`user @ host`、`'root'@'localhost'`、`` `root`@`%` `` 等已可直接解析的形态保持原 token。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `quote_definer_accounts`、`is_definer_account_byte` 与流水线调用。
  - 扩展 parser 单测 `token_normalization_tests`：新增 `definer_accounts_normalize_at_token_level` 覆盖引号/反引号/混合引号/未引号账号、点分 IP 主机、`%` 主机、`user @localhost`/`user @ host` 与字符串字面量中的 `DEFINER=a@b` 不受影响。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（163 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`（49 test binaries ok）；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`rewrite_mysql_paren_from`、`extract_begin_as_of` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 59. 修复记录（2027-01-02，AU-025 部分：MySQL 括表引用 `FROM/JOIN (…)` token 级规范化）

- **问题**：`rewrite_mysql_paren_from` 以手写引号/反引号状态机遍历全文，在 `FROM`/`JOIN` 后用 `skip_balanced`/`skip_ws_and_comments` 文本切片判断派生表（`SELECT`/`WITH`/`VALUES`/`TABLE`/顶层 `UNION`）与顶层 `JOIN`/`STRAIGHT_JOIN`，再用 `cross_join_comma_list` 把括号内顶层逗号重拼为 `CROSS JOIN` 文本；`previous_word_is_for`、`follows_join_keyword` 与 `top_level_keyword` 均重复做词法与注释扫描。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_mysql_paren_from_tokens`（位于 `normalize_mysql_union_derived_parens_tokens` 之后），仅匹配未加引号 `FROM`/`JOIN` token：`FROM` 后连续括号组按 `paren_inner_is_derived`（首非空白 token 为 `SELECT`/`WITH`/`VALUES`/`TABLE` 或顶层 `UNION`）保留派生表括号、`paren_inner_has_top_level_join` 保留嵌套 join 分组并继续扫描内部；`JOIN` 后的括号组同样跳过派生表并排除 `FOR JOIN` 索引提示（前一非空白 token 为 `FOR`）；非派生单表去除括号，`follows_join_keyword_tokens` 为真且存在顶层逗号时以 `cross_join_comma_list_tokens` 将逗号 token 替换为 `CROSS`/`JOIN` token（保留原 Span）并保留括号；字符串/注释/引号标识符由 tokenizer 区分，原 token 与 Span 保留。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_mysql_paren_from`、`previous_word_is_for`、`follows_join_keyword`、`top_level_keyword`、`top_level_join_keyword`、`top_level_union_keyword`、`cross_join_comma_list` 与流水线调用；同步更新 `lower_table_with_joins` 的注释指向 token 级遍历。
  - 扩展 parser 单测 `token_normalization_tests`：新增 `mysql_paren_from_normalizes_at_token_level` 覆盖 `FROM (t)`、括号内逗号表列、嵌套 join、`FROM (t0) JOIN/LEFT JOIN`、`(t3, t4) LEFT JOIN (t1, t2)`、`JOIN (t2)`、`USE INDEX FOR JOIN (idx)`、`EXTRACT(… FROM (d))`、联合派生表、派生表括号保留与字符串字面量不误改。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（164 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`（49 test binaries ok）；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`rewrite_numeric_prefixed_identifiers`、TiDB `/*T![...] ... */` 注释展开器、`extract_*` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 60. 修复记录（2027-01-02，AU-025 部分：TiDB `/*T![...] ... */` 注释提示 token 级展开）

- **问题**：三个前置文本状态机分别以手写引号/反引号/注释扫描处理 TiDB 方言注释：`rewrite_tidb_clustered_comment` 把 `/*T![clustered_index] … */` 展开为 `CLUSTERED`/`NONCLUSTERED` 文本（其 body 判断 `nonclustered` 仅小写化后 `contains`），`rewrite_tidb_global_index_comment` 把 `/*T![global_index] GLOBAL */` 展开为裸 `GLOBAL` 文本再交 `strip_tidb_create_table_options` 转成 `COMMENT 'sealdb_global_index'`，`expand_tidb_auto_random_comments` 把 `/*T![auto_rand] … */` 的 body 拼回文本（增加/缩短后续偏移）；`clustered_index` 注释自身的合法性仅靠先展开文本后的 strip 词法检查（且与原始文本校验重复）。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `expand_tidb_comment_hints_tokens`，作为 `parse_sql_statements` 在单次 `Tokenizer` 之后的第一个 token pass 扫描 `Whitespace::MultiLineComment`，经 `split_tidb_comment_hint` 解析 `T![flag] body`（flag 大小写不敏感）：
    - `clustered_index` → 依据 body 小写是否含 `nonclustered` 发出 `NONCLUSTERED`/`CLUSTERED` word token（Span 取注释 Span），随后由既有 `normalize_primary_key_clustered_tokens` 消费；
    - `global_index` → 前一非 trivia token 为 `)`/`KEY`/`CLUSTERED`/`NONCLUSTERED` 时直接发出 `COMMENT 'sealdb_global_index'` 标记 token，否则保留 `GLOBAL` word token（裸 `GLOBAL` 仍由 strip 文本路径处理）；`GLOBAL_INDEX_MARKER` 常量迁入 `dialect.rs` 共享；
    - `auto_rand` → 用同一 `TiDBDialect`（`with_unescape(true)`）重新 tokenize 去空白 body，`map_hint_location` 把相对行/列映射回注释内绝对 Span（多行按行递增），tokenizer 错误位置同样映射；空 body 保持原注释。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_tidb_clustered_comment`、`rewrite_tidb_global_index_comment`、`expand_tidb_auto_random_comments` 及流水线调用（同步清理残留的 MySQL 版本注释 doc 注释，`/*T![affinity]` 文本展开暂留待随表选项提取器迁移）；`validate_clustered_in_table_body` 在块注释分支识别 `/*T![clustered_index]` 并复用抽出的 `validate_clustered_item`，保持二级索引 8200 / 外键与列 1064 的错误码与报错位置；`strip_tidb_create_table_options` 的裸 `GLOBAL` 分支新增 `trim_trailing_ws_and_comments` 穿透尾随块注释判断索引形态（clustered 注释不再展开为文本后，`PRIMARY KEY (b) /*T![clustered_index] … */ GLOBAL` 仍记录全局/聚簇组合标记）。
  - 扩展 parser 单测 `token_normalization_tests`：新增 `tidb_t_comment_hints_expand_at_token_level` 覆盖 clustered/nonclustered 注释（含大小写）、列级内联主键、`global_index` 注释（含 clustered 后缀后接 global 组合）、裸 `GLOBAL` 兼容（含 clustered 注释后的裸 `GLOBAL` 与聚簇+全局组合标记）、`auto_rand` 裸/单参数/双参数、以及字符串字面量内同形文本不受影响。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（165 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`（49 test binaries ok）；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`（首轮发现裸 `GLOBAL` 回归后修复并单测 `globalindex/misc` 转绿）；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`rewrite_numeric_prefixed_identifiers`、`rewrite_tidb_affinity_comment`、`extract_*` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 61. 修复记录（2027-01-02，AU-025 部分：数字前缀标识符 token 级规范化）

- **问题**：`rewrite_numeric_prefixed_identifiers` 前置文本状态机在字节层面处理 MySQL/TiDB 数字开头标识符（`1e`/`99e`、`t.1e`、`123abc`、`1_000`），并特判 `.78$123`（sqlparser 会折成单个 `Word`）、`0x1g`/`0b102` 等非法数字字面量、指数（`1e5x`）、尾随指数符号（`1e+1`/`1e+x`）与函数调用（`1e(...)`），自行复制字符串/反引号/注释；每次解析全文重写并生成新 `String`。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_numeric_prefixed_identifiers_tokens`（作为 `parse_sql_statements` token 流第二个 pass，紧随 TiDB T-comment 展开）：
    - `.78$123` 折叠 `Word` 按边界拆回 `Number(".78")` + `Word("$123")`（保留 Span 列偏移）；
    - `t.1e`（`Period` 前为字母/`_`/引号标识符）把数字开头的连续 token 合并为反引号标识符；`t.1e+1` 这类被 tokenizer 折进指数的 `Word` 只引用标识前缀并用同一 dialect 重新 tokenize 后缀（Span 映射）；
    - 语句边界处数字开头的 `Word`/`Number`+`Word`/`0x…`+`Word`（如 `1e`、`99e`、`1e5x`、`0x1g`）合并后按原判定规则处理：`0x`/`0b` 合法字面量、纯指数与尾随指数符号保持原 token，数字开头后接 `(` 的函数调用保持原 token，其余改写为反引号 `Word`（保留合并 Span）；
    - 原有顶层数字/小数（`1.5`、`1e+1`、`0x1f`、`X'1f'`）与字符串/注释因 tokenizer 已区分而不再需要文本扫描跳过逻辑。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_numeric_prefixed_identifiers` 与流水线调用；`rewrite_tidb_affinity_comment` 入参直接使用原始 `sql`；保留 `reject_dot_numeric_alias_trailing` 原始文本校验。
  - 扩展 parser 单测 `token_normalization_tests`：新增 `numeric_prefixed_identifiers_normalize_at_token_level` 覆盖 `1e`/`99e`/`123abc`、`99e+r10`、`.78$123`、`t.1e`、非法 `.78$421+1` 1064 及 `1e+1`/`0x1f`/`0b101`/`.5e10` 不受影响。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy -p sealdb-parser --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（166 passed）；`./tests/integrationtest/run-tests.sh -s memory -t expression/issues` → PASS；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`（49 test binaries ok）；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`rewrite_tidb_affinity_comment`、`extract_*` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 62. 修复记录（2027-01-02，AU-025 部分：TiDB `AFFINITY` 表选项 token 级规范化）

- **问题**：`rewrite_tidb_affinity_comment` 前置文本状态机在解析前全局展开 `/*T![affinity] AFFINITY='…' */` 注释；`CREATE TABLE` 的 `AFFINITY [=] '…'` 由 `extract_create_table_ttl` 文本扫描器剥离并回传槽位，`ALTER TABLE t AFFINITY [=] '…'` 由 `extract_alter_partitions` 的文本分支剥离并生成 `AlterPartOp::Affinity`；三处均需自行复制字符串/注释并在每次解析重写全文。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：
    - `expand_tidb_comment_hints_tokens` 新增 `affinity` 标志，与 `auto_rand` 共用抽出的 `expand_hint_body_tokens`，用同一 dialect 重新 tokenize 注释体并按行列映射 Span（`AFFINITY='…'` 直接成为真实 token）；
    - 新增 `normalize_affinity_options_tokens`（位于数字前缀标识符规范化之后）：按 `;` 语句起始匹配 `CREATE [GLOBAL] [TEMPORARY] TABLE [IF NOT EXISTS] <name> (`，剥离列定义后的顶层 `AFFINITY [=] '<value>'` 选项（重复选项保留最后值）并把每个 CREATE TABLE 的 affinity 写入 `ParsedStatements.create_affinities`；对 `ALTER TABLE` 顶层 spec 起始的 `AFFINITY [=] '<value>'` 改写为 `SET (sealdb_alter_affinity = '<value>')`（`ALTER_AFFINITY_MARKER`）；字符串/注释由 tokenizer 区分，不再需要文本跳过逻辑；
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_tidb_affinity_comment` 与流水线调用；`extract_create_table_ttl` 仅保留 TTL 提取（`CreateTableOptions = (String, Vec<Option<TtlInfo>>)`），移除 affinity 分支与槽位；`extract_alter_partitions` 删除 affinity 文本分支、`AlterPartOp::Affinity` 变体及 lowering 分支；`parse_sql_with_context` 改从 `parsed.create_affinities` 取 CREATE TABLE affinity；`lower_alter_spec` 的 `SetOptionsParens` 新增 `ALTER_AFFINITY_MARKER` 分支返回 `AlterTableSpec::SetAffinity`。
  - 扩展 parser 单测 `token_normalization_tests`：新增 `affinity_options_normalize_at_token_level`，覆盖裸/注释形式 CREATE（含临时表）、ALTER 裸/注释形式产生 `SetAffinity`，以及字符串字面量内同形文本不被改写。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy -p sealdb-parser --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（167 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`（49 test binaries ok）；`./tests/integrationtest/run-tests.sh -s memory -t ddl/affinity` → `PASS: memory=1 tikv=0 skipped=254`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`extract_*` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 63. 修复记录（2027-01-02，AU-025 部分：`START TRANSACTION|BEGIN … AS OF TIMESTAMP` token 级规范化）

- **问题**：`extract_begin_as_of` 在解析前对全文做逐字节扫描，遇到语句起始为 `START TRANSACTION`/`START TRAN`/`BEGIN` 时复制整段 SQL（自行跳过引号与注释）并手工扫描 `AS OF TIMESTAMP <expr>`，同时携带 `scan_quoted_end`/`scan_comment_end`/`scan_as_of_expr_end`/`scan_as_of_primary` 一整套字节级辅助；且扫描范围覆盖全文（不区分语句边界），仅靠 trimming 恢复 SQL。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：
    - 扩展 `normalize_as_of_timestamp_tokens` 签名接收原始 `sql`：按 `;` 分段识别语句起始 `BEGIN` 与 `START TRANSACTION`/`START TRAN`（未加引号 token），每个事务起始语句在 `begin_as_of: Vec<Option<String>>` 中占一个槽位；该语句内遇到 `AS OF TIMESTAMP <expr>` 时用现有 `as_of_expr_end_tokens` 定位操作数 token 区间并删除子句，再用 token Span 的 `Location` 反查原始 SQL 文本（`location_byte_offset`/`token_range_source_text`）写入槽位（支持多行与 `± INTERVAL` 运算链）；
    - `ParsedStatements` 新增 `pub begin_as_of: Vec<Option<String>>`，随 token 规范化结果一并返回。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `extract_begin_as_of` 与流水线调用，以及 `scan_quoted_end`/`scan_comment_end`/`scan_as_of_expr_end`/`scan_as_of_primary` 四个字节级辅助；`parse_sql_with_context` 改从 `parsed.begin_as_of` 顺序消费并回填 `BeginStmt::as_of_ts`（无子句时 `None`）。
  - 扩展 parser 单测 `as_of_timestamp_normalizes_at_token_level`：覆盖 `START TRANSACTION READ ONLY AS OF TIMESTAMP`、`BEGIN AS OF TIMESTAMP NOW(6) - INTERVAL …`、普通 `START TRANSACTION` 无操作数、多行操作数 `@ts`。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy -p sealdb-parser --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（167 passed）；`cargo test -p sealdb-session --lib stale`（1 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`（49 test binaries ok）；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`extract_*` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 64. 修复记录（2027-01-02，AU-025 部分：TiDB `CREATE TABLE … PLACEMENT POLICY` token 级规范化）

- **问题**：`extract_create_table_placement` 在解析前逐字节扫全文，遇到语句起始 `CREATE [GLOBAL] [TEMPORARY] TABLE` 时截取整条语句交 `strip_placement_from_create` 再扫描，自行处理引号字符串/反引号标识符并手工跳过 `PLACEMENT POLICY [=]`；每次解析复制并重写全文，且匹配不区分括号深度与语句 token 边界（字符串/注释外的误匹配风险）。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_create_table_placement_tokens` token pass（位于数字前缀标识符规范化之后），按 `;` 分段识别语句起始未加引号 `CREATE [GLOBAL] [TEMPORARY] TABLE`，为每个 `CREATE TABLE` 语句在 `create_placement: Vec<Option<String>>` 占一槽位；仅在括号深度 0 匹配未加引号 `PLACEMENT POLICY`、可选 `=` 及 `SingleQuotedString`/`DoubleQuotedString`/`Word`/`Number` 值 token，删除 `PLACEMENT` 至值 token 的区间并记录策略值（重复出现保留最后值）；字符串、注释与引号标识符由 tokenizer 区分，其余 token 原样保留。
  - `ParsedStatements` 新增 `pub create_placement: Vec<Option<String>>`，随 token 规范化结果返回。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `extract_create_table_placement`、`strip_placement_from_create` 文本扫描器与流水线调用；`parse_sql_with_context` 改从 `parsed.create_placement` 顺序消费并回填 `TableInfo.placement_policy`。
  - 新增 parser 单测 `create_table_placement_normalizes_at_token_level`：覆盖引号/裸标识符/`=`/`GLOBAL TEMPORARY`、无子句、restore 去除子句、多语句槽位对齐与字符串字面量不误改。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy -p sealdb-parser --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（168 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`extract_*` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 65. 修复记录（2027-01-02，AU-025 部分：TiDB/MySQL `CREATE TABLE … CHECK (expr) [NOT] ENFORCED` token 级规范化）

- **问题**：`extract_create_table_checks` 在解析前逐字节扫全文，遇到 `CREATE [GLOBAL] [TEMPORARY] TABLE` 时截取整条语句，交 `strip_checks_from_create`/`strip_checks_from_def`/`trailing_constraint`/`column_def_name`/`split_create_column_list`/`split_top_level_comma_spans` 这一整套文本扫描器按引号/括号状态机剥离列级与表级 `CHECK` 约束；每次解析复制并重写全文，且 `CHECK` 关键字匹配与逗号切分不依赖 token 边界。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_create_table_checks_tokens` token pass（位于 `CREATE TABLE PLACEMENT POLICY` 规范化之后）：按 `;` 分段识别语句起始未加引号 `CREATE [GLOBAL] [TEMPORARY] TABLE`，经 `create_table_affinity_open` 定位列定义括号并在括号深度 1 按顶层逗号切分定义；逐定义剥离 `[CONSTRAINT [name]] CHECK (expr) [NOT] ENFORCED`（表达式文本经 `token_range_source_text` 从原 SQL 反查，保留原始拼写），记录 `CheckDef { name, expr, enforced, column }`（列级约束记录列名、表级约束 `column = None`）；`CHECK`-only 表级定义整项删除，列级定义保留其余列属性 token 并重建列清单；每个 `CREATE TABLE` 语句在 `ParsedStatements.create_checks: Vec<Vec<CheckDef>>` 占一槽位；字符串、注释与引号标识符由 tokenizer 区分。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `extract_create_table_checks`、`strip_checks_from_create`、`strip_checks_from_def`、`starts_table_constraint`、`split_create_column_list`、`trailing_constraint`、`column_def_name`、`split_top_level_comma_spans` 文本扫描器与流水线调用；`parse_sql_with_context` 改从 `parsed.create_checks` 顺序消费并回填 `TableInfo.checks`。
  - 新增 parser 单测 `create_table_checks_normalize_at_token_level`：覆盖列级匿名/表级命名 `NOT ENFORCED` 约束、`CHECK`-only 表级定义删除、多语句槽位对齐与字符串字面量内同形文本不误改。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser`（169 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`extract_*` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 66. 修复记录（2027-01-02，AU-025 部分：`PREPARE … FROM` token 级规范化）

- **问题**：`extract_prepare_from` 在解析前逐字节扫全文，匹配任意位置出现的 `PREPARE`（不区分语句起始/字符串/注释上下文），自行读取名称与 `FROM` 值（`@var[.part]` 或带 MySQL 转义/双写引号的字符串字面量），再把整条语句重写为 `PREPARE <name> AS SELECT 1` 并按命中顺序记录值；且只为 FROM 形式记录槽位，混合 `PREPARE a AS …; PREPARE b FROM …` 时 lowering 顺序消费会错配。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `rewrite_prepare_from_statements` token pass，在剩余文本级 pre-parse 提取器之前对 SQL 做一次 tokenizer 扫描：按 `;` 分段仅在语句起始识别未加引号 `PREPARE`，token 级读取名称（`Word` 或字符串转反引号标识符）、`FROM` 与值 token——字符串字面量直接取 tokenizer 去转义后的值，`@var`/`@db.var` 与裸词经 `token_range_source_text` 保留原始拼写；命中时经字节偏移把 `PREPARE` 到值末尾重写为 `PREPARE <name> AS SELECT 1`（嵌入字符串中的 SQL 不再被后续文本提取器当作外层 DDL 扫描），并为每个语句起始 `PREPARE` 在返回的 `Vec<Option<String>>` 占一槽位（普通 `AS` 形式记 `None`，修正混合形式槽位错配）；字符串/注释与引号标识符由 tokenizer 区分。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `extract_prepare_from`、`take_prepare_from_value`、`take_ident`、已无用的 `take_explain_format` 文本扫描器与流水线调用；`parse_sql_with_context` 在 `extract_create_table_partitions` 等剩余文本提取器之前调用 `rewrite_prepare_from_statements`，顺序消费返回槽位并回填 `PrepareStmt.sql`。
  - 新增 parser 单测 `prepare_from_normalizes_at_token_level`：覆盖双写引号字符串去转义、`@var`/`@db.var` 用户变量、混合 `AS`/`FROM` 槽位对齐与字符串字面量内 `PREPARE … FROM` 文本不误改。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser`（170 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`extract_*` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 67. 修复记录（2027-01-02，AU-025 部分：TiDB `ANALYZE TABLE` 扩展 token 级规范化）

- **问题**：`extract_analyze_index` 在解析前逐字节扫全文，匹配任意位置出现的 `ANALYZE`（不区分语句起始/字符串/注释上下文），遇 `INCREMENTAL` 直接报 1105，遇 `TABLE` 则手工解析表名列表、`PARTITION`/`INDEX`/`ALL COLUMNS`/`COLUMNS`/`WITH n BUCKETS|TOPN`，把每条语句重写为 `ANALYZE TABLE <first_table> [PARTITION (…)]` 并按命中顺序返回附加信息；同时需要自行维护表名/标识符/引号/逗号切分，且每次解析复制并重写全文。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_analyze_table_tokens` token pass（紧随数字前缀标识符规范化），按 `;` 分段仅在语句起始识别未加引号 `ANALYZE`：识别可选 `INCREMENTAL`（从 token 流移除并置 `ParsedStatements.analyze_incremental`，由 lowering 报 TiDB v7.5 移除错误 1105）；对 `ANALYZE TABLE` 解析多表列表（限定/反引号/引号名）、`PARTITION` 名称列表（保留原 token 并在两侧插入 `(`/`)` 以匹配 sqlparser 文法）、`INDEX` 名称列表、`ALL COLUMNS`/`COLUMNS` 与 `WITH <n> BUCKETS|TOPN`（逗号分隔、任意顺序，畸形列表保留原 token 交 parser 报错）；输出 token 仅保留首表与规范化分区的 `ANALYZE TABLE` 形式，其余选项记入 `AnalyzeTableExtras = Vec<Option<(indexes, tables, columns, buckets, topn)>>`，并为每个 `ANALYZE TABLE` 语句占一槽位；字符串、注释与引号标识符由 tokenizer 区分。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `extract_analyze_index`、`read_analyze_options`、`read_analyze_name_list`、`push_analyze_head` 文本扫描器及流水线调用；`parse_sql_with_context` 改从 `parsed.analyze_extras` 顺序消费回填 `AnalyzeTableStmt` 的 indexes/columns/bucket/topn 与多表列表，并在 `parsed.analyze_incremental` 时返回 1105。
  - 新增 parser 单测 `analyze_table_extensions_normalize_at_token_level`：覆盖完整选项组合、`PARTITION`/`INDEX`/`COLUMNS`、多表 `ALL COLUMNS`、空 INDEX 列表、多语句槽位对齐、`ANALYZE INCREMENTAL` 1105 与字符串字面量内同形文本不误改。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy -p sealdb-parser --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（171 passed）；`./tests/integrationtest/run-tests.sh -s memory -t executor/analyze`、`-t globalindex/analyze` → PASS；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`extract_*` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 68. 修复记录（2027-01-02，AU-025 部分：MySQL `LOAD DATA [LOCAL] INFILE` token 级规范化）

- **问题**：`extract_load_data` 在解析前逐字节扫全文，匹配任意位置出现的 `LOAD DATA`（不区分语句起始/字符串/注释上下文），手工解析 `[LOCAL] INFILE` 路径字符串（`read_sql_string` 自带去转义）、可选 `REPLACE|IGNORE`、`INTO TABLE`、限定表名、`FIELDS|COLUMNS TERMINATED BY`、`LINES TERMINATED BY`、`IGNORE n [LINES|ROWS]` 与括号列清单，再把整条语句重写为 `SET NAMES '__sealdb_load__'` 占用位；每次解析复制并重写全文，且复用序列 DDL 的 `read_qualified_name`/`read_signed_number` 产生错位错误文案。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_load_data_tokens` token pass（紧随数字前缀标识符规范化）：按 `;` 分段仅在语句起始识别未加引号 `LOAD DATA`：解析 `[LOCAL] INFILE <string>`（字符串值直接取 tokenizer 去转义结果）、可选 `REPLACE|IGNORE`、`INTO TABLE [db.]table`、`FIELDS|COLUMNS TERMINATED BY`、`LINES TERMINATED BY`、`IGNORE <signed n> [LINES|ROWS]` 与括号列清单（支持反引号/引号列名）；将已消费 token 区间替换为 `SET NAMES '__sealdb_load__'` 占位 token，并把字段记入 `ParsedStatements.load_extras: Vec<Option<LoadDataExtra>>`；畸形 LOAD DATA 保留原错误码/文案（1064 `LOAD DATA missing INTO TABLE`/`expected string literal`/`IGNORE lines must be >= 0`/`LOAD DATA column list`、1235 `LOAD DATA FIELDS|LINES option`），记录在 `ParsedStatements.load_data_error` 并由 `parse_sql_statements` 早退（`ParsedStatements` 增加 `#[derive(Default)]`）供 lowering 优先返回；字符串/注释/引号标识符由 tokenizer 区分，顺带消除字符串字面量内 `LOAD DATA` 的误匹配。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `extract_load_data`、`unescape_sql_string` 文本扫描器与流水线调用；`parse_sql_with_context` 在解析后检查 `parsed.load_data_error`（先于 `analyze_incremental`），并在 `__sealdb_load__` 占位处从 `parsed.load_extras` 顺序消费并构造 `Statement::LoadData(LoadDataStmt { … })`。
  - 新增 parser 单测 `load_data_extensions_normalize_at_token_level`：覆盖 `LOCAL`/`REPLACE`/schema 限定表/`COLUMNS`/`LINES`/`IGNORE n ROWS`/反引号列清单、多语句槽位对齐、字符串字面量内同形文本不误改与缺失 `INTO TABLE` 的 1064 错误。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy -p sealdb-parser --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（172 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`extract_*` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 69. 修复记录（2027-01-02，AU-025 部分：`CREATE/ALTER/DROP/SHOW CREATE SEQUENCE` token 级规范化）

- **问题**：`extract_sequence_ddl` 在解析前逐字节扫全文并按字符偏移匹配 `SHOW CREATE SEQUENCE`/`CREATE SEQUENCE`/`DROP SEQUENCE`/`ALTER SEQUENCE`（不区分语句起始、字符串与注释上下文，`SELECT 'CREATE SEQUENCE x'` 会误改写），手工解析限定名（`read_qualified_name` 自带引号扫描且与 `LOAD DATA` 共用导致错误文案耦合）、`IF [NOT] EXISTS`、`DROP` 多名称列表、`CREATE|ALTER` 序列选项尾部（`read_signed_number`/`skip_sequence_eq`/`read_sequence_string`/`skip_sequence_table_option_tail`/`skip_balanced_parens` 一整套字节扫描辅助），再把整条语句重写为 `SET NAMES '__sealdb_seq__'` 占位；每次解析复制并重写全文。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_sequence_ddl_tokens` token pass（位于数字前缀标识符规范化之后、`LOAD DATA` 规范化之前）：按 `;` 分段仅在语句起始识别未加引号 `SHOW CREATE SEQUENCE`/`CREATE SEQUENCE`/`DROP SEQUENCE`/`ALTER SEQUENCE`；token 级解析限定名（复用抽出的 `parse_qualified_name_tokens`）、`IF [NOT] EXISTS`、`DROP` 逗号多名称、序列选项尾部 `INCREMENT [BY] [=] n`/`MINVALUE`/`MAXVALUE`/`START [WITH]`/`CACHE`/`COMMENT [=] '…'`（支持 `_charset'…'` 引入符，字符串取 tokenizer 去转义值）/`NO[CYCLE]`/`NO MINVALUE|MAXVALUE|CACHE|CYCLE`/`RESTART [WITH n]`（复用 `parse_signed_number_tokens`，含旧扫描器的尾随 `CREATE TABLE` 选项宽松解析，覆盖 `ENGINE=InnoDB`、`DEFAULT CHARSET`、括号值与限定标识符值）；将消费区间替换为 `SET NAMES '__sealdb_seq__'` 占位 token（抽出共享 `set_names_placeholder_tokens`），并把 `ShowCreate`/`Create`/`Drop`/`Alter` 结构化附加信息写入 `ParsedStatements.sequence_ddl_extras`；错误记录在 `ParsedStatements.sequence_ddl_error` 并由 `parse_sql_statements` 早退；字符串/注释/引号标识符由 tokenizer 区分。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `extract_sequence_ddl`、`read_qualified_name`、`parse_sequence_option_tail`、`skip_sequence_table_option_tail`、`skip_balanced_parens`、`skip_sequence_eq`、`read_sequence_string`、`read_signed_number` 文本扫描器与流水线调用；`parse_sql_with_context` 检查 `parsed.sequence_ddl_error`，并在 `__sealdb_seq__` 占位处从 `parsed.sequence_ddl_extras` 顺序消费构造 `ShowStmt`/`CreateSequenceStmt`/`DropSequenceStmt`/`AlterSequenceStmt`；清理无用的 `SequenceOptionSet` 导入。
  - 新增 parser 单测 `sequence_ddl_normalizes_at_token_level`：覆盖 `CREATE SEQUENCE IF NOT EXISTS … ENGINE=InnoDB`、`ALTER SEQUENCE … INCREMENT = 2 RESTART WITH 5`、`NO CYCLE`、`DROP SEQUENCE IF EXISTS a.b, c`、`SHOW CREATE SEQUENCE db1.s`、字符串字面量内同形文本不误改与 `CREATE SEQUENCE ;` 1064 错误。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy -p sealdb-parser --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（173 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory -t ddl/sequence`、`-t session/temporary_table`、`-t executor/show` → PASS；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`extract_*` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 70. 修复记录（2027-01-02，AU-025 部分：TiDB `CREATE/DROP/SET BINDING` token 级规范化）

- **问题**：`extract_binding_ddl` 在解析前逐字节扫全文，匹配任意位置出现的 `CREATE`/`SET`/`DROP`（不区分语句起始、字符串与注释上下文），手工解析 `[GLOBAL|SESSION]` 作用域、`FROM HISTORY USING PLAN DIGEST '…'` 摘要、`FOR <sql> USING <sql>`（`take_sql_until_keyword`/`take_sql_until_semicolon` 自行跳引号扫描）与 `SET BINDING ENABLED|DISABLED FOR <sql>`，再把整条语句重写为 `SET NAMES '__sealdb_binding__'` 占位；`take_string_literal` 对摘要形式会顺带吞掉尾随空格与分号，`take_sql_until_keyword` 仅在引号外按字节匹配 `USING`，每次解析复制并重写全文。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `rewrite_binding_ddl` token pass 与 `BindingDdlExtra`（`Create`/`Set`/`Drop`）：在旧提取器位置（`extract_misc_allowlist` 等剩余文本提取器之前）对 SQL 做一次 tokenizer 扫描，按 `;` 分段仅在语句起始识别未加引号 `CREATE|DROP [GLOBAL|SESSION] BINDING` 与 `SET BINDING ENABLED|DISABLED FOR`；token 级解析 `FROM HISTORY USING PLAN DIGEST <string>`、`FOR <original> USING <bind>`（原/绑定 SQL 经 `token_range_source_text` 从原 SQL 反查，保留原始拼写与注释，字面量内 `USING` 不再误判）、`DROP … FOR SQL DIGEST <string>` 与 `DROP … FOR <original> [USING …]`；经字节偏移把消费区间重写为 `SET NAMES '__sealdb_binding__'`（保留尾随分号，修正摘要形式丢分号问题），畸形语句按原 1235 unsupported 文案返回；不含 `binding` 的 SQL 直接跳过 tokenizer。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `extract_binding_ddl`、`skip_binding_scope`、`parse_create_binding`、`parse_drop_binding`、`take_string_literal`、`take_sql_until_keyword`、`take_sql_until_semicolon` 文本扫描器与流水线调用；`parse_sql_with_context` 改为调用 `rewrite_binding_ddl`，在 `__sealdb_binding__` 占位处从 `BindingDdlExtra` 构造 `CreateBindingStmt`/`SetBindingStmt`/`DropBindingStmt`。
  - 新增 parser 单测 `binding_ddl_normalizes_at_token_level`：覆盖 `CREATE GLOBAL BINDING … USING`（含原 SQL 字符串中的 `'USING'`）、`SET BINDING DISABLED FOR`、`CREATE SESSION BINDING FROM HISTORY USING PLAN DIGEST`、`DROP BINDING FOR SQL DIGEST`、`DROP GLOBAL BINDING FOR … USING`、多语句分号保留与字符串字面量内同形文本不误改。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy -p sealdb-parser --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（174 passed）；`./tests/integrationtest/run-tests.sh -s memory -t bindinfo/bind`、`-t bindinfo/temptable`、`-t infoschema/cluster_tables` → PASS；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`extract_*` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 71. 修复记录（2027-01-02，AU-025 部分：`GRANT … IDENTIFIED BY|REQUIRE|WITH GRANT OPTION` token 级规范化）

- **问题**：`extract_grant_auth_suffix` 在解析前逐字节扫全文，匹配任意位置出现的 `GRANT`（仅粗略排除紧跟 `SHOW`），手工用 `statement_end`/`scan_grant_suffix` 跳过引号找语句尾与 `TO` 后的 `IDENTIFIED`/`REQUIRE` 起点，再用 `parse_grant_auth_suffix`/`read_quoted_or_ident` 拼接拆分 `IDENTIFIED BY [PASSWORD]`、`REQUIRE …` 与 `WITH GRANT OPTION`，最后按字节裁剪后缀并重拼 `WITH GRANT OPTION`；重复执行全文扫描和字符串复制，错误定位依赖字节下标。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `rewrite_grant_auth_suffix` token pass（位于旧提取器位置、`extract_role_grants` 之前，保持先剥后缀再交给角色/动态权限文本提取器的顺序）：对含 `grant` 子串的 SQL 做一次 tokenizer 扫描，按 `;` 分段仅在语句起始识别未加引号 `GRANT`，token 级扫描 `ON`/`TO` 后的 `IDENTIFIED`/`REQUIRE` 后缀起点；`parse_grant_auth_suffix_tokens` 与 `parse_require_clause_tokens` 在 token 层解析 `IDENTIFIED BY [PASSWORD] <string|ident>`、`REQUIRE {NONE|SSL|X509|ISSUER|SUBJECT|CIPHER}`（保留重复/非法 X509/cipher 的 1105 与 `IDENTIFIED without BY` unsupported 错误）和 `WITH GRANT OPTION`，畸形尾随 token 按原 1064 文案定位（`unexpected_grant_suffix_error`）；经字节偏移删除源后缀及前置空白并仅在有 `WITH GRANT OPTION` 时重拼规范形式，返回每 privilege grant 的 `GrantAuthSuffix` 槽位（无后缀记 `None`，`GRANT role TO user` 不占槽位）；`SUPPORTED_CIPHERS`/`valid_x509_name` 迁入 `dialect.rs` 共享。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `extract_grant_auth_suffix`、`statement_end`、`scan_grant_suffix`、`parse_grant_auth_suffix`、`preceded_by_keyword` 与本地 `GrantAuthSuffix` 类型别名的文本扫描逻辑；流水线改为调用 `rewrite_grant_auth_suffix`，lowering 继续按 `GrantAuthSuffix` 槽位回填 `grant.auth`/`grant.require`。
  - 新增 parser 单测 `grant_auth_suffix_rewrites_at_token_level`：覆盖 `IDENTIFIED BY … REQUIRE SSL WITH GRANT OPTION`、两词权限 `SHOW VIEW` + `REQUIRE issuer … AND subject …`、无后缀普通 `GRANT`、`GRANT role TO user` 槽位对齐与字符串字面量内 `GRANT` 不误改。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（175 passed）；`./tests/integrationtest/run-tests.sh -s memory -t executor/grant`、`-t privilege/privileges` → PASS；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`extract_*` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 72. 修复记录（2027-01-02，AU-025 部分：`GRANT/REVOKE role`、动态/表级权限与 `SET DEFAULT ROLE` token 级规范化）

- **问题**：`extract_role_grants` 在解析前逐字节扫全文，匹配任意位置（含字符串字面量与注释内）出现的 `SET`/`GRANT`/`REVOKE`，再手工用 `skip_ws`/`keyword_at`/引号与括号深度扫描解析 `SET DEFAULT ROLE`、角色 `GRANT/REVOKE`、动态权限 `ON *.*`、静态/组合表级权限列表（`ALL`/`USAGE`/两词权限/列权限/`GRANT OPTION` 变体）与账号列表（`user@host` 手工拆引号与 `@`），每次命中按字节裁剪并重拼 `SET NAMES '__sealdb_role__'`；字符串内同形文本会被误改写，账号解析依赖字节下标。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `rewrite_role_grants` token pass（位于旧提取器同一流水线位置、`rewrite_grant_auth_suffix` 之后）：对含 `grant`/`revoke` 或 `set`+`default`+`role` 子串的 SQL 做一次 tokenizer 扫描，按 `;` 分段仅在语句起始识别未加引号 `SET`/`GRANT`/`REVOKE`；token 层解析 `SET DEFAULT ROLE {NONE|ALL|role[, …]} TO user[, …]`、`GRANT/REVOKE role TO/FROM user`、动态权限 `… ON *.* …`、静态/组合权限列表（`ALL [PRIVILEGES]`、`USAGE`、31 项最长优先静态权限含两词 `SHOW VIEW`、列权限 `SELECT(col)`、静态/动态混合列表、`REVOKE GRANT OPTION [FOR] ON`、`priv, GRANT OPTION ON`）与 `WITH GRANT OPTION`；账号解析兼容 tokenizer 对未加引号 `user@host`/`user@'%'`/`'u'@host` 的折叠 token 形态及 `CURRENT_USER[()]`/`USER()`；经字节偏移把匹配语句区间重写为 `SET NAMES '__sealdb_role__'`（保留尾随分号与未消费 token 以供 parser 报错）并返回 `RoleGrantExtra`（`Option<crate::ast::Statement>`）槽位。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `extract_role_grants`、`try_parse_set_default_role`、`try_parse_grant_role`、`try_parse_revoke_role`、`try_parse_dynamic_grant`、`try_parse_dynamic_revoke`、`try_parse_table_priv_grant`、`try_parse_table_priv_revoke`、`parse_table_priv_list`、`static_priv_at`、`parse_priv_columns`、`parse_table_priv_level`、`parse_dynamic_priv_list`、`is_static_or_reserved_priv`、`parse_role_list` 文本扫描器与流水线调用，`parse_sql_with_context` 改为调用 `rewrite_role_grants`（`is_dynamic_priv`、`parse_user_list`/`read_user_identity`/`read_quoted_or_ident` 保留，后者仍供用户 DDL 提取器使用）。
  - 新增 parser 单测 `role_grants_rewrite_at_token_level`：覆盖角色 `GRANT/REVOKE`、`SET DEFAULT ROLE ALL/role TO`、动态权限、静态/动态混合列表、两词权限与列权限、未加引号账号（`web@'%'`、`v@localhost`、`'u'@localhost`）、`REVOKE GRANT OPTION` 三种形态、字符串字面量内 `GRANT` 不误改与缺失用户报错。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（176 passed）；`./tests/integrationtest/run-tests.sh -s memory -t executor/grant`、`-t privilege/privileges`、`-t executor/revoke`、`-t executor/simple` → PASS；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`extract_*` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 73. 修复记录（2027-01-02，AU-025 部分：TiDB `CREATE TABLE … TTL` token 级规范化）

- **问题**：`extract_create_table_ttl` 在解析前逐字节扫全文，匹配任意位置出现的 `CREATE`（不区分字符串与注释上下文），再手工跳过 `GLOBAL`/`TEMPORARY`、表名与列定义括号，在括号后的表选项区按字节匹配 `TTL_ENABLE`/`TTL_JOB_INTERVAL`/`TTL`，用 `read_ttl_option_value`/`scan_ttl_expr_end` 自行扫描值与表达式结尾，逐字节复制其余文本并重建整段输出；字符串内同形文本会被误改，`TTL = expr` 的边界与值解析依赖字节下标。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `rewrite_create_table_ttl` token pass（位于旧提取器同一流水线位置、`strip_tidb_create_table_options` 之后）：对含 `create` 子串的 SQL 做一次 tokenizer 扫描，按 `;` 分段仅在语句起始识别未加引号 `CREATE`；复用 `create_table_affinity_open`/`matching_token_paren` 定位 `CREATE [GLOBAL] [TEMPORARY] TABLE [IF NOT EXISTS] <name> (…)` 列清单并在每个匹配的 `CREATE TABLE` 占一槽位；在括号后的表选项区逐个 token 解析 `TTL_ENABLE = <value>`、`TTL_JOB_INTERVAL = <value>`（引号字面量取值 token 去转义结果，裸值按源文本连续 token 拼接）与 `TTL = <expr>`（在顶层遇到 `PARTITION`/`ENGINE`/`DEFAULT`/`CHARSET`/`COLLATE`/`COMMENT`/`TTL_ENABLE`/`TTL_JOB_INTERVAL`/下一个 `TTL =` 或 `,`/`;` 结束，表达式经 `token_range_source_text_trimmed` 保留原始拼写后交给 `normalize_ttl_expr`）；经字节偏移删除已消费的 TTL 选项 token 区间，重复选项保留最后值，保留无 `TTL` 时的 `TTL_ENABLE`/`TTL_JOB_INTERVAL` 8150 与临时表 TTL 8150 错误；`normalize_ttl_expr` 迁入 `dialect.rs` 共享供 `ALTER TABLE … TTL` 复用。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `extract_create_table_ttl`、`copy_sql_token`、`CreateTableOptions` 与本地 `normalize_ttl_expr`，流水线改为调用 `rewrite_create_table_ttl`；`parse_alter_ttl_spec` 继续使用共享 `normalize_ttl_expr` 与既有 ALTER TTL 文本扫描辅助。
  - 新增 parser 单测 `create_table_ttl_rewrites_at_token_level`：覆盖多语句槽位对齐、`TTL =` 表达式归一化、重复 `TTL`/`TTL_ENABLE`/`TTL_JOB_INTERVAL` 最后值生效、`ENGINE=InnoDB` 边界、字符串字面量内 `CREATE TABLE … TTL_ENABLE` 不误改，以及 8150 `Cannot set TTL_ENABLE/TTL_JOB_INTERVAL on a table without TTL config` 与 `Set TTL for temporary table is not allowed` 错误。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（177 passed）；`./tests/integrationtest/run-tests.sh -s memory -t executor/ddl`、`-t show`、`-t ddl/bdr_mode`、`-t session/temporary_table`、`-t executor/show` → PASS；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`extract_user_ddl`、`extract_misc_allowlist`、`extract_create_table_partitions`、`extract_alter_partitions` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 74. 修复记录（2027-01-02，AU-025 部分：`CREATE/ALTER/DROP/RENAME USER` 与 `SHOW CREATE USER` token 级规范化）

- **问题**：`extract_user_ddl` 在解析前逐字节扫全文，匹配任意位置出现的 `SHOW CREATE USER`/`CREATE USER`/`DROP USER`/`ALTER USER`（不区分语句起始，仅靠手工跳过引号与注释），再以 `parse_create_user`/`parse_alter_user`/`parse_drop_user`/`parse_user_list`/`read_user_identity`/`read_quoted_or_ident`/`parse_user_options`/`parse_require_clause` 自行扫描账号（`user@host`、`CURRENT_USER()`/`USER()`、引号/反引号标识）、`IDENTIFIED [WITH plugin] [BY|AS …]`、`REQUIRE …`、`COMMENT`/`ATTRIBUTE`/`RESOURCE GROUP`、`PASSWORD EXPIRE|HISTORY|REUSE` 与尾随选项错误定位；同时 `RENAME USER` 留在 `extract_misc_allowlist` 的字节扫描里，每次解析复制并重写全文，字符串内同形文本有误改风险。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `rewrite_user_ddl` token pass 与 `UserDdlExtra`（`Option<SealdbStatement>`），位于旧提取器同一流水线位置（`rewrite_role_grants` 之后、`rewrite_binding_ddl` 之前）：对同时含 `user` 与 `create`/`alter`/`drop`/`show`/`rename` 子串的 SQL 做一次 tokenizer 扫描，按 `;` 分段仅在语句起始识别未加引号 `CREATE/ALTER/DROP/RENAME USER` 与 `SHOW CREATE USER`；账号解析复用角色权限 pass 的 `parse_grant_user_identity_tokens`（兼容 `user@host` 折叠 token、`user@'%'`、`'u'@host`、`CURRENT_USER[()]`/`USER()` 与缺失用户报错），选项解析为 token 级 `parse_user_options_tokens`（`ParsedUserOptions` 从 `lower.rs` 迁入），复用 `parse_require_clause_tokens` 处理 `REQUIRE`，`PASSWORD EXPIRE|HISTORY|REUSE` 的 `DEFAULT`/`NEVER`/`INTERVAL n DAY`/十进制值与缺值/缺 `DAY` 的断点行为与原字节扫描一致；尾随未消费选项与 `ALTER USER USER() IDENTIFIED BY PASSWORD …` 通过 `unexpected_grant_suffix_error` 保留原 1064 文案与行列定位，保留 `IDENTIFIED without BY`/`IDENTIFIED WITH without plugin`/`RESOURCE without GROUP`/`DROP USER without users`/`RENAME USER without TO` 的 1235 unsupported 文案；命中语句经字节偏移重写为 `SET NAMES '__sealdb_user__'`（保留未消费 token 与尾随分号）并为每条语句占一槽位；字符串/注释/引号标识符由 tokenizer 区分。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `extract_user_ddl`、`parse_create_user`、`parse_alter_user`、`parse_drop_user`、`parse_user_list`、`parse_user_options`、`parse_require_clause`、`unexpected_user_option`、`read_uint` 与本地 `ParsedUserOptions`（迁移至 `dialect.rs`），并从 `extract_misc_allowlist` 移除 `RENAME USER` 分支、删除 `parse_rename_user`；`parse_sql_with_context` 流水线改为调用 `rewrite_user_ddl`；`parse_set_password`/`parse_binlog_stmt` 仍使用的 `read_user_identity`/`read_quoted_or_ident` 保留。
  - 新增 parser 单测 `user_ddl_rewrites_at_token_level`：覆盖 `SHOW CREATE USER`、`CREATE USER IF NOT EXISTS` 多用户与 `IDENTIFIED`/`PASSWORD EXPIRE INTERVAL`/`IDENTIFIED WITH … AS`/`RESOURCE GROUP`/`COMMENT`/`ATTRIBUTE`、`ALTER USER IF EXISTS USER()/CURRENT_USER() REQUIRE SSL`、`DROP USER IF EXISTS` 多用户、`RENAME USER`、字符串字面量内 `CREATE USER` 不误改，以及 `IDENTIFIED without BY`/`IDENTIFIED WITH;`/`DROP USER`/`RENAME USER a b TO c` 的 1235 与 `IDENTIFIED BY PASSWORD`/`PASSWORD HISTORY -5` 的 1064 错误。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（178 passed）；`./tests/integrationtest/run-tests.sh -s memory -t executor/password_management`、`-t privilege/privileges`、`-t executor/simple`、`-t executor/grant` → PASS；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`rewrite_update_comma_join`、`extract_misc_allowlist`、`extract_create_table_partitions`、`extract_alter_partitions` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 75. 修复记录（2027-01-02，AU-025 部分：MySQL `UPDATE t1, t2` 多表逗号连接 token 级规范化）

- **问题**：`rewrite_update_comma_join` 在解析前逐字节扫全文，匹配任意位置出现的 `UPDATE`（不区分字符串/注释上下文，`SELECT 'UPDATE t1, t2 SET a = 1'` 会被误改），手工按字节匹配 `SET`/括号深度/顶层逗号后，用 `rewrite_one_update_comma_join` 将逗号表臂改写为 `JOIN … ON TRUE`，派生表臂经 `rewrite_simple_derived_update_side` 与本地 `qualify_derived_columns` 解析并扁平化，同时直接向 `ctx.derived_update_aliases` 追加别名（中途失败也会留下已追加别名）。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `rewrite_update_comma_join` token pass（对含 `update` 子串的 SQL 做一次 tokenizer 扫描，不区分上下文但仅匹配未加引号 `Token::Word UPDATE`）：按 token 深度定位顶层 `SET`（遇 `;` 中止）与顶层逗号，经 token Span 字节偏移切出各表臂原始文本，复用迁入的 `simple_update_table_side`/`derived_update_alias`/`is_derived_update_side`/`rewrite_simple_derived_update_side`/`qualify_derived_columns` 生成 `JOIN … ON TRUE|ON (…)` 片段并替换 `UPDATE` 至 `SET` 区间；别名先收集到局部列表，整条 `UPDATE` 重写成功后才随返回值返回，避免中途失败污染上下文；真实语句与 `CREATE BINDING` 内的 `UPDATE` 仍保持改写，字符串/注释内同形文本不再误改。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_update_comma_join`、`rewrite_one_update_comma_join`、`simple_update_table_side`、`derived_update_alias`、`is_derived_update_side`、`rewrite_simple_derived_update_side`、`qualify_derived_columns` 与流水线调用，`parse_sql_with_context` 改为调用 `rewrite_update_comma_join` 并批量写入 `ctx.derived_update_aliases`。
  - 新增 parser 单测 `update_comma_join_rewrites_at_token_level`：覆盖普通表逗号连接、`DISTINCT` 派生表臂保留为 JOIN 子查询、字符串字面量内 `UPDATE t1, t2 SET …` 不误改，以及可扁平化派生表臂记录 `derived_tables = ["d"]`。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（179 passed）；`./tests/integrationtest/run-tests.sh -s memory -t executor/update`、`-t executor/union_scan`、`-t planner/core/cbo`、`-t planner/core/integration`、`-t bindinfo/bind` → PASS；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`extract_misc_allowlist`、`extract_create_table_partitions`、`extract_alter_partitions` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 76. 修复记录（2027-01-02，AU-025 部分：TiDB `ADMIN` 命令 token 级规范化）

- **问题**：`rewrite_admin_show_ddl` 在解析前逐字节扫全文查找语句起始的 `ADMIN`（不区分字符串/注释上下文，`SELECT 'ADMIN SHOW BDR ROLE'` 等字面量会误改），并手工按字节解析 `SET BDR ROLE`/`UNSET BDR ROLE`/`FLUSH SESSION|GLOBAL PLAN_CACHE`/`CHECK TABLE`/`CHECK INDEX`（含 `(lo, hi)` 行柄区间）/`CHECKSUM TABLE`/`RECOVER INDEX`/`RELOAD STATS_EXTENDED`/`RELOAD OPT_RULE_BLACKLIST`/`EXPR_PUSHDOWN_BLACKLIST`/`BINDINGS`/`SHOW BDR ROLE`/`SHOW DDL JOBS [limit]` 等语句（辅助函数 `parse_handle_ranges`、`parse_quoted_or_ident`、`at_statement_start`），新语句变体易与字节扫描脱节。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `rewrite_admin_show_ddl` token pass（以 `sql_contains_ignore_case(sql, "admin")` 快速跳过无关 SQL）：一次 tokenizer 扫描，仅在语句起始（按 `;` 分段、跳过空白/注释）识别未加引号 `ADMIN` 关键字；`ADMIN CLEANUP TABLE LOCK <tables>` 保持原样留给后续 misc allowlist pass 降级；其余命令在 token 层解析：`SET BDR ROLE primary|secondary`（角色非法时经 `tidb_syntax_error_at` 按原字节列偏移返回 1064 语法错误）、`UNSET BDR ROLE`、`FLUSH SESSION|GLOBAL PLAN_CACHE`、`CHECK TABLE`/`CHECKSUM TABLE` 限定表清单、`CHECK INDEX [db.]t idx [(lo, hi), …]` 行柄区间、`RECOVER INDEX [db.]t idx`、`RELOAD STATS_EXTENDED`、`RELOAD OPT_RULE_BLACKLIST|EXPR_PUSHDOWN_BLACKLIST|BINDINGS`、`SHOW BDR ROLE`、`SHOW DDL JOBS [limit]`（重写为 `SHOW TABLES FROM \`__sealdb_ddl_jobs__\` [LIKE '<limit>']`，`JOBS` 与数字粘连不误判），其余 `ADMIN …` 记 `AdminOp::Other`；命中语句重写为 `DO 0` 并返回 `AdminDdlExtra`（`AdminOp`/`AdminReloadKind` 枚举从 `lower.rs` 迁入并重导出）。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除字节级 `rewrite_admin_show_ddl`、`parse_handle_ranges`、`parse_quoted_or_ident`、`at_statement_start` 与本地 `AdminOp`/`AdminReloadKind`，`parse_sql_with_context` 在旧提取器同一流水线位置调用 token pass 并写入 `ctx.pending_admin_op`/`ctx.pending_admin_reload`；`sqlparser_bridge/mod.rs` 重导出枚举保持不变。
  - 新增 parser 单测 `admin_statements_normalize_at_token_level`：覆盖各 `ADMIN` 变体、非法角色错误定位、多语句分号、注释与字符串字面量内同形文本不误改。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（180 passed）；`./tests/integrationtest/run-tests.sh -s memory -t executor/admin`、`-t util/admin`、`-t ddl/bdr_mode`、`-t privilege/privileges` → PASS；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → PASS（255/255）；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`（`extract_misc_allowlist`、`extract_create_table_partitions`、`extract_alter_partitions` 等）、会话态线程局部广播与 34k 行单体仍 open。

## 77. 修复记录（2027-01-02，AU-025 部分：剩余 misc allowlist 语句 token 级规范化）

- **问题**：`extract_misc_allowlist` 在解析前逐字节扫全文并匹配任意位置出现的关键字（不区分语句起始/字符串/注释上下文），手工解析约 25 类语句（`DO`/`SHUTDOWN`/`TRACE`/`PLAN REPLAYER`/`BACKUP`/`RESTORE`/`IMPORT INTO`/`SPLIT`/`DISTRIBUTE`/`RECOMMEND INDEX`/`CALIBRATE RESOURCE`/`FLASHBACK`/`RECOVER TABLE`/`QUERY WATCH`/`BINLOG`/`CHANGE`/`LOAD|LOCK|UNLOCK STATS`/`LOCK|UNLOCK TABLES`/`OPTIMIZE`/`REPAIR`/`ADMIN CLEANUP|RELOAD`/`ALTER TABLE … STATS_EXTENDED|COMPACT`/`ALTER DATABASE|SCHEMA`/`ALTER INSTANCE`/`SET CHARACTER SET|PASSWORD`/资源组与放置策略/`DROP STATS`），并把这些语句重写为 `SET NAMES '__sealdb_misc__'` 占位，依赖 `parse_do_stmt`/`parse_trace_stmt`/`parse_plan_replayer_stmt`/`parse_change_stmt`/`parse_optimize_table`/`parse_repair_table`/`parse_lock_tables`/`try_parse_alter_stats_extended`/`parse_alter_instance`/`parse_alter_database`/`parse_resource_group_name` 等字节扫描辅助与 `skip_stmt_tail`/`stmt_contains_keyword` 全文扫描，新语句与错误定位易与扫描器脱节。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `rewrite_misc_allowlist` token pass：所有 misc 语句共用一次 tokenizer 扫描，按 `;` 分段、跳过空白/注释，仅在语句起始识别未加引号关键字；`DO` 交 `lower::lower_do_expressions` 解析表达式列表，`TRACE` 解析可选 `PLAN`/`TARGET [=]`/`FORMAT [=]` 并保留后续原始语句文本，`PLAN REPLAYER` 支持 `LOAD|CAPTURE [REMOVE]` 摘要与 `DUMP [EXPLAIN] [ANALYZE]`，`FLASHBACK` 根据 token 流中 `TO TIMESTAMP|TSO` 与 `DATABASE|SCHEMA` 分类，`LOAD STATS` 直接校验字符串 token 并按 Span 定位 1064 错误（允许关键字与路径间注释），`LOCK TABLES` 解析可选别名与 `READ [LOCAL]`/`WRITE`/`LOW_PRIORITY WRITE`，`ALTER DATABASE|SCHEMA` token 级解析 `CHARACTER SET|CHARSET|COLLATE|PLACEMENT POLICY|DEFAULT` 与多个 `SET TIFLASH REPLICA` 子句，`ALTER TABLE … STATS_EXTENDED|COMPACT`、`ALTER INSTANCE RELOAD TLS`、`SET PASSWORD`、资源组/放置策略及 raw 类语句按 token 解析并在原字节区间替换为 `SET NAMES '__sealdb_misc__'`，返回 `Vec<Option<Statement>>`；字符串/注释/引号标识符由 tokenizer 区分。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `extract_misc_allowlist` 及其字节级辅助（`parse_do_stmt`、`parse_set_password`、`parse_binlog_stmt`、`capture_raw_stmt`、`stmt_contains_keyword`、`skip_stmt_tail`、`parse_trace_stmt`、`parse_plan_replayer_stmt`、`parse_change_stmt`、`parse_optimize_table`、`parse_repair_table`、`parse_lock_tables`、`parse_admin_cleanup_table_lock`、`try_parse_alter_stats_extended`、`skip_to_stmt_end`、`parse_alter_instance`、`parse_table_name`、`parse_table_name_list`、`parse_alter_database`、`parse_resource_group_name` 等）及已无引用的 `skip_comment_or_literal`/`read_user_identity`/`read_quoted_or_ident`/`at_statement_start_skipping_comments`/`skip_sql_blanks`/`parse_set_character_set`；暴露 `pub(crate) fn lower_do_expressions` 供 token pass 复用表达式解析；流水线改为调用 `rewrite_misc_allowlist` 并按占位顺序回填 `misc_ops`。
  - 新增 parser 单测 `misc_allowlist_normalizes_at_token_level`：覆盖 `DO` 表达式、多语句与前置注释、`SET CHARACTER SET`、`LOAD STATS`、字符串字面量内同形关键字不误改与 `ALTER DATABASE` charset/collate 解析。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（181 passed）；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → PASS（255/255）；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`、会话态线程局部广播与 34k 行单体仍 open。

## 78. 修复记录（2027-01-02，AU-025 部分：`CREATE TABLE … PARTITION BY` 与 `ALTER TABLE` 分区/表级选项 token 级规范化）

- **问题**：`extract_create_table_partitions` 与 `extract_alter_partitions` 在解析前逐字节扫描全文并手写分区/表选项语法（`CREATE TABLE` 列清单定位、括号深度、`PARTITION BY` 区间、`ALTER TABLE` 的 `ADD/DROP/EXCHANGE/REORGANIZE/TRUNCATE/COALESCE/ANALYZE PARTITION`、`REMOVE PARTITIONING`、`PARTITION BY … UPDATE INDEXES`、`FIRST/LAST/MERGE FIRST/SPLIT MAXVALUE`、`PLACEMENT POLICY`、`ATTRIBUTES`、`TTL`、`CACHE/NOCACHE`、`CONVERT TO CHARACTER SET`、`ORDER BY`、`[WITH|WITHOUT] VALIDATION` 与裸表选项），字符串/注释/版本注释边界与语句槽位对齐完全依赖手写扫描器（`push_sql_char`/`stmt_end` 等），与 token 级规范化方向不一致且易漏判。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `rewrite_create_table_partitions` 与 `rewrite_alter_partitions` token pass，并新增 `AlterPartOp` 操作枚举与共享辅助（`mask_mysql_version_comments` 将 `/*!NNNNN … */` 定界符/版本号替换为同长空格以保留字节偏移、`tokenize_partition_sql`、`apply_partition_replacements`、`partition_ident_token`、`partition_name_list_tokens` 等）。两个 pass 均按 `;` 分段并仅在语句起始识别未加引号 `CREATE`/`ALTER TABLE`；`CREATE` 经 `create_table_affinity_open`/`matching_token_paren` 定位列清单，在括号后深度 0 查找 `PARTITION BY` 并调用共享 `lower::parse_partition_by`，删除子句区间并为每个 `CREATE TABLE` 返回一个 `Option<PartitionOption>` 槽位；`ALTER TABLE` 在 token 层解析上述分区/表级操作，将命中 spec 区间替换为 `ALGORITHM=DEFAULT` 占位并为每个 `ALTER TABLE` 返回一个 `Option<AlterPartOp>` 槽位（未知 spec 保持 `None` 交 sqlparser 处理）；字符串/注释/引号标识符及字符串内同形关键字由 tokenizer 区分，不再误改。
  - `pkg/parser/sqlparser_bridge/lower.rs`：流水线改为调用 `rewrite_create_table_partitions`/`rewrite_alter_partitions` 并按槽位回填 `TableInfo.partition` 与 `AlterTableSpec` 变体；将 `parse_alter_table_options`、`parse_alter_attributes_spec`、`parse_alter_ttl_spec`、`parse_add_partition_defs`、`parse_update_indexes`、`parse_partition_by`、`parse_interval_alter`、`parse_range_defs`、`parse_u64_at`、`read_ident`、`read_sql_string` 与 `AlterAttributesSpec` 暴露为 `pub(crate)` 供 token pass 复用；删除 `extract_create_table_partitions`、`extract_alter_partitions`、`push_sql_char`、`stmt_end` 等字节扫描辅助与流水线调用。
  - 新增 parser 单测 `create_and_alter_partitions_normalize_at_token_level`：覆盖 CREATE 分区槽位对齐（含无分区/哈希/范围、字符串与注释内同形文本不误改、`/*!50100 … */` 可执行注释分区）与 ALTER 12 类操作（`ADD`/`DROP`/`EXCHANGE`/`REPARTITION`/`REORGANIZE`/`COALESCE`/`TRUNCATE`/`ANALYZE`/`REMOVE PARTITIONING`/`CONVERT CHARSET`/`VALIDATION`）、多语句槽位对齐与普通/字符串内 `ALTER TABLE … ADD PARTITION` 不误改。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（182 passed）；`cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → PASS（255/255）；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`、会话态线程局部广播与 34k 行单体仍 open。

## 79. 修复记录（2027-01-02，AU-025 部分：TiDB `CREATE/ALTER TABLE` 表选项与部分索引 token 级规范化）

- **问题**：`strip_tidb_create_table_options` 在解析前逐字节扫描并原地切片改写全文，手写引号/括号/注释/行尾边界提取 TiDB 表选项（`PRE_SPLIT_REGIONS`/`SHARD_ROW_ID_BITS`/`AUTO_ID_CACHE`/`AUTO_RANDOM_BASE`）、部分索引 `WHERE` 谓词（`CREATE TABLE` 表体索引与 `ALTER TABLE … ADD INDEX (c) WHERE …`）、`LOCAL`/非主键 `CLUSTERED`/`NONCLUSTERED` 剥离及 `GLOBAL` 索引标记，并检测 `ALTER TABLE … pre_split_regions=…`（8200），依赖 `scan_partial_predicate_end`/`partial_index_name`/`item_mentions_primary_key`/`trim_trailing_ws_and_comments` 字节扫描辅助；字符串/注释内同形文本与多语句槽位对齐依赖手写扫描器。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `normalize_tidb_table_options_tokens` token pass，按 `;` 分段并在语句起始识别未加引号 `CREATE TABLE`/`CREATE INDEX`/`ALTER TABLE`；`normalize_create_table_statement_tokens` 在顶层括号后解析并剥离表选项、在表体索引项中剥离部分索引 `WHERE <predicate>`、`LOCAL` 与非主键 `CLUSTERED`/`NONCLUSTERED`，对 `GLOBAL` 索引注入既有 `COMMENT 'sealdb_global_index'` 标记；`normalize_create_index_statement_tokens` 处理 `GLOBAL`/部分索引谓词；`normalize_alter_table_statement_tokens` 处理 `ADD INDEX … WHERE …` 并在 `ALTER TABLE … PRE_SPLIT_REGIONS` 时以 `ERR_UNSUPPORTED_DDL_OPERATION` 报错 8200；结果收集到 `TidbTableOptionExtras` 并随 `ParsedStatements` 返回，字符串/注释/引号标识符由 tokenizer 区分。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `strip_tidb_create_table_options` 及其字节扫描辅助 `scan_partial_predicate_end`/`partial_index_name`/`item_mentions_primary_key`/`trim_trailing_ws_and_comments`；流水线改为消费 `ParsedStatements` 的表选项与部分索引谓词并写入 `ParseContext`。
  - 新增 parser 单测 `tidb_table_options_and_partial_indexes_normalize_at_token_level`：覆盖表选项、`CREATE TABLE` 部分索引与 `LOCAL`/`GLOBAL`/`CLUSTERED` 索引选项、`CREATE INDEX`/`ALTER TABLE ADD INDEX` 谓词及 `ALTER TABLE … PRE_SPLIT_REGIONS` 的 8200 错误。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy -p sealdb-parser --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（183 passed）；`./tests/integrationtest/run-tests.sh -s memory` → PASS（255/255）；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析占位/伪 schema 与 `rewrite_*`、会话态线程局部广播与 34k 行单体仍 open。

## 80. 修复记录（2027-01-02，AU-025 部分：`SHOW` 伪 schema 常量与 `SHOW GRANTS` 标记协议改为结构化 `ShowOverride`）

- **问题**：`dialect.rs` 的 `normalize_show_catalog_tokens`/`normalize_show_extended_tokens`/`normalize_describe_column_tokens`/`normalize_show_grants_tokens` 为了让 sqlparser 能解析，把 17 种 SHOW 形态重写为带 `__sealdb_*__` 伪 schema/表名标记的 `SHOW TABLES FROM`/`SHOW CREATE TABLE`/`SHOW COLUMNS FROM`/`DESC`，`SHOW GRANTS` 还把 `FOR user`/`USING roles` 经 `encode_marker_part` 编码进反引号标识符；`lower.rs` 需要 13 个 `decode_show_*`/`decode_marker_part`/`strip_marker_schema` 函数逐字段反解，伪 schema 常量与解码逻辑分散且易与实际解析结果脱节。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增结构化 `ShowOverride`（`kind`/`db_name`/`table`/`column`/`user`/`using_roles`）；四个 token pass 统一把命中的 SHOW/DESC 语句改写为无伪 schema 的 `SHOW TABLES` 存根（保留尾随 `LIKE`/`WHERE`/`LIMIT` 过滤 token），按语句序号记录 `(ordinal, ShowOverride)` 并在 `parse_sql_statements` 合并排序后随 `ParsedStatements.show_overrides` 返回；`SHOW GRANTS` 的 `CURRENT_USER` 用空 `UserIdentity` 表示、`USING` 角色列表直接构造 `UserIdentity`，不再经 `encode_marker_part`/标记字符串编解码；删除 11 个 catalog `SHOW_*_SCHEMA`、`SHOW_CREATE_DB_SCHEMA`、`SHOW_INDEX_SCHEMA`、`DESC_COL_MARKER`、`SHOW_OPEN_TABLES_SCHEMA`、`SHOW_NEXT_ROW_ID_SCHEMA`、`SHOW_MARKER_SEP`、`SHOW_GRANT_MARKER`/`SHOW_GRANT_CURRENT_MARKER`/`SHOW_GRANT_PREFIX`/`SHOW_GRANT_USING_MARKER` 与 `encode_marker_part`。
  - `pkg/parser/sqlparser_bridge/lower.rs`：流水线按语句序号在 `lower_statement` 后对 `Statement::Show` 应用 `ShowOverride`（保留存根上由 sqlparser 解析的 `pattern`/`filter`）；删除 `decode_show_*`（保留 `ADMIN SHOW DDL JOBS` 的 `decode_show_ddl_jobs`）、`decode_describe_column`/`decode_show_index`/`decode_show_grants`/`decode_marker_part`/`strip_marker_schema` 与 `ShowCreate` 的 marker 分支。
  - 单测 `show_catalog_statements_decode_kinds` 扩展多语句序号对齐断言（`SHOW TABLES; SHOW ENGINES WHERE …; SHOW TABLE STATUS LIKE …; SHOW TABLES LIKE …`），既有 `show_extended_and_describe_*`、`show_grants_*`、`show_open_tables_and_next_row_id_*` 单测保持通过。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy -p sealdb-parser --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（183 passed）；`./tests/integrationtest/run-tests.sh -s memory` → PASS（255/255）；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：`ADMIN SHOW DDL JOBS` 的 `SHOW_DDL_JOBS_SCHEMA`、其余占位/注释标记（`LOCK_OF_MARKER`、`RENAME_INDEX_MARKER`、`CLUSTERED_MARKER` 等）、`rewrite_*`、会话态线程局部广播与 34k 行单体仍 open。

## 81. 修复记录（2027-01-02，AU-025 部分：6 组 `SET NAMES '__sealdb_*__'` 占位协议改为按语句序号回填的结构化槽位）

- **问题**：`rewrite_role_grants`/`rewrite_user_ddl`/`rewrite_binding_ddl`/`rewrite_misc_allowlist`/`normalize_sequence_ddl_tokens`/`normalize_load_data_tokens` 六个 token pass 把 sqlparser 无法表示的语句改写为带 `__sealdb_role__`/`__sealdb_user__`/`__sealdb_binding__`/`__sealdb_misc__`/`__sealdb_seq__`/`__sealdb_load__` 字符串的 `SET NAMES` 占位，`lower.rs` 依赖 `is_placeholder` 标记字符串匹配及按语句种类顺序 `.next().flatten()` 消费额外槽位；占位与真实 `SET NAMES '<marker>'` 文本可能混淆，槽位对齐依赖标记字符串协议与 `Option` 槽位。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：六个 pass 统一改为输出普通 `SHOW TABLES` 存根（`set_names_placeholder_tokens` 改为 `show_tables_placeholder_tokens`），每个命中语句携带其语句序号，返回 `(ordinal, extra)`（删除 `RoleGrantExtra`/`UserDdlExtra` 的 `Option` 槽位别名，`BindingDdlExtra`/misc/`SequenceDdlExtras`/`LoadDataExtras` 槽位均携带序号）；`rewrite_misc_allowlist` 同时把替换项与结构化语句绑定为同一列表，避免无效区间错位。
  - `pkg/parser/sqlparser_bridge/lower.rs`：六个 pass 的结果收集为 `HashMap<usize, _>`，在原有 lowering 顺序位置按语句序号回填到 `lowered`（保留 role→user→GRANT 后缀→binding→misc→sequence→load 顺序）；删除 `is_placeholder` 及全部 6 组 `SET NAMES '__sealdb_*__'` 分支。
  - 新增 parser 单测 `structured_slot_overrides_align_by_statement_ordinal`：在真实 `SHOW TABLES`/`SET NAMES`/`SELECT` 之间混排权限、用户、binding、sequence、LOAD DATA 与 misc 语句，断言 10 条语句序号对齐且真实 `SHOW TABLES LIKE` 过滤未丢失；既有各 token pass 多语句单测保持通过。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy -p sealdb-parser --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（184 passed）；`./tests/integrationtest/run-tests.sh -s memory -t executor/grant`、`-t executor/revoke`、`-t privilege/privileges`、`-t session/privileges`、`-t executor/password_management`、`-t bindinfo/bind`、`-t ddl/sequence`、`-t executor/admin`、`-t util/admin`、`-t executor/show`、`-t show` → PASS；`./tests/integrationtest/run-tests.sh -s memory` → PASS（255/255）；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：`ADMIN SHOW DDL JOBS` 的 `SHOW_DDL_JOBS_SCHEMA`、其余占位/注释标记（`LOCK_OF_MARKER`、`RENAME_INDEX_MARKER`、`ALTER_INDEX_MARKER`、`ALTER_CHECK_MARKER`、`ADD_COLUMN_IF_NOT_EXISTS_MARKER`、`CLUSTERED_MARKER`/`NONCLUSTERED_MARKER`、`GLOBAL_INDEX_MARKER` 等）、`rewrite_*`、会话态线程局部广播与 34k 行单体仍 open。

## 82. 修复记录（2027-01-02，AU-025 部分：`ADMIN SHOW DDL JOBS` 伪 schema 标记改为按语句序号回填的 `AdminDdlExtra` 槽位）

- **问题**：`rewrite_admin_show_ddl` 为把 `ADMIN SHOW DDL JOBS [limit]` 交给 sqlparser，把语句重写为 `SHOW TABLES FROM \`__sealdb_ddl_jobs__\` [LIKE '<limit>']` 伪 schema 形式，再在 `lower.rs` 由 `decode_show_ddl_jobs` 按 `SHOW_DDL_JOBS_SCHEMA` 常量识别并用 `ShowStmt.pattern` 传递行数上限；伪 schema/`LIKE` 字符串协议与真实 `SHOW TABLES FROM`/`LIKE` 文本仅靠保留字区分。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：`AdminDdlExtra` 新增 `show_ddl_jobs: Vec<(usize, Option<String>)>`；`rewrite_admin_show_ddl` 维护语句序号，命中 `ADMIN SHOW DDL JOBS` 时改写为普通 `SHOW TABLES` 存根并记录 `(ordinal, limit)`（`admin_show_ddl_jobs_limit` 直接返回行数上限，不再编码为 `LIKE` 字符串）；删除 `SHOW_DDL_JOBS_SCHEMA`。
  - `pkg/parser/sqlparser_bridge/lower.rs`：`parse_sql_with_context` 解构 `AdminDdlExtra` 并保存 `show_ddl_jobs` 覆盖列表，在应用 `ShowOverride` 之后按语句序号命中对应存根，直接设置 `ShowStmtKind::DdlJobs`、清空 `db_name`/`table`/`pattern` 并写入 `column = limit`；删除 `decode_show_ddl_jobs`。
  - 扩展 parser 单测 `admin_statements_normalize_at_token_level`：断言 `ADMIN SHOW DDL JOBS` 无伪 schema/pattern，并新增 `SHOW TABLES; ADMIN SHOW DDL JOBS 5; SHOW TABLES; ADMIN SHOW DDL JOBS; SELECT 1` 多语句混排断言，验证语句序号对齐与真实 `SHOW TABLES` 不被污染。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy -p sealdb-parser --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（184 passed）；`./tests/integrationtest/run-tests.sh -s memory -t executor/admin -t util/admin -t privilege/privileges -t executor/executor` → PASS；`./tests/integrationtest/run-tests.sh -s memory` → PASS（255/255）；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余占位/注释标记（`LOCK_OF_MARKER`、`RENAME_INDEX_MARKER`、`ALTER_INDEX_MARKER`、`ALTER_CHECK_MARKER`、`ADD_COLUMN_IF_NOT_EXISTS_MARKER`、`CLUSTERED_MARKER`/`NONCLUSTERED_MARKER`、`GLOBAL_INDEX_MARKER` 等）、`rewrite_*`、会话态线程局部广播与 34k 行单体仍 open。

## 83. 修复记录（2027-01-02，AU-025 部分：`ALTER TABLE` 的 `RENAME INDEX`/`ALTER CONSTRAINT`/`ALTER INDEX` 标记协议改为结构化 `AlterSpecOverride`）

- **问题**：`normalize_alter_spec_tokens` 为了让 sqlparser 接受 TiDB `ALTER TABLE` 的 `RENAME INDEX|KEY old TO new`、`ALTER CONSTRAINT name [NOT] ENFORCED`、`ALTER INDEX name [IN]VISIBLE`，把三种操作分别改写为带 `__sealdb_rename_index__`/`__sealdb_alter_check__`/`__sealdb_alter_index__` 前缀与 `\u{1f}` 分隔符的伪 `RENAME COLUMN` 列名，`lower_alter_spec` 再按列名字符串前缀与分隔符反解成 `RenameIndex`/`AlterCheck`/`AlterIndexVisibility`；标记字符串与真实列名可能混淆，且首列值与旧列名编码耦合。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：新增 `AlterSpecOverride`（`RenameIndex`/`AlterCheck`/`AlterIndexVisibility`）；`normalize_alter_spec_tokens` 改为把三种操作替换为普通 `ALGORITHM = DEFAULT` 占位（`push_alter_spec_placeholder`），并按语句序号（分号分段）与语句内顶层操作序号（顶层逗号计数、括号深度忽略括号内逗号）记录 `(stmt ordinal, operation ordinal, override)`；`ParsedStatements` 新增 `alter_spec_overrides` 随解析返回；删除 `RENAME_INDEX_MARKER`/`RENAME_INDEX_SEP`/`ALTER_CHECK_MARKER`/`ALTER_INDEX_MARKER` 与 `push_marked_rename_column`。
  - `pkg/parser/sqlparser_bridge/lower.rs`：`parse_sql_with_context` 收集 `alter_spec_overrides` 为按语句序号分组的 `HashMap<usize, Vec<(usize, AlterSpecOverride)>>`，在 lowering 后按 `(stmt_index, spec_index)` 替换对应 `AlterTableSpec`；`lower_alter_spec` 的 `RenameColumn` 分支恢复为纯 `RenameColumn`，删除 `split_rename_index_marker` 与三组标记前缀解码。
  - 扩展 parser 单测 `alter_spec_forms_normalize_at_token_level`：在真实 `RENAME COLUMN`、`ADD COLUMN` 与 `SELECT` 之间混排三种特殊操作及多语句，验证语句序号与操作序号对齐、占位不泄漏且普通操作保留；既有单测保持通过。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy -p sealdb-parser --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（184 passed）；`./tests/integrationtest/run-tests.sh -s memory -t ddl/constraint`；`./tests/integrationtest/run-tests.sh -s memory -t ddl/multi_schema_change`；`./tests/integrationtest/run-tests.sh -s memory` → PASS（255/255）；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余占位/注释标记（`LOCK_OF_MARKER`、`ADD_COLUMN_IF_NOT_EXISTS_MARKER`、`CLUSTERED_MARKER`/`NONCLUSTERED_MARKER`、`GLOBAL_INDEX_MARKER` 等）、`rewrite_*`、会话态线程局部广播与 34k 行单体仍 open。

## 84. 修复记录（2027-01-02，AU-025 部分：`ADD COLUMN IF NOT EXISTS` 列名标记改为按语句/操作序号回填）

- **问题**：`normalize_alter_add_columns_tokens` 为保留 `IF NOT EXISTS` 语义，把列名 token 前缀加上 `__sealdb_add_if_not_exists__` 标记（对引号标识符重写成反引号形式），`lower_alter_spec` 再按列名 `strip_prefix` 恢复 `if_not_exists`；列名被标记字符串污染，且无法与真实同名前缀列名区分。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：`normalize_alter_add_columns_tokens` 改为直接输出原始列名 token（`IF NOT EXISTS` 子句仍被剥离），并按语句序号（分号分段）与 `ALTER TABLE` 顶层操作序号（顶层逗号计数、括号深度忽略列表内逗号；括号列表展开后按展开后的操作序号推进）记录 `(stmt ordinal, operation ordinal)` 到 `ParsedStatements.add_column_if_not_exists`；`push_add_column_part` 去掉 `if_not_exists` 标记逻辑；删除 `ADD_COLUMN_IF_NOT_EXISTS_MARKER`、`mark_add_column_name`。
  - `pkg/parser/sqlparser_bridge/lower.rs`：收集 `add_column_if_not_exists` 为按语句序号分组的 `HashMap<usize, Vec<usize>>`，在 lowering 后把对应操作序号的 `AlterTableSpec::AddColumn.if_not_exists` 置为 `true`；`lower_alter_spec` 不再剥离列名前缀。
  - 扩展 parser 单测 `alter_add_columns_normalize_at_token_level`：在前置 `SELECT 1, 2`（含顶层逗号）、普通 `ADD COLUMN`、单列/括号列表 `IF NOT EXISTS` 与后续 `ALTER TABLE` 之间验证语句/操作序号对齐、引号与普通列名不带标记且重启语句序号清零。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy -p sealdb-parser --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（184 passed）；`./tests/integrationtest/run-tests.sh -s memory -t ddl/multi_schema_change` → PASS；`./tests/integrationtest/run-tests.sh -s memory` → PASS（255/255）；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余占位/注释标记（`LOCK_OF_MARKER`、`CLUSTERED_MARKER`/`NONCLUSTERED_MARKER`、`GLOBAL_INDEX_MARKER` 等）、`rewrite_*`、会话态线程局部广播与 34k 行单体仍 open。

## 85. 修复记录（2027-01-02，AU-025 部分：`ALTER TABLE` 的 `AFFINITY`/表注释/混合表选项/`SET HYPO TIFLASH REPLICA` 标记改为结构化 `AlterSpecOverride`）

- **问题**：四组 `ALTER TABLE` 规范化 pass 为了让 sqlparser 接受 TiDB 语法，把操作改写为带 `sealdb_alter_affinity`/`sealdb_table_comment`/`sealdb_alter_option_<name>`/`sealdb_hypo_tiflash_replica` 键的伪 `SET (...)` 选项（`ALTER_AFFINITY_MARKER`、`alter_affinity_set_tokens`、`alter_table_set_option_tokens`），`lower_alter_spec` 再在 `ALTER TABLE SET (...)` 分支按选项键名扫描并还原为 `SetAffinity`/`TableComment`/`TableOption`/`HypoTiFlashReplica`；标记键与真实表选项混淆，且混合表选项经字符串化再解析，类型/序号信息丢失。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：`AlterSpecOverride` 扩展 `SetAffinity(String)`/`TableComment(String)`/`TableOption { name, value }`/`HypoTiFlashReplica(u8)`，新增 `AlterSpecOverrides` 与 `MixedAlterSpecsRewrite` 类型别名；`normalize_affinity_options_tokens` 改为返回 `(tokens, create_affinities, overrides)`，跟踪语句序号与 `ALTER TABLE` 顶层操作序号，命中 `AFFINITY` 时用 `push_alter_spec_placeholder` 输出 `ALGORITHM = DEFAULT` 占位并记录 `SetAffinity`；`normalize_alter_table_comment_tokens` 改为返回 `(tokens, overrides)`，按语句序号记录 `TableComment` 并用占位替换纯 `COMMENT` 子句（跳过空白 token 保持多语句对齐）；`normalize_alter_table_mixed_options_tokens`/`rewrite_alter_table_mixed_specs` 改为返回 `MixedAlterSpecsRewrite`，按展开后的操作序号记录 `TableOption` 并用占位替换；`normalize_hypo_ddl_tokens` 改为返回 `(tokens, overrides)`，`rewrite_hypo_alter_tokens` 返回 `(tokens, u8)` 将 `SET HYPO TIFLASH REPLICA n` 替换为占位并记录 `HypoTiFlashReplica(n)`，`CREATE/DROP HYPO` 路径不变；删除 `ALTER_AFFINITY_MARKER`、`alter_affinity_set_tokens`、`alter_table_set_option_tokens`；`ParsedStatements.alter_spec_overrides` 合并上述四组与 `normalize_alter_spec_tokens` 的结构化覆盖。
  - `pkg/parser/sqlparser_bridge/lower.rs`：`lower_alter_spec` 删除 `AlterTableOperation::SetOptionsParens` 的选项键解码分支（保留 unsupported 兜底），删除 `ALTER_AFFINITY_MARKER` 导入；`parse_sql_with_context` 继续按 `(statement ordinal, operation ordinal)` 统一应用 `AlterSpecOverride` 并补齐四个新变体。
  - 扩展 parser 单测 `affinity_options_normalize_at_token_level`、`alter_table_comment_normalizes_at_token_level`、`alter_table_mixed_options_normalize_at_token_level`、`hypo_ddl_normalizes_at_token_level`：在 `SELECT` 前置语句与多 `ALTER TABLE` 操作（如 `MODIFY COLUMN …, AFFINITY = 'table'`、`COMMENT`/`CHARSET` 混合）下验证语句/操作序号对齐与结构化结果，既有单测保持通过。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy -p sealdb-parser --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（184 passed）；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余占位/注释标记（`LOCK_OF_MARKER`/`LOCK_OF_SEP`、`HYPO_INDEX_MARKER`、`INVISIBLE_INDEX_MARKER`、`CLUSTERED_MARKER`/`NONCLUSTERED_MARKER`、`GLOBAL_INDEX_MARKER` 等）、`rewrite_*`、会话态线程局部广播与 34k 行单体仍 open。

## 86. 修复记录（2027-01-02，AU-025 部分：`SELECT … FOR UPDATE|SHARE OF t1, t2` 标记标识符改为结构化 `LockOfOverrides`）

- **问题**：`normalize_lock_of_list_tokens` 为绕过 sqlparser 只接受单个 `OF` 对象名的限制，把多目标列表编码为反引号标识符 `__sealdb_lock_of__` + `\u{1f}` 拼接的目标串，`lower_select_lock` 再按前缀/分隔符反解；标记与真实别名可能混淆，且目标串被当作标识符文本重新解析。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：删除 `LOCK_OF_MARKER`/`LOCK_OF_SEP`；`normalize_lock_of_list_tokens` 改为返回 `(tokens, LockOfOverrides)`（`LockOfOverrides = Vec<(usize, usize, Option<Vec<String>>)>`），跟踪语句序号与语句内 `FOR … OF` 子句序号：多目标子句仅保留首个目标 token 作为原生占位并记录 `Some(targets)`，单目标子句记录 `None` 以便 lowering 走原生路径；`ParsedStatements` 新增 `lock_of_overrides` 随解析返回。
  - `pkg/parser/sqlparser_bridge/lower.rs`：`ParseContext` 新增 per-statement `lock_of_overrides: RefCell<Vec<Option<Vec<String>>>>` 与 `lock_of_cursor: Cell<usize>`（`reset_pending` 清理，`set_lock_of_overrides`/`take_lock_of_override` 方法），`parse_sql_with_context` 按语句序号分组并在每条语句 lowering 前安装；`lower_select_lock` 接收 `&ParseContext`，对带 `OF` 的子句消费一个覆盖槽位，`Some` 时直接返回完整目标列表，`None` 时保留原生单目标解析；删除 `LOCK_OF_MARKER`/`LOCK_OF_SEP` 导入与标记解码分支；`lower_query` 调整为先 lowering 查询体再解析锁子句，使嵌套锁子句按源码顺序消费覆盖槽位（`lower_set_opr` 原本已先 lowering 各分支）。
  - 扩展 parser 单测 `lock_of_list_encodes_multiple_targets`：在 `SELECT` 前置语句、原生单目标子句、`NOWAIT` 多目标子句、嵌套派生表锁子句与字符串字面量场景下验证语句/子句序号对齐、完整目标还原与不误改。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy -p sealdb-parser --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（184 passed）；`./tests/integrationtest/run-tests.sh -s memory -t executor/executor` → PASS；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析标记（`HYPO_INDEX_MARKER`、`INVISIBLE_INDEX_MARKER`、`CLUSTERED_MARKER`/`NONCLUSTERED_MARKER`、`GLOBAL_INDEX_MARKER` 等）、派生表/集合运算内部名称与内部函数注册表、`rewrite_*`、会话态线程局部广播与 34k 行单体仍 open。

## 87. 修复记录（2027-01-02，AU-025 部分：`CREATE INDEX … TYPE HYPO` 注释标记改为按语句序号回填）

- **问题**：`rewrite_hypo_create_index_tokens` 为把 TiDB `CREATE INDEX … TYPE HYPO` 交给 sqlparser，剥离 `TYPE HYPO` 后在索引定义末尾追加 `COMMENT 'sealdb_hypo_index'` 标记，`lower_create_index` 再通过 `index_def_hypo` 识别该注释标记；标记注释可能被误当作用户注释，且 `CREATE INDEX` 与 `DROP/ALTER HYPO` 共用 `normalize_hypo_ddl_tokens` 时仅 alter 记录了语句序号，create/drop 路径缺少结构化槽位。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：删除 `HYPO_INDEX_MARKER`；`rewrite_hypo_create_index_tokens` 改为只剥离 `TYPE`/`HYPO` 两个 token，不再追加 `COMMENT` 标记；新增 `HypoStatementRewrite`（`None`/`Alter(AlterSpecOverride)`/`CreateIndex`），`normalize_hypo_ddl_tokens` 返回 `(tokens, AlterSpecOverrides, Vec<usize>)`，命中 `CREATE INDEX … TYPE HYPO` 时记录语句序号到 `create_index_hypo`，`ParsedStatements` 新增 `create_index_hypo` 字段。
  - `pkg/parser/sqlparser_bridge/lower.rs`：`parse_sql_with_context` 将 `create_index_hypo` 转为迭代器，在 lowering 后按语句序号把对应 `Statement::CreateIndex.hypo` 置为 `true`；删除 `index_def_hypo` 与 `HYPO_INDEX_MARKER` 导入，`index_def_comment` 不再过滤 hypo 标记，`lower_create_index` 默认 `hypo: false`。
  - 扩展 parser 单测 `hypo_ddl_normalizes_at_token_level`：新增 `SELECT 1; CREATE INDEX hypo_c TYPE HYPO …` 前置语句序号对齐断言；既有 `CREATE/DROP/ALTER HYPO`、多语句与字符串字面量用例保持通过。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy -p sealdb-parser --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（184 passed）；`./tests/integrationtest/run-tests.sh -s memory` → PASS（255/255）；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析标记（`INVISIBLE_INDEX_MARKER`、`CLUSTERED_MARKER`/`NONCLUSTERED_MARKER`、`GLOBAL_INDEX_MARKER` 等）、派生表/集合运算内部名称与内部函数注册表、`rewrite_*`、会话态线程局部广播与 34k 行单体仍 open。

## 88. 修复记录（2027-01-02，AU-025 部分：MySQL `INVISIBLE`/`VISIBLE` 索引注释标记改为结构化槽位）

- **问题**：`normalize_index_visibility_tokens` 为使 sqlparser 接受 MySQL 索引可见性选项，把任意未加引号的 `INVISIBLE` token 改写为索引 `COMMENT 'sealdb_invisible_index'` 标记并丢弃 `VISIBLE`，`lower.rs` 的 `index_def_invisible` 再按标记注释判断索引是否不可见；标记注释可能被当作用户注释，且 CREATE TABLE 约束、ALTER TABLE ADD INDEX/PRIMARY KEY 与 CREATE INDEX 的可见性都依赖同一注释协议。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：删除 `INVISIBLE_INDEX_MARKER`；新增 `InvisibleIndexOverrides = Vec<(usize, usize)>`；`normalize_index_visibility_tokens` 改为返回 `(tokens, overrides)`，按语句序号识别语句内索引定义 token 区间（`visibility_index_ranges`：CREATE TABLE 表体顶层索引项、ALTER TABLE 顶层 `ADD [CONSTRAINT] INDEX/KEY/UNIQUE/PRIMARY/FULLTEXT/SPATIAL` 操作、CREATE INDEX 整句），丢弃 `VISIBLE`/`INVISIBLE` token 并按 `(语句序号, 索引定义序号)` 记录 `INVISIBLE` 槽位；`ParsedStatements` 新增 `invisible_index_overrides`。
  - `pkg/parser/sqlparser_bridge/lower.rs`：`ParseContext` 新增 per-statement `invisible_indices` 与 `invisible_index_cursor`（`set_invisible_indices`/`take_index_invisible`，`reset_pending` 清理），`parse_sql_with_context` 按语句序号分组并在每条语句 lowering 前安装；`lower_create_index`、`lower_unique_index`、`lower_primary_key`、`lower_table_indices` 与 `lower_alter_spec` 的索引/全文索引分支改为消费 `ctx.take_index_invisible()`；删除 `index_def_invisible` 与 `INVISIBLE_INDEX_MARKER` 导入，`index_def_comment` 仅过滤 `GLOBAL_INDEX_MARKER`。
  - 新增 parser 单测 `index_visibility_normalizes_at_token_level`：覆盖 CREATE TABLE 多索引可见性序号对齐（含 `/*!80000 INVISIBLE */` 版本注释）、CREATE [UNIQUE] INDEX、ALTER TABLE 混合列操作与多个 ADD INDEX/UNIQUE/PRIMARY KEY 的序号对齐，以及字符串/普通注释不误改。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy -p sealdb-parser --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（185 passed）；`./tests/integrationtest/run-tests.sh -s memory -t ddl/primary_key_handle`、`-t ddl/db_integration`、`-t session/nontransactional`、`-t planner/core/integration`、`-t ddl/multi_schema_change` → PASS；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余解析标记（`CLUSTERED_MARKER`/`NONCLUSTERED_MARKER`、`GLOBAL_INDEX_MARKER` 等）、派生表/集合运算内部名称与内部函数注册表、`rewrite_*`、会话态线程局部广播与 34k 行单体仍 open。

## 89. 修复记录（2027-01-02，AU-025 部分：`GLOBAL` 索引与主键 `CLUSTERED`/`NONCLUSTERED` 注释/名称标记改为结构化槽位）

- **问题**：`GLOBAL` 索引选项被注入 `COMMENT 'sealdb_global_index'` 标记注释（TiDB `/*T![global_index] … */` 注释也先展开为该标记），主键 `CLUSTERED`/`NONCLUSTERED` 列级后缀被改写成列 `COMMENT '__sealdb_clustered__'`/`'__sealdb_nonclustered__'`、表级后缀被拼进首个键列名前缀，`lower.rs` 的 `index_def_global`/`is_column_marker_comment`/列选项标记扫描与 `lower_primary_key` 的 `strip_marker` 再按字符串协议反解；标记注释可能泄漏为用户注释，标记列名也可能与真实列名混淆。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：删除 `CLUSTERED_MARKER`、`NONCLUSTERED_MARKER`、`GLOBAL_INDEX_MARKER` 与 `global_index_marker_tokens`；新增 `IndexOptionsOverride`（`global`/`invisible`/`clustered`/`nonclustered`）按 `(语句序号, 索引定义序号)` 记录、`InlinePrimaryKeyOverride`（`global`/`clustered`/`nonclustered`）按语句序号记录内联列级主键标志；`expand_tidb_comment_hints_tokens` 将 `/*T![global_index] … */` 统一展开为普通 `GLOBAL` token；`normalize_tidb_table_options_tokens` 改为按语句序号与索引定义区间（`create_table_index_item_ranges`/`alter_table_index_spec_ranges`）消费 `GLOBAL` token，记录索引级或内联 `PRIMARY KEY`/`KEY` 列级 global 槽位并丢弃 token；`normalize_index_visibility_tokens` 改为返回 `IndexOptionsOverrides`；`normalize_primary_key_clustered_tokens` 改为按语句序号与索引定义区间识别主键后缀（含索引名、前缀键、T 注释展开结果），删除关键词 token 并记录表级或内联槽位；`ParsedStatements` 用合并后的 `index_options_overrides` 与 `inline_primary_key_overrides` 替代 `invisible_index_overrides`。
  - `pkg/parser/sqlparser_bridge/lower.rs`：`ParseContext` 以 per-statement `index_options: Vec<IndexOptionsOverride>` + 游标与 `inline_primary_key: Cell<InlinePrimaryKeyOverride>`（`set_index_options`/`take_index_options`/`set_inline_primary_key`/`inline_primary_key`，`reset_pending` 清理）替代 `invisible_indices`；`parse_sql_with_context` 按语句序号分组安装；`lower_create_index`、`lower_unique_index`、`lower_primary_key`、`lower_table_indices` 与 `lower_alter_spec` 的索引/全文索引分支消费 `take_index_options()` 并写入各标志，全文索引分支保持原 `global: false` 语义；`lower_create_table` 的内联主键合成索引读取 `ctx.inline_primary_key()`；删除 `index_def_global`、`is_column_marker_comment` 与 `lower_primary_key` 的 `strip_marker` 逻辑，`index_def_comment`/`lower_column_comment`/`lower_column_option_comment` 仅返回用户注释。
  - 新增 parser 单测 `index_flags_use_structured_overrides_without_markers`：覆盖多语句序号对齐下的表级 `PRIMARY KEY (a) CLUSTERED /*T![global_index] GLOBAL */`、`UNIQUE KEY … GLOBAL INVISIBLE`、真实 `COMMENT 'real'` 保留、内联 `PRIMARY KEY NONCLUSTERED GLOBAL` 与 `KEY GLOBAL` 列级主键、以及 CREATE INDEX/ALTER TABLE 的 global/invisible/nonclustered 与前缀键序号对齐，断言无标记泄漏；既有 `tidb_table_options_and_partial_indexes_normalize_at_token_level`、`tidb_t_comment_hints_expand_at_token_level`、`primary_key_clustered_normalizes_at_token_level` 等单测保持通过。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy -p sealdb-parser --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（186 passed）；`./tests/integrationtest/run-tests.sh -s memory -t globalindex/ddl` → PASS；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：`BINARY_ELEM_MARKER`、派生表/集合运算内部名称与内部函数注册表、`rewrite_*`、会话态线程局部广播与 34k 行单体仍 open。

## 90. 修复记录（2027-01-02，AU-025 部分：`ENUM`/`SET` 二进制成员 `BINARY_ELEM_MARKER` 私有区字符标记改为结构化槽位）

- **问题**：`normalize_enum_set_tokens` 把 `ENUM`/`SET` 成员中的 `0xBAEC`、`b'101'` 等二进制字面量改写为带私有区前缀 `BINARY_ELEM_MARKER`（`\u{E000}`）的 `SingleQuotedString`，`ddl/create_table.rs` 的 `parse_elems_with_binary` 再按成员首字符识别二进制并剥离标记；标记可能被当作成员字节内容，且二进制成员与其原始字节拼写的普通字符串在 `type_name` 中仅靠该字符区分。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：删除 `BINARY_ELEM_MARKER` 与标记注入；`normalize_enum_set_tokens` 改为返回 `(tokens, EnumSetBinaryOverrides)`，按语句起始/分号分段与列定义/`ALTER TABLE` 列操作区间定位 `ENUM`/`SET` 类型，`rewrite_enum_set_member_tokens` 返回成员 token 与逐成员 `bool` 二进制标志（字节/位/十六进制字面量仍转为原始字节 Latin-1 拼写，但不再加前缀）；`ParsedStatements` 新增 `enum_set_binary_overrides`。
  - `pkg/parser/sqlparser_bridge/lower.rs`：`ParseContext` 新增 per-statement `enum_set_binary_members`/`enum_set_binary_cursor`（`set_enum_set_binary_members`/`take_enum_set_binary_members`，`reset_pending` 清理）；`parse_sql_with_context` 按语句序号分组安装覆盖，`lower_data_type` 在 `CREATE TABLE` 列、`ALTER TABLE ADD/CHANGE/MODIFY COLUMN` 消费 `ENUM`/`SET` 槽位并写入 `ColumnDef.binary_literal_members` 或 `AlterTableSpec` 对应字段；删除 `BINARY_ELEM_MARKER` 导入/导出。
  - `pkg/parser/ast/ddl.rs`、`pkg/ddl/create_table.rs`、`pkg/ddl/alter.rs`：`ColumnDef` 与 `AlterTableSpec::ChangeColumn`/`ModifyColumn` 增加 `binary_literal_members: Vec<bool>`；`field_type_from_name_with_binary`/`parse_enum_set_elems` 接收外部标志（保留裸 `0x…` 成员直接调用的检测回退），`build_table_info`/ALTER 路径使用该标志构建 `FieldType.elem_is_binary_lit`，后续 `decode_enum_set_binary_literals` 行为不变。
  - 扩展 parser 单测 `enum_set_members_normalize_at_token_level` 断言无 `\u{E000}` 标记及逐成员标志，新增 `enum_set_binary_members_align_across_statements` 覆盖多语句及 `ALTER TABLE ADD/MODIFY/CHANGE COLUMN` 槽位对齐。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy -p sealdb-parser --all-targets -- -D warnings`；`cargo clippy -p sealdb-ddl --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（187 passed）；`cargo test -p sealdb-ddl --lib`（9 passed）；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：派生表/集合运算内部名称与内部函数注册表、`rewrite_*`、会话态线程局部广播与 34k 行单体仍 open。

## 91. 修复记录（2027-01-02，AU-025 部分：`PREPARE … FROM` 独立重分词改写迁入单次 token 流水线）

- **问题**：`rewrite_prepare_from_statements` 位于 `lower.rs` 的 `parse_sql_with_context` 中，是 11 个独立重分词改写器之一：为把 `PREPARE name FROM '<sql>'`/`@var` 交给 sqlparser，对整条 SQL 再次 `Tokenizer` 分词、按字节偏移拼回 `PREPARE name AS SELECT 1` 字符串，再交给后续改写器重新分词。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：删除 `rewrite_prepare_from_statements`，新增 token 流水线首步 `normalize_prepare_from_tokens(sql, tokens)`：在 `parse_sql_statements` 单次 tokenizer 输出上识别语句起始 `PREPARE`，命中 `FROM <value>`（字符串字面量取 tokenizer 去转义值，`@var`/`@db.var` 与裸词复用 `token_range_source_text` 保留原拼写）时直接以 `PREPARE <name> AS SELECT 1` token 序列替换 `FROM` 至值末尾（无字节偏移重写），按语句起始 `PREPARE` 记录槽位（`FROM` 记原值，普通 `AS` 记 `None`）；`prepare_name_text` 改为 `prepare_name_token`（字符串名转反引号标识符 token，标识符保留原 token），`ParsedStatements` 新增 `prepares`。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_prepare_from_statements` 流水线调用与导入，`parse_sql_with_context` 改为直接消费 `parsed.prepares`。
  - 扩展 parser 单测 `prepare_from_normalizes_at_token_level`：新增引号字符串名称用例，既有引号转义、用户变量、混合槽位与字符串不误改用例保持通过。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy -p sealdb-parser --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（187 passed）；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余 `rewrite_*` 独立重分词预解析改写、派生表/集合运算内部名称与内部函数注册表、会话态线程局部广播与 34k 行单体仍 open。

## 92. 修复记录（2027-01-02，AU-025 部分：TiDB `CREATE TABLE … TTL` 独立重分词改写迁入单次 token 流水线）

- **问题**：`rewrite_create_table_ttl` 作为独立重分词改写器位于 `lower.rs` 预解析阶段（每次调用整条 SQL 重新 `Tokenizer` 分词、按字节偏移删除 `TTL = expr`/`TTL_ENABLE`/`TTL_JOB_INTERVAL` 选项再拼回文本），并依赖“先于复合 interval 重写提取”的调用顺序注释。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：删除 `rewrite_create_table_ttl`，新增 token 流水线首步 `normalize_create_table_ttl_tokens(sql, tokens)`：在原 token 流上定位 `CREATE [TEMPORARY] TABLE (...)` 右侧选项，按 token 索引区间移除 TTL 选项（保留源文本仅用于 `token_range_source_text_trimmed` 提取表达式原拼写），错误通过 `ParsedStatements.ttl_error` 返回（`ERR_TTL_NO_CONFIG` / `ERR_TTL_TEMPORARY_TABLE`），TTL 槽位通过新增 `ParsedStatements.ttls` 返回。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_create_table_ttl` 调用与导入，改为消费 `parsed.ttls` 并在解析失败路径检查 `parsed.ttl_error`；既有 `create_table_ttl_rewrites_at_token_level` 单测（多语句、重复选项取末次、临时表/无 TTL 配置错误、字符串内不误改）保持通过。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy -p sealdb-parser --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（187 passed）；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余 `rewrite_*` 独立重分词预解析改写（`update_comma_join`/`admin_show_ddl`/`create_table_partitions`/`alter_partitions`/`grant_auth_suffix`/`role_grants`/`user_ddl`/`binding_ddl`/`misc_allowlist`）、派生表/集合运算内部名称与内部函数注册表、会话态线程局部广播与 34k 行单体仍 open。

## 93. 修复记录（2027-01-02，AU-025 部分：misc allowlist 语句独立重分词改写迁入单次 token 流水线）

- **问题**：`rewrite_misc_allowlist` 作为独立重分词改写器位于 `lower.rs` 预解析阶段，为处理 sqlparser 不解析的语句级杂项命令（`DO`/`SHUTDOWN`/`OPTIMIZE`/`LOCK TABLES`/`ADMIN CLEANUP TABLE LOCK`/`SET PASSWORD` 等）再次对整条 SQL 分词、按字节偏移将匹配语句替换为 `SHOW TABLES` 占位文本并拼回字符串。
- **修复**：
  - `pkg/parser/sqlparser_bridge/dialect.rs`：删除 `rewrite_misc_allowlist`，新增 token 流水线首步 `normalize_misc_allowlist_tokens(sql, tokens)`：在原始 token 流上按语句起始分派 `misc_dispatch`，命中时以 `SHOW TABLES` token 占位符替换该语句已消费部分 token（保留尾部 token），错误与结构化语句分别通过新增 `ParsedStatements.misc_error` / `ParsedStatements.misc_ops` 返回（按语句序号回填）。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_misc_allowlist` 调用与导入，改为消费 `parsed.misc_ops` 并在解析失败路径检查 `parsed.misc_error`；既有 `misc_allowlist_normalizes_at_token_level` 与相关 admin/misc 单测保持通过。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy -p sealdb-parser --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（187 passed）；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：其余 `rewrite_*` 独立重分词预解析改写（`update_comma_join`/`admin_show_ddl`/`create_table_partitions`/`alter_partitions`/`grant_auth_suffix`/`role_grants`/`user_ddl`/`binding_ddl`）、派生表/集合运算内部名称与内部函数注册表、会话态线程局部广播与 34k 行单体仍 open。
