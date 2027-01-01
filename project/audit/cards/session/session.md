# 审计卡：pkg/session/session.rs

- **包/层级**：T1 · `sealdb-session`
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读 + E2 扫描，Phase 2 / Wave 3）
- **抽样依据**：文件大小（34,571 行；`pkg/session` 共 13 文件 37,681 行）、风险信号（20 处 `__sealdb` 合成符号、13 处 `SEALDB_*`、casetest 拦截器、未登记 manifest）
- **关联账本**：AU-004, AU-007, AU-018, AU-019, AU-035

> 说明：34,571 行体量，本卡为 **Wave 3 定向精读**（主执行入口、golden 拦截路径、EXPLAIN/会话态、合成符号、env 开关）。

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/session/session.go`（`Session`、`ExecuteStmt`、`executeStmt`）+ `sessionctx/variable` | `pkg/session/session.rs`（34,571 行）+ `lib.rs` 等 12 个文件 |
| 行数（非测试） | 职责分散于 session / sessionctx / executor / variable | 37,681 行（单文件 34,571） |
| 关键类型 | `session`、`SessionVars`、`Context`、`StmtCtx`、`PlanCtx` | `Session`（大结构体，大量 `Mutex<...>` 字段：sysvar_overrides、stmt_sysvar_overrides、temp_tables、casetest seq 等） |
| 关键函数 | `ExecuteStmt`、`executeStmt`、`preprocess`、`GetSessionVars` | `execute_one_inner`、`execute_stmt`、`read_session_sysvar`、`integration_casetest_state` :21631 |
| 调用链 | `server → Session.ExecuteStmt → parser → planner → executor` | `server → Session.execute_stmt → parse → execute_one_inner（先查 4 个 golden 拦截器）→ planner → executor` |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| 会话状态 | `SessionVars`/`StmtCtx` 显式结构体，随执行上下文传递 | `Session` 内大量 `Mutex<...>` 字段 + 将部分会话态发布到 `sealdb_expression`/`sealdb_privilege` 的**线程局部**（collation、charset、week_format、block_encryption_mode、window/merge concurrency、current user/role 等，见 :1940-2010） | S2 | 隐式线程局部状态要求“每语句钉在同线程”；多线程/并行执行器无法可靠继承（见 AU-016 MPP/Apply worker 风险） |
| 主流程 | 预处理 → 权限 → 规划 → 执行 → 后处理 | `execute_one_inner` 前插 4 个 golden 拦截器（AU-018）；之后展开 `GROUP BY` 序号、发布会话态、权限检查、schema lease 检查、`IMPORT INTO`/临时表/TRUNCATE 分支、DDL 走 `domain.execute_ddl`、DML/查询走 planner+executor | S2/S3 | 见 AU-018/AU-019 |
| 合成符号 | 无 | 剩余 `__SEALDB_VARCOLL`/`__SEALDB_ASSIGN`/`__SEALDB_GETVAR`；`__sealdb_corr_agg_`、`__sealdb_temporary` schema、`__sealdb_stale_txn`、`__sealdb_character_set__` 与 `__sealdb_batch_where` 已分别迁出至结构化隐藏字段/占位引用、真实 schema 临时表覆盖、会话字段、专用 AST 语句与显式 restore API | S2 / D1,D8 | 属 AU-004 哨兵模式 |
| DDL | DDL 通过 job 队列异步执行（owner 调度、多 schema state） | 会话内直接调用 `domain.execute_ddl`（同步、单 schema state，见 `ddl/*.md`） | S2 | 见 AU-020 |
| 错误分支 | errno + warnings 累积在 `StmtCtx` | 本地 `last_warnings`/`last_error`；**执行后被 golden `override_warnings` 覆盖**（:867-883） | S2/S3 | 见 AU-018 |
| 边界语义 | 系统变量按作用域（GLOBAL/SESSION/会话态）分层 | `sysvar_overrides` + `stmt_sysvar_overrides`（`SET_VAR` 提示）+ 类型化 getter 三级回退（:21652-21675） | S1 | 对齐语义较细致 |

### 2.1 关键信号核实（E1）

- **golden 拦截器**：见 `casetest_fixtures.md` 与 AU-018。
- **环境变量**：`SEALDB_DBG_PLAN`（6 处）、`SEALDB_DEBUG_CORR` :3709、`SEALDB_SEQ_DEBUG` :816、`SEALDB_ITEST_TRACE` :8504 —— 调试/跟踪打印（P3）；`SEALDB_TIKV` :31238 仅在 `#[cfg(test)]` 测试中使用（非生产路径）。
- **会话态线程局部发布**：:1940-2010 连续 `sealdb_expression::set_*` / `sealdb_privilege::set_thread_*` 调用，是执行期依赖隐式线程上下文的核心来源。
- **`sysvar_overrides` 夹带内部标记**：`"__sealdb_stale_txn"` 以系统变量覆盖表项形式保存事务过期状态（:2820-2822, :3191-3274, :27604 读取），把内部控制状态混入用户可见 `SHOW VARIABLES` 的底层映射。
- 规模：`pkg/session` 共 13 个 `.rs` 文件、37,681 行；单文件 34,571 行。

## 3. 性能设计评述（非语言本身）

- **每语句固定开销**：golden 拦截器对每条语句做 4 次 SQL 规范化（去空白+小写）与哈希查找（无关是否套件库）；随后一系列 `set_*` 线程局部写入与十余次 `Mutex` 锁定读取。
- **并发/线程模型**：会话态发布在 thread-local 意味着跨线程并行算子（MPP、并发 Apply、并行 cop worker）若引入，需要显式重新发布会话态，否则 collation/charset/current_user 等会丢失（设计约束，D7）。
- **架构**：`session.rs` 单文件 34,571 行，承担解析前处理、权限、DDL/DML 分派、系统变量读写、临时表、绑定提示等，扩展与维护成本高。
- **实测证据**：待 Phase 4（`SELECT 1` 等点查路径的每语句固定开销 profile）。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| 4 个 golden 拦截器接入 `execute_one_inner` + warning 覆盖 | `session.rs:1883-1913,862-883` | S3 / D8 | P0 | E1（AU-018） |
| 会话态经线程局部隐式广播（collation/charset/user/week_format/并发度等） | `session.rs:1940-2010,21652-21675` | S2 / D2,D7 | P1 | E1 |
| `__SEALDB_*` 内部标记（corr_agg、stale_txn、character_set、batch_where 与 temporary schema 已消除） | `session.rs:18291` | S2 / D1,D8 | P2 | E1 |
| 单文件 34,571 行（包 37,681 行）承担过多职责 | `session.rs` 全文 | S2 / D11,D12 | P2 | E1+E2 |
| 调试/跟踪 env 读取（`SEALDB_DBG_PLAN` 等） | `session.rs:816,3709,4097,4116,4220,4893,8504,9679-9764` | S1 / D11 | P3 | E1 |

## 5. 结论

- **模块结论**：`simulated`（核心入口内嵌 golden 拦截器；其余部分为 S2 简化）
- **置信度**：中高（拦截器、线程局部、标记集合、env 开关已 E1 定位；34,571 行中系统变量矩阵与绑定/缓存逻辑未逐条对照）
- **未覆盖分支 / 下一步**：
  1. 逐类对照 `SHOW VARIABLES` 变量表与 TiDB `sessionctx/variable` 覆盖度。
  2. 验证并行执行路径下线程局部会话态的完整性。
  3. 评估把 golden 拦截器移出生产二进制的影响面。

## 6. 复核与修复（2026-12-30）

- **已修复（AU-035）**：`Session::execute_import_into` 移除合法 `IMPORT INTO` 的静默 `Ok(empty_result())` no-op。`pkg/session/import_into.rs` 解析列映射（`ColumnTarget::Column`/`Variable`）、`PARTITION` 列表及自定义 `FIELDS/LINES` 选项（`parse_csv_records` 支持双写引号、转义、`\N`、`\r\n` 与空行跳过）；执行路径校验文件路径/后缀（8158）、存在可读（8160）、非空（8173）并用 `scan_first` 检查目标表各分区物理 ID 非空（8173），逐行映射为 `InsertStmt` 经正常 DML 写入，返回 TiDB 13 列 job-info 结果集；`SET`/`DETACHED`/云存储/远端/Parquet/SQL/压缩/未知字符集显式返回 1235。
- **验证**：新增 `test_import_into_csv_import` 及 CSV/列映射单测；全 workspace 单测、`./tests/integrationtest/run-tests.sh -s memory`（`PASS: memory=255 tikv=0 skipped=0`）、fmt、clippy 与 `audit_gate.py` 通过。
- **残余**：同步执行、无并行/断点续传 job 调度与 lightning/disttask；无压缩/Parquet/SQL/云存储/远端 URI/`DETACHED` 任务表（均显式 1235）。
- **已修复（AU-007）**：`session.rs` 已删除 `SEALDB_DBG_PLAN`、`SEALDB_DBG_SETOP`、`SEALDB_DEBUG_PLAN`、`SEALDB_DEBUG_CORR`、`SEALDB_SEQ_DEBUG`、`SEALDB_ITEST_TRACE` 等调试/跟踪 env 读取与 stderr 打印（集成测试 harness 自身的 `SEALDB_ITEST_TRACE` 保留在 `tests/integrationtest`）。

## 7. 修复记录（2026-12-31，AU-025 阶段 2，ADR-0022）

- `Session::execute_all` 不再逐语句调用 `set_high_not_precedence`/`set_oracle_mode`/`set_zero_date_modes`/`with_client_charset`/`set_ansi_quotes` 并通过全局恢复清空；改为构造 `ParseContext` 并按 `sql_mode` 与 `character_set_client` 配置显式解析上下文，随后直接调用 `Parser::parse_sql_with_context`。
- `CREATE/DROP/SET BINDING` 及 `binding_key` 的原文解析改为各自创建 `ParseContext`（`set_preserve_in_list`，`CREATE BINDING` 另设 `set_allow_derived_without_alias`）并调用 `parse_one_stmt_with_context`，不再依赖 `parser.rs` 的 `with_*` 线程局部包装。
- `ANSI_QUOTES` 输出由 `ShowExec` 在执行期读取 `sealdb_expression::sql_mode_flag`，会话侧不再发布该旗标；解析/执行跨线程或嵌套不再串味。AU-019 的会话态线程局部广播（collation/charset/user 等）与 AU-025 其余 `rewrite_*`/伪 schema 仍 open。

## 8. 修复记录（2027-01-01，AU-019 性能面部分修复）

- **每语句固定开销收口**：`Session::execute_one_inner` 不再对每条语句无条件解析 `SHOW_VARIABLE_DEFAULTS` 256 项并发布 `THREAD_SESSION_VARIABLES`/`THREAD_GLOBAL_VARIABLES`；新增 `stmt_reads_sysvar_tables` 遍历语句（Select/SetOpr/Explain/Insert/Update/Delete/CreateView/CTE/子查询）的表引用，仅当访问 `session_variables`/`global_variables` 时才解析并发布。
- **隔离读引擎专用槽位**：`pkg/infoschema/infoschema.rs` 新增 `THREAD_ISOLATION_READ_ENGINES` 及 `set_thread_isolation_read_engines`/`thread_isolation_read_engines`/`clear_thread_isolation_read_engines`；`pkg/executor/table_reader.rs` 的 `check_isolation_read_engine` 直接读取该槽位，不再遍历 256 项线程变量；`SysVarsGuard` 统一清理。
- **O(1) 系统变量索引**：`SHOW_VARIABLE_DEFAULTS` 线性扫描改为 `OnceLock<HashMap>`（`show_variable_index`/`lookup_show_variable`），`show_variable_kind`/`show_variable_default` 降为 O(1)。
- **零拷贝全局变量读取**：`pkg/domain/domain.rs` 新增 `Domain::with_global_vars`，`read_global_sysvar`/`read_session_sysvar` 改用它避免克隆 `GlobalSysVars` 及 `overrides` BTreeMap；新增 `lowercase_sysvar_name` (`Cow<'_, str>`) 与 `global_override` 快速路径，全小写键不再分配字符串。
- **验证**：新增 `test_regular_statement_skips_thread_sysvar_publication`、`test_show_variable_index_matches_defaults`；`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace --exclude sealdb-integrationtest`、`./tests/integrationtest/run-tests.sh -s memory`、`python3 project/scripts/audit_gate.py` 通过。
- **残余**：会话态跨 crate 线程局部广播（collation/charset/user 等）、34k 行单体文件与 `__sealdb_*` 内部标记仍 open（AU-019 其余部分）。

## 9. 修复记录（2027-01-01，AU-019 内部标记部分）

- `__sealdb_stale_txn` 不再写入 `sysvar_overrides`：`Session` 新增 `stale_txn: Mutex<bool>` 专用状态；`SET TRANSACTION … AS OF TIMESTAMP` 置位，`START TRANSACTION … AS OF TIMESTAMP` 按 `stale_at` 与 `as_of_ts` 设置，`BEGIN` 无 AS OF、`COMMIT`、`ROLLBACK` 清零；`begin_was_stale` 直接读取该状态。
- 新增 `test_stale_txn_marker_is_session_state_not_sysvar` 覆盖标记置位/清理、`SHOW VARIABLES LIKE '%sealdb%'` 无内部标记泄漏以及 `START TRANSACTION … AS OF` → `COMMIT` 的状态生命周期。
- **残余**：其余内部标记（`__sealdb_temporary` schema、`__sealdb_corr_agg_`、`__sealdb_batch_where`）与会话态线程局部广播仍 open。

## 10. 修复记录（2027-01-01，AU-019 内部标记部分：SET CHARACTER SET）

- 新增 `pkg/parser/ast/misc.rs::SetCharacterSetStmt` 与 `Statement::SetCharacterSet` AST 分支（`stmt_type()` 为 `SetCharsetStmt`，`restore()` 输出 `SET CHARACTER SET '…'`），并在 `pkg/parser/ast/{ast,mod}.rs` 导出。
- `pkg/parser/sqlparser_bridge/lower.rs`：删除早期文本文本改写 `rewrite_set_character_set`/`rewrite_one_set_character_set` 与 `__sealdb_character_set__` 私有赋值协议；`extract_misc_allowlist` 改为在语句起始（跳过 `#`/`--`/`/* */` 注释，支持 `SET /* c */ CHARACTER SET` 关键字间注释与引号/裸标识符操作数）捕获 `SET CHARACTER SET <charset>`，降级为 `SET NAMES '__sealdb_misc__'` 占位并回填专用 `Statement::SetCharacterSet`。
- `pkg/session/session.rs`：`execute_one_inner` 增加 `Statement::SetCharacterSet` 分支，新增 `apply_set_character_set` 直接校验字符集并更新 `character_set_client`/`character_set_results` 与 collation；删除 `apply_set` 的 `__sealdb_character_set__` 分支，旧私有赋值名回归普通未知 SET 变量；`pkg/planner/core/planbuilder.rs` 补 `Statement::SetCharacterSet` 计划分支。
- 新增 `set_character_set_lowers_to_dedicated_statement`（覆盖多语句、引号、关键字间注释、`#` 前导注释及旧标记普通语法）与 `set_character_set_uses_dedicated_statement_not_marker`（旧标记返回 1235 且不改变字符集/排序规则）。
- **验证**：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace --exclude sealdb-integrationtest`、`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`、`python3 project/scripts/audit_gate.py` PASS。
- **残余**：`__sealdb_temporary` schema、`__sealdb_corr_agg_`、会话态线程局部广播与 34k 行单体仍 open。

## 11. 修复记录（2027-01-01，AU-019 内部标记部分：batch_where）

- **问题**：非事务 DML 拆分（`BATCH … LIMIT n <DML>`）通过向 AST 临时插入 `__sealdb_batch_where` 标记列、restore 后全局字符串替换生成拆分语句，既依赖内部标记，也可能误改同名列。
- **修复**：
  - `pkg/parser/ast/dml.rs`：`SelectStmt`/`UpdateStmt`/`DeleteStmt` 新增 `restore_with_where(ctx, Option<&str>)`，`InsertStmt` 新增 `restore_with_select_where(ctx, &str)`，在 WHERE 位置直接写入批处理条件；bind 恢复路径（`restore_view`/`restore_view_body_scoped`）同样支持条件覆盖，普通 `restore()` 行为不变。
  - `pkg/session/session.rs`：`batch_split_sql` 改为只读 AST 并调用显式 restore API，删除 `__sealdb_batch_where` 标记列与字符串替换；`execute_batch_dml` 不再需要可变语句。
  - 新增 parser 单测 `dml_split_condition_replaces_where_without_marker_column`、`dml_split_condition_keeps_real_marker_named_column`。
- **残余**：`__sealdb_temporary` schema、`__sealdb_corr_agg_`、会话态线程局部广播与 34k 行单体仍 open。

## 12. 修复记录（2027-01-01，AU-019 内部标记部分：temporary schema）

- **问题**：会话临时表通过保留 schema `__sealdb_temporary` 暴露给 planner，语句在视图展开前被改写表引用；视图体却带真实库名，导致同名临时表与视图基表语义需要跨层识别合成 schema。
- **修复**：
  - `pkg/infoschema/infoschema.rs`：`temp_tables` 改按真实 `(schema, table)` 存储，`table_by_name` 先查临时表再回落永久表，目录枚举（`dbs`/`tables`/`all_schemas`/`listing_tables`）不暴露临时表覆盖；新增 `permanent_table_by_name`、`is_temp_table` 与 `without_temp_tables`。
  - `pkg/session/session.rs`：删除 `TEMP_TABLE_SCHEMA`、`rewrite_temp_table_refs`/`rewrite_temp_table_name` 与视图展开前的临时表引用改写；`overlay_temp_tables`/`publish_temp_tables` 按真实 schema 发布；视图展开把表体 `TableName.permanent` 置位，命中同名临时表遮蔽的简单视图不再合并而保留为 `from_view` CTE，`expand_views` 系列改经 `permanent_table_by_name`。
  - `pkg/parser/ast/{ddl,dml}.rs` 与 `sqlparser_bridge/lower.rs`：新增 `TableName.permanent` 与 `CommonTableExpression.from_view` 标志。
  - `pkg/planner/core/planbuilder.rs`：视图 CTE seed 使用 `without_temp_tables` 的目录计划。
  - `pkg/executor/{lib,table_reader,point_get,batch_point_get,distsql,builder,join/apply}.rs`：`table_info_for_ref` 按引用标志解析永久/临时目录；`show.rs`/`ddl/alter.rs`/`planner/explain.rs` 改用 `permanent_table_by_name` 或 `TableInfo.temporary`，删除合成 schema 判断。
  - 新增 `infoschema::tests::temp_table_shadows_permanent_under_real_schema`；`table/temptable`、`session/temporary_table`、`bindinfo/temptable` 通过。
- **验证**：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`、`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`、`python3 project/scripts/audit_gate.py` PASS。
- **残余**：`__sealdb_corr_agg_`、会话态线程局部广播与 34k 行单体仍 open。

## 13. 修复记录（2027-01-01，AU-019 内部标记部分：corr_agg）

- **问题**：相关聚合提升通过向 SELECT 列表追加 `__sealdb_corr_agg_<id>` 列名、按列名前缀识别占位符并在会话结果后处理按前缀剥离，内部命名协议渗透 AST、planner 提示校验与结果处理。
- **修复**：
  - `pkg/parser/ast/dml.rs`：`SelectField` 新增 `hidden` 标志；`pkg/parser/ast/expressions.rs`：`ColumnNameExpr` 新增 `corr_agg_placeholder` 标志与 `ExprNode::has_corr_agg_placeholder()` 结构化查询，删除按前缀判定。
  - `pkg/session/session.rs`：删除 `CORR_AGG_PREFIX`/`CORR_AGG_COUNTER`/`is_corr_agg_hidden_column`；新增 `CorrAggRewriteCtx` 维护隐藏别名列表与已用名称集合，生成不与用户字段/列冲突的别名；提升字段标记 `hidden = true`，占位引用标记 `corr_agg_placeholder = true`；`rewrite_correlated_aggregates_in_stmt` 返回隐藏别名集合，`execute_one_inner` 按集合精确剥离输出列。
  - `pkg/planner/core/planbuilder.rs`：`select_is_correlated` 改为检查 `has_corr_agg_placeholder()` 结构化标志。
  - 新增 `correlated_aggregate_tests::correlated_aggregate_hidden_columns_are_structured`，覆盖执行结果、用户同命名别名冲突避免与 AST 结构化标志。
- **验证**：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`、`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`、`python3 project/scripts/audit_gate.py` PASS。
- **残余**：会话态线程局部广播与 34k 行单体仍 open（AU-019 其余部分）。

## 14. 修复记录（2027-01-01，AU-019 / AU-025 部分：INTO OUTFILE 标记消除与 SetOpr 鉴权）

- **问题**：`SELECT … INTO OUTFILE|DUMPFILE` 以派生表别名 `__sealdb_into_outfile` 作为内部标记，会话扫描 `SelectStmt::text` 触发 `FILE` 鉴权；`Statement::SetOpr` 各查询臂未做表级/列级/视图级与 `CLUSTER_*` 鉴权，与 TiDB `buildSetOpr` 存在差异。
- **修复**：
  - `pkg/parser/ast/dml.rs`：`SelectStmt` 新增 `into_outfile: bool`。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `INTO_OUTFILE_MARKER` 与派生表包装；`rewrite_into_outfile` 剥离子句并返回 `(String, bool)`，`parse_sql` 将标志写入顶层 `Statement::Select` 或 `Statement::SetOpr.first`。
  - `pkg/parser/lib.rs`：移除 `INTO_OUTFILE_MARKER` 重导出。
  - `pkg/session/session.rs`：`check_privilege` 改按 `statement_into_outfile` 结构化标志统一要求全局 `FILE`；新增 `check_statement_view_privileges` 与 `check_select_cluster_privileges`，为 `Statement::SetOpr` 的 `first` 与所有 `rest` 分支补齐表级/列级/视图级与 `CLUSTER_*` CONFIG/PROCESS 鉴权，并递归处理 `EXPLAIN`；视图检查统一走 `check_statement_view_privileges`。
  - 新增会话单测 `test_setopr_and_into_outfile_privileges`：覆盖 UNION/EXCEPT/INTERSECT 各臂权限拒绝、OUTFILE/DUMPFILE 与 UNION 尾部 OUTFILE 的 FILE 拒绝。
  - 新增 parser 单测 `into_outfile_is_structured_not_marker_alias`：覆盖 OUTFILE/DUMPFILE 标志、SET 操作首臂标志与引号字符串不误触发。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **残余**：会话态线程局部广播与 34k 行单体仍 open（AU-019 其余部分）。
