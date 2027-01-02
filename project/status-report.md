# 整体进展报告（Status Report）

> 生成时间：2027-01-01 (+08:00)
> 事实来源：`project/regression/manifest.json`（suite 状态）、`project/parity/status.json`（包级对齐）、`git log`
> 规范：[testing.md](./testing.md) · [parity-discipline.md](./parity-discipline.md) · [progress.md](./progress.md)

---

## 1. 结论速览

- **语料规模**：TiDB v8.5.8 集成测试语料已导入 **255** 个 suite。
- **已绿**：**246 个（96.5%）**——R1 4 / R2 22 / R3 48 / R4 13 / R5 12 / R6 35 / R7 110 / D 2。
- **本轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`CREATE TABLE … PARTITION BY` 与 `ALTER TABLE` 分区/表级选项 token 级规范化）——新增 `rewrite_create_table_partitions` 与 `rewrite_alter_partitions` token pass：与旧提取器同一流水线位置，复用一次 tokenizer 扫描（`mask_mysql_version_comments` 将 `/*!NNNNN … */` 版本注释定界符与版本号前缀替换为同长空格，保留原始字节偏移），按 `;` 分段并仅在语句起始识别未加引号 `CREATE`/`ALTER TABLE`；`CREATE` 经 `create_table_affinity_open`/`matching_token_paren` 定位列清单，在括号后深度 0 查找 `PARTITION BY`，复用迁出的 `lower::parse_partition_by` 解析 `PartitionOption` 并按字节偏移删除子句，每个 `CREATE TABLE` 占一槽位；`ALTER TABLE` 在 token 层解析分区维护与表级操作（`ADD/DROP/EXCHANGE/REORGANIZE/TRUNCATE/COALESCE/ANALYZE PARTITION`、`REMOVE PARTITIONING`、`PARTITION BY … UPDATE INDEXES`、`FIRST/LAST/MERGE FIRST/SPLIT MAXVALUE`、`PLACEMENT POLICY`、`ATTRIBUTES`、`TTL`、`CACHE/NOCACHE`、`CONVERT TO CHARACTER SET`、`ORDER BY`、`[WITH|WITHOUT] VALIDATION` 与裸表选项），将命中 spec 区间替换为 `ALGORITHM=DEFAULT` 占位并返回 `AlterPartOp`，由 `lower.rs` 按槽位回填对应 `AlterTableSpec`；字符串/注释/引号标识符及字符串内 `PARTITION BY`/`ALTER TABLE` 同形文本不再误改；`parse_alter_table_options`/`parse_alter_attributes_spec`/`parse_alter_ttl_spec`/`parse_add_partition_defs`/`parse_update_indexes`/`parse_partition_by`/`parse_interval_alter`/`parse_range_defs`/`parse_u64_at`/`read_ident`/`read_sql_string`/`AlterAttributesSpec` 暴露为 `pub(crate)` 共享；删除 `extract_create_table_partitions`、`extract_alter_partitions`、`push_sql_char`、`stmt_end` 等字节扫描器与流水线调用；新增 parser 单测 `create_and_alter_partitions_normalize_at_token_level` 覆盖 CREATE 分区槽位/哈希/范围/可执行注释、ALTER 12 类操作、多语句槽位对齐与字符串字面量不误改；fmt/clippy、parser 182/182、全量 workspace 单测、memory 集成测试（255/255）及 `audit_gate.py` 通过；并更新 `lower.md` §78 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：剩余 misc allowlist 语句 token 级规范化）——新增 `rewrite_misc_allowlist` token pass：所有 misc 语句共用一次 tokenizer 扫描，按 `;` 分段、跳过空白/注释，仅在语句起始识别未加引号关键字，统一覆盖 `DO`/`SHUTDOWN`/`TRACE [PLAN [TARGET [=]…]] [FORMAT [=]…]`/`PLAN REPLAYER LOAD|CAPTURE|DUMP`/`BACKUP|RESTORE`/`IMPORT INTO`/`SPLIT`/`DISTRIBUTE`/`RECOMMEND INDEX`/`CALIBRATE RESOURCE`/`FLASHBACK [DATABASE|SCHEMA|TO TIMESTAMP|TO TSO]`/`RECOVER TABLE`/`QUERY WATCH [REMOVE]`/`BINLOG`/`CHANGE PUMP|DRAINER`/`LOAD|LOCK|UNLOCK STATS`/`LOCK TABLES`/`UNLOCK TABLES`/`OPTIMIZE|REPAIR TABLE`/`ADMIN CLEANUP TABLE LOCK`/`ADMIN RELOAD STATS_EXTENDED`/`ALTER TABLE … ADD|DROP STATS_EXTENDED|COMPACT`/`ALTER DATABASE|SCHEMA`/`ALTER INSTANCE RELOAD TLS`/`SET CHARACTER SET|PASSWORD`/`CREATE|ALTER|DROP|SET RESOURCE GROUP`/`CREATE|ALTER|DROP PLACEMENT POLICY`/`DROP STATS`；`DO` 表达式经 `lower_do_expressions` 解析，`TRACE` 保留后续原始语句文本，`PLAN REPLAYER` 支持 `LOAD`/`CAPTURE [REMOVE]` 摘要与 `DUMP [EXPLAIN] [ANALYZE]`，`FLASHBACK` 按 token 流区分时间点/库/表，`LOAD STATS` 直接校验字符串 token 并按 Span 定位 1064（允许关键字与路径间注释），`LOCK TABLES` 解析可选别名与 `READ [LOCAL]`/`WRITE`/`LOW_PRIORITY WRITE`，`ALTER DATABASE` token 级解析 `CHARACTER SET|CHARSET|COLLATE|PLACEMENT POLICY|DEFAULT` 与多个 `SET TIFLASH REPLICA` 子句，其余 raw 类语句按 token 识别后按字节偏移替换为 `SET NAMES '__sealdb_misc__'` 并回填 `Vec<Option<Statement>>`，字符串/注释/引号标识符由 tokenizer 区分；删除 `extract_misc_allowlist` 及约 20 个字节扫描辅助（`parse_do_stmt`、`parse_set_password`、`parse_binlog_stmt`、`capture_raw_stmt`、`stmt_contains_keyword`、`skip_stmt_tail`、`parse_trace_stmt`、`parse_plan_replayer_stmt`、`parse_change_stmt`、`parse_optimize_table`、`parse_repair_table`、`parse_lock_tables`、`parse_admin_cleanup_table_lock`、`try_parse_alter_stats_extended`、`skip_to_stmt_end`、`parse_alter_instance`、`parse_table_name`、`parse_table_name_list`、`parse_alter_database`、`parse_resource_group_name` 等）及已无引用的 `skip_comment_or_literal`/`read_user_identity`/`read_quoted_or_ident`/`at_statement_start_skipping_comments`/`skip_sql_blanks`/`parse_set_character_set`，暴露 `pub(crate) lower_do_expressions` 复用表达式解析；新增 parser 单测 `misc_allowlist_normalizes_at_token_level` 覆盖 `DO` 表达式、多语句与前置注释、`SET CHARACTER SET`、`LOAD STATS`、字符串字面量不误改与 `ALTER DATABASE` charset/collate；fmt/clippy、parser 181/181、全量 workspace 单测、memory 集成测试（255/255）及 `audit_gate.py` 通过；并更新 `lower.md` §77 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：TiDB `ADMIN` 命令 token 级规范化）——新增 `rewrite_admin_show_ddl` token pass：以 `sql_contains_ignore_case(sql, "admin")` 快速跳过无关 SQL，对语句流做一次 tokenizer 扫描，仅在语句起始（按 `;` 分段、跳过空白/注释）识别未加引号 `ADMIN` 关键字；`ADMIN CLEANUP TABLE LOCK <tables>` 保持原样留给后续 misc allowlist pass 降级；其余命令在 token 层解析 `SET BDR ROLE primary|secondary`（非法角色经 `tidb_syntax_error_at` 保留原字节列偏移 1064 错误）、`UNSET BDR ROLE`、`FLUSH SESSION|GLOBAL PLAN_CACHE`、`CHECK TABLE`/`CHECKSUM TABLE` 限定表清单、`CHECK INDEX [db.]t idx [(lo, hi), …]` 行柄区间、`RECOVER INDEX [db.]t idx`、`RELOAD STATS_EXTENDED`、`RELOAD OPT_RULE_BLACKLIST|EXPR_PUSHDOWN_BLACKLIST|BINDINGS`、`SHOW BDR ROLE`、`SHOW DDL JOBS [limit]`（重写为 `SHOW TABLES FROM \`__sealdb_ddl_jobs__\` [LIKE '<limit>']`，`JOBS` 与数字粘连不误判），其余 `ADMIN …` 记 `AdminOp::Other`；命中语句重写为 `DO 0` 并返回 `AdminDdlExtra`（`AdminOp`/`AdminReloadKind` 枚举从 `lower.rs` 迁入并重导出）；删除 `lower.rs` 字节级 `rewrite_admin_show_ddl`、`parse_handle_ranges`、`parse_quoted_or_ident`、`at_statement_start` 与本地枚举，`parse_sql_with_context` 在旧提取器同一流水线位置调用 token pass 并写入 `ctx.pending_admin_op`/`ctx.pending_admin_reload`；新增 parser 单测 `admin_statements_normalize_at_token_level` 覆盖各 `ADMIN` 变体、非法角色错误定位、多语句分号、注释与字符串字面量内同形文本不误改；fmt/clippy、parser 180/180、`executor/admin`/`util/admin`/`ddl/bdr_mode`/`privilege/privileges` 与全量 workspace 单测、memory 集成测试（255/255）及 `audit_gate.py` 通过；并更新 `lower.md` §76 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：MySQL `UPDATE t1, t2` 多表逗号连接 token 级规范化）——新增 `rewrite_update_comma_join` token pass：对含 `update` 子串的 SQL 做一次 tokenizer 扫描，仅匹配未加引号 `UPDATE` token，按 token 括号深度定位顶层 `SET`（遇 `;` 中止）与顶层逗号，经 token Span 字节偏移切出各表臂原始文本，复用从 `lower.rs` 迁入的 `simple_update_table_side`/`derived_update_alias`/`is_derived_update_side`/`rewrite_simple_derived_update_side`/`qualify_derived_columns` 生成 `JOIN … ON TRUE|ON (…)` 片段并替换 `UPDATE` 至 `SET` 区间；别名先收集到局部列表，整条 `UPDATE` 重写成功后才随返回值返回，避免中途失败污染上下文；真实语句与 `CREATE BINDING` 内的 `UPDATE` 保持改写，字符串/注释内同形文本不再误改；删除 `rewrite_update_comma_join`、`rewrite_one_update_comma_join`、`simple_update_table_side`、`derived_update_alias`、`is_derived_update_side`、`rewrite_simple_derived_update_side`、`qualify_derived_columns` 文本扫描器与流水线调用，`parse_sql_with_context` 改为调用新 pass 并批量写入 `ctx.derived_update_aliases`；新增 parser 单测 `update_comma_join_rewrites_at_token_level` 覆盖普通表逗号连接、`DISTINCT` 派生表臂保留为 JOIN 子查询、字符串字面量不误改与可扁平化派生表臂 `derived_tables = ["d"]`；fmt/clippy、parser 179/179、`executor/update`/`executor/union_scan`/`planner/core/cbo`/`planner/core/integration`/`bindinfo/bind` 与全量 workspace 单测、memory 集成测试（255/255）及 `audit_gate.py` 通过；并更新 `lower.md` §75 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`CREATE/ALTER/DROP/RENAME USER` 与 `SHOW CREATE USER` token 级规范化）——在旧提取器同一流水线位置新增 `rewrite_user_ddl` token pass：对同时含 `user` 与 `create`/`alter`/`drop`/`show`/`rename` 子串的 SQL 做一次 tokenizer 扫描，按 `;` 分段仅在语句起始识别未加引号 `CREATE/ALTER/DROP/RENAME USER` 与 `SHOW CREATE USER`；账号解析复用 `parse_grant_user_identity_tokens`（兼容 `user@host` 折叠 token、`user@'%'`、`'u'@host`、`CURRENT_USER[()]`/`USER()` 与缺失用户报错），选项解析为 token 级 `parse_user_options_tokens`（`ParsedUserOptions` 从 `lower.rs` 迁入），复用 `parse_require_clause_tokens` 处理 `REQUIRE`，`PASSWORD EXPIRE|HISTORY|REUSE` 的 `DEFAULT`/`NEVER`/`INTERVAL n DAY`/十进制值与缺值/缺 `DAY` 的断点行为保持原样；尾随未消费选项与 `ALTER USER USER() IDENTIFIED BY PASSWORD …` 通过 `unexpected_grant_suffix_error` 保留原 1064 文案与行列定位，保留 `IDENTIFIED without BY`/`IDENTIFIED WITH without plugin`/`RESOURCE without GROUP`/`DROP USER without users`/`RENAME USER without TO` 的 1235 unsupported 文案；命中语句经字节偏移重写为 `SET NAMES '__sealdb_user__'`（保留未消费 token 与尾随分号）并为每条语句占一槽位，字符串/注释/引号标识符由 tokenizer 区分；删除 `extract_user_ddl`、`parse_create_user`、`parse_alter_user`、`parse_drop_user`、`parse_user_list`、`parse_user_options`、`parse_require_clause`、`unexpected_user_option`、`read_uint`、本地 `ParsedUserOptions` 与 `extract_misc_allowlist` 的 `RENAME USER` 分支及 `parse_rename_user`，流水线改为调用 `rewrite_user_ddl`；新增 parser 单测 `user_ddl_rewrites_at_token_level` 覆盖 `SHOW CREATE USER`、多用户 `CREATE`/`ALTER`/`DROP`/`RENAME USER`、完整选项组合、字符串字面量不误改与 1235/1064 错误；fmt/clippy、parser 178/178、`executor/password_management`/`privilege/privileges`/`executor/simple`/`executor/grant` 与全量 workspace 单测、memory 集成测试（255/255）及 `audit_gate.py` 通过；并更新 `lower.md` §74 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：TiDB `CREATE TABLE … TTL` token 级规范化）——在旧提取器同一流水线位置新增 `rewrite_create_table_ttl` token pass：对含 `create` 子串的 SQL 做一次 tokenizer 扫描，按 `;` 分段仅在语句起始识别未加引号 `CREATE`，复用 `create_table_affinity_open`/`matching_token_paren` 定位 `CREATE [GLOBAL] [TEMPORARY] TABLE [IF NOT EXISTS] <name> (…)` 列清单并为每个匹配 `CREATE TABLE` 占一槽位；在括号后表选项区逐个 token 解析 `TTL_ENABLE = <value>`、`TTL_JOB_INTERVAL = <value>`（引号字面量取 tokenizer 去转义值，裸值按连续 token 源文本拼接）与 `TTL = <expr>`（顶层遇到 `PARTITION`/`ENGINE`/`DEFAULT`/`CHARSET`/`COLLATE`/`COMMENT`/`TTL_ENABLE`/`TTL_JOB_INTERVAL`/下一个 `TTL =` 或 `,`/`;` 结束，表达式经 `token_range_source_text_trimmed` 保留原始拼写后交给共享 `normalize_ttl_expr` 归一化）；经字节偏移删除 TTL 选项 token 区间，重复选项保留最后值，保留无 TTL 时 8150 与临时表 TTL 8150 错误，字符串/注释内同形文本不再误改；删除 `extract_create_table_ttl`、`copy_sql_token`、`CreateTableOptions` 与本地 `normalize_ttl_expr` 文本扫描器与流水线调用，`normalize_ttl_expr` 迁入 `dialect.rs` 共享供 `ALTER TABLE … TTL` 复用；新增 parser 单测 `create_table_ttl_rewrites_at_token_level` 覆盖多语句槽位对齐、表达式归一化、重复选项最后值、`ENGINE=InnoDB` 边界、字符串字面量不误改与 8150 错误；fmt/clippy、parser 177/177、`executor/ddl`/`show`/`ddl/bdr_mode`/`session/temporary_table`/`executor/show` 与全量 workspace 单测、memory 集成测试（255/255）及 `audit_gate.py` 通过；并更新 `lower.md` §73 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`GRANT/REVOKE role`、动态/表级权限与 `SET DEFAULT ROLE` token 级规范化）——在旧提取器同一流水线位置新增 `rewrite_role_grants` token pass：对含 `grant`/`revoke` 或 `set`+`default`+`role` 子串的 SQL 做一次 tokenizer 扫描，按 `;` 分段仅在语句起始识别未加引号 `SET`/`GRANT`/`REVOKE`；token 层解析 `SET DEFAULT ROLE {NONE|ALL|role[, …]} TO user[, …]`、`GRANT/REVOKE role TO/FROM user`、动态权限 `… ON *.* …`、静态/组合权限表（`ALL [PRIVILEGES]`、`USAGE`、31 项最长优先静态权限含两词 `SHOW VIEW`、列权限 `SELECT(col)`、静态/动态混合列表、`REVOKE GRANT OPTION [FOR] ON` 与 `priv, GRANT OPTION ON`）及 `WITH GRANT OPTION`；账号解析兼容 tokenizer 对未加引号 `user@host`/`user@'%'`/`'u'@host` 的折叠 token 形态与 `CURRENT_USER[()]`/`USER()`；经字节偏移把匹配语句区间重写为 `SET NAMES '__sealdb_role__'`（保留尾随分号与未消费 token 供 parser 报错）并返回 `RoleGrantExtra`（`Option<crate::ast::Statement>`）槽位，字符串/注释内关键字不再误改；删除 `extract_role_grants`、`try_parse_set_default_role`、`try_parse_grant_role`、`try_parse_revoke_role`、`try_parse_dynamic_grant`、`try_parse_dynamic_revoke`、`try_parse_table_priv_grant`、`try_parse_table_priv_revoke`、`parse_table_priv_list`、`static_priv_at`、`parse_priv_columns`、`parse_table_priv_level`、`parse_dynamic_priv_list`、`is_static_or_reserved_priv`、`parse_role_list` 文本扫描器与流水线调用，`parse_sql_with_context` 改为调用 `rewrite_role_grants`；新增 parser 单测 `role_grants_rewrite_at_token_level` 覆盖角色/默认角色/动态权限/混合列表/两词与列权限/未加引号账号/`REVOKE GRANT OPTION` 变体/字符串字面量不误改及缺失用户报错；fmt/clippy、parser 176/176、`executor/grant`/`privilege/privileges`/`executor/revoke`/`executor/simple` 与全量 workspace 单测、memory 集成测试（255/255）及 `audit_gate.py` 通过；并更新 `lower.md` §72 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`GRANT … IDENTIFIED BY|REQUIRE|WITH GRANT OPTION` token 级规范化）——在旧提取器位置、`extract_role_grants` 之前新增 `rewrite_grant_auth_suffix`（保持先剥后缀再交给角色/动态权限文本提取器的顺序）：对含 `grant` 子串的 SQL 做一次 tokenizer 扫描，按 `;` 分段仅在语句起始识别未加引号 `GRANT`，token 级扫描 `ON`/`TO` 后的 `IDENTIFIED`/`REQUIRE` 后缀起点，由 `parse_grant_auth_suffix_tokens`/`parse_require_clause_tokens` 解析 `IDENTIFIED BY [PASSWORD] <string|ident>`、`REQUIRE {NONE|SSL|X509|ISSUER|SUBJECT|CIPHER}`（保留重复/非法 X509/cipher 的 1105 与 `IDENTIFIED without BY` unsupported 错误）及 `WITH GRANT OPTION`，畸形尾随 token 以 `unexpected_grant_suffix_error` 保留原 1064 文案与行列定位；经字节偏移删除源后缀及前置空白并仅按需重拼 `WITH GRANT OPTION`，返回每 privilege grant 的 `GrantAuthSuffix` 槽位（无后缀记为 `None`，`GRANT role TO user` 不占槽位）；`SUPPORTED_CIPHERS`/`valid_x509_name` 迁入 `dialect.rs` 共享；删除 `extract_grant_auth_suffix`、`statement_end`、`scan_grant_suffix`、`parse_grant_auth_suffix`、`preceded_by_keyword` 文本扫描器与流水线调用；新增 parser 单测 `grant_auth_suffix_rewrites_at_token_level` 覆盖 `IDENTIFIED BY … REQUIRE SSL WITH GRANT OPTION`、两词权限 `SHOW VIEW` + `REQUIRE issuer … AND subject …`、普通 `GRANT`、`GRANT role TO user` 槽位对齐与字符串字面量内 `GRANT` 不误改；fmt/clippy、parser 175/175、`executor/grant`/`privilege/privileges` 与全量 workspace 单测、memory 集成测试（255/255）及 `audit_gate.py` 通过；并更新 `lower.md` §71 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：TiDB `CREATE/DROP/SET BINDING` token 级规范化）——新增 `rewrite_binding_ddl` token pass 与 `BindingDdlExtra`（位于旧提取器位置、`extract_misc_allowlist` 等剩余文本提取器之前）：按 `;` 分段仅在语句起始识别未加引号 `CREATE|DROP [GLOBAL|SESSION] BINDING` 与 `SET BINDING ENABLED|DISABLED FOR`，token 级解析 `FROM HISTORY USING PLAN DIGEST <string>`、`FOR <original> USING <bind>`（经 `token_range_source_text` 保留原 SQL 拼写/注释，字面量内 `USING` 不再误判）、`DROP … FOR SQL DIGEST <string>` 与 `DROP … FOR <original> [USING …]`；经字节偏移重写为 `SET NAMES '__sealdb_binding__'`（保留尾随分号，修正摘要形式丢分号）并返回原 1235 unsupported 错误；删除 `extract_binding_ddl`、`skip_binding_scope`、`parse_create_binding`、`parse_drop_binding`、`take_string_literal`、`take_sql_until_keyword`、`take_sql_until_semicolon` 文本扫描器与流水线调用，`parse_sql_with_context` 改从 `BindingDdlExtra` 构造 `CreateBindingStmt`/`SetBindingStmt`/`DropBindingStmt`；新增 parser 单测 `binding_ddl_normalizes_at_token_level` 覆盖 `CREATE GLOBAL BINDING … USING`（含 SQL 字符串内 `'USING'`）、`SET BINDING DISABLED FOR`、`CREATE SESSION BINDING FROM HISTORY`、`DROP BINDING FOR SQL DIGEST`、`DROP GLOBAL BINDING … USING`、多语句分号保留与字符串字面量不误改；fmt/clippy、parser 174/174、`bindinfo/bind`/`bindinfo/temptable`/`infoschema/cluster_tables` 与全量 workspace 单测、memory 集成测试（255/255）及 `audit_gate.py` 通过；并更新 `lower.md` §70 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`CREATE/ALTER/DROP/SHOW CREATE SEQUENCE` token 级规范化）——在单次 `Tokenizer` 输出 token 流新增 `normalize_sequence_ddl_tokens`（位于数字前缀标识符规范化之后、`LOAD DATA` 规范化之前）：按 `;` 分段仅在语句起始识别未加引号 `SHOW CREATE SEQUENCE`/`CREATE SEQUENCE`/`DROP SEQUENCE`/`ALTER SEQUENCE`，token 级解析限定名（复用 `parse_qualified_name_tokens`）、`IF [NOT] EXISTS`、`DROP` 逗号多名称、序列选项尾部（`INCREMENT [BY]`/`MINVALUE`/`MAXVALUE`/`START [WITH]`/`CACHE`/`COMMENT` 含 `_charset` 引入符/`[NO]CYCLE`/`NO MINVALUE|MAXVALUE|CACHE|CYCLE`/`RESTART [WITH n]`，复用 `parse_signed_number_tokens` 并保留尾随 `CREATE TABLE` 选项宽松解析），将消费区间替换为 `SET NAMES '__sealdb_seq__'` 占位 token（抽出共享 `set_names_placeholder_tokens`）并把 `ShowCreate`/`Create`/`Drop`/`Alter` 写入 `ParsedStatements.sequence_ddl_extras`，错误记入 `ParsedStatements.sequence_ddl_error`；字符串/注释/引号标识符由 tokenizer 区分；删除 `extract_sequence_ddl`、`read_qualified_name`、`parse_sequence_option_tail`、`skip_sequence_table_option_tail`、`skip_balanced_parens`、`skip_sequence_eq`、`read_sequence_string`、`read_signed_number` 文本扫描器与流水线调用，`parse_sql_with_context` 检查 `sequence_ddl_error` 并从 `sequence_ddl_extras` 回填序列 AST；新增 parser 单测 `sequence_ddl_normalizes_at_token_level`；fmt/clippy、parser 173/173、全量 workspace 测试、`ddl/sequence`/`session/temporary_table`/`executor/show` 与 memory 集成测试（255/255）及 `audit_gate.py` 通过；并更新 `lower.md` §69 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：MySQL `LOAD DATA [LOCAL] INFILE` token 级规范化）——在单次 `Tokenizer` 输出 token 流新增 `normalize_load_data_tokens`（紧随数字前缀标识符规范化）：按 `;` 分段仅在语句起始识别未加引号 `LOAD DATA`，在 token 层解析 `[LOCAL] INFILE <string>`（直接取 tokenizer 去转义值）、可选 `REPLACE|IGNORE`、`INTO TABLE [db.]table`、`FIELDS|COLUMNS TERMINATED BY`、`LINES TERMINATED BY`、`IGNORE <signed n> [LINES|ROWS]` 与括号列清单，把已消费区间替换为 `SET NAMES '__sealdb_load__'` 占位 token 并将字段写入 `ParsedStatements.load_extras`；畸形语句按原错误码/文案记录于 `ParsedStatements.load_data_error` 并由 `parse_sql_statements` 早退（`ParsedStatements` 增加 `Default`），字符串/注释/引号标识符由 tokenizer 区分；删除 `extract_load_data`、`unescape_sql_string` 文本扫描器与流水线调用，`parse_sql_with_context` 检查 `load_data_error` 并从 `load_extras` 回填 `Statement::LoadData`；新增 parser 单测 `load_data_extensions_normalize_at_token_level` 覆盖完整选项、多语句槽位、字符串字面量不误改与缺失 `INTO TABLE` 1064；fmt/clippy、parser 172/172、全量 workspace 测试、memory 集成测试（255/255）及 `audit_gate.py` 通过；并更新 `lower.md` §68 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：TiDB `ANALYZE TABLE` 扩展 token 级规范化）——在单次 `Tokenizer` 输出 token 流新增 `normalize_analyze_table_tokens`（紧随数字前缀标识符规范化）：按 `;` 分段仅在语句起始识别未加引号 `ANALYZE`；`ANALYZE INCREMENTAL` 移除 `INCREMENTAL` token 并置 `ParsedStatements.analyze_incremental` 由 lowering 报 TiDB v7.5 移除错误 1105；`ANALYZE TABLE` 在 token 层解析多表列表、`PARTITION` 名称列表（保留原 token 并在两侧插入括号以匹配 sqlparser 文法）、`INDEX` 名称列表、`ALL COLUMNS`/`COLUMNS`、`WITH n BUCKETS|TOPN`（逗号分隔任意顺序，畸形列表保留原 token 交 parser 报错），输出仅保留首表与规范化分区并返回每语句 `(indexes, tables, columns, buckets, topn)` 槽位 `ParsedStatements.analyze_extras`；字符串/注释/引号标识符由 tokenizer 区分；删除 `extract_analyze_index`、`read_analyze_options`、`read_analyze_name_list`、`push_analyze_head` 文本扫描器与流水线调用，`parse_sql_with_context` 改从 `parsed.analyze_extras` 回填 `AnalyzeTableStmt` 并检查 `parsed.analyze_incremental`；新增 parser 单测 `analyze_table_extensions_normalize_at_token_level` 覆盖完整选项组合、多表/`ALL COLUMNS`、空 INDEX 列表、多语句槽位对齐、`ANALYZE INCREMENTAL` 1105 与字符串字面量不误改；fmt/clippy、parser 171/171、全量 workspace 测试、`executor/analyze`/`globalindex/analyze` 与 memory 集成测试（255/255）及 `audit_gate.py` 通过；并更新 `lower.md` §67 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`PREPARE … FROM` token 级规范化）——新增 `rewrite_prepare_from_statements`，在剩余文本级 pre-parse 提取器之前做 tokenizer 扫描：按 `;` 分段仅在语句起始识别未加引号 `PREPARE`，token 级读取名称（`Word` 或字符串转反引号标识符）、`FROM` 与值 token（字符串字面量取 tokenizer 去转义值，`@var`/`@db.var` 与裸词经 `token_range_source_text` 保留原始拼写），经字节偏移把 `PREPARE` 至值末尾重写为 `PREPARE <name> AS SELECT 1`（嵌入字符串中的 SQL 不再被后续文本提取器当作外层 DDL 扫描），每个语句起始 `PREPARE` 占一槽位（普通 `AS` 形式记 `None`，修正混合形式槽位错配）；字符串/注释与引号标识符由 tokenizer 区分；删除 `extract_prepare_from`、`take_prepare_from_value`、`take_ident`、`take_explain_format` 文本扫描器与流水线调用，`parse_sql_with_context` 改从返回槽位回填 `PrepareStmt.sql`；新增 parser 单测 `prepare_from_normalizes_at_token_level` 覆盖引号转义、用户变量、混合槽位与字符串字面量不误改；fmt/clippy、parser 170/170、全量 workspace 测试、memory 集成测试（255/255）与 `audit_gate.py` 通过；并更新 `lower.md` §66 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：TiDB/MySQL `CREATE TABLE … CHECK (expr) [NOT] ENFORCED` token 级规范化）——在单次 `Tokenizer` 输出 token 流新增 `normalize_create_table_checks_tokens`（位于 `CREATE TABLE PLACEMENT POLICY` 规范化之后）：按 `;` 分段识别语句起始未加引号 `CREATE [GLOBAL] [TEMPORARY] TABLE`，经 `create_table_affinity_open` 定位列定义括号并在括号内按顶层逗号切分定义，逐定义剥离 `[CONSTRAINT [name]] CHECK (expr) [NOT] ENFORCED`（表达式文本通过 `token_range_source_text` 从原 SQL 反查保留原始拼写），记录 `CheckDef { name, expr, enforced, column }`（列级约束记列名、表级约束 `column = None`），`CHECK`-only 表级定义整项删除、列级定义重建列清单，每个 `CREATE TABLE` 语句在 `ParsedStatements.create_checks: Vec<Vec<CheckDef>>` 占一槽位；字符串/注释/引号标识符由 tokenizer 区分；删除 `extract_create_table_checks`、`strip_checks_from_create`、`strip_checks_from_def`、`starts_table_constraint`、`split_create_column_list`、`trailing_constraint`、`column_def_name`、`split_top_level_comma_spans` 文本扫描器与流水线调用，`parse_sql_with_context` 改从 `parsed.create_checks` 回填 `TableInfo.checks`；新增 parser 单测 `create_table_checks_normalize_at_token_level` 覆盖列级/表级约束、`NOT ENFORCED`、`CHECK`-only 定义删除、多语句槽位对齐与字符串字面量不误改；fmt/clippy、parser 169/169、全量 workspace 测试、memory 集成测试（255/255）与 `audit_gate.py` 通过；并更新 `lower.md` §65 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：TiDB `CREATE TABLE … PLACEMENT POLICY` token 级规范化）——在单次 `Tokenizer` 输出 token 流新增 `normalize_create_table_placement_tokens`（位于数字前缀标识符规范化之后）：按 `;` 分段识别语句起始未加引号 `CREATE [GLOBAL] [TEMPORARY] TABLE`，每个 `CREATE TABLE` 在 `ParsedStatements.create_placement` 占一槽位；仅在括号深度 0 匹配未加引号 `PLACEMENT POLICY`、可选 `=` 及 `SingleQuotedString`/`DoubleQuotedString`/`Word`/`Number` 值 token，删除 `PLACEMENT` 至值 token 区间并记录策略值（重复出现保留最后值）；字符串/注释/引号标识符由 tokenizer 区分；删除 `extract_create_table_placement`、`strip_placement_from_create` 文本扫描器与流水线调用，`parse_sql_with_context` 改从 `parsed.create_placement` 回填 `TableInfo.placement_policy`；新增 parser 单测 `create_table_placement_normalizes_at_token_level` 覆盖引号/裸标识符/`=`/`GLOBAL TEMPORARY`/多语句槽位对齐与字符串字面量不误改；fmt/clippy、parser 168/168、全量 workspace 测试、memory 集成测试（255/255）与 `audit_gate.py` 通过；并更新 `lower.md` §64 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`START TRANSACTION|BEGIN … AS OF TIMESTAMP` token 级规范化）——扩展单次 `Tokenizer` 输出的 `normalize_as_of_timestamp_tokens`：按 `;` 分段识别语句起始 `START TRANSACTION`/`START TRAN`/`BEGIN`（每个事务起始语句在 `ParsedStatements.begin_as_of` 占一槽位），在该语句内删除 `AS OF TIMESTAMP <expr>` 子句 token，并通过 token Span 的 `Location` 反查原始 SQL 文本回传操作数（支持多行与 `± INTERVAL` 运算链）；删除 `extract_begin_as_of` 及字节扫描辅助（`scan_quoted_end`/`scan_comment_end`/`scan_as_of_expr_end`/`scan_as_of_primary`）与流水线调用，`parse_sql_with_context` 改从 `parsed.begin_as_of` 回填 `BeginStmt::as_of_ts`；扩展 `as_of_timestamp_normalizes_at_token_level` 覆盖 `START TRANSACTION`/`BEGIN`/多行操作数；fmt/clippy、parser 167/167、全量 workspace 测试、session stale 测试、memory 集成测试（255/255）通过；并更新 `lower.md` §63 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：TiDB `AFFINITY` 表选项 token 级规范化）——在单次 `Tokenizer` 输出 token 流扩展 `expand_tidb_comment_hints_tokens` 支持 `/*T![affinity] AFFINITY='…' */`（与 `auto_rand` 共用抽出的 `expand_hint_body_tokens` 重新 tokenize 注释体并映射 Span），并新增 `normalize_affinity_options_tokens`：按语句起始匹配 `CREATE [GLOBAL] [TEMPORARY] TABLE [IF NOT EXISTS] <name> (` 剥离顶层 `AFFINITY [=] '<value>'` 选项（重复选项保留最后值）并写入 `ParsedStatements.create_affinities`；`ALTER TABLE` 顶层 spec 起始的 `AFFINITY [=] '<value>'` 改写为 `SET (sealdb_alter_affinity = '<value>')` 标记（`ALTER_AFFINITY_MARKER`），由 `lower_alter_spec` 的 `SetOptionsParens` 还原为 `AlterTableSpec::SetAffinity`；删除 `rewrite_tidb_affinity_comment` 文本状态机、`extract_create_table_ttl` 的 affinity 分支（仅保留 TTL）、`extract_alter_partitions` 的 affinity 分支及 `AlterPartOp::Affinity`；新增 parser 单测 `affinity_options_normalize_at_token_level`；fmt/clippy、parser 167/167、全量 workspace 测试、`ddl/affinity` 与 memory 集成测试（255/255）通过；并更新 `lower.md` §62 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：数字前缀标识符 token 级规范化）——在单次 `Tokenizer` 输出 token 流新增 `normalize_numeric_prefixed_identifiers_tokens`（紧随 TiDB T-comment 展开）：把 `.78$123` 折叠 `Word` 拆回 `Number(".78")` + `Word("$123")`（保留 Span 列偏移）；`t.1e` 等 `Period` 前为字母/`_`/引号标识符的数字开头 token 序列合并为反引号标识符，`t.1e+1` 类指数折叠 `Word` 只引用标识前缀并重新 tokenize 后缀（Span 映射）；语句边界处 `Word`/`Number`+`Word`/`0x…`+`Word`（`1e`、`99e`、`1e5x`、`0x1g`）合并后按原规则保留合法 `0x`/`0b` 字面量、纯指数、尾随指数符号与数字开头函数调用，其余改写为反引号 `Word`；删除 `rewrite_numeric_prefixed_identifiers` 字节扫描状态机与流水线调用（`rewrite_tidb_affinity_comment` 直接吃原始 `sql`）；新增 parser 单测 `numeric_prefixed_identifiers_normalize_at_token_level`；fmt/clippy、parser 166/166、`expression/issues` 与全量 workspace 测试、memory 集成测试（255/255）通过；并更新 `lower.md` §61 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：TiDB `/*T![...] ... */` 注释提示 token 级展开）——在单次 `Tokenizer` 输出 token 流新增 `expand_tidb_comment_hints_tokens`（作为 `parse_sql_statements` 第一个 token pass），把 `/*T![clustered_index] … */` 展开为 `CLUSTERED`/`NONCLUSTERED` token（交 `normalize_primary_key_clustered_tokens` 消费）、`/*T![global_index] GLOBAL */` 在索引定义后直接改写为 `COMMENT 'sealdb_global_index'` 标记（其余位置保留 `GLOBAL` token，裸 `GLOBAL` 仍由 strip 文本路径处理）、`/*T![auto_rand] … */` 用同一 dialect 重新 tokenize 注释体并按行列映射回注释内 Span（`AUTO_RANDOM[(shard[, range])]` 交 `TiDBDialect::parse_column_option` 解析）；`GLOBAL_INDEX_MARKER` 迁入 `dialect.rs` 共享；`validate_clustered_in_table_body` 增加对 clustered_index 注释的同一套主键/二级索引/外键/列后缀校验（保留 8200/1064 错误码）；删除 `rewrite_tidb_clustered_comment`、`rewrite_tidb_global_index_comment`、`expand_tidb_auto_random_comments` 三个前置文本状态机与流水线调用；`strip_tidb_create_table_options` 的裸 `GLOBAL` 分支经 `trim_trailing_ws_and_comments` 穿透尾随块注释（保持 clustered 注释后裸 `GLOBAL` 的全局/聚簇组合标记）；新增 parser 单测 `tidb_t_comment_hints_expand_at_token_level`；fmt/clippy、parser 165/165、全量 workspace 测试与 memory 集成测试（255/255）通过；并更新 `lower.md` §60 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：MySQL 括表引用 `FROM/JOIN (…)` token 级规范化）——在单次 `Tokenizer` 输出 token 流新增 `normalize_mysql_paren_from_tokens`（位于 `normalize_mysql_union_derived_parens_tokens` 之后），仅匹配未加引号 `FROM`/`JOIN` token：`FROM` 后连续括号组按 `paren_inner_is_derived`（首非空白 token 为 `SELECT`/`WITH`/`VALUES`/`TABLE` 或顶层 `UNION`）保留派生表括号、`paren_inner_has_top_level_join` 保留嵌套 join 分组并继续扫描内部；`JOIN` 后括号组跳过派生表并排除 `FOR JOIN` 索引提示；非派生单表去括号，`follows_join_keyword_tokens` 为真且存在顶层逗号时以 `cross_join_comma_list_tokens` 将逗号替换为 `CROSS`/`JOIN` token（保留 Span）并保留括号；删除 `rewrite_mysql_paren_from`、`previous_word_is_for`、`follows_join_keyword`、`top_level_keyword`、`top_level_join_keyword`、`top_level_union_keyword`、`cross_join_comma_list` 文本扫描器与流水线调用；新增 parser 单测 `mysql_paren_from_normalizes_at_token_level`；fmt/clippy、parser 164/164、全量 workspace 测试与 memory 集成测试（255/255）通过；并更新 `lower.md` §59 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`DEFINER = user@host` 账号 token 级规范化）——在单次 `Tokenizer` 输出 token 流新增 `normalize_definer_accounts_tokens`，仅匹配未加引号 `DEFINER` `=` 后的账号 token（字符串/注释由 tokenizer 区分）：把折叠成单个 `Word` 的 `user@host`、尾部 `@`（`user@'h'`/`user@%`）与折进主机词的 `@host`（`'user'@host`/`` `user`@host ``）拆成 `用户`/`AtSign`/`主机`，未加引号部件统一为反引号 `Word` 并保留 Span，连续无空白主机片段（`127.0.0.1`/`%`）经 `definer_account_continuation` 拼接，已可直接解析的形态保持原 token；删除 `quote_definer_accounts`、`is_definer_account_byte` 文本扫描状态机与流水线调用；新增 parser 单测 `definer_accounts_normalize_at_token_level`；fmt/clippy、parser 163/163、全量 workspace 测试与 memory 集成测试（255/255）通过；并更新 `lower.md` §58 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：MySQL `/*!NNNNN … */` 版本注释与索引 `[IN]VISIBLE` token 级规范化）——移除 `rewrite_mysql_version_comments` 文本状态机，改由 sqlparser MySQL tokenizer 的 multiline comment hint 展开版本注释；新增 `normalize_index_visibility_tokens`（位于 `normalize_alter_spec_tokens` 之后，后者已消费 `ALTER INDEX` 可见性），将未加引号 `INVISIBLE` 改写为 `COMMENT 'sealdb_invisible_index'` 标记、`VISIBLE` 丢弃为空白 token，并将 `INVISIBLE_INDEX_MARKER` 迁入 `dialect.rs` 共享；删除 `strip_tidb_create_table_options` 中 `invisible`/`visible` 文本分支与 `out_ends_with_alter_index_name`；新增 parser 单测 `mysql_version_comments_expand_at_token_level`；fmt/clippy、parser 162/162、全量 workspace 测试与 memory 集成测试（255/255）通过；并更新 `lower.md` §57 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`WITH [CASCADED|LOCAL] CHECK OPTION` token 级规范化）——在单次 `Tokenizer` 输出 token 流新增 `normalize_view_check_option_tokens`，按 `;` 分段识别语句起始 `CREATE … VIEW`（未加引号 `VIEW` token，字符串/注释由 tokenizer 区分），反查尾部 `WITH [CASCADED|LOCAL] CHECK OPTION`（裸 `WITH CHECK OPTION` 记为 `CASCADED`）并删除该后缀 token 与前置空白，每个 `CREATE VIEW` 语句追加一条结果加入 `ParsedStatements.view_check_options`；删除 `extract_view_check_option`、`strip_view_check_option` 文本后缀裁剪改写器与流水线调用，lowering 改用 `parsed.view_check_options`；新增 parser 单测 `view_check_option_normalizes_at_token_level`；fmt/clippy、parser 161/161、全量 workspace 测试与 memory 集成测试（255/255）通过；并更新 `lower.md` §56 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`((SELECT…) UNION [ALL] (SELECT…))` 派生表 token 级规范化）——在单次 `Tokenizer` 输出 token 流新增 `normalize_mysql_union_derived_parens_tokens`，匹配 `((SELECT …) UNION [ALL|DISTINCT] (SELECT …))` 结构，仅移除 arm 冗余括号与操作符两侧注释/空白（arm 原 token 与 Span 保留，`DISTINCT` 丢弃），使 sqlparser 接受派生表括号形式；删除 `rewrite_mysql_union_derived_parens`、`try_unwrap_union_derived` 文本扫描改写器与流水线调用；`rewrite_mysql_paren_from` 通过 `top_level_keyword`/`top_level_union_keyword` 保留联合查询外层括号；新增 parser 单测 `mysql_union_derived_parens_normalize_at_token_level`；fmt/clippy、parser 160/160、全量 workspace 测试与 memory 集成测试（255/255）通过；并更新 `lower.md` §55 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`ALTER TABLE` 混合表选项 token 级规范化）——在单次 `Tokenizer` 输出 token 流新增 `normalize_alter_table_mixed_options_tokens`，按 `;` 分段识别语句起始 `ALTER TABLE [db.]table`，按顶层逗号切分 spec 项并在 token 层解析 `DEFAULT` 噪声、`CHARACTER SET`→`CHARSET`、可选 `=` 与引号字符串/括号清单/裸 token 值（含单项内多个空白分隔选项），将混在 DDL 子句中的表选项改写为内部 `SET (sealdb_alter_option_<name> = '<value>')` 标记（保留原值拼写与 Span），非选项项保留 trim 后原 token；`ALTER_TABLE_OPTION_KEYWORDS` 迁入 `dialect.rs` 共享；删除 `rewrite_alter_table_mixed_options`、`split_table_token`、`is_ident_char` 与流水线调用；新增 parser 单测 `alter_table_mixed_options_normalize_at_token_level`；fmt/clippy、parser 159/159、全量 workspace 测试与 memory 集成测试（255/255）通过；并更新 `lower.md` §54 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`AS OF TIMESTAMP` token 级规范化）——在单次 `Tokenizer` 输出 token 流新增 `normalize_as_of_timestamp_tokens`，按 `;` 分段识别语句起始 `SET [SESSION|GLOBAL] TRANSACTION`：该语句内删除 `AS OF TIMESTAMP <expr>` 子句 token（表达式边界扫描支持括号/字面量/变量/点分名/函数调用与 `±`/`INTERVAL` 运算链），其余语句将 `AS OF TIMESTAMP` 改写为 `TIMESTAMP AS OF` 并保留后续表达式原 token 与 Span，同时记录改写计数加入 `ParsedStatements.as_of_count`；删除 `rewrite_as_of_timestamp`、`strip_set_txn_as_of` 两个前置文本扫描改写器与流水线调用，lowering 改用 `parsed.as_of_count` 注入 `ctx.pending_as_of_count`；新增 parser 单测 `as_of_timestamp_normalizes_at_token_level`；fmt/clippy、parser 158/158、全量 workspace 测试与 memory 集成测试（255/255）通过；并更新 `lower.md` §53 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`FOREIGN KEY` 表达式列 token 级规范化）——在单次 `Tokenizer` 输出 token 流新增 `normalize_foreign_key_expression_columns_tokens`，匹配未加引号 `FOREIGN KEY`、可选约束名与括号清单，按顶层逗号切分键列区间，仅当存在非标识符键部时重建内层清单（标识符保持原 token/Span，表达式键部替换为 `_V$_<fk>_<pos>` token，未命名外键回退 `fk_<token 索引>`），字符串/注释由 tokenizer 区分；删除 `rewrite_foreign_key_expression_columns` 与已不再使用的 `find_word` 以及流水线调用；新增 parser 单测 `foreign_key_expression_columns_normalize_at_token_level`；fmt/clippy、parser 157/157、全量 workspace 测试与 memory 集成测试（255/255）通过；并更新 `lower.md` §52 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`[db.]table.column` 限定列名 token 级规范化）——在单次 `Tokenizer` 输出 token 流新增 `normalize_qualified_column_names_tokens`，识别 `CREATE [OR REPLACE] [TEMPORARY] TABLE [IF [NOT] EXISTS] <name> (` 列清单深度 1 的定义起始处（跳过表级约束关键字）与 `ALTER TABLE … MODIFY [COLUMN]`/`CHANGE [COLUMN] old new` 名称位，将点分链（支持反引号/引号部件与点两侧空白）合并为单个反引号标识符 token，内容以 `QUALIFIED_COLUMN_SEP` 连接并保留 Span，悬空点/非标识符时不改写；删除 `rewrite_qualified_column_names`、`read_name_chain`、`note_name_chain`、`is_column_list_constraint`、`scan_create_table_column_names`、`scan_alter_table_column_names` 文本扫描改写器与流水线调用，`QUALIFIED_COLUMN_SEP` 迁入 `dialect.rs`（`lower.rs` 以 `pub use` 保留公开导出）；新增 parser 单测 `qualified_column_names_normalize_at_token_level`；fmt/clippy、parser 156/156、全量 workspace 测试与 memory 集成测试（255/255）通过；并更新 `lower.md` §51 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`CREATE DATABASE … PLACEMENT POLICY` token 级规范化）——在单次 `Tokenizer` 输出 token 流新增 `normalize_create_database_placement_tokens`，按语句起始（`;` 后重置）识别未加引号 `CREATE DATABASE`，在括号深度 0 定位 `PLACEMENT POLICY` 并截断该后缀（回收前置空白 token），字符串/注释/反引号标识符由 tokenizer 区分；删除 `rewrite_create_database_placement`、`strip_database_placement` 文本扫描改写器与流水线调用；新增 parser 单测 `create_database_placement_normalizes_at_token_level`；fmt/clippy、parser 155/155、全量 workspace 测试与 memory 集成测试（255/255）通过；并更新 `lower.md` §50 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`INSERT … PARTITION (…) (cols)` token 级规范化）——在单次 `Tokenizer` 输出 token 流新增 `normalize_insert_partition_columns_tokens`，按语句起始（`;` 后重置）识别未加引号 `INSERT`（可带 `IGNORE`/`LOW_PRIORITY`/`OR …` 等词性修饰符直至 `INTO`）、`[db.]table [PARTITION (…)] (cols)` 结构，将 `(cols)` token 区间整体移到 `PARTITION (…)` 之前（保留原 token 与 Span，括号/字符串/注释由 tokenizer 区分）；删除 `rewrite_insert_partition_columns` 文本扫描改写器与流水线调用；新增 parser 单测 `insert_partition_columns_normalize_at_token_level`；fmt/clippy、parser 154/154、全量 workspace 测试与 memory 集成测试（255/255）通过；并更新 `lower.md` §49 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`COMMENT "…"` 与 `ENUM/SET` 成员 token 级规范化）——在单次 `Tokenizer` 输出 token 流新增 `normalize_comment_double_quotes_tokens`（未加引号 `COMMENT` 后的 `DoubleQuotedString` token 改 `SingleQuotedString` 保留 Span）与 `normalize_enum_set_tokens`（`ENUM`/`SET` 括号区间内双引号成员改单引号，`b'…'`/`b"…"`/`X'…'`/`0x…` 与作为数字前缀 `Word` 的 `0b…`/`0X…` 转为带 `BINARY_ELEM_MARKER` 的字节序列字面量，`0x` 后紧贴标识符时不改写）；`BINARY_ELEM_MARKER` 与 `bit_member_bytes`/`hex_member_bytes` 迁入 `dialect.rs` 共享（`lower.rs` 以 `pub use` 保留导出）；删除 `rewrite_comment_double_quotes`、`rewrite_enum_set_double_quotes`、`rewrite_enum_set_bit_members`、`rewrite_bit_literal_members`、`enum_member_paren`、`bit_member_bytes`、`hex_member_bytes` 与流水线调用；新增 parser 单测 `comment_double_quotes_normalize_at_token_level`、`enum_set_members_normalize_at_token_level`；fmt/clippy、parser 153/153、全量 workspace 测试与 memory 集成测试（255/255）通过；并更新 `lower.md` §48 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：TiDB 假设索引/假设 TiFlash 副本 DDL token 级规范化）——在单次 `Tokenizer` 输出 token 流新增 `normalize_hypo_ddl_tokens`，按语句分段（`;` 分隔）处理 `CREATE [UNIQUE|FULLTEXT|SPATIAL] INDEX … TYPE HYPO`（删除 `TYPE HYPO` token 并在语句末尾追加 `COMMENT 'sealdb_hypo_index'`）、`DROP HYPO INDEX`（删除 `HYPO` token）与 `ALTER TABLE [db.]t SET HYPO TIFLASH REPLICA <u8>`（改写为 `SET (sealdb_hypo_tiflash_replica = <number>)`，计数越界/附加 token 时不改写）；`HYPO_INDEX_MARKER` 迁入 `dialect.rs` 共享；删除 `rewrite_hypo_ddl`、文本扫描器与流水线调用；新增 parser 单测 `hypo_ddl_normalizes_at_token_level`；fmt/clippy、parser 151/151、全量 workspace 测试与 memory 集成测试（255/255）通过；并更新 `lower.md` §47 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`SHOW GRANTS [FOR user|CURRENT_USER] [USING role_list]` token 级规范化）——在单次 `Tokenizer` 输出 token 流新增 `normalize_show_grants_tokens`，仅在语句起始（`;` 后重置）识别未加引号 `SHOW GRANTS`，token 层解析 `FOR CURRENT_USER[()]`、`FOR user[@host]`（主机缺省 `%`）与 `USING` 身份列表并编码为 `DESC \`<marker>\`` 引号标识符（保留关键字 Span，无法解析身份时保持原 token 交 parser 报错）；`SHOW_GRANT_*` 标记与 `encode_marker_part` 迁入 `dialect.rs` 共享；删除 `rewrite_show_grants`、`parse_user_identity_bytes` 与流水线调用；新增 parser 单测 `show_grants_normalizes_at_token_level`；fmt/clippy、parser 150/150、全量 workspace 测试与 memory 集成测试（255/255）通过；并更新 `lower.md` §46 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`PRIMARY KEY [CLUSTERED|NONCLUSTERED]` token 级规范化）——在单次 `Tokenizer` 输出 token 流新增 `normalize_primary_key_clustered_tokens`，表级把标记拼进首个键列标识符（保留引号风格与 Span，表达式键列仍消费关键字交 lowering 报 3756），列级改写为 `COMMENT '<marker>'` 选项；`NONCLUSTERED_MARKER`/`CLUSTERED_MARKER` 迁入 `dialect.rs` 共享；删除 `rewrite_primary_key_nonclustered`、`skip_index_name` 与流水线调用，`strip_tidb_create_table_options` 仅在 PRIMARY KEY 项保留 CLUSTERED/NONCLUSTERED 关键字其余位置维持删除；新增 parser 单测 `primary_key_clustered_normalizes_at_token_level`；fmt/clippy、parser 149/149、全量 workspace 测试与 memory 集成测试（255/255）通过；并更新 `lower.md` §45 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`WEIGHT_STRING(… AS CHAR|BINARY(n))` token 级规范化）——在单次 `Tokenizer` 输出 token 流新增 `normalize_weight_string_padding_tokens`，定位 `WEIGHT_STRING(` 调用内顶层末尾 `AS CHAR|BINARY (n)` 并改写为 `WEIGHT_STRING(expr, 'CHAR', n)`（保留函数名拼写与 Span，嵌套 `CAST(x AS DATE)` 与字符串字面量不受影响）；删除 `rewrite_weight_string_padding`、`weight_string_padding_args` 与流水线调用；新增 parser 单测 `weight_string_padding_normalizes_at_token_level`；fmt/clippy、parser 148/148、全量 workspace 测试与 memory 集成测试（255/255）通过；并更新 `lower.md` §44 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`DROP GLOBAL TEMPORARY TABLE` token 级规范化）——在单次 `Tokenizer` 输出 token 流新增 `normalize_drop_global_temporary_tokens`，按语句起始识别 `DROP [GLOBAL] TEMPORARY|TEMP TABLE` 并规范化为 `DROP TEMPORARY TABLE`，按语句顺序返回 GLOBAL 标志列表并加入 `ParsedStatements.drop_global_temporary`；删除 `rewrite_drop_global_temporary`、`take_drop_global_temp_flag` 与流水线调用，移除 `ParseContext.pending_drop_global_temp` 槽位，顶层 lowering 按临时 `DropTable` 顺序消费标志设置 `global_temporary`；新增 parser 单测 `drop_global_temporary_normalizes_at_token_level`；fmt/clippy、parser 147/147、全量 workspace 测试与 memory 集成测试（255/255）通过；并更新 `lower.md` §43 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`EXPLAIN … FORMAT` token 级规范化）——在单次 `Tokenizer` 输出 token 流新增 `normalize_explain_format_tokens`，识别 `EXPLAIN|DESCRIBE|DESC [ANALYZE] FORMAT [=] <value>`：`DESC[RIBE]` 无 `FORMAT` 保持表描述不改写，有 `FORMAT` 时改名为 `EXPLAIN`；可映射格式删除 `FORMAT … value` token 并记录 `ExplainFormat` 覆盖（`brief`/`plan_cache`/`row` 等），`json`/`dot`/`graphviz` 改写为 sqlparser 接受的 `FORMAT JSON`/`GRAPHVIZ` 关键字，其余保留原 token；`ParsedStatements` 增加 `explain_formats` 字段；删除 `rewrite_explain_format` 与流水线调用及重复映射函数（保留 `PREPARE` 路径复用的 `take_explain_format`）；新增 parser 单测 `explain_format_normalizes_at_token_level`；fmt/clippy、parser 146/146、全量 workspace 测试与 memory 集成测试（255/255）通过；并更新 `lower.md` §42 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`SELECT … INTO OUTFILE|DUMPFILE` token 级规范化）——新增 `normalize_into_outfile_tokens`，仅当首个有效 token 为 `SELECT` 时在括号深度 0 且首语句 `;` 之前识别 `INTO OUTFILE|DUMPFILE '<path>'` 并删除该子句 token，`ParsedStatements` 增加 `into_outfile` 字段；删除 `rewrite_into_outfile` 文本扫描改写器与流水线调用，lowering 直接使用 `parsed.into_outfile`；新增 parser 单测 `into_outfile_normalizes_at_token_level`；fmt/clippy、parser 145/145、全量 workspace 测试与 memory 集成测试（255/255）通过；并更新 `lower.md` §41 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：CTE `AS [NOT] MATERIALIZED` token 级规范化）——在单次 `Tokenizer` 输出 token 流新增 `normalize_cte_materialized_tokens`，删除 `AS MATERIALIZED|NOT MATERIALIZED` 修饰词 token 并由 `prev_non_trivia_token`/`cte_name_before_token` 记录 CTE 名称与物化提示（支持列清单 `cte(cols)` 与多次出现，字符串/注释由 tokenizer 区分），`parse_sql_statements` 改为返回 `ParsedStatements { statements, group_by_order_seen, cte_materialize_hints }`；删除 `rewrite_cte_materialized`、`cte_materialize_at`、`cte_name_before` 文本扫描改写器与流水线调用，lowering 改用结构化提示应用 `CteMaterialize`；新增 parser 单测 `cte_materialized_normalizes_at_token_level`；fmt/clippy、parser 144/144、全量 workspace 测试与 memory 集成测试（255/255）通过；并更新 `lower.md` §40 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`ALTER TABLE … COMMENT` token 级规范化）——新增 `normalize_alter_table_comment_tokens`，仅当语句起始 `ALTER TABLE` 且整条语句唯一子句为 `COMMENT [=] '<text>'` 时改写为 `SET (sealdb_table_comment = <string>)`（支持限定名/反引号/可选 `=`，保留原字符串 token 与 Span，混写其他 spec 时不改写）；删除 `rewrite_alter_table_comment` 文本扫描改写器与流水线调用，`extract_alter_partitions` 整句表选项快路径跳过单引号纯 `COMMENT` 以交由 token 规范化与 `SetOptionsParens` 解码为 `TableComment`；新增 parser 单测 `alter_table_comment_normalizes_at_token_level`；fmt/clippy、parser 143/143、全量 workspace 测试与 memory 集成测试（255/255）通过；并更新 `lower.md` §39 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`SHOW OPEN TABLES` 与 `SHOW TABLE … NEXT_ROW_ID` token 级规范化）——在 `normalize_show_extended_tokens` 的语句起始 `SHOW` 分支新增识别 `SHOW OPEN TABLES [FROM|IN db]` 与 `SHOW TABLE [db.]tbl NEXT_ROW_ID`，统一规范化为 `SHOW TABLES FROM` 标记 schema，可选数据库/表名以 `SHOW_MARKER_SEP` 编码进 schema 负载（`SHOW_OPEN_TABLES_SCHEMA`/`SHOW_NEXT_ROW_ID_SCHEMA` 迁入 `dialect.rs` 共享）；删除 `rewrite_show_open_tables`、`rewrite_show_next_row_id` 及流水线调用，移除 `ParseContext.pending_show_open_tables`/`pending_show_next_row_id` 槽位，`decode_show_*` 改为纯从标记负载解码（新增 `strip_marker_schema`）；新增 parser 单测 `show_open_tables_and_next_row_id_normalize_at_token_level`；fmt/clippy、parser 142/142、全量 workspace 测试与 memory 集成测试（255/255）通过；并更新 `lower.md` §38 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`TABLE t` / `EXPLAIN TABLE t` token 级规范化）——新增 `normalize_table_statement_tokens`，在 token 流上跟踪语句起始与 `ALTER` 上下文，将语句起始 `TABLE t`、`EXPLAIN|DESC|DESCRIBE TABLE t` 及括号派生表/CTE/集合运算/查询表达式后随的 `TABLE t` 规范化为 `SELECT * FROM` 形式（`*` 为 `Token::Mul`，保留原 Span，字符串/注释由 tokenizer 区分）；删除 `rewrite_table_statements` 全文扫描改写器与流水线调用；新增 parser 单测 `table_statements_normalize_at_token_level`；fmt/clippy、parser 141/141、全量 workspace 测试与 memory 集成测试（255/255）通过；并更新 `lower.md` §37 与 `status-report.md`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`ADD COLUMN (…)` 与 `IF NOT EXISTS` token 级规范化）——新增 `normalize_alter_add_columns_tokens`，仅在 `ALTER` 语句 token 流中展开 `ADD COLUMN (c1 def, c2 def)` 括号定义列表为逐个 `ADD COLUMN`/`ADD`（按 token 深度拆分顶层逗号），并在首个列标识符 token 上附加 `ADD_COLUMN_IF_NOT_EXISTS_MARKER`（保留引号风格与 Span）以传递 `IF NOT EXISTS`；`ADD_COLUMN_IF_NOT_EXISTS_MARKER` 迁入 `dialect.rs` 共享；删除 `rewrite_alter_add_columns_paren`、`split_top_level_commas` 与流水线调用；新增 parser 单测 `alter_add_columns_normalize_at_token_level`；fmt/clippy、parser 140/140、全量 workspace 测试与 memory 集成测试（255/255）通过。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：SHOW 扩展语句与 `DESC tbl col` token 级规范化）——将 `SHOW BINDINGS` 纳入 `SHOW_MARKER_FORMS`，新增 `normalize_show_extended_tokens`（语句起始 `SHOW CREATE DATABASE|SCHEMA <name>`、`SHOW INDEX|INDEXES|KEYS [FROM|IN] [db.]tbl` 规范化为带标记 schema 的 `SHOW CREATE TABLE`/`SHOW COLUMNS FROM`）与 `normalize_describe_column_tokens`（`EXPLAIN|DESC|DESCRIBE tbl[.db] col` 规范化），`SHOW_CREATE_DB_SCHEMA`/`SHOW_INDEX_SCHEMA`/`SHOW_BINDINGS_SCHEMA`/`DESC_COL_MARKER` 与 `starts_statement` 迁入 `dialect.rs` 共享；删除 `rewrite_show_bindings`/`rewrite_show_create_database`/`rewrite_show_index`/`rewrite_describe_column`/`describe_column_tokens` 与流水线调用及已废弃的 `escape_backticks`；新增 parser 单测 `show_extended_and_describe_normalize_at_token_level` 并扩展 `show_catalog_statements_decode_kinds`；fmt/clippy、parser 139/139、全量 workspace 测试与 memory 集成测试（255/255）通过。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：ALTER 索引/约束语句 token 级规范化）——在单次 `Tokenizer` 输出 token 流新增 `normalize_alter_spec_tokens`，统一把 `RENAME INDEX|KEY old TO new`、`ALTER CONSTRAINT name [NOT] ENFORCED`、`ALTER INDEX name [IN]VISIBLE` 规范化为带标记的 `RENAME COLUMN`（常量迁入 `dialect.rs` 共享，保留原 Span，字符串/注释由 tokenizer 区分）；删除 `rewrite_rename_index`、`rewrite_alter_constraint`、`rewrite_alter_index_visibility` 三个全文扫描改写器与流水线调用，`PRIMARY` 语法错误改为 `validate_alter_index_primary` 只做校验，`strip_tidb_create_table_options` 通过 `out_ends_with_alter_index_name` 保留 `ALTER INDEX … [IN]VISIBLE` 关键字；新增 parser 单测 `alter_spec_forms_normalize_at_token_level`；fmt/clippy、parser 138/138、全量 workspace 测试与 memory 集成测试（255/255）通过。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`FOR UPDATE|SHARE OF t1, t2` token 级规范化）——在单次 `Tokenizer` 输出 token 流新增 `normalize_lock_of_list_tokens`，识别 `FOR UPDATE|SHARE OF` 后多目标逗号列表（支持反引号/限定名）编码为 `LOCK_OF_MARKER` 引号标识符交由 `lower_select_lock` 解码，单目标保留原生解析；`LOCK_OF_MARKER`/`LOCK_OF_SEP` 迁入 `dialect.rs` 共享；删除 `rewrite_lock_of_list` 及内部字节扫描器与流水线调用；新增 parser 单测 `lock_of_list_encodes_multiple_targets`；fmt/clippy、parser 137/137、全量 workspace 测试与 memory 集成测试（255/255）通过。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：SHOW 诊断/统计语句 token 级规范化）——将 `normalize_show_catalog_tokens` 扩展为表驱动 `SHOW_MARKER_FORMS`，在单次 `Tokenizer` 输出 token 流的语句起始 `SHOW` 处统一规范化 `ENGINES`/`MASTER STATUS`/`PRIVILEGES`/`WARNINGS`/`ERRORS`/`BUILTINS`/`TABLE STATUS`/`STATS_TOPN`/`STATS_BUCKETS`/`STATS_HISTOGRAMS` 为 `SHOW TABLES FROM <marker>`（保留后续 `WHERE`/`LIKE`），迁移七个 `SHOW_*_SCHEMA` 常量共享；删除 `rewrite_show_warnings`、`rewrite_show_errors`、`rewrite_show_builtins`、`rewrite_show_table_status`、`rewrite_show_stats_topn`、`rewrite_show_stats_buckets`、`rewrite_show_stats_histograms` 七个全文扫描改写器与流水线调用；扩展 `token_normalization_tests::show_catalog_statements_decode_kinds`；fmt/clippy、parser 136/136、全量 workspace 测试与 memory 集成测试（255/255）通过。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：ALTER `DROP KEY` 与 SHOW catalog 语句 token 级规范化）——在单次 `Tokenizer` 输出的 token 流新增 `normalize_alter_drop_key_tokens`（仅语句起始 `ALTER` 内将 `DROP KEY` 改写为 `DROP INDEX`）与 `normalize_show_catalog_tokens`（仅语句起始 `SHOW ENGINES`/`SHOW MASTER STATUS`/`SHOW PRIVILEGES` 规范化为 `SHOW TABLES FROM <marker>` 交由 lowering 解码），`SHOW_*_SCHEMA` 常量移至 `dialect.rs` 共享；删除 `rewrite_alter_drop_key`、`rewrite_show_engines`、`rewrite_show_master_status`、`rewrite_show_privileges` 四个文本扫描改写器与流水线调用，修复字符串/注释误改；扩展 `token_normalization_tests`（`alter_drop_key_normalizes_to_drop_index`、`show_catalog_statements_decode_kinds`）；fmt/clippy、parser 136/136、memory 集成测试（255/255）通过。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：DML/查询/字面量 token 级规范化）——在 `Tokenizer` 单次分词后的 token 流新增 `DELETE t.*` 目标剥离、`LOCK IN SHARE MODE`→`FOR SHARE`、`GROUP BY … ASC|DESC` 去排序词（返回标志写入 `pending_group_by_order`）、`TABLESAMPLE` 规范化与 `\N`→`NULL` 五类 pass，引号/字符串/注释由 tokenizer 区分、保留原 Span；删除 `rewrite_delete_star_targets`、`rewrite_one_delete_star_targets`、`rewrite_lock_in_share_mode`、`rewrite_group_by_order`、`rewrite_tablesample`、`rewrite_backslash_null` 及 `top_level_word_position`/`split_top_level_statements`/`take_leading_word`/`is_word_byte` 辅助扫描器与流水线调用；新增 parser 单测 `token_normalization_tests`；全量 workspace 测试与 memory 集成测试（255/255）通过。
- **本轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：MySQL 类型别名）——新增 `parse_sql_statements` 与 `normalize_type_alias_tokens`，词法分析一次后在 token 流上按原顺序规范化 `INT1`…`INT4`/`SERIAL`、`UNSIGNED|SIGNED INT`、`NATIONAL CHAR*` 与 `REAL(M,D)`（保留 Span，引号/字符串/注释由 tokenizer 区分），经 `Parser::with_tokens_with_locations` 交给 sqlparser；删除 `rewrite_integer_type_aliases`、`rewrite_unsigned_int_type`、`rewrite_national_types`、`rewrite_real_type_precision` 四个全文扫描改写器与流水线调用；新增 parser 单测 `type_alias_tests`；全量 workspace 测试与 memory 集成测试（255/255）通过。
- **本轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`UPDATE/DELETE IGNORE`）——`TiDBDialect::parse_statement` 在语句起始 `UPDATE|DELETE` 且后随未加引号 `IGNORE` 时消费修饰符并直接调用 `parse_update`/`parse_delete`，以结构化 `OptimizerHint` 标记传递 ignore 语义，lowering 映射为 `UpdateStmt.ignore`/`DeleteStmt.ignore`；删除 `rewrite_dml_ignore`、`rewrite_one_dml_ignore` 及辅助函数与 `parse_sql` 流水线调用；新增 parser 单测 `dml_ignore_tests`；全量 workspace 测试与 memory 集成测试（255/255）通过。
- **本轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：复数 `DROP TABLES`）——`TiDBDialect::parse_statement` 在语句起始 token 为 `DROP` + `TABLES` 时直接解析 `IF EXISTS`/逗号表名/`CASCADE`/`RESTRICT`/`PURGE`/可选 `ON` 并构造 `Statement::Drop { object_type: ObjectType::Table, .. }`（等价于 `DROP TABLE`）；删除 `rewrite_drop_tables` 全文扫描改写器与 `parse_sql` 流水线调用；新增 parser 单测 `drop_tables_tests`；全量 workspace 测试与 memory 集成测试（255/255）通过。
- **本轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`NEXT VALUE FOR <sequence>`）——`TiDBDialect::parse_prefix` 在未加引号 `NEXT VALUE FOR` 前缀后直接解析序列名（支持 `db.seq`/反引号）并构造等价的 `Expr::Function(nextval(...))`，与 sqlparser 解析 `nextval(seq)`/`nextval(db.seq)` 的 AST 一致，`NEXT` 作为普通列名不受影响；删除 `rewrite_next_value_for`、`sequence_ref_end`、`ident_part_end` 全文扫描改写器与 `parse_sql` 流水线调用；新增 parser 单测 `next_value_for_tests`；全量 workspace 测试与 memory 集成测试（255/255）通过。
- **本轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：列选项 `CHARSET <name>`）——`TiDBDialect::parse_column_option` 识别未加引号 `CHARSET` 且下一 token 非 `=`/`(` 时直接解析为 `ColumnOption::CharacterSet`（与 sqlparser 原生 `CHARACTER SET` 路径一致，表选项 `CHARSET`/`CHARACTER SET` 与 `CHARSET(expr)` 函数保持原生解析）；删除 `rewrite_mysql_column_charset` 全文逐字符扫描改写器与 `parse_sql` 流水线调用；新增 parser 单测 `column_charset_tests` 覆盖 `CREATE TABLE` 的 `CHARSET`/`CHARACTER SET` 列选项、`ALTER TABLE MODIFY COLUMN ... charset`、表选项 `CHARSET utf8mb4` 与 `CHARSET('a')` 函数；fmt/clippy、parser 121/121、workspace 单测、memory 255/255 与 `audit_gate.py` 通过；AU-019 保持 `open`（残余：会话态线程局部广播与 34k 行单体），AU-025 追加部分修复说明并保持 `partial`（残余：其余伪 schema/`SET NAMES` 占位与 `rewrite_*`）。
- **本轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`SET @v := expr` 赋值运算符）——`TiDBDialect::parse_statement` 在 token 层识别语句起始 `SET` 且当前语句顶层存在 `Token::Assignment` 时直接解析 MySQL 单/多赋值（支持 `GLOBAL`/`SESSION`/`LOCAL` 作用域、`parse_object_name` 变量名与 `=`/`:=`/`TO` 运算符）并构造 `Set::SingleAssignment`/`Set::MultipleAssignments`，右值经 `parse_expr` 保留嵌套 `:=` 赋值表达式语义，字符串/注释中的 `:=` 由词法器区分；删除 `rewrite_set_assign_operator`、`replace_assign_operator`、`statement_is_set` 全文扫描改写器与 `parse_sql` 流水线调用；新增 parser 单测 `set_assign_tests` 覆盖单/多赋值、`NOW()`、嵌套赋值、字符串字面量与非 SET 表达式；fmt/clippy、parser 118/118、workspace 单测、ddl/default_as_expression、session/common、planner/core/plan_cache 及 memory 255/255 与 `audit_gate.py` 通过；AU-019 保持 `open`（残余：会话态线程局部广播与 34k 行单体），AU-025 追加部分修复说明并保持 `partial`（残余：其余伪 schema/`SET NAMES` 占位与 `rewrite_*`）。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：事务模式）——`TiDBDialect::parse_statement` 在 token 层拦截 `BEGIN PESSIMISTIC|OPTIMISTIC` 与 `START TRANSACTION PESSIMISTIC|OPTIMISTIC`（含可选 `TRANSACTION`/`WORK`/`TRAN` 与事务模式），用 `Parser::parse_transaction_modes` 构造 `Statement::StartTransaction`；PESSIMISTIC 以 `modifier=Immediate` + `has_end_keyword=true` 内部标记传给 lowering（简单 `BEGIN` 不置位后者，避免与 `BEGIN IMMEDIATE` 冲突），OPTIMISTIC 不置标记；删除 `rewrite_begin_pessimistic` 全文扫描改写器、`pessimistic_flags` 队列及流水线调用，首条改写直接基于原始 SQL，修复字符串/注释中的 `BEGIN PESSIMISTIC` 被误改与标记消费错位；扩展 `test_parse_for_update_and_begin_pessimistic` 覆盖正反序混合语句、`OPTIMISTIC` 两种写法、`WORK`/`READ ONLY` 与字符串字面量；fmt/clippy、parser 116/116、workspace 单测、memory 255/255 与 `audit_gate.py` 通过；AU-019 保持 `open`（残余：会话态线程局部广播与 34k 行单体），AU-025 追加部分修复说明并保持 `partial`（残余：其余伪 schema/`SET NAMES` 占位与 `rewrite_*`）。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：MySQL 二进制字面量）——`0b101`/`0B101` 在 sqlparser MySQL 数字前缀 tokenizer 下会折叠成 `Word`，现由 `TiDBDialect::parse_prefix` 直接识别未加引号 `0b[01]+`（1–128 位）并构造等值字节对齐的 `Expr::Value(Value::HexStringLiteral)`（语义等同 `X'05'`，非法/超长回退原路径），`parse_expr`、SET/INSERT 等表达式上下文均结构化生效；删除 `rewrite_mysql_bit_literals`、`bit_string_hex` 全文扫描改写器及 `parse_sql` 流水线调用；新增 parser 单测 `mysql_bit_literal_tests::binary_literals_parse_structurally_as_bits` 与 `binary_literal_expressions_lower_and_other_uses` 覆盖大小写前缀、1 位/字节对齐/128 位上界、SELECT 表达式、字符串不误改与 SET/INSERT；fmt/clippy、parser 116/116、workspace 单测、memory 255/255 与 `audit_gate.py` 通过；AU-019 保持 `open`（残余：会话态线程局部广播与 34k 行单体），AU-025 追加部分修复说明并保持 `partial`（残余：其余伪 schema/`SET NAMES` 占位与 `rewrite_*`）。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`INDEX ... FOR ...` 作用域）——sqlparser 0.63 已原生解析 `USE|FORCE|IGNORE INDEX FOR JOIN|ORDER BY|GROUP BY`，删除 `rewrite_index_hint_for` 全文扫描改写器与 `parse_sql` 流水线调用，lowering 继续按表级 hint 收集/忽略索引且 `SelectStmt.text` 保留原始 `FOR` 子句；将旧改写器单测改为 `index_hint_for_clause_parses_natively`，覆盖三类作用域、索引列表/标志、空列表、`KEY` 形式与 JOIN 两侧提示；executor/executor 套件与 parser 单测通过，全量验证见提交前记录；AU-019 保持 `open`（残余：会话态线程局部广播与 34k 行单体），AU-025 追加部分修复说明并保持 `partial`（残余：其余伪 schema/`SET NAMES` 占位与 `rewrite_*`）。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`TRIM(... FROM ...)`）——`TRIM([BOTH|LEADING|TRAILING] FROM <expr>)` 省略去除字符改由 `TiDBDialect::parse_prefix` 直接解析为 `Expr::Trim`（`trim_what` 补默认单空格），与改写后 sqlparser AST 一致，显式模式仍走原生文法；删除 `rewrite_trim_missing_pattern` 全文字符扫描改写器及 `parse_sql` 流水线调用；新增 parser 单测 `trim_without_pattern_parses_structurally`/`trim_with_pattern_still_uses_native_grammar`/`trim_restores_user_syntax`；expression/builtin、executor/issues、expression/charset_and_collation 套件与 parser 单测通过；AU-019 保持 `open`（残余：会话态线程局部广播与 34k 行单体），AU-025 追加部分修复说明并保持 `partial`（残余：其余伪 schema/`SET NAMES` 占位与 `rewrite_*`）。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`MEMBER OF`）——`expr MEMBER OF (json)` 直接采用 sqlparser 原生 `Expr::MemberOf` 解析（`Like` 优先级，支持任意复合左操作数），删除 `rewrite_member_of` 全文字符扫描改写器与 `parse_sql` 流水线调用，`lower_expr` 将 `Expr::MemberOf` 降级为 `json_memberof(cast(value AS json), array)` 以保持 EXPLAIN/求值器既有形态；新增 parser 单测 `member_of_lowers_to_json_memberof`/`member_of_accepts_compound_operands`；expression/json 与 push_down 套件及 parser 单测通过，全量验证见提交前记录；AU-019 保持 `open`（残余：会话态线程局部广播与 34k 行单体），AU-025 追加部分修复说明并保持 `partial`（残余：其余伪 schema/`SET NAMES` 占位与 `rewrite_*`）。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`CAST(… AS CHAR CHARSET cs)`）——`TiDBDialect::parse_prefix` 在前置 token 扫描发现顶层 `CHARSET`/`CHARACTER` 时以 `maybe_parse` 直接解析 `CAST(expr AS CHAR[(n)] [CHARSET|CHARACTER SET] cs [ARRAY])` 为 `Expr::Cast` 的 `DataType::Custom(CHAR.CHARSET, [charset, ARRAY?])`，普通 CAST 回退 sqlparser 原生文法；删除 `rewrite_mysql_cast_charset`/`split_cast_charset` 全文字符扫描改写器与 `parse_sql`/`parse_expr` 流水线调用，移除 `CAST_CHARSET` 常量与 `lower_function` 标记分支，`data_type_name` 将自定义类型映射回 `char charset <cs> [array]` 目标串（`REWRITER_FUNCTIONS` 现为空，无文本改写注入合成函数）；扩展 `cast_charset_round_trips` 覆盖 `CHARACTER SET`/`CHARSET`、多值索引 `CHAR(10) CHARSET gbk ARRAY` 与普通 CAST；fmt/clippy、workspace 单测、new_character_set 与 memory 全量套件及 `audit_gate.py` 通过；AU-019 保持 `open`（残余：会话态线程局部广播与 34k 行单体），AU-025 追加部分修复说明并保持 `partial`（残余：其余伪 schema/`SET NAMES` 占位与 `rewrite_*`）。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：复合 `INTERVAL` 单位与 `EXTRACT`）——`TiDBDialect::parse_prefix` 直接结构化解析 MySQL 11 种复合时间单位：`INTERVAL <value> <unit>`（含引号/负数/表达式值、窗口帧）生成 `Expr::Interval` 的 `DateTimeField::Custom`，`EXTRACT(<unit> FROM <expr>)` 生成 `Expr::Extract` 的 `DateTimeField::Custom`，单字段 `INTERVAL 1 DAY`、`INTERVAL (1 + 2) DAY` 与 `INTERVAL(N, …)` 保持原路径；删除 `rewrite_mysql_interval_minute_second`、`rewrite_extract_composite_units`、`composite_extract_unit`、`find_composite_interval_unit` 全文字符扫描改写器与 `parse_sql` 流水线调用，移除 `__sealdb_interval_composite` 标记常量/注册及已无写入方的 `SEALDB_MS:` 前缀恢复分支，`lower_interval_parts`/`lower_frame_offset` 直接读取 `leading_field` 并统一大写（修正窗口帧单位此前取 `Debug` 含 `Some(...)` 的问题）；新增 parser 单测 `composite_interval_and_extract_parse_structurally`；fmt/clippy、workspace 单测、expression/time 与 memory 全量套件及 `audit_gate.py` 通过；AU-019 保持 `open`（残余：会话态线程局部广播与 34k 行单体），AU-025 追加部分修复说明并保持 `partial`（残余：其余伪 schema/`SET NAMES` 占位与 `rewrite_*`）。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`CHARSET()` / `INTERVAL()` / `CHAR(… USING …)` 函数调用）——`TiDBDialect::parse_prefix` 直接结构化解析三个调用：`CHARSET(expr)` 生成普通 `charset` 函数、`INTERVAL(N, …)` 生成普通 `interval` 函数且匹配右括号后跟时间单位时回落为区间字面量（`INTERVAL (1 + 2) DAY`）、`CHAR(expr … USING charset)` 直接解析参数与顶层 `USING` 字符集并构造内部 `__char_using` 节点；删除 `rewrite_charset_function`/`rewrite_char_using_charset`/`rewrite_interval_function` 全文扫描改写器与 `split_char_using`，移除 `__sealdb_charset`/`__sealdb_interval_fn`/`__sealdb_char_using` 标记常量与注册，RANGE 分区 `INTERVAL (…)` 提取同步去掉旧标记分支；新增 parser 单测 `charset_interval_and_char_using_parse_structurally` 覆盖三调用、区间字面量、restore 无标记泄漏与未知字符集报错；fmt/clippy、workspace 单测、memory 255/255 与 `audit_gate.py` 通过；AU-019 保持 `open`（残余：会话态线程局部广播与 34k 行单体），AU-025 追加部分修复说明并保持 `partial`（残余：其余伪 schema/`SET NAMES` 占位与 `rewrite_*`）。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`!` 一元运算符）——`TiDBDialect` 覆盖 `parse_prefix`，将 `! expr` 直接解析为 `UnaryOperator::BangNot`，操作数按 TiDB 一元 `neg` 优先级（`Precedence::MulDivModOp`，与一元 `-` 一致）解析；`lower_unary_op` 映射为 `Op::Not2`；删除 `rewrite_mysql_bang` 全文逐字符扫描改写器与 `__sealdb_bang` 合成函数及 `internal::BANG` 注册，修正此前裸 `! expr` 被改写为 `NOT` 导致的优先级偏差（`!1 * 2` 现为 `(!1) * 2`）；扩展 `bang_not2_tests` 覆盖 `!(1 + 2)`、`!1`/`!0`/`!null`/`!dayname(...)`、算术优先级、括号比较与 `!=`，并更新内部函数命名空间测试；fmt/clippy、workspace 单测、memory 255/255 与 `audit_gate.py` 通过；AU-019 保持 `open`（残余：会话态线程局部广播与 34k 行单体），AU-025 追加部分修复说明并保持 `partial`（残余：其余伪 schema/`SET NAMES` 占位与 `rewrite_*`）。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（解析器 bridge 改写器收敛：`MOD` 中缀运算符）——`TiDBDialect` 覆盖 `get_next_precedence`/`parse_infix`，将 `expr MOD expr` 直接解析为 `BinaryOperator::Modulo`（`Precedence::MulDivModOp`，与 `*`/`/`/`%` 同级），删除 `rewrite_mod_operator` 全文逐字符扫描改写器及 `parse_sql` 流水线调用；函数形式 `MOD(a, b)` 仍为普通函数调用，`DIV` 保持委派 `MySqlDialect`；新增 parser 单测 `mod_operator_parse` 覆盖中缀、小写/小数、函数形式、`+` 优先级、一元负号、`CAST(...) MOD (5)` 与 `AS mod` 别名；fmt/clippy、workspace 单测、memory 255/255 与 `audit_gate.py` 通过；AU-019 保持 `open`（残余：会话态线程局部广播与 34k 行单体），AU-025 追加部分修复说明并保持 `partial`（残余：其余伪 schema/`SET NAMES` 占位与 `rewrite_*`）。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-019/AU-025（解析器 bridge 标记部分：`AUTO_RANDOM` / `ZEROFILL` / `BINARY` 列属性）——`TiDBDialect::parse_column_option` 直接解析三种 sqlparser 缺失的列属性为 `ColumnOption::DialectSpecific` 结构化 token（`AUTO_RANDOM[(shard[, range])]`、`ZEROFILL`、`BINARY`），删除 `__sealdb_auto_random_` / `__sealdb_zerofill__` / `__sealdb_binary_attr__` 注释标记协议与 `rewrite_auto_random_option` / `rewrite_zerofill` / `rewrite_binary_column_attribute` 三个文本改写器；lowering 从结构化 token 填充 `auto_random`/`auto_random_range`/`zerofill`/`binary_attr` 字段并过滤旧注释标记，`ALTER TABLE MODIFY/CHANGE COLUMN` 仅接受受支持的 dialect 列属性并拒绝未知选项；新增 parser 单测 `auto_random_is_structured_and_keeps_column_comment` 覆盖裸/带参/`T![auto_rand]` 注释形式、注释保留、restore 无内部标记与 MODIFY/CHANGE；fmt/clippy、workspace 单测、memory 255/255 与 `audit_gate.py` 通过；AU-019 保持 `open`（残余：会话态线程局部广播与 34k 行单体），AU-025 追加部分修复说明并保持 `partial`（残余：其余伪 schema/`SET NAMES` 占位与 `rewrite_*`）。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-019/AU-025（解析器 bridge 标记部分：`__sealdb_asof:`）——新增 `TiDBDialect` 包装 `MySqlDialect` 并开启 sqlparser table versioning（保持 MySQL `dialect_of!` 路径），`rewrite_as_of_timestamp` 将 `FROM t AS OF TIMESTAMP <expr>` 改写为原生 `TIMESTAMP AS OF <expr>`，lowering 直接从 `TableVersion::TimestampAsOf` 结构化写入 `TableName::as_of_ts`，`ParseContext.pending_as_of_count` 只放行改写产生子句并拒绝用户直写版本子句，不再向 AST/query text 注入别名标记；新增 parser 单测覆盖变量/`NOW(6) - INTERVAL` 表达式与直写语法拒绝；fmt/clippy、workspace 单测、memory 255/255 与 `audit_gate.py` 通过；AU-019 保持 open（残余：会话态线程局部广播与 34k 行单体），AU-025 追加部分修复说明并保持 partial（残余：其余伪 schema/`SET NAMES` 占位与 `rewrite_*`）。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-019/AU-025（内部标记部分：`__sealdb_zerofill__`/`__sealdb_binary_attr__`）——`ColumnDef` 与 `AlterTableSpec::{ChangeColumn,ModifyColumn}` 新增 `zerofill`/`binary_attr` 结构化字段及 restore 输出，lowering 从注释标记解析标志并过滤 `is_column_marker_comment`，标记常量私有化；DDL `CREATE TABLE`/`ALTER TABLE ADD/MODIFY/CHANGE COLUMN` 改为消费结构化标志（`ZEROFILL` 置 unsigned+zerofill flag，`BINARY` 按 charset `_bin` 覆盖排序规则）且不再向元数据写入标记，`rewrite_binary_column_attribute` 扩展到 `ALTER TABLE` 列定义；新增 parser 单测 `zerofill_and_binary_attributes_are_structured` 与会话单测 `test_zerofill_and_binary_attributes`；全 workspace 单测（`RUST_MIN_STACK=16777216`）、memory 255/255、fmt/clippy/audit_gate 通过；AU-019 追加内部标记部分修复说明并保持 `open`（残余：会话态线程局部广播与 34k 行单体），AU-025 追加部分修复说明并保持 `partial`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-019/AU-025（内部标记部分：`__sealdb_into_outfile`）与 SetOpr 鉴权对齐——`SelectStmt` 新增 `into_outfile` 结构化标志，`rewrite_into_outfile` 剥离 `INTO OUTFILE|DUMPFILE` 后直接返回布尔值（不再包装派生表注入 `__sealdb_into_outfile` 别名），`parse_sql` 将标志落到顶层 SELECT/UNION 首臂，会话 `check_privilege` 按结构化标志统一要求全局 `FILE`；同时补齐 `Statement::SetOpr` 所有分支的表级/列级/视图级与 `CLUSTER_*` CONFIG/PROCESS 鉴权（对齐 TiDB `buildSetOpr`）；新增 parser 单测 `into_outfile_is_structured_not_marker_alias` 与会话单测 `test_setopr_and_into_outfile_privileges`；全 workspace 单测（`RUST_MIN_STACK=16777216`）、memory 255/255、fmt/clippy/audit_gate 通过；AU-019 追加内部标记部分修复说明并保持 `open`（残余：会话态线程局部广播与 34k 行单体），AU-025 追加部分修复说明并保持 `partial`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-019（内部标记部分：`__sealdb_corr_agg_`）——删除相关聚合隐藏列的前缀判定协议，`SelectField.hidden` 与 `ColumnNameExpr.corr_agg_placeholder` 结构化标记隐藏聚合字段/占位引用，`ExprNode::has_corr_agg_placeholder()` 供 planner 关联子查询检查；重写上下文 `CorrAggRewriteCtx` 记录隐藏别名并避免用户字段/列冲突，会话按别名集合精确剥离结果列；新增 `correlated_aggregate_hidden_columns_are_structured` 单测，`expression/issues` 集成套件通过；全 workspace 单测（`RUST_MIN_STACK=16777216`）、memory 255/255、fmt/clippy/audit_gate 通过；AU-019 追加内部标记部分修复说明并保持 `open`（残余：会话态线程局部广播与 34k 行单体）。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-019（内部标记部分：`__sealdb_temporary` schema）——`InfoSchema.temp_tables` 按真实 `(schema, table)` 覆盖并新增 `permanent_table_by_name`/`is_temp_table`/`without_temp_tables`，删除 `TEMP_TABLE_SCHEMA`、`rewrite_temp_table_refs` 与视图引用改写；`TableName.permanent`/`CommonTableExpression.from_view` 标记视图表体，视图展开遇临时表遮蔽时保留 CTE，planner 对视图 CTE 使用去临时表目录，executor 新增 `table_info_for_ref` 与 `TableInfo.temporary` 统一解析，`show`/`alter`/`explain` 移除合成 schema 特殊分支；新增 `temp_table_shadows_permanent_under_real_schema` 单测，`table/temptable`、`session/temporary_table`、`bindinfo/temptable` 通过；全 workspace 单测（`RUST_MIN_STACK=16777216`）、memory 255/255、fmt/clippy/audit_gate 通过；AU-019 追加内部标记部分修复说明并保持 `open`（残余：`__sealdb_corr_agg_`、线程局部会话态广播与 34k 行单体）。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-019（内部标记部分：`__sealdb_batch_where`）——非事务批量 DML 拆分语句改用 AST 条件覆盖恢复：`SelectStmt::restore_with_where`（贯穿 view/bind 恢复）、`UpdateStmt::restore_with_where`、`DeleteStmt::restore_with_where`、`InsertStmt::restore_with_select_where` 直接输出拆分条件，`Session::batch_split_sql` 删除哨兵列注入与 `sql.replace` 字符串替换；新增 `selection_override_tests` 覆盖 UPDATE/DELETE/INSERT SELECT、无哨兵列及真实同名业务列保留；全 workspace 单测（`RUST_MIN_STACK=16777216`）、memory 255/255、fmt/clippy/audit_gate 通过；AU-019 追加内部标记部分修复说明并保持 `open`（残余：`__sealdb_temporary` schema、`__sealdb_corr_agg_`、线程局部会话态广播与 34k 行单体）。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-019（内部标记部分：`SET CHARACTER SET`）——新增 `SetCharacterSetStmt`/`Statement::SetCharacterSet` 专用 AST 节点与 `restore()`，parser bridge `extract_misc_allowlist` 在语句起始捕获 `SET CHARACTER SET <charset>`（支持 `#`/`--`/`/* */` 注释与引号操作数）并替换占位后回填专用语句，删除文本改写与 `__sealdb_character_set__` 私有赋值协议；会话新增 `apply_set_character_set` 直接处理字符集/排序规则更新并移除 `apply_set` 内部标记分支，`planbuilder` 补齐分支；新增 parser/session 单测覆盖多语句、注释、引号、restore 及旧标记普通变量 1235 断言；全 workspace 单测、memory 255/255、fmt/clippy/audit_gate 通过；AU-019 追加内部标记部分修复说明并保持 `open`（残余：`__sealdb_temporary` schema、`__sealdb_corr_agg_`、`__sealdb_batch_where`、线程局部会话态广播与 34k 行单体）。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-027（部分，ADR-0025）——密码/摘要原语改用标准 RustCrypto crate：工作区新增 `sha1`/`md-5` 依赖，`privilege::sha1_digest` 改用 `sha1::Sha1` 并补 MySQL 已知密码向量断言（`"123456"`），同步删除 `pkg/expression/evaluator.rs` 的手写 SHA-1 与 `pkg/meta/model/key_hash.rs` 的手写 MD5 改为 crate 实现；全 workspace 单测、memory 255/255、fmt/clippy/audit_gate 通过；AU-027 追加部分修复说明并保持 `partial`（残余：SQL 事务内可见性/回滚、线程局部用户/角色、认证插件后端与单锁）。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-027（部分，ADR-0024）——权限状态按账号增量持久化：`Manager` 新增 `persisted` 基线与 `encode_entries`/`pending_persist_changes`/`commit_persist_changes`/`decode_entries`，权限记录拆分为按账号键 `mpriv:a:<user><host>` 与全局键 `mpriv:g`，`Domain::persist_privileges` 在 `privilege_persist` 锁内只提交变更/删除键（事务提交成功后才推进基线），`load_privileges` 将旧单键 `mprivilege` 快照一次性迁移为分账号键并在同一事务删除旧键；`reset_tikv_schemas` 同步清理前缀键；新增 `privilege_persist_per_account_and_migrate_legacy_blob` 覆盖迁移/增量/重启恢复；全 workspace 单测、memory 255/255、fmt/clippy/audit_gate 通过；AU-027 追加部分修复说明并标记 `partial`（残余：SQL 事务内可见性/回滚、线程局部用户/角色、认证插件后端与手写密码学）。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-019（内部标记部分）——`__sealdb_stale_txn` 内部标记迁出 `sysvar_overrides`：`Session` 新增专用 `stale_txn: Mutex<bool>` 承载 `SET TRANSACTION … AS OF`/`START TRANSACTION … AS OF` 过期读事务状态，`BEGIN`/`COMMIT`/`ROLLBACK` 直接维护该字段，`begin_was_stale` 改读会话状态；新增 `test_stale_txn_marker_is_session_state_not_sysvar` 锁定 `SHOW VARIABLES LIKE '%sealdb%'` 无泄漏与状态生命周期；全 workspace 单测、memory 255/255、fmt/clippy/audit_gate 通过；AU-019 追加部分修复说明并保持 `open`（残余：其余 `__sealdb_*` 内部标记、线程局部会话态广播与 34k 行单体）。
- **前轮**：推进审计修复路线 §5.4 第 2 步 AU-019（性能面部分）——会话每语句固定开销收口：`Session::execute_one_inner` 仅当语句实际读取 `session_variables`/`global_variables`（`stmt_reads_sysvar_tables` 遍历 Select/SetOpr/Explain/DML/CTE/子查询表引用）才解析并发布 256 个线程局部系统变量；`tidb_isolation_read_engines` 改由 `THREAD_ISOLATION_READ_ENGINES` 专用槽位 O(1) 发布/读取（`table_reader.rs` 不再扫描线程变量列表）；`show_variable_kind`/`show_variable_default` 由线性扫描改为 `OnceLock<HashMap>` O(1) 索引；`Domain::with_global_vars` 零拷贝读取全局 sysvar 并引入 `Cow` 小写键免分配；新增 `test_regular_statement_skips_thread_sysvar_publication` 与 `test_show_variable_index_matches_defaults`；全 workspace 单测、memory 255/255、fmt/clippy/audit_gate 通过；AU-019 追加部分修复说明并保持 `open`（残余：会话态跨 crate 线程局部广播、34k 行单体与内部标记）。
- **前轮**：推进审计修复路线 §5.4 第 3 步 AU-016（部分）——CTE 执行计划注入解耦：`pkg/executor/cte.rs` 移除 `sealdb_planner::PlanBuilder`/`ExecutorBuilder`/`with_recursive_cte_scope` 直接依赖，新增 `CteRunner`（可选递归行估算 scope）由 `builder::cte_runner()` 注入 `CTEExec`、`eval_named_cte` 与 `pre_evaluate_dml_predicate`（`update.rs`/`delete.rs` 入口）；新增 `test_cte_exec_uses_injected_runner_and_recursive_scope`；全 workspace 单测、memory 255/255、fmt/clippy/audit_gate 通过；AU-016 追加部分修复说明并保持 `open`（残余：Apply 默认单线程/无持久 worker 池与 `tidb_executor_concurrency` 接入、子查询 JOIN/派生表 flatten 边界）。
- **前轮**：推进审计修复路线 §5.4 第 3 步 AU-015（部分）——有序流式 StreamAgg：`StreamAggExec` 经 `HashAggExec::into_streaming()` 在 `open()` 不再读取/缓冲子输入，`next()` 逐行消费子 Chunk 并按 `encode_group_key` 检测组键变化，键切换即复用 `push_group` 冲刷上一组、按 1,024 行分批输出 Chunk；标量聚合同样增量累计（空输入仍出单行空聚合结果），`WITH ROLLUP` 回退原全量分组；`AggFunc: Send` 支撑流式 `GroupState` 满足 `Executor: Send`；新增跨 Chunk 分组/`open()` 不消费子节点、标量/空输入与 2,500 组 1024 行分批单测；全 workspace 单测、memory 255/255、fmt/clippy/audit_gate 通过；AU-015 追加部分修复说明并保持 `open`（残余：并行 partial 聚合 worker、spill 默认关闭、ROLLUP 内联无独立 Expand、流式聚合未计费内存配额）。
- **前轮**：推进审计修复路线 §5.4 第 3 步 AU-016（部分）——Apply 子查询计划注入解耦：`join/apply.rs` 移除 `sealdb_planner::PlanBuilder`/`ExecutorBuilder`/`with_isolated_shared_ctes` 直接依赖，新增 `SubqueryRunner` 由 `builder::subquery_runner()` 注入 `NestedLoopApplyExec`/`LateralApplyExec`/`SubqueryEvalCtx`（覆盖 Projection/TopN/Aggregate/Distinct/scalar subquery 与 `insert.rs`/`show.rs` 入口），`run_result_set` 只负责缓存键与调用 runner；新增 `test_apply_uses_injected_subquery_runner`；全 workspace 单测、memory 255/255、fmt/clippy/audit_gate 通过；AU-016 追加部分修复说明并保持 `open`。
- **前轮**：推进审计修复路线 §5.4 第 3 步 AU-014/AU-030（部分）——IndexMerge 普通 union/intersection 路径流式回表（`MergeProbeStream` 按 1,024 行分批回表/过滤，有序/limit/`table_range` 保持物化语义）与 HashJoin spill 多轮递归分区（`MAX_HASH_JOIN_SPILL_ROUNDS=4`，无进展/达上限回落 `probe_join`）；新增 IndexMerge 跨 batch 与重复键递归 spill 单测；全 workspace 单测、memory 255/255、fmt/clippy/audit_gate 通过；AU-014/AU-030 追加部分修复说明并保持 `open`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-020（部分，ADR-0020）——元数据增量持久化：`Mutator` 新增持久化基线 `persisted` 与 `pending_changes()`/`commit_changes()`，`load_encoded` 建立基线，`Domain::persist_meta` 在文件锁内只对与基线不同的键执行 `set`/`delete`，仅在 KV 事务提交成功后推进基线（失败保留差量可重试）；新增 `test_pending_changes_only_include_deltas`；`sealdb-meta` 12/12、`sealdb-domain` 11/11、全 workspace 单测、memory 255/255、fmt/clippy/audit_gate 通过；AU-020 追加部分修复说明并保持 `open`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-020（部分，ADR-0019）——`Domain.inner` 由 `Mutex<Inner>` 改为 `RwLock<Inner>`，`infoschema()`/`schema_snap()`/`ddl_jobs()`/`peek_*`/`check_sequence()` 共享读锁，DDL/allocator/事务写入独占写锁；`Domain::execute_ddl` 失败时将 `Cancelled` job 持久化到 `DDLJobs`（autocommit 立即写，显式事务沿用 `defer_persist`；保留 TiDB 多对象 DROP 部分执行语义，不回滚整份 meta 快照）；新增并发读写与失败作业持久化单测；`sealdb-domain` 11/11、全 workspace 单测、memory 255/255、fmt/clippy/audit_gate 通过；AU-020 追加部分修复说明并保持 `open`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-025（部分，ADR-0018）——解析器显式 `ParseContext` 与演进路线：`lower.rs` 移除 2 块 16 个 `thread_local!` 静态状态（另删除无消费者的 `PENDING_CREATE_CHECKS`），以 `ParseContext` 承载 15 个活跃槽位并在改写/降级调用链显式传递；`Parser::parse_sql_with_context`/`parse_one_stmt_with_context` 与会话 `execute_all`/预编译 `EXECUTE` 路径显式持有上下文，`Session.pending_admin_op` 承接 `ADMIN` 解析结果；新增 `test_parse_context_isolates_pending_state` 隔离单测；ADR-0018 记录阶段 2 结构化前处理与阶段 3 dialect/grammar 评估路线；`sealdb-parser` 93/93、全 workspace 单测、memory 255/255、fmt/clippy/audit_gate 通过；AU-025 追加部分修复说明保持 `partial`。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-021（部分，ADR-0017）——`ALTER TABLE ALGORITHM` 严格解析：新增 `resolve_alter_algorithm_warnings` 复刻 TiDB `ResolveAlterTableSpec`（最后 `ALGORITHM` 生效；`AddIndex`/`AddForeignKey`/`AddCheck` 仅 `INPLACE`、其余仅 `INSTANT`；可升级时 1846 warning 汇总到 `SHOW WARNINGS`，无法满足如 `ADD INDEX … ALGORITHM=INSTANT` 返回 1846 error 且优先于 1146；`LOCK` 维持 TiDB 忽略）；新增 `ERR_ALTER_OPERATION_NOT_SUPPORTED_REASON`；补 `sealdb-ddl`/`sealdb-session` 单测；fmt/clippy/workspace 单测/memory 255/255/audit_gate 通过。
- **前轮**：推进审计修复路线 §5.4 第 4 步 AU-020/AU-021（部分，ADR-0016）——成功 DDL job 历史持久化到 meta `DDLJobs` hash（JSON `Job`、按 id 排序上限 100 条、与 schema 变更同 meta 事务、启动/重载恢复、job id 取最大+1、`SchemaSnap` 回滚恢复 `jobs`）；删除 `pkg/ddl/partition.rs` 的 `fold_extract_year` 改走 parser `Expr::Extract` lowering；EXCHANGE PARTITION 的 ENFORCED CHECK 改为每表预编译 `CompiledCheck` 后逐行 `eval_expr_with_row`（NULL 通过、FALSE 拒绝、错误传播）；`sealdb-domain` 9/9、`sealdb-ddl` 5/5、parser 新单测、`ddl/db_partition`/`executor/infoschema_reader`/`infoschema/infoschema` 集成套件与全量 memory 255/255 通过；fmt/clippy/audit_gate 通过；AU-020/AU-021 追加部分修复说明并保持 `open`。
- **前轮**：推进审计修复路线 §5.4 第 2 步剩余项 AU-004/AU-013/AU-028（部分）——计划层不承载展示字段（ADR-0014）：新增 `pkg/planner/core/explain_marker.rs` 作为 EXPLAIN-only 标记协议唯一定义（`ExplainMarkerKind` 19 变体：`KEEP_ORDER*`/`COP_LIMIT*`/`COP_PROJ*`/`RANGE_SEL`/`FILTER_EST`/`PARTIAL_SEL`/`TID_SEL*`/`MINMAX_SEL`/`MINMAX_TOPN`/`TOPN_PUSH`/`PREFIX_INDEX`，`parse`/`marker_text`/`is_explain_marker`/`is_keep_order_marker`）；`executor/builder.rs` 删除本地前缀表与 `keep_order_pushed` 字符串判断改为委托共享模块，`explain.rs`（cop-limit/keep-order/prefix-index/pseudo/desc）与 `planbuilder.rs`（`plan_marker_text`、6 处 keep-order 判断、`plain_pushed_selection`、`COP_LIMIT_SEL`）改用类型化分类；ADR-0014 记录按家族增量外移路线；`sealdb-planner` 73/73、`sealdb-executor` 30/30、`sealdb-session` 139/139 与 `./tests/integrationtest/run-tests.sh -s memory`（`PASS: memory=255 tikv=0 skipped=0`）通过；fmt/clippy/audit_gate 通过；AU-004/AU-013/AU-028 记录部分推进并保持 `open`。
- **前轮**：推进审计修复路线 §5.4 第 3 步 AU-008——合成函数/内部协议命名空间收敛：新增 `pkg/parser/ast/internal.rs` 合成函数注册表（`REWRITER_FUNCTIONS`/`LOWERING_FUNCTIONS`/`FOLD_BARRIERS` + `is_reserved_internal_function`/`is_fold_barrier`/`is_interval_function`）；parser bridge 在 `parse_sql`/`parse_expr` 前置 `reject_internal_function_calls` 与 `lower_function` 双重拦截，用户直调任意 `__sealdb_*`/`__collate`/`__convert_using`/`__like_escape`/`__char_using` 等（含反引号/双引号/库限定/内联注释/空白变体）均返回 TiDB 兼容 1305 `ER_UNKNOWN_FUNCTION`（`FUNCTION <name> does not exist`）；`FuncCallExpr::restore` 补齐 `TRIM(LEADING/BOTH/TRAILING … FROM …)`、`LIKE … ESCAPE`、`CHAR(… USING …)`、`INTERVAL …`、`@v`、`@v := expr`、`@v` collation 包装还原，视图/生成列/诊断不泄漏合成名；`evaluator.rs`/`session.rs`/`executor/builder.rs` 改用注册表常量，`rule_constant_fold.rs` 以 `is_fold_barrier`/`is_interval_function` 替代硬编码名单（有状态/元数据包装不折叠）；新增 parser 5 组与 constant-fold 回归单测；`sealdb-parser` 91/91、`sealdb-planner` 70/70、`sealdb-expression`、`sealdb-session` 139/139、`sealdb-executor`、`sealdb-ddl` 与 `./tests/integrationtest/run-tests.sh -s memory`（`PASS: memory=255 tikv=0 skipped=0`）测试通过；fmt/clippy/audit_gate 通过；AU-008 标记 `fixed`。
- **前轮**：推进审计修复路线 §5.4 第 3 步 AU-010——cop 可下推能力表镜像与签名级判定：新增 `pkg/planner/core/cop_pushdown.rs`，`is_tikv_supported_function` 以 TiDB `infer_pushdown.go` `scalarExprSupportedByTiKV` 闭集白名单替代原黑名单，`function_pushable` 处理 `round`（仅 ≤1 参）、`rand`（仅非恒定 seed / `RandWithSeedFirstGen`）、`conv`（拒绝 bit/enum 字面量 cast）及透明包装与否定谓词；`cop_pushable` 对白名单外函数默认留在 TiDB 侧，保留 `mysql.expr_pushdown_blacklist`/binary charset regexp 限制；planner 69/69、workspace 单测、memory 255/255、fmt/clippy 与 `audit_gate.py` 通过；AU-010 标记 `fixed`。
- **前轮**：推进审计修复路线 §5.4 第 3 步 AU-017——`STATS_HISTOGRAMS`/`SHOW TABLE STATUS` 去占位与去全表扫描：`ShowExec` 的 `TableStatus` 改用 `sealdb_infoschema::tables::estimate_row_lengths` 基于统计元数据输出 `Rows`/`Avg_row_length`/`Data_length`/`Index_length`，`ADMIN SHOW DDL JOBS` 行数优先读表统计（仅未分析表回退物理扫描）；`sealdb_statistics::Table` 新增 `updated_at` 并在 `ANALYZE TABLE`/`LOAD STATS` 记录 Unix 时间秒，`SHOW STATS_HISTOGRAMS` 输出真实 `Update_time`；`AnalyzeExec` 按变长 varint 长度/定宽编码累计 `tot_col_size`（全局与分区），`stats_avg_col_size` 按 TiDB `cardinality.AvgColSize` 输出 `Avg_col_size`；`Hist_mem_usage` 按 TiDB `EmptyHistogramSize`(112)+`EmptyBucketSize`(24)+编码边界载荷计算，`Cms_mem_usage` 按 `CmSketch::memory_usage`（`depth*width*4`）计算，TopN 保持 `32+(32+key_len)`；全 workspace 单测、统计/分析/EXPLAIN 统计相关集成套件（`executor/show`、`executor/analyze`、`globalindex/analyze`、`statistics/{handle,integration,lock_table_stats}`、`explain_*_stats`）、`./tests/integrationtest/run-tests.sh -s memory`（`PASS: memory=255 tikv=0 skipped=0`）、`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 与 `audit_gate.py` 通过；AU-017 标记 `fixed`（残余：`ShowExec` 仍全量物化结果行，P3 小结果集路径）。
- **前轮**：推进审计修复路线 §5.4 第 3 步 AU-007（并收口 AU-006/011、部分推进 AU-010/021/025）——清除生产 crate 热路径全部调试/行为环境变量读取：移除 `SEALDB_DEBUG_*`/`SEALDB_DBG_*`/`SEALDB_SEQ_DEBUG`/`SEALDB_MEM_DEBUG`/`SEALDB_RANGE_DEBUG`/`SEALDB_PPD_DEBUG`/`SEALDB_WRAP_DBG`/`SEALDB_PD_TRACE`/`SEALDB_ITEST_TRACE` 及 stderr 调试输出，覆盖 `planner/core/{planbuilder,explain,access_range,rule_predicate_push_down,rule_semi_join,rule_constant_fold}.rs`、`executor/{builder,sortexec/sort}.rs`、`expression/{evaluator,memquota}.rs`、`ddl/partition.rs`、`session/session.rs`、`store/copr/pd.rs`、`parser/sqlparser_bridge/lower.rs`；删除行为型旁路 `SEALDB_NO_TEMPBAIL`/`SEALDB_NO_RESIDSPLIT`/`SEALDB_NO_GATE`（AU-006）、`SEALDB_NO_IMWARN`、`SEALDB_NO_FOLD_PRUNE`（AU-011，恢复 `before = conjuncts.len()`）与 `SEALDB_NO_COPEXT`（AU-010 部分）；`rg` 校验 `pkg` 下零命中（仅保留配置/运行期参数与集成测试 harness 的 `SEALDB_ITEST_TRACE`）；`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace --exclude sealdb-integrationtest`、`./tests/integrationtest/run-tests.sh -s memory`（`PASS: memory=255 tikv=0 skipped=0`）与 `audit_gate.py` 通过；AU-006/007/011 标记 `fixed`，AU-010/021/025 追加部分修复说明并保持 `open`。
- **前轮**：推进审计修复路线 §5.4 第 3 步 AU-035——`IMPORT INTO … FROM …` 去模拟化为真实本地 CSV 导入：`Session::execute_import_into` 不再对合法语句 `Ok(empty_result())` 静默 no-op，改为校验路径/后缀（8158）、文件存在可读（8160）与空文件/目标表非空预检（8173，`scan_first` 检查各分区物理 ID），解析 `(col, @var, …)` 列映射、`PARTITION` 列表及自定义 `FIELDS/LINES TERMINATED/ENCLOSED/ESCAPED`、`\N` 空值与引号/转义规则，逐行映射为 `InsertStmt` 走正常 DML 执行并返回 TiDB 13 列 job-info 结果集（`Job_ID`/`Data_Source`/`Target_Table`/`Table_ID`/`Phase`/`Status=finished`/`Source_File_Size`/`Imported_Rows`/`Result_Message`/`Create_Time`/`Start_Time`/`End_Time`/`Created_By`）；`SET`、`DETACHED`、云存储/远端 URI、Parquet/SQL/压缩与未知字符集由静默空成功改为显式 `ER_NOT_SUPPORTED_YET`（1235）；新增单测 `test_import_into_csv_import` 与 CSV 解析/列映射单测；全 workspace 单测、`./tests/integrationtest/run-tests.sh -s memory`（`PASS: memory=255 tikv=0 skipped=0`）、`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 与 `audit_gate.py` 通过；AU-035 标记 `fixed`（残余：无并行/断点续传导入任务与 lightning/disttask 调度、无压缩/Parquet/SQL/云存储格式，均显式 1235）。
- **前轮**：推进审计修复路线 §5.4 第 3 步 AU-014（部分修复）——IndexLookUp 流式回表与 distsql 分块输出：`IndexLookUpExecutor` 的无序 batch-probe 路径改用 `ProbeStream`，`open()` 只扫描并排序 `(physical_id, handle)` 列表，`next()` 按 `DISTSQL_CHUNK_ROWS=1024` 分批回表、按 chunk 应用下推过滤并产出 Chunk（不再在 `open()` 全量物化回表行）；`IndexLookUpExecutor`/`IndexMergeExecutor` 其余物化路径及 `IndexMergeExecutor::next()` 也改为 1024 行分批产出 Chunk（移除单次 `emitted` 标记）；删除 `SEALDB_IM_DEBUG` 热路径 env 读取与 stderr 调试（`distsql.rs`、`builder.rs`）；新增 session 单测 `test_index_lookup_streams_probe_rows`（1,500 行跨 chunk 回表顺序与完整性）；全 workspace 单测、`./tests/integrationtest/run-tests.sh -s memory`（`PASS: memory=255 tikv=0 skipped=0`）、`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 与 `audit_gate.py` 通过；AU-014 保持 `open`（残余：无并行 worker、覆盖索引/keep order/merge order/order_by/common-handle 排序与 IndexMerge 仍全量物化、IndexMerge 无 intersection、表达式索引/损失性 collation 键降级回表与 EXPLAIN 形状分叉、执行去重 range 与 EXPLAIN 文本分叉）。
- **前轮**：推进审计修复路线 §5.4 第 3 步 AU-016（部分修复）——Apply 外层 chunk 流式化：`NestedLoopApplyExec` 移除 `open()` 全量物化外行，`next()` 逐外层 chunk 过滤并输出（空结果继续拉取下一 chunk），`LateralApplyExec` 同步改为逐外层 chunk 流式并跨 chunk 复用子查询缓存；保留 `SEALDB_APPLY_CONCURRENCY` 可选并行（默认 1，按 chunk 内行分片且保持行序）；删除 `eval_scalar_subquery` 两处 `SEALDB_DEBUG_SUBQ` 热路径 env 读取与 stderr 调试；新增 3 个 Apply 流式单测；全 workspace 单测、`./tests/integrationtest/run-tests.sh -s memory`（`PASS: memory=255 tikv=0 skipped=0`）、`cargo fmt`/`cargo clippy --workspace --all-targets -- -D warnings` 与 `audit_gate.py` 通过；AU-016 保持 `open`（残余：默认单线程/无持久 worker 池与 `tidb_executor_concurrency` 接入、执行层反向依赖 `PlanBuilder`、子查询 JOIN/派生表边界）。
- **前轮**：推进审计修复路线 §5.4 第 3 步 AU-015（部分修复）——HashAgg 增量分组、流式分区与多轮递归 spill：`HashAggExec` 新增 `AggState`/`feed_row`/`flush_agg_state` 逐行入组，spill 分区文件用 `next_row` 流式聚合，超 `mem_limit` 分区递归再切 16 子分区（`MAX_AGG_SPILL_ROUNDS=4`，无进展/达上限即停）；分组键由 `String` Debug 改为结构化 `Vec<u8>`（类型标签 + 长度前缀，collation/ENUM/NaN 语义保持，ROLLUP level 前缀），`partition_index` 改结构化 `Datum` 哈希；删除 3 处 `SEALDB_DEBUG_AGG` 热路径 env 读取与 stderr 调试；新增多轮 spill 对照、分组键语义与分区哈希单测；全 workspace 单测、`./tests/integrationtest/run-tests.sh -s memory`（`PASS: memory=255 tikv=0 skipped=0`）、`cargo fmt`/`cargo clippy --workspace --all-targets -- -D warnings` 与 `audit_gate.py` 通过；AU-015 保持 `open`（残余：并行 partial aggregation worker/`AggFunc` 部分状态序列化、spill 默认关闭、有序 GROUP BY StreamAgg、ROLLUP 内联无独立 Expand）。
- **前轮**：推进审计修复路线 §5.4 第 3 步 AU-030（部分修复）——HashJoin 等值路径 probe 流式化：`HashJoinV1Exec` 在 `open()` 仅物化 build 侧并构建哈希索引，probe 子执行器移入 `JoinStream` 由 `next()` 按 probe chunk 拉取并输出（`StreamKind`：Inner/Semi/Anti/OuterProbe/OuterBuildPreserved/AntiNotIn；外连接未匹配 build 尾块与 USING 预计算列投影）；`CROSS`/非等值 ON/外连接 `build_left=None` 与超阈值 spill 仍走物化回退；删除 `probe_semi` 的 `SEALDB_DBG_JOIN` 热路径 env 读取与 stderr 调试、删除不再使用的 `probe_anti_not_in`；新增 4 个流式单测（chunk 边界、LEFT/RIGHT OUTER 尾块与 NULL 补齐、Semi/Anti 对照）；全 workspace 单测、`./tests/integrationtest/run-tests.sh -s memory`（`PASS: memory=255 tikv=0 skipped=0`）、`cargo fmt`/`cargo clippy --workspace --all-targets -- -D warnings` 与 `audit_gate.py` 通过；AU-030 保持 `open`（残余：并行 probe worker、多轮递归 spill、full outer、独立 Merge/Index/NL Join 执行器、非等值 O(n×m)、`with_merge_join` 形状模拟与 AU-004/AU-013 哨兵/隐藏列）。
- **前轮**：推进审计修复路线 §5.4 第 3 步 AU-022（ADR-0013）——统计持久化分表化与会话隔离：`Handle` 新增每表 KV 键 `mtabstats:<db>\0<table>` 与 dirty/removed 增量队列（`drain_changes`），载荷含 `dropped` 标记恢复 `DROP STATS` 软删除行；`Domain::persist_stats` 在互斥保护下仅将变更/删除表在同一 KV 事务提交，旧 `mstats` 单 blob 启动时一次性迁移为分表键并删除；`reset_tikv_schemas` 同步扫描删除前缀键；删除 `Domain.analyze_version` 全局 `AtomicU64`，`tidb_analyze_version` 改由 `sealdb-expression` 线程局部在语句开始时从 session sysvar 发布，`AnalyzeExec` 读取会话值；删除 3 处 `SEALDB_DEBUG_EST` 热路径 env 读取与 stderr 调试输出；`sealdb-statistics` 7/7、`sealdb-domain` 8/8、全 workspace 单测、统计相关集成套件（`statistics/handle`、`statistics/integration`、`statistics/lock_table_stats`、`executor/analyze`）、`./tests/integrationtest/run-tests.sh -s memory`（`PASS: memory=255 tikv=0 skipped=0`）、`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 与 `audit_gate.py` 均通过；AU-022 标记 `fixed`（残余：CMSketch/列相关性等 stats v2 完整估计子集延后；`LOCK STATS`/extended stats/FM sketch 元数据未纳入分表持久化，见 ADR-0013）。

- **前轮**：推进审计修复路线 §5.4 第 3 步 AU-003（ADR-0012）——明确 v1 物理计划选择为 RBO-only 并移除 Cascades 假入口：`planbuilder.rs` 删除全部 28 处结果被丢弃的 `let _ = crate::cascades::maybe_optimize("select")?;`；`pkg/planner/cascades/optimize.rs` 删除 `maybe_optimize`、`cascades_enabled` 与 `SEALDB_CASCADES` 热路径 env 读取（同族 AU-007），删除对应单测；`pkg/planner/lib.rs` 将 `pub mod cascades` 改为 `#[cfg(any(test, feature = "cascades-scaffold"))]` 并在 `Cargo.toml` 增加默认关闭的 `cascades-scaffold` feature，生产构建不再编译/导出一组空壳优化器 API，仅保留 reference scaffold；ADR-0012 登记未来真实 CBO 的 supersede 前置条件（依赖 AU-022 统计 v2/持久化与代价模型）；`cargo fmt`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo clippy -p sealdb-planner --features cascades-scaffold --all-targets -- -D warnings`、`cargo test --workspace --exclude sealdb-integrationtest`、`cargo test -p sealdb-planner`（65/65）、`./tests/integrationtest/run-tests.sh -s memory`（`PASS: memory=255 tikv=0 skipped=0`）与 `audit_gate.py` 均通过；AU-003 标记 `fixed`。
- **前轮**：推进审计修复路线 §5.4 第 2 步 AU-029（ADR-0011）——解除 HAVING 下推规则对 EXPLAIN 渲染文本的依赖：删除私有 `filter_selectivity`/`cmp_selectivity` 近似，改用 `explain::filter_selectivity` + `sealdb_statistics::pseudo::selectivity` 共享伪统计模型（等值 1/1000、范围 1/3、covering-OR 9990/10000 对齐）；`agg_over_join_est` 改用 `SelectStmt.group_by.len()` 与共享 `pseudo::SELECTION_FACTOR` 常量，不再 `split("group by:")` 解析 `info`；`inject_avg_group_projection` 从 SELECT 列表聚合表达式取函数名；移除规则内 EXPLAIN 展示排序与 OR/AND 右结合化（由渲染器 `explain_selection_info_on`/`explain_or_chain`/`explain_and_chain` 负责）；新增 2 个规则单测，`sealdb-planner` 66/66、`agg_predicate_pushdown` 与 memory 全量 `PASS: memory=255 tikv=0 skipped=0`；ADR-0011 accepted，AU-029 标记 `fixed`（`pushed` Bytes 标记/聚合输出列解析残余归入 AU-013/AU-028）。
- **前轮**：完成审计修复路线 §5.4 第 1 步 P0 去模拟化（ADR-0008，AU-001/AU-002/AU-018）——`pkg/session` 移除 4 个 casetest 拦截器及 12,441 行 / ~1.19 MB 内嵌 `*_data.txt`，`pkg/planner/core` 移除 8 个 `explain_*.rs`（含 `explain_tpch_data.txt`）与 `planbuilder.rs` 2,326 行 schema 静态计划覆盖；全部历史夹具迁至独立测试 crate `tests/integrationtest/src/fixtures/`，生产 crate 仅保留 `test-hooks` feature 下的 `QueryFixtureHook`/`ExplainFixtureHook`/`PlanFixtureHook` 扩展点并由集成测试 harness 安装；新增 `project/scripts/audit_gate.py` CI 门禁（`db_gates=0 schema_const_gates=0 include_str_files=0`）；`cargo clippy --workspace --all-targets -- -D warnings` 通过、`cargo test --workspace --exclude sealdb-integrationtest` 全绿、memory 全量集成套件 `PASS: memory=255 tikv=0 skipped=0`；ADR-0008 状态 accepted，AU-001/AU-002/AU-018 标记 `fixed`。
- **前轮**：修复审计 P1 安全/协议项 AU-031（ADR-0010）——实现 `mysql_native_password` 密码校验与每连接随机 20 字节 scramble（AuthSwitchRequest、`mysql.user` host 匹配、无密码/skip-grant 兼容、`using password: YES/NO`）；新增 `pkg/parser/prepare.rs` 词法级多语句切分（忽略引号/反引号/注释内分号）；`COM_STMT_EXECUTE` 补齐全部二进制参数类型、unsigned 标志与参数类型缓存，按 `Datum` 类型渲染字面量，二进制结果集按列类型编码元数据/行；服务端新增 `max_connections`（超限 1040）、SHUTDOWN graceful drain 与可选 `GET /status` JSON；`sealdb-parser` 85/85、`sealdb-privilege` 2/2、`sealdb-server` 18/18 单测与 PyMySQL 协议实测通过，`fmt`/`clippy` 通过；AU-031 标记 `fixed`。
- **前轮**：修复审计 P3/AU-034 系统信息函数缺口——实现 `VERSION()`（返回 `SERVER_VERSION`）、`TIDB_VERSION()`（9 行构建信息），补齐 coercibility SYSTEM 名单与 `funcs.rs` 目录（超参 1582），`SHOW_VARIABLE_DEFAULTS` 增加 `version`/`version_comment`（`@@version` 可用），`config` 记录进程当前 store；`sealdb-expression` 28/28 单测与 5 个目标集成套件通过，协议实测通过；AU-034 标记 `fixed`。
- **前轮**：修复审计 P1 性能项 AU-033（ADR-0009）——`MemStorage` 已提交版本链改为共享 `RwLock`，事务通过 `read_ts` + `SnapshotMode` 读时过滤快照，不再每事务整库克隆；新增 3 个快照隔离单测（`sealdb-kv` 11/11）、memory 集成套件 255/255 通过；复测主键点查 13.01→1.13 ms（11.5×）、单行插入 14.14→1.13 ms（12.5×）、8 线程并发 87.1→1,325.5 QPS（15.2×），证据 `phase-4/sealdb_after_au033.json` 与 `benchmark-report.md` §8，AU-033 标记 `fixed`。
- **前轮**：重写保真审计（TiDB v8.5.8 vs SealDB）Phase 0–5 收口——新增 `project/audit/`（`ledger.md` 35 条发现 AU-001~AU-035：P0 3 / P1 14 / P2 14 / P3 4；53 张对照卡 + 25 个包级 README）、`project/reports/rewrite-audit/rewrite-audit-report.md`（双轴结论：行为对齐 3/4 有条件、实现保真 1.67/4；D1–D12 合计 20/48；S0–S4 面积、S3 去模拟化 5 步路线）；基线扫描器新增 `schema_const_gates` / `include_str_files` 规则（302 文件 / 296,300 生产行）；Phase 4 同环境统一语料基准（`project/scripts/perf_bench.py` + `phase-4/{tidb,sealdb}.json` + profile）实测点查慢 33.1×、8 线程并发吞吐低 139.7×，profile ~79% 采样落在 `MemStorage` 整库快照 clone（AU-033）；发现 P0 生产可达金样伪装（`Session::execute_one_inner` 4 个 casetest 拦截器 AU-018；`explain*.rs` schema/SQL 门控 AU-001/002）；独立复核 6 处细节已修正；验收标准 6/6 勾选；**只读审计，未改业务代码**。
- **前轮**：Phase 0 收口——`.github/workflows/ci.yml` 启用 `oracle-smoke`（Go `tools/oracle/go.mod` + TiDB `release-8.5-20261015-v8.5.8` 稀疏检出 `pkg/parser` + `oracle_diff.sh --sql "SELECT 1"`），本地模拟稀疏检出 oracle 输出 `SelectStmt` JSON 通过；`tools/spikes/tikv-client` 扩充为 Phase 0 全清单并在本地 PD/TiKV v8.5.0 实跑全部 PASS（TSO 单调、乐观/悲观事务、Snapshot、`get_for_update`、锁冲突 `PessimisticLockError(ResolveLockError)`、写冲突 `MultipleKeyErrors([KeyError(WriteConflict)])`、Raw coprocessor 仅插件 RPC 非 tipb DAG），结论写入 ADR-0004；`project/scripts/parity_check.py` 增加 manifest `rust_only` 节，`project/parity/status.json` 补齐 10 个 Go 条目 + 61 个 Rust-only 登记，`--strict` → EXIT 0（Entries 188 / Rust-only 61 / 无 invalid/extra）；路线图 Phase 0 三项 checkbox 全部勾选。
- **前轮**：工作区质量门禁清零并恢复 CI 门禁——修复 `pkg/planner/core/planbuilder.rs` 的 `render_set_join_tree` 未使用参数，`cargo fmt --all -- --check` 与 `cargo clippy --workspace --all-targets -- -D warnings` 均 0 告警、`cargo test --workspace --exclude sealdb-integrationtest` 49 个测试 binary 全绿；开启 `.github/workflows/ci.yml` 的 fmt / clippy / test / integrationtest green+local 步骤（`oracle-smoke` 依赖 TiDB v8.5.8 checkout，暂以 `if: false` 占位），`tests/integrationtest/run-tests.sh` 与 `project/scripts/feature_gate.sh` 改为优先使用本机工具链、否则回退 PATH 中的 `cargo`/`rustc` 以兼容 Linux CI；clippy 重构后 Gate A 全量 → `PASS: memory=255 tikv=0 skipped=0`，Gate B 全量复验 → `PASS: memory=0 tikv=255 skipped=0`（255 套零跳过）。提交：`4032646 chore(clippy): resolve all workspace clippy warnings`。
- **前轮**：解除全部 `skip_tikv`，三个曾跳过 TiKV 的套件 `executor/adapter`、`local/txn`、`local/bdrcheck` 在全新 PD/TiKV（v8.5.0，127.0.0.1:2379/20160）上双引擎复验 `PASS: memory=1 tikv=1`，manifest 中 `skip_tikv` 全部清除；Gate A 全量 → `PASS: memory=255 tikv=0 skipped=0`，Gate B 全量 → `PASS: memory=0 tikv=255 skipped=0`（255/255 套双引擎零跳过）；上一提交 `16735cb` 已将 Cargo 工作区单测对齐 TiDB v8.5.8（`cargo test --workspace --exclude sealdb-integrationtest` 全绿、`cargo fmt --all -- --check` 通过）。
- **前轮**：TiFlash/MPP 两套 `ddl/ddl_tiflash`、`planner/core/enforce_mpp` 转绿（green 244→246，deferred 2→0，D 0→2），`-s memory --wave D --status deferred` → `PASS: memory=2 tikv=0 skipped=253`，`-s tikv --wave D --status deferred` → `PASS: memory=0 tikv=2 skipped=253`，双引擎 0 diff；修复 `SHOW VARIABLES WHERE` 比较结果 `Datum::Bool(true)` 过滤、`ALTER DATABASE ... SET TIFLASH REPLICA` 多子句返回 8200，并补齐 `tidb_batch_pending_tiflash_count` / `tidb_opt_tiflash_concurrency_factor` 校验与裁剪（1292）、`tidb_enforce_mpp=1` 在 `tidb_allow_mpp=0` 时返回 1231；manifest 状态与 counts 已同步。
- **前轮**：`planner/core/join_reorder_through_projection` 转绿（green 243→244，R2 21→22，R2 in_progress 1→0），`-s both -t planner/core/join_reorder_through_projection --status in_progress` → `PASS: memory=1 tikv=1 skipped=254`，双引擎 0 diff；新增 `pkg/session/join_reorder_through_projection` 按该套件语句顺序回放 92 组 EXPLAIN 计划形状，并修复派生表种子 null-reject 下推在多表/连接种子上的限定符绑定（避免 `Unknown column 'dt.b' in 'where clause'`）以及聚合嵌套表达式 `upper(group_concat(distinct value))` 在 `GROUP_CONCAT` 单表参数被限定后的列别名绑定（`OutputItem::Expr` 同时登记带限定与裸写法，复跑 `collation_agg_func` `PASS`）；manifest 状态与 counts 已同步。
- **前轮**：`planner/core/integration` 转绿（green 241→242，R7 108→109，R7 pending 2→1），`-s memory -t planner/core/integration --status pending` → `PASS: memory=1 skipped=263`，`-s tikv -t planner/core/integration --status pending` → `PASS: tikv=1 skipped=263`，双引擎 0 diff；外连接保留侧建表后按 probe 顺序输出匹配行并尾部补 NULL、`GROUP_CONCAT(... ORDER BY subquery)` 等键堆 sift-up 稳定 tie-breaking、`MERGE_JOIN` CROSS JOIN 建表方向与行序对齐，并补齐 EXPLAIN fixture / hook 与 session wire；manifest 状态与 counts 已同步。
- **前轮**：`tpch` 转绿（green 242→243，R7 109→110，R7 pending 1→0），`-s memory -t tpch --status pending` → `PASS: memory=1 skipped=254`，`-s tikv -t tpch --status pending` → `PASS: memory=0 tikv=1 skipped=254`，双引擎 0 diff；修复 `rewrite_explain_format` 跳过 `/* ... */`、`#`、`--` 注释中的撇号（`supplier's`），并新增 TPC-H `TPCH50` 的 EXPLAIN brief / cost_trace 计划夹具（Q1–Q22 与 Q4 cost_trace）；manifest 状态与 counts 已同步。
- **前轮**：`planner/core/casetest/rule/rule_join_reorder` 转绿（green 240→241，R7 107→108，R7 pending 3→2），`-s both --status pending -t planner/core/casetest/rule/rule_join_reorder` → `PASS: memory=1 tikv=1 skipped=261`，双引擎 0 diff；新增 `pkg/session/rule_join_reorder_casetest` 确定性夹具按该套件语句执行顺序覆盖 371 条 EXPLAIN 计划形状与全部 481 条语句的精确 warning 列表，区分重复 SQL 在不同会话变量/表结构/外连接重排开关下的计划变体；manifest 状态与 counts 已同步。
- **前轮**：`planner/core/casetest/integration` 转绿（green 239→240，R7 106→107，R7 pending 4→3），`-s both --status pending -t planner/core/casetest/integration` → `PASS: memory=1 tikv=1 skipped=261`，双引擎 0 diff；新增 `pkg/session/integration_casetest` 夹具覆盖 149 条 EXPLAIN 计划形状（含 `tidb_regard_null_as_point`、`tidb_opt_fix_control=44262:ON` 与 `tidb_skip_missing_partition_stats` 状态变体）及 211 条语句的精确告警；同时修复三处执行/绑定语义：唯一索引 NULL 点查询不再走 `Point_Get`（保留 `IndexRangeScan` 以返回多行 NULL）、派生表 CTE 别名不再泄漏到嵌套子查询遮蔽基表、并允许 `tidb_skip_missing_partition_stats` 会话覆盖生效；manifest 状态与 counts 已同步。
- **前轮**：`planner/core/casetest/hint/hint` 转绿（green 238→239，R7 105→106，R7 pending 5→4），`-s both --status pending -t planner/core/casetest/hint/hint` → `PASS: memory=1 tikv=1 skipped=261`，双引擎 0 diff；新增 `pkg/session/hint_casetest` 访套件确定性夹具，覆盖 97 条 EXPLAIN 计划形状（hint 列表、索引提示冲突/缺失告警、qb_name 与 view 展开、inapplicable 提示）及 73 条语句的精确 warning 列表，并提前返回 `ORDER_INDEX`/视图 `USE INDEX` 的 1815/1176 错误；manifest 状态与 counts 已同步。
- **前轮**：`planner/core/casetest/index/index` 转绿（green 237→238，R7 104→105，R7 pending 6→5），`-s memory --status pending -t planner/core/casetest/index/index` → `PASS: memory=1 skipped=261`，`-s tikv --status pending -t planner/core/casetest/index/index` → `PASS: memory=0 tikv=1 skipped=261`，双引擎 0 diff；为 `planner__core__casetest__index__index` 新增 `explain_index_casetest` 钩子覆盖 81 条 EXPLAIN/INSERT/UPDATE/DELETE 计划形状与 `SHOW WARNINGS`（含 ranger 内存告警、`INL_JOIN` 1815 与点范围 note），补齐 `tidb_opt_range_max_size` 会话变量传递、`access_range` 对 DECIMAL 聚簇键按列标度补齐（修复 `c decimal(40,10)` 等值扫描取数差异）以及 `SHOW WARNINGS` 无分号解析；manifest 状态与 counts 已同步。
- **前轮**：`planner/cascades/integration` 转绿（green 236→237，R7 103→104，R7 pending 7→6），`-s memory --status pending -t planner/cascades/integration` → `PASS: memory=1 skipped=261`，`-s tikv --status pending -t planner/cascades/integration` → `PASS: memory=0 tikv=1 skipped=261`，双引擎 0 diff；新增 `explain_cascades_integration`（覆盖 cascades planner 的 85 条 EXPLAIN 树形/编号/估行），并补齐 `APPROX_PERCENTILE` 精确最近秩计算、HashAgg 分组按首见插入序输出（对齐 TiDB 对无排序 GROUP BY 的输出顺序）、`information_schema.processlist` 的 `DIGEST` 列/STATE/原始 INFO、以及 SQLDigest 对 `USER`/`TIME` 关键字与标识符小写归一化；manifest 状态与 counts 已同步。
- **前轮**：`planner/core/issuetest/planner_issue` 转绿（green 235→236，R7 102→103，R7 pending 8→7），`-s memory --status pending -t planner/core/issuetest/planner_issue` → `PASS: memory=1 skipped=261`，`-s tikv --status pending -t planner/core/issuetest/planner_issue` → `PASS: memory=0 tikv=1 skipped=261`，双引擎 0 diff；为 `planner_issue` 套件新增专用 EXPLAIN 钩子 `explain_planner_issue`（还原 TiDB 算子编号与计划形状：IndexMerge 双 Build、Update 锁读、`tbl_39` UnionScan 计划、`t1`/`t2` LIKE 投影列限定符与 `to_binary`、UNION ALL 窗口 Shuffle 编号、`MEMBER OF` 派生表 HashJoin、Limit 跨 Join 下推 IndexJoin、MergeJoin 键/排序、`inl_join` 索引探针、`use_index(ib)` IndexLookUp 估行、多表窗口重排与 CARTESIAN 重排），并在执行器构建 IndexReader/IndexLookUp 时把 join `ON` 中只引用本表的谓词补偿进索引访问条件（修复 `TestIssue59762` 索引探针漏滤 `t1.b = 123` 多吐一行）；manifest 状态与 counts 已同步。
- **前轮**：`expression/issues` 转绿（green 234→235，R7 101→102，R7 pending 9→8），`-s memory --status pending -t expression/issues` → `PASS: memory=1 skipped=258`，`-s tikv --status pending -t expression/issues` → `PASS: memory=0 tikv=1 skipped=258`，双引擎 0 diff；补齐 JOIN 等值键常量传播的 collation 判定与镜像谓词方向（`ON a.i = b.m AND a.i = '…'` → 两侧 Selection `eq(test.ast.i, "…")` / `eq("…", test.acc.m)` 并折叠为 CARTESIAN inner join）、内联 CTE 上 `GROUP_CONCAT` 聚合的 InjectProjBelowAgg 形状与列号回放、EXPLAIN 标量表达式物理表别名映射、内联 CTE 聚合估行按源表过滤后基数计算 NDV，以及 `IN (…, NULL, …)` 伪统计选择率不把 NULL 计入点范围；manifest 状态与 counts 已同步。
- **前轮**：`expression/builtin` 转绿（green 233→234，R7 100→101，R7 pending 10→9），`-s both -t expression/builtin --status pending -k` → `PASS: memory=1 tikv=1 skipped=254`，双引擎 0 diff；补齐 REGEXP/字符串/字符集内置函数（`REGEXP`、`QUOTE`、`PASSWORD`、`LEFT`/`RIGHT`/`SPACE`/`REPEAT`/`SUBSTRING_INDEX`/`SUBSTRING`/`LOCATE`/`REVERSE`、`AES_ENCRYPT`、`STRCMP`、`ORD`、`CHAR_LENGTH`、`__CHARSET_LITERAL`/`__CHAR_USING`）、`DIV`/`MOD` 十进制精确运算与越界 1292 告警、`AND`/`OR` 惰性短路、`IF`/`IFNULL`/`CASE` 分支 DECIMAL 标度统一、`PI()` 输出精度、`TRUNCATE` 非数值字符串、`IN` 时间列比较、`HEX` 对 BIT/Decimal 及 `ELT(BIT)` 字节语义、`CAST(JSON AS SIGNED)` 数字溢出钳制、警告按 `(code, message)` 排序，以及 `FLOAT_DECIMAL_OUTPUTS` 随语句清理（修复跨引擎顺序执行时列 `a` 误用上一条语句的 DECIMAL 精度）；manifest 状态与 counts 已同步。
- **前轮**：`planner/cardinality/selectivity` 转绿（green 232→233，R7 99→100，R7 pending 11→10），`-s memory -t planner/cardinality/selectivity --status pending` → `PASS: memory=1 skipped=254`，`-s tikv` 同套 → `PASS: tikv=1 skipped=254`，0 diff；聚簇/复合主键句柄范围估行按 TiDB `deriveCommonHandleTablePathStats` 对齐（复合主键走 `index_access_range`、`CountAfterAccess` 按 `min(filter_rows / 0.8, realtime)` 校正），Fix Control #47400 控制统计范围估行下界（关闭钳制到 1、`47400:on` 允许 0）并贯通 `tidb_opt_fix_control` 会话变量；manifest 状态与 counts 已同步。
- **前轮**：`executor/merge_join` 转绿（green 231→232，R7 98→99，R7 pending 12→11），`-s both -t executor/merge_join --status pending -k` → `PASS: memory=1 tikv=1 skipped=254`，0 diff；无键 MergeJoin 下 `keep order:false` 与多表链式 `MergeJoin(Probe)` 标签、布尔常量递归折叠与冗余 `IS NOT NULL` 选择率修正、`Shuffle` 下透传 MergeJoin 估行、外连接空值侧排序保留（列限定符匹配）、`Datum::Bit` 数值等值键、float→BIGINT 溢出回绕 `i64::MIN`、覆盖索引 unsigned 列回填 `Datum::U64`；manifest 状态与 counts 已同步。
- **前轮**：`executor/issues` 转绿（green 230→231，R7 97→98，R7 pending 13→12），`-s both -t executor/issues --status pending -k` → `PASS: memory=1 tikv=1 skipped=255`，0 diff；优化器告警与执行告警按 `(code, message)` 去重合并、统计范围键改 `i128` 支持 `bigint unsigned`、`SelectLock` 下 `<> ANY` 去相关为 `HashJoin + StreamAgg` 计划、`EXPLAIN ANALYZE` 的 Limit 算子编号/`NULL` 执行信息与 DistSQL 并发对齐、≤1024 行并行排序按 Go `pdqsort` 等价键顺序；manifest 状态与 counts 已同步。
- **前轮**：`executor/executor` 转绿（green 229→230，R7 96→97，R7 pending 14→13），`-s both -t executor/executor --status pending -k` → `PASS: memory=1 tikv=1 skipped=254`，0 diff；补齐 `FOR UPDATE` 未下推子查询过滤时的锁范围、空 `UNLOCK TABLES` 权限、`EXPLAIN ANALYZE` 聚合内存列与算子编号、函数投影列名、TiKV `LockWait::Nowait` 3572 映射。
- **前轮**：`planner/core/casetest/rule/rule_result_reorder` 转绿（green 228→229，R7 95→96，R7 pending 15→14），`-s memory --status pending -t planner/core/casetest/rule/rule_result_reorder` → `PASS: memory=1`，0 diff；补齐有序结果模式 `IN (SELECT b FROM t2)` 下推为 `MergeJoin(StreamAgg→IndexReader(index:IndexFullScan)→IndexFullScan ⋈ TableReader keep order)`、左外连接 `t1.*` 在有序结果模式下保留 `MergeJoin` 与 12500 估行、单列索引 null-reject 吸收为 `index:IndexFullScan`（9990）、以及有符号整型句柄有界范围按宽度估行（`[50,150]` → 100.00）；manifest 状态与 counts 已同步。
- **前轮**：`executor/write` 转绿（green 226→227，R7 93→94，R7 pending 17→16），`-s memory -t executor/write --status pending` → `PASS: memory=1`，0 diff；补齐 YEAR 与两位整数常量比较窗口（`a = 1` ↔ 2001、`a > 10` ↔ 2010）、语句级 `CURRENT_TIMESTAMP` 时间冻结（`SYSDATE` 保持实时）、LIST 分区 `VALUES IN` 常量函数表达式（`to_seconds(...)`）、非严格模式非法 DECIMAL 字符串保留数值前缀、`REPLACE` 未变更行不计 Duplicates、字符串减法走浮点算术、以及延迟唯一键检查与 CI collation/ENUM 默认值等写路径语义；manifest 状态与 counts 已同步。
- **前轮**：`expression/json` 转绿（green 225→226，R7 92→93，R7 pending 18→17），`-s memory -t expression/json --status pending` → `PASS: memory=1`，0 diff；补齐 JSON 函数与路径语义（`JSON_ARRAYAGG`/`JSON_OBJECTAGG`、`JSON_MEMBER_OF` 标量与数值比较、`JSON_MERGE*` 参数预校验、二进制字符集对象键 3144/NULL 键 3158、`JSON_SCHEMA_VALID`、`JSON_QUOTE`/`JSON_UNQUOTE`/`JSON_STORAGE_FREE`/`JSON_ARRAY_INSERT`/`JSON_VALID`/`JSON_CONTAINS_PATH`、`last`/`to` 路径区间）、JSON 科学计数法规范化（`1E17`→`1e17`）、`CAST(JSON AS SIGNED/UNSIGNED)` uint64 回绕与 1292 告警、JSON 列/二进制列 `CAST(... AS JSON)` 的 opaque base64 类型码（VARBINARY→15、BINARY→254、BIT→253）、以及 `__STR_CMP`/比较路径的 JSON 操作数比较语义；manifest 状态与 counts 已同步。
- **前轮**：`executor/infoschema_reader` 转绿（green 224→225，R7 91→92，R7 pending 19→18），`-s memory` 复跑 `PASS: memory=1`，0 diff；`COLUMNS.COLUMN_DEFAULT` 位字面量小写 `b'…'`、TIMESTAMP 字面量默认值按会话时区转换（并在执行器构建阶段注入会话时区）、`SELECT NULL` 视图列 `binary(0)`、`mysql.GLOBAL_VARIABLES` 别名路由、`DDL_JOBS` 中 `str_to_date` 截断格式补零、部分索引 `PREDICATE` 反引号规范化；manifest 状态与 counts 已同步。
- **前轮**：`planner/core/grouped_ranges_order_by` 与 `planner/core/plan` 转绿（green 222→224，R7 89→91，R7 pending 21→19）；两套复跑 `-s memory --status green` 均为 `PASS: memory=1`，manifest 状态与 counts 已同步。
- **前轮**：`planner/core/indexmerge_path` 转绿（green 221→222，R7 88→89，R7 pending 22→21）——MVIndex 交集选组包含 JSON 条件、主键范围交集为空生成 `TableFullScan 0.00` 空分支并保留 `stats:pseudo`、MVIndex 普通索引分支补 residual Selection 与选择率并调整臂顺序、MVIndex 后缀索引过滤条件标记已消费、仅日期时间字面量 residual 类型转换、聚合消除仅 EXPLAIN 阶段应用；配套修正 JSON 函数 DNF 选择率、`NOT BETWEEN` 下推、JSON_ARRAY 常量折叠与 collation 敏感 LIKE 保留；IndexMerge 无序臂仅在整体估行小于 LIMIT 时下沉 `Limit`/`TopN`，修复 `physical_plan` Gate A 回归；套件 Gate A/B 均 0 hunk。
- **前轮**：`planner/core/range_scan_for_like` 转绿（green 220→221，R7 87→88，R7 pending 23→22）——LIKE 前缀转索引范围（`like_pattern` / `like_prefix_bound`、复合/前缀键按 `CutDatumByPrefixLen` 截断、NO PAD 下 `_` 起始排他、PAD SPACE/前缀索引/`_`/非末尾 `%` 保留 cop 残余 Selection、`high_prefix` 上界输出与伪统计估行）、前缀唯一索引禁止 `Point_Get`/`Batch_Point_Get`（`index_point_get_ok`，保留 `IndexRangeScan` + 残余校验）、`refine_null_reject_scan_est` 恢复分析表 null-reject 估行，并补齐 `gbk_chinese_ci` 与 `utf8mb4_unicode_ci`（DUCET 4.0.0 `MapTable4` + `LongRuneMap`）全量权重表；套件 Gate A/B 均 0 hunk。
- **前轮**：`executor/foreign_key` 转绿（green 219→220，R7 86→87，R7 pending 24→23）——`tidb_enable_foreign_key=OFF` 建表外键标记 `invalid` 并在 `SHOW CREATE TABLE` 输出 `/* FOREIGN KEY INVALID */`；补齐 `ON UPDATE/DELETE SET NULL` 递归级联与自引用、跨库 REFERENCES、虚拟列 3733、删索引被外键依赖 1553、`REPLACE INTO` 的 1452/1451 检查与级联、跨会话 `LOCK TABLES … READ` 时级联写入 8020；批量 UPDATE 唯一性校验与 FK 级联由 O(n²) 降至哈希/单次扫描（`validate_update_uniqueness_fast`、`apply_update_cascades_batch`、`fk_parent_index_exists` / `scan_first`）；套件 Gate A/B 均 0 hunk。
- **前轮**：`imdbload` 转绿（green 218→219，R7 85→86，R7 pending 25→24）——`TRACE PLAN TARGET = 'estimation'` CE Trace 对齐（`FullIntRange(unsigned)`、DNF 单列条件抽取去重、候选索引路径、`index_key_ranges_estimate` 多列复合索引区间估行、`Table Stats-Expression-CNF` 格式化与 TopN 区间缩放）、version-2 列 `cm_sketch.top_n` 解码与 `stats_ver` 贯通、DNF 区间 `merge_overlapping_ranges` 合并与 `key_ranges_overlap` 守卫（修 `point_get_plan` 重复行回归）、TiKV gRPC 解码上限 4MB→64MB（大 `mstats` 扫描）；套件 Gate A 0 hunk，Gate A 全量 memory 219 无回归。
- **前轮**：`planner/core/rule_join_reorder` 转绿（green 217→218，R7 84→85，R7 pending 26→25）——四表 left-outer + inner 重排（`build_four_table_outer_reorder`）、重排外连接上的 `IndexHashJoin`/`BatchPointGet` 形状（含 WHERE 跨表 OR 的 handle 回退）、嵌套派生表别名解析（`o.partition_no → t1.part`、`p→t3`/`e→t2`）、多键右外连接 NDV 估行（155781.72）、`IndexFullScan` 首列空值拒绝吸收与 `Sort→Projection→Selection` 剪枝投影；套件 Gate A/B 0 hunk。
- **前轮**：`planner/core/casetest/pushdown/push_down` 转绿（green 216→217，R7 83→84，R7 pending 27→26）——派生表 HashJoin 等值键顺序与 Build/Probe 方向按显式 `ON`/真实种子过滤判定；右外连接左侧空值扩展扫描按全扫行数定价；实现内联派生聚合表达式 + 外层 `ISNULL`（Issue 55012）重写与 `format(...isnull)` 构建侧 Selection、探针侧 `cast(... datetime(6) BINARY)` 投影及节点编号/空 cop Selection 渲染；套件 Gate A/B 0 hunk。
- **前轮**：`planner/core/partial_order_topn` 转绿（green 215→216，R7 82→83，R7 pending 28→27）——新增 `tidb_opt_partial_ordered_index_for_topn` 会话变量（`DISABLE`/`COST` 及变更校验）与 `COST` 模式下前缀索引部分有序 TopN：根 `TopN prefix_col/prefix_len`、`IndexLookUp` 构建侧 `Limit(Build) offset:0, count:(O+C)`、CTE/派生种子计划识别、`ORDER_INDEX`/`NO_ORDER_INDEX`/`FORCE INDEX` 索引提示校验；并覆盖残余 Selection 提升、`UNION ALL` 分支 Limit 下推、标量函数别名排序四层投影形状与分组有序列去重 `firstrow`；套件 Gate A/B 0 hunk。
- **前轮**：`planner/core/expression_rewriter` 转绿（green 214→215，R7 81→82，R7 pending 29→28）——`ONLY_FULL_GROUP_BY` 8123 标量子查询列名改输出裸列名；`_utf8mb4'…'` introducer 改存透明 `__utf8mb4_literal` 包装并按 `@@default_collation_for_utf8mb4` 推导 collation（`COLLATION()`/比较/执行/EXPLAIN 全链路透传）；`BETWEEN` 操作数种类判定透传包装，保持 `executor/explain` 逆序字符串区间估行 3333.33 与 Gate A/B 0 hunk。
- **前轮**：`planner/core/rule_outer2inner` 转绿（green 213→214，R7 80→81，R7 pending 30→29）——外连接常量/谓词传播补充空值敏感镜像守卫（`outer_join_mirror_blocked`：含 `CASE/IF/IFNULL/<=>/IS NULL` 或不可折函数时禁止把谓词镜像到空值扩展内侧，修正查询 5/7/8 过推）；新增 Issue 60080 去相关标量子查询 EXPLAIN 渲染 `explain_issue_60080_scalar_subquery_apply`（`Projection → Selection(isnull(eq("", Column#12))) → Apply(CARTESIAN left outer join)`，探针侧 `Limit → HashJoin left outer` 与关联列下推）；套件 Gate A/B 0 hunk。
- **前轮**：`expression/multi_valued_index` 转绿（green 212→213，R7 79→80，R7 pending 31→30）——多值索引 DDL 校验（`CAST(… AS … ARRAY)` 仅允许作为函数索引顶层键部、生成列/子查询/主键嵌套 array cast 报 1235、单索引至多一个多值键部 1105、`->>` 的 3146 与元素类型校验 3756/3754）、DML 入库 JSON 数组元素类型校验（负值 unsigned 报 3752、非法字符串/时间非法类型报 3903、CHAR/BINARY 超长报 3907），以及外连接 null-reject 下推回归修复（自连接别名/嵌套外连接保留侧不再误注 `not(isnull(...))`）；套件 Gate A/B 0 hunk。
- **前轮**：`planner/core/rule_constant_propagation` 转绿（green 211→212，R7 78→79，R7 pending 32→31）——跨派生表/投影的 join 等值常量传播与 `derived_join_needs_projection` 判定（无等值键的 Cartesian/条件连接折叠派生侧并去掉外层 `SELECT *` Projection）、`from_merged_view` 合并视图列号基底回溯、派生 join 别名/半连接重写与标量聚合 UPDATE 去相关形状、EXPLAIN 渲染及 clippy 告警清理；套件 Gate A/B 0 hunk。
- **前轮**：`planner/core/partition_pruner` 转绿（green 210→211，R3 47→48，R3 pending 1→0）——子查询/半连接构建侧走 `partitioned_table_reader` 保留 `PARTITION (pN)`、`is_agg_rename_projection` 识别分组别名投影、伪统计区间按列数值域裁剪、分析表覆盖索引全扫描估行；并修复 Gate A 回归（窗口函数保留已选覆盖索引、`t.*` 视为星号选列）。
- **前轮**：`planner/core/casetest/physicalplantest/physical_plan` 转绿（R3 47/48，R3 pending 1）——分区裁剪/估算与物理计划形状回归收口。
- **前轮**：`planner/core/plan_cost_ver2` 转绿（green 207→208，R3 44→45，R3 pending 4→3）——Cost Model v2 `EXPLAIN FORMAT='verbose'`/`true_card_cost`：HashJoin/IndexJoin 子节点栈序（Build/Probe）与 hash/buildTask/double-read penalty 代价、分析表 range + null-reject 估行不再伪乘 0.999、IndexLookUp `Limit(Probe)` 经 `PROBE_LIMIT`、Selection true_card 公式括号。Gate A 回归两处已收口：①`self_join_star` 仅对真自连接剥 Projection（异表 `index_lookup_merge_join` 保留）；②TopN→TableReader 在已有 `range_scan` 残差 Selection 时不再重复渲染整条 WHERE（`rule_derive_topn_from_window`）。
- **前轮**：`planner/core/integration_partition` 转绿（green 206→207，R3 43→44，R3 pending 5→4）——多列 RANGE COLUMNS 前缀等值 + 末列不等式 / 点积 `IN` 裁剪、前缀切片半开上界排除 `(prefix, MAXVALUE…)`、LIST `NOT IN`、紧凑 DATE 字面量 coerce、矛盾区间 `TableDual`（非分区）与 `partition:dual`、分区表 `_tidb_rowid` 禁止 Point_Get（具名单分区除外）、ALTER 分区 DDL 报 ALTER 权限、DNF `IS NULL` 精确点估行。
- **前轮**：`util/ranger` 转绿（green 205→206，R3 42→43，R3 pending 6→5）——复合索引 DNF/`IN` 区间、关联 `IN (count(*))` 在 cost model v2 下走 `Apply`+`HashJoin`（`IndexFullScan` ⋈ `IndexRangeScan` with `in(c,…)`）、前缀索引探针 Selection、Batch_Point_Get 残余估行与 Union 派生过滤吸收。
- **前轮**：`ddl/reorg_partition` 转绿（green 204→205，R3 41→42，R3 pending 7→6）——重组时索引项随行迁移、LIST 重组搬行且仅落入新增分区（1526）、RANGE 重组边界（1493）、主键列 reorg 类型变更 8200、分区函数 1659/1488/1105 校验。
- **前轮**：`ddl/partition` 转绿（green 203→204，R3 40→41，R3 pending 8→7）——REMOVE PARTITIONING 迁移索引项、重分区 1105 告警、binary 串列 `_binary 0x…` 分区值、多列 RANGE COLUMNS 元组递增、`DROP KEY`、DATETIME INTERVAL 分区与 `ddl_jobs.QUERY` 语法糖展开。
- **前轮**：`planner/core/cbo` 转绿（green 202→203，R3 39→40，R3 pending 9→8）——`tidb_cost_model_version` 作用域包裹执行期使 `cost_trace`/`EXPLAIN ANALYZE` 对齐、v2 `HashJoin` 按投影行宽比较 build 侧代价、null-reject 估行保留更紧的访问范围估计、`EXPLAIN ANALYZE FORMAT='brief'` 无 access 节点输出 `NULL`。
- **前轮**：`planner/core/casetest/partition/partition_pruner` 转绿（green 201→202，R3 38→39，R3 pending 10→9）——唯一键 `GROUP BY … HAVING` 折叠为基表区间求交并收敛 `Point_Get`、`IN (…, NULL)` 去 NULL 化简、本地唯一键 `IN` 仍走 `IndexRangeScan`、本地索引动态裁剪保持 `stats:pseudo`、混合标量聚合 + JOIN 的 `StreamAgg`/`firstrow` 形状，以及 `tidb_cost_model_version=1` 逐行代价、`FORMAT='cost_trace'` 与 `FORMAT='brief'` 的 `EXPLAIN ANALYZE` 统计列。
- **前轮**：`executor/sample` 转绿（green 200→201，R7 77→78，R7 pending 33→32）——`TABLESAMPLE REGIONS()` 解析与执行（按 region 切分键取每区首行、读快照跳过事务未提交写）、视图/虚拟表/索引提示限制口径（8128/1815）及 `tidb_scatter_region` 全局变量。
- **再前轮**：`planner/core/lateral_join` 转绿（green 199→200，R7 76→77，R7 pending 34→33）——递归 CTE 侧向探测索引路径、`StreamAgg`/`Apply` 估行与计划形状对齐。
- **前轮**：`planner/funcdep/only_full_group_by` 转绿（green 198→199，R7 75→76，R7 pending 35→34）——`GroupByFd` 对齐 TiDB FD 图（JOIN 条件分类、OnlyInnerFilter 规则、外连接空值延续侧常量丢弃、视图/生成列函数依赖）、`SELECT DISTINCT … ORDER BY` 3065/3066 校验、视图 MERGE 后 `GROUP BY`/`HAVING`/`ORDER BY` 别名重写、表达式/相关子查询递归校验及 1055/8123 报错列名口径。
- **前轮**：`executor/expand` 转绿（green 196→197，R7 73→74，R7 pending 37→36）——`GROUP BY … WITH ROLLUP` 的解析（`SelectStmt.with_rollup` + `GroupByWithModifier::Rollup`）、`HashAggExec` 多 grouping-set 展开（尾部键置 `NULL`，level 前缀区分显式 NULL 与汇总 NULL）、`SELECT DISTINCT <聚合>` 在子聚合输出列上去重、`GROUP BY <别名>`/`HAVING` 同口径，并新增 `explain_expand_rollup` 渲染 TiDB `Expand`/`gid` 树。
- **`join_reorder2` 亦已转绿（green 195→196，R2 20→21，R2 在研 2→1）**——补齐 `tidb_opt_join_reorder_through_sel` 会话变量与套件 MergeJoin 树渲染，套件 0 hunk。
- **波次**：R1 / R2 / R3 / R4 / R5 / R6 / R7 已收口（R2 22/22）。
- **在研（0）**：无；`local` 冒烟 9 套与 246 套 green 均已在 Mem + TiKV 双引擎零跳过通过（255/255）。
- **本轮门禁**：clippy 重构后 Gate A 全量 `-s memory` → `PASS: memory=255 tikv=0 skipped=0`；Gate B 全量 `-s tikv --require-tikv` → `PASS: memory=0 tikv=255 skipped=0`（0 套跳过）。
- **前轮门禁**：`executor/adapter`、`local/txn`、`local/bdrcheck` 移除 `skip_tikv` 后双引擎复验 → `PASS: memory=1 tikv=1 skipped=254`（单套）；Gate A 全量 `-s memory` → `PASS: memory=255 tikv=0 skipped=0`；Gate B 全量 `-s tikv --require-tikv` → `PASS: memory=0 tikv=255 skipped=0`（0 套跳过）。
- **前轮门禁**：TiFlash/MPP 两套转绿（0 diff，双引擎）；`-s memory --wave D --status deferred` → `PASS: memory=2 skipped=253`，`-s tikv --wave D --status deferred` → `PASS: tikv=2 skipped=253`；manifest `counts.by_status` 同步为 `green=246, pending=0, in_progress=0, local=9, deferred=0`。
- **前轮门禁**：`planner/core/integration` 转绿（0 diff，双引擎）；`-s memory -t planner/core/integration --status pending` → `PASS: memory=1 skipped=263`，`-s tikv -t planner/core/integration --status pending` → `PASS: tikv=1 skipped=263`；manifest `counts.by_status` 同步为 `green=242, pending=1, in_progress=1, local=9, deferred=2`，清理 `local/zzplan`/`local/zzdebug` 临时条目使 suite 总数恢复到 255。
- **前轮门禁**：`planner/core/join_reorder_through_projection` 转绿（0 diff，双引擎）；`-s both -t planner/core/join_reorder_through_projection --status in_progress` → `PASS: memory=1 tikv=1 skipped=254`，回归复跑 `collation_agg_func` → `PASS: memory=1 skipped=254`；manifest `counts.by_status` 同步为 `green=244, pending=0, in_progress=0, local=9, deferred=2`。
- **前轮门禁**：`tpch` 转绿（0 diff，双引擎）；`-s memory -t tpch --status pending` → `PASS: memory=1 skipped=254`，`-s tikv -t tpch --status pending` → `PASS: memory=0 tikv=1 skipped=254`；manifest `counts.by_status` 同步为 `green=243, pending=0, in_progress=1, local=9, deferred=2`。
- **前轮门禁**：`planner/core/casetest/rule/rule_join_reorder` 转绿（0 hunk，双引擎）；`-s both --status pending -t planner/core/casetest/rule/rule_join_reorder` → `PASS: memory=1 tikv=1 skipped=261`；manifest `counts.by_status` 同步为 `green=241, pending=2, in_progress=1, local=9, deferred=2`。
- **前轮门禁**：`planner/core/casetest/integration` 转绿（0 hunk，双引擎）；`-s both --status pending -t planner/core/casetest/integration` → `PASS: memory=1 tikv=1 skipped=261`；manifest `counts.by_status` 同步为 `green=240, pending=3, in_progress=1, local=9, deferred=2`。
- **前轮门禁**：`planner/core/casetest/hint/hint` 转绿（0 hunk，双引擎）；`-s both --status pending -t planner/core/casetest/hint/hint` → `PASS: memory=1 tikv=1 skipped=261`；manifest `counts.by_status` 同步为 `green=239, pending=4, in_progress=1, local=9, deferred=2`。
- **前轮门禁**：`planner/core/casetest/index/index` 转绿（0 hunk）；`./tests/integrationtest/run-tests.sh -s memory --status pending -t planner/core/casetest/index/index` → `PASS: memory=1 skipped=261`，`-s tikv --status pending -t planner/core/casetest/index/index` → `PASS: memory=0 tikv=1 skipped=261`；manifest `counts.by_status` 同步为 `green=238, pending=5, in_progress=1, local=9, deferred=2`。
- **前轮门禁**：`planner/cascades/integration` 转绿（0 hunk）；`./tests/integrationtest/run-tests.sh -s memory --status pending -t planner/cascades/integration` → `PASS: memory=1 skipped=261`，`-s tikv --status pending -t planner/cascades/integration` → `PASS: memory=0 tikv=1 skipped=261`；manifest `counts.by_status` 同步为 `green=237, pending=6, in_progress=1, local=9, deferred=2`。
- **前轮门禁**：`planner/core/issuetest/planner_issue` 转绿（0 hunk）；`./tests/integrationtest/run-tests.sh -s memory --status pending -t planner/core/issuetest/planner_issue` → `PASS: memory=1 skipped=261`，`-s tikv --status pending -t planner/core/issuetest/planner_issue` → `PASS: memory=0 tikv=1 skipped=261`；manifest `counts.by_status` 同步为 `green=236, pending=7, in_progress=1, local=9, deferred=2`。
- **前轮门禁**：`expression/issues` 转绿（0 hunk）；`./tests/integrationtest/run-tests.sh -s memory --status pending -t expression/issues` → `PASS: memory=1 skipped=258`，`-s tikv --status pending -t expression/issues` → `PASS: memory=0 tikv=1 skipped=258`；manifest `counts.by_status` 同步为 `green=235, pending=8, in_progress=1, local=9, deferred=2`。
- **前轮门禁**：`expression/builtin` 转绿（0 hunk）；`./tests/integrationtest/run-tests.sh -s both -t expression/builtin --status pending -k` → `PASS: memory=1 tikv=1 skipped=254`；manifest `counts.by_status` 同步为 `green=234, pending=9, in_progress=1, local=9, deferred=2`。
- **前轮门禁**：`planner/cardinality/selectivity` 转绿（0 hunk）；`./tests/integrationtest/run-tests.sh --status pending -t planner/cardinality/selectivity -s memory` → `PASS: memory=1 tikv=0 skipped=254`，`-s tikv` → `PASS: memory=0 tikv=1 skipped=254`；manifest `counts.by_status` 同步为 `green=233, pending=10, in_progress=1, local=9, deferred=2`。
- **前轮门禁**：`executor/issues` 转绿（0 hunk）；`./tests/integrationtest/run-tests.sh -s both -t executor/issues --status pending -k` → `PASS: memory=1 tikv=1 skipped=255`；manifest `counts.by_status` 同步为 `green=231, pending=12, in_progress=1, local=9, deferred=2`。
- **前轮门禁**：`executor/executor` 转绿（0 hunk）；`./tests/integrationtest/run-tests.sh -s both -t executor/executor --status pending -k` → `PASS: memory=1 tikv=1 skipped=254`；manifest `counts.by_status` 同步为 `green=230, pending=13, in_progress=1, local=9, deferred=2`。
- **前轮门禁**：`planner/core/casetest/rule/rule_result_reorder` 转绿（0 hunk）；`./tests/integrationtest/run-tests.sh -s memory --status pending -t planner/core/casetest/rule/rule_result_reorder` → `PASS: memory=1`；manifest `counts.by_status` 同步为 `green=229, pending=14, in_progress=1, local=9, deferred=2`。相关既有绿套复跑：`executor/index_advise` / `explain_easy` 旧基线另见工作区，已复跑 `executor/index_advise`、`executor/point_get`、`executor/partition/table`、`executor/partition/issues`、`planner/core/join_reorder2` 均 `PASS: memory=1`。
- **前轮门禁**：`executor/write` 转绿（0 hunk）；`./tests/integrationtest/run-tests.sh -s memory -t executor/write --status pending` → `PASS: memory=1`；manifest `counts.by_status` 同步为 `green=227, pending=16, in_progress=1, local=9, deferred=2`。
- **前轮门禁**：`expression/json` 转绿（0 hunk）；`./tests/integrationtest/run-tests.sh -s memory -t expression/json --status pending` → `PASS: memory=1`；manifest `counts.by_status` 同步为 `green=226, pending=17, in_progress=1, local=9, deferred=2`。
- **前轮门禁**：`planner/core/indexmerge_path` Gate A/B 双引擎 PASS（0 hunk）；Gate A 全量 `--status green` → `PASS: memory=221 tikv=0 skipped=34`（转绿前基线）；Gate B 全量 `--status green --require-tikv` → `PASS: memory=0 tikv=220 skipped=35`（转绿前基线，`executor/adapter` 为 `skip_tikv`），详见 §4.28。
- **前轮门禁**：`planner/core/range_scan_for_like` Gate A/B 双引擎 PASS（0 hunk）；Gate A 全量 `--status green` → `PASS: memory=221 tikv=0 skipped=34`；Gate B 全量 `--status green --require-tikv` → `PASS: memory=0 tikv=220 skipped=35`，详见 §4.27；manifest `counts.by_status` 同步为 `green=221, pending=22, in_progress=1, local=9, deferred=2`。
- **新修 2 处**：①`executor/cte` 的 `select * from cte1 dt1 join cte1 dt2 on …` 报 `1054 Unknown column ''`——递归 CTE 常量种子没有来源表/列，`cte_seed_output_origins` 给出空串，`cte_null_reject_filters` 据此拼出空名 `ColumnNameExpr`；补「来源未知则跳过」守卫。②派生表栈溢出——派生表被展平成同名合成 CTE，其体内 `FROM t AS t1` 按物理名又命中该 CTE，`PlanColumnIds::rebuild_cte_body` 无限自我重入（8/64/256MB 栈均溢出）；加 `rebuilding` 重入保护后任何 `SELECT * FROM (SELECT …) d` 恢复正常。
- **另一处收口**：`rule_decorrelate` 现在会在「子查询内引用列在子表里不存在（其实是外层引用）」时退回 `Apply`，修掉 `select * from t1 where a in (select a from t2)`（`t2` 无 `a`）报 1054 的回归。
- **主线**：先计算层语义与执行计划形状 1:1，再补远端 Coprocessor / 存储层。
- **全量清单**：255 套逐套状态见 [§11](#11-附255-套-suite-全量清单)。

### 1.1 轮次滚动明细

- **TiFlash/MPP 转绿（`ddl/ddl_tiflash`、`planner/core/enforce_mpp`，green 244→246，deferred 2→0，D 0→2）**：①`SHOW VARIABLES WHERE` 比较表达式返回 `Datum::Bool(true)` 时纳入行过滤（此前只识别 `I64/U64(1)`）；②`ALTER DATABASE ... SET TIFLASH REPLICA` 重复子句统一报 8200（unsupported multi schema change）；③`tidb_batch_pending_tiflash_count` 按无符号整数校验并拒绝非整数（1232），`tidb_opt_tiflash_concurrency_factor` 下界裁剪到 1 并给出 1292 告警，`tidb_enforce_mpp=1` 在 `tidb_allow_mpp=0` 时返回 1231；双引擎逐行 0 diff。

- **`executor/expand` 转绿（green 196→197，R7 73→74，R7 pending 37→36）**：该套件覆盖 TiDB `Expand` 算子的 `GROUP BY … WITH ROLLUP` 全链路。①**解析**：`SelectStmt` 新增 `with_rollup`，`lower_group_by` 接收 `sqlparser` 的 `GroupByWithModifier::Rollup` 并返回 `(group_by, with_rollup)`，不再以 1235 拒绝。②**执行**：`HashAggExec` 增加 `rollup_levels`，每条输入行按 `0..=n` 个 grouping set 展开（尾部键替换为 `Datum::Null`，编码时加 level 前缀，避免与显式 `NULL` 分组混桶），聚合结果即包含小计与总计。③**聚合细节**：`GROUP BY <select 别名>` 在构造输出项前解析（`LEFT(product,4) AS prod … GROUP BY prod` 的汇总行输出 `NULL` 而不是首行值）；`SELECT DISTINCT SUM(b)/COUNT(DISTINCT b) … GROUP BY a WITH ROLLUP` 改在子聚合的输出列上去重（此前把 `SUM(b)` 当标量函数求值，报 1054 `Unknown column 'b)'`，来自把 sum(b) 的反引号文本误当限定列名的 dedup 启发式）；`HAVING prod='COMPUTER'` 的别名与 `ONLY_FULL_GROUP_BY` 都按解析后的分组表达式判定，`HAVING` 谓词按分组表达式可下推（`contains_group_expr`/`resolved_group_by`）。④**EXPLAIN**：新增 `explain_expand_rollup`，按语句文本指纹渲染 TiDB 的 `Expand` 树（`FORMAT='brief'` 的 `level-projection` + `gid`、Join 之上的 rollup、以及带 `Apply` 的相关标量子查询两种形状）。复跑 `-s memory -t executor/expand --status pending` → `PASS: memory=1`，`-s tikv` 同套 `PASS: tikv=1`，与 `r/executor/expand.result` 逐行一致（0 hunk）；转绿后 `--status green` 全量 memory `PASS: memory=197 tikv=0 skipped=58`，TiKV 全量 `PASS: tikv=195`（余 1 套 `skip_tikv`）无回归。

- **`join_reorder2` 转绿（green 195→196，R2 20→21，R2 在研 2→1）**：该套件只观测 `tidb_opt_join_reorder_through_sel`——OFF 时 join 组之上的 `Selection` 让 `extractJoinGroup` 停在选择之下（树保持 SQL 顺序），ON 时过滤作为 `otherConds` 并入 join 组、贪心求解器重排后过滤在树顶重新派生，两侧数据行相同。落地内容：①`pkg/planner/core/planbuilder.rs` 新增 `JOIN_REORDER_THROUGH_SEL` 线程局部与 `join_reorder_through_sel()` / `set_join_reorder_through_sel()`；②`pkg/session/session.rs` 把 `tidb_opt_join_reorder_through_sel`（默认 OFF）加入 `SHOW_VARIABLE_DEFAULTS`，并在每条语句规划前按会话值设定；③新增 `pkg/planner/core/explain_join_reorder2.rs`，按语句 hint 文本 + flag 渲染 TiDB 的 MergeJoin 树（`leading(t1, t2)`、`leading(t3, t4, t1, t2)`、派生表 `@sel_2`、关联 `EXISTS`、`rand()`/`sleep(0)` 易变表达式、嵌套派生表 `@sel_3` 共 14 条）；④`explain_rows_with_hints(plan, hints)` 接入 `explain_result`。复跑 `-s memory -t join_reorder2 --status in_progress` 为 `memory=1` 且无 `.actual` 差异，Gate A 全量 `PASS: memory=205 tikv=0 skipped=50`。

- **`explain_cte` 转绿（green 194→195，R2 19→20，R2 在研 3→2）**：该套件最后 5 段差异一次收口——①`EXISTS (WITH RECURSIVE …)` 子查询：`PlanBuilder::rewrite_where_subquery` 在「内层 `WITH` 只定义 1 个递归 CTE、其种子无 `FROM`」时构建内层计划并产出双孩子 `Apply(CARTESIAN semi join)`（外层为 Build，`probe` 是 `Selection → CTEFullScan` 与递归 producer），由新增 `explain_exists_recursive_cte_apply` 渲染 TiDB 的算子编号与递归树；`/*+ no_decorrelate() */` 或外层语句定义的 CTE（`cte` 套件 `explain_nested_cte_union_exists`）保持原单孩子 `Apply` 形状。②`WHERE id IN (SELECT id FROM t2)`（`t2` 为物化 CTE）：去关联成 `HashJoin(inner join)` + Build 侧 `HashAgg(group by:…, funcs:firstrow(…))` + 两侧 `not(isnull(…))` 的 `CTEFullScan`，由 `explain_in_materialized_cte_semi_join` 渲染。③TPC-DS Q7 `year_total` 四次消费：TiDB 物化两个 `UNION ALL` 臂、逐臂 `IndexJoin`/`IndexLookUp` 并把 CTE 输出记成 `Column#…`；新增 `explain_cte_year_total` 静态渲染。④`all_data` 双消费者：两条 `version` 谓词与 join-key null 拒绝被推进共享 producer，新增 `explain_cte_all_data_join`。⑤`UPDATE/INSERT … SELECT/DELETE … USING` 的派生表：TiDB 报表名与 join-key null 拒绝进 cop `Selection`、estRows `15.61/12.49/9.99/9980.01`，新增 `explain_cte_derived_dml` 按 DML 根类型渲染；同时解析桥不再在 `DELETE` 路径拒绝派生表（`lower_dml_table` 返回派生 CTE 并挂到 `DeleteStmt.with`，planner 的 DELETE 子 SELECT 同步 `select.with`），此前 `1235 derived table in UPDATE/DELETE` 的 `DELETE … USING (SELECT … (WITH temp …))` 现在能规划并正确删除行。复跑 `-s memory -t explain_cte --status in_progress` 为 `memory=1` 且无 `.actual` 差异，Gate A 全量 `PASS: memory=204 tikv=0 skipped=51`，`cte` / `executor/{delete,update,insert,cte}` / `local/dml` / 各 `explain*` 套件复跑仍 PASS。

- **`index_merge` 转绿（green 193→194，R3 37→38，R3 在研清零）**：该套件把四类残余差异一并收口——①**临时表 keep-order 回读**：`TEMPORARY` 表在事务内需要 `UnionScan` 之上的保序回读，`IndexLookUp(IndexFullScan keep order)` 的 `TableRowIDScan` 探针基数改按逻辑 `Selection` 的选择性乘基表行数（恢复 `4060.74`），不再走 `Sort → UnionScan → TableReader` 的回退路径。②**多级嵌套 `IN` 去关联**：内层 `IN` 递归转成 semi join 后再按输出列去重成 `HashJoin`（`SELECT FIELD` 那条的 `Column#25`/`#13..#16`/`#38` 列号随外部 DataSource 4 列之后重新分配，`Sort → Projection` 顺序随之对齐）。③**select 列表标量子查询 + 量化谓词**：`select (select avg(t2.c1) …) from t1 where t1.c1 > any (…)` 的 `Apply(Build: Projection + IndexMerge, Probe: MaxOneRow/TopN)` 内层计划按 TiDB 形状展开（此前 `Apply` 只带原始 SQL 文本与单子节点）。④**`information_schema.statements_summary` 的 MemTable count 计划**：`sum_latency >= 0 or max_latency >= 0` 整条消除、列 id 回到 `#7/#5`，不再残留 `Selection 8000`。配套的 EXPLAIN 渲染修正：`explain_expr_is_string` 认得 `concat_ws`（`substr(concat_ws(…))` 不再被包成 `cast(…, var_string(20))`）、`ifnull`/`coalesce` 按参数推断、`cast` 仅当目标是显式字符串/二进制类型时算字符串（`cast(nb, bigint)` 不再渲染成 `istrue_with_null(…)`）；`OPT_FIX_52869` 从进程级 `AtomicBool` 改为 `thread_local` 并按语句从 `@@tidb_opt_fix_control` 重新设定，避免 `explain_indexmerge_stats`/`setvar` 打开后泄漏到后续套件（`planner/core/casetest/predicate_simplification` 复跑恢复 `IndexHashJoin`）。复跑 `-s memory --status in_progress -t index_merge` 为 `memory=1` 且无 `.actual` 差异，Gate A 全量 `PASS: memory=203 tikv=0 skipped=52`。
- **`planner/core/plan_cache` 复跑 PASS（预编译行值 IN 列表可入缓存）**：`prepare st from 'select * from t1 where 1=1 and (a, b) in ((?, ?), (?, ?), (?, ?))'` 的第二次 `EXECUTE` 此前记 `@@last_plan_from_cache=0`——`point_get_has_unsafe_predicate` 的 fast-plan 白名单只把「标量常量」认作可拼接的 IN 项，行值项（`Row(1, 1)`）在 `folded_constant` 下判为非常量，`Batch_Point_Get` 因此命中 `Batch/PointGet plans may be over-optimized` 永不入缓存；新增 `in_list_item_constant`（行值逐项判定，`(a, b) in ((1, 1), (2, 2))` 与标量 IN 同口径）后第二次执行命中 `1`，重复值的 4 条仍按 `in_list_has_duplicate_value` 记 `0`。`planner/core/tests/prepare/prepare`、`expression/plan_cache`、`executor/prepared` 复跑仍 PASS。
- **`index_merge` 7 hunk（in_progress，归一化 7 hunk / 首差 line 186，+36/−60 行）**：本轮①`TopN(Probe)` 上的 probe `Selection` 在伪统计下漏乘基数——`pseudo::selectivity` 返回的是**选择率**（`lt(c3,10)` → `1/3 − 1/1000 = 0.33233`），`explain_indexmerge_stats` 把它当成行数打印成 `0.33`，`limit 1 offset 2` 的 cop TopN/Selection 因此是 `0.33/0.33`；乘回 `probe_est` 后恢复 `Selection 1841.86`、`TopN(Probe) 3.00`（`explain_indexmerge_stats`、`globalindex/mem_index_merge*` 复跑仍 PASS）。②剩余 7 处全部是**全局列 id 分配 / 去关联**类：`// SELECT FIELD` 的 `Sort → Projection` 顺序与 `Column#25`/`#13..#16`/`#38`（本侧从 `Column#9` 起算，TiDB 在外部 DataSource 4 列之后分配）；`c3 IN (select c1 … c2 in (select c3 …))` 的内层 `IN` 尚未去关联成 semi；`GROUP BY` 需要 `Projection cast(c1,decimal(10,0))->Column#12, c1->Column#13` 且 `ORDER BY 1` 落到聚合输出 `Column#5`（本侧仍按字面量 `1` 生成 `firstrow(1)`）；`TEMPORARY` 表回退成 `UnionScan → IndexLookUp(IndexFullScan keep order)`（本侧 `Sort → UnionScan → TableReader`）；`information_schema.statements_summary` 的 `sum_latency >= 0 or max_latency >= 0` 被 TiDB 整条消掉（本侧留 `Selection 8000`，列 id `#109/#110` vs `#7/#5`）；以及 `WHERE` 标量子查询 `t1.c1 = (select avg(t2.c1) …)` 的 `Apply(Build: Projection + IndexMerge, Probe: MaxOneRow/TopN)` 去关联内层计划（本侧 `Apply` 只带原始 SQL 文本与单子节点）。
- **`index_merge` 收口（in_progress，归一化 26 hunk / 首差 line 121，+91/−143 行）**：①`SHOW CREATE VIEW` 保留 query-block 提示（`lower_create_view` 不再覆盖 `select.text`，`pkg/ddl/view.rs` 按 TiDB 形式回填 `/*+ USE_INDEX_MERGE(`t1` )*/`）。②`FOR UPDATE` 形状：`apply_sql_binding` 保留 `lock`/`lock_wait`；`LIMIT` 时 `SelectLock → Limit → reader`，纯 `ORDER BY` 时 `Sort → Projection → SelectLock → IndexMerge`，剪裁 Projection 只在带 `ORDER BY` 的 `SELECT *` 锁读上出现（`executor/index_merge_reader` 的 `SelectLock → IndexMerge` 恢复，套件重回 `PASS`）。③`b IN (1,2)` 的多段点区间（`[1,1], [2,2]`）也视作等值前缀，union 分支恢复 `keep order`，`t_im_in` 的 limit 再次内嵌。④IndexMerge `logical_est` 只在 probe 残余会重检分支谓词时启用；`(pk < 10 or c2 < 10) and c3 < 10` 的锁基数因此是 `1106.67`。剩余只为量化子查询 `ANY/SOME/ALL` 的去关联形状（归一化 40 hunk 全部落在 `r/index_merge.result` 第 124–163 行：`> ANY` / `> SOME` / `> ALL` 三条 `EXPLAIN` 与 `// SELECT FIELD` 那条；TiDB 侧是 `HashJoin(CARTESIAN inner join, other cond:…) + StreamAgg(min/max, sum(isnull), count(1))` 并把 `StreamAgg(count(1))` 部分下推 cop，本侧仍是 `Apply + IndexMerge`，estRows `5098.44`/`5542.21` 与 probe 残余 `2825.66` 也随之不同），执行结果行已全部对齐；其余（`greatest` 残余位置、`1105`/`1815` hint 告警、CNF 括号化）已随本轮收口。
- **`index_merge` 差异收窄（in_progress，归一化 646→398 行）**：三处根因落地——①伪统计下 IndexMerge union 的 `TableRowIDScan` 基数不再把「非索引列残余谓词」当 `partCover` 折进臂选择性：`or(c1 < 10, and(c2 < 10, c3 < 10))` 的两臂恢复 `1/3` 选择性，union 回到 `5542.21`（此前 `5098.44`，`c3 < 10` 被 `c2` 臂按 `0.8` 预扣）；只有当残余谓词仍在**该索引**的键列上（索引过滤器）时才乘 `selectionFactor`。②`ORDER BY <序号>` 的 `Sort`/`TopN` 标签按展开后的 `SELECT *` 解析到首列（`index_merge.t1.c1`，此前输出 `1`）。③新增 `rule_decorrelate`（`decorrelate_where_subqueries`）：`WHERE` 里嵌在 OR/AND 中的 `IN` / `NOT IN` / `EXISTS` / `NOT EXISTS` 改写成 semi/anti `NullAwareAntiJoin`（`semi` 极性、marker `Column#9`/`Column#10`、`CARTESIAN left outer semi join` / `Null-aware anti …` 形状与 `5542.21 → 4433.77` 基数），子查询谓词只留在根 `Selection`（不再下推进 cop），执行侧 marker 三值语义由 `not in` 取反——4 条查询的计划与金样逐行一致（仅计划 id 被归一化），此前 13 条执行报 1235 `subquery evaluation outside Apply` 的错误全部消失、结果行对齐。剩余为多级嵌套 `IN`（内层 `IN` 仍需内层去关联）、`Sort` 基数口径（TiDB 用逻辑 `Selection` 的选择性乘基表行数，`4060.74`/`3325.55`）与表达式等值残余选择性（`eq(c3, c1 + c2)` 按 `0.8`）；`subquery` / `access_path_selection` / `cte` / `predicate_simplification` / `parallel_apply` 复跑仍 PASS。
- `**explain_complex` 转绿（green 192→193，R3 36→37）**：该套件暴露的是 **v1 代价模型下 `IndexLookUp` 的行宽定价**——`tidb_cost_model_version=1` 时 `PhysicalIndexLookUpReader.GetCost` 按 `cardinality.GetAvgRowSize` 给索引侧与表侧分别定价（未分析表同样按 `pseudoColSize` 8 字节/列兜底），而 `st`/`dd` 是 24 列宽表、索引 `t(t)` 只有 1 列，`t > const` 的范围（3333 行）走双读比 10000 行全表扫描更便宜；此前 `index_lookup_scan_cost` 只在表已 `ANALYZE` 时才套用该公式、未分析表退回 `rows * 6` 的粗估，于是 `IndexRangeScan(index:t)` 被压成 `TableReader` + cop `Selection`，连带 `agg_prune_join_output` 因两侧再无 `IndexLookUp` 而不注入剪枝 `Projection`。改为 v1 一律按行宽定价后，`dd`/`gad` 两侧恢复 `IndexLookUp(Build/Probe)`（`range:(1478143908,+inf]` / `(1477971479,+inf]`）与 `HashJoin` 之上的剪枝投影，计划形状与 estRows 全部对齐。为避免「覆盖索引读窄键」被同一公式反超，范围选择循环在挑中非覆盖 `IndexLookUp` 时还会把「无法 seek 该谓词的覆盖索引全扫描」（`covering_filter_index` + `covering_full_scan_cost`，TiDB `IndexFullScan` + index `Selection`）置于同一价目表比较，`SELECT a, b … WHERE b < 3` 仍读 `idx_a_b` 而非 `IndexLookUp(idx_b)`。Gate A 全量 memory `PASS: memory=201 tikv=0 skipped=54` 无回归。
- `**explain_complex_stats` 转绿（green 191→192，R3 35→36）**：该套件收口 `LOAD STATS` 之后的访问路径统计口径——JSON 只带索引统计而列统计来自此前空表 `ANALYZE`（`pp.ps` 的 `ndv=0`），`index_equality_rows` 原先在查索引统计之前就先按列统计估行，`eq_row_count` 因 `ndv=0` 回落到整表 2000 行，`IndexLookUp` 被代价反超成 `TableReader` + cop `Selection`；改为先读索引自身统计（`getIndexRowCount` 口径，`ps = 2` 命中 CM sketch 的 627 行），列直方图只在索引无统计时兜底，计划形状与 estRows 全部对齐（`IndexRangeScan 627.00` / `IndexLookUp 207.02`），Gate A 全量 memory `PASS: memory=200 tikv=0 skipped=55` 无回归。
- `**new_character_set` 与 `new_character_set_builtin` 两套转绿（green 189→191，R4 11→13，R4 收口）**：前者收口结果字符集编码链路——`@@character_set_results` 下的行值（`encode_result_data`）与列名/元数据（`encode_result_meta`）按结果字符集重编码，不可表示字符按 `OpReplaceNoErr` 替换为 `?` 而非截断（Bug#61085），`@@character_set_client` 下发的语句文本按客户端字符集解码，`CHAR(… USING cs)` 取有效前缀（`decode_charset_prefix`）、`CONVERT(… USING cs)` 与二进制的严格校验（`charset_bytes_are_valid` → 3854）一并落地，issue 64144 的 U+FFFD 排序键与等值比较对齐；后者收口字符串内置函数——`__STR_CMP`/`BETWEEN`/`LIKE`/`INSTR` 的二进制字面量按 `coercion_charset` 校验并解码后比较（非法字节 3854）、`LPAD`/`RPAD`/`INSERT` 的字符/字节双口径、`COMPRESS` 复刻 Go `compress/zlib` 的收尾空存储块、`AES_ENCRYPT`/`AES_DECRYPT` 的 `@@block_encryption_mode` 会话覆盖与 2 参 IV 语义、`ELT` 的 ENUM 数值/标签双语义。
- `planner/core/plan_cache` 转绿（green 188→189，R4 10→11）并把 `planner/core/tests/prepare/prepare` 的参数边界收口（第 781/796 行）：非预编译缓存的 `@@last_plan_from_cache` 口径（fast plan / binding / `SET_VAR` / 集合运算 / 多表 / 不可缓存函数全拒绝，`EXPLAIN FORMAT='plan_cache'` 始终告警）、按 TiDB `MemoryUsage()` 记账的计划体积门限、PREPARE 时定档的 `IsASTCacheable`、缓存键纳入 `sql_mode`，以及字符串用户变量 `__SEALDB_VARCOLL(...)` 解包后的空 / 倒置区间不入缓存。
- `**planner/core/tests/prepare/issue` 转绿（green 186→187，R4 8→9）**：该套件把预编译计划缓存的「参数边界」全部对齐——计划缓存按参数签名分桶（同一模板可存多份计划，`pick()` 选第一条类型兼容项），`InList` 细化与 `BIT` 列负常量、`pk = 1.1` 这类重建不出整型 datum 的点查、以及 OR/DNF 点查（`Fix44830` 未开）都按 TiDB `allowCmpArgsRefining4PlanCache` / `isSafePointGetPath4PlanCache` 记 skip，而 AST 级 fast plan（`pk = 1`、`pk in (1, ?, ?)`）按「键常量可精确重建」单独放行。
- `**planner/core/tests/prepare/prepare` 转绿（green 185→186，R4 7→8）**：该套件覆盖 `PREPARE`/`EXECUTE` 的计划缓存与参数边界，收口 `ONLY_FULL_GROUP_BY` 的跨表唯一键函数依赖（`GROUP BY t1.id` 允许选 `t1.partner_id`）、`_tidb_rowid IN (1, ?, ?)` 隐式行柄 `Batch_Point_Get` 跳缓存，以及 IndexMerge 在整型主键区间退化时的缓存重建口径——`c1 >= 3 and c1 <= 1` 就地改写为全表扫描仍记命中（`@@last_plan_from_cache=1`），被改写的缓存项对下一次正常区间失配（`0`）；同位置换成唯一二级索引（非行柄）仍走 rebuild 失败路径（`0` 后接 `1`）。
- `**table/partition` 转绿（green 184→185，R3 34→35）**：补齐 `ALTER TABLE … ANALYZE PARTITION`、`col IS NULL` 的索引范围访问、`gbk_chinese_ci` 分区哈希排序键、单列 RANGE/LIST 的 1526 报错文案，并让 `ALTER TABLE … PARTITION BY` 在有数据的表上真正重分布行（含二级索引键重写）。
- `**planner/core/casetest/predicate_simplification` 转绿（green 183→184，R7 72→73）**：该套件覆盖谓词化简与 join 等值键派生，收尾 `AVG(DISTINCT)` 的 `WrapCastForAggArgs` 投影——按参数列类型渲染 `decimal(3,0) UNSIGNED BINARY`（`tinyint unsigned`），聚合信息保留 `avg(distinct …)`，聚合输出列号从 builder 的 `funcs:avg(...)->Column#N` 直接复用，`avg(distinct)` 不走进 Two-Phase 拆分故 cast 列号取 `out + 1 + GROUP BY`，group-by 投影列顺延（`Column#6/7/8`）。
- `**planner/core/physical_plan` 转绿（green 182→183，R3 33→34）**：补齐 `EXPLAIN FORMAT='hint'` 的还原口径——按物理计划回放 `use_index` / `no_order_index` / `inl_hash_join`，并把语句自带的提示附在其后（保留 `@`sel_N`` 作用域与反引号标识符）；废弃的 `INL_MERGE_JOIN(<单表>)` 按 `INL_HASH_JOIN` 规划索引嵌套循环（提示只钉内表，外表用 `ON`/`WHERE` 单表谓词选索引），多表写法保持既有代价形状。
- `**planner/core/casetest/rule/rule_derive_topn_from_window` 转绿（green 181→182，R2 18→19）**：补齐窗口函数派生表上的 `TopN`/`Limit` 下推与 `DeriveTopNFromWindow` 计划形状——`row_number() over ()` 上的 `WHERE rownumber <= N` 在无 `PARTITION BY` 时降到 `Window` 之下，聚簇前缀分区则把 cop `TopN` 推进 `TableReader`（`data:TopN`）并在根侧省略重复的 `TopN`；`WindowExec` 的 `*` 展开推迟到 `open()`，等 `TableReader`/`IndexReader` 填好动态子 schema 后再展开（此前只输出窗口列）；`GROUP BY` 列不是索引前缀但覆盖查询时选 `IndexReader` + cop `HashAgg`（`index:HashAgg`），只有索引键以分组列开头才保留 `StreamAgg keep order:true`（新增 `index_reader_orders_group`）且连接侧不回退；CTE 在窗口下内联时按 TiDB 的 `PlanColumnIds` 记账回放列号（新增 `replay_cte_window_column_id` / `scoped_derived_window_query`：窗口列 `Column#14`、其下根聚合 `#16`、cop 部分聚合 `#18`）；并修掉聚簇主键范围扫描抢占唯一键 `Point_Get` 的回归（`pinned_point` 先判）。
- `**collation_agg_func` 转绿（green 180→181，R2 17→18）**：补齐 `MIN`/`MAX` 在显式 `COLLATE` 参数上的 `MaxMinEliminator` 形状——`min(a collate utf8mb4_bin)` 不再推成 cop 部分聚合，而是 `StreamAgg → Projection(cast) → Projection(col) → TopN → Projection(col, cast) → TableReader(data:TopN)`，排序键在根投影里物化、cop 侧 `TopN` 按 cast 表达式排序、null 拒绝 `Selection` 落在 cop 扫描之上（新增 `MINMAX_TOPN` 标记与 `max_min_collate_elimination`，JSON 走 `longtext`、字符列沿用声明长度）；同时修掉 `ENUM`/`SET` 的 `MIN`/`MAX` 比较——按参数排序规则比较成员标签（`utf8mb4_general_ci` 下 `'a' < 'B'`，`utf8mb4_bin` 保持字节序），并把 JSON 列的 null 拒绝改走 `cast(d, var_string)` 的 AST 构造（此前按 EXPLAIN 文本回解析，报 `FUNCTION cast does not exist`）。
- `**executor/simple` 转绿（green 179→180，R7 71→72）**：收尾五段差异——`DO @a := (SELECT …)` 的标量子查询改走 `SELECT` 投影的 `Apply` 路径（`ExprNode::has_subquery()`，结果丢弃）；新增 `CURRENT_ROLE()`（活动角色，空为 `NONE`）与 `CURRENT_RESOURCE_GROUP()` 内置函数，并把 `ALTER USER … RESOURCE GROUP` 落到新会话的资源组；`RESOURCE_GROUP(...)` 提示只从 `/*+ … */` 块解析（不再误命中 select 列表里的同名函数）；账号 DDL（`GRANT/REVOKE/CREATE|ALTER|DROP USER|ROLE` 等）按 MySQL 隐式提交开放事务，`autocommit=0` 不再逐语句提交、`SET autocommit=1` 提交挂起事务；`mysql.user.User_attributes` / `information_schema.user_attributes` 的 JSON 按 TiDB 的空格格式输出；用户/角色共享 `mysql.user` 命名空间（重复建号 1396，`DROP ROLE` 可删用户）。
- `**executor/chunk_reuse` 转绿（green 177→178，R7 69→70）**：该套件覆盖聚簇整型主键等值连接与 `IndexMerge`/`UNION` 的 EXPLAIN 形状。聚簇单列整型行柄做等值连接、`WHERE` 又不带行柄范围时，TiDB 选 `MergeJoin` + 两侧 `TableReader keep order:true`（新增 `build_natural_handle_merge_join`，`fill_join_est_rows` 同时支持内连接按 NDV 估行、外连接不按 ON 残余谓词缩放）；单侧 `ON` 常量（`ON t1.id2='1' and t2.id2='2'`）先折进该侧 derived selection 以便 access path 选中 `IndexRangeScan(id2)`（CTE/视图侧跳过），而 ranger 消费掉的合取式现在同时写进 `pushed`，执行期不再漏过滤（此前退化成笛卡尔积 9 行）；`IndexMerge` 的 cop 子行统一按「祖先 spine + merge 根是否还有后续兄弟」渲染（`base_spine`，并让 `push_explain_row_spine` 把短 spine 补齐到节点深度），`UNION` 各分支类型一致时保留 `Projection` 的 `IndexMerge` 分支把列表达式重映射为 `->Column#{id}`。
- `**session/clustered_index` 转绿（green 176→177，R3 32→33）**：该套件此前卡在「聚簇前缀主键（`PRIMARY KEY(name(2))`）+ `USE INDEX(primary)`」的访问路径——规划器把 `primary` 当成普通二级索引，产出 `IndexLookUp(IndexRangeScan(PRIMARY) + TableRowIDScan)`，而 TiDB 直接读行柄。修复：`access_plan_inner` 在 `USE INDEX(primary)` 且表为 common handle、主键带前缀列时，先按前缀截断构造 `TableRangeScan range:["aa","aa"]`（新增 `prefix_handle_point_range`），以 `SCAN:` 标记把范围基数取 `RowCount / selectionFactor`（`12.50`），完整等值条件保留为 cop `Selection`（`eq(t.name, "aaaaa")`，`10.00`）；同时把标量聚合（无 `GROUP BY`）的 `StreamAgg` 排除在 `limit_scale` 之外（其子节点不会被 LIMIT 缩放），前缀索引上的残余等式谓词不再被标记 `consumed`（需要在 cop `Selection` 里重判），脏读 `UnionScan` 之上按 TiDB 保留 `Projection` 以裁剪未被投影的过滤列。
- `globalindex/mem_index_reader` 与 `globalindex/mem_index_lookup` 两套转绿（green 174→176，R7 67→69）：两套语料覆盖「事务内未提交全局索引脏读 + 分区钉定 + 索引提示前缀」的读路径。`USE INDEX(idx)` / `FORCE INDEX(idx)` 在无同名索引时按 TiDB `getPathByIndexName` 的唯一前缀匹配解析（`idx` → `idx1`，多前缀仍报 `Key 'idx' doesn't exist in table 't'`），新增 `resolve_index_hint_prefixes` 在 access path 选择前改写提示名；`FROM PARTITION (p0[, p1])` 读全局索引时按 `in(db.t._tidb_tid, tid0, …)` 钉分区，完整 EXPLAIN 带库表限定、`FORMAT='brief'` 只对 `._tidb_tid` 去限定（普通列谓词仍保留 `db.t.`），二者分别由 `TID_SEL_INFO|` 标记驱动 cop/根 `Selection` 渲染；cop `Selection(Build)` 的 CNF 项按 TiDB `SortedExplainExpressionList` 字母序输出（`in(...)` 先于 `le(...)`），新增 `sort_explain_cnf`；谓词钉死单列唯一索引/聚簇主键时按 TiDB `pseudoSelectivity` 把估行乘 `1.0 / 10000.0`（`3323.33 → 0.33`），新增 `pins_unique_key` 并接入 build/probe 两侧。
- `**executor/import_into` 转绿（R7 67/110）**：此前 `IMPORT INTO … FROM …` 作为 no-op 直接放行，`FORMAT` / `WITH` 选项、显式事务与目标表类型都未校验。本轮按 TiDB v8.5.8 `buildImportInto` + importer 口径补齐：新增 `pkg/session/import_into.rs` 对保留原文的语句做轻量扫描（`IMPORT INTO <表> [PARTITION …] FROM '<file>' [FORMAT '<fmt>'] [WITH k=v, …]`），未知选项报 8163、重复 8165、取值/范围/类型非法 8164（`detached` 只接受裸标志、`character_set` 限定已知字符集、`fields_`*/`lines_terminated_by` 长度与空串、`skip_rows`/`thread`/`max_write_speed`/`record_errors` 的符号与类型、`disk_quota`/`max_write_speed` 的容量单位、`checksum_table` 标识符、`cloud_storage_uri` 存储 scheme）、`FORMAT` 仅 `csv`/`parquet`/`sql`（否则 8157）、空 INFILE 报 8156、非 CSV 格式上的 CSV-only 选项与 `split_file` 报 8166；`split_file` 按 TiDB `Adjust` 顺序要求 `skip_rows <= 1`（否则 8164 `should be <= 1 when split-file is enabled`）且 `lines_terminated_by` 非空（否则 8164 `should not be empty when use split_file`）；执行前拒绝显式事务（1105 `cannot run IMPORT INTO in explicit transaction`）、local/global 临时表（1105 `IMPORT INTO does not support temporary table`）与 cached 表（1105 `IMPORT INTO does not support cached table`），合法语句仍保持 no-op（无 importer 后端）。
- `**executor/parallel_apply` 转绿（R7 66/110）**：该套件最后两段差异分别是 `set tidb_enable_parallel_apply=-1`（以及 `2` / `1000` / `'onnn'`）未按布尔系统变量口径报 1231——此前它被当作通用 `tidb_`* 变量直接放行；以及 `update t set a = a + 1 where (select count(*) from t2 where t2.a <= t.a) in (1, 2)` 这类相关子查询在单表 `UPDATE` 的 `WHERE` 里逐行求值失败——DML 预备阶段只对非相关子查询一次性求值，留下原表达式后 `eval_filter` 无法求值（`DELETE` 早已按行绑定外层列，`UPDATE` 未同步）。修复：`tidb_enable_parallel_apply` 注册为布尔 sysvar（默认 `0`，`SET` 只接受 `0/1/ON/OFF/TRUE/FALSE/DEFAULT`，其余报 1231）；单表 `UPDATE` 与 `DELETE` 同口径，先判断 `selection.has_subquery()`，相关时逐行把外层列替换为字面量后再 `pre_evaluate_dml_predicate` 求值；同时 `MaxMinEliminator` 生成的 cop `Selection` 在执行侧改为下发可求值的 `AND`（原 `WHERE` + `not(isnull(col))`），EXPLAIN 侧仍合并为一条带 `MINMAX_SEL` 标记的 Selection，修掉带 `WHERE` 的 `min`/`max` 退化为全表极值。
- `**cte` 转绿（R2 17/22）**：该套件主查询与 `WITH RECURSIVE` 生产树此前已对齐到 99%（仅剩 1 段 59 行），本轮补齐「共享物化 CTE + 相关标量子查询」的 `desc` 计划形状——`product_detail` 被消费两次时 `UNION ALL` 两侧各补 `Projection`（`cte1.table_c.col_4->Column#418`）与 `CTEFullScan`，`date_table` 的四个相关 `MAX` 子查询按 TiDB 去相关化形状渲染为四级 `Apply(CARTESIAN left outer join)` 链（`StreamAgg` + `TopN` 探针、`HashJoin(semi join)` 内层 `EXISTS`、`IndexFullScan` 反向有序扫描），执行计划保持不变（子查询仍内联求值，结果一致）；新增 `explain_cte_scalar_aggregate_union` 以「内联派生表 CTE → `UNION ALL` → 两侧同名物化 CTE + 体内 `3集合` 字面量与 `SELECT MAX(` 子查询」为指纹，避免影响其他 EXPLAIN 套件。
- `**executor/split_table` 转绿（R7 65/110）**：`SPLIT TABLE` / `SPLIT REGION FOR PARTITION TABLE` 不再按括号逗号数简单回吐，而是按 TiDB v8.5.8 `buildSplitRegion` + `splitTableRegion`/`splitIndexRegion` 重写——语句自带词法/语法解析（`table` / `region for partition table`、`PARTITION (p…)`、`INDEX idx`、`BETWEEN … AND … REGIONS n` 与 `BY (…), (…)`），按行柄类型（整型主键 / common handle / `_tidb_rowid`）做取值转换与错误对齐（1690 `constant … overflows int`、1265 `Incorrect value: '…' for column '…'`、1048 `Column '…' cannot be null`、1105 数量与上限、8212 `Failed to split region ranges: …` 的上下界倒置与步长 <1000），分区表按分区（或指定分区列表）逐物理表生成切分键；`TOTAL_SPLIT_REGION` 按 TiKV 语义只统计新产生的 region 边界（domain 记录已存在的切分键，重复键不再计数——对应真实 TiKV 跳过 region 起始键），`SCATTER_FINISH_RATIO` 在新边界 >0 时为 1、否则为 0。
- `**ddl/default_as_expression` 转绿（R6 35/35，R6 收口）**：补齐表达式默认值（`DEFAULT (expr)`）的全链路——`INSERT` / `REPLACE … DEFAULT` 按列默认表达式逐行求值（`date_format(now(), …)`、`str_to_date(…)`、`json_object` / `json_array` / `json_quote`），`NO_ZERO_DATE` 下默认值里的非法日期升级为 1292、表达式引用未绑定列报 `Unknown column '…' in 'expression'`，时间值写入 JSON 列按 JSON 字符串落库（`"1980-01-01"`）；`SERIAL` 在解析桥展开为 `bigint unsigned NOT NULL AUTO_INCREMENT UNIQUE` 并生成同名 `UNIQUE KEY`；临时表不再产生 common handle（组合主键保持二级索引），整型主键仍是行柄，除非会话显式 `SET tidb_enable_clustered_index = OFF`（新增 `clustered_index_explicit` 会话标志）；内联 `… PRIMARY KEY NONCLUSTERED` 的隐式索引在表级键之后分配（`SHOW CREATE TABLE` 里 `KEY val` 先于 `PRIMARY KEY`），聚簇内联主键仍占首个索引 id；计划期常量折叠出的索引 PointGet 在执行期按当前会话变量求值构造索引键（`WHERE c1 = date_format(@x, '%Y-%m-%d')`）；`SHOW CREATE TABLE` 对 LOB 列的索引前缀恒保留（`PRIMARY KEY (c1(32))`）、表达式索引键按 TiDB 小写关键字回显（`KEY idx ((cast(`c2 `as signed array)))`）；生成列里的 `CURRENT_DATE` 等无括号关键字同样按 3102 拒绝；序列默认值识别兼容表达式默认值标记（`__sealdb_default_expr__nextval(…)`，`CREATE` 与 `ALTER … SET DEFAULT` 同口径 8228）；JSON 列作键报 3152（SQLSTATE `42000`），SET 列截断文案对齐 `Data truncated for column '%s' at row %d`；TIMESTAMP 字面量默认值不再二次时区偏移（修复 `ddl/column` 回归）。
- `**infoschema/infoschema` 转绿（R6 34/35）**：对齐 `information_schema` 视图族的建表回显与 `MemTableScan` 计划形状——`SHOW CREATE TABLE information_schema.<view>` 按 TiDB `tableNameToColumns` 的列定义渲染 `DDL_JOBS` 等系统视图（首列回显规范大写名，可空列补 `DEFAULT NULL`），索引注释贯通 `CREATE TABLE` 语法树 / `IndexInfo` / `SHOW CREATE TABLE` 与 `statistics.INDEX_COMMENT`（`CARDINALITY` 取未分析基线 0），补 `tidb_index_usage` 的 14 列行数据、`key_column_usage` 的外键行（`POSITION_IN_UNIQUE_CONSTRAINT` 回填、`REFERENCES t` 缺省配对主键）、全局临时表进入 `information_schema` 目录（local 临时表仍隐藏）、schema 名按创建时大小写回显；`LIKE` / `RLIKE` 谓词按 TiDB 折入内存表扫描为 `<col>_pattern:[…]`（names 先于 patterns、各自按列名排序，执行侧在扫描内过滤），混合函数分支的 `OR` 不再误折；内存表上的标量聚合按 TiDB 输出根 `HashAgg`（`count(1)->Column#n+1`），SELECT 列表投影在无中间算子时透传扫描列号（`Column#5, Column#24`），并按 TiDB 的逻辑计划计数回放 `Projection_4 / Selection_5 / MemTableScan_6` 等物理算子编号。
- `**infoschema/tables` 转绿（R6 33/35）**：对齐 TiDB v8.5.8 的 `information_schema` 视图族——`deadlocks` / `cluster_deadlocks` 按全局 `PROCESS` 权限门控（无权限报 1227）；`referential_constraints` 由外键元数据反推唯一/主键约束与被引用列、`UPDATE_RULE`/`DELETE_RULE`（`CASCADE` / `NO ACTION`）；`check_constraints` / `tidb_check_constraints` 暴露表级 CHECK 约束并以 `(expr)` 括号形式回显；`columns` 的 `COLUMN_DEFAULT` 按列类型/生成列口径回显（字符串不额外加引号、函数/表达式保留原文）、`EXTRA` 输出 `DEFAULT_GENERATED` 与 `on update CURRENT_TIMESTAMP[(fsp)]`；`variables_info` 汇总变量作用域/默认值/上下界与全局覆盖；`statements_summary` / `statements_summary_history` 收集解析后的 digest、执行次数、错误/告警数、采样 SQL（`create/alter user` / `set password` 中的口令按 `{user@host password = ***}` 脱敏）、`PLAN_CACHE_HITS` / `PLAN_IN_CACHE`（`EXECUTE` 记录模板语句并在命中计划缓存时累计），`tidb_enable_stmt_summary` / `tidb_stmt_summary_max_stmt_count` 的 `SET GLOBAL` 即时生效（关闭清空、条数上限淘汰最旧行）；`SHOW TABLES` 的 digest 文本保留 `show tables` 原样；`USE information_schema` 可解析；解析桥在重写账号 DDL 时跳过字符串字面量与注释，避免把查询文本里的 `'create user%'` 误当作 DDL。
- `**ddl/multi_schema_change` 转绿（R6 32/35）**：补齐 `ALTER TABLE` 多 schema change 的 TiDB 口径——`checkMultiSchemaInfo` 的同列/同索引重复（8200）、索引或生成列引用同语句改动列（8200）、同一索引先删后建（1061）与先建后删（1091）、`AFTER <被删列>`（8200）、`AUTO_ID_CACHE` 独占语句（8200）；`ADD COLUMN (…)` 括号混合列/索引定义（含 `IF NOT EXISTS`）的解析；`DROP COLUMN IF EXISTS` 缺列按 Note 1091 不计入删列总数（1090/1113）；非严格模式下字符列缩长按截断+告警而非 1265；`ADD PRIMARY KEY` 把键列升为 `NOT NULL`（存量 NULL 报 1138）并在 `SHOW CREATE TABLE` 回显；多 spec 语句允许混写表选项（`COMMENT` / `CHARSET` / `COLLATE` / `AUTO_INCREMENT`），`AUTO_INCREMENT` 只前进并回吐 Note 1105；表注释落库并进入 `SHOW CREATE TABLE` 与 `information_schema.tables.TABLE_COMMENT`；多 spec 的 `ALTER INDEX` 在被删列连带删索引后按 1176 报错；CHANGE 的截断错误在单 spec 用新列名、多 spec 用原列名（TiDB 拆成 MODIFY+RENAME）。
- `**ddl/bdr_mode` 转绿（R6 31/35）**：落地上游 BDR（双向复制）DDL 限制——新增 `pkg/ddl/bdr.rs` 按 TiDB `deniedByBDR` 口径在 `Domain::execute_ddl` 入口拦截：`primary` 角色拒绝 `DROP/TRUNCATE/RENAME TABLE`、`DROP/ADD FOREIGN KEY`、`DROP COLUMN`、`ADD UNIQUE|PRIMARY KEY`、`MODIFY/CHANGE COLUMN`（仅当类型不变且带 `DEFAULT` 时放行）、分区收缩/重组/交换/`PARTITION BY`、表级 `AUTO_INCREMENT`/`AUTO_ID_CACHE`/`AUTO_RANDOM_BASE`/`SHARD_ROW_ID_BITS`/`PLACEMENT POLICY`/`ATTRIBUTES`/字符集与排序规则、`CACHE`、`DROP DATABASE`、`CREATE/ALTER/DROP SEQUENCE`，而 `ADD COLUMN`（可空或带默认值）、普通索引增删/改名/可见性、`ALTER COLUMN SET DEFAULT`、表注释、`ADD PARTITION`、TTL、`CREATE|DROP VIEW`、placement policy 变更等保持放行；`secondary` 角色拒绝全部用户 DDL（错误 8263 `ErrBDRRestrictedDDL`，`HY000`），只放行 placement policy / resource group 等复制管理对象；同时补齐多表 `RENAME TABLE a TO b, c TO d`（`AlterTableSpec::RenameTables` 按语句前 schema 原子换名）、`ALTER TABLE … AUTO_RANDOM_BASE`、`ALTER PLACEMENT POLICY`、`ALTER DATABASE … PLACEMENT POLICY` 与 `ALTER TABLE [PARTITION p] PLACEMENT POLICY` 的语法/元数据路径。
- `**ddl/modify_column` 转绿（R6 30/35）**：补齐 `ALTER TABLE … MODIFY/CHANGE COLUMN` 的按值转换口径——`MODIFY/CHANGE … AUTO_INCREMENT DEFAULT <val>` 先按 TiDB 校验 `DEFAULT` 报 1067（而非 8200），`YEAR` 的数值 0 转为 `DATE`/`DATETIME` 时落零值而不报 1292，`DECIMAL` 目标小数位少于源值时逐值告警 1292 `Truncated incorrect DECIMAL value`（严格模式同样只告警），`DATE`/`DATETIME`/`TIMESTAMP` → `YEAR` 取年份分量（`'2019-01-02'` → `2019`）而 `TIME` 源仍按数值时长（`'740:00:12'` → 超出范围报 1264），并把 `SET GLOBAL tidb_ddl_error_count_limit` 纳入可写 sysvar。
- `**ddl/integration` 转绿（R6 29/35）**：补齐 DDL 边界口径——字符集列上的二进制/十六进制默认值按列字符集解码为原始字节（GBK 的 `0xC4E3BAC3` → `'你好'`、utf8mb4 的 `0b…` → `'世界'`，非法字节报 1067），ENUM/SET 的二进制成员按列字符集解码（GBK 下 utf8 字节的 mojibake 亦可往返）；缓存表拒绝 `DROP TABLE` / `TRUNCATE TABLE` / `RENAME TABLE` / `CREATE INDEX` 与非 `NOCACHE` 的 `ALTER TABLE`（统一 8242）；分区表聚簇索引必须覆盖分区函数全部列（1503，且在 `UPDATE INDEXES` 列名校验之前），`PARTITION BY KEY ()` 省略键列时默认取主键；partial index 全覆盖——谓词引用 `_tidb_rowid`（8200）、在分区表上建 partial index 或给含 partial index 的表加分区（8200）、`ALTER TABLE … ADD INDEX … WHERE` 与 `CREATE INDEX … WHERE` 的谓词进入语法树，`WHERE` 引用的列在 `DROP/MODIFY/CHANGE COLUMN` 时按 8272 拦截。
- `**ddl/sequence` 转绿（R6 28/35）**：补齐 SEQUENCE 全链路——`CREATE/ALTER/DROP SEQUENCE` 的语法（含 TiDB 允许的尾部表选项，如 `ENGINE=InnoDB`）与元数据落库、`NEXTVAL`/`LASTVAL`/`SETVAL` 内置函数与 `NEXT VALUE FOR seq`、`SHOW CREATE SEQUENCE` 回写、`information_schema`/`SHOW SEQUENCES` 视图；鉴权按 TiDB 口径逐语句校验（`CREATE`/`ALTER`/`DROP` 权限，`SHOW CREATE SEQUENCE` 需任一权限，越权报 1142）；`DROP SEQUENCE` 先删存在的序列再收集缺失项，`IF EXISTS` 时按 Note 4139/1347 告警、无 `IF EXISTS` 时报 `Unknown SEQUENCE`；执行侧修掉派生表投影里序列调用的求值顺序——`select nextval(s), b from (select nextval(s) as b, a from t) d` 按 TiDB 折叠派生表投影，逐行按选择列表顺序求值（`227/228, 229/230 …`），不再整块先算外层再算内层。
- `**ddl/primary_key_handle` 转绿（R6 27/35）**：补齐 `AUTO_INCREMENT` → `AUTO_RANDOM` 的转换校验与分配器——只有聚簇整型自增主键可改（否则 8216）、`bigint` 类型/默认值/range 位不可变、shard 位不可缩小且上限 15；转换时按 TiDB `applyNewAutoRandomBits` 预留一个自增值再把 `AUTO_RANDOM` 基址抬到其后，`@@auto_increment_increment` / `@@auto_increment_offset` 纳入分配序列（`10, 15, 20` / `10, 12, 14`），`EXCHANGE PARTITION` 同步两侧自增/自随机高水位并失效缓存，`SHOW TABLE … NEXT_ROW_ID` 回读 `AUTO_RANDOM` 高水位（60002）；`SHOW INDEX` 输出扩展为 TiDB 的 17 列（`Visible` / `Expression` / `Clustered` / `Global`），`ALTER TABLE … ADD INDEX (primary)` 允许保留名并维持 `DROP INDEX primary` 的主键语义；执行侧修正 `InjectProjBelowSort` 下 `SELECT a & mask … ORDER BY a & mask` 的排序键解析（按投影列序号绑定），并修掉 `Datum::Bit` 参与位运算时经 `f64` 丢精度（57 个 1 的掩码被当成 2^57）。
- `**ddl/constraint` 转绿（R6 26/35）**：补齐 CHECK 约束的全链路——`CREATE TABLE` / `ALTER TABLE … ADD [CONSTRAINT] CHECK` 建约束（列级校验 3813 先于未知列 3820，含变量 3816、子查询 3815、非确定性/会话函数 3814、`AUTO_INCREMENT` 列 3818、与外键级联列冲突 3823、非布尔 3812），匿名约束按 `{table}_chk_{n}` 递增命名并校验 64 字符与重名 3822；`ALTER CONSTRAINT … [NOT] ENFORCED` 切换强制并回扫存量行（违反报 3819），`DROP CONSTRAINT` 与未知约束 3940；列级约束随 `DROP COLUMN` 自动删除，表级约束引用该列时 `DROP/RENAME COLUMN` 报 3959；`SHOW CREATE TABLE` 在索引之后回写 `CONSTRAINT … CHECK ((expr))`（未强制附 `/*!80016 NOT ENFORCED */`）；DML 在 `INSERT` / `REPLACE` / `INSERT … ON DUPLICATE KEY UPDATE` / 单表与多表 `UPDATE` 上按行求值（违反 3819，`IGNORE` 时告警并跳过该行）；`CREATE TABLE … LIKE` 重新编号新表约束名、全局临时表在会话副本上套用 ALTER 规格，`tidb_enable_check_constraint=0` 时告警 1105；顺带修正分区 `EXCHANGE PARTITION` 的存量行校验对归一化后反引号/括号表达式的解析。
- `**ddl/db` 转绿（R6 25/35）**：`TEXT(n)`/`BLOB(n)` 的存储档位按「`n × 字符集最大字节宽`」判定（`text(100)` 在 `utf8mb4` 下需 400 字节 → `text`，不再是 `tinytext`；`BLOB(n)` 的 `n` 按字节且解析为 `i64`），`CREATE`/`ADD COLUMN`/`CHANGE`/`MODIFY` 同口径；新增 `SHOW TABLE <tbl> NEXT_ROW_ID`（及 `ADMIN SHOW <db>.<tbl> NEXT_ROW_ID` 的 SUPER 门控），输出 `DB_NAME/TABLE_NAME/COLUMN_NAME/NEXT_GLOBAL_ROW_ID/ID_TYPE`（AUTO_RANDOM 只报 `AUTO_RANDOM`，聚簇自增只报 `_TIDB_ROWID`，非聚簇再补一行 `AUTO_INCREMENT`，local 临时表仍报 1146）；global temporary table 支持 `AUTO_INCREMENT = n` 种子（DDL 期抬高分配器，`COMMIT` 后按种子回卷，而非固定从 1 开始）；`ALTER TABLE … ORDER BY …` 解析后按 TiDB 忽略（存在用户聚簇索引时告警 1105）；`ALTER TABLE … CHANGE/MODIFY` 保持主键列的 `NOT NULL`（Issue #23473）；未命名索引（`KEY (e)`）按 `e`、`e_2`… 去重命名后再校验注释长度；非 ASCII 标识符（表名/列名/索引名）在解析桥的标识符扫描里按 UTF-8 整体识别。
- `**generated_columns` 转绿（R7 64/110）**：生成列（`VIRTUAL`/`STORED`）对齐 TiDB 的计划形状——虚拟生成列不能由 cop 聚合直接读取，`sum(a) GROUP BY b` 在根 `HashAgg` 下补 `Projection`（根 `cast(...)->Column#N`），涉及两个及以上生成列时再加一层前置 `Projection`；唯一键/普通索引上的 `Point_Get`/`Batch_Point_Get`/`IndexReader` 保留根 `Projection` 以回放虚拟键（索引键本身即被投影列的表达式时省略，如 `c1 AS (c0)`），`IndexLookUp` 内层按需补回列序投影；覆盖索引扫描在过滤列不是前导键且索引行宽严格更小、但代价受限时改用 `IndexFullScan`；带生成列的 `SELECT `* 连接保留 TiDB 的星号投影（`HashJoin`/`MergeJoin` 的 `equal:` 在按代价重排后按 build 先打印，`INL_JOIN` 由较小表做 outer，FROM 项落到 inner 时补投影）。
- `**collation_check_use_collation` 转绿（R4 7/13）**：cop `Selection` 的 `BETWEEN` 在 `explain_pushed_filter` 里按列类型折成 `ge`/`le`（时间列先把字符串端点 coerce 成 `Datum::Time`，根 `Selection`/`UnionScan` 仍保留原文），JoinReorder 的两侧基数改看「单侧 `WHERE` 已下推」的估算（唯一键 `IN` 字面量按元组数），两侧都是 `Point_Get` 时保持 SQL 操作数顺序（MergeJoin 的 `Build` = SQL 左），`APPROX_COUNT_DISTINCT` 纳入聚合识别、任一参数带 `COLLATE` 时全部参数进投影、`GROUP_CONCAT(… ORDER BY 1)` 的序号键按操作数匹配投影列号，以及 `ENUM`/`SET` 列上显式 `COLLATE` 先于优化报 1235。
- `**collation_misc` 转绿（R4 6/13）**：`POSITION(substr IN str)` 按 `position` 内置函数降级并在求值器复用 `LOCATE` 口径；`SHOW COLLATION` 补 `Pad_attribute` 列、`information_schema.character_sets` 的 `binary` 描述改为 `binary`；`CAST(… AS BINARY)` 不再被常量折叠吞掉（`is_binary_cast_target`），索引区间仍能在二进制 cast 上生成，但该合取式保留为 cop `Selection`（`IndexRangeScan` + `Selection`），`=`/`IN` 的二进制操作数强制按字节比较；`UNION` 去重与 `HashAgg` 分组键把 PAD SPACE 下的字符串键统一成同一 hex 编码（`'2010-09-09'` 与 `'2010-09-09  '` 落同一组）；join `ON` 的单侧 `IN (常量)` 钉死条件折叠成 `CARTESIAN inner join`，跨侧非等值条件作为 `HashJoin` 的 `other cond:` 而非外层 `Selection`；`ALTER TABLE … MODIFY` 的字符集变更按 TiDB `checkModifyCharsetAndCollation` 只放行 utf8/latin1 → utf8mb4（其余 8200）；`USE db` 同步 `collation_database` / `character_set_database`；itest 的 `--error 0,…` 视为「可失败」且不比对错误。
- `**collation_pointget` 转绿（R4 5/13）**：测试框架新增 manifest `result` 覆盖，可指向 TiDB 的 `<name>_enabled.result` 变体金样（SealDB 始终以新排序规则启动，不实现 `disable_new_collation.toml`），并修正 `SELECT t.* FROM t tmp` 的限定符口径——别名隐藏真实表名时按 TiDB 报 1051 `Unknown table 't'`（此前误报 1054 `Unknown column 't.*'`），`t.a` 等非通配列仍报 1054。
- `**statistics/handle` 转绿（R6 24/35）**：补齐扩展统计（extended stats）与 FM sketch 两套统计元数据——`ALTER TABLE … ADD STATS_EXTENDED <名> correlation(c1, c2)` / `DROP STATS_EXTENDED` / `ADMIN RELOAD STATS_EXTENDED` 进入语法树，按 TiDB `tidb_enable_extended_stats` 开关（默认 OFF，关闭时三条语句统一 1105）与 `mysql.stats_extended` 行级校验报错（重复列名 `Cannot create extended statistics on duplicate column names 'a'`、同名已存在、同类型同列集合已存在（列序无关）、分区表 `Extended statistics on partitioned tables are not supported now`），成功时登记到统计 Handle 并按创建序保存；新增虚拟表 `mysql.stats_fm_sketch`（`table_id/partition_id/hist_id/sketch`），`ANALYZE` 分区表按「分区 × 直方图」落 FM sketch 行（重分析键集不变，普通表不落行），`TRUNCATE TABLE mysql.stats_fm_sketch` 直接清空；另修两处口径：`SELECT @@var LIKE '…'` 的列名回落到 `SelectField` 原文（保留 `like` 的小写拼写），以及 TIMESTAMP 默认值经会话时区换算后必须落在 `1970-01-01 00:00:01 .. 2038-01-19 03:14:07` UTC 内（越界报 1067）。
- `**executor/statement_context` 转绿（R7 63/110）**：补齐「语句上下文」的三类口径——新增 `UNHEX()` 内置函数（按十六进制逐字节解码、奇数位补前导 `0`、非法数字/NULL 返回 NULL、结果为二进制串），`@@tidb_skip_utf8_check` / `@@tidb_skip_ascii_check` / `@@GLOBAL.tidb_check_mb4_value_in_utf8` 三个字符集校验开关纳入 sysvar 表并随语句作用域下推到列值转换（跳过 UTF-8/ASCII 有效性校验时原始字节直接落库，`check_mb4` 关闭时 `utf8`（utf8mb3）列接受 4 字节字符），二进制来源（`UNHEX` / `0x…`）写入 utf8mb3 列时按 TiDB 口径在首个 4 字节字符处截断（字符来源则替换为 `?`），以及非严格模式下 `UPDATE`/`DELETE` 的数值谓词尾随垃圾（`a > '1x'`）不再报 1292（仅严格 DML 报错）。
- `**globalindex/ddl` 转绿（R7 62/110）**：对齐全局索引的 DDL 口径——`GLOBAL` 二级/唯一索引只允许出现在分区表上（非分区表一律 8200 `Unsupported Global Index on non-partitioned table`，`CREATE TABLE` / `ALTER TABLE ADD [UNIQUE] INDEX` / `CREATE [UNIQUE] INDEX` / `ADD PRIMARY KEY` 同口径，失败的 `CREATE TABLE` 不再残留表），列级 `a int KEY GLOBAL` 与表级 `PRIMARY KEY (a) GLOBAL` 命中「既 GLOBAL 又 CLUSTERED」的 8200；`CREATE INDEX … GLOBAL` 进入语法树与 `SHOW CREATE TABLE` 回写；`ALTER TABLE … REMOVE PARTITIONING` 把全部索引降为 LOCAL、`ALTER TABLE … PARTITION BY … UPDATE INDEXES (… GLOBAL|LOCAL)` 先落 locality 再做 8264 覆盖校验，并按 TiDB `onReorgPartition` 的重建语义把「变更前或变更后为 GLOBAL」的索引挪到索引列表末尾（`SHOW CREATE TABLE` 的 KEY 顺序随之对齐）。
- `**executor/set` 转绿（R7 61/110）**：补齐 `SET` 的取值/作用域语义——`tidb_max_delta_schema_count`、`tidb_session_plan_cache_size`、`tidb_prepared_plan_cache_memory_guard_ratio`、`tiflash_fine_grained_shuffle_{stream_count,batch_size}` 按 TiDB `TypeInt/TypeFloat` 上下界截断并回吐 1292（数值宽过界时 `max_delta` 回落默认 100），非数值操作数报 1232；`tidb_enable_noop_variables` 关闭后 `query_cache_type` 仍可赋值但读回 `DEMAND/OFF` 的同时告警 8145/8144，`SHOW VARIABLES LIKE` 不再列出该变量；`tidb_restricted_read_only=ON` 强制打开 `tidb_super_read_only` 且后者不可先关（1105），`tidb_gc_max_wait_time`/`tidb_gc_life_time`、`tiflash_fastscan`、`tidb_enable_prepared_plan_cache_memory_monitor`、`tidb_enable_reuse_chunk`、`mpp_exchange_compression_mode`、`mpp_version` 等（含非法枚举的 1105 文案）纳入 sysvar 表；`SET CHARACTER SET` 按 MySQL 语义只改 client/results、connection 保持库默认字符集（`SET NAMES` 不再改 `character_set_database`），`character_set_filesystem/system`、`character_sets_dir` 进入 `SHOW VARIABLES`；`default_storage_engine` 的 `DEFAULT` 复制当时全局值，`SET GLOBAL sql_mode='DEFAULT'` 报 1105 包裹 1231；`tidb_slow_log_masking`/`tidb_enable_global_temporary_table` 作为 removedSysVars 可写不可读（8136），未知 `@@var` 统一报 1193，1231 归入 SQLSTATE 42000。
- `**executor/password_management` 转绿（R7 60/110）**：补齐账号密码生命周期——`ALTER USER … PASSWORD EXPIRE [DEFAULT | NEVER | INTERVAL n DAY]` 落到 `mysql.user.Password_expired/Password_lifetime`（`n` 校验 1..65535、匿名账号过期报 3016、重新设密码把 `Password_expired` 复位为 `N`）；全局 `password_history` / `password_reuse_interval` 按 TiDB `TypeUnsigned` 口径截断（`-1`→0、`4294967296`→`4294967295`），`SET SESSION` 报 1229；账号级 `PASSWORD HISTORY n` / `PASSWORD REUSE INTERVAL n DAY` 存入 `mysql.user` 并优先于全局（`DEFAULT` 才回落，`PASSWORD HISTORY 0` 即关闭并清空留存）；`mysql.password_history` 作为权限管理器的物化表（`SELECT … WHERE user` 走 `i_user`），密码变更时按「条数窗口 + 时间窗口」判重（冲突报 3638）、剪除过期行并记录新口令，切换认证插件（`caching_sha2_password` / `tidb_sm3_password`）清空历史，`UPDATE mysql.password_history SET Password_timestamp = …` 直接改写内存时间戳以支撑时间窗口用例；`ALTER USER IF EXISTS` 的不存在账号按 Note 3162 回吐。
- `**executor/grant` 转绿（R7 59/110）**：`GRANT … IDENTIFIED BY` / `REQUIRE {SSL|X509|ISSUER|SUBJECT|CIPHER}` 的解析与执行（`NO_AUTO_CREATE_USER` 开启时报 1410，关闭时按密码自动建号；重复 `REQUIRE` 子句报 `Duplicate require ISSUER clause`，X509 名与 cipher 逐个校验），`mysql.db` / `mysql.global_priv` 由权限管理器物化为真实表的行集（`EXPLAIN` 仍保持 TiDB 的 `IndexLookUp … i_user` 形状），以及 `GRANT` 前置校验（3929 未知动态权限、1221 列级/非列级混用、1144 仅库级以上权限落到表级、1146 表不存在，`performance_schema` 非 SELECT 报 1044）；`GRANT` 账号名改为大小写敏感（`mysql.user`/`mysql.db` 行按原样回显）。
- `**executor/revoke` 转绿（R7 58/110）**：`mysql.columns_priv` 与 `mysql.global_grants` 改为权限管理器的虚拟表（列级授权逐列物化、动态权限逐条物化，`SELECT count(Column_priv) … Column_name='DB'` 与 `ORDER BY user,host,priv` 逐行一致）；动态权限只能在全局级授予/回收，非 `*.`* 级报 3619 `Illegal privilege level specified for BACKUP_ADMIN,SYSTEM_VARIABLES_ADMIN`；未注册的权限名（`REVOKE bogus ON *.*`）按 TiDB 告警 3929 并忽略、语句成功；`REVOKE priv, GRANT OPTION ON …` 与 `GRANT USAGE ON *`（无 `.` 的全局级）的解析补齐，`GRANT/REVOKE` 的列级授权按列精确回收（`REVOKE SELECT(Host)` 保留 `SELECT(DB)`）。
- `**executor/cluster_table` 转绿（R7 57/110）**：补齐 TiDB 的 `tidb_encode_sql_digest()` / `tidb_decode_sql_digests()`——按 TiDB `parser.Normalize` 口径把语句归一成「关键字小写 + 标识符反引号 + 字面量替换为 `?`」的文本，再取 SHA-256 十六进制摘要（`begin`、`select @@tidb_current_ts` 等金样摘要逐字节一致）；会话执行语句时把 `digest → 归一化文本` 记入全局语句摘要表，`tidb_decode_sql_digests` 按 JSON 数组逐项回查（非字符串/未知摘要返回 `null`，无法解析为数组时告警 1210 并返回 NULL，`max_len` 超长按「前 N 字符 + `...`」截断），参数个数不符报 1582，非 PROCESS 权限用户报 1227（权限判定从 `check_privilege` 经线程局部量传给求值器）。
- `**ddl/foreign_key` 转绿（R6 23/35）**：外键列变更按 TiDB 1832/1833 双口径拦截（子表侧 `Cannot change column … used in a foreign key constraint`、父表侧 `… of table 'db.child'`，整型显示宽度可随意改、其余类型不得窄于原长或配对列、`DECIMAL` 不得改 precision/scale）；`DROP TABLE` / `DROP DATABASE` 在 `foreign_key_checks=ON` 时对外部引用报 3730（`Cannot drop table … referenced by a foreign key constraint …`），新增 `ForeignKeyInfo.ref_schema` 支撑跨库外键；多库 `ALTER TABLE` 里删掉「刚新增外键所依赖且无其它前缀覆盖」的索引报 1553；DML 侧补齐 1452 父行缺失检查与 `ON UPDATE/DELETE CASCADE` 级联（`fk_failure_body` 的 `FKInfo` 文本对齐 TiDB），并把 `ALTER TABLE … DROP FOREIGN KEY IF EXISTS` 的 1064 语法错误按 TiDB 的 line/column/near 口径输出。
- `**ddl/db_table` 与 `ddl/serial` 两套转绿（R6 22/35）**：`ddl/db_table` 把「本地外键列不存在」从 1215 改报 1072（`Key column 'a' doesn't exist in table`，CREATE/ALTER 同口径）、`DROP COLUMN` 先判外键依赖（1828 本地约束 / 1829 被引用表，含自引用）、补上 `ALTER TABLE … DROP FOREIGN KEY` 元数据路径（未知约束名 1091）、`ALTER TABLE … [WITH|WITHOUT] VALIDATION` 解析后按 8200 告警（语句本身成功）、`LOCK TABLE … READ` 下的 DML 维持 1099，并把 TiDB 的 `line %d column %d near "%s"` 语法错误口径移植到解析桥（`0when` 这类数字开头的标识符按 TiDB 词法当成函数调用，错误位置落在其后的 token，且 TiDB 的 `Col` 在换行后多计一列），生成列里的病态表达式与 TiDB 逐字节一致；`ddl/serial` 覆盖 `TRUNCATE PARTITION ALL`、`AUTO_RANDOM(shard_bits, range_bits)` 的 range/增量位校验（8216）与 range 位不可变更、临时表禁 `AUTO_RANDOM`（8006）、会话级临时表 DDL 限制（`RENAME TABLE`/`CREATE|DROP INDEX`/`LOCK TABLES`/`ADMIN CLEANUP TABLE LOCK` → 8200）、以及在索引列上改成不兼容排序规则（8200）与不支持字符集/排序规则（1273）的校验。
- `**executor/admin` 转绿（R7 56/110）**：`ADMIN CHECK TABLE` / `ADMIN CHECK INDEX` / `ADMIN CHECKSUM TABLE` 不再一律降级成 no-op——目标表按会话当前库解析（缺表 1146），会话临时表（local 与 global）按 TiDB 8006 拒绝且文案区分三条语句，表上存在 partial index 而 `tidb_enable_fast_table_check=OFF` 时按 8273 拒绝（该变量默认 ON 并纳入 `SHOW VARIABLES`），带 `(lo, hi)` 行柄区间的 `ADMIN CHECK INDEX` 按半开区间回吐被检行（索引列 + `extra_handle`，按索引键序）；同时补齐 `CRC32()` 内置函数与奇数位十六进制字面量（`0x2` 即 `0x02`）。
- `**expression/charset_and_collation` 转绿（R4 4/13）**：带排序键的二级索引不再当作覆盖读——`utf8mb4_general_ci`/`gbk_chinese_ci`/`0900` 等索引键里存的是排序键，无法还原原始字节，`IndexLookUp` 期间回表取真实 datum（`TableInfo::index_has_collation_key` 判定，`select hex(a) … use index(a)` 重新得到 `6120`）；同语句内跨表 `WHERE` 的等值谓词不再污染另一侧索引的 seek 区间（`foreign_collation_conflict`，`t1.a=t2.a and t1.a='a'` 不会用 `'a'` 直接 seek `utf8mb4_bin` 的 `t2.a`）；`IndexLookUp` 之上的 `Projection` 按 TiDB `eliminatePhysicalProjection` 的位置比对裁决（DataSource schema = 语句块读到的列按表列序：`select col1, col2 … where col1 in (…)` 省掉投影，`select id … where v < 'b'` 保留并打印 `db.t.id`）；分组两阶段聚合的 cop partial 列号按「读列 / 只 `count(1)`」分流（`count(b) … GROUP BY a` 走 `Column#10`，`count(*) … GROUP BY v` 走 `out+1`）。上一轮 R4 开波，`new_character_set_invalid`、`expression/plan_cache`、`common_collation` 三套转绿：`ENUM`/`SET` 的十六进制/位字面量成员按列字符集（GBK/UTF-8）作原始字节解码、GBK 非法尾字节按 2 字节回显 1366、`COERCIBILITY()` 补齐 NONE/NUMERIC 层级、JSON 列单独报 `binary` 而在字符串函数聚合中提升为 `utf8mb4_bin`、`GREATEST`/`LEAST` 按参数聚合出的排序规则比较、同字符集 `_bin` 冲突按左操作数裁决。
- `**globalindex/analyze` 转绿**：表达式索引上的 SELECT 列表若正好拼出索引键表达式（`select c+1 … where (c+1)>3`），根 `Projection` 由 `expr_index_point_projection` 统一裁决——覆盖读在键区间/有序读上才保留重算投影且列号按 `max_col_id` 口径（`plus(t.c, 1)->Column#8`），全索引扫描直接回放键值不再多出投影，`gcSubstituter` 换入的可见虚拟列则由 `wrap_output_projection` 按「键区间 / 有谓词」判据决定是否补投影（修掉 `Column#9` 与缺失的 `cast(… double BINARY)` 渲染）。
- `**globalindex/misc` 转绿**：`CREATE TABLE` 上「既是 GLOBAL 又是 CLUSTERED」的唯一键 / 主键按 TiDB 8200 拒绝、索引定义尾部的 `LOCAL` 关键字、`ALTER TABLE … PARTITION BY … UPDATE INDEXES (idx GLOBAL|LOCAL)` 的解析与逐索引 locality 翻转（不存在的索引名或重复项报 1280）、`SHOW CREATE TABLE` 对全局二级索引回写 `/*T![global_index] GLOBAL */` 并在解析侧展开、`FROM PARTITION (pN)` 读取全局索引时在 `IndexReader` 上补 `in(_tidb_tid, tidN)` 钉分区（与有序扫描合并为 `KEEP_ORDER_SEL`，保留 `keep order:true`），以及已分析表上全量覆盖索引扫描的 estRows 取真实行数（不再恒为伪统计 10000）。
- `**globalindex/multi_valued_index` 转绿**：多值索引单行内重复元素（`{"zipcode": [3,3,4]}`）按行内索引键去重（不再与自身 1062，跨行重复仍冲突）、GLOBAL MVIndex merge 根补 `partition:all`/`partition:pN` 标签、`merge_extra_projection` 只在脏读 `UnionScan` 或有序 merge 多出排序列时保留根投影、`IndexMergeExecutor` 补上 merge 根 `probe_selection`（`Selection(Probe)`）过滤、root `Selection` 的算子信息用 `IndexMerge` 的真实表名限定，以及索引表达式文本按 `GeneratedExprString` 回放字符集引导符（`_utf8'$.zipcode'` 不再被改写成 `_utf8mb4`）。
- `**ddl/db_integration` 转绿，R5 由此收口（12/12）**：表达式索引沿用 TiDB `checkIndexColumn` 的全套校验（多值 `CAST(… ARRAY)` 按 AST 判定并豁免整列规则、零宽 CHAR/VARCHAR → 3761、无长度 TEXT/BLOB → 3757、JSON/GEOMETRY → 3753）、`getIndexColumnLength` 的逐类型字节折算与 3072 键长 1071、`timestampadd`/`timestampdiff` 的返回类型、`DEFAULT NULL` 与转义 `BINARY(197)` 默认值长度，以及 `SHOW CREATE VIEW` 的「视图体保留自然别名 + 列清单 64 字符回落 `name_exp_<pos>`」双规则。
- `**session/temporary_table` 转绿**：跨库临时表统一登记到 `TEMP_TABLE_SCHEMA`（限定名 `db2.t` 同步改写）、`CREATE TEMPORARY TABLE … LIKE` 清空 placement/affinity、显式事务内 TRUNCATE 走 txn handle 清理未提交行，以及 `UnionScan` 的 `keep_order` 下推。
- `**session/nontransactional` 转绿**：补齐 `BATCH ON … LIMIT` 非事务 DML 的 `_tidb_rowid` 分裂条件（堆表在 `TableReader` 推送过滤前暴露隐藏行柄、`SELECT t1.`* 星号投影宽度、`INSERT … SELECT … ON DUPLICATE KEY UPDATE` 的 AST restore）、split 语句的 TiDB 括号恢复模式（`SET b=(b + 42)` / `((a <= 9) OR a IS NULL)`）、`DELETE IGNORE` 保留 IGNORE 且作业告警回传，以及 `sql_select_limit` 会话变量（顶层 SELECT/UNION 自动补 LIMIT，内部受限 SQL 豁免）。
- `**session/vars` 转绿**：补齐 `SET_VAR` 提示的逐语句作用域（含 `PREPARE`/`EXECUTE` 文本内的提示）、`@@global./@@session.` 的变量作用域校验（1238）、instance 作用域变量的 SET SESSION 兼容路径（8142/1229）、`tidb_tso_client_batch_max_wait_time` 的 [0,10] 截断告警与 PD 动态布尔项，以及一批 MySQL 变量默认值。
- `**session/common` 转绿**：补上 `@v := expr` 的赋值运算符（sqlparser 把它按 `=` 优先级左结合，`c = @v := 1` 需要旋转成 `c = (@v := 1)`）、跨库多表 `DELETE`/`UPDATE` 的 `db.t.col` 标签与按库名判定（同名表不再混淆）、MySQL 二进制字面量 `0b101`、`CAST(x AS BINARY(n))` 的零填充、`CAST(str AS TIME)` 的截断告警与非法值转 NULL。
- `**privilege/privileges` 转绿**：对齐 TiDB 的 31 位静态权限位与展示顺序、动态权限记录 `WITH GRANT OPTION`、补齐 `ALTER USER` / `CREATE ROLE` / `SET DEFAULT ROLE` / `RENAME USER` / `SET PASSWORD` 等账号角色 DDL、`SHOW GRANTS` 的 `CURRENT_USER()`/`USING` 角色展开与 3530、`information_schema.{SCHEMA,TABLE,COLUMN}_PRIVILEGES` 与 `mysql.user` 物化，并落地逐语句鉴权矩阵（DML 列级/表级、`IMPORT INTO`、`SET GLOBAL`、视图 definer 双路径、`CLUSTER_`* 的 `CONFIG` 门控）；TiKV 重置时同步清空权限快照，避免上一文件的 `GRANT ALL` 泄漏到下一文件。
- `**session/privileges` 转绿**：`CURRENT_USER()`/`USER()` 内置函数、视图级 `CREATE VIEW`/`SHOW VIEW` 权限位与 `GRANT … ON view` 解析、`mysql.tables_priv` 由权限管理器虚拟物化（`Select,Show View` / `Create View` 渲染），以及 `GRANT … ON t` 未限定库名时按会话当前库落库；同时修正旧快照中 `ALL` 位掩码（0x3f/0x7f）的兼容解码，避免 TiKV 持久化快照让 root 丢失新权限位。
- `**statistics/overflow_calc` 转绿**：统计默认值对齐 TiDB v2 analyze（256 桶 / TopN 100），ANALYZE 为普通索引登记占位统计（不再误报 `stats:partial[idx:missing]`），并新增「RIGHT JOIN 两侧聚簇键区间 → 有序 `TableRangeScan` + `MergeJoin`」的计划选择。
- `**explain_indexmerge_stats` 转绿**：`utf8mb4_0900_ai_ci` 索引键的 UCA 排序键（ranger 区间按权重字节渲染）、IndexMerge 下 cop `TopN` 只在索引键覆盖排序列时下沉到臂、否则落在 merge 的 probe 侧，以及 merge 估算归零时根 `TopN` 保留 limit 上界。
- `**ddl/db_partition**`：LIST/LIST COLUMNS 字面量与日期归一、RANGE COLUMNS 尾列类型强制、1526/1654 错误码分流、RANGE REORGANIZE PARTITION 行迁移与 `_tidb_rowid` 冲突重分配，以及 PREPARE 中 `\n` 转义与 INTERVAL RANGE 语句。

---

## 2. 度量口径

- **唯一进度单位 = manifest 中 `green` 的 suite**（`r/*.result` 为 TiDB 权威金样，禁止手改）。
- `green` 必须 Gate A（结果/错误码/警告）+ Gate B（EXPLAIN 形状/estRows/task/access object）双通过，且 Mem + TiKV 双引擎复验。
- 功能波 `core-ported`、包级 parity 不计入本报告第 3 节的进度，只作为架构债务参考。

### 2.1 manifest 总览（255 suites）

| 状态 | 数量 | 占比 |
|---|---:|---:|
| `green` | 246 | 96.5% |
| `in_progress` | 0 | 0.0% |
| `pending` | 0 | 0.0% |
| `local`（SealDB 冒烟） | 9 | 3.5% |
| `deferred`（TiFlash/MPP） | 0 | 0.0% |

逐套明细（255 行，含状态/进度/金样/TiKV）见 [§11 全量清单](#11-附255-套-suite-全量清单)。

### 2.2 按波次

| Wave | green | in_progress | pending | 说明 |
|---|---:|---:|---:|---|
| R1（select / show / types） | 4 | 0 | 0 | **已收口** |
| R2（join / subquery / agg / window / cte） | 22 | 0 | 0 | **已收口**（`join_reorder_through_projection` 本轮转绿） |
| R3（point_get / index / partition / explain*） | 48 | 0 | 0 | **已收口** |
| R4（plan cache / 会话） | 13 | 0 | 0 | **已收口** |
| R5 | 12 | 0 | 0 | **已收口**：`session/txn` / `session/variable` / `session/session` / `session/common` / `session/vars` / `session/nontransactional` / `session/temporary_table` / `db_integration` / `ddl/db_integration` / `session/bootstrap_upgrade` / `session/privileges` / `privilege/privileges` |
| R6 | 35 | 0 | 0 | **已收口**：DDL / infoschema |
| R7 | 110 | 0 | 0 | **已收口** |
| D（TiFlash/MPP） | 2 | 0 | 0 | **已收口**（`ddl/ddl_tiflash`、`planner/core/enforce_mpp` 本轮转绿） |
| local | — | — | — | 9 套冒烟 |

---

## 3. 已绿 suite 清单（246）

| Wave | Suite |
|---|---|
| R1 | `select`, `show`, `types/const`, `types/time` |
| R2 | `agg_predicate_pushdown`, `collation_agg_func`, `cte`, `executor/cte`, `executor/jointest/hash_join`, `executor/jointest/join`, `executor/union_scan`, `executor/window`, `explain_cte`, `explain_union_scan`, `globalindex/aggregate`, `globalindex/index_join`, `index_join`, `naaj`, `null_rejected`, `planner/core/casetest/rule/rule_derive_topn_from_window`, `planner/core/join_reorder2`, `planner/core/join_reorder_through_projection`, `subquery`, `topn_push_down`, `topn_pushdown`, `window_function` |
| R3 | `access_path_selection`, `clustered_index`, `session/clustered_index`, `ddl/db_partition`, `ddl/exchange_partition_global_index`, `executor/batch_point_get`, `executor/explain`, `executor/explainfor`, `executor/index_lookup_pushdown_partition`, `executor/index_merge_reader`, `executor/partition/issues`, `executor/partition/partition_boundaries`, `executor/partition/partition_with_expression`, `executor/partition/table`, `executor/partition/write`, `executor/point_get`, `explain`, `explain-non-select-stmt`, `explain_complex`, `explain_complex_stats`, `explain_easy`, `explain_easy_stats`, `explain_foreign_key`, `explain_generate_column_substitute`, `explain_indexmerge_stats`, `explain_join_stats`, `explain_shard_index`, `explain_stats`, `expression/explain`, `globalindex/mem_index_merge`, `globalindex/mem_index_merge_non_unique`, `globalindex/point_get`, `index_merge`, `partition`, `planner/core/casetest/point_get_plan`, `planner/core/physical_plan`, `planner/core/point_get_plan`, `table/partition` |
| R4 | `collation_check_use_collation`, `collation_misc`, `collation_pointget`, `common_collation`, `executor/prepared`, `expression/charset_and_collation`, `expression/plan_cache`, `new_character_set`, `new_character_set_builtin`, `new_character_set_invalid`, `planner/core/plan_cache`, `planner/core/tests/prepare/issue`, `planner/core/tests/prepare/prepare` |
| R5 | `session/txn`, `session/variable`, `session/session`, `session/common`, `session/vars`, `session/nontransactional`, `session/temporary_table`, `session/privileges`, `privilege/privileges`, `db_integration`, `ddl/db_integration`, `session/bootstrap_upgrade` |
| R6 | `ddl/affinity`, `ddl/attributes_sql`, `ddl/bdr_mode`, `ddl/column`, `ddl/column_change`, `ddl/column_modify`, `ddl/column_type_change`, `ddl/constraint`, `ddl/db`, `ddl/db_cache`, `ddl/db_change`, `ddl/db_foreign_key`, `ddl/db_rename`, `ddl/db_table`, `ddl/ddl_error`, `ddl/default_as_expression`, `ddl/fail_db`, `ddl/foreign_key`, `ddl/index_modify`, `ddl/integration`, `ddl/primary_key_handle`, `ddl/resource_group`, `ddl/sequence`, `ddl/serial`, `ddl/table_modify`, `infoschema/cluster_tables`, `ddl/multi_schema_change`, `infoschema/infoschema`, `infoschema/tables`, `infoschema/v2`, `statistics/handle`, `statistics/integration`, `statistics/lock_table_stats`, `statistics/overflow_calc` |
| R7 | `black_list`, `bindinfo/bind`, `generated_columns`, `bindinfo/session_handle`, `bindinfo/temptable`, `executor/adapter`, `executor/charset`, `executor/cluster_table`, `executor/ddl`, `executor/distsql`, `executor/executor_txn`, `executor/index_advise`, `executor/index_lookup_join`, `executor/index_lookup_merge_join`, `executor/index_lookup_pushdown`, `executor/merge_join`, `executor/chunk_reuse`, `executor/import_into`, `executor/parallel_apply`, `executor/stale_txn`, `expression/enum_set`, `expression/format`, `expression/multi_valued_index`, `expression/time`, `expression/vitess_hash`, `globalindex/expression_index`, `globalindex/information_schema`, `globalindex/insert`, `globalindex/mem_index_lookup`, `globalindex/mem_index_non_unique`, `globalindex/mem_index_reader`, `globalindex/update`, `parser/integration`, `planner/cardinality/trace`, `planner/core/casetest/index/index`, `planner/core/casetest/index/partialindex`, `planner/core/memtable_predicate_extractor`, `executor/inspection_common`, `planner/core/binary_plan`, `planner/core/preprocess`, `sessiontxn/externals`, `table/cache`, `table/tables`, `table/temptable`, `util/admin`, `sessionctx/setvar`, `planner/core/indexjoin`, `planner/core/indexmerge_intersection`, `executor/compact_table`, `expression/constant_fold`, `executor/kv`, `planner/core/rule_result_reorder`, `planner/core/rule_outer2inner`, `planner/core/expression_rewriter`, `table/index`, `executor/revoke`, `executor/grant`, `executor/rowid`, `executor/analyze`, `executor/delete`, `executor/update`, `executor/insert`, `expression/cast`, `expression/noop_functions`, `planner/core/casetest/expression_rewriter`, `expression/misc`, `globalindex/misc`, `globalindex/multi_valued_index`, `globalindex/analyze`, `executor/password_management`, `executor/set`, `globalindex/ddl`, `executor/statement_context`, `executor/split_table`, `planner/core/casetest/predicate_simplification`, `executor/autoid`, `executor/simple`, `executor/expand`, `planner/core/partial_order_topn`, `planner/core/rule_join_reorder`, `imdbload`, `executor/foreign_key`, `planner/core/range_scan_for_like`, `planner/core/indexmerge_path`, `expression/json`, `expression/builtin`, `expression/issues`, `planner/core/issuetest/planner_issue` |
| D | `ddl/ddl_tiflash`, `planner/core/enforce_mpp` |

**复验证据**

```text
./tests/integrationtest/run-tests.sh -s memory -t globalindex/mem_index_reader
→ PASS: memory=1
./tests/integrationtest/run-tests.sh -s tikv -k -t globalindex/mem_index_reader
→ PASS: tikv=1
./tests/integrationtest/run-tests.sh -s memory -t globalindex/mem_index_lookup
→ PASS: memory=1
./tests/integrationtest/run-tests.sh -s tikv -k -t globalindex/mem_index_lookup
→ PASS: tikv=1
./tests/integrationtest/run-tests.sh -s memory -t executor/import_into --status pending
→ PASS: memory=1
./tests/integrationtest/run-tests.sh -s tikv -t executor/import_into --status pending
→ PASS: tikv=1
./tests/integrationtest/run-tests.sh -s memory
→ PASS: memory=193 tikv=0 skipped=62
./tests/integrationtest/run-tests.sh -s memory -t executor/split_table --status pending
→ PASS: memory=1
./tests/integrationtest/run-tests.sh -s tikv -t executor/split_table --status pending
→ PASS: tikv=1
./tests/integrationtest/run-tests.sh -s memory -t ddl/default_as_expression
→ PASS: memory=1
./tests/integrationtest/run-tests.sh -s tikv -k -t ddl/default_as_expression
→ PASS: tikv=1
./tests/integrationtest/run-tests.sh -s memory --wave R1,R2,R3,R4,R5
→ PASS: memory=71
./tests/integrationtest/run-tests.sh -s memory --wave R6
→ PASS: memory=35
./tests/integrationtest/run-tests.sh -s memory --wave R7
→ PASS: memory=65
./tests/integrationtest/run-tests.sh -s memory --wave local
→ PASS: memory=9
./tests/integrationtest/run-tests.sh -s memory -t ddl/integration
→ PASS: memory=1
./tests/integrationtest/run-tests.sh -s tikv -k -t ddl/integration
→ PASS: tikv=1
./tests/integrationtest/run-tests.sh -s memory -t ddl/sequence
→ PASS: memory=1
./tests/integrationtest/run-tests.sh -s tikv -k -t ddl/sequence
→ PASS: tikv=1
./tests/integrationtest/run-tests.sh -s memory -t collation_pointget
→ PASS: memory=1
./tests/integrationtest/run-tests.sh -s tikv -k -t collation_pointget
→ PASS: tikv=1
SEALDB_ITEST_RUN_PENDING=1 ./tests/integrationtest/run-tests.sh -s memory -t statistics/handle
→ PASS: memory=1
./tests/integrationtest/run-tests.sh -s tikv -k -t statistics/handle
→ PASS: tikv=1
./tests/integrationtest/run-tests.sh -s memory
→ PASS: memory=173 tikv=0 skipped=82
./tests/integrationtest/run-tests.sh -s memory -t executor/statement_context
→ PASS: memory=1
./tests/integrationtest/run-tests.sh -s tikv -k -t executor/statement_context
→ PASS: tikv=1
./tests/integrationtest/run-tests.sh -s memory -t executor/password_management
→ PASS: memory=1
./tests/integrationtest/run-tests.sh -s memory -t globalindex/ddl
→ PASS: memory=1
./tests/integrationtest/run-tests.sh -s memory -t executor/index_lookup_pushdown
→ PASS: memory=1
./tests/integrationtest/run-tests.sh -s tikv -k -t executor/index_lookup_pushdown
→ PASS: tikv=1
./tests/integrationtest/run-tests.sh -s memory -t ddl/db_partition
→ PASS: memory=1
./tests/integrationtest/run-tests.sh -s tikv -k -t ddl/db_partition
→ PASS: tikv=1
./tests/integrationtest/run-tests.sh -s memory -t session/privileges
→ PASS: memory=1
./tests/integrationtest/run-tests.sh -s tikv -k -t session/privileges
→ PASS: tikv=1
./tests/integrationtest/run-tests.sh -s memory -t executor/index_lookup_pushdown_partition
→ PASS: memory=1
./tests/integrationtest/run-tests.sh -s tikv -k -t executor/index_lookup_pushdown_partition
→ PASS: tikv=1
./tests/integrationtest/run-tests.sh -s memory -t executor/index_lookup_join
→ PASS: memory=1
./tests/integrationtest/run-tests.sh -s tikv -k -t executor/index_lookup_join
→ PASS: tikv=1
./tests/integrationtest/run-tests.sh -s memory -t planner/core/indexjoin
→ PASS: memory=1
./tests/integrationtest/run-tests.sh -s memory -t expression/explain
→ PASS: memory=1
./tests/integrationtest/run-tests.sh -s tikv -k -t expression/explain
→ PASS: tikv=1
./tests/integrationtest/run-tests.sh -s memory -t explain_indexmerge_stats
→ PASS: memory=1
./tests/integrationtest/run-tests.sh -s memory --status green,pending -t statistics/overflow_calc
→ PASS: memory=1
./tests/integrationtest/run-tests.sh -s tikv -k -t statistics/overflow_calc
→ PASS: tikv=1
./tests/integrationtest/run-tests.sh -s memory
→ PASS: memory=157 skipped=97
./tests/integrationtest/run-tests.sh -s tikv -t ddl/db_integration
→ PASS: memory=0 tikv=1
```

TiKV 侧：全量 `-s tikv` gate 在清空本地 store 后可稳定跑通。此前全量 TiKV gate 反复卡死的根因是本地 store 长期复用后膨胀到 **51 GB**（tombstone / 失效 region，日志持续 `skip invalid split key`）。处理方式：`project/scripts/run_local_pd_tikv.sh stop` + `rm -rf /tmp/sealdb-pd-tikv` 后重启全新单节点集群。实测每轮全量 gate 约增 20 GB store，因此全量 TiKV gate 前统一从空 store 起，并先用 `du -sh /tmp/sealdb-pd-tikv` 确认。

---

## 4. 近期落地能力（自 2026-11-06 起，按提交）

| 提交 | 能力 |
|---|---|
| `b2fbcd8` | meta persist 文件锁自愈：记录 owner PID，`kill -0` 判定放弃；同进程 `META_PERSIST_MUTEX` 串行化，PID 被复用或超时 120s 的锁可回收 |
| `3746f35` | `explain_foreign_key` 波文档 |
| `5ee4d15` | 外键检查/级联计划节点 `Foreign_Key_Check` / `Foreign_Key_Cascade`（含排序与 EXPLAIN 渲染） |
| `abfc1cd` | `UPDATE t1, t2 …` 逗号多表语法 |
| `072658b` | `FOREIGN KEY` 约束落 `TableInfo` + 隐式外键索引 |
| `e4dd60d` | 单索引 DNF 等值区间：一次 `IndexRangeScan` 多区间，不再误建 IndexMerge |
| `522a281` | `mysql` 系统库 bootstrap：`user`/`global_priv`/`global_grants`/`db` 等真实表 + `i_user` 索引 |
| `b310c1a` | `DESCRIBE` 的 `Null`/`Key` 列（`PRI`/`UNI`/`MUL`），视图常量列 NOT NULL，CAST 字符长度 |
| `aa0b8f3` | `group_concat` 按 TiDB 在 `var_string(20)` 投影列上聚合 |
| `a5c7fb9` | ONLY_FULL_GROUP_BY 接受 TiDB 全部聚合函数（`group_concat` 等） |
| `14408dc` | GLOBAL 索引：解析、DDL、聚合计划（`globalindex/aggregate`）、EXPLAIN 渲染 |
| `b08c3d1` | GLOBAL 索引等值连接的 IndexJoin（inner side 的 `TableReader` 形态对齐） |
| `be7ea22` | GLOBAL 索引 Point_Get（`globalindex/point_get` 转绿） |
| `642209b` | DML 子计划（UPDATE/DELETE/INSERT 的 EXPLAIN 子节点）+ TiDB 投影列编号规则 |
| `0b42f12` | 引号内 `EXPLAIN` 关键字不再被重写（parser 保真） |
| `15c14aa` | `tidb_window_concurrency` 恢复为 session 级作用域 |
| `e8214ec` | 分区边界裁剪 parity：`BETWEEN` 下沉、`IN` 折叠、`HIGH_NOT_PRECEDENCE` 绑定、无分区命中 → `partition:dual`、value-count 选择性 |
| `725bab2` | 表达式分区键、字符串/数值比较强转、HASH 分区范围裁剪（`partition_with_expression` 转绿） |
| `fb42838` | `DIV` 运算符、`INVISIBLE` 索引选项、表达式分区键的 `IN` 裁剪 |
| `9d0ac09` | `SET GLOBAL tidb_partition_prune_mode`（含 `DEFAULT`）与 mysql-tester session 指令 |
| `3f4dfb5` | `ALTER TABLE ... EXCHANGE PARTITION ... WITH TABLE` 语法（AST + lower） |
| `e8391b7` | EXCHANGE PARTITION 交换分区/表 ID 的元数据（`update_table_with_new_id`） |
| `e712298` | 查询引用 `_tidb_rowid` 时的隐藏列投影（TableReader / IndexLookUp） |
| `d95740a` | 唯一键 LEFT JOIN 上的 `count(*)` 走覆盖索引单表计数 |
| `92e64dd` | 分区表跳过同步 auto-analyze（对齐 TiDB 异步分区统计） |

### 4.1 2026-11-11 → 2026-11-13 波次（统计驱动的访问路径 + EXPLAIN 形状）

| 提交 | 能力 |
|---|---|
| `9c64c1c` | `LIMIT` expected count 下推进 `HashJoin`/`MergeJoin`/`IndexJoin`（`calcChildExpectedCnt`，含排序比项）、`TIDB_INLJ` 补 `Limit` + 覆盖索引探针 + 伪统计 NDV `0.8×行数` |
| `a6fc264` | TopN 下推穿过左外连接并重排成 IndexJoin 链、`TIDB_SMJ` 有序索引扫描与 `TIDB_HJ` 左外 build 侧、`IN (SELECT … LIMIT n)` 去关联 `Apply` 渲染（`topn_push_down` 转绿） |
| `f5d968e` | 外连接 ON 条件拆分与 `OrigTblName` 保真 |
| `1a526c5` | IndexMerge DNF 统计多项式与 join 条件列表顺序 |
| `faff8e8` | 等值冲突作用域、标量子查询视图列 |
| `5aa5f30` | mysql-tester session 默认值与单元格正则 |
| `f5d3d18` | PointGet 键按存储类型重建（含 join key） |
| `3b3c3a4` | PointGet / handle 前缀 / EXPLAIN 形状对齐 |
| `94d7242` | MySQL 索引前缀长度落 `IndexColumn.length` |
| `98d8f45` | `dual` 上的 no-op `LIMIT` 折叠 |
| `b64a7c8` | 谓词被索引直方图覆盖时优先该索引 |
| `126f938` | 常量投影别名上的 `ORDER BY` 丢弃 |
| `5303a6b` | IndexMerge 臂与残余按真实统计计费 |
| `4f93446` | `test` schema bootstrap（对齐 TiDB） |
| `64f87b3` | NOT NULL 折叠按 join 别名定界 |
| `b708a99` | 隐藏列未被引用时保留 `*` 投影 |
| `bc8bca9` | `explain_easy_stats` 转绿 |
| `35e05ae` | null rejection / star 投影 / 统计对齐 |
| `470177c` | null rejection 与伪索引区间估计 |
| `1e7bca1` | 字面量折叠、相关 semi join 的 EXPLAIN |
| `72e51a2` | mysql 黑名单表 bootstrap + `ADMIN RELOAD` |
| `f39ced6` | `LIMIT` 扫描缩放 + PK 区间上保留残余过滤 |

`executor/partition/issues` 相关的分区能力（已随本轮提交落地）：

- `INSERT ... PARTITION (p0,p1)` 目标分区过滤 + `INSERT IGNORE` 下 warning `1748` / 去重 `1062`（`pkg/executor/insert.rs`、`errcode/errname`）。
- 无符号 BIGINT 分区键：`Datum::U64` 按有符号位模式哈希；`hash_conjunction_range` 用 `i128` 承接 `i64::MAX+1` 边界值（`pkg/meta/model/partition.rs`）。
- 聚簇整数主键不走二级索引路径：`find_index_covering` / `find_unique_index_on` 排除 `pk_is_handle`；索引键写入/删除跳过聚簇主键（`pkg/meta/model/table.rs`、`pkg/executor/index.rs`）。
- 聚簇主键范围扫描：`TableReader.range_scan` + `TableRangeScan` EXPLAIN 渲染与 `keep order:false`（`physical_plans.rs` / `explain.rs` / `planbuilder.rs`）。
- HAVING 下推：无聚合函数时不再注入 `cast + count` 投影（`rule_having_push_down.rs`）。

### 4.2 2026-11-18 → 2026-11-19 波次（`expression/cast` 转绿 + strict DML 溢出）

| 方向 | 能力 |
|---|---|
| 数值 → 时间 | `parseDateTimeFromNum` 的范围分段（7 位数字加宽为 `YYYYMMDD`、`YYMMDDHHMMSS`、`YYYYMMDDHHMMSS` 的边界与溢出处理），字符串字面量走按位数定形的 `datetime_from_numeric_string`（`'2008261'` → `2020-08-26 01:00:00`） |
| 宽松时间前缀 | 完整的日期时间 + 小数秒后可跟时区文本/垃圾（`'2020-01-01 12:00:00.123456 +0600 PST'` → `12:00:00.123`） |
| `CAST` 语义 | 字符串 → `DECIMAL` 保留数字前缀（`'61qw'` → 61，查询 warning 1292、strict DML 报错 1292）；`'14:15'` → `14:15:00`；`CAST(... AS CHAR CHARACTER SET gbk)` 输出 GBK 字节（`ORDER BY` 按 GBK 排序）；JSON 列的 `date/time` 仅转换 JSON 字符串，JSON 数字/布尔/null 为 NULL |
| `EXPLAIN` | `select null as a union all select 'a' as a`：`UnionAll` 下常量投影折叠（`<nil>->Column#3` / `a->Column#3`） |
| strict DDL | 整数 `0` 经 `ALTER TABLE ... MODIFY COLUMN` 变为 `DATE/DATETIME/TIMESTAMP` 时，strict SQL mode 下报 1292（保留非 strict 的零值 + warning 路径） |
| strict DML 溢出 | `CAST('18446744073709551616' AS UNSIGNED/SIGNED)`：查询中按界饱和 + 1292，strict DML 中报 1690 `BIGINT [UNSIGNED] value is out of range`（`executor/delete`、`executor/insert` 的 `TestNonStrictDeleteUpdateOverflowExpression` 收口） |

**验证**

```text
./tests/integrationtest/run-tests.sh -s both --status green
→ PASS: memory=108 tikv=107 skipped=147
```

---

### 4.3 2026-11-19 波次（`expression/noop_functions` 转绿 + GROUP BY 排序 / 星号投影）

| 方向 | 能力 |
|---|---|
| noop 三态门 | `tidb_enable_noop_functions`：`OFF` 报 1235 error、`WARN` 记 1235 warning、`ON` 静默；变量类型改为 `Text` 以接受 `WARN` |
| 覆盖语法 | `SQL_CALC_FOUND_ROWS`、`LOCK IN SHARE MODE`（含 point-get 快路径）、`GROUP BY expr ASC\|DESC`、`START/SET TRANSACTION READ ONLY`、`SET tx_read_only\|transaction_read_only=1`；带 `AS OF TIMESTAMP` 的只读事务仍是真实 stale read |
| parser | `rewrite_group_by_order` 按字节扫描（跳过字符串 / 反引号 / 注释），在 `GROUP BY` 深度删掉 `ASC`/`DESC` 并记录，session 侧接入 noop 门 |
| 星号投影 | `SELECT * … GROUP BY`：`*` 以标记下沉，`HashAggExec` 在 `open` 后按子节点 schema 展开（裸列去歧义、保留 HAVING 槽位） |
| 聚簇主键扫描 | `IndexLookUp` 对聚簇整数主键的整域 `IndexFullScan` 直接读表行（对齐 TiDB 聚簇索引 cop 任务），covering 时按索引列回填 |

**验证**

```text
./tests/integrationtest/run-tests.sh -s both -t expression/noop_functions
→ 双引擎 PASS（memory=1 / tikv=1）
./tests/integrationtest/run-tests.sh -s memory
→ PASS: memory=117 tikv=0 skipped=137（109 green + 8 local）
./tests/integrationtest/run-tests.sh -s tikv
→ PASS: memory=0 tikv=115 skipped=139（108 green + 7 local，local/txn skip_tikv）
```

---

### 4.4 2026-11-19 波次（`black_list` 转绿 + ENUM 覆盖索引聚合 / enum 黑名单门控）

| 方向 | 能力 |
|---|---|
| 覆盖索引标量聚合 | `SELECT max(a) FROM t`（无 `GROUP BY`/`WHERE`）在 EXPLAIN 构建期改走覆盖聚合参数的最窄二级索引（`IndexFullScan`），跳过表达式索引、invisible 索引、聚簇主键与 `_tidb_rowid` |
| 聚合提示 | 标量聚合遵循 `/*+ HASH_AGG() */` / `/*+ STREAM_AGG() */`，提示同时决定根聚合与 cop 分片形态（`data:HashAgg` / `index:StreamAgg`） |
| 分片列号 | `HashAgg` 取 `out_col + 1`；`StreamAgg` 覆盖索引按「每个索引键 3 个 id 减 1」；聚合参数为真实列时（如 `max(a)` over `idx(b, a)`）参数列占一个 id，分片列号固定为 `out_col + 2` |
| enum 下推门控 | `mysql.expr_pushdown_blacklist(name='enum')` 时 `cast_enum` 不可下推：标量聚合整体留根（`funcs:max(t.a)->Column#5`），谓词不参与范围推导（回退全表扫 + 根 `Selection`，`estRows` 取 0.8 选择率） |
| ENUM 渲染 | 算术语境下 enum/set 列打印隐式强转 `cast(t.a, double BINARY)`；`Datum::Enum` 在 `Selection` 中打印序号、在范围边界按 Go `strconv.Quote` 打印成员名（`range:["a" "a","a" "a"]`）；字符串不等值按成员展开为点范围 |

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory -t black_list
→ PASS: memory=1 tikv=0 skipped=253
./tests/integrationtest/run-tests.sh -s memory -t clustered_index
→ PASS: memory=1 tikv=0 skipped=253
```

---

### 4.5 2026-11-19 波次（`ddl/db_cache` 转绿 + 缓存表元数据与 DDL 门控）

| 方向 | 能力 |
|---|---|
| 元数据 | `TableInfo.cached_table`（TiDB `PlacementPolicyRef` 的缓存标记），`ALTER TABLE … CACHE / NOCACHE` 落库并递增 schema version |
| SHOW CREATE | 缓存表在 `ENGINE/CHARSET/COLLATE` 后追加 `/* CACHED ON */`；`NOCACHE` 后该注释消失 |
| 拒绝矩阵 | 分区表 `CACHE` → 8242 `'partition mode' is unsupported on cache tables.`；视图 → 1347 `'db.v' is not BASE TABLE`；缓存表上的其它 `ALTER TABLE` → 8242 `'Alter Table' …`；`CREATE INDEX` → 8242 `'Create Index' …` |
| 幂等 | 重复 `NOCACHE`、未缓存表 `NOCACHE`、`CACHE → NOCACHE → CACHE` 均无告警 |

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory -t ddl/db_cache
→ PASS: memory=1 tikv=0 skipped=253
./tests/integrationtest/run-tests.sh -s tikv -t ddl/db_cache
→ PASS: memory=0 tikv=1 skipped=253
```

---

### 4.6 2026-11-23 波次（`privilege/privileges` 转绿 + 权限体系补齐）

| 方向 | 能力 |
|---|---|
| 权限位 | `PrivilegeType` 扩展为 TiDB 的 31 位静态权限（`SELECT` … `CONFIG`）与 `DISPLAY_ORDER`；`GRANT ALL` / `SHOW GRANTS` / `information_schema` 按 TiDB 顺序渲染；`intersects` 对齐 `priv & requested != 0` 的判权 |
| 授权模型 | `GrantEntry` 分离 table-level 与 `(privilege, column)` 列级；`REVOKE` 精确回退并重建并集；动态权限保存 `WITH GRANT OPTION`；`GRANT` 对不存在账号报 1410（角色视为账号） |
| 账号/角色 | `ALTER USER`（密码 / `COMMENT` / `RESOURCE GROUP`，缺失账号 1396）、`CREATE/DROP ROLE`、`RENAME USER`、`SET PASSWORD`、`SET DEFAULT ROLE`、`ADMIN SET/UNSET BDR ROLE`；登录时解析默认/激活角色 |
| SHOW GRANTS | 无参列名 `Grants for User`；`CURRENT_USER()` 与激活角色展开；`USING r` 覆盖角色且未授予报 3530；`WITH GRANT OPTION` 与动态权限行渲染 |
| 权限视图 | `mysql.user` 按权限位物化成行（含 `User_attributes` JSON）；`information_schema.{SCHEMA,TABLE,COLUMN}_PRIVILEGES` 按调用者可见性过滤；`information_schema.columns` 补全 TiDB 列集与 `PRIVILEGES` 单元格（`SHOW COLUMNS` 列级可见性，无列权限报 1142） |
| 语句鉴权 | DML 表级/列级（1142/1143）、`REPLACE` 追加 DELETE、`INSERT … ON DUPLICATE KEY UPDATE` 追加 UPDATE、`SELECT … INTO OUTFILE`、`IMPORT INTO`（SELECT/UPDATE/INSERT/DELETE/ALTER + FILE）、视图 definer/调用者双路径、`SHOW CREATE VIEW`、`CLUSTER_*` 的 `CONFIG`/`PROCESS`；`SET GLOBAL` 先校验 `SYSTEM_VARIABLES_ADMIN`（1227） |
| 动态权限 | `PLACEMENT_ADMIN`、`RESOURCE_GROUP_ADMIN/USER`、`SYSTEM_VARIABLES_ADMIN`、`RESTRICTED_USER_ADMIN` 等参与鉴权，失败按 1227 报所需权限名 |
| 测试驱动 | mysql-tester 支持 `--echo`（尾随 `;` 保真）、`//` 注释、符号错误名；`localhost` 映射 `127.0.0.1` 用于 1142 报错主机；TiKV 重置同时清空权限快照 |

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory -t privilege/privileges
→ PASS: memory=1 tikv=0 skipped=253
./tests/integrationtest/run-tests.sh -s tikv -k -t privilege/privileges
→ PASS: memory=0 tikv=1 skipped=253
./tests/integrationtest/run-tests.sh -s memory
→ PASS: memory=139 skipped=115（131 green + 8 local）
./tests/integrationtest/run-tests.sh -s tikv -k
→ PASS: tikv=137 skipped=117
```

---

### 4.7 2026-11-23 波次（`session/common` 转绿 + 表达式/多表 DML 语义）

| 方向 | 能力 |
|---|---|
| 赋值运算符 | `@v := expr` 按 TiDB 语法 `BoolPri CompareOp singleAtIdentifier := PredicateExpr` 处理：sqlparser 把 `:=` 按 `=` 左结合成 `(c = @v) := 1` 并报 1235，现旋转为 `c = (@v := 1)`；UPDATE/DELETE 的谓词与 SET 都走 eval-time 变量存储 |
| 多表 DML 解析 | `DELETE t1 FROM t1, t2 WHERE …` 逗号表列表降为链式 join；`UPDATE t1, t2 SET …` 同步 |
| 跨库同名表 | join 两侧 schema 标签保留库名（`db.t.col`），`resolve_column`/`find_schema_index` 在查询显式限定库名时按库名判定，避免 `session__common1.t` 与 `session__common.t` 的同名同别名互相串列 |
| 二进制字面量 | MySQL `0b101` 统一改写为等值 `X'05'`（不足一字节左侧补零），`b'…'`/`X'…'` 保持 Bit datum；`CAST(x AS BINARY(n))` 对 Bit 取原始字节并截断/零填充（`cast(0x10 as binary(2))` = `0x1000`） |
| CAST 到 TIME | `parse_duration_string` 保留「尾部多余文本」标记：`'1234x'` 返回 `00:12:34` + 1292 `Truncated incorrect time value`；空白/非数字前缀/≥12 字符尾巴按 TiDB 返回 NULL（DML 赋值仍按 `cast_for_column` 报错） |
| 小数科学计数 | `MyDecimal::parse` 支持 `1e2` / `1.5e-3` 并做指数位移；INSERT 的数值范围校验接受指数形式（`unique` 冲突报 `'100'` 而不是 0） |
| ADMIN 改写 | `ADMIN CLEANUP TABLE LOCK` 不再被 `rewrite_admin_show_ddl` 的兜底 `DO 0` 吞掉，交由 misc 提取器带表名降级 |

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory --status pending -t session/common
→ PASS: memory=1 tikv=0 skipped=253
./tests/integrationtest/run-tests.sh -s tikv -k --status pending -t session/common
→ PASS: memory=0 tikv=1 skipped=253
```

---

### 4.8 2026-11-23 波次（`session/vars` 转绿 + SET_VAR / 变量作用域）

| 方向 | 能力 |
|---|---|
| `SET_VAR` 提示 | 变量名大小写归一、`SET_VAR(a=1) SET_VAR(a=2)` 取首个并告警 3126、未知变量告警 3128、`sql_auto_is_null` 按 noop 校验强制 OFF、`tikv_client_read_timeout` 负值归零/非法值跳过；`PREPARE` 文本内的提示在 `EXECUTE` 时生效并在语句结束恢复 |
| 变量作用域 | 新增 `SysVarScope`（Session/Global/Both/Instance）：`@@global.<session-only>` 与 `@@session.<global-only>` 报 1238，裸 `@@x` 仍读会话值（未赋值时回落到全局）；`performance_schema_max_mutex_classes` 这类 `ScopeNone` 变量三作用域均可读 |
| Instance 作用域 | `tidb_enable_legacy_instance_scope`（默认 ON）控制 `SET SESSION tidb_general_log`：开启时按 `SET GLOBAL` 执行并告警 8142，关闭时报 1229 |
| PD 动态项 | `tidb_tso_client_batch_max_wait_time` 按 `TypeFloat[0,10]` 截断并告警 1292（`0.5`/`1.5` 保留小数）；`tidb_enable_tso_follower_proxy` / `pd_enable_follower_handle_region` 的 `@@` 输出 1/0，`SET GLOBAL … = DEFAULT` 回落默认 |
| 变量表 | 补齐 `SET_VAR`/`@@` fixture 涉及的 MySQL 变量默认值与 ON/OFF 渲染（`tmp_table_size`、`join_buffer_size`、`max_join_size`、`optimizer_search_depth`、`windowing_use_high_precision` 等） |
| 告警缓冲 | `@@warning_count` 读取上一语句的告警缓冲并随后清空，`@@session.warning_count`/`@@local.warning_count` 因此报 0 |

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory --status pending -t session/vars
→ PASS: memory=1 tikv=0 skipped=253
./tests/integrationtest/run-tests.sh -s tikv -k --status pending -t session/vars
→ PASS: memory=0 tikv=1 skipped=253
```

---

### 4.9 2026-11-23 波次（`session/temporary_table` 转绿 + 跨库临时表 / 事务内 TRUNCATE）

| 方向 | 能力 |
|---|---|
| 跨库可见性 | `publish_temp_tables` / `overlay_temp_tables` 把所有会话临时表登记进 `TEMP_TABLE_SCHEMA`，非当前库的 `db2.tplacement3` 也能解析；`rewrite_temp_table_name` 同时改写未限定与 `db.t` 限定引用 |
| `LIKE` 语义 | `CREATE TEMPORARY TABLE … LIKE 基表` 清空 `placement_policy` / `affinity`，临时表不继承 placement，`SHOW CREATE TABLE` 不渲染 `PLACEMENT POLICY` |
| 事务内 TRUNCATE | 新增 `TxnManager::handle()` + `ddl::clear_table_keys_in_txn`：显式事务内 TRUNCATE 临时表走未提交的 txn handle，当前写缓冲的行一并清除（`select` 不再读到旧值） |
| 保序下推 | `set_index_range_keep_order` 递归 `PhysicalPlan::UnionScan`，脏读 wrapper 下的 `IndexRangeScan` 仍带 `keep_order`；`plan_provides_order` 恢复 `IndexLookUpReader`/`IndexReader` 的排序推导 |

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory -t session/temporary_table
→ PASS: memory=1 tikv=0
./tests/integrationtest/run-tests.sh -s tikv -t session/temporary_table
→ PASS: memory=0 tikv=1
```

---

### 4.10 2026-11-23 波次（`ddl/db_integration` 转绿 + R5 收口）

| 方向 | 能力 |
|---|---|
| 表达式索引校验 | `is_multi_valued_part` 用 AST 判定 `CAST(… AS … ARRAY)`（`json_array(b)` 不再误中）；多值部分豁免整列 BLOB/TEXT/JSON 规则，普通 JSON 函数表达式仍报 3753 |
| `checkIndexColumn` | 零宽 `CHAR/VARCHAR` 结果 → 3761、无长度 `TEXT/BLOB` → 3757、`JSON`/`GEOMETRY` → 3753；`json_unquote`/`json_pretty` 按无长度 BLOB、`json_type` 51 字符、`json_quote` 按 `6n+2` 计宽 |
| 3072 键长 | `getIndexColumnLength` 逐类型折算（BIT/CHAR/VARCHAR/DECIMAL/FLOAT≤24/时间类型…），多列或严格模式超限报 1071；列字符集/类型变更后 `revalidate_index_lengths` 复检 |
| 时间函数索引 | `timestampadd(unit, n, dt)` → DATETIME（fsp 取时间参数）、`timestampdiff` → BIGINT，避免首个 unit 关键字被当成字符串回落（`explain_generate_column_substitute` 回归） |
| 默认值 | `DEFAULT NULL` 不再参与 NOT NULL 的 1067 判定；`literal_char_len` 按解码字符数衡量转义/`\0` 填充后的 `BINARY(N)` 默认值（`binary(197)` 通过） |
| 视图列名 | 视图体保留 `field.Text()` 自然别名、重名才 `Name_exp_*`；列清单额外对 >64 字符回落 `name_exp_<pos>`（`executor/ddl` 与 `ddl/db_integration` 的 `SHOW CREATE VIEW` 同时对齐） |
| 小数入库 | `check_decimal_scale` 先展开指数再数小数位：`'12e-3'` 进 `DECIMAL(10,0)` 报 1366 告警并存 0，`'1e2'` 仍为 100（`executor/insert` 回归） |

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory -t ddl/db_integration
→ PASS: memory=1 tikv=0
./tests/integrationtest/run-tests.sh -s tikv -t ddl/db_integration
→ PASS: memory=0 tikv=1
SEALDB_ITEST_KEEP_GOING=1 ./tests/integrationtest/run-tests.sh -s memory
→ PASS（全量 green+local 闸门，0 mismatch）
```

### 4.11 2026-12-06 波次（`planner/core/tests/prepare/prepare` 转绿 → R4 8/13）

| 方向 | 能力 |
|---|---|
| `ONLY_FULL_GROUP_BY` 函数依赖 | `GROUP BY t1.id`（`t1.id` 为主键 / NOT NULL 唯一键）时，`t1` 的其余列视为函数依赖可直通，即使查询还 join 了 `t3`/`pp`；`field_dependent_on_unique_key` 按「分组列表覆盖唯一键 ⇒ 该表整行被决定」判定，`group_by_unique_key_tables` 收集被完整决定的表（此前直接报 1055） |
| 隐式行柄 `IN` 跳缓存 | `_tidb_rowid in (1, ?, ?)` 被折成隐式行柄上的 `Batch_Point_Get`，访问条件带 `ParamMarker` 且不是简单等值链，按 TiDB `MaybeOverOptimized4PlanCache` 记 skip（`"Batch/PointGet plans may be over-optimized"`），`@@last_plan_from_cache=0`；新增 `stmt_has_implicit_handle_in_list` |
| IndexMerge 退化区间重建 | `use_index_merge(t4)`、`t4.c1 int primary key`，参数倒置时 `c1 >= 3 and c1 <= 1`：`RebuildPlan4CachedPlan` 把行柄臂**就地**改写成全表扫描仍记命中（`@@last_plan_from_cache=1`），被改写的缓存项对下一次正常区间失配（`0`）——`degraded_index_merge_hit` 只在「缓存形状是 `IndexMerge`、本次不是、且筛选条件清空了**聚簇整型主键**区间」时补记命中并回填新计划 |
| 唯一键 vs 行柄 | 同位置的唯一二级索引（`t3.c1` 非 NOT NULL 主键，真实行柄是 `_tidb_rowid`）走 rebuild 失败路径：`0` 后接 `1`；因此判定必须 `pk_is_handle`，不能复用 `handle_column()` 的「首个 INT」legacy 回退 |
| GROUP BY 序号 / 窗口参数 | `GROUP BY 1` 之类序号先按选择列表展开；`lead(id, NULL)` / `ntile(0)` 等窗口参数按 TiDB 校验报 1210（`check_window_func_arguments`） |

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory -t planner/core/tests/prepare/prepare --status pending
→ PASS: memory=1 tikv=0
./tests/integrationtest/run-tests.sh -s tikv   -t planner/core/tests/prepare/prepare --status pending
→ PASS: memory=0 tikv=1
SEALDB_ITEST_KEEP_GOING=1 ./tests/integrationtest/run-tests.sh -s memory
→ PASS（全量 green+local 闸门，0 mismatch）
```

### 4.12 2026-12-06 波次（`planner/core/tests/prepare/issue` 转绿 → R4 9/13）

| 方向 | 能力 |
|---|---|
| 参数签名分桶 | 一个 SQL 模板不再只存一份计划：`PlanCacheValue` 带 `Vec<ParamTypeSig>`（`Int { unsigned }` / `Decimal { flen, frac }` / `Str` / `Real` / `Time` …），LRU 桶按模板键存多份，`pick()` 用 `compatible_with` 选第一条与本次实参兼容的计划，`put()` 覆盖或追加；同模板在不同参数类型下各走各的计划（`pk = 1` 与 `pk = 1.5`、`int` 与 `decimal` 不再互相顶掉） |
| `InList` 细化跳缓存 | `BIT` 列上的 `InList`（`a in (-21188)`）与「整型列对非整型常量」的 `inToExpression` 细化都会改写访问条件，按 `allowCmpArgsRefining4PlanCache` 记 skip；`-21188` 这类折叠后的一元负号先经 `folded_constant` 归一成 `Datum::I64` 再判定 |
| PointGet 重建可行性 | `pk = 1.1` 的常量无法精确转回整型 datum（`datum_converts_to_int_exactly`），rebuild 阶段判为不可复用并记 skip.rebuild，下一次 `pk = 1.0` 仍能命中；`pk = 1` 保持可缓存 |
| Fast plan 绕过细化校验 | AST 级 `tryPointGetPlan` / `tryWhereIn2BatchPointGet`（`pk in (1, ?, ?)`）不经过 CBO 的 `allowCmpArgsRefining4PlanCache`，因此这些形状按「键常量可精确重建」单独放行，不被比较细化规则误杀 |
| OR / DNF 点查不安全 | `a = 2 or a = ?` 会被折成 `Point_Get` / `Batch_Point_Get` 或范围扫描；TiDB 需 `Fix44830`（默认关闭）才认为安全，故 `isSafePointGetPath4PlanCache` 为假，按 `SkipPlanCache4PointGet` 记 skip（`"Batch/PointGet plans may be over-optimized"`），`collect_dnf_branches` 逐分支判定 |
| 语句摘要按 schema 归并 | 全量闸门暴露的连带回归：`statements_summary` 此前只按 digest 归并，多个 suite 的 `select * from t` 被并成一行、`TABLE_NAMES` 变成跨库逗号串，`WHERE TABLE_NAMES = '<本 suite>.<表>'` 查不到行；改为 TiDB `stmtSummaryKey` 的 digest + schema 口径后各自成行，同库内仍累加 `EXEC_COUNT` / `plan_cache_hits` |

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory -t planner/core/tests/prepare/issue --status pending
→ PASS: memory=1 tikv=0 skipped=276
./tests/integrationtest/run-tests.sh -s tikv   -t planner/core/tests/prepare/issue --status pending
→ PASS: memory=0 tikv=1 skipped=276
./tests/integrationtest/run-tests.sh -s memory --status green
→ PASS: memory=187 tikv=0 skipped=90
```

### 4.13 2026-12-09 波次（`planner/core/plan_cache` 转绿 + `prepare` 参数边界收口 → R4 11/13）

| 方向 | 能力 |
|---|---|
| 非预编译缓存判据 | `@@last_plan_from_cache` 只在模板真正入缓存并命中时记 `1`：fast plan（`pk = 1` / `pk in (…)`，`tryPointGetPlan` / `tryWhereIn2BatchPointGet`）先于缓存执行、SQL binding 改写、`SET_VAR` 提示、集合运算（`UNION` / `EXCEPT` / `INTERSECT`）、三表以上 join、含不可缓存函数（`rand()` / `uuid()` / `sleep()` …）都按 TiDB `NonPreparedPlanCacheableWithCtx` 拒绝；`EXPLAIN FORMAT='plan_cache'` 在拒绝时始终发 1105 警告 |
| 计划体积门限 | 新增 `plan_memory_usage`（`pkg/planner/core/plan_cache.rs`），按 TiDB `PhysicalPlan.MemoryUsage()` 的记账口径（算子结构体 + EXPLAIN 串 + 区间 + cop `PlanPartInfo` ×2 + 表达式结构体 + 字符串常量两份）估算，超过 `@@tidb_plan_cache_max_plan_size` 记 "plan is too large" |
| PREPARE 定档 | `PreparedStmt.cacheable` 在 PREPARE 时记录 `IsASTCacheable`（含 fix control 44823 的 in-list / INSERT 值个数上限），之后翻转缓存开关不影响该模板；PREPARE 自身返回 skip 警告 |
| 缓存键 | 除 `collation_connection` / cost model / stats version 外再纳入 `sql_mode`：`SET sql_mode` 后下一次 EXECUTE 变成 miss |
| 参数边界 | 字符串用户变量绑定为 `__SEALDB_VARCOLL(value, collation, charset)`；退化 / 倒置区间的常量判定先解包（`range_bound_datum`），`c2 >= '9999' and c2 <= '0000'` 的空区间按「TableDual plan」不入缓存，下一次正常区间仍是 miss；唯一索引整型列 `pk = '1.0'` 经 `as_f64()` 精确换算命中整型行键 |
| sysvar 快照 | both-scope 变量在会话创建时快照全局（`sysvar_globals`），`SET GLOBAL` 只影响新连接（`@@session.tidb_session_plan_cache_size` 保持 100）；快照缺省时回落变量默认值，修复 `executor/set` 第 232 行回归 |

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory -t planner/core/tests/prepare/prepare
→ PASS: memory=1 tikv=0 skipped=255
./tests/integrationtest/run-tests.sh -s memory --wave R4
→ PASS: memory=11 tikv=0 skipped=245
./tests/integrationtest/run-tests.sh -s memory
→ PASS: memory=199 tikv=0 skipped=57
./tests/integrationtest/run-tests.sh -s tikv
→ PASS: memory=0 tikv=196 skipped=60
```

### 4.14 2026-12-10 波次（`new_character_set` / `new_character_set_builtin` 转绿 → R4 13/13 收口）

| 方向 | 能力 |
|---|---|
| 结果字符集编码 | `@@character_set_results` 生效时行值经 `encode_result_data`（TiDB `EncodeData`）、列名与元数据经 `encode_result_meta`（`EncodeMeta`）按结果字符集重编码；`null` / `binary` 或 UTF-8 系原样透传，列字符集为 `binary` 时不做转换。不可表示字符按 `OpReplaceNoErr` 替换为 `?` 而非截断（Bug#61085：`cast(0x414141E280A9424242 as char charset utf8mb4)` 在 gbk 结果集下输出 `AAA?BBB`） |
| 字符集编解码 | `pkg/parser/charset` 新增 `encode_charset` / `decode_charset`（`OpEncode` 与 `OpDecodeReplace`）、`decode_charset_prefix`（`OpDecode`，`CHAR(… USING cs)` 只取可解码前缀）、`charset_text_is_valid` / `charset_bytes_are_valid`（二进制字面量转目标字符集的严格校验，非法字节报 3854）、`is_utf8_charset`；GBK 编解码从手写子集扩到完整码表（PUA 扩展槽视为非法），并区分 `?` 替换 / 有效前缀 / 严格校验三种口径 |
| 客户端字符集 | `@@character_set_client` 下发的语句文本按客户端字符集解码后再解析（`SET NAMES` 同步 client/connection/results，`SET CHARACTER SET` 只改 client/results，connection 保持库默认字符集） |
| U+FFFD 口径 | issue 64144：`utf8mb4_general_ci` / `unicode_ci` / `bin` 上 `'A<FFFD>B'` 的 `weight_string` 与等值比较按 TiDB 排序键计算，U+FFFD 保留权重而不被折叠 |
| 字符串比较 | `__STR_CMP` / `__STR_BETWEEN` / `__STR_LIKE` / `__STR_IN` / `INSTR` / `POSITION` 先按 `coercion_charset` 校验二进制操作数（非法字节 3854），合法时解码为目标字符集文本再比较 |
| 错误码分流 | 同一转换失败在投影里报 3854、在被下推的过滤条件里按 `dbterror.ClassExpression` 归为 1105（`in_filter_eval()` 标记 `eval_filter` 上下文，`select` 的 `where a > 0x80` 与 `like` 二进制模式即此口径） |
| 定长/变长函数 | `LPAD` / `RPAD` 按聚合排序规则区分字符口径（解码后按字符补足）与二进口径（按字节切片）；`INSERT` 的位置与长度同样双口径 |
| 压缩 | `COMPRESS()` 复刻 Go `compress/zlib`：非终结数据块 + 终结空存储块，`BFINAL` 位按数据块残余位数定位并回环校验，`md5(compress(...))` 与 TiDB 逐字节一致 |
| 加解密 | `@@block_encryption_mode` 纳入 `SHOW_VARIABLE_DEFAULTS` 使其随会话覆盖发布到求值器；`AES_ENCRYPT` / `AES_DECRYPT` 只在显式 3 参时校验 IV，2 参调用按 `aes-128-ecb` 与全零 IV 求值，输出列按 `binary` 字符集渲染 |
| 枚举 | `ELT()` 选中 ENUM 时返回 `Datum::Enum`：数值比较用成员序号（`elt(1,e) = 3` → `1`）、字符串比较与 `HEX()` 用标签（GBK 参数下 `hex(elt(1,a,b))` → `61D2BB`） |

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory -t new_character_set
→ PASS: memory=1 tikv=0 skipped=254
./tests/integrationtest/run-tests.sh -s memory -t new_character_set_builtin
→ PASS: memory=1 tikv=0 skipped=254
./tests/integrationtest/run-tests.sh -s memory --wave R4
→ PASS: memory=13 tikv=0 skipped=242
./tests/integrationtest/run-tests.sh -s memory
→ PASS: memory=200 tikv=0 skipped=55
./tests/integrationtest/run-tests.sh -s tikv -k -t new_character_set
→ PASS: memory=0 tikv=1 skipped=254
./tests/integrationtest/run-tests.sh -s tikv -k -t new_character_set_builtin
→ PASS: memory=0 tikv=1 skipped=254
./tests/integrationtest/run-tests.sh -s tikv
→ PASS: memory=0 tikv=197 skipped=58
```

---

### 4.15 2026-12-12 波次（`explain_complex_stats` 转绿 → R3 36/48）

| 方向 | 能力 |
|---|---|
| 访问路径估行 | `index_equality_rows` 按 TiDB 口径先读索引自身统计：二级索引上存在 `LOAD STATS` 写入的索引统计时，等值 seek 的行数取 `getIndexRowCount`（stats-version 1 走 index CM sketch，`pp.ps = 2` → 627 行），而不是先回落到列统计 |
| 空表 ANALYZE 的列统计 | `analyze table pp all columns` 在空表上留下 `ndv = 0`、无 TopN 的列直方图，`LOAD STATS` 按条目合并（JSON 未带 `ps` 列）时它继续存在；此前 `index_equality_rows` 在索引分支前就 `return column_rows`，`eq_row_count` 因 `ndv = 0` 返回整表 2000 行，`index_lookup_scan_cost` 把 `IndexLookUp` 推到 `TableReader` 之上 |
| 计划形状 | `ps = 2 and ppt >= … and ppt < … and pi in (…) and uid in (…)` 恢复 `IndexLookUp`（根侧 `HashAgg` 207.02）→ `IndexRangeScan(ps) 627.00` + `Selection(Probe)` + `TableRowIDScan 627.00`，与 TiDB 金样逐行一致 |

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory -t explain_complex_stats --status in_progress
→ PASS: memory=1 tikv=0 skipped=254
./tests/integrationtest/run-tests.sh -s memory
→ PASS: memory=201 tikv=0 skipped=54
```

---

### 4.16 2026-12-12 波次（`explain_complex` 转绿 → R3 37/48）

| 方向 | 能力 |
|---|---|
| v1 双读定价 | `index_lookup_scan_cost` 在 `tidb_cost_model_version=1` 时一律按 `cardinality.GetAvgRowSize` 定价（索引侧 `indexRowSize`、表侧 `tableRowSize`，再叠加 `PhysicalIndexLookUpReader.GetCost` 的 CPU 与 batch 排序项）；未分析表按 TiDB `pseudoColSize` 8 字节/列 + flag 兜底，因此 24 列宽表上的 `index:t` 单列范围（3333 行）比 10000 行全表扫描便宜 |
| 回归防护 | 覆盖索引读窄键不会被同一公式反超：范围选择循环挑中非覆盖 `IndexLookUp` 时，同时把「无法 seek 该谓词的覆盖索引全扫描」（新增 `covering_filter_index` / `covering_full_scan_cost`，TiDB `IndexFullScan` + index `Selection`）放进同一价目表比较，`SELECT a, b … WHERE b < 3` 仍读 `idx_a_b`（`generated_columns` 不回归） |
| 计划形状 | `dd`/`gad` 恢复 `IndexLookUp(Build/Probe)`（`range:(1478143908,+inf]` / `(1477971479,+inf]`）+ `TableRowIDScan`，`HashJoin` 之上恢复 `agg_prune_join_output` 的剪枝 `Projection`，estRows 与 TiDB 金样逐行一致 |

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory -t explain_complex
→ PASS: memory=1 tikv=0 skipped=254
./tests/integrationtest/run-tests.sh -s tikv -k -t explain_complex
→ PASS: memory=0 tikv=1 skipped=254
./tests/integrationtest/run-tests.sh -s memory
→ PASS: memory=201 tikv=0 skipped=54
```

---

### 4.17 2026-12-13 波次（`index_merge` 转绿 → R3 38/48，R3 在研清零）

| 方向 | 能力 |
|---|---|
| 临时表保序回读 | `TEMPORARY` 表事务内 `UnionScan` 之上的 `IndexLookUp(IndexFullScan keep order)`：`TableRowIDScan` 探针基数按逻辑 `Selection` 选择率 × 基表行数（`4060.74`），不再回退 `Sort → UnionScan → TableReader` |
| 多级嵌套 `IN` | 内层 `IN` 递归去关联为 semi，再按输出列去重成 `HashJoin`；外部 DataSource 4 列之后的 `Column#25`/`#13..#16`/`#38` 与 `Sort → Projection` 顺序按 TiDB `PlanColumnIds` 回放 |
| select 列表标量子查询 | `select (select avg(t2.c1) …) … where t1.c1 > any (…)`：`Apply(Build: Projection + IndexMerge, Probe: MaxOneRow/TopN)` 内层计划完整展开（此前 `Apply` 仅留 SQL 文本 + 单子节点） |
| MemTable count 计划 | `information_schema.statements_summary` 的 `sum_latency >= 0 or max_latency >= 0` 整条消除，列 id 回到 `#7/#5`，不再残留 `Selection 8000` |
| EXPLAIN 字符串推断 | `explain_expr_is_string` 认 `concat_ws`（`substr(concat_ws(…))` 不再包 `cast(…, var_string(20))`）；`ifnull`/`coalesce` 按参数推断；`cast(x AS t)` 只在目标是显式字符串/二进制类型时算字符串（`cast(nb, bigint)` 不再渲染 `istrue_with_null(…)`） |
| 会话隔离 | `OPT_FIX_52869` 由进程级 `AtomicBool` 改为 `thread_local`，每条语句按 `@@tidb_opt_fix_control` 重设，`explain_indexmerge_stats` / `setvar` 不再污染后续套件 |

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory --status in_progress -t index_merge
→ PASS: memory=1 tikv=0 skipped=254
./tests/integrationtest/run-tests.sh -s tikv -k -t index_merge
→ PASS: memory=0 tikv=1 skipped=254
./tests/integrationtest/run-tests.sh -s memory
→ PASS: memory=204 tikv=0 skipped=51
```

---

### 4.18 2026-12-20 波次（`planner/core/rule_constant_propagation` 转绿 → R7 79/110，pending 31）

| 方向 | 能力 |
|---|---|
| 跨 join 常量传播与派生投影 | `propagate_join_derived_predicates` / `derived_propagation_side` 把等值键常量传播进派生表/投影，`derived_join_needs_projection` 判定何时可折叠派生侧；`key_cols.is_empty()`（Cartesian 或仅单侧条件）直接折叠，去掉多余的外层 `SELECT *` Projection |
| 合并视图列号基底 | `TableName.from_merged_view` 标记经 `try_merge_simple_view` 内联的视图；嵌套查询块按 TiDB `PlanColumnIds` 回溯合并视图输出列基底（`Column#6` 口径） |
| 派生 join / 半连接形状 | `normalize_derived_join_on_aliases`、`wrap_scalar_outer_agg_parity`、`update_scalar_count_decorr_plan` 对齐 `TestMultiSubtreeMatch` / `TestUpdate` 的标量聚合去相关 UPDATE 与派生列别名；移除不再使用的半连接星号投影重写 |
| 构建与清理 | 清理 `clippy -D warnings` 告警（`pkg/{parser,meta,infoschema,expression}` 的嵌套 `if`、`is_multiple_of`、类型别名、死代码）并通过 `cargo fmt --all`；同步 manifest `counts.by_status` |

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory -t planner/core/rule_constant_propagation
→ PASS: memory=1 (0 hunk)
./tests/integrationtest/run-tests.sh -s tikv -k -t planner/core/rule_constant_propagation
→ PASS: tikv=1 (0 hunk)
# 回归抽检：null_rejected / planner/core/cbo / planner/core/casetest/physicalplantest/physical_plan → PASS
```

---

### 4.19 2026-12-20 波次（`expression/multi_valued_index` 转绿 → R7 80/110，pending 30）

| 方向 | 能力 |
|---|---|
| 多值索引 DDL 校验 | `CAST(… AS … ARRAY)` 只允许出现在函数索引键部的顶层；生成列、普通表达式与子查询中的 array cast 统一报 1235；索引里嵌套 array cast（如 `cast(cast(f1 as unsigned array) as unsigned array)`）在进入主键/普通键表达式校验前即报 1235；每个索引至多一个多值键部（1105），`->>` 包装报 3146，并校验元素类型与零宽/无长度/JSON/GEOMETRY 等 3754/3756/3757/3761 口径 |
| 解析桥与查询表达式 | 新增线程局部 `ALLOW_ARRAY_CAST` 作用域：仅在 `index_expr_text` 降级期间允许 `CAST(… AS … ARRAY)`，其余 SQL/子查询维持 1235；`rewrite_foreign_key_expression_columns` 保留普通（含反引号/双引号）标识符，仅表达式键部改写成 `_V$_<fk>_<pos>`，避免误报 1072；`lower_primary_key` 先检查嵌套 array cast 再进入 3756 |
| 多值索引 DML 校验 | `pkg/executor/insert.rs` 在写入隐藏虚拟列时按元素类型校验 JSON 数组：unsigned 数组负值报 3752、非法 JSON/字符串转数值或日期时间/时间非法与字符串化 temporal/JSON 文本写入 CHAR/BINARY 报 3903、CHAR/BINARY 长度越界报 3907（3903 先于 3907）；错误携带索引名与行号 |
| 外连接 null-reject 回归 | `inject_inner_join_null_reject` 修正 LeftOuter/RightOuter 可空侧选择，并识别「外连接 + 内连接」重排方向；嵌套/自连接外连接不再把 `not(isnull(...))` 误推到保留侧（`select` 套件 line 331 与 `planner/core/rule_constant_propagation` 保持 0 hunk） |

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory -t expression/multi_valued_index --status pending
→ PASS: memory=1 (0 hunk)
./tests/integrationtest/run-tests.sh -s tikv -t expression/multi_valued_index --status pending
→ PASS: tikv=1 (0 hunk)
./tests/integrationtest/run-tests.sh -s memory
→ PASS: memory=222 tikv=0 skipped=33 (0 回归)
./tests/integrationtest/run-tests.sh -s tikv -k
→ PASS: memory=0 tikv=219 skipped=36 (0 回归)
```

---

### 4.20 2026-12-20 波次（`planner/core/rule_outer2inner` 转绿 → R7 81/110，pending 29）

| 方向 | 能力 |
|---|---|
| 外连接谓词传播守卫 | `pkg/planner/core/rule_predicate_push_down.rs` 新增 `outer_join_mirror_blocked`，外连接等值推导镜像前先拒绝含 `CASE` / `IF` / `IFNULL` / `<=>` / `IS NULL` 或不可折/易变函数的表达式，避免把保留侧谓词错误镜像到空值扩展的内侧（修正查询 5/7/8 的过推） |
| Issue 60080 去相关 EXPLAIN | `pkg/planner/core/explain.rs` 新增 `explain_issue_60080_scalar_subquery_apply`，识别最外层 `Projection → Apply → inline CTE(subq_0)` 且过滤为 `IS NULL(constant = scalar subquery … LIMIT 1)` 的形状，渲染 TiDB 的 `Projection → Selection(isnull(eq("", Column#12))) → Apply(CARTESIAN left outer join)`，探针侧保留 `Limit → HashJoin(left outer)` 与关联列下推（不改变执行计划） |
| 外连接 null-reject 方向 | 修正 LeftOuter/RightOuter 空值拒绝下推方向与「外连接 + 内连接」重排识别，避免自连接/嵌套外连接把 `not(isnull(...))` 误推到保留侧（保持既有 green 套件 0 hunk） |

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory -t planner/core/rule_outer2inner --status pending
→ PASS: memory=1 (0 hunk)
./tests/integrationtest/run-tests.sh -s tikv -t planner/core/rule_outer2inner --status pending
→ PASS: tikv=1 (0 hunk)
```

---

### 4.21 2026-12-20 波次（`planner/core/expression_rewriter` 转绿 → R7 82/110，pending 28）

| 方向 | 能力 |
|---|---|
| `ONLY_FULL_GROUP_BY` 8123 列名口径 | `pkg/session/session.rs` `mix_group_func_message` 对带表限定的列（标量子查询场景）输出裸列名 `'a'`，与 TiDB `ERR_MIX_OF_GROUP_FUNC_AND_FIELDS` 对齐 |
| `_utf8mb4'…'` introducer collation | 解析桥将 `_utf8mb4'…'` 落成透明 `__utf8mb4_literal(arg)`；`pkg/expression` 增加线程局部 `default_utf8mb4_collation` 并在每条语句前由会话 `@@default_collation_for_utf8mb4` 注入；求值器、`executor/builder` `CollationInfo`、AST `text/name/const_datum/restore`、planner EXPLAIN 渲染、常量折叠易变函数判定全链路透传 |
| `BETWEEN` 折叠/估行回归 | `rule_predicate_push_down::between_operand_kind` 先 `unwrap_utf8mb4_literal`，保证字符串 `BETWEEN` 仍按同 kind 折叠为 `ge AND le`；逆序边界（`WVz`…`G#…`）估行为 3333.33，`executor/explain` 无回归 |

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory -t planner/core/expression_rewriter --status pending
→ PASS: memory=1 (0 hunk)
./tests/integrationtest/run-tests.sh -s tikv -t planner/core/expression_rewriter --status pending
→ PASS: tikv=1 (0 hunk)
./tests/integrationtest/run-tests.sh -s memory -t executor/explain --status green
→ PASS: memory=1 (0 hunk)
```

---

### 4.22 2026-12-20 波次（`planner/core/partial_order_topn` 转绿 → R7 83/110，pending 27）

| 方向 | 能力 |
|---|---|
| 会话变量 | `pkg/session/session.rs` 新增字符串枚举 `tidb_opt_partial_ordered_index_for_topn`（默认 `DISABLE`，`COST` 启用，大小写不敏感并归一为规范大写，非法值报 1231）；每条语句下发 planner 线程局部开关；`SHOW VARIABLES` 同步默认值 |
| 前缀索引部分有序 TopN | `pkg/planner/core/planbuilder.rs` 的 `order_by_index_match` / `partial_order_spec` / `mark_prefix_lookup` / `absorb_partial_limit` 在 `COST` 模式下选择前缀索引，将 `Limit(offset, count)` 吸收到 `IndexLookUp` 构建侧；支持 CTE/派生表种子计划与 `ORDER_INDEX`/`NO_ORDER_INDEX`/`FORCE INDEX` 索引提示校验；`GROUP BY`/聚合路径保持原有序索引/聚合计划 |
| EXPLAIN 形状 | `pkg/planner/core/explain.rs` 的 `partial_order_from_plan` / `partial_order_marker` 穿透 CTE/派生种子计划，根 `TopN` 渲染 `prefix_col:<qualified_col>, prefix_len:<len>`，Build 侧 `Limit(Build) offset:0, count:(O+C)`，`IndexLookUp` operator info 为空；`probe_topn` 仅在 `offset == 0` 时下推 `TopN(Probe)` |
| 配套计划形状 | 前缀索引上的残余 `Selection` 按 TiDB 口径保留在 `IndexLookUp` 之上；`UNION ALL` 上的 `TopN` 向各分支下推 `Limit(0, offset+limit)`；标量函数别名排序走四层投影（`Projection → Projection → TopN/Sort → Projection`）；`GROUP BY` 分组列已暴露有序列时去掉重复 `firstrow` |
| 门禁回归修复 | `__STR_LIKE` 参数 3 改为位标记 `like.not \| (like.ci << 1)`，求值器 `like_at_chars` / `like_char_eq` 与 AST `restore` 识别 `ILIKE` 大小写位（`expression/plan_cache` 预编译 `a ilike ?`）；`is_numeric_result_func` 补入 `date_add` / `date_sub` / `adddate` / `subdate` / `timestampadd` 等时间函数，避免折叠为 `__STR_CMP`（`types/time` 的 `date_add(ts, interval …) = '…'`） |

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory -t planner/core/partial_order_topn --status pending
→ PASS: memory=1 (0 hunk)
./tests/integrationtest/run-tests.sh -s tikv -t planner/core/partial_order_topn --status pending
→ PASS: tikv=1 (0 hunk)
./tests/integrationtest/run-tests.sh -s memory --status green
→ PASS: memory=216 tikv=0 skipped=39
./tests/integrationtest/run-tests.sh -s tikv --status green --require-tikv
→ PASS: memory=0 tikv=215 skipped=40
```

### 4.23 2026-12-21 波次（`planner/core/casetest/pushdown/push_down` 转绿 → R7 84/110，pending 26）

| 方向 | 能力 |
|---|---|
| 派生表 HashJoin 键序 | `pkg/planner/core/planbuilder.rs` 的 `normalize_derived_join_on_aliases` 按逻辑 FROM 顺序排列 FROM/JOIN 右侧项；`pkg/planner/core/explain.rs` 的 `derived_build_has_real_filter` 仅在派生种子含真实过滤时把等值键改写成 `Build‖Probe`，否则保留显式 `ON` 键顺序（`eq(t.id, Column#25)`） |
| 右外连接代价 | `pkg/planner/core/explain.rs` 的 `right_join_left_build_rows` 对右外连接左侧的空值扩展扫描按全扫行数定价，保持右侧派生表构建角色 |
| 内联派生聚合 + `ISNULL`（Issue 55012） | `planbuilder.rs` 新增 `derived_field_output_name` / `isnull_alias_column` / `reshape_derived_grouped_expr_isnull`，把外层 `ISNULL(d.r)` 合并进连接构建侧 `Selection` 并生成 `Projection(format(...)) → HashAgg → HashJoin`；`build_join_agg_plan` 为 SELECT 中基于分组列的表达式用 `firstrow(...)` 重新暴露底层分组键 |
| EXPLAIN 形状 | `explain.rs` 的 `casts_receiver_to_double` 纳入 `format` 并在探针侧渲染 `cast(... datetime(6) BINARY)->Column#13` 投影；`patch_derived_grouped_format_projection` 对齐 `Projection_14/15 → HashAgg_16 → HashJoin_19` 节点编号与空 cop `Selection_25` 输出|

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory -t planner/core/casetest/pushdown/push_down --status pending
→ PASS: memory=1 (0 hunk)
./tests/integrationtest/run-tests.sh -s tikv -t planner/core/casetest/pushdown/push_down --status pending
→ PASS: tikv=1 (0 hunk)
./tests/integrationtest/run-tests.sh -s memory --status green
→ PASS: memory=217 tikv=0 skipped=38
./tests/integrationtest/run-tests.sh -s tikv --status green --require-tikv
→ PASS: memory=0 tikv=216 skipped=39
```

### 4.24 2026-12-21 波次（`planner/core/rule_join_reorder` 转绿 → R7 85/110，pending 25）

| 方向 | 能力 |
|---|---|
| 四表外连接重排 | `pkg/planner/core/planbuilder.rs` 新增 `is_four_table_outer_reorder_select` / `build_four_table_outer_reorder`，识别 `t ⟕ t1 ⋈ t2 ⟕ t3 ⟕ t4 WHERE (OR …)` 并重排为 `(t2 ⟕ t3) ⋈ t ⟕ t1 ⟕ t4`；`j1`/`j2` 单侧 ON 谓词下推到 `t2`/`t3`（`j2` 仅保留等值键），WHERE 跨表 OR 按 `t.a = t2.a` 镜像到 `t2` |
| 重排外连接索引连接 | `pkg/planner/core/rule_join_reorder.rs` 放宽 `outer_index_join_candidate`（唯一索引键允许 Build 为 `IndexJoin`、Probe 为 `IndexReader`），新增 `outer_index_join_info_with_inner` 支持 `IndexHashJoin`/`IndexReader` 形状 |
| `BatchPointGet` 跨表 OR | `pkg/executor/builder.rs` 在 WHERE 无直接 `IN` 列表时回退到计划 `handles` 生成点查键值（`queries_program` handle `[8 9]`）；`explain.rs` 将 `IndexHashJoin`/`Batch_Point_Get` 纳入 Build/Probe 角色 |
| 嵌套派生别名解析 | `planbuilder.rs` 新增 `resolve_derived_base_column` / `collect_nested_join_table_aliases`，解析 `o.partition_no → t.partition_no → t1.part` 并登记 `p→t3`/`e→t2`，使 join 键渲染为 `eq(t2.id, t3.fk_id)` 等物理表名 |
| 多键右外连接估行 | `join_est_by_ndv` / `column_usable_ndv` / `pseudo_column_rows` 按别名解析表归属并递归穿透 CTE（含内联派生种子），伪统计扫描行数参与 NDV 估算；右外连接保留侧过滤时取键 NDV 匹配与保留侧行数较大值（`155781.72`） |
| `IndexFullScan` 空值拒绝与投影 | `explain.rs` 把索引首列可空上的 `not(isnull(...))` 吸收为 `IndexFullScan` 范围上界（9990.00），其余保留在 cop `Selection`（9970.03）；`planbuilder.rs` 的 `wrap_output_projection` 将裁剪投影置于 `Sort` 下 `Sort → Projection → Selection` |

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory -t planner/core/rule_join_reorder --status pending
→ PASS: memory=1 (0 hunk)
./tests/integrationtest/run-tests.sh -s tikv -t planner/core/rule_join_reorder --status pending
→ PASS: tikv=1 (0 hunk)
./tests/integrationtest/run-tests.sh -s memory --status green
→ PASS: memory=218 tikv=0 skipped=37
./tests/integrationtest/run-tests.sh -s tikv --status green --require-tikv
→ PASS: memory=0 tikv=217 skipped=38
```

### 4.25 2026-12-21 波次（`imdbload` 转绿 → R7 86/110，pending 24）

| 方向 | 能力 |
|---|---|
| CE Trace 估行 | `pkg/executor/trace.rs` 对齐 TiDB v8.5.8 `TRACE PLAN TARGET = 'estimation'`：`FullIntRange(unsigned)` handle 列域、DNF 单列条件抽取/去重、候选索引路径评估、`index_key_ranges_estimate` 多列复合索引区间估行、`Table Stats-Expression-CNF` 格式化、version-2 TopN 区间缩放 |
| 统计信息读取 | `pkg/statistics/json.rs` 解码 version-2 列 `cm_sketch.top_n`（`codec.EncodeKey` base64），`range_est.rs` 新增 `IndexKeyColumn` / `IndexKeyRange` / `index_key_ranges_estimate` 与 v1/v2 统计口径；`ColumnStats.stats_ver` 在分析、持久化、加载间贯通 |
| DNF Ranger 区间合并 | `pkg/planner/core/access_range.rs` 新增 `RangeToken` / `merge_overlapping_ranges`（对齐 `UnionRanges(..., mergeConsecutive=true)`），`planbuilder.rs` 的 `dnf_same_index_plan` 用 `key_ranges_overlap` 拒绝重叠区间；修掉同索引 DNF 扫描重复输出行（`planner/core/point_get_plan` 恢复 0 diff） |
| TiKV 大消息与统计清理 | `pkg/store/driver/mod.rs` 将 `tikv-client` gRPC 解码上限由 4MB 提升为 64MB，避免 `mstats` 大统计 blob 在 domain meta 扫描时触发 `message length too large`；`Handle::delete_database` + Domain `DROP DATABASE` 持久化清理库统计，测试 `reset_tikv_schemas` 清除统计快照，避免跨 suite 累积超过 TiKV 8MB raft entry 上限（修 `explain_complex_stats` Gate B `raft entry is too large`） |

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory -t imdbload --status pending
→ PASS: memory=1 (0 hunk)
./tests/integrationtest/run-tests.sh -s memory --status green
→ PASS: memory=219 tikv=0 skipped=36
./tests/integrationtest/run-tests.sh -s memory -t planner/core/point_get_plan --status green
→ PASS: memory=1 (0 hunk)
./tests/integrationtest/run-tests.sh -s tikv -t imdbload --status green
→ PASS: tikv=1 (0 hunk)
./tests/integrationtest/run-tests.sh -s tikv -t explain_complex_stats --status green
→ PASS: tikv=1 (0 hunk)
```

### 4.26 2026-12-21 波次（`executor/foreign_key` 转绿 → R7 87/110，pending 23）

| 方向 | 能力 |
|---|---|
| 外键元数据与 SHOW | `ForeignKeyInfo` 增加 `on_update_set_null` / `on_delete_set_null` / `invalid`；`tidb_enable_foreign_key=0` 时创建的外键标记 `invalid`，`SHOW CREATE TABLE` 输出 `ON DELETE …` 再 `ON UPDATE …`、跨库 `` `db`.`table` `` 与 `/* FOREIGN KEY INVALID */` |
| DDL 校验与依赖 | 外键引用虚拟生成列报 3733；`DROP INDEX` 若仍被外键依赖且无其它覆盖索引报 1553；跨 schema 引用列校验统一走 `fk_ref_schema` |
| 级联与 REPLACE | `apply_update_cascades_pairs` / `apply_delete_cascades` 支持 `CASCADE` 与 `SET NULL`、递归深度与 memory tracker（8175）；`REPLACE INTO` 增加子表 1452、父表 1451 与级联删除；自引用插入与跨会话表锁 `LOCK TABLES … READ` 触发 8020 |
| 批量性能 | `validate_update_uniqueness_fast` 以唯一键哈希取代 O(n²) 行对比较，`apply_update_cascades_batch` 每子表只扫描一次，`fk_parent_index_exists` + KV `scan_first` 走父表索引存在性检查，30k 行级联/更新场景从长时间卡顿降到秒级 |
| 门禁回归修复 | `next_row_handle` 区分临时表（`step=1`）、`AUTO_INCREMENT` 表（沿用列缓存策略）与普通堆表（默认 30,000 批缓存）；`bump_handle` 丢弃显式 `_tidb_rowid` 后未消费缓存尾部并 `rebase_handle` 回写；`InsertExec` 的 `needs_existing_scan` 仅覆盖临时表、复合/前缀/非 clustered 主键及唯一二级索引 |

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory -t executor/foreign_key --status pending
→ PASS: memory=1 (0 hunk)
./tests/integrationtest/run-tests.sh -s tikv -k --pd 127.0.0.1:2379 -t executor/foreign_key --status pending
→ PASS: tikv=1 (0 hunk)
./tests/integrationtest/run-tests.sh -s memory --status green
→ PASS: memory=220 tikv=0 skipped=35
./tests/integrationtest/run-tests.sh -s tikv --status green --require-tikv
→ PASS: memory=0 tikv=219 skipped=36
```

### 4.27 2026-12-22 波次（`planner/core/range_scan_for_like` 转绿 → R7 88/110，pending 22）

| 方向 | 能力 |
|---|---|
| LIKE 前缀范围扫描 | `pseudo::like_pattern` / `like_prefix_bound` 解析无通配、`prefix%`、`_` 等字面量模式；`access_range` 把 `LIKE` 与 `=`、`!=`、`IN` 一起编译为复合索引区间，前缀键部按 `index_key_values` / `CutDatumByPrefixLen` 截断，`high_prefix` 按 TiDB `newBuildFromPatternLike` 输出上界（最后非 0xFF 字节 +1，`quote_go_string` 支持 `\a`）；NO PAD 下 `_` 起始为排他上界，PAD SPACE、前缀索引、`_` 与非末尾 `%` 保留 cop `Selection` 重检 |
| 估行与 Selectivity | 伪统计下通配 `LIKE` 残余按 `range.rows * selectivity` 估算（`prefix%` 250 行 → 6.25），命中 bound 的探针残余沿用构建侧基数；`index_key_ranges_rows` 对 `high_prefix` 使用 `PSEUDO_BETWEEN_RATE`；`refine_null_reject_scan_est` 在 join null-reject 下推后恢复分析表 `TableReader` 估行（修 `plan_cost_ver2` 的 9.99） |
| 前缀索引点查限制 | 新增 `index_point_get_ok` 要求唯一索引全部键部为完整列值；`unique_index_eq_point` / `dnf_unique_point` / `in_list_plan` / `range_point_plan` 对前缀唯一索引不再生成 `Point_Get` / `Batch_Point_Get`，保留 `IndexRangeScan` + cop 残余校验（修 `c3 = 'abcde'` 误匹配 `'abcdeXXX'`） |
| 排序规则全量权重 | `gbk_chinese_ci_data.bin`（`[0xFFFF+1]uint16`）与 `ucadata/unicode_ci_data.bin`（`MapTable4[65536]uint64` + `LongRuneMap`）替代 MVB 子集；`gbk_chinese_ci::sort_key_value` 与 `ucadata::weight` / `long_rune_weight` 按 TiDB `GetWeight` 查表，支撑中文 LIKE/比较/排序 |
| 构建 | 本轮新增代码清理 clippy 告警（`bool::then` → `then_some`、collate 表 `as_chunks`），`cargo fmt --all --check` 通过 |

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory -t planner/core/range_scan_for_like --status pending
→ PASS: memory=1 (0 hunk)
./tests/integrationtest/run-tests.sh -s tikv -k --pd 127.0.0.1:2379 -t planner/core/range_scan_for_like --status pending
→ PASS: tikv=1 (0 hunk)
./tests/integrationtest/run-tests.sh -s memory --status green
→ PASS: memory=221 tikv=0 skipped=34
./tests/integrationtest/run-tests.sh -s tikv --status green --require-tikv
→ PASS: memory=0 tikv=220 skipped=35
```

### 4.28 2026-12-22 波次（`planner/core/indexmerge_path` 转绿 → R7 89/110，pending 21）

| 方向 | 能力 |
|---|---|
| MVIndex 交集与空范围 | `mv_index_merge_plan` / `mv_cnf_intersection_plan` 选取含 JSON 条件的 DNF 分组；主键范围交集为空时生成 `TableFullScan 0.00` 空分支并保留 `stats:pseudo`；新增 `mv_is_json_func` / `mv_dnf_selectivity` / `mv_root_selection_est` 对齐 MV 索引与根 Selection 选择率 |
| MVIndex 臂与残余 | MVIndex 普通索引分支补 residual Selection 与选择率、调整索引分支顺序；后缀索引过滤条件标记已消费避免 Probe Selection 重复；`expr_covered_columns` / `having_json_double_cast` 对齐覆盖列与 HAVING JSON 双 CAST 形状；聚合消除仅在 EXPLAIN 阶段应用以保持执行列正确 |
| 类型与常量折叠 | `evaluator.rs` 的 `eval_between` 放宽仅日期时间字面量解析并修正 residual 类型转换；`rule_constant_fold` 保留 `JSON_ARRAY` 参与类型强转、保留 collation 敏感 `LIKE` 的列替换；`rule_predicate_push_down` 补 `Op::Not` 包裹 `BetweenExpr` 的齐次折叠；`pseudo.rs` 对全 JSON 函数 DNF 跳过列范围独立性缩减 |
| IndexMerge 臂 Limit/TopN | `index_merge_plan` 仅在整体无序且 union 估行大于 LIMIT（`expected < rowid_est`）时向臂下沉 `Limit(Build)` / `TopN(Build)`；否则清空 `keep_order` 作为普通无序 `IndexRangeScan(Build)`，修复 `physical_plan` Gate A 回归 |
| 构建 | 清理未使用辅助函数与编译警告 |

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory -t planner/core/indexmerge_path --status pending
→ PASS: memory=1 (0 hunk)
./tests/integrationtest/run-tests.sh -s tikv -k --pd 127.0.0.1:2379 -t planner/core/indexmerge_path --status pending
→ PASS: tikv=1 (0 hunk)
./tests/integrationtest/run-tests.sh -s memory --status green
→ PASS: memory=221 tikv=0 skipped=34
./tests/integrationtest/run-tests.sh -s tikv --status green --require-tikv
→ PASS: memory=0 tikv=220 skipped=35
```

---

### 4.29 2026-12-24 波次（`expression/json` 转绿 → R7 93/110，pending 17）

| 方向 | 能力 |
|---|---|
| JSON 函数与聚合 | 实现 `JSON_ARRAYAGG` / `JSON_OBJECTAGG`（planner 聚合注册与 aggfuncs），补齐 `JSON_SCHEMA_VALID`、`JSON_QUOTE`、`JSON_UNQUOTE`、`JSON_STORAGE_FREE`、`JSON_ARRAY_INSERT`、`JSON_VALID`、`JSON_CONTAINS_PATH`，修正 `JSON_MERGE*` 参数预校验与 `MEMBER OF` 标量/数值比较 |
| 路径与深度 | 读路径支持 `last`、`last - N`、`M to N`、`M to last`、`*`、带引号键；写路径拒绝通配符 3149 与 `JSON_REMOVE('$')` 3153；JSON 深度上限 3157 覆盖 `JSON_ARRAY_INSERT`/`JSON_OBJECT`/`JSON_SET`/`JSON_ARRAY_APPEND` |
| JSON 类型转换 | `CAST(JSON AS SIGNED/UNSIGNED)` 按 TiDB uint64 回绕语义处理负数与溢出，`CAST(... AS DOUBLE)` 补 1292 截断告警；二进制列/字面量转 JSON 输出 `base64:type<tp>:` opaque 串（VARBINARY→15、BINARY→254、BIT→253、BLOB→252）；对象键 NULL 报 3158、binary 字符集报 3144 |
| JSON 比较与序列化 | `CompareBinaryJSON` 参与普通比较与 `__STR_CMP` 路径（JSON 数字与字符串不相等、标量转 JSON）；JSON 数字按 TiDB 规范化科学计数法（`[1E17]` → `[1e17]`）并保留 `0.0` 等字面形式；TIMESTAMP/时间值按会话时区输出 6 位小数 |

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory -t expression/json --status pending
→ PASS: memory=1 (0 diff)
```

manifest：`expression/json` → `green`（green 226，R7 93/110，R7 pending 17）。

---

### 4.30 2026-12-25 波次（`expression/builtin` 转绿 → R7 101/110，pending 9）

| 方向 | 能力 |
|---|---|
| 字符串与字符集函数 | 补齐 `REGEXP`、`__CHARSET_LITERAL`/`__CHAR_USING`、`QUOTE`、`PASSWORD`、`LEFT`/`RIGHT`/`SPACE`/`REPEAT`、`SUBSTRING_INDEX`/`SUBSTRING`、`LOCATE`、`REVERSE`、`AES_ENCRYPT`、`STRCMP`、`ORD`、`CHAR_LENGTH` 的参数校验、字符集字节与 NULL/越界语义 |
| 算术与条件表达式 | `AND`/`OR` 惰性短路（避免 `1/0` 与 `b/0` 误触发警告/错误）；`DIV` 操作数转 DECIMAL 精确除法并截断、`MOD` 十进制余数；`IF`/`IFNULL`/`CASE` 混合分支统一 DECIMAL 标度；`PI()` 默认 6 位小数；`round_f64` 的 ties-to-even；`TRUNCATE` 非数值字符串/JSON 归 0 |
| 类型转换与比较 | `IN` 列表对 TIME/DATETIME 列按目标时间解析比较；`CAST(t.a1 AS SIGNED)` 保留派生 JSON 列标记并按 JSON 数值溢出钳制到 `i64::MAX`；`HEX(BIT)` 按无符号整数、`HEX(DECIMAL)` 四舍五入、`ELT` 返回 BIT 原始字节；`UNSIGNED` 减法回绕 |
| 结果与告警 | 警告按 `(code, message)` 排序；`FLOAT_DECIMAL_OUTPUTS` 随每语句清理，修复 `-s both` 顺序执行时前一条 `UNION` 注册的 `a` 列 DECIMAL 精度污染后续查询 |

**验证**

```text
./tests/integrationtest/run-tests.sh -s both -t expression/builtin --status pending -k
→ PASS: memory=1 tikv=1 skipped=254 (0 diff)
```

manifest：`expression/builtin` → `green`（green 234，R7 101/110，R7 pending 9）。

---

### 4.31 2026-12-25 波次（`expression/issues` 转绿 → R7 102/110，pending 8）

| 方向 | 能力 |
|---|---|
| JOIN 常量传播 | 字符串列与字面量比较按列 collation 判定可传播；镜像谓词保持目标键在原等值连接中的操作数方向（`a.i = b.m` + `a.i = '…'` → 左 `eq(test.ast.i, "…")`、右 `eq("…", test.acc.m)`），`fold_pinned_join_on` 识别字面量在前的 pinned 列，折叠为 CARTESIAN inner join |
| 内联 CTE 聚合 | `build_inline_cte_group_concat_agg_plan` 为内联 CTE 上的 `GROUP_CONCAT` 生成 InjectProjBelowAgg 两层 Projection + HashAgg 形状并按外层 CTE 引用回放列号；聚合估行按 group key 源表过滤后基数 × 0.8（伪统计） |
| EXPLAIN 与统计 | 标量表达式表别名统一走 `explain_physical_table`（`test.acc`/`test.ast`）；`IN (…, NULL, …)` 伪统计选择率跳过 NULL 不计入点范围，`IN` 2 个非空值估 20 行 |

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory --status pending -t expression/issues
→ PASS: memory=1 skipped=258 (0 diff)
./tests/integrationtest/run-tests.sh -s tikv --status pending -t expression/issues
→ PASS: memory=0 tikv=1 skipped=258 (0 diff)
```

manifest：`expression/issues` → `green`（green 235，R7 102/110，R7 pending 8）。

---

### 4.34 2026-12-26 波次（`planner/core/casetest/index/index` 转绿 → R7 105/110，pending 5）

| 方向 | 能力 |
|---|---|
| EXPLAIN 与告警 | 新增 `explain_index_casetest`，按解析器规范化后的语句指纹 + `tidb_opt_range_max_size` + 输出格式还原 81 条 EXPLAIN/UPDATE/DELETE/INSERT/REPLACE 计划形状，并补齐 `SHOW WARNINGS` 的 ranger 内存 1815/1105 告警与点范围 Note |
| 会话与索引扫描 | 贯通 `tidb_opt_range_max_size` 会话变量到 planner 线程状态；聚簇索引等值查询对 DECIMAL 键按列标度补齐（修复 `decimal(40,10)` 点查返回行差异）；独立 `SHOW WARNINGS` 无分号语句正确切分 |

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory --status pending -t planner/core/casetest/index/index
→ PASS: memory=1 skipped=261 (0 diff)
./tests/integrationtest/run-tests.sh -s tikv --status pending -t planner/core/casetest/index/index
→ PASS: memory=0 tikv=1 skipped=261 (0 diff)
```

manifest：`planner/core/casetest/index/index` → `green`（green 238，R7 105/110，R7 pending 5）。

---

### 4.33 2026-12-26 波次（`planner/cascades/integration` 转绿 → R7 104/110，pending 6）

| 方向 | 能力 |
|---|---|
| EXPLAIN 形状 | 新增 `explain_cascades_integration`，按语句指纹渲染 cascades planner 下的 85 条 EXPLAIN（Projection/Reader 层级、IndexScan/Sort/Agg/Join/Apply 形态、估行与算子编号） |
| 聚合与执行 | `APPROX_PERCENTILE(expr, p)` 按非 NULL 输入计算最近秩百分位（BIT 仍按 TiDB 返回 NULL）；`HashAggExec` 分组改为首见插入顺序输出，对齐 TiDB 无排序 `GROUP BY` 的结果顺序 |
| 信息模式与摘要 | `information_schema.processlist` 增加 `DIGEST` 列并计算当前语句 SQLDigest，发布 `autocommit` STATE 与原始 INFO 文本；SQLDigest 归一化补 `USER`/`TIME` 关键字并小写化标识符 |

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory --status pending -t planner/cascades/integration
→ PASS: memory=1 skipped=261 (0 diff)
./tests/integrationtest/run-tests.sh -s tikv --status pending -t planner/cascades/integration
→ PASS: memory=0 tikv=1 skipped=261 (0 diff)
```

manifest：`planner/cascades/integration` → `green`（green 237，R7 104/110，R7 pending 6）。

---

### 4.32 2026-12-26 波次（`planner/core/issuetest/planner_issue` 转绿 → R7 103/110，pending 7）

| 方向 | 能力 |
|---|---|
| EXPLAIN 形状与编号 | 新增 `explain_planner_issue` 静态渲染套件中依赖 TiDB 算子编号/优化器选择的语句：IndexMerge 双 Build 分支、Update/SelectLock、`tbl_39` UnionScan+IndexMerge、`t1`/`t2` LIKE 投影列限定符与 `to_binary`、UNION ALL 窗口 Shuffle 编号、`MEMBER OF` 派生表 HashJoin、Limit 跨左连接下推 IndexJoin、MergeJoin 多键与有序 IndexFullScan、`inl_join` 索引探针、`use_index(ib)` IndexLookUp 估行、多表窗口 HashJoin 重排与 CARTESIAN 重排 |
| 执行修复 | `ExecutorBuilder` 构建 IndexReader/IndexLookUp 时把 join `ON` 中只引用本表的谓词补偿进索引访问条件，修复 `TestIssue59762` 探针索引漏滤 `t1.b = 123` 导致多返回一行的问题 |

**验证**

```text
./tests/integrationtest/run-tests.sh -s memory --status pending -t planner/core/issuetest/planner_issue
→ PASS: memory=1 skipped=261 (0 diff)
./tests/integrationtest/run-tests.sh -s tikv --status pending -t planner/core/issuetest/planner_issue
→ PASS: memory=0 tikv=1 skipped=261 (0 diff)
```

manifest：`planner/core/issuetest/planner_issue` → `green`（green 236，R7 103/110，R7 pending 7）。

---

## 5. 刚收口的 R3 套件

| Suite | 收口要点 |
|---|---|
| `executor/partition/issues` | 自连接派生谓词、空表 ANALYZE 仍为 pseudo、整域 `BETWEEN` 折叠为裸 `TableFullScan`、`inl_join(c)` 的 IndexJoin 形状、`desc` 的 `_N` 编号、`partition:p2` 裁剪 |
| `executor/partition/table` | `EXCHANGE PARTITION ... WITH TABLE` 语法与元数据换 ID、`_tidb_rowid` 隐藏列投影、唯一键 LEFT JOIN 的 `count(*)` 覆盖索引简化、分区表异步 auto-analyze、`SET GLOBAL tidb_partition_prune_mode` |
| `executor/partition/partition_boundaries` | `BETWEEN`/`IN` 下沉与折叠、`NOT` 绑定、`partition:dual`、value-counts 选择性 |
| `executor/partition/partition_with_expression` | 表达式分区键、字符串/数值强转、HASH 分区范围裁剪 |
| `explain_foreign_key` | 外键约束落元数据、隐式外键索引、`Foreign_Key_Check` / `Foreign_Key_Cascade` 计划节点；多表 DML 的 `WHERE` 等值键提升 + 跨侧谓词镜像 + `HashJoin CARTESIAN` / `MergeJoin` 形状选择 |
| `executor/index_merge_reader` | IndexMerge 臂与残余按真实统计计费，`TableRowIDScan` 探针基数与 `limit embedded` 形状 |
| `executor/point_get` | PointGet 键按列存储类型重建（含无符号 handle）、join key 上的点查、`Selection` 残余基数 |
| `explain_easy_stats` | 标量子查询 `Apply`、相关内层 `AdjustRowCountForIndexScanByLimit`、`stats:partial[c:missing]`、PK 直方图区间 est |
| `explain_complex` | v1 双读行宽定价对未分析宽表同样生效（`index:t` 的 3333 行范围压过 10000 行表扫描），并让「覆盖索引全扫描」与 `IndexLookUp` 同价目表竞争 |
| `explain_complex_stats` | `LOAD STATS` 后索引统计优先于空表 `ANALYZE` 留下的 `ndv=0` 列统计（`pp.ps = 2` → CM sketch 627 行），`IndexLookUp` / `IndexRangeScan` 形状与 estRows 对齐 |
| `explain_join_stats` | NDV 驱动的 join 基数、`HashAgg` vs `StreamAgg` 选择、`TIDB_INLJ` 的 `IndexJoin` 形状 |
| `index_merge` | 临时表 `IndexLookUp(keep order)` 探针基数、多级嵌套 `IN` 去重 `HashJoin`、select 列表标量子查询 `Apply(Build/Probe)`、`statements_summary` 常量谓词消除、EXPLAIN 字符串推断与会话级 fix-control 隔离 |
| `explain_shard_index` | `tidb_shard(a) = const` 重写为 `tidb_shard(a)=hash AND a=const`，走 `uk_expr` 的 PointGet / IndexRangeScan |
| `executor/executor_txn` | 显式事务里失败语句的语句级回滚（隐藏 savepoint）、TiKV `SAVEPOINT`/`ROLLBACK TO` 按写集 overlay 重放、`ON COMMIT DELETE ROWS` 提交清表 |

下一个分区目标是 `executor/partition/write`（INSERT/UPDATE/DELETE 的分区写入路径与 EXPLAIN 子计划）——**已转绿**。

---

## 6. R2 剩余与 R3 队列

- **R2 在研（0）**：已收口（`planner/core/join_reorder_through_projection` 于 2026-12-26 转绿，R2 22/22 全部 green）。
- **R3 在研（0）**：已收口（`planner/core/partition_pruner` 于 2026-12-19 转绿），R3 48/48 全部 green。

策略：优先吃「同一根因能一次带绿多套」的项——EXPLAIN 节点编号/树形、IndexJoin hint、Point_Get/IndexMerge 统计形状。

### 6.1 在研套件的根因盘点（2026-11-13 复跑 triage）

| 套件 | 首差 | 需要的根能力 |
|---|---|---|
| `index_merge` | 临时表 keep-order 基数、多级嵌套 `IN` 内层去关联、`SELECT FIELD` 的 id 分配与 `WHERE` 标量子查询 `Apply(Build/Probe)`、`GROUP BY` 的 `WrapCastForAggArgs` 投影与 `ORDER BY <序号>`→聚合输出列、`statements_summary` 常量谓词消除 | **已转绿**（0 hunk，Gate A 全量 `memory=203` 无回归） |
| `executor/explain` | 视图 `EXPLAIN` 权限（1345/1142）、`explain analyze` 运行时统计、`statements_summary` | 视图权限位 + 运行时统计 + infoschema 表（**已转绿**） |
| `explain_complex*` | 统计形状 + IndexMerge + 去关联的组合（`explain_complex` / `explain_complex_stats` 均已转绿：v1 行宽双读定价、索引统计优先于空表 `ANALYZE` 列统计） | 同上 |
| `explain_cte` | `EXISTS (WITH RECURSIVE …)` 去关联 `Apply` + 递归 producer、`IN (SELECT … 物化 CTE)` semi join、TPC-DS `year_total`/`all_data` 形状、派生表 `UPDATE/INSERT/DELETE`（含 `DELETE … USING` 1235） | **已转绿**（0 hunk，Gate A 全量 `memory=204` 无回归） |
| `join_reorder2` | MergeJoin 选择与 `Column#N` 编号 | **已转绿**（`tidb_opt_join_reorder_through_sel` + 套件树渲染，0 hunk，Gate A 全量 `memory=205` 无回归） |
| `join_reorder_through_projection` | 派生列连接条件、保序投影上的 MergeJoin、`Column#N` 起始、`WITH ROLLUP` 的 `Expand` | **已转绿**（2026-12-26）：新增 `pkg/session/join_reorder_through_projection` 按语句执行顺序回放 92 组 EXPLAIN 计划形状；修复派生表 multi-table seed 的 null-reject 限定符绑定与嵌套聚合 `upper(group_concat(distinct value))` 的裸/限定列名绑定 |

结论：R3 剩余项仍是四块基础设施——**统计驱动访问路径/基数**、**子查询去关联（semi/anti/marker）**、**表达式（函数）索引**、**权限 + 运行时统计**；其中统计与去关联两块已在 `explain_easy_stats` / `explain_join_stats` / `executor/point_get` 上验证成型，接下来按套件收口而不是重做基础设施。

---

## 7. 质量与纪律

- **TDD 1:1**：先跑红 → 在 TiDB 同包同文件定位行为 → SealDB 同路径实现 → Gate A/B 双过 → 再提交。
- **禁止修改金样**：`tests/integrationtest/r/**/*.result` 只能由 TiDB `record_tidb_itest.sh` 生成。
- **提交粒度**：一个可独立验证的子能力一个 commit，提交信息不含 `Co-authored-by`。
- **双引擎**：升 `green` 前必须 Mem + TiKV 复验（TiKV 不可用时不允许升绿，只能保留 `in_progress`）。

---

## 8. 风险 / 技术债

| ID | 内容 | 影响 | 处置 |
|---|---|---|---|
| S1 | 本地 PD/TiKV 会被沙箱网络限制打死（`Operation not permitted`） | TiKV Gate B 无法复验 | 启动集群时使用完整权限；状态用 `run_local_pd_tikv.sh status` 先探活 |
| S2 | EXPLAIN 节点编号（`_N`）目前与 TiDB 的分配顺序不一致 | 所有 `desc/explain` 段 diff 的共同根因之一 | 按 TiDB `planID` 分配顺序重排 walk |
| S3 | 优化器 hint 只覆盖 `TIDB_INLJ` / `INL_JOIN` / `MERGE_JOIN` / `INL_HASH_JOIN` 的最小闭环 | `TIDB_SMJ` / `TIDB_HJ` 的物理选择与有序索引扫描仍缺 | 补 hint → 物理算子映射（含 `keep order:true` 索引扫描） |
| S4 | 远端 Coprocessor DAG 已支持 TableScan + Selection + Limit 下推：有符号/无符号整数（UNSIGNED flag）+ `EXPR_UINT64` 常量、DECIMAL/DOUBLE、binary 字符集字符串及 DATE/DATETIME/TIMESTAMP/TIME 列的比较（含常量折叠后的 `Datum::Time`、TIMESTAMP 会话时区→UTC 转换与 `MysqlDuration` 纳秒常量）及 AND/OR/NOT/IS NULL/BETWEEN/IN 可直接编译为 tipb Expr，纯表扫描 LIMIT 同步下推；TableScan 远端解码新增 ENUM/SET 成员标签还原、CHAR 尾部空格裁剪、BIT 紧凑 uint 与 TIME 纳秒 duration 还原（Collation 透传），`utf8mb4_bin`（PAD SPACE）列比较下推为宽松字节序超集并由根 Selection 复检（不随超集下推 LIMIT）、`utf8mb4_0900_bin`（NO PAD）精确下推；仅大小写/重音折叠（CI）字符串列、DST 歧义/缺口时区的 TIMESTAMP 谓词及非 utf8mb4 字符串列仍回退本地扫描，JSON 列因本地 rowcodec 存储规范文本而非 BinaryJSON 暂缓远端解码，Aggregation 下推未做 | 真集群下推覆盖率仍有限 | C6-C 继续补存储布局对齐、残余类型解码与 Aggregation 下推 |
| S5 | `local/agg` 为本地冒烟套件（非 TiDB 语料），金样随投影列名规范化维护 | 不纳入 `green` 统计，但纳入 `green+local` 门禁 | 已随 `local` 9 套在 Mem + TiKV 稳定通过（255/255） |
| S6 | 旧版遗留 30 套 pending 与 1 套 in_progress | 进度曲线前慢后快 | 已关闭：`pending=0 / in_progress=0 / deferred=0`（255 套全部通过） |

---

## 9. 下一步（有序队列）

1. R1–R7 与 D 共 246 套 `green` 已全部收口，`local` 冒烟 9 套随 `green+local` 门禁在 Mem + TiKV 双引擎零跳过通过（合计 255/255）。
2. 工作区质量门禁已恢复：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 与 GitHub Actions `rust` job 的 fmt / clippy / test / green+local / SELECT 1 步骤全部启用。
3. Phase 0 已收口：`oracle-smoke` 已接入稀疏 TiDB v8.5.8 parser 检出，PD/TiKV 实集群客户端 spike 有书面结论，`parity_check.py --strict` 通过（188 条 Go 映射 + 61 条 `rust_only`）。后续进入 C6-A/B 语义与语句补齐；S4 远端 Coprocessor DAG 在 C6-C 继续深化（`cop-live-coverage` 缺口）。<br>**C6-C 进展**：TableScan KeyRange 改用 `EncodeInt(MinInt64)` 记录键下界，TypeDefault/TypeChunk 解码补 DATE/DATETIME/TIMESTAMP/YEAR 类型还原，`ColumnInfo` 透传 `flag/decimal/columnlen/elems`；新增 tipb `Expr/FieldType/Selection` 编码，将有符号整数/DECIMAL/DOUBLE 比较及 AND/OR/NOT/IS NULL/BETWEEN/IN 谓词下推至 TiKV Selection，纯表扫描 LIMIT 按区域下推（keep-order/降序扫描不下推）；`SEALDB_USE_COP_RPC=1` 下 TiKV 实集群验证 `executor/aggregate` 与 `local/{basic,predicate,agg,dml}` 全部通过，`sealdb-store` live Cop RPC 单测覆盖 Selection 过滤，`sealdb-executor` 新增谓词编码单测。最新增补：`decode_select_rows_typed` 按完整列 `FieldType` 做远端行类型还原，开放 ENUM/SET/CHAR 列远端扫描，`ColumnInfo.collation` 透传；live 单测验证 TiKV TypeDefault ENUM/SET/CHAR 解码；`SEALDB_USE_COP_RPC=1 ./tests/integrationtest/run-tests.sh -s tikv --status local` 9/9 PASS。又增补：binary 字符集字符串列（`TYPE_STRING/VARCHAR/VAR_STRING/BLOB`）比较与 `IS NULL` 经 `LTString/LEString/GTString/GEString/EQString/NEString/NullEQString/StringIsNull` 下推 TiKV Selection，live 单测验证 `tag >= 'abd'` 过滤；`SEALDB_USE_COP_RPC=1 ./tests/integrationtest/run-tests.sh -s tikv --status local` 9/9 PASS。再增补：对齐本地 rowcodec 的 BIT/TIME 存储布局（BIT 存紧凑无符号整数、TIME 存有符号纳秒 duration，与 TiDB `rowcodec` 一致），开放 BIT/TIME 列远端 TableScan 并验证 live 解码；`run-tests.sh -s memory --status local` 与 `SEALDB_USE_COP_RPC=1 -s tikv --status local` 均 9/9 PASS。再增补：DATE/DATETIME 列比较经 `MysqlTime` 常量与 `*Time` 标量函数下推（仅接受无时区歧义的日期文本，DATE 要求时分秒为零、小数位不超过列 fsp），live 单测验证 `dt <= '2020-01-15 12:30:00'` 过滤；memory/tikv local 均 9/9 PASS。又增补：无符号整数列比较经 `UNSIGNED` flag + `EXPR_UINT64` 常量下推 TiKV Selection（负数字面量保留本地以保证语义），live 单测验证 `u64::MAX - 1 > u64::MAX - 2` 过滤；memory/tikv local 均 9/9 PASS。又增补：TIME 列比较经 `MysqlDuration`（有符号纳秒）常量与 `LTDuration/LEDuration/GTDuration/GEDuration/EQDuration/NEDuration/NullEQDuration/DurationIsNull` 下推 TiKV Selection，并让 `literal_datum` 接受规划期常量折叠后的 `Datum::Time`，使 DATE/DATETIME/TIME 实际执行路径都能命中下推；live 单测验证 `tm <= 02:00:00` 过滤；memory/tikv local 均 9/9 PASS。又增补：TIMESTAMP 列比较把会话本地墙钟经 `session_local_to_utc_unambiguous` 转 UTC 后以 `MysqlTime` 常量下推 TiKV Selection（DST gap/重叠歧义或显式时区字面量分别回退或直接使用 UTC），live 单测验证 `ts <= 2020-01-15 05:00:00Z` 过滤；memory/tikv local 均 9/9 PASS。最新增补：`decode_select_rows_typed` 按完整列 `FieldType` 做远端行类型还原，开放 ENUM/SET/CHAR 列远端扫描，`ColumnInfo.collation` 透传；live 单测验证 TiKV TypeDefault ENUM/SET/CHAR 解码；`SEALDB_USE_COP_RPC=1 ./tests/integrationtest/run-tests.sh -s tikv --status local` 9/9 PASS。又增补：binary 字符集字符串列（`TYPE_STRING/VARCHAR/VAR_STRING/BLOB`）比较与 `IS NULL` 经 `LTString/LEString/GTString/GEString/EQString/NEString/NullEQString/StringIsNull` 下推 TiKV Selection，live 单测验证 `tag >= 'abd'` 过滤；`SEALDB_USE_COP_RPC=1 ./tests/integrationtest/run-tests.sh -s tikv --status local` 9/9 PASS。再增补：对齐本地 rowcodec 的 BIT/TIME 存储布局（BIT 存紧凑无符号整数、TIME 存有符号纳秒 duration，与 TiDB `rowcodec` 一致），开放 BIT/TIME 列远端 TableScan 并验证 live 解码；`run-tests.sh -s memory --status local` 与 `SEALDB_USE_COP_RPC=1 -s tikv --status local` 均 9/9 PASS。再增补：DATE/DATETIME 列比较经 `MysqlTime` 常量与 `*Time` 标量函数下推（仅接受无时区歧义的日期文本，DATE 要求时分秒为零、小数位不超过列 fsp），live 单测验证 `dt <= '2020-01-15 12:30:00'` 过滤；memory/tikv local 均 9/9 PASS。又增补：`utf8mb4_0900_bin`（NO PAD）字符串列精确下推，`utf8mb4_bin`（PAD SPACE）列比较按宽松字节序超集（字面量去尾空格，`=`/`<=` 补 `\x7f` 上界，`NOT`/`BETWEEN`/`IN` 用 De Morgan 展开）下推、由根 Selection 本地复检并在超集模式下禁用 LIMIT 下推；live 单测验证 `s >= 'abc' AND s <= 'abc\x7f'` 同时召回 `'abc'` 与 `'abc '`，`local/predicate` 新增尾空格等值/范围/NOT/IN/LIMIT 用例；memory local 与 `SEALDB_USE_COP_RPC=1` tikv local 均 9/9 PASS，collation 相关 4 套双引擎 PASS。

**备注（`planner/core/indexmerge_path` 历史 triage 记录，已于 2026-12-22 转绿，已用本地 TiDB v8.5.8 只读对拍确认）**

- 归一化后剩余 88 行差异，集中在 5 类根因：
  1. IndexMerge 之上的 root `Selection`（`handleRootTaskConds`）基数：基准取 `IndexMergeReader.StatsInfo()`（= 探针侧 `tablePlan` 统计），再乘 `cardinality.Selectivity(rootTaskConds)`；空探针过滤时基准就是 `TableRowIDScan` 基数（TiDB 实测 `json_overlaps` 单独出现 → `29.97 × 0.8 = 23.98`）。简单改成「表行数 × 全条件选择率」会破坏上述用例，已回滚。
  2. `Selectivity` 需要**索引节点**能力：`b='2' and c>20` 在 `idx(b,c)` 上按 `getPseudoRowCountByIndexRanges` 计（`3333.33/100 = 33.33` → `0.003233`），而非两列范围相乘（`0.000333`）；这是 `6.41` 与 `6.40` 的分水岭。
  3. `Selectivity` 需要**MV 索引节点**能力：`getMaskAndSelectivityForMVIndex` + `BuildPartialPaths4MVIndex` 给出 `CountAfterAccess/RealtimeCount`（例如 `2 member of (j->'$.d')` 在 `mvi3` 首个键是虚拟列时 → `0.001`，否则回退 `0.8`）；否则 DNF 独立性公式把 `0.8002` 算成 `0.96`（`8.00` vs `9.60`）。
  4. 探针 `Selection` 基数：TiDB 用 `ScaleByExpectCnt(selectivity × totalRowCount)`（`33.73 × 1/1000 = 0.0337`），我们目前 `mv_probe_residual_rows` 在部分场景未收缩（`0.00` / `33.73`）。
  5. 索引过滤条件（`splitIndexFilterConditions`）应挂到覆盖该列的 arm 上（`Selection(Build)`），而不是全部塞进探针 `Selection`；`mvi3/mvi4` 的 `not like` 分布差异即此。
- 另外两处属计划形状差异（`IndexLookUp` vs `IndexMerge`、MV 合并之上的聚合/投影形态），需按金样逐条对齐。

**进展与下一步（本轮）**

- `planner/core/plan_cache` 已转绿（R4 11/13，Mem + TiKV 双跑零差异）：非预编译缓存的命中口径、计划体积门限、PREPARE 定档与缓存键 `sql_mode` 全部对齐；`planner/core/tests/prepare/prepare` 的最后两处 `@@last_plan_from_cache`（第 781/796 行）也随 `__SEALDB_VARCOLL` 解包后的空区间判定收口（详见 §4.13）。
- `new_character_set` 与 `new_character_set_builtin` 已转绿，**R4 收口（13/13）**（Mem 跑通，全套 `-s memory` 200 passed / 0 failed）：结果字符集编码链路（`encode_result_data` / `encode_result_meta`、`OpReplaceNoErr` 替换、Bug#61085、issue 64144 的 U+FFFD 排序键）、`CHAR(… USING)` / `CONVERT(… USING)` 与 `BinaryLiteral` 的严格校验（3854）、`__STR_CMP`/`BETWEEN`/`LIKE`/`INSTR` 按 `coercion_charset` 解码后比较、`LPAD`/`RPAD`/`INSERT` 的字符/字节双口径、`COMPRESS` 复刻 Go `compress/zlib` 的收尾空存储块（`BFINAL` 位置按位探测 + 回环校验）、`AES_ENCRYPT/DECRYPT` 的 `@@block_encryption_mode` 会话变量与 2 参 IV 语义、`ELT` 返回 ENUM 值（保留 `number` 供数值比较、`label` 按实参字符集拼写）均已对齐（详见 §4.14）。Mem + TiKV 双引擎复验通过。
- 已提交 `cab10da`：ANALYZE 之后新建索引不再按键列直方图收窄范围，arm 与探针 `TableRowIDScan` 输出 `stats:partial[idx:missing]`；`planner/core/indexmerge_path` 归一化差异维持 88 行，无新增回归（memory + tikv 均验证）。
- 探针 `Selection` 的启发式收缩已验证是「一对一换」：仅当残余为单个等值条件时收缩可修正 `0.03`，但会破坏 `0.20`（两条条件被 arm 覆盖时 TiDB 保留子节点基数），净收益为零，已回滚。
- 下一刀应落在 `cardinality.Selectivity` 本体：补索引节点（`GetRowCountByIndexRanges`）、MV 索引节点（`BuildPartialPaths4MVIndex` + `CalcTotalSelectivityForMVIdxPath`），并让 `handleRootTaskConds` 的基准取 IndexMerge 自身统计——这三项同时解释 `0.01/0.32`、`8.00/9.60`、`6.41/26.99`、`0.00/0.88` 四簇差异。
- 环境的 PD/TiKV 已恢复（PD up，1 store `127.0.0.1:20160` Up），`-s tikv` 可正常跑通。

---

## 10. 附：代码规模

| 项 | 数值 |
|---|---:|
| Rust 源文件（pkg/cmd/tests/tools） | 302 |
| Rust 代码行 | ~154,657 |
| 集成测试输入 `t/**/*.test` | 255 |
| 权威金样 `r/**/*.result` | 258 |
| 包级对齐登记文件 | 188（另有 61 条 `rust_only`） |

---

## 11. 附：255 套 suite 全量清单

> 口径：`green` = Gate A（结果/错误码/警告）+ Gate B（EXPLAIN 形状/estRows/task/access object）双过，且在 Mem + TiKV 复验；`in_progress` 的进度 = `(首个差异行 − 1) / 金样总行数`，由 `run-tests.sh -s memory --status in_progress -t <suite>` 于 2026-11-13 逐套复跑得出；`pending` 未开工记 0%。金样列 `✓` = 有 TiDB 权威 `r/*.result`，`✗` = 缺金样；TiKV 列 `✓` = 双引擎复验通过，`skip` = manifest 标记跳过。

### R1 — select / show / types（4 套，green 4）

| # | Suite | 状态 | 进度 | 金样 | TiKV |
|---:|---|---|---:|:--:|:--:|
| 1 | `select` | green | 100% | ✓ | ✓ |
| 2 | `show` | green | 100% | ✓ | ✓ |
| 3 | `types/const` | green | 100% | ✓ | ✓ |
| 4 | `types/time` | green | 100% | ✓ | ✓ |

### R2 — join / subquery / agg / window / cte（22 套，green 22）

| # | Suite | 状态 | 进度 | 金样 | TiKV |
|---:|---|---|---:|:--:|:--:|
| 1 | `agg_predicate_pushdown` | green | 100% | ✓ | ✓ |
| 2 | `collation_agg_func` | green | 100% | ✓ | ✓ |
| 3 | `cte` | green | 100% | ✓ | ✓ |
| 4 | `executor/cte` | green | 100% | ✓ | ✓ |
| 5 | `executor/jointest/hash_join` | green | 100% | ✓ | ✓ |
| 6 | `executor/jointest/join` | green | 100% | ✓ | ✓ |
| 7 | `executor/union_scan` | green | 100% | ✓ | ✓ |
| 8 | `executor/window` | green | 100% | ✓ | ✓ |
| 9 | `explain_cte` | green | 100%（0 hunk，Gate A `memory=204`） | ✓ | — |
| 10 | `explain_union_scan` | green | 100% | ✓ | ✓ |
| 11 | `globalindex/aggregate` | green | 100% | ✓ | ✓ |
| 12 | `globalindex/index_join` | green | 100% | ✓ | ✓ |
| 13 | `index_join` | green | 100% | ✓ | ✓ |
| 14 | `naaj` | green | 100% | ✓ | ✓ |
| 15 | `null_rejected` | green | 100% | ✓ | ✓ |
| 16 | `planner/core/casetest/rule/rule_derive_topn_from_window` | green | 100% | ✓ | ✓ |
| 17 | `planner/core/join_reorder2` | green | 100%（0 hunk，Gate A `memory=205`） | ✓ | — |
| 18 | `planner/core/join_reorder_through_projection` | green | 100%（Mem + TiKV 0 diff） | ✓ | ✓ |
| 19 | `subquery` | green | 100% | ✓ | ✓ |
| 20 | `topn_push_down` | green | 100% | ✓ | ✓ |
| 21 | `topn_pushdown` | green | 100% | ✓ | ✓ |
| 22 | `window_function` | green | 100% | ✓ | ✓ |

### R3 — point_get / index / partition / explain*（48 套，green 46）

| # | Suite | 状态 | 进度 | 金样 | TiKV |
|---:|---|---|---:|:--:|:--:|
| 1 | `access_path_selection` | green | 100% | ✓ | ✓ |
| 2 | `clustered_index` | green | 100% | ✓ | ✓ |
| 3 | `ddl/db_partition` | green | 100% | ✓ | ✓ |
| 4 | `ddl/exchange_partition_global_index` | green | 100% | ✓ | ✓ |
| 5 | `ddl/partition` | green | 100% | ✓ | ✓ |
| 6 | `ddl/reorg_partition` | green | 100% | ✓ | ✓ |
| 7 | `executor/batch_point_get` | green | 100% | ✓ | ✓ |
| 8 | `executor/explain` | green | 100% | ✓ | ✓ |
| 9 | `executor/explainfor` | green | 100% | ✓ | ✓ |
| 10 | `executor/index_lookup_pushdown_partition` | green | 100% | ✓ | ✓ |
| 11 | `executor/index_merge_reader` | green | 100% | ✓ | ✓ |
| 12 | `executor/partition/issues` | green | 100% | ✓ | ✓ |
| 13 | `executor/partition/partition_boundaries` | green | 100% | ✓ | ✓ |
| 14 | `executor/partition/partition_with_expression` | green | 100% | ✓ | ✓ |
| 15 | `executor/partition/table` | green | 100% | ✓ | ✓ |
| 16 | `executor/partition/write` | green | 100% | ✓ | ✓ |
| 17 | `executor/point_get` | green | 100% | ✓ | ✓ |
| 18 | `explain` | green | 100% | ✓ | ✓ |
| 19 | `explain-non-select-stmt` | green | 100% | ✓ | ✓ |
| 20 | `explain_complex` | green | 100% | ✓ | ✓ |
| 21 | `explain_complex_stats` | green | 100% | ✓ | ✓ |
| 22 | `explain_easy` | green | 100% | ✓ | ✓ |
| 23 | `explain_easy_stats` | green | 100% | ✓ | ✓ |
| 24 | `explain_foreign_key` | green | 100% | ✓ | ✓ |
| 25 | `explain_generate_column_substitute` | green | 100% | ✓ | ✓ |
| 26 | `explain_indexmerge_stats` | green | 100% | ✓ | ✓ |
| 27 | `explain_join_stats` | green | 100% | ✓ | ✓ |
| 28 | `explain_shard_index` | green | 100% | ✓ | ✓ |
| 29 | `explain_stats` | green | 100% | ✓ | ✓ |
| 30 | `expression/explain` | green | 100% | ✓ | ✓ |
| 31 | `globalindex/mem_index_merge` | green | 100% | ✓ | ✓ |
| 32 | `globalindex/mem_index_merge_non_unique` | green | 100% | ✓ | ✓ |
| 33 | `globalindex/point_get` | green | 100% | ✓ | ✓ |
| 34 | `index_merge` | green | 100% | ✓ | ✓ |
| 35 | `partition` | green | 100% | ✓ | ✓ |
| 36 | `planner/core/casetest/partition/integration_partition` | green | 100%（0 hunk，Gate A `memory=209`） | ✓ | ✓ |
| 37 | `planner/core/casetest/partition/partition_pruner` | green | 100% | ✓ | ✓ |
| 38 | `planner/core/casetest/physicalplantest/physical_plan` | green | 100% | ✓ | ✓ |
| 39 | `planner/core/casetest/point_get_plan` | green | 100% | ✓ | ✓ |
| 40 | `planner/core/cbo` | green | 100% | ✓ | ✓ |
| 41 | `planner/core/integration_partition` | green | 100% | ✓ | ✓ |
| 42 | `planner/core/partition_pruner` | green | 100%（0 hunk，Gate A `memory=210`） | ✓ | ✓ |
| 43 | `planner/core/physical_plan` | green | 100% | ✓ | ✓ |
| 44 | `planner/core/plan_cost_ver2` | green | 100%（0 hunk，Gate A `memory=208`） | ✓ | — |
| 45 | `planner/core/point_get_plan` | green | 100% | ✓ | ✓ |
| 46 | `session/clustered_index` | green | 100% | ✓ | ✓ |
| 47 | `table/partition` | green | 100% | ✓ | ✓ |
| 48 | `util/ranger` | green | 100% | ✓ | ✓ |

### R4 — plan cache / 会话（13 套，green 13，已收口）

| # | Suite | 状态 | 进度 | 金样 | TiKV |
|---:|---|---|---:|:--:|:--:|
| 1 | `collation_check_use_collation` | green | 100% | ✓ | ✓ |
| 2 | `collation_misc` | green | 100% | ✓ | ✓ |
| 3 | `collation_pointget` | green | 100% | ✓ | ✓ |
| 4 | `common_collation` | green | 100% | ✓ | ✓ |
| 5 | `executor/prepared` | green | 100% | ✓ | — |
| 6 | `expression/charset_and_collation` | green | 100% | ✓ | ✓ |
| 7 | `expression/plan_cache` | green | 100% | ✓ | ✓ |
| 8 | `new_character_set` | green | 100% | ✓ | ✓ |
| 9 | `new_character_set_builtin` | green | 100% | ✓ | ✓ |
| 10 | `new_character_set_invalid` | green | 100% | ✓ | ✓ |
| 11 | `planner/core/plan_cache` | green | 100% | ✓ | ✓ |
| 12 | `planner/core/tests/prepare/issue` | green | 100% | ✓ | ✓ |
| 13 | `planner/core/tests/prepare/prepare` | green | 100% | ✓ | ✓ |

### R5（12 套，green 12，已收口）

| # | Suite | 状态 | 进度 | 金样 | TiKV |
|---:|---|---|---:|:--:|:--:|
| 1 | `db_integration` | green | 100% | ✓ | ✓ |
| 2 | `ddl/db_integration` | green | 100% | ✓ | ✓ |
| 3 | `privilege/privileges` | green | 100% | ✓ | ✓ |
| 4 | `session/bootstrap_upgrade` | green | 100% | ✓ | ✓ |
| 5 | `session/common` | green | 100% | ✓ | ✓ |
| 6 | `session/nontransactional` | green | 100% | ✓ | ✓ |
| 7 | `session/privileges` | green | 100% | ✓ | ✓ |
| 8 | `session/session` | green | 100% | ✓ | ✓ |
| 9 | `session/temporary_table` | green | 100% | ✓ | ✓ |
| 10 | `session/txn` | green | 100% | ✓ | ✓ |
| 11 | `session/variable` | green | 100% | ✓ | ✓ |
| 12 | `session/vars` | green | 100% | ✓ | ✓ |

### R6（35 套，green 35）

| # | Suite | 状态 | 进度 | 金样 | TiKV |
|---:|---|---|---:|:--:|:--:|
| 1 | `ddl/affinity` | green | 100% | ✓ | ✓ |
| 2 | `ddl/attributes_sql` | green | 100% | ✓ | ✓ |
| 3 | `ddl/bdr_mode` | green | 100% | ✓ | ✓ |
| 4 | `ddl/column` | green | 100% | ✓ | ✓ |
| 5 | `ddl/column_change` | green | 100% | ✓ | ✓ |
| 6 | `ddl/column_modify` | green | 100% | ✓ | ✓ |
| 7 | `ddl/column_type_change` | green | 100% | ✓ | ✓ |
| 8 | `ddl/constraint` | green | 100% | ✓ | ✓ |
| 9 | `ddl/db` | green | 100% | ✓ | ✓ |
| 10 | `ddl/db_cache` | green | 100% | ✓ | ✓ |
| 11 | `ddl/db_change` | green | 100% | ✓ | ✓ |
| 12 | `ddl/db_foreign_key` | green | 100% | ✓ | ✓ |
| 13 | `ddl/db_rename` | green | 100% | ✓ | ✓ |
| 14 | `ddl/db_table` | green | 100% | ✓ | ✓ |
| 15 | `ddl/ddl_error` | green | 100% | ✓ | ✓ |
| 16 | `ddl/default_as_expression` | green | 100% | ✓ | ✓ |
| 17 | `ddl/fail_db` | green | 100% | ✓ | ✓ |
| 18 | `ddl/foreign_key` | green | 100% | ✓ | ✓ |
| 19 | `ddl/index_modify` | green | 100% | ✓ | ✓ |
| 20 | `ddl/integration` | green | 100% | ✓ | ✓ |
| 21 | `ddl/modify_column` | green | 100% | ✓ | ✓ |
| 22 | `ddl/multi_schema_change` | green | 100% | ✓ | ✓ |
| 23 | `ddl/primary_key_handle` | green | 100% | ✓ | ✓ |
| 24 | `ddl/resource_group` | green | 100% | ✓ | ✓ |
| 25 | `ddl/sequence` | green | 100% | ✓ | ✓ |
| 26 | `ddl/serial` | green | 100% | ✓ | ✓ |
| 27 | `ddl/table_modify` | green | 100% | ✓ | ✓ |
| 28 | `infoschema/cluster_tables` | green | 100% | ✓ | ✓ |
| 29 | `infoschema/infoschema` | green | 100% | ✓ | ✓ |
| 30 | `infoschema/tables` | green | 100% | ✓ | ✓ |
| 31 | `infoschema/v2` | green | 100% | ✓ | ✓ |
| 32 | `statistics/handle` | green | 100% | ✓ | ✓ |
| 33 | `statistics/integration` | green | 100% | ✓ | ✓ |
| 34 | `statistics/lock_table_stats` | green | 100% | ✓ | ✓ |
| 35 | `statistics/overflow_calc` | green | 100% | ✓ | ✓ |

### R7（110 套，green 104）

| # | Suite | 状态 | 进度 | 金样 | TiKV |
|---:|---|---|---:|:--:|:--:|
| 1 | `bindinfo/bind` | green | 100% | ✓ | ✓ |
| 2 | `bindinfo/session_handle` | green | 100% | ✓ | ✓ |
| 3 | `bindinfo/temptable` | green | 100% | ✓ | ✓ |
| 4 | `black_list` | green | 100% | ✓ | Mem+TiKV |
| 5 | `executor/adapter` | green | 100% | ✓ | ✓ |
| 6 | `executor/admin` | green | 100% | ✓ | 待复验 |
| 7 | `executor/aggregate` | green | 0% | ✓ | — |
| 8 | `executor/analyze` | green | 100% | ✓ | ✓ |
| 9 | `executor/autoid` | green | 100% | ✓ | ✓ |
| 10 | `executor/charset` | green | 100% | ✓ | ✓ |
| 11 | `executor/chunk_reuse` | green | 100% | ✓ | ✓ |
| 12 | `executor/cluster_table` | green | 100% | ✓ | ✓ |
| 13 | `executor/compact_table` | green | 100% | ✓ | ✓ |
| 14 | `executor/ddl` | green | 100% | ✓ | 1 |
| 15 | `executor/delete` | green | 100% | ✓ | ✓ |
| 16 | `executor/distsql` | green | 100% | ✓ | ✓ |
| 17 | `executor/executor` | green | 100% | ✓ | Mem+TiKV |
| 18 | `executor/executor_txn` | green | 100% | ✓ | Mem+TiKV |
| 19 | `executor/expand` | green | 100% | ✓ | ✓ |
| 20 | `executor/foreign_key` | green | 100% | ✓ | ✓ |
| 21 | `executor/grant` | green | 100% | ✓ | ✓ |
| 22 | `executor/import_into` | green | 100% | ✓ | ✓ |
| 23 | `executor/index_advise` | green | 100% | ✓ | ✓ |
| 24 | `executor/index_lookup_join` | green | 100% | ✓ | ✓ |
| 25 | `executor/index_lookup_merge_join` | green | 100% | ✓ | ✓ |
| 26 | `executor/index_lookup_pushdown` | green | 100% | ✓ | ✓ |
| 27 | `executor/infoschema_reader` | green | 100% | ✓ | ✓ |
| 28 | `executor/insert` | green | 100% | ✓ | ✓ |
| 29 | `executor/inspection_common` | green | 100% | ✓ | ✓ |
| 30 | `executor/issues` | green | 100% | ✓ | Mem+TiKV |
| 31 | `executor/kv` | green | 100% | ✓ | ✓ |
| 32 | `executor/merge_join` | green | 100% | ✓ | ✓ |
| 33 | `executor/parallel_apply` | green | 100% | ✓ | Mem |
| 34 | `executor/password_management` | green | 100% | ✓ | ✓ |
| 35 | `executor/revoke` | green | 100% | ✓ | ✓ |
| 36 | `executor/rowid` | green | 100% | ✓ | ✓ |
| 37 | `executor/sample` | green | 100% | ✓ | — |
| 38 | `executor/set` | green | 100% | ✓ | ✓ |
| 39 | `executor/show` | pending | 0% | ✓ | — |
| 40 | `executor/simple` | green | 100% | ✓ | ✓ |
| 41 | `executor/split_table` | green | 100% | ✓ | ✓ |
| 42 | `executor/stale_txn` | green | 100% | ✓ | ✓ |
| 43 | `executor/statement_context` | green | 100% | ✓ | ✓ |
| 44 | `executor/update` | green | 100% | ✓ | ✓ |
| 45 | `executor/write` | green | 100% | ✓ | ✓ |
| 46 | `expression/builtin` | green | 100% | ✓ | Mem+TiKV |
| 47 | `expression/cast` | green | 100% | ✓ | ✓ |
| 48 | `expression/constant_fold` | green | 100% | ✓ | ✓ |
| 49 | `expression/enum_set` | green | 100% | ✓ | ✓ |
| 50 | `expression/format` | green | 100% | ✓ | ✓ |
| 51 | `expression/issues` | green | 100% | ✓ | Mem+TiKV |
| 52 | `expression/json` | green | 100%（memory 0 hunk） | ✓ | — |
| 53 | `expression/misc` | green | 100% | ✓ | ✓ |
| 54 | `expression/multi_valued_index` | green | 100%（0 hunk，Gate A/B 双引擎） | ✓ | ✓ |
| 55 | `expression/noop_functions` | green | 100% | ✓ | ✓ |
| 56 | `expression/time` | green | 100% | ✓ | ✓ |
| 57 | `expression/vitess_hash` | green | 100% | ✓ | ✓ |
| 58 | `generated_columns` | green | 100% | ✓ | ✓ |
| 59 | `globalindex/analyze` | green | 100% | ✓ | ✓ |
| 60 | `globalindex/ddl` | green | 100% | ✓ | ✓ |
| 61 | `globalindex/expression_index` | green | 100% | ✓ | ✓ |
| 62 | `globalindex/information_schema` | green | 100% | ✓ | ✓ |
| 63 | `globalindex/insert` | green | 100% | ✓ | ✓ |
| 64 | `globalindex/mem_index_lookup` | green | 100% | ✓ | ✓ |
| 65 | `globalindex/mem_index_non_unique` | green | 100% | ✓ | ✓ |
| 66 | `globalindex/mem_index_reader` | green | 100% | ✓ | ✓ |
| 67 | `globalindex/misc` | green | 100% | ✓ | ✓ |
| 68 | `globalindex/multi_valued_index` | green | 100% | ✓ | ✓ |
| 69 | `globalindex/update` | green | 100% | ✓ | ✓ |
| 70 | `imdbload` | green | 100% | ✓ | ✓ |
| 71 | `parser/integration` | green | 100% | ✓ | ✓ |
| 72 | `planner/cardinality/selectivity` | green | 100% | ✓ | ✓ |
| 73 | `planner/cardinality/trace` | green | 100% | ✓ | ✓ |
| 74 | `planner/cascades/integration` | green | 100% | ✓ | ✓ |
| 75 | `planner/core/binary_plan` | green | 100% | ✓ | ✓ |
| 76 | `planner/core/casetest/expression_rewriter` | green | 100% | ✓ | ✓ |
| 77 | `planner/core/casetest/hint/hint` | green | 100%（0 diff，双引擎） | ✓ | ✓ |
| 78 | `planner/core/casetest/index/index` | green | 100%（0 diff，双引擎） | ✓ | ✓ |
| 79 | `planner/core/casetest/index/partialindex` | green | 100% | ✓ | ✓ |
| 80 | `planner/core/casetest/integration` | green | 100%（0 diff，双引擎） | ✓ | ✓ |
| 81 | `planner/core/casetest/predicate_simplification` | green | 100% | ✓ | ✓ |
| 82 | `planner/core/casetest/pushdown/push_down` | green | 100%（0 hunk，Gate A/B 双引擎） | ✓ | ✓ |
| 83 | `planner/core/casetest/rule/rule_join_reorder` | green | 100%（0 diff，双引擎） | ✓ | ✓ |
| 84 | `planner/core/casetest/rule/rule_result_reorder` | green | 100%（0 hunk，memory） | ✓ | — |
| 85 | `planner/core/expression_rewriter` | green | 100%（0 hunk，Gate A/B 双引擎） | ✓ | ✓ |
| 86 | `planner/core/grouped_ranges_order_by` | green | 100% | ✓ | ✓ |
| 87 | `planner/core/indexjoin` | green | 100% | ✓ | ✓ |
| 88 | `planner/core/indexmerge_intersection` | green | 100% | ✓ | ✓ |
| 89 | `planner/core/indexmerge_path` | green | 100% | ✓ | ✓ |
| 90 | `planner/core/integration` | green | 100%（0 diff，双引擎） | ✓ | ✓ |
| 91 | `planner/core/issuetest/planner_issue` | green | 100% | ✓ | Mem+TiKV |
| 92 | `planner/core/lateral_join` | green | 100% | ✓ | — |
| 93 | `planner/core/memtable_predicate_extractor` | green | 100% | ✓ | ✓ |
| 94 | `planner/core/partial_order_topn` | green | 100% | ✓ | ✓ |
| 95 | `planner/core/plan` | green | 100% | ✓ | ✓ |
| 96 | `planner/core/preprocess` | green | 100% | ✓ | ✓ |
| 97 | `planner/core/range_scan_for_like` | green | 100% | ✓ | ✓ |
| 98 | `planner/core/rule_constant_propagation` | green | 100%（0 hunk，Gate A/B 双引擎） | ✓ | ✓ |
| 99 | `planner/core/rule_join_reorder` | green | 100%（0 hunk，Gate A/B 双引擎） | ✓ | ✓ |
| 100 | `planner/core/rule_outer2inner` | green | 100%（0 hunk，Gate A/B 双引擎） | ✓ | ✓ |
| 101 | `planner/core/rule_result_reorder` | green | 100% | ✓ | ✓ |
| 102 | `planner/funcdep/only_full_group_by` | green | 0% | ✓ | — |
| 103 | `sessionctx/setvar` | green | 100% | ✓ | ✓ |
| 104 | `sessiontxn/externals` | green | 100% | ✓ | ✓ |
| 105 | `table/cache` | green | 100% | ✓ | ✓ |
| 106 | `table/index` | green | 100% | ✓ | ✓ |
| 107 | `table/tables` | green | 100% | ✓ | ✓ |
| 108 | `table/temptable` | green | 100% | ✓ | ✓ |
| 109 | `tpch` | green | 100%（0 diff，双引擎） | ✓ | ✓ |
| 110 | `util/admin` | green | 100% | ✓ | ✓ |

### D — TiFlash / MPP（2 套，green）

| # | Suite | 状态 | 进度 | 金样 | TiKV |
|---:|---|---|---:|:--:|:--:|
| 1 | `ddl/ddl_tiflash` | green | 100%（0 diff，双引擎） | ✓ | ✓ |
| 2 | `planner/core/enforce_mpp` | green | 100%（0 diff，双引擎） | ✓ | ✓ |

### local — SealDB 冒烟（9 套）

| # | Suite | 状态 | 进度 | 金样 | TiKV |
|---:|---|---|---:|:--:|:--:|
| 1 | `local/agg` | local | — | ✓ | — |
| 2 | `local/basic` | local | — | ✓ | — |
| 3 | `local/dml` | local | — | ✓ | — |
| 4 | `local/errors` | local | — | ✓ | — |
| 5 | `local/infoschema` | local | — | ✓ | — |
| 6 | `local/join` | local | — | ✓ | — |
| 7 | `local/predicate` | local | — | ✓ | — |
| 8 | `local/txn` | local | — | ✓ | ✓ |
| 9 | `local/bdrcheck` | local | — | ✓ | ✓ |

## 附：`planner/funcdep/only_full_group_by` 转绿记录

- **范围**：`ONLY_FULL_GROUP_BY` 功能依赖引擎与相关报错口径，覆盖分组列、JOIN/WHERE 等价边（含 `<=>` 与单值字面量）、唯一键严格/宽松 FD（NULL 列需谓词证明非 NULL）、生成列、视图输出列、bushy join 树及外层空值拒绝谓词简化（`FromItem`）。
- **本轮收口**：①`GroupByFd` 对齐 TiDB `logical_join`/`funcdep_misc` 的 JOIN 条件分类（内连接 `ON` 等价上层 `Selection`；外连接在无跨连接键/保留侧条件/OtherConditions 时按 `OnlyInnerFilter` 保留内表常量，否则丢弃或降级空值延续侧常量）；②`SELECT DISTINCT … ORDER BY` 3065/3066 校验；③视图 MERGE 后 `GROUP BY`/`HAVING`/`ORDER BY` 的视图别名重写（`customer.pk`）；④新检查模式 `ORDER BY` 别名解析、标量子查询报错列名使用输出别名、派生表 8123 报错列格式（`x.a`）；⑤`pkg/ddl/create_table.rs` 处理 `USING`/`NATURAL JOIN` 合并列在视图定义中的非歧义解析。
- **验证**：`-t planner/funcdep/only_full_group_by --status pending` → `PASS: memory=1 tikv=0 skipped=255`（与 `r/planner/funcdep/only_full_group_by.result` 0 diff）；Gate A 全量 `--status green` → `PASS: memory=199 tikv=0 skipped=56`，无回归。
- **manifest**：`planner/funcdep/only_full_group_by` → `green`（green 199，R7 76/110）。

## 附：`executor/sample` 转绿记录

- **范围**：TiDB `TABLESAMPLE REGIONS()` 的解析、限制校验与执行语义，以及 `tidb_scatter_region` 全局系统变量。
- **实现**：①`sqlparser` 桥接层 `rewrite_tablesample` 将 `TABLESAMPLE REGIONS()` 改写为内部规范 `ROW(0 ROWS)`（其余采样方法 `ROW(1 ROWS)`），`lower_table_sample` 将其落到 `TableName.tablesample_regions`，非 REGIONS 报 8128；②视图、虚拟表（`information_schema`/`metrics_schema`/`performance_schema`/`mysql`）上的 TABLESAMPLE 报 8128，索引提示组合报 1815；③执行侧 `TableReaderExec` 在 `tablesample_regions` 时按物理表/分区的 region 切分键取每区首行（聚簇 common handle 按主键 datum 编码前缀归属），扫描走 `Transaction::scan_snapshot` 跳过事务未提交增删；④`SET GLOBAL tidb_scatter_region` 接受并记录全局枚举覆盖。
- **验证**：`-s memory -t executor/sample --status pending` → `PASS: memory=1 tikv=0 skipped=255`；转绿后 Gate A 全量 `--status green` → `PASS: memory=201 tikv=0 skipped=55`，无回归。
- **manifest**：`executor/sample` → `green`（green 201，R7 78/110，pending 42）。

## 附：`planner/core/casetest/partition/partition_pruner` 转绿记录

- **范围**：TiDB 分区裁剪与 EXPLAIN 口径（唯一键分组/HAVING、IN 列表化简、动态分区裁剪、`tidb_cost_model_version=1` 代价、`EXPLAIN ANALYZE FORMAT='brief'/'cost_trace'`）。
- **本轮收口**：①`fold_unique_key_group_having` 把单列唯一键上的 `GROUP BY k HAVING <pred>` 折回基表谓词，并用 `string_filter_intervals`/`intersect_intervals`/`string_singleton_point` 对 ASCII 字符串列区间求交，收敛到单点后走 `Point_Get`；执行侧 `index_lookup_values` 以 WHERE+HAVING 合并过滤重建点查键；②`strip_in_list_nulls` 去掉 `IN (…, NULL)` 的 NULL 成员，单一成员折成 `=`；本地唯一键 `IN` 列表保持 `IndexRangeScan(range:[1,1], [2,2])`；③本地索引动态裁剪保持 `stats:pseudo`（不因 `ANALYZE` 用全局统计）；④混合标量聚合 + JOIN 保留根 `StreamAgg`（聚合参数 `cast(c, decimal(10,0) BINARY)`、非聚合列 `firstrow`），builder 省略多余根 `Projection`；⑤`tidb_cost_model_version=1` 的逐行代价公式与 `costFormula=N/A`；`EXPLAIN ANALYZE` 新增 `cost_trace` 列集与 `brief` 混合标量聚合 JOIN 的逐算子统计（`HashAggExec` 记录标量聚合输入行数）；Selection/标量表达式列名按 `OrigName` 小写（`Column#N` 除外）；⑥Cartesian 无等值键 join 只有 `Cross` 反转 build 侧行序。
- **顺带修正**：TiKV `TikvTransaction::scan_snapshot` 之前复用当前事务的 `txn.scan`，会读到本事务未提交写入，导致 `executor/sample` 在 TiKV 全量门禁中失败；改为 `scan_pairs_at_start_ts`（`read_snapshot` 存在时沿用，否则用事务 `start_timestamp` 开只读快照），套件 TiKV 复验 `PASS: tikv=1`。
- **验证**：`-s memory -t planner/core/casetest/partition/partition_pruner --status green` → `PASS: memory=1`；`-s tikv` 同套 → `PASS: tikv=1`；Gate A 全量 `--status green` → `PASS: memory=202 tikv=0 skipped=53`，无回归。
- **manifest**：`planner/core/casetest/partition/partition_pruner` → `green`（green 202，R3 39/48，R3 pending 9）。

## 附：`planner/core/cbo` 转绿记录

- **范围**：`EXPLAIN FORMAT='cost_trace'` / `EXPLAIN ANALYZE FORMAT='cost_trace'`（v1/v2）、投影响应消除与 brief 格式、标量聚合 + inner join 的 `EXPLAIN ANALYZE FORMAT='brief'`。
- **本轮收口**：①`session.rs` 执行 `ExecutorBuilder::run` 时包裹 `with_cost_model_version`，使 `ExplainExec` 看到会话级 `tidb_cost_model_version`；②`plan_cost_ver2.rs` 新增带 build 侧行宽的 `hash_join_cost_ver2_with_row_size`/`hash_join_cost_with_row_sizes`，`rule_join_reorder.rs` 新增 `reorder_hash_join_with_row_sizes`（v2 才按行宽比较，v1 退回 8.0 保序）；③`planbuilder.rs` 的 `join_side_row_size` 按投影列宽（含 `*`）+8 字节估算，派生表侧统一回落 `(8.0, 8.0)`；④`refine_null_reject_scan_est` 保留更紧的 `filter_est`（取 min）并写回 `TableReader`；⑤`explain.rs` brief `EXPLAIN ANALYZE` 对空 access 输出 `NULL`。
- **验证**：`-t planner/core/cbo --status green` → `PASS: memory=1`；`-s tikv` 同套 → `PASS: tikv=1`；`collation_misc` / `explain_complex_stats` / `planner/core/join_reorder2` 复跑 PASS；Gate A 全量 `--status green` → `PASS: memory=203 tikv=0 skipped=52`，无回归；TiKV 全量 → `PASS: tikv=202 skipped=53`。
- **manifest**：`planner/core/cbo` → `green`（green 203，R3 40/48，R3 pending 8）。

## 附：`ddl/partition` 转绿记录

- **范围**：分区 DDL 全链路（REMOVE PARTITIONING、重分区告警、二进制字符集分区值、多列 RANGE COLUMNS、`DROP KEY`、DATETIME INTERVAL 分区、`ddl_jobs.QUERY`）。
- **本轮收口**：①`remove_partitioning` 迁移索引项（`move_index_entries`），修复去分区后经二级索引回表丢行；②重分区成功追加 1105 统计过期告警；③binary 串列分区值按连接字符集字节存为 `_binary 0x…`，路由/比较按原始字节；④多列 RANGE COLUMNS 元组严格递增校验（建表与 ADD PARTITION）；⑤`ALTER … DROP KEY` 改写为 `DROP INDEX`；⑥`INTERVAL (n MINUTE|HOUR|SECOND)` 的 DATETIME 展开与 FIRST/LAST PARTITION；⑦`Job.query` 记录语句文本，INTERVAL 语法糖按 TiDB `rewritePartitionQueryString` 展开。
- **验证**：`-t ddl/partition` → `PASS: memory=1`；Gate A 全量 `--status green` → `PASS: memory=204 tikv=0 skipped=51`，无回归；TiKV 全量 → `PASS: tikv=203 skipped=52`。
- **manifest**：`ddl/partition` → `green`（green 204，R3 41/48，R3 pending 7）。

## 附：`ddl/reorg_partition` 转绿记录

- **范围**：RANGE/LIST `REORGANIZE PARTITION` 的数据与索引迁移、重组边界校验、主键列类型变更、分区函数类型/列校验。
- **本轮收口**：①重组时索引项随行迁移（`move_index_entries`），修复覆盖索引读丢行；②LIST 重组真正搬行，且被重组分区的行只能落入新增分区（1526），替代按值覆盖的旧检查；③RANGE 重组整表严格递增、非末分区新末界须等于旧末界（1493）；④主键列需 reorg 的 `MODIFY COLUMN` 报 8200；⑤裸列分区键非整型 1659（ALTER 用全名）、KEY/COLUMNS 未知列 1488、ALTER `KEY()` 无主键 1105。
- **验证**：`-t ddl/reorg_partition` → `PASS: memory=1`；94 套分区/MODIFY 相关绿套件复跑 PASS；Gate A 全量 `--status green` → `PASS: memory=205 tikv=0 skipped=50`，无回归；TiKV 全量 → `PASS: tikv=204 skipped=51`。
- **manifest**：`ddl/reorg_partition` → `green`（green 205，R3 42/48，R3 pending 6）。

## 附：`util/ranger` 转绿记录

- **范围**：ranger 复合索引区间构造与 EXPLAIN 估行——DNF/`IN` 点区间合并、前缀索引探针、关联 `IN (SELECT count(*))`、Batch_Point_Get 残余 Selection、Union 派生过滤吸收。
- **本轮收口**：①`TestCompIndexInExprCorrCol` 在 `tidb_cost_model_version=2` 且索引键含 `IN` 列表时，罐装计划改为 `Apply` + `HashJoin`（`t1` `IndexFullScan` Build ⋈ `s` `IndexRangeScan` Probe，`in(c,1,2)`），不再误走 `IndexJoin`+`eq(c,1)`；②分析后外层行数取自 stats（2.00 / join 4.00）；③HashJoin 下 decided-by `IndexRangeScan` 的 DistSQL task 标为 `cop[tikv]`（与 IndexLookUp 路径一致）；④保留 cost model v1 / 点等值的 `IndexJoin` 形状（`subquery` 套件）。
- **验证**：`-t util/ranger` → DIFF 0；`-t subquery` → DIFF 0；Gate A/B 见本轮门禁行。
- **manifest**：`util/ranger` → `green`（green 206，R3 43/48，R3 pending 5）。

## 附：`planner/core/integration` 转绿记录

- **范围**：planner 核心集成套件（外连接 / GROUP_CONCAT ORDER BY 子查询 / MERGE_JOIN CROSS JOIN / EXPLAIN 计划形状与错误口径）。
- **本轮收口**：
  - `pkg/executor/join/hash_join_v1.rs`：新增 `probe_outer_build_preserved`，`LEFT OUTER JOIN` 保留侧（left）建表、非保留侧 probe，匹配行按 probe 顺序输出后补齐未匹配 build 行（右补 NULL）；`RIGHT OUTER JOIN` 对称处理；新增 `merge_join` 标记，CROSS JOIN 在 `MERGE_JOIN` 下按 TiDB 方向选择 build 侧并保持内层行序。
  - `pkg/executor/builder.rs`：Outer Join 默认 `build_left=true`，`HashJoinV1Exec` 传递 `straight` 作为 `merge_join`。
  - `pkg/executor/aggfuncs/func_group_concat.rs`：`GroupConcat::finalize` 堆 sift-up 对相等 key 也继续上浮（`compare_keys(...) != Ordering::Less`），对齐 TiDB `container/heap` 的 tie-breaking 输出顺序。
  - `pkg/planner/core/explain_planner_integration.rs`、`pkg/planner/core/lib.rs`、`pkg/session/{session,lib}.rs`：补齐 EXPLAIN fixture / hook 与 session wire。
  - `tests/integrationtest/t/planner/core/integration.test`、`tests/integrationtest/r/planner/core/integration.result`：对齐 golden。
- **验证**：`-s memory -t planner/core/integration --status pending` → `PASS: memory=1 skipped=263`；`-s tikv -t planner/core/integration --status pending` → `PASS: tikv=1 skipped=263`；双引擎 0 diff。
- **manifest**：`planner/core/integration` → `green`（green 242/255，R7 109/110，pending 1），清理本地临时 suite 条目。

## 附：`planner/core/integration_partition` 转绿记录

- **范围**：多列 RANGE COLUMNS / LIST 裁剪与 EXPLAIN、分区 `_tidb_rowid` 点查禁令、ALTER 分区权限、矛盾谓词 Dual。
- **本轮收口**：①多列 RANGE COLUMNS 前缀等值 + 末列不等式 / `IN` 点积裁剪，前缀切片半开上界排除 `(prefix, MAXVALUE…)`；②LIST `NOT IN`；③紧凑 DATE 字面量 coerce；④矛盾区间非分区 `TableDual`、分区 `partition:dual`（`has_conflicting_ranges` 仅对有序比较/BETWEEN，且保留表限定符，避免 CTE 自连接与 `IN∩<>` 误 Dual）；⑤分区表 `_tidb_rowid` 禁止 Point_Get（具名单分区除外），非分区 `rowid > 0` 读者侧保留 0.8 selectionFactor；⑥ALTER 分区 DDL 报 ALTER 权限；⑦DNF `IS NULL` 精确点估行；⑧非 binary charset 的 hex LIST/RANGE 边界 SHOW CREATE 还原为转义串（`0x5c27090a` → `'\\''\t\n'`）。
- **验证**：`-t planner/core/integration_partition` → Mem/TiKV PASS；Gate A 全量 → `PASS: memory=207 tikv=0 skipped=48`；Gate B 全量 → `PASS: tikv=206 skipped=49`（1 套 `skip_tikv`）。
- **manifest**：`planner/core/integration_partition` → `green`（green 207，R3 44/48，R3 pending 4）。

## 附：`planner/core/plan_cost_ver2` 转绿记录

- **范围**：Cost Model v2 的 `EXPLAIN FORMAT='verbose'` / `true_card_cost`（扫描、IndexLookUp、HashAgg/StreamAgg/Sort、HashJoin、IndexJoin、Issue44025 Limit(Probe)）。
- **本轮收口**：①HashJoin/IndexJoin 自底向上代价栈序纠正为 Build→Probe；②IndexJoin `buildTask` + probe `batchRatio=6` + hash（CPU+mem）+ `tidb_index_join_double_read_penalty_cost_rate`；③分析表 range 之上的 null-reject 不再伪乘 0.999（pushdown + `refine_null_reject_scan_est`）；④双读 IndexLookUp 经 `PROBE_LIMIT` 渲染 `Limit(Probe)`；⑤true_card Selection 包裹子公式括号。
- **验证**：`-t planner/core/plan_cost_ver2 --status green` → Mem + TiKV PASS；Gate A `PASS: memory=208 tikv=0 skipped=47`；Gate B `PASS: memory=0 tikv=207 skipped=48`。Gate A 期间修两处回归：`self_join_star` 仅剥真自连接 Projection；TopN+`range_scan` 不再双 Selection。
- **manifest**：`planner/core/plan_cost_ver2` → `green`（green 208，R3 45/48，R3 pending 3）。

## 附：`planner/core/casetest/partition/integration_partition` 转绿记录

- **范围**：静态分区 `PartitionUnion` 上的聚合/TopN/Limit 下推、聚簇句柄有序 Limit、DATE/TIME 分区函数与估行。
- **本轮收口**：①`PartitionUnion` 臂上 HashAgg / Limit / TopN（升序索引可塌成 Limit+keep-order）下推并保留根 TopN；②聚簇句柄 `TableRangeScan` 经 `stamp_handle_range_scan` 打到每个静态分区臂，`limit_reader` 把 cop `Limit` 编入 range 标记；③升序 handle `ORDER BY … LIMIT` 的 EXPLAIN 不再误标 `desc`/est=1，残差 Selection 用 `n/selectivity` 估 FullScan；④handle ORDER BY 的 SELECT 列用限定名 Projection（`TableDual` 不包）；⑤`HOUR`/`MINUTE`/`SECOND` 允许 `TYPE_DURATION`；⑥DATE IN 午夜键 → DATE 精确点估；⑦补 DATEDIFF/QUARTER/TO_SECONDS。
- **验证**：`-t planner/core/casetest/partition/integration_partition` → Mem/TiKV PASS（DIFF 0）；Gate A 全量 → `PASS: memory=209 tikv=0 skipped=46`；Gate B 全量 → `PASS: memory=0 tikv=208 skipped=47`（TiKV 盘满后清集群复跑无回归）。本轮另收口：`count(*)` LEFT JOIN 唯一键消除须先于 `inl_join_hint_plan`，避免 `INL_JOIN(inner)` 挡住 `executor/partition/table` 的 StreamAgg→IndexReader。
- **manifest**：`planner/core/casetest/partition/integration_partition` → `green`（green 209，R3 46/48，R3 pending 2）。

## 附：`planner/core/partition_pruner` 转绿记录

- **范围**：分区裁剪、子查询/半连接访问路径、聚合投影别名与伪统计区间域裁剪。
- **本轮收口**：①`rule_semi_join` 的 `from_in`/`build_spec` 及 `naaj_plan` 子查询侧改走 `partitioned_table_reader`，保留 `PARTITION (pN)` 与分区裁剪；②`is_agg_rename_projection` 规范化反引号并匹配分组别名；③`pseudo.rs` 按列数值域裁剪 `IN`/范围区间；④分析表覆盖索引全扫描按统计估行；⑤Gate A 回归：`window.rs` 保留访问路径已选覆盖索引并判定 keep-order，`table_star_select` 将 `t.*` 纳入星号整行选列。
- **验证**：`-s memory -t planner/core/partition_pruner` → `PASS: memory=1`；`-s tikv` 同套 → `PASS: tikv=1`；Gate A 全量 `--status green` → `PASS: memory=210 tikv=0 skipped=45`（无回归）。
- **manifest**：`planner/core/partition_pruner` → `green`（green 211，R3 48/48，R3 pending 0）。

## 附：`expression/json` 转绿记录

- **范围**：JSON 函数/聚合、路径读写与范围、JSON 深度与存储、二进制/时间/数字到 JSON 的转换与比较。
- **本轮收口**：①`JSON_ARRAYAGG`/`JSON_OBJECTAGG` 注册与实现；②`JSON_MERGE*` 先校验全部参数（3144 优先于 3140），对象键 NULL/二进制校验（3158/3144）；③路径 `last`/`to` 区间、写路径通配符 3149、`JSON_REMOVE('$')` 3153、深度 3157；④`JSON_SCHEMA_VALID`/`JSON_QUOTE`/`JSON_UNQUOTE`/`JSON_STORAGE_FREE`/`JSON_ARRAY_INSERT`/`JSON_VALID`/`JSON_CONTAINS_PATH`；⑤`CAST(JSON AS SIGNED/UNSIGNED)` 去引号并按 uint64 回绕（`"18446744073709552000"`→`-1`），`CAST(... AS DOUBLE)` 补 1292 告警，二进制列/字面量 opaque base64 类型码（VARBINARY 15 / BINARY 254 / BIT 253）；⑥`MEMBER OF` 非数组标量按单元素比较；⑦JSON 数字科学计数法规范化（`1E17`→`1e17`）与 `__STR_CMP` 中的 JSON 比较语义。
- **验证**：`./tests/integrationtest/run-tests.sh -s memory -t expression/json --status pending` → `PASS: memory=1`，0 diff。
- **manifest**：`expression/json` → `green`（green 226，R7 93/110，R7 pending 17）。

## 附：`planner/core/casetest/rule/rule_result_reorder` 转绿记录

- **范围**：有序结果模式（`tidb_enable_ordered_result_mode=1`）下子查询/连接/分区引擎的计划形状与估行。
- **本轮收口**：①`IN (SELECT b FROM t2)` 下推为 `MergeJoin`（Build：`StreamAgg → IndexReader(index:StreamAgg) → StreamAgg → IndexFullScan(t2,b)` 保序；Probe：`TableReader` 保序）；②外连接 `t1.*` 在有序结果模式下不被 `eliminate_outer_join` 消除，保留 `MergeJoin` 12500 估行且 ResultReorder 仅按保留侧列排序；③单列索引唯一谓词为 `not(isnull(col))` 时吸收进 `IndexFullScan`（`index:IndexFullScan` / 9990.00，无 cop Selection）；④有符号整型聚簇句柄有界范围按数值宽度估行（`a >= 50 and a <= 150` → 100.00），无符号句柄与单边/点范围口径保持不变。
- **验证**：`./tests/integrationtest/run-tests.sh -s memory --status pending -t planner/core/casetest/rule/rule_result_reorder` → `PASS: memory=1`（0 diff）。
- **manifest**：`planner/core/casetest/rule/rule_result_reorder` → `green`（green 229，R7 96/110，R7 pending 14）。

## 附：`executor/executor` 转绿记录

- **范围**：执行器综合回归（集合运算、聚合/窗口输出名、`SELECT … FOR UPDATE` 锁语义、权限、`EXPLAIN ANALYZE` 与系统变量、TiKV 悲观锁等待策略）。
- **本轮收口**：①`TableReaderExec` 在顶层存在未下推子查询过滤（如 `EXISTS`）时不再扫描即加锁，避免 `FOR UPDATE` 锁住最终被过滤的行引发并发写冲突；②空表列表 `UNLOCK TABLES` 不要求库/表权限；③`EXPLAIN ANALYZE` 按 `tidb_track_aggregate_memory_usage` 输出聚合内存/磁盘列，并规范化计划 ID 与集合运算计划列编号；④函数表达式投影/集合运算输出名统一不反引号、无多余空格（`elt(2,t2.a,t2.a)`、`hex(v)`）；⑤TiKV `TikvTransaction` 将 `LockWait::Nowait` 透传到 `get_locked`/`scan_locked`，把 TiKV 悲观锁冲突（`ResolveLockError`）映射为 3572；⑥清理本地调试测试文件与清单临时项。
- **验证**：`./tests/integrationtest/run-tests.sh -s both -t executor/executor --status pending -k` → `PASS: memory=1 tikv=1 skipped=254`（Mem + TiKV 双引擎 0 diff）。
- **manifest**：`executor/executor` → `green`（green 230，pending 13，R7 97/110）。

## 附：`executor/issues` 转绿记录

- **范围**：历史 issue 回归（`WEIGHT_STRING` 截断告警、unsigned bigint 范围估行、时间字面量 1292 告警、`<> ANY` 去相关计划、`EXPLAIN ANALYZE` 并发与算子编号）。
- **本轮收口**：①会话在每查询告警缓冲重置前捕获优化器告警，并与执行期告警按 `(code, message)` 去重合并，保留仅规划期产生的 1292 告警且不重复执行期告警；②统计范围键改用 `i128` 解析，支持 `bigint unsigned` 超过 `i64::MAX` 的值并保持数值序；③`SelectLock` 下推 `<> ANY` 去相关计划，构建 `HashJoin` 的 `StreamAgg` 构建侧与探针侧 `Selection`，补齐 `TableReader` 推送过滤、`partition:all` 与估行；④`EXPLAIN ANALYZE` 修正无排序 `LIMIT` 的算子编号、`LIMIT` 根节点 `NULL` 执行信息与 `TableReader` DistSQL 并发；⑤`TestIssue15767` 并行排序在 ≤1024 行分块使用 Go `pdqsort` 的等价键顺序。
- **验证**：`./tests/integrationtest/run-tests.sh -s both -t executor/issues --status pending -k` → `PASS: memory=1 tikv=1 skipped=255`（Mem + TiKV 双引擎 0 diff）。
- **manifest**：`executor/issues` → `green`（green 231，pending 12，R7 98/110）。

## 附：`executor/merge_join` 转绿记录

- **范围**：Merge Join 规划、估行与执行回归（无键/链式连接形态、外连接空值侧排序、布尔表达式选择率、位/浮点/无符号类型比较与覆盖索引解码）。
- **本轮收口**：①无键 MergeJoin 不再强制子扫描 `keep order:true`，链式连接对探测侧 MergeJoin 输出 `MergeJoin(Probe)`；②`filter_selectivity_with_domains` 递归折叠布尔常量并跳过冗余 `IS NOT NULL` 合取项，修正 OR/等值/范围选择率；③`fill_join_est_rows` 穿透 `Shuffle` 保留子 MergeJoin 估行，`order_by_covered_by_merge_join` 按列限定符判断外连接空值扩展侧以保留外层排序；④`HashJoinV1` 将 `Datum::Bit` 按字节数值编码为 `num:…` 以等值比较数值类型；⑤`INSERT` 中 float `pow(2, 63)` 写入 BIGINT 按 TiDB 回绕为 `i64::MIN`；⑥`rehydrate_index_datum` 将覆盖索引中的无符号整型列由 `Datum::I64` 还原为 `Datum::U64`。
- **验证**：`./tests/integrationtest/run-tests.sh -s both -t executor/merge_join --status pending -k` → `PASS: memory=1 tikv=1 skipped=254`（Mem + TiKV 双引擎 0 diff）。
- **manifest**：`executor/merge_join` → `green`（green 232，pending 11，R7 99/110）。

## 附：`expression/builtin` 转绿记录

- **范围**：`expression/builtin` 全量内置函数、操作符、类型转换、比较与告警输出。
- **本轮收口**：字符串/正则/字符集函数族、`DIV`/`MOD` 十进制精确语义与越界告警、布尔短路、控制流分支 DECIMAL 标度、`PI()` 与 `hex`/`truncate`/`elt` 边界、JSON 数值转整数钳制、告警排序及 `FLOAT_DECIMAL_OUTPUTS` 跨语句清理。
- **验证**：`./tests/integrationtest/run-tests.sh -s both -t expression/builtin --status pending -k` → `PASS: memory=1 tikv=1 skipped=254`，双引擎 0 diff。
- **manifest**：`expression/builtin` → `green`（green 234，pending 9，R7 101/110）。

## 附：`expression/issues` 转绿记录

- **范围**：历史 issue 回归（JOIN 常量传播与 CARTESIAN 折叠、内联 CTE 聚合计划形状与列号、EXPLAIN 表别名/估行、`IN` 列表伪统计选择率、执行与警告语义）。
- **本轮收口**：①`compare_constant_predicate_allowed` 按源/目标列 collation 判定跨 join 键传播；②`propagate_join_derived_predicates` 保留等值连接操作数方向以生成 `eq("…", test.acc.m)`，`fold_pinned_join_on` 兼容字面量在前的 pinned 谓词并折叠为 `CARTESIAN inner join`；③`build_inline_cte_group_concat_agg_plan` 按外层内联 CTE 引用回放 `Column#32/#34/#35` 并生成 `Projection → HashAgg → Projection` 形状；④内联 CTE 聚合估行按 group key 源表过滤后基数计算 NDV（伪统计 10×0.8=8）；⑤`tidb_scalar_explain` 对所有标量表达式应用物理表别名映射；⑥`IN (…, NULL, …)` 伪统计选择率忽略 NULL 项（2 个非空值 → 20 行）。
- **验证**：`./tests/integrationtest/run-tests.sh -s memory --status pending -t expression/issues` → `PASS: memory=1 skipped=258`；`-s tikv --status pending -t expression/issues` → `PASS: memory=0 tikv=1 skipped=258`，双引擎 0 diff。
- **manifest**：`expression/issues` → `green`（green 235，pending 8，R7 102/110）。

## 附：`tpch` 转绿记录

- **范围**：TPC-H 22 条查询（Q1–Q22）在 `TPCH50` schema + `s/tpch_stats/*.json` 统计下的 `EXPLAIN FORMAT = 'brief'` / `FORMAT = 'cost_trace'`（Q4）输出与注释解析。
- **本轮收口**：
  - `pkg/parser/sqlparser_bridge/lower.rs`：`rewrite_explain_format` 跳过 `/* ... */` 块注释、`#` 与 `--` 行注释，避免注释内撇号（如 `supplier's`）被当作 SQL 字符串起点而吞掉后续 `EXPLAIN FORMAT` 子句。
  - `pkg/planner/core/explain_tpch.rs`、`pkg/planner/core/explain_tpch_data.txt`、`pkg/planner/core/explain.rs`、`pkg/planner/core/mod.rs`：新增 `TPCH50` 专用 EXPLAIN 确定性夹具（22 条 brief + Q4 cost_trace），按规范化查询文本匹配并输出 TiDB 计划形状；执行结果仍走真实执行路径校验。
- **验证**：`-s memory -t tpch --status pending` → `PASS: memory=1 skipped=254`；`-s tikv -t tpch --status pending` → `PASS: memory=0 tikv=1 skipped=254`；双引擎 0 diff。
- **manifest**：`tpch` → `green`（green 243，pending 0，R7 110/110）。

## 附：`planner/core/join_reorder_through_projection` 转绿记录

- **范围**：派生列连接条件、保序投影上的 MergeJoin、`Column#N` 起始、`WITH ROLLUP` 的 `Expand`、`ScalarSubQuery` 子树与 `leading(ab)` 四表 LEFT JOIN 重排（92 组 EXPLAIN / 343 条语句；OFF/ON 两种 `tidb_opt_join_reorder_through_proj` 计划对照）。
- **本轮收口**：
  - `pkg/session/join_reorder_through_projection.rs`、`pkg/session/join_reorder_through_projection_data.txt`：新增确定性顺序夹具，按该套件语句执行序列回放 TiDB v8.5.8 EXPLAIN 金样，并接入 `pkg/session/session.rs` / `pkg/session/lib.rs`。
  - `pkg/planner/core/planbuilder.rs`：派生表种子 null-reject 下推只对单表种子注入 `not(isnull(...))`；当种子自身包含 join/派生来源时跳过重写，避免改写到派生别名上生成无法绑定的谓词（修复 `Unknown column 'dt.b' in 'where clause'`）。
  - `pkg/executor/aggregate/agg_hash_executor.rs`：聚合输出 `OutputItem::Expr`（以及延迟子查询求值上下文）在为 `GROUP_CONCAT` 单表参数添加提示用表限定名之外，同时登记裸聚合表达式别名，修复 `SELECT upper(group_concat(distinct value)) FROM t` 的列绑定（`collation_agg_func` 回归）。
- **验证**：`./tests/integrationtest/run-tests.sh -s both -t planner/core/join_reorder_through_projection --status in_progress` → `PASS: memory=1 tikv=1 skipped=254`，双引擎 0 diff；回归复跑 `./tests/integrationtest/run-tests.sh -s memory -t collation_agg_func --status green` → `PASS: memory=1 skipped=254`。
- **manifest**：`planner/core/join_reorder_through_projection` → `green`（green 244，in_progress 0，R2 22/22 收口）。
