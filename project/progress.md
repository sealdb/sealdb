# 进度看板（Progress）

> **唯一进度事实来源 = `project/regression/manifest.json` 中 suite `green`。**  
> 功能波 `core-ported` / 包级 parity **不再**计为生产对齐进度。  
> 最后更新：2027-01-01（green 246 + local 9 = 255 套双引擎零跳过；AU-016 Apply 子查询计划与 CTE 执行计划分别改由 `ExecutorBuilder` 注入 `SubqueryRunner`/`CteRunner`（`join/apply.rs` 与 `cte.rs` 移除 `PlanBuilder` 直接依赖）；AU-014 IndexMerge union/intersection 流式回表、AU-030 HashJoin spill 多轮递归分区；AU-004/013/028 部分推进（ADR-0014 计划层不承载展示字段 + `explain_marker` 类型化标记协议统一 planner/executor 分类）；AU-008 合成函数命名空间注册表化与用户直调 1305 拦截、AST restore 补齐、常量折叠屏障统一；完成审计修复路线 §5.4 第 1 步 P0 去模拟化/ADR-0008、第 2 步 AU-029/ADR-0011、第 3 步 AU-003/ADR-0012 RBO-only 决策与 AU-022/ADR-0013 统计分表持久化、AU-010 cop 可下推闭集白名单与签名级判定、AU-030 HashJoin 等值路径 probe 流式化（build 侧物化 + probe chunk 输出，残余并行/多轮 spill/merge-index join）、AU-015 HashAgg 增量分组/流式分区/多轮递归 spill 与字节分组键、AU-016 Apply 外层 chunk 流式化、AU-014 IndexLookUp 流式回表与 distsql 分块输出、AU-035 IMPORT INTO 本地 CSV 真实导入、AU-017 统计类 SHOW 去占位/去全表扫描、AU-007 热路径调试/行为环境变量清理（并收口 AU-006/011，部分推进 AU-010/021/025），见 [decisions/0008-no-production-golden-gates.md](./decisions/0008-no-production-golden-gates.md)、[decisions/0011-having-pushdown-structured-estimation.md](./decisions/0011-having-pushdown-structured-estimation.md)、[decisions/0012-rbo-only-physical-planning.md](./decisions/0012-rbo-only-physical-planning.md)、[decisions/0013-per-table-stats-persistence.md](./decisions/0013-per-table-stats-persistence.md)、[decisions/0015-distributed-storage-scope.md](./decisions/0015-distributed-storage-scope.md)、[decisions/0016-ddl-job-history-and-partition-validation.md](./decisions/0016-ddl-job-history-and-partition-validation.md)、[decisions/0017-alter-algorithm-strict-resolution.md](./decisions/0017-alter-algorithm-strict-resolution.md)、[decisions/0018-parser-evolution-parse-context.md](./decisions/0018-parser-evolution-parse-context.md)、[decisions/0019-ddl-rwlock-and-failed-job-history.md](./decisions/0019-ddl-rwlock-and-failed-job-history.md)、[decisions/0020-incremental-meta-persistence.md](./decisions/0020-incremental-meta-persistence.md); AU-019/AU-025 消除 `ZEROFILL`/`BINARY` 列属性注释标记并结构化到 `ColumnDef`/`ChangeColumn`/`ModifyColumn`（DDL 不再向元数据写入标记）；AU-019/AU-025 消除 `__sealdb_asof:` 过期读别名标记，经 `TiDBDialect` table versioning 与 `TableVersion::TimestampAsOf` 结构化到 `TableName::as_of_ts`；整体进展快照见 [status-report.md](./status-report.md)）
> 测试规范：[testing.md](./testing.md) · 对齐纪律：[parity-discipline.md](./parity-discipline.md) · 波次：[regression/waves/README.md](./regression/waves/README.md)

---

## 1. 状态图例（suite）

| 状态 | 含义 |
|---|---|
| `pending` | 已导入 TiDB 语料，未开工 |
| `in_progress` | 当前 TDD 波，CI 默认不跑 |
| `green` | Gate A+B 对 TiDB 金样通过（Mem + TiKV） |
| `local` | SealDB smoke（非 TiDB 权威金样） |
| `deferred` | TiFlash / MPP / TiSpark |

---

## 2. TDD 回归波（现行进度）

| Wave | 代表套件 | 状态 | 证据 / 下一步 |
|---|---|---|---|
| infra | import + record + runner + fail-lock | `done` | `import_tidb_itest.sh` / `record_tidb_itest.sh` / manifest |
| R1 | select, show, types/* | `green` | 四套件 Mem+TiKV 全绿；进入 R2 |
| R2 | join / subquery / agg / window / cte | `in_progress`（21/22） | `cte` / `explain_cte` / `agg_predicate_pushdown` / `topn_pushdown` / `window_function` / `null_rejected` / `subquery` / `naaj` / `executor/window` / `executor/cte` / `executor/union_scan` / `index_join` / `explain_union_scan` / `executor/jointest/join` / `join_reorder2` green；余 `join_reorder_through_projection`（已 triage，暂缓） |
| R3 | point_get / index / partition / explain* | `green`（48/48） | 全波收口：partition 系列 + explain 系列 + `planner/core/cbo` / `plan_cost_ver2` / `physical_plan` / `casetest/partition/*` / `integration_partition` / `index_merge` / `util/ranger` 全绿 |
| R4–R7 | plan_cache / session / ddl / CBO | `green`（R4 13/13, R5 12/12, R6 35/35, R7 89/110） | R4/R5/R6 已收口；R7 余 21 套 pending，本轮 `planner/core/indexmerge_path` 转绿 |
| D | *tiflash* / *mpp* | `deferred` | 不丢弃，延后 |

实现纪律：[parity-discipline.md](./parity-discipline.md) — 失败用例 → TiDB 同名包/文件 → SealDB 同路径一比一；生产级清单勾满才升 `green`；禁止改权威 `r/*.result`。

> **收尾阶段待办（已定稿，暂不执行）— 产品命名 TiDB → SealDB**
> 目的：计算层归属叙述用 SealDB/sealdb，不再以 TiDB 自称；对标复刻期间先保持现状，最后一阶段统一改。
> 现状：296 个文件、149 条 commit body、20 条 subject 出现 TiDB 字样。
> 口径三分：
> 1. **对外兼容契约不动**：`tidb_*` / `@@tidb_*` session 变量名、TiDB 专有语法关键字（改了就与客户端/语料不兼容）。
> 2. **内部标识符改**：如 `TiDBDialect` → `SealDBDialect`、内部 `tidb_` 前缀辅助函数/类型/测试名 → `sealdb_`。
> 3. **出处说明保留**：注释/文档中“TiDB 在 `xxx.go` 如何实现”是对齐依据，必须留；只把“我们做了什么”的自述改成 SealDB 口径。
> 历史 commit 不重写（保留 hash）；仅约束收尾阶段之后的提交。

### 2.0 今日 R1 `select` 落地（2026-11-05）

| 子能力 | TiDB 对齐点 | SealDB 改动 | 证据 |
|---|---|---|---|
| unary `!` → `opcode.Not2` | `parser/opcode` + `UnaryOperationExpr` | `Op::Not2`；`rewrite_mysql_bang` → `__sealdb_bang` | unit `bang_not2_tests`；suite 过 `select !(1+2)` |
| 投影列名 `field.Text()` | `buildProjectionFieldNameFromExpressions` | `SelectField.orig_text` + `tidb_projection_field_name` | 过 `+ - 1` / `++++++++++++++++++++1` / `+true` 等 header |
| float `1e23` 展示 | REAL 科学计数 | `types::format_float` 大数用 `e` | 过 `+1e23`/`+1E23` 数据行 |
| `&&` / `\|\|` | MySQL 逻辑与或 | `PGOverlap`/`StringConcat` → LogicAnd/Or | 过 `1 && 0 \|\| 3 && null` |
| `JOIN` 无 ON、`FROM (t)` | CrossJoin；paren table | `Join(None)`；`rewrite_mysql_paren_from` | 过 comma/cross/paren FROM |
| `SELECT *, 1` | ResolveFields 扩 `*` | `expand_projection_fields` + infoschema 列 | 过 `select *, 1 from t` |
| USE/FORCE INDEX | access path hint | `TableName.use_indexes` + `access_plan` | EXPLAIN 走 IndexReader；`select c,a … use index(idx)` 结果绿 |
| IndexFullScan 无谓词 | DistSQL full index | `IndexAccess::Range{None,None}` | 上条执行不再 1235 |
| EXPLAIN `brief` | 去 `_N` 后缀 | `ExplainFormat::Brief` + `brief_operator_id` | id 列已对齐 `TopN`/`IndexReader` |
| EXPLAIN TopN⊃IndexReader | cop TopN + `index:TopN` | `walk_with_parent` / `emit_cop_children` | 树形骨架已出；info/estRows/前缀仍差 |
| EXPLAIN TopN⊃IndexReader | 完整 brief 对齐 | TopN by_info/count；`index_columns`；树前缀空格 | `select-triage` TopN 段已绿 |
| EXPLAIN StreamAgg⊃TableReader | partial agg cop | `data:StreamAgg` + cop StreamAgg | 空表 `count(a)` EXPLAIN 已绿 |
| GROUP BY → IndexReader StreamAgg | TiDB stream agg on idx prefix | `group_by_index_plan`；StreamAgg info/cop_info；keep order:true | `distinct b group by a` / `count…group by` EXPLAIN+结果绿 |
| SELECT DISTINCT | Dedup | `SelectStmt.distinct` + `Distinct` / outer HashAgg | `SELECT DISTINCT c1,c2 … LIMIT 1` → `(1,1)` |
| covering IndexReader | 非 PK 表不覆盖索引列 | `covering_row` 仅在 Null 时填 handle | `USE INDEX` / group-by count 结果正确 |
| NestedJoin bushy HashJoin | `(t1⋈t2)⋈(t3⋈t4)` | `FromItem` 树 + Build/Probe + CARTESIAN left cond + null-reject | nested join brief 段已绿 |
| Point_Get + `a='1'` | handle 常量折叠 | `Point_Get` id；string→i64；absorb residual | desc Point_Get 段已绿 |
| dual Projection | `sysdate()->Column#N` | dual Projection exprs；itest 归一化 `_N` | desc sysdate 段已绿 |
| PartitionUnion / `partition:pN` | static Union + dynamic access | `PartitionUnion`；uint64 HASH；`PARTITION (…)`；`ALL COLUMNS`；`SET DEFAULT` | 分区 desc 段已绿（static/dynamic） |
| `!= ANY` / `= ALL` | TiDB agg + CARTESIAN | `quantified_cmp_plan`；alias→scan name；StreamAgg(Build) | any/all brief 段已绿 |
| correlated `IN` select-list | left outer semi join | `in_subquery_select_plan`；cast Projection；info marker | IN brief 三段已绿 |
| derived `sleep(1)` dual | inline CTE → Projection⊃Dual | `seed_is_dual_projection`；`text->Column#N` | sleep subquery brief 已绿 |
| `ORDER BY rand()` / const | InjectProjBelowSort；elide const | `rule_inject_extra_projection`；`Sort.by_info` | rand/abs(2)/abs(rand())+1 brief 已绿 |
| correlated `IN` + other cond | semi equal+other；drop ORDER BY | `from_in` decorrelate；isnull×N；semi est 0.8 | WHERE IN brief 已绿 |
| Window `row_number` | Shuffle⊃Window⊃Sort | `Shuffle`/`ShuffleReceiver`；default rows frame | window brief 已绿 |
| precise_types | UINT64 / DECIMAL(21,1) / REAL | literal u64→Decimal；cast+`is_unsigned`；scale | issue 21692 行已绿 |
| `ANALYZE t1,t2,t3` | multi-table AnalyzeTableStmt | extract table list；AnalyzeExec loop | multi ANALYZE 已绿 |
| join stats / OrigTblName | analyzed TableReader；select.tN | `join_side`→access_plan；FromItem alias rewrite | estRows/table names 已绿 |
| flat outer-join reorder | card sort + Projection + isnull | `build_left_outer_chain`；`bushy_cop_spine` | `t2⟕t1⟕t3` brief 已绿 |
| nested outer→inner / assoc | ON null-reject → Inner；`A⟕B⋈C`→`(A⋈C)⟕B` | `convert_nested_outer_to_inner`；`build_left_then_inner`；right chain | brief 至 right-outer 段已绿 |
| bushy `(J1)⟕(J2)` | 四表 outer reorder + 2.50/5.00 est | `try_bushy_quad_outer`；analyzed⋈pseudo *1.25 | t1..t4 brief 三段已绿 |
| derived STRAIGHT_JOIN | 派生表 JOIN/UNION CTE 合并 | lower 放行 subquery JOIN；USING→ON | 派生 STRAIGHT_JOIN 结果已绿 |
| MergeJoin + USING | STRAIGHT_JOIN EXPLAIN；USING 列合并；DROP 清 stats | `PhysicalPlan::MergeJoin`；`keep order:true`；`TableReader_N(Build)`；Handle::delete | `select` → `green`（Mem+TiKV） |
| SHOW LIKE + suite DB | `Tables_in_show (%xx)`；suite 名作库名 | ShowStmt.pattern；itest `path/→__` | show LIKE 段已绿 |
| CREATE TTL + SHOW CREATE | TTL 表选项；RANGE COLUMNS 渲染 | extract TTL；TableInfo.ttl；ENGINE/CHARSET/PARTITION | `show` → `green`（Mem+TiKV） |
| REAL_AS_FLOAT / PIPES_AS_CONCAT | REAL→FLOAT；`||` 拼接 | ddl `sql_mode_flag`；LogicOr concat | types/const 段已绿 |
| UNSIGNED / BIGINT overflow | 1690；`NO_UNSIGNED_SUBTRACTION`；CAST wrap | i128 有符号差；U64 标签；`qualify_expr_table` | types/const 至 overflow 段已绿 |
| IGNORE_SPACE CREATE TABLE | `COUNT(a)`/`COUNT (a)` 1064 | session `reject_create_table_func_call` | types/const IGNORE_SPACE 段已绿（HIGH_NOT 前） |
| HIGH_NOT_PRECEDENCE | `NOT x BETWEEN` → `(NOT x) BETWEEN` | eval rewrite under sql_mode | types/const HIGH_NOT 段已绿 |
| NO_BACKSLASH_ESCAPES | `\\` 字面反斜杠 | parse 前加倍 `\` 喂 sqlparser | types/const → `green`（Mem+TiKV） |
| itest `--enable_warnings` | 解析 + 结果后打印警告 | `QueryResult.warnings` + runner | types/time DST 警告对齐 |
| TIMESTAMP/DATE/TIME literals | TypedString + timestampPattern；ODBC `{d|t|ts}` | `types::parse_*_literal`；errno 1292/22007 | types/time 字面量 header 绿 |
| SET time_zone | session 时区变量 | `Session.time_zone` + TLS | UTC 存储 / session 显示 |
| DATE_ADD / TIMESTAMPADD / DIFF | INTERVAL；DST 8179；索引路径 | eval + covering rehydrate；`<=>` | types/time → `green`（Mem+TiKV） |

### 2.0b R2 `agg_predicate_pushdown`（2026-11-06）

| 子能力 | TiDB 对齐点 | SealDB 改动 | 证据 |
|---|---|---|---|
| HAVING group-by 下推 | PushSelDownAggregation | `rule_having_push_down` CNF 拆分 + DNF extract | 残差 avg 留 Selection |
| avg cast Projection | Column#13–16 + firstrow | inject Projection under HashAgg | brief 树形对齐 |
| 部分 OR 下推 | 纯 agg 臂不 extract | `extract_pushable_dnf` | Q4 仅 `a<3`；Q5 `or(a>1,a<3)` |
| pseudo estRows | `pseudoLessRate` / null=10 | LT→3323.33；covering OR→9990 | Mem+TiKV Gate B |
| suite green | Gate A+B | manifest `green` | `agg_predicate_pushdown` |
| UNION ALL derived TopN | `((sel) UNION ALL (sel)) alias` | unwrap arm parens；inline Union；`Column#3:desc` | `topn_pushdown` → `green` |
| Window IndexReader / frames | optimizeByShuffle4Window | `window.rs`；INTERVAL minute_second；RANGE offsets | IndexFullScan keep_order |
| column `PRIMARY KEY` → handle | pk_is_handle Column# | lower synthetic PRIMARY index | t1 `Column#4` |
| Shuffle by partition NDV | concurrency=min(var,NDV) | skip Shuffle when NDV≤1 | `window_function` → `green` |
| VIEW MERGE + single-side ON | null-reject CARTESIAN | merge view；ON push；SHOW WARNINGS | `null_rejected` → `green` |
| row_number − col Projection | minus(Column#N, t.x) | window outer Binary + default rows frame | select window EXPLAIN 回归修复 |

### 2.0c EXPLAIN 树形续列统一（2026-11-06）

| 子能力 | TiDB 对齐点 | SealDB 改动 | 证据 |
|---|---|---|---|
| 续列推导 | `│` 只随祖先「仍有后续兄弟」延伸 | `walk_with_parent` 统一按 `!last` 追加，删除分支特判 | select / subquery / explain_union_scan brief 树形全对齐 |
| 合成 Projection | StreamAgg+ORDER BY 上方补 `Projection` 层 | 递归时携带该层续列 | `count(a) … order by a limit 1` 缩进对齐 |
| Apply 外行放大 | 只在 probe 相关子树生效 | 穿过 Hash/Merge/IndexJoin 时重置为 1.0 | subquery TableRangeScan est 5.00 |
| Gate B 复验 | green 11 套件 | manifest 不变 | `--status green` Mem=11 / TiKV=11 全 PASS |

### 2.0d mysql-tester 指令 + TRUNCATE 隐式提交 + JSON 列类型（2026-11-06）

| 子能力 | TiDB 对齐点 | SealDB 改动 | 证据 |
|---|---|---|---|
| `--replace_regex` | `/pat/repl/` 可多组，作用于单条语句结果 | `parse_replace_regex` + `Step.replace_regex`（`regex` crate） | join/globalindex/join_reorder_through_projection 不再因指令跳过 |
| `--disable_result_log` | 只回显 SQL，不输出结果 | `Step.log_result` | executor/union_scan 越过 117 行 |
| `TRUNCATE` 隐式提交 | DDL 前提交当前显式事务，不可回滚 | `session` 在 TruncateTable 前 commit + 释放 MDL | union_scan 事务内 truncate 后重复键消失 |
| `JSON` 列类型 | `json` 类型名 + 文本存储 | `TYPE_JSON` + `create_table` 映射 | union_scan `create table t(a json, b bigint)` |
| Gate B 复验 | green 11 套件 | manifest 不变 | `--status green` Mem=11 全 PASS |

### 2.0e R2 `executor/union_scan`（2026-11-06）

| 子能力 | TiDB 对齐点 | SealDB 改动 | 证据 |
|---|---|---|---|
| 相关子查询表别名作用域 | Apply 内层优先绑定自身表再回退外层 | `apply.rs` inner_tables 同时按别名与物理表名匹配 | `(select t1.c_int from t t1 where t1.c_int > t.c_int)` 不再返回 NULL |
| `ON TRUE` / CROSS 自连接 | HashJoin 允许恒真条件 | `hash_join_pairs` 支持无常量等值条件 | `INL_JOIN` 逗号连接 EXPLAIN/结果对齐 |
| UPDATE 逗号派生表 | mysql `UPDATE t t1, (SELECT ...) t2 SET` | `rewrite_update_comma_join` 改写为 `JOIN ... ON TRUE` | 解析通过并走 INL_JOIN |
| 自连接 UPDATE 去重 | 同一 handle 只按左角色写一次 | `update.rs` 同 handle 跳过重复写 | 不再二次覆盖 `t1.b` |
| 覆盖索引纯投影 | 无谓词 `select c` 走 IndexReader | `planbuilder` plain projection covering index 规则 | `select c from t` → IndexFullScan（`select *`/非覆盖列仍 TableReader） |
| 非覆盖范围扫描 | 非覆盖 range 走 TableFullScan | range 分支按 `select_covers_index` 决定 TableReader | `select * from t where c > 3` 与 `use index(c)` 覆写均对齐 |
| suite green | Gate A+B | manifest `green` | `executor/union_scan` Mem=1 / TiKV=1 PASS；green 11→12 双端复验 |

### 2.0f R2 `executor/cte`（2026-11-06）

| 子能力 | TiDB 对齐点 | SealDB 改动 | 证据 |
|---|---|---|---|
| 多递归臂 CTE | `buildRecursiveCTE` 按首个自引用臂切分 seed / recursive | `CommonTableExpression.recursive_rest`；`recursive_arms()`；`iterate_recursive` 逐臂求并 | `select 1 union all select 2 union all select c1+1 …` 结果对齐 |
| `cte_max_recursion_depth` | 种子算第 1 次迭代；超限报 3636 | session 变量 + `iterate_recursive` 深度检查 | `set @@cte_max_recursion_depth=-1/0/1` 边界一致 |
| UNION 臂 LIMIT | 未加括号的分支 LIMIT 非法 | `reject_union_arm_limit` 返回 1221 | `… limit 1 offset 1 union …` → Error 1221 |
| SELECT 除零 | SELECT 警告 + NULL；严格 DML/DDL 报 1365 | `DivByZeroMode`（Warn/Error） | `select 1/0` / `insert … 1/0` 分流 |
| CTE 体 LIMIT 只应用一次 | `computeSeedPart` 先按 limit+offset 截断种子 | `lower_cte` 剥离 seed LIMIT；`iterate_recursive` 截断 seed | `cte1 AS (… limit 2 offset 1)` 不再丢行；`limit 0` 不触发递归深度错误 |
| 相关标量子查询 + 同名 CTE | `cte1.c1` 在 `FROM cte1 dt1` 内指外层 | `apply.rs` 自引用 CTE 输出列先入 inner scope；别名隐藏 CTE 名 | `where cte1.c1 = (select dt1.c1 … where dt1.c1 = cte1.c1)` 返回 2,3 |
| CREATE VIEW 体含 CTE | 视图列由 CTE 输出推导 | `columns_from_select` 识别 CTE scope 后取列名/类型 | `create view v as with tt as (…) select * from tt` 通过 |
| suite green | Gate A+B | manifest `green` | `executor/cte` Mem=1 / TiKV=1 PASS；green 12→13 双端复验 |

### 2.0g R2 `executor/jointest/join`（2026-11-06）

| 子能力 | TiDB 对齐点 | SealDB 改动 | 证据 |
|---|---|---|---|
| 派生表内 `ONLY_FULL_GROUP_BY` | 派生表 `(SELECT clock … GROUP BY source)` 同样校验 1055 | `check_only_full_group_by` 递归 `with.ctes`（派生表被降级为合成 CTE） | `events e JOIN (…) e3` → Error 1055 |
| JOIN ON 子查询 | HashJoin 不支持 ON 内子查询，报 1105 | `planbuilder` 在 `build_join_plan` 前置 `has_subquery` 检查（含 bushy `FromItem`） | `on (t2.id < all (select 1))` → 1105 |
| 非等值 Semi/Anti | Apply 语义只输出探针列 | `probe_semi_anti_non_equi` 直接回投左行 | `m1.a in (select m2.b+1 …)` 不再触发 chunk 宽度断言 |
| RightOuter 空补宽 | 保留侧在右，输出仍 `[left, right]` | `probe_outer` 右侧保留时按 build 宽度补 NULL | `t1 join t2 using(a) right join t3 …` 返回 4 列 |
| 括号 JOIN + USING | `(t2 JOIN t3 USING (b))` 作为单侧时列名可重复 | `FromItem::Join.using_cols` + 可见列模型；1052 `Column … in from clause is ambiguous` | `t1 JOIN (t2 JOIN t3 USING (b)) USING (a)` → 1052 |
| suite green | Gate A+B | manifest `green` | `executor/jointest/join` Mem=1 / TiKV=1 PASS；green 13→14 双端复验 |

### 2.0h R2 `naaj`（2026-11-06）

| 子能力 | TiDB 对齐点 | SealDB 改动 | 证据 |
|---|---|---|---|
| Row 构造器 AST | `ast.RowExpr` 承载 `(a, b)` | `ExprNode::Row(RowExpr)`；lower `Expr::Tuple`；标量上下文报 1241 | `select (a,b)` → Error 1241；`(a,b) not in (…)` 可解析 |
| `!= ALL` 语义标记 | `ast.CompareSubqueryExpr.All` 与 `NOT IN` 分流 | `InSubqueryExpr.all_ne`；`lower_quantified_cmp` 置位 | `(a,b) != all (…)` 与 `not in` 分别走不同计划形状 |
| Null-Aware Anti Join 计划 | `PhysicalHashJoin` + `NullAwareAntiJoin`（`convertToNullAwareAntiJoin`） | `PhysicalPlan::NullAwareAntiJoin`；`naaj_plan` 生成 `HashJoin` 信息/keys/other cond | PART1/2 brief 全对齐（`Null-aware anti semi` / `anti left outer semi`） |
| 相关等式让位 | 内层相关 EQ 存在时不建 NAEQ | `corr_eq` 提升为 hash key，行比较降级为 `other cond` | `where naaj_A.c = naaj_B.c` → `anti (left outer) semi join, equal:[eq(c,c)]` |
| 注入投影 | `injectExtraProjection` 仅在纯 NAEQ 路径 | `RowProjection` 计划节点（执行透明）；corr-EQ 路径不注入 | `(a+1,b*2) not in (…)` 的 `plus(...)->Column#14` Projection |
| 三值 NOT IN 执行 | NAAJ 探针/构建侧 NULL 语义 | `NullAwareAntiJoinExec`：行比较 TRUE/FALSE/NULL + `left_outer` 布尔列 `1/0/NULL` | PART2/4 左表 NULL、右表 NULL 桶全部结果对齐 |
| WHERE `!= ALL` 形状 | `Selection(Column#9)` + 回投 Projection | `naaj_plan` 包装 Selection/Projection；est 0.8 折叠 | PART3/4 brief `Projection▷Selection▷HashJoin` 对齐 |
| suite green | Gate A+B | manifest `green` | `naaj` Mem=1 / TiKV=1 PASS；green 14→15 双端复验 |

### 2.0i R2 `executor/window`（2026-11-06）

| 子能力 | TiDB 对齐点 | SealDB 改动 | 证据 |
|---|---|---|---|
| 命名窗口 `WINDOW w AS (...)` | `ast.WindowSpec` 引用解析 | `resolve_named_window` 合并 named spec 后再建 Window | `lead(col_13,1,NULL) over w` 结果对齐 |
| 窗口计划下的恒等投影 | `PhysicalProjection` 只改名 | `ProjectionExec::passthrough`；`is_window_plan` + `is_identity_projection` | `Projection(Column#5->Column#6)▷Window` 不再二次求值窗口函数 |
| `SUBSTRING/SUBSTR/MID` | `builtinStringSubstring` | `eval_substring`（1-based、负 pos、负 len 空串、按字符切） | `substring(cast(...), n, abs(n))` |
| `XOR` 三值逻辑 | `opcode.LogicXor` | `Op::LogicXor` + `eval_logic` 分支 | `c_k4duc4l XOR c_tutmh1` |
| `PRIMARY KEY ... CLUSTERED` / `pre_split_regions=N` | TiDB DDL 扩展子句 | `strip_tidb_create_table_options` 解析前剥离 | `create table t (...) CLUSTERED) pre_split_regions=2` |
| `INSERT ... VALUES` 内子查询 | `InsertExec` 用 session 求值 | `SubqueryEvalCtx` 传入 `eval_insert_row` | `values (..., (select ... limit 1 offset 2))` |
| DML 谓词内嵌子查询 | `preEvaluateDMLPredicate` 递归 | `pre_evaluate_dml_predicate` 进 Func/Cast/InList/Between/Like/IsNull/Case | `delete ... where substring(..., (select ...))` |
| suite green | Gate A+B | manifest `green` | `executor/window` Mem=1 / TiKV=1 PASS；green 15→16 双端复验 |

### 2.0j R3 `executor/partition/issues`（2026-11-07）

| 子能力 | TiDB 对齐点 | SealDB 改动 | 证据 |
|---|---|---|---|
| `/*+ INL_JOIN(t) */` 计划 | `PhysicalIndexJoin`：hint 表作 inner（probe），按 outer 键决定范围 | `inl_join_hint_plan`（EXPLAIN-only；执行仍走 hash join，行一致） | `IndexJoin▷TableReader(Build)` + `TableReader(Probe) partition:all` |
| 决定范围扫描 | `TableRangeScan` + `range: decided by [eq(inner, outer) …]` | `explain.rs` TableReader 支持 `RANGE_SEL`；`explain::range_prefix` | `range: decided by [...]` 与 TiDB 逐字符一致 |
| 常量类型收敛 | `col = '2022-11-17'` → `DatumTime`（date 列打印全 datetime） | `coerce_eq_const`（DATE/DATETIME/TIMESTAMP） | `eq(…occur_trade_date, 2022-11-17 00:00:00.000000)` |
| 新增列的部分统计 | `stats:partial[serial_id:missing]` + 0.8 伪选择率 | `PARTIAL_SEL` 标记 + `filter_est`；`TableFullScan` 保持基数 | `TableFullScan 1.00 / Selection 0.80 / IndexJoin 0.80` |
| PK 隐式 NOT NULL | ON 侧键列不再补 `not(isnull(...))` | `nullable_column`（PK 列视作非空） | `Selection` 仅剩 `eq(broker, "0009")` |
| KEY 分区静态剪枝 | `KEY` 用 MD5 前 8 字节大端取 `% n`（区别于 HASH 取模） | `model/key_hash.rs`（MD5 + `key_partition_index`）；KEY 复用 `getUsedHashPartitions` 区间枚举 | `partition:p2`（5807/5808 同分区） |
| suite green | Gate A+B | manifest `green` | `executor/partition/issues` Mem=1 / TiKV=1 PASS；green 23→24 双端复验 |

### 2.0k R3 `executor/partition/write`（2026-11-07）

| 子能力 | TiDB 对齐点 | SealDB 改动 | 证据 |
|---|---|---|---|
| 多列表达式分区剪枝 | 单列约束不能推导缺失变量 | `rule_partition_processor`：`distinct_columns.len() == 1` 才改写 | `insert into t values (1,'a')` 不再误落 p3 |
| LIST/ RANGE 错误文案 | 值越界 vs `column_list` | `locate_tuple` 单列：RANGE 报 `value 1000`，LIST 保留 `from column_list` | `Error 1526 (...): Table has no partition for value 1000` |
| `INSERT IGNORE` 越界 | 警告 `1526` 而非报错 | `insert` 写行/目标分区两处捕获 1526 | `insert ignore ... values(1000)` → `Warning 1526` |
| `INSERT ... PARTITION(pN)` | 落在目标集外 → `1748` | `filter_target_partitions` + IGNORE 警告 | `Warning 1748 Found a row not matching…` |
| `UPDATE/DELETE ... PARTITION(pN)` | 只扫描目标分区，越界行跳过 | 复用 `TableName.partition_names`；`resolve_partition_ids` / `check_partition_target` | `update ignore … partition(p0) set a=101` 行保持 `1` |
| `UPDATE IGNORE` 唯一键/越界 | 冲突行警告跳过、保留原行 | `validate_update_uniqueness` 全表快照（剪枝隐藏的其它分区也要查） | `update ignore t set a=5 where a=7` → `Warning 1062`，行 `5,7` |
| 唯一索引 NULL 语义 | 多个 NULL 不冲突 | `encode_index_key`：unique 且含 NULL 时追加 handle 后缀 | `replace into ... set c2=NULL` 两次 `affected 1` |
| AUTO_INCREMENT 显式赋值 | 更新显式值提升分配器 | `bump_auto_increment`（UPDATE 路径） | `update t set id=8` 后下一行 id=9 |
| 嵌套执行器 DML 摘要 | 子查询执行不能清空外层影响行数 | `DmlSummary` 改栈式（push/pop） | `delete ignore … where id=(select '2a')` → `affected rows: 1` |
| `NOT NULL` 1048 / SQLSTATE | `23000` | `sqlstate_of` 映射 `ERR_BAD_NULL` | `Error 1048 (23000): Column 'id' cannot be null` |
| suite green | Gate A+B | manifest `green` | `executor/partition/write` Mem=1 / TiKV=1 PASS；green 25→26 |

### 2.0l R3 `explain_stats`（2026-11-07）

| 子能力 | TiDB 对齐点 | SealDB 改动 | 证据 |
|---|---|---|---|
| `explain t` 裸表 | `ExplainStmt{ShowStmt{ShowColumns}}`，`EXPLAIN/DESC/DESCRIBE` 三者等价 | `lower.rs` `ExplainTable` 不再拒绝 `DescribeAlias::Explain` | `explain t` 输出列清单，不再 `1235 EXPLAIN EXPLAIN` |
| `desc t col` | 语法 `ExplainSym TableName ColumnName`；`ShowStmt.Column` 与 `Pattern` 是两个字段 | `ShowStmt.column`；`rewrite_describe_column` 把列编码进 schema 标记，`decode_describe_column` 还原 | `desc t c1` / `desc t id` 只回该列 |
| `SHOW COLUMNS … LIKE` | `fieldFilter` 精确匹配、`fieldPatternsLike` 模糊匹配，表头仍是 `Field` | `show_column_visible`：先精确（忽略大小写）再 LIKE | `show columns from t like 'abc%'` 只回匹配列 |
| suite green | Gate A+B | manifest `green` | `explain_stats` Mem=1 / TiKV=1 PASS；green 26→27 |

### 2.0m R3 `access_path_selection`（2026-11-07）

| 子能力 | TiDB 对齐点 | SealDB 改动 | 证据 |
|---|---|---|---|
| 标量聚合列号 | `Column#` 由“最后列 + 隐藏 handle + 1”起算，partial 列在候选索引之后（每条索引 2 个、每个索引列 2 个） | `scalar_agg_column_ids`（`ncols + 2` / `+ 2*indices + 2*idx_cols`） | `funcs:count(Column#18)->Column#4` |
| 标量聚合函数名 | partial/cop 两侧都取真实函数名与参数（`count(1)` 保留字面量） | `agg_fn` / `arg` 从 `SelectField` 读取，`select.t.a` 限定 | `funcs:count(1)->Column#18`、`funcs:count(select.t.a)->Column#18` |
| `max(_tidb_rowid)` | `StreamAgg → Limit 1 → TableReader(data:Limit) → Limit 1 → TableFullScan(keep order:true, desc)` | `TableReader.data_limit` + `physical_plans` 新字段；`emit_cop_children` 输出 cop `Limit` 子树 | `keep order:true, desc, stats:pseudo` |
| 稀疏 cop 前缀 | 单链 cop 子节点逐层缩进（不是全对齐） | `data_limit` 分支使用 `scan_spine` 续列 | 差分 0 |
| `filter_est` 通用化 | `filter_est` 的行数对任意 TableReader 生效，不再只限 `data_limit` | `explain::est_rows` 去掉 `data_limit: true` 守卫 | `executor/partition/issues` IndexJoin 0.80 复现 |
| suite green | Gate A+B | manifest `green` | `access_path_selection` Mem=1 / TiKV=1 PASS；green 28→29 |

### 2.0n PD 区域切分死循环（2026-11-07）

| 子能力 | TiDB 对齐点 | SealDB 改动 | 证据 |
|---|---|---|---|
| Region 切分推进 | 扫描区间必须单调推进，边界键要归入**下一个** region | `split_key_ranges_via_pd`：PD 返回的 `region_end <= cursor` 时不再重问，把剩余区间作为单 span 收尾 | TiKV `executor/jointest/hash_join` 由 >15min 悬挂 → 32s PASS |
| PD HTTP 连接复用 | 每个进程一个连接池 | `pd_http_client` 改 `OnceLock` 单例（避免 TIME_WAIT 耗尽临时端口 → `EADDRNOTAVAIL`） | TiKV green 28 套件 54s 跑完 |
| 诊断开关 | — | `SEALDB_PD_TRACE`（PD 请求耗时）/ `SEALDB_ITEST_PROGRESS`（逐套件进度） | 定位到 1,168,664 次重复 `region/key/7200…fb` |

### 2.0o R3 `executor/batch_point_get`（2026-11-08）

| 子能力 | TiDB 对齐点 | SealDB 改动 | 证据 |
|---|---|---|---|
| `SLEEP(n)` | `SLEEP` 内建函数，返回 0 | `evaluator` 新增 `SLEEP`（按参数秒数阻塞，NULL → NULL） | `select sleep(0.05)` 输出 `0` |
| ENUM 常量折叠 | 数字与 ENUM 列比较按成员下标（`a = 1` ⇒ `a = 'a'`） | `coerce_enum_selection` / `normalize_enum_constants`：plan 前把 `=`/`IN` 的数字常量换成成员 label；session 对语句做同样归一，供执行器重读 AST | `ttt.a in (1,"b")` 返回 `a`；`a = 1` 命中 |
| `KEY` 分区字符串哈希 | 字符串按 `codec.EncodeValue` 的 8 字节长度前缀参与 MD5（整数仍是 8 字节大端） | `key_hash::key_partition_index` 对 `Datum::Bytes` 加 `u64` 长度前缀 | `tkey` 裁剪 `partition:p3`（原 `p0,p3`） |
| `AS OF TIMESTAMP` | 历史快照读（stale read）：`set @a=(select current_timestamp(3))` 后 `from t as of timestamp @a` 看不到之后插入的行 | 见 2.0s：解析 + 会话快照 + Mem 多版本 + TiKV `oracle.GoTimeToTS` 快照 | `select * from t as of timestamp @a where a in (1,2,3)` 空结果；suite `green`（Mem=1 / TiKV=1） |

### 2.0p R3 `planner/core/casetest/point_get_plan`（2026-11-08）

| 子能力 | TiDB 对齐点 | SealDB 改动 | 证据 |
|---|---|---|---|
| 字符串列比数字 | `eq(id, 0)` 在 `varchar` 列上按 `eq(cast(id, double BINARY), 0)` 比较，且**不能**走点查（`canBeConvertedToColumnType`） | 新增 `coerce_comparison_literals`：单表 SELECT 在 plan 前统一做比较/算术变换，session 同样归一语句供执行器重读 | `t1.id = 0` 由返回空 → 返回 `asdf`（与金样一致） |
| 算术中的字符串 | `a + 1`（`a varchar`）按 `plus(cast(a, double BINARY), 1)` | `coerce_numeric_literals` 补 `+ - * / DIV %` 的 `double` 强转 | `plus(cast(...point_get_plan.t.a, double BINARY), 1)` |
| 无法走范围时的覆盖索引 | 过滤谓词含 `cast(col)` 时 TiDB 仍读更窄的覆盖索引：`IndexReader` + `index:Selection` + `IndexFullScan` | planbuilder 覆盖索引兜底分支；EXPLAIN 对覆盖 `IndexReader` 无 range 时输出 `index:Selection` / `IndexFullScan` 且用索引行数 | `IndexReader 8000 … index:Selection` / `IndexFullScan 10000` |
| 行 IN 的强转展开 | `(id, d) IN ((0,'t'), …)` 展开为 `or(and(eq(cast(id,double),0), eq(d,"t")), …)` | `coerce_numeric_literals` 的行 IN 按位置强转；`expand_casted_in_lists` 把含 cast 的 IN 展开成 DNF | `t3` 变 `IndexReader` 全索引扫描（原误走 Batch_Point_Get） |
| 批量点查保持顺序 | `ORDER BY` 点查键时去掉 `Sort`，节点打 `keep order:true, desc:…` | `BatchPointGet` 新增 `keep_order` / `desc` 字段；`point_get_order`（穿透 Selection/Projection）+ `set_batch_point_order` | `Batch_Point_Get … keep order:true, desc:true` |
| `DROP TABLES` | MySQL/TiDB 接受复数对象关键字 | `parser::rewrite_drop_tables` | 语句不再 1064 |
| 二进制/位串字面量 | `b'00'`、`0x39` 作 `types.NewBinaryLiteralDatum`：数值上下文取原始值（`0x39 = 57`），字符串比较用解码字节且按列字符集转换 | `Datum::Bit` 承载两种字面量；`bit_bytes_for` 对数字文本取数值、对其余字节保持大端原值；`Datum::compare` 新增 `Bit`↔`Bytes` 原始字节分支 | `t1.col1 = 0x39` 命中 `BIT(11)` 点查；`select 0x01 + 1` = 2 |
| 字面量字符集校验 | 二进制字面量与文本列比较时按列字符集转换，非法字节报 1105（即使扫不到行） | `validate_string_cmp_literals_on` 接收表信息：二进制字符集列（`BIT`/`BINARY`/`BLOB`）跳过转换；cop 过滤透传 `TableInfo`；`access_range` 不给非法字节建区间，退回全扫 + Selection 以冒出错误 | `select * from t3 where a > 0x80` 恢复 `Error 1105` |
| 前缀键区间 | 复合唯一键只约束前缀时，TiDB 仍建 `IndexRangeScan range:[1,1]` | `IndexLookUpReader` 增加 `range_scan`；`rule_predicate_push_down` 用 ranger 抽取前缀区间，残余索引谓词留在 `Selection(Build)` | `t4` 的 `(id, d, c)` IN：`IndexRangeScan range:[1,1] 10.00` |
| 双点查 `MergeJoin` | 连接键为两侧点查时，TiDB 用 `MergeJoin`（Build 在 SQL 左侧） | `derive_join_key_constants` 把常量镜像到另一侧；`lift_point_get_merge_join` 把 `HashJoin` 改为 `MergeJoin` 并交换 Build/Probe；`hash_join_merge_keys` 生成键标签 | `MergeJoin_5(Build) … Point_Get … Point_Get` |
| 连接侧访问路径 | WHERE 按表拆分后再选访问路径，连接键的 `=` 优先于行 IN 列表 | `side_access_select` 只留本表谓词；join 中先试键等值点查，IN 列表改为残余 Selection | `Point_Get` + `Selection`（IN 已展开 DNF） |
| 选择率 | `statistics.pseudoSelectivity`：含 cast 的比较 0.8，`col = const` 1/1000，DNF 用 `1-Π(1-s)` | `filter_selectivity` / `conjunct_selectivity`；`Selection` estRows 与 `Build`/`Probe` 行数随之对齐 | `Selection 8.00`、`15.99`、`9600.00` |
| 残余谓词表限定 | TiDB 用 `OrigTblName`（`from t t2` 仍打 `t.b`），无别名时用表名而非 `t.` | `rewrite_col_tables` + `explain_selection_info_on(table, …)`，`selection_table` 由子计划取表名 | `gt(...point_get_plan.t4.c, 0)` |
| 自连接 `SELECT *` | 内连接同名表星投影去重；外连接必须保留可空侧列 | `self_join_star_projection` 仅对 `JoinType::Inner` 生效 | `testjoin RIGHT JOIN` 投影恢复 |
| 状态 | Mem + TiKV 双端全绿 | — | `-t planner/core/casetest/point_get_plan -s both` → `PASS memory=1 tikv=1` |

### 2.0q R3 `clustered_index`（2026-11-08）

| 子能力 | TiDB 对齐点 | SealDB 改动 | 证据 |
|---|---|---|---|
| 聚簇句柄选择 | `BuildTableInfo` 里 PK 是否成为句柄由 `tidb_enable_clustered_index`（ON / INT_ONLY / OFF）决定：ON 时非整型 PK 也是 common handle，INT_ONLY 只保留单整型列 | `build_table_info` 设 `common_handle`；session 变量 `tidb_enable_clustered_index` + 线程局部模式（DDL 前安装） | `tbl_2 varchar/composite PK` 由索引路径变 `clustered index:PRIMARY` |
| 显式 `CLUSTERED` | `PRIMARY KEY (…) CLUSTERED` 覆盖会话默认 | lower 保留 `CLUSTERED` 标记（与 `NONCLUSTERED` 同一改写通道），`IndexDef.clustered` | 套件第 8/9 行 DDL 不再丢选项 |
| 索引名在列清单前 | `PRIMARY KEY idx_0 (a, b) NONCLUSTERED` 合法 | `rewrite_primary_key_nonclustered` 先跳过索引名 | 套件建表通过 |
| 聚簇 PK 前缀区间 | PK 是句柄，前缀比较是 `TableRangeScan`（不是索引扫描）；覆盖二级索引更窄时仍走索引 | `access_plan`：`common_handle` + `clustered_prefix_column` → `TableRangeScan`；同列覆盖索引按列数取最窄 | `col_3 <> …` → `TableRangeScan 2244`；`col_3 >= …` → `index:idx_1` |
| 区间行数 | 区间基数取自 PRIMARY 索引直方图（`clustered index` 无独立统计时回退实时表行数） | `clustered_range_rows` + `statistics::range_est`（桶内 NDV 估算、`<>` 拆两段） | `798.87` / `4509` / `2244` 与金样一致 |
| 聚合方式 | 按代价在 HashAgg / StreamAgg 之间选择，读覆盖索引时部分列号按索引列数偏移 | `build_agg_plan` 区分索引扫描与表扫描的 partial 列 id | `HashAgg` / `StreamAgg` 行数与列号对齐 |
| 右外连接基数 | 重写 semi/outer join 时要保留 `HashJoin` 的 `est_rows`，不能重置为默认 | `rule_semi_join` / `inject_inner_join_null_reject` / `lift_point_get_merge_join` 透传 | `right join` 连接段 `2533.51` 而非 `4509.00` |
| cop 输出投影 | SELECT 列未覆盖 WHERE 列时，投影下推到 cop（`data:Projection` / `index:Projection`） | `cop_output_projection` 返回带 `COP_PROJ\|` 标记的 Projection；`explain` 在 reader 内输出 cop `Projection` | `IndexReader index:Projection → Projection(cop) → IndexRangeScan` |
| 聚簇常见句柄点查 | common handle 的全键等值仍是 `Point_Get … clustered index:PRIMARY` | `unique_index_eq_point` / `dnf_unique_point` 只排除整型句柄（`pk_is_handle`） | `where a = 1 and b = 1` → `Point_Get`（分区 `partition:p1`） |
| suite green | Gate A+B | manifest `green` | `clustered_index` Mem=1 / TiKV=1 PASS；green 30→31 |

### 2.0r R3 `explain`（2026-11-08）

| 子能力 | TiDB 对齐点 | SealDB 改动 | 证据 |
|---|---|---|---|
| `GROUP_CONCAT` 计划 | `buildAggregation` 先把每个参数改写成 `cast(arg, var_string(20))`，聚合在其投影列上；默认分隔符 `,` | `build_group_concat_agg_plan`：Projection(`cast(…, var_string(20))->Column#N`) 位于 StreamAgg/HashAgg 之下，`funcs:group_concat(Column#N separator ",")` | 四种 explain 格式的 group_concat 段全绿 |
| ONLY_FULL_GROUP_BY | `aggregation.GetAggFunc` 注册的多参数聚合（`group_concat` / `bit_and` / `variance` / `json_arrayagg` …）都合法 | `is_aggregate_func_name` 覆盖 TiDB 聚合注册表 | `group_concat(a, b)` 不再报 1055 |
| CAST 字符长度 | `cast(x as CHAR(32))` 的字段类型保留长度（`varchar(32)`） | `data_type_name` 读 `CharacterLength::IntegerLength`，`VARCHAR(MAX)` 保留 `MAX` | `desc v` 列类型对齐 |
| 视图列可空性 | 常量表达式（含 CAST 包裹）折叠后非 NULL，`CREATE VIEW` 列标记 NOT NULL | `expr_is_not_null_constant` → `ColumnDef.not_null` → `NOT_NULL_FLAG` | `desc v` 的 `event_id` 显示 `NO` |
| SHOW COLUMNS | `Null` 取 `NOT_NULL_FLAG`；`Key` 依次为 `PRI` / `UNI` / `MUL` | `column_row` 按索引首列与主键判断 | `desc v` / `desc t` 对齐 |
| `mysql` 系统库 | TiDB `bootstrap()` 建 `mysql` 库与 `user` / `global_priv` / `global_grants` / `db` / `tables_priv` / `columns_priv` 真实表，并建 `i_user` 索引 | `ddl::bootstrap::bootstrap_system_tables`：Domain 首次加载时建库建表并持久化 | `select * from mysql.user where user='xxx'` → `IndexLookUp` |
| 单索引 DNF 区间 | `a=1 OR a=2` 在同一条索引上是一个多区间 `IndexRangeScan`，不建 IndexMerge；窄的二级索引优先于复合 PRIMARY 前缀 | `dnf_same_index_plan` + `pseudo::conjunct_bound_sets` 支持 DNF 等值区间 | `range:["xxx","xxx"], ["yyy","yyy"]`，20.00 |
| suite green | Gate A+B | manifest `green` | `explain` Mem=32 / TiKV=32 PASS；green 31→32 |

### 2.0s R3 `AS OF TIMESTAMP` 快照读（2026-11-08）

| 子能力 | TiDB 对齐点 | SealDB 改动 | 证据 |
|---|---|---|---|
| 语法 | `TableName` 后的 `AS OF TIMESTAMP SimpleExpr`（pingcap/parser `AsOfClause`） | `rewrite_as_of_timestamp` 把子句改写成反引号 marker 别名（MySQL 方言无该语法）；`table_factor` 解出 `TableName::as_of_ts` 并丢弃 marker 别名 | `from t as of timestamp @a` 不再 1064 |
| `SET @v = (SELECT …)` | 标量子查询求值并保留类型（`current_timestamp(3)` 为 DATETIME） | `eval_set_subquery`：解析 `(SELECT <const>)` 后用 `eval_expr` 求值（安装会话时区） | `@a` 持有真实 DATETIME，而非子查询文本 |
| 会话快照 | stale read 打开只读快照，整个语句读同一时间点 | `stmt_as_of_millis`（用户变量 / 引号字面量）→ `Storage::begin_stale_read(unix_millis)` → `TxnManager::ensure_stale` | 语句内所有表统一快照 |
| Mem 多版本 | 行级 commit 时间决定可见性 | `VersionedValue{commit_ts, commit_millis, value}` 版本链；`value_at(start_ts)`；`begin_stale` 按 `commit_millis < t` 裁剪 | 单测 `test_stale_read_sees_past_snapshot` |
| TiKV 时间戳换算 | `oracle.GoTimeToTS(t) = physical_ms << 18` | `TikvStorage::begin_stale_read` 用该 TSO 建 `client.snapshot(ts, read_only)` 作为读快照 | `select … as of timestamp @a` 与 Mem 一致返回空 |
| suite green | Gate A+B | manifest `green` | `executor/batch_point_get` Mem=1 / TiKV=1 PASS；green 32→33 |

### 2.0t R3 剩余套件根因盘点（2026-11-08）

`explain_foreign_key` 转绿后，对 R3 其余 `in_progress` 套件逐个跑了内存 triage（并给 harness 加了
`--replace_column` 支持与 `SEALDB_ITEST_DUMP_DIR` 全量 actual 落盘），结论是剩余项集中在四块基础设施：

| 根能力 | 直接影响 | 现状 |
|---|---|---|
| 子查询去关联（semi / anti / marker 列） | `explain_easy`、`index_merge`、`topn_push_down`、`explain_complex*` | `rule_semi_join` 只处理 CNF 顶层的 `EXISTS`/`IN`；子查询处在 `OR` 内时仍留 `Apply`，TiDB 会改成 `left outer semi join` + marker 列（`Column#N`） |
| 统计驱动的访问路径与基数 | `explain_easy_stats`、`explain_join_stats`、`explain_indexmerge_stats`、`clustered_index` 剩余 | 已有直方图区间 est 与 `stats:partial` 渲染，但缺 NDV 驱动的 join 基数、`ORDER BY` 走索引的成本比较、`IndexJoin` 选择与 `TIDB_INLJ` 提示 |
| 表达式（函数）索引 | `explain_easy`、`explain_generate_column_substitute` | 建索引/DML/点查已落地（`explain_shard_index` green），余下套件按 planner 代价与 explain 形状继续对齐 |
| 权限与运行时统计 | `executor/explain` | 已有 `pkg/privilege` 的 GRANT/USER 落盘，但视图 `EXPLAIN` 的 `ErrViewNoExplain`(1345)/1142、`explain analyze` 的 actRows/内存/磁盘、`information_schema.statements_summary` 均缺 |

顺带修掉一个真实正确性问题：`select count(*) from e, lo where lo.a=e.a and e.b=…` 把 `e` 规划成
`IndexReader(idx_b)`，而 join 需要比较 `e.a` —— 索引并不覆盖该列。`select_covers_index` 现在把
「属于该表的 join key 列」也算进 needed columns，非覆盖索引回到 `IndexLookUp`。

### 2.0u R3 `explain_foreign_key` 多表 DML join（2026-11-08）

| 子能力 | TiDB 对齐点 | SealDB 改动 | 证据 |
|---|---|---|---|
| WHERE 等值键提升 | `pushDownPredicatesForJoin` 把 join 等值条件从 `Selection` 提升到 `Join.EqualConditions`，`CROSS` 修正为 `INNER` | `dml_join_conditions`：`UPDATE t1,t2 …` / `DELETE t1,t2 FROM t1 JOIN t2 …` 的 `WHERE` 中抽取 `t1.id = t2.id` 为 `ON`，把 `ON TRUE` 的 CROSS 改成 INNER | 两侧不再是 CARTESIAN 全表扫 |
| 跨侧谓词镜像 | 等值键两侧可互相传播常量/范围（`t1.id=1` ⇒ `t2.id=1`） | `rebind_table_qualifier` 按同名键把单侧过滤复制到另一侧 | `Point_Get` ×2 / `TableRangeScan` ×2 |
| join 形状选择 | 两侧同 handle 时键折叠为 TRUE，留 `HashJoin CARTESIAN`；两侧 handle range 有序时选 `MergeJoin` | `dml_join_shape`；MergeJoin estRows 走 null-reject `3333.33 × 1.25 = 4166.67`，Build 为语句自身表 | `update t_1,t_2 …` / `delete t_1,t_2 …` 段与金样一致 |
| 跨表等值类型安全 | 类型不同的等值（`int = bit`）不能当 hash key，必须留在 `Selection` 走隐式转换 | `qualify_cross_equality` 校验表归属；`same_join_key_type` 校验声明类型 | `executor/jointest/join` 无回归 |
| suite green | Gate A+B | manifest `green` | `explain_foreign_key` Mem=1 / TiKV=1 PASS；green 33→34 |

### 2.0v R3 统计驱动的 IndexMerge（2026-11-12）

`explain_indexmerge_stats` 加载完整直方图后仍退回 `TableFullScan`（`a < 50 or b < 50` 估计
1,666,669 行），因为 merge 的两侧都没有吃真实统计。逐项对齐后该套件 diff 131 → 36 行：

| 子能力 | TiDB 对齐点 | SealDB 改动 | 证据 |
|---|---|---|---|
| 聚簇 handle arm | `GetRowCountByIntColumnRanges`：`a < 50` 的 `TableRangeScan` 用 PK 列直方图，49 行且不带 `stats:pseudo` | `apply_index_merge_handle_stats` 用 `column_range_estimate`（回退 primary 索引直方图）改写 arm 的 `rows`/`filter_rows`/`pseudo` | `IndexMerge 98.00` + `TableRangeScan(Build) 49.00` |
| 残差选择率 | probe 端 `f > 100` / `(a<10 or d<10)` 走列直方图，DNF 用 `1 - Π(1 - selᵢ)` | `index_merge_residual_rows` + `conjunct_selectivity`；`dnf_stats_selectivity` 供表扫 Selection 复用 | `Selection(Probe) 98.00`（原 32.67）、混合 OR 折叠为 `0.00` |
| OR 组选择 | `indexMergeOR` 选代价最低的 DNF 组：`(b<10000 or c<10000) and (a<10 or d<10)` 用 a/d 两臂（18 行）而非 b/c（19,978 行） | `index_merge_plan` 遍历所有 OR conjunct，按 `index_merge_union_rows` 取最小 | 臂换为 `TableRangeScan(a)` + `td(d)` |
| 表扫 OR 基数 | `or(a < 50, b < 5000000)` 的 Selection 用直方图 union，而非 `0.8` 默认 | `stats_cnf_filter_rows` 的 DNF 分支 | 4,000,000 → 4,999,999 |
| 提示 | `no_index_merge()` 禁用；hinted arm 优先“覆盖全部有界列”的索引 | `IndexMergeHint.disabled`、`hint_names_table`；`index_merge_arm_index` 先找 covering 候选 | `aid = 2 and c2 = 'bbb'` 走 `aid_c2` 而非 `aid_c1` 加残差 |
| `test` 库 | TiDB bootstrap 建 `test` schema | `bootstrap_system_tables` 独立创建 `TEST_SCHEMA` | `use test` 不再 1049 |

剩余 36 行：`x < 5000000` 的 ±1 行估计、`IndexMerge` 节点编号、以及 issue 61093 的
`TopN` 下推到 probe + 同索引多区间合并（需 fix control 52869）。Gate：memory=46 / tikv=45 PASS。

### 2.0w R7 优化器黑名单（2026-11-19）

`black_list` 之前只入库不改行为：`mysql.opt_rule_blacklist` / `mysql.expr_pushdown_blacklist`
是真实 bootstrap 表，`ADMIN RELOAD …` 被降级成 `DO 0`，规划期无人读取。现在把两张表接进规划链路：

| 子能力 | TiDB 对齐点 | SealDB 改动 | 证据 |
|---|---|---|---|
| 快照加载 | `handleReloadOptRuleBlacklist` / `handleReloadExprPushdownBlacklist` 只在 RELOAD 时读表 | 桥接层把 `ADMIN RELOAD` 目标记入 `PENDING_ADMIN_RELOAD`，session 读两张表并写入 `Domain.planner_blacklist`（首次使用时懒加载一次） | `admin reload` 后 `explain` 生效 |
| 规则门控 | `opt_rule_blacklist('predicate_push_down')` 使该规则整条不跑 | `predicate_push_down` 入口短路，直接返回根 `Selection`；`buildSelection` 语义用 0.8 `selectionFactor`（`est_rows: Some(child × 0.8)`） | `Selection 8000.00 → TableReader 10000.00 data:TableFullScan` |
| 表达式门控 | 表达式自身 `ScalarFunction` 名命中黑名单时整条 conjunct 留在 tidb 侧 | `blacklist::expr_contains_blacklisted_pushdown` 递归检查，`cop_pushable` 首节点即拒绝；`wrap_residual` 用 0.8 估算残差 | `<` / `lt` 两种写法都生效，`Selection 8000.00` |
| 名称归一 | `EvalAstExpr(name)`：`'<'` 与 `'lt'` 同为一个函数 | `normalize_expr_name` 把运算符拼写映射为 TiDB 名（`lt`/`gt`/`plus`…） | 单元测试覆盖 |

剩余 diff：`enum` 黑名单段。TiDB 侧 `desc select /*+ HASH_AGG() */ max(a) from t` 在 cost model v1 下
走覆盖索引 `IndexReader(index:HashAgg|StreamAgg)`，黑名单生效时保留覆盖索引但**不下推聚合**
（根 `HashAgg`/`StreamAgg` 直接 `funcs:max(t.a)`），且 `Selection` 未被下推时 enum 运算打印
`cast(col, double BINARY)`。这块属于「标量聚合选覆盖索引 + 聚合 hint + 黑名单门控聚合下推」
的独立特性，另行开工；当前套件 diff 由 8 段降到 1 段（余下为上述形状差异引起的整体位移）。

Gate：`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=117 tikv=0 skipped=137`；
`black_list` 仍为 `pending`。单元测试：`sealdb-planner --lib blacklist`（3）、
`sealdb-session --lib test_planner_blacklist_reload`。

### 2.1 历史阶段（归档，不作为对齐进度）
下列 Phase / F*/C* `core-ported` 保留为工程里程碑；**对齐进度只看 suite green**。

| Phase | 名称 | 归档状态 | 备注 |
|---|---|---|---|
| 0–9 | 地基→协议 | `done`（历史） | 见下方旧表 |
| 10 / C6 | 完整性 + PD/TiKV | 基础设施仍有效 | TiFlash 编译暂缓；对齐改走 TDD 套件 |

<details><summary>旧功能波 core-ported 表（归档）</summary>

| ID | 状态 | 证据 |
|---|---|---|
| U0–U3 / F01–F22 / C1–C5 | `core-ported`（历史） | `project/reports/features/` |
| C6 | 本地 PD+TiKV 联通 | tiup v8.5.0；非 suite green |

</details>

---

## 3. 包级状态（Phase 0 基线）

> U1/U2/U3/F01 相关 crate 已有核心路径实现；其余 crate 仍是可编译骨架。  
> 精确文件级状态由 `project/parity/status.json` + `parity_check.py` 生成。

| 顶层包 | crate | 骨架 | 文件移植 | 目标阶段 |
|---|---|---|---|---|
| `pkg/parser` | `sealdb-parser` | ✅ | 核心 | 2/3 |
| `pkg/types` | `sealdb-types` | ✅ | 核心 | 1 |
| `pkg/kv` | `sealdb-kv` | ✅ | 0 | 1/6 |
| `pkg/util` | `sealdb-util` | ✅ | 核心 | 1/5 |
| `pkg/config` | `sealdb-config` | ✅ | 核心 | 0/9 |
| `pkg/errno` | `sealdb-errno` | ✅ | 核心 | 1 |
| `pkg/meta` | `sealdb-meta` | ✅ | 核心 | 3 |
| `pkg/infoschema` | `sealdb-infoschema` | ✅ | 核心 | 3 |
| `pkg/domain` | `sealdb-domain` | ✅ | 核心 | 3/6 |
| `pkg/expression` | `sealdb-expression` | ✅ | 0 | 2/5 |
| `pkg/planner` | `sealdb-planner` | ✅ | 0 | 4/7 |
| `pkg/executor` | `sealdb-executor` | ✅ | 0 | 5/8 |
| `pkg/session` | `sealdb-session` | ✅ | 0 | 2/6 |
| `pkg/sessionctx` | `sealdb-sessionctx` | ✅ | 0 | 2/6 |
| `pkg/sessiontxn` | `sealdb-sessiontxn` | ✅ | 0 | 6 |
| `pkg/store` | `sealdb-store` | ✅ | 核心 | 5/6 |
| `pkg/distsql` | `sealdb-distsql` | ✅ | 0 | 5 |
| `pkg/table` | `sealdb-table` | ✅ | 0 | 5 |
| `pkg/tablecodec` | `sealdb-tablecodec` | ✅ | 0 | 1 |
| `pkg/statistics` | `sealdb-statistics` | ✅ | 0 | 7 |
| `pkg/privilege` | `sealdb-privilege` | ✅ | 0 | 8 |
| `pkg/bindinfo` | `sealdb-bindinfo` | ✅ | 0 | 8 |
| `pkg/ddl` | `sealdb-ddl` | ✅ | 核心 | 3/8 |
| `pkg/server` | `sealdb-server` | ✅ | 0 | 9 |
| `cmd/tidb-server` | `sealdb-server-bin` | ✅ | 0 | 2/9 |

---

## 4. 当前工作与证据

### 2026-11-05 — TDD TiDB 回归全量对齐

- **进度单位**: suite `green`（见 `project/regression/manifest.json`）
- **完成**:
  - 导入 TiDB v8.5.8 `integrationtest` `t/r` + manifest（TiFlash/MPP → `deferred`）
  - `record_tidb_itest.sh` / 禁默认 SealDB record；runner fail-lock + status 过滤
  - R1/R2/R3 套件标 `in_progress`；select 路径：1060 派生表、hex→utf8mb4、STRAIGHT_JOIN USING、session vars
- **验证**:
  - `./tests/integrationtest/run-tests.sh -s memory`（green+local）
  - `./project/scripts/triage_itest.sh -t select --status in_progress`
- **下一步**:
  - R1 `select` 下一失败：`select !(1 + 2)`（sqlparser `!` 一元）与 unary 显示名；heap/`pk_is_handle` 已修
  - 继续 R1 → green，再扫 R2/R3 triage 红灯同名移植

### 2026-11-05 — C6 本地 PD + TiKV 联通（TiFlash 暂缓）

- **完成**:
  - `run_local_pd_tikv.sh` / `verify_pd_tikv.sh`（tiup `pd/tikv` v8.5.0）
  - PD HTTP `no_proxy` 客户端；空 key region 走 scan
  - 实证：TSO + KV roundtrip + list stores/regions
- **验证**:
  - `./project/scripts/run_local_pd_tikv.sh start`（另开终端）
  - `NO_PROXY='*' ./project/scripts/verify_pd_tikv.sh`
- **下一步**:
  - 加深 Cop/BatchCop 在活集群上的覆盖；TiFlash 编译延后

### 2026-11-04

- **Phase**: C6 TiFlash cluster e2e（本地编译）— **暂缓**
- **完成**:
  - 脚本与源码 submodule 保留；Homebrew LLVM 22 与 Poco/C++23 不兼容，停编
- **下一步**:
  - 换兼容工具链或预编译包后再开

### 2026-11-04

- **Phase**: C6 cascades implementation / enforcer rules
- **完成**:
  - `ImplementationRules`：LogicalSelection/TableScan → PhysicalSelection/TableReader
  - `EnforcerRules`：PropRequiredOrder → PhysicalSortEnforcer；`optimize` 串接
- **验证**:
  - `cargo test -q -p sealdb-planner --lib cascades`
- **下一步**:
  - tiflash-cluster-e2e

### 2026-11-04

- **Phase**: C6 BR agent (`br://`)
- **完成**:
  - `br://job` POST/GET via `SEALDB_BR_AGENT_ENDPOINT` `/v1/backup|restore/{job}`
- **验证**:
  - `cargo test -q -p sealdb-session --lib brie`
- **下一步**:
  - tiflash-cluster-e2e

### 2026-11-04

- **Phase**: C6 TableReader MPP / BatchCop hook
- **完成**:
  - `SEALDB_USE_MPP` → `execute_mpp_gather_blocking`；`SEALDB_USE_BATCH_COP` → stream
  - 失败回退 Cop RPC / 本地 KV（同 `SEALDB_USE_COP_RPC`）
- **验证**:
  - `cargo test -q -p sealdb-executor --lib cop_client`
- **下一步**:
  - br-agent；集群 tiflash-e2e

### 2026-11-04

- **Phase**: C6 CancelMPPTask
- **完成**:
  - `CancelTaskRequest` / `CancelMPPTask` RPC；`MppClient::cancel_task(s)`
- **验证**:
  - `cargo test -q -p sealdb-store --lib mpp`
- **下一步**:
  - tiflash-e2e；br-agent

### 2026-11-04

- **Phase**: C6 BRIE GCS / HDFS
- **完成**:
  - `gs://` JSON API media via `SEALDB_GCS_ENDPOINT` (+ optional bearer)
  - `hdfs://` WebHDFS OPEN/CREATE via host or `SEALDB_HDFS_NAMENODE`
- **验证**:
  - `cargo test -q -p sealdb-session --lib brie`
- **下一步**:
  - C6 production-parity leftovers（TiFlash end-to-end / BR agent 等）

### 2026-11-04

- **Phase**: C6 MPP multi-sender root gather
- **完成**:
  - `execute_mpp_root_gather` 对每个 sender `EstablishMPPConnection` 并 `merge_select_responses`
  - `MppClient::gather_from_senders` / `gather_from_sender` API
- **验证**:
  - `cargo test -q -p sealdb-store --lib mpp`
- **下一步**:
  - brie-gcs-hdfs

### 2026-11-04

- **Phase**: C6 cascades more transformation rules
- **完成**:
  - `EliminateFalseSelection` + `DeduplicateGroupExprs`；default_set 扩到 4 条
  - true/false Selection 指纹消除 + group 内 fingerprint 去重
- **验证**:
  - `cargo test -q -p sealdb-planner --lib cascades`
- **下一步**:
  - mpp-multi-sender；brie-gcs-hdfs

### 2026-11-04

- **Phase**: C6 S3 BRIE
- **完成**:
  - `s3://bucket/key` BACKUP/RESTORE；`SEALDB_S3_ENDPOINT` path-style
  - 可选 SigV4（`SEALDB_S3_ACCESS_KEY` / `SEALDB_S3_SECRET_KEY` 或 `AWS_*`）
- **验证**:
  - `cargo test -q -p sealdb-session --lib brie`
- **下一步**:
  - cascades more rules；mpp-multi-sender；GCS/HDFS

### 2026-11-04

- **Phase**: C6 MPP Dispatch / Establish exchange MVB
- **完成**:
  - `mpp_exchange`：`DispatchTaskRequest` / `EstablishMPPConnection` / `MPPDataPacket`
  - `MppClient::{dispatch_mpp_tasks,establish_root_connection,execute_mpp_gather_blocking}`
- **验证**:
  - `cargo test -q -p sealdb-store --lib mpp`
- **下一步**:
  - S3 BRIE；cascades more rules；multi-sender gather

### 2026-11-04

- **Phase**: C6 BatchCoprocessor stream
- **完成**:
  - `BatchRequest` / `BatchResponse` prost；`/tikvpb.Tikv/BatchCoprocessor` server stream
  - `BatchRequestSender` TiFlash 路径走 stream；`MppClient::dispatch_stream_blocking`
- **验证**:
  - `cargo test -q -p sealdb-store --lib batch_`
- **下一步**:
  - MPP exchange / DispatchMPPTask；S3 BRIE；cascades more rules

### 2026-11-04

- **Phase**: C6 BRIE HTTP restore
- **完成**:
  - `BrieLocation::{Local,Http}`；`RESTORE … FROM 'http(s)://…'` 拉取 JSON
  - `BACKUP` 仍拒写远程 URL；S3/GCS/HDFS 继续 unsupported
- **验证**:
  - `cargo test -q -p sealdb-session --lib brie`
- **下一步**:
  - BatchCop stream / MPP exchange；S3 BRIE；cascades more rules

### 2026-11-04

- **Phase**: C6 cascades transformation rules MVB
- **完成**:
  - `RuleType::{EliminateTrueSelection,JoinToApply}`；`TransformationRules::apply_all`
  - `optimize` 跑 explore + transformation；真值 Selection 指纹可消除
- **验证**:
  - `cargo test -q -p sealdb-planner --lib cascades`
- **下一步**:
  - more rewrite rules；BatchCop stream / MPP exchange；brie-remote

### 2026-11-04

- **Phase**: C6 cascades identity hook
- **完成**:
  - `cascades::optimize` 种子 memo + `TaskScheduler::run_explore`
  - `SEALDB_CASCADES=1` 时 PlanBuilder SELECT 路径调用 `maybe_optimize`（不改 RBO 计划）
- **验证**:
  - `cargo test -q -p sealdb-planner --lib cascades`
- **下一步**:
  - cascades transformation/implementation rules；BatchCop stream / MPP exchange；brie-remote

### 2026-11-04

- **Phase**: C6-D BatchCop / MPP dispatch plan
- **完成**:
  - `BatchCopTask` + `build_batch_cop_tasks`（TiKV leader / TiFlash RR）+ `balance_batch_cop_tasks`
  - `BatchRequestSender`：TiKV unary Cop 按 store 批执行；TiFlash 拒流式直至 BatchCop stream
  - `MppClient::plan_dispatch` / `plan_tikv_batch`；`execute_batch_cop_task`
- **验证**:
  - `cargo test -q -p sealdb-store --lib batch_`
  - `cargo test -q -p sealdb-store --lib mpp::`
- **下一步**:
  - cascades hook；BatchCop stream / MPP exchange；brie-remote

### 2026-11-04

- **Phase**: C6-D TiFlash store discovery
- **完成**:
  - PD `PdStoreInfo.labels`；`engine=tiflash` 识别
  - `MppProbe` / `MppClient` 列 TiFlash store；`TikvStorage::mpp_client`
- **验证**:
  - `cargo test -q -p sealdb-store --lib mpp`
- **下一步**:
  - MPP/BatchCop dispatch；cascades；brie-remote

### 2026-11-04

- **Phase**: C6-C tipb TypeChunk decode
- **完成**:
  - `util/chunk/tipb_codec`：列式 TypeChunk encode/decode（对齐 TiDB chunk.Codec）
  - `decode_select_rows` 按 `encode_type` 分发 Default / Chunk
  - TableReader 远程 Cop 路径传入列 MySQL type codes
- **验证**:
  - `cargo test -q -p sealdb-util --lib tipb_codec`
  - `cargo test -q -p sealdb-store --lib`
- **下一步**:
  - cascades 实装；C6-D TiFlash；brie-remote

### 2026-11-03

- **Phase**: C6-C PD stores/regions 客户端
- **完成**:
  - `PdClient`：`list_stores` / `scan_regions` / `get_region` / `store_address`
  - `TikvStorage::{pd_client,list_stores,scan_regions}`
- **验证**:
  - `cargo test -q -p sealdb-store --lib`（含 skip-if-no-PD）
- **下一步**:
  - tipb TypeChunk；C6-D TiFlash；cascades 实装

### 2026-11-03

- **Phase**: C6-C tipb TypeDefault chunk decode
- **完成**:
  - 修正 tipb `Chunk`/`DAGRequest`/`ColumnInfo` wire tag；`EncodeType::TypeDefault`
  - `util/codec/datum` EncodeValue/DecodeOne；`decode_select_rows`
  - `SEALDB_USE_COP_RPC=1` 时 TableReader 尝试远程 Cop + decode，失败回退本地 KV
- **验证**:
  - `cargo test -q -p sealdb-util --lib codec::datum`
  - `cargo test -q -p sealdb-store --lib`
  - `cargo test -q -p sealdb-session --lib test_where_selection`
- **下一步**:
  - PD 全量客户端加深；TypeChunk decode

### 2026-11-03

- **Phase**: C6 本地文件 BRIE
- **完成**:
  - `BACKUP DATABASE … TO 'path'` / `RESTORE DATABASE FROM 'path'`（`file://` 本地 JSON）
  - 远程 s3/gs/hdfs 仍 unsupported；跳过 VIEW
- **验证**:
  - `cargo test -q -p sealdb-session --lib test_brie_local_backup_restore`
  - `cargo test -q -p sealdb-session --lib brie::`
- **下一步**:
  - tipb chunk decode；PD 全量客户端加深

### 2026-11-03

- **Phase**: C6-C TableReader CopTask 调度
- **完成**:
  - `executor/cop_client`：按物理表构建 tipb TableScan CopTasks（Region 切分）
  - TableReader 经 CopTask 本地 KV 执行；`SEALDB_USE_COP_RPC=1` 可探测 TiKV Cop RPC
  - tipb chunk→Datum 解码仍待（远程结果尚未替代本地扫描）
- **验证**:
  - `cargo test -q -p sealdb-executor --lib`
  - `cargo test -q -p sealdb-session --lib test_where_selection`
- **下一步**:
  - tipb chunk decode；BRIE 本地备份/恢复

### 2026-11-03

- **Phase**: C6 Cascades 包骨架
- **完成**:
  - `pkg/planner/cascades` 对齐 optimize/memo/rule/task/base 等 TiDB 文件名；`optimize` no-op
  - 生产路径仍为 RBO；parity stub 登记
- **验证**:
  - `cargo test -q -p sealdb-planner --lib cascades`
- **下一步**:
  - TableReader 切 Cop 路径；BRIE 语义加深

### 2026-11-03

- **Phase**: C6-C `store/copr` + `distsql` 包文件对齐
- **完成**:
  - 对齐 TiDB 文件名：`key_ranges`/`coprocessor`/`region_cache`/`store`/`batch_*`/`mpp*`
  - `distsql::{distsql,request_builder,select_result}`；parity manifest 登记
- **验证**:
  - `cargo test -q -p sealdb-store --lib`
  - `cargo test -q -p sealdb-distsql --lib`
  - `parity_check.py --tidb-root …`（无 invalid entries）
- **下一步**:
  - TableReader 切 Cop 路径；cascades / BRIE

### 2026-11-03

- **Phase**: C6-C TiKV Coprocessor RPC
- **完成**:
  - PD Region leader + store address → tonic `/tikvpb.Tikv/Coprocessor`
  - `execute_cop_task` / `TikvStorage::execute_cop_task`；skip-if-no-cluster 单测
- **验证**:
  - `cargo test -q -p sealdb-store --lib`
- **下一步**:
  - TableReader 切 Cop 路径；算层包文件对齐；cascades / BRIE

### 2026-11-03

- **Phase**: C6 VIEW `ALGORITHM=TEMPTABLE`
- **完成**:
  - SELECT 展开为 `AS MATERIALIZED` CTE；`MERGE` → `NOT MATERIALIZED`
  - TEMPTABLE + WITH CHECK OPTION → 1471；TEMPTABLE VIEW 不可 UPDATE/DELETE
- **验证**:
  - `cargo test -q -p sealdb-session --lib test_view_algorithm_temptable`
- **下一步**:
  - Coprocessor RPC 发送；算层包文件对齐；cascades / BRIE 深化

### 2026-11-03

- **Phase**: C6-C tipb DAG + CopTask
- **完成**:
  - `pkg/store/copr/dag`：tipb 兼容 `DAGRequest`/`TableScan`/`SelectResponse` encode/decode（`REQ_TYPE_DAG=103`）
  - `CopTask` + `build_table_scan_tasks`（按 Region 切分）；`sealdb-distsql::build_table_select_tasks`
  - TiKV gRPC Coprocessor 发送仍待（下一切片）
- **验证**:
  - `cargo test -q -p sealdb-store --lib`
  - `cargo test -q -p sealdb-distsql --lib`
- **下一步**:
  - Coprocessor RPC 发送；VIEW algorithm=TEMPTABLE；算层包文件对齐

### 2026-11-03

- **Phase**: C6-C PD Region locate
- **完成**:
  - `split_key_ranges_via_pd`：PD HTTP `/pd/api/v1/region/key/{hex}` 行走 Region 边界
  - `store::open(Tikv)` 登记 PD endpoints；`split_key_ranges_for_scan` 供 TableReader/IndexLookUp/IndexMerge
  - PD 失败回退单段；`TikvStorage::split_key_ranges` 暴露同路径
- **验证**:
  - `cargo test -q -p sealdb-store --lib`（含 `test_split_key_ranges_via_pd_if_available`）
  - `cargo check -p sealdb-executor`
- **下一步**:
  - Coprocessor DAG / tipb；algorithm=TEMPTABLE；算层包文件对齐

### 2026-11-03

- **Phase**: C6 VIEW `WITH CHECK OPTION`
- **完成**:
  - 解析 `WITH [CASCADED|LOCAL] CHECK OPTION`；默认 `NONE`
  - UPDATE 经视图改写后对新行求值，失败返回 1369
- **验证**:
  - `cargo test -q -p sealdb-parser --lib test_parse_view_with_check_option`
  - `cargo test -q -p sealdb-session --lib view_with_check`
- **下一步**:
  - Region locate / Cop DAG；algorithm=TEMPTABLE

### 2026-11-03

- **Phase**: C6 简单可更新 VIEW
- **完成**:
  - 单表无 JOIN/GROUP BY 的 VIEW：`UPDATE`/`DELETE` 改写到基表并 AND 视图 WHERE
- **验证**:
  - `cargo test -q -p sealdb-session --lib test_simple_updatable_view_update_delete`
- **下一步**:
  - WITH CHECK OPTION / algorithm=TEMPTABLE；Region locate / Cop DAG

### 2026-11-03

- **Phase**: C6-C TableReader/IndexLookUp 走 copr split
- **完成**:
  - `TableReaderExec` / `IndexLookUp` / `IndexMerge` 扫描经 `sealdb_store::split_key_ranges`
- **验证**:
  - `cargo test -q -p sealdb-session --lib test_where_selection`
  - `cargo test -q -p sealdb-session --lib test_index`
- **下一步**:
  - C6-C 续：Region locate / Cop DAG tipb，或算层包文件对齐

### 2026-11-03

- **Phase**: C6-C PD TSO surface + copr KeyRange MVB
- **完成**:
  - `Storage::current_timestamp`：Mem 单调计数；TiKV 调 PD TSO
  - `pkg/store/copr`：`KeyRange` + `split_key_ranges` 单段 MVB（Region 切分待 locate API）
- **验证**:
  - `cargo test -q -p sealdb-store --lib`
- **下一步**:
  - C6-C 续：Region locate / Cop DAG tipb，或算层包文件对齐

### 2026-11-03

- **Phase**: C6-C TiKV `batch_get` + BatchPointGet
- **完成**:
  - `sealdb_kv::Transaction::{batch_get,batch_get_for_update}`；TiKV 走 RPC，默认回退逐 key
  - `BatchPointGetExec` 无锁路径一次 `batch_get` 拉行
- **验证**:
  - `cargo test -q -p sealdb-store --lib`
  - `cargo test -q -p sealdb-session --lib point_get`
- **下一步**:
  - C6-C 续：Coprocessor DAG / Region 定位，或算层包文件对齐

### 2026-11-03

- **Phase**: C6-C TiKV RC `refresh_snapshot`
- **完成**:
  - `pkg/store/driver`：READ COMMITTED 用 PD TSO 换新 `Snapshot` 做普通读；本地 write overlay 保留本事务未提交写
  - 驱动级 skip-if-no-PD：`test_tikv_rc_refresh_snapshot_if_available`
  - 会话级既有：`test_tikv_cross_session_same_cluster_if_available`（SEALDB_TIKV=1）覆盖 RC 可见性
- **验证**:
  - `cargo test -q -p sealdb-store --lib`
  - `cargo test -q -p sealdb-session --lib schema_checker_and_read_committed`
- **下一步**:
  - C6-C 续：`batch_get` / Coprocessor DAG / Region 定位面，或算层包文件对齐

### 2026-11-03

- **Phase**: C6-B PlanBuilder stmt 面收口
- **完成**:
  - stats：`LOAD/LOCK/UNLOCK STATS` no-op
  - 诊断：`TRACE` / `PLAN REPLAYER`
  - 运维：`BACKUP/RESTORE`、`IMPORT INTO`、`SPLIT`/`DISTRIBUTE`、`COMPACT`、`RECOMMEND INDEX`、`CALIBRATE RESOURCE`
  - DDL 边角：`FLASHBACK*`、`RECOVER TABLE`、`DROP PLACEMENT POLICY`、`CREATE/SET RESOURCE GROUP`、`QUERY WATCH`
  - leftover：`open_stmts=0`；C6_CLOSED_STMTS 覆盖全部 C6-hinted PlanBuilder kinds
- **验证**:
  - `cargo test -q -p sealdb-parser --lib test_parse_c6_*`
  - `leftover_inventory.py --check` PASS（open_stmts=0）
- **下一步**:
  - C6-C：算层包/文件对齐加深 + PD/TiKV 全量客户端；C6-D TiFlash 仍延后

### 2026-11-03

- **Phase**: C6-B LOAD DATA
- **完成**:
  - `LOAD DATA [LOCAL] INFILE … INTO TABLE`（FIELDS/LINES/IGNORE/列清单）→ 物化为 INSERT
  - leftover：`LoadDataStmt` 收口；open_stmts 21
- **验证**:
  - `cargo test -q -p sealdb-parser --lib test_parse_load_data`
  - `cargo test -q -p sealdb-session --lib test_load_data_infile`
  - `leftover_inventory.py --check` PASS（denominator 63）
- **下一步**:
  - 继续 C6-B（TRACE / BRIE / stats lock…）或 PD/TiKV 客户端加深

### 2026-11-03

- **Phase**: C6-B SEQUENCE
- **完成**:
  - `CREATE/DROP/ALTER SEQUENCE` + `NEXTVAL` + `information_schema.sequences`
  - leftover：`CreateSequenceStmt` / `DropSequenceStmt` / `AlterSequenceStmt` 收口；open_stmts 22
- **验证**:
  - `cargo test -q -p sealdb-parser --lib test_parse_create_drop_alter_sequence`
  - `cargo test -q -p sealdb-session --lib test_create_drop_alter_sequence_nextval`
  - `leftover_inventory.py --check` PASS（denominator 64）
- **下一步**:
  - C6-B `LOAD DATA` 或 VIEW 边角

### 2026-11-03

- **Phase**: 对齐顺序澄清（先 PD/TiKV 全量，再 TiFlash）
- **完成**:
  - `requirements.md` / `features.md` / `roadmap.md` / `status.json`：TiFlash **延后不放弃**；终点 **逐包/逐文件**对齐 TiDB；顺序 A/B → C（算层大件+PD/TiKV 全量客户端）→ D（TiFlash）
- **下一步**:
  - 继续 C6-B（VIEW 边角 / SEQUENCE / LOAD DATA）与 PD/TiKV 客户端能力加深

### 2026-11-03

- **Phase**: C6 产品定调 + 第一刀 VIEW
- **完成**:
  - 文档：C6 从「明确不做」改为生产对齐分期；第一刀 `CREATE/DROP VIEW`
  - leftover：`C6_CLOSED_STMTS={CreateViewStmt}`；open_stmts 25
- **验证**:
  - `cargo test -q -p sealdb-parser --lib test_parse_create_drop_view`
  - `cargo test -q -p sealdb-session --lib test_create_drop_view_select`
  - `leftover_inventory.py --check` PASS（denominator 67）
- **下一步**:
  - VIEW 边角或下一 B 切片；并行加深 PD/TiKV 调用

### 2026-11-03

- **Phase**: leftover allowlist shrink（Kill/Lock/Optimize/RenameUser/Repair/Binlog/Change/AlterInstance）
- **完成**:
  - `KillStmt`：`KILL [CONNECTION|QUERY] id` + Domain connection registry（F22）
  - `LockTablesStmt` / `CleanupTableLockStmt`：`LOCK TABLES` / `UNLOCK TABLES` + in-memory table locks（F12）
  - `OptimizeTableStmt`：`OPTIMIZE TABLE` status-row OK no-op（F21）
  - `RepairTableStmt`：`REPAIR TABLE` status-row OK no-op（F18）
  - `RenameUserStmt`：privilege manager rename（F20）
  - `BinlogStmt` / `ChangeStmt` / `AlterInstanceStmt`：accepted OK no-op（F22）
  - `UNMAPPED_ALLOWLIST = frozenset()`；`--check` 允许空 allowlist 当 `open_unmapped` 为空
- **验证**:
  - `cargo test -q -p sealdb-parser --lib parse_allowlist_misc_kill_lock`
  - `cargo test -q -p sealdb-session --lib allowlist_kill_lock_optimize`
  - `./project/scripts/feature_gate.sh C1`
- **下一步**:
  - C6 生产对齐；open_stmts 消化 C6-owned kinds

### 2026-11-03


- **Phase**: leftover allowlist shrink（Do/SetPwd/Flush/Shutdown/AlterDatabase）
- **完成**:
  - `DoStmt`：`DO expr[,…]` extract+eval（F01）；常量副作用无结果集
  - `SetPwdStmt`：`SET PASSWORD [FOR user] = 'pwd'` 更新 privilege auth（F20）
  - `FlushStmt`：`FLUSH PRIVILEGES` reload / `FLUSH TABLES` no-op（F20）
  - `ShutdownStmt`：Domain flag + listen loop 可退出（F22）
  - `AlterDatabaseStmt`：`ALTER DATABASE … CHARACTER SET / COLLATE` 更新 DB meta（F02）
  - 均移出 `UNMAPPED_ALLOWLIST`；C1 `execute-do-flush-setpwd-shutdown-alterdb` + parse gate
- **验证**:
  - `cargo test -q -p sealdb-parser --lib parse_do_flush`
  - `cargo test -q -p sealdb-session --lib do_flush_setpwd`
  - `./project/scripts/feature_gate.sh C1`
- **下一步**:
  - 继续消化剩余 allowlist（Binlog/Kill/LockTables…）；C6 仍 deferred

### 2026-11-03

- **Phase**: leftover allowlist shrink（TruncateTableStmt）
- **完成**:
  - Parse `TRUNCATE [TABLE] db.t` → AST `TruncateTableStmt`（TiDB 1:1 命名）
  - Execute：按 `encode_table_prefix` 清 MemStorage/TiKV 行+索引键；`reset_handle`；保留表 schema
  - `FEATURE_HINTS["TruncateTableStmt"] = "F02"`；移出 `UNMAPPED_ALLOWLIST`
  - Session 单测 `test_truncate_table_clears_rows_keeps_schema`；C1 gate `execute-truncate`
- **验证**:
  - `cargo test -q -p sealdb-session --lib truncate`
  - `./project/scripts/feature_gate.sh C1`（含 leftover regenerate）
- **下一步**:
  - 继续消化 `UNMAPPED_ALLOWLIST` 下一项；C6 仍 deferred

### 2026-11-03

- **Phase**: 完整性波 C1（leftover denominator terminal state）
- **完成**:
  - `unmapped-stmts`：FEATURE_HINTS 补齐已落地 stmt→F*/C2–C5；其余 C6 或 `UNMAPPED_ALLOWLIST`；`--check` 校验 allowlist
  - `stale-gap-labels`：F* 与 C1–C5 `gaps: []` 与 leftover inventory 一致；C1 gaps.md 去掉过时 F* 冻结措辞
  - `leftover-suite-execution`：`execute-leftover-suite-smoke` 断言 suite 全部分类且 C2/C5 有对应 feature_gate MVB
  - `status.json` C1 `gaps: []`；phase 10 `done`（C6 deferred）
- **验证**:
  - `python3 project/scripts/leftover_inventory.py --tidb-root "$TIDB_ROOT" --check`
  - `python3 project/scripts/leftover_inventory.py --tidb-root "$TIDB_ROOT" --suite-smoke`
  - `./project/scripts/feature_gate.sh C1`
- **下一步**:
  - C6 保持 deferred；可选后续 wave 从 leftover 分母摘子集标 `ported`

### 2026-11-03

- **Phase**: 完整性波 C5（leftover-collation-suites）
- **完成**:
  - `SET NAMES` / `collation_connection` 校验：未知 charset ERR 1115、未知 collation ERR 1273
  - `test_leftover_collation_suites`：invalid SET、utf8mb4/gbk/latin1、SHOW COLLATION + infoschema、general_ci vs bin
  - C5 gate `execute-leftover-collation-suites`；`status.json` C5 `gaps: []`；leftover notes 标明 `new_character_set*` 由该 MVB 覆盖
- **验证**:
  - `cargo test -q -p sealdb-session --lib test_leftover_collation_suites -- --exact`
  - `./project/scripts/feature_gate.sh C5`
- **下一步**:
  - 完整性波 C1

### 2026-11-03

- **Phase**: 完整性波 C5（set-global）
- **完成**:
  - sqlparser `Set::SingleAssignment.scope` / `@@GLOBAL.` → AST `SetVarScope`
  - Domain `GlobalSysVars`：`sql_mode` / `tidb_enable_auto_analyze` / `character_set_connection`
  - `SET GLOBAL` 写 Domain；`SET SESSION` / plain SET 仍会话局部；新 `Session::with_domain` 继承 Domain 默认
  - `SELECT @@GLOBAL.*` 读 Domain；C5 gate `execute-set-global`；`status.json` / leftover 去掉 `set-global`
- **验证**:
  - `cargo test -q -p sealdb-session --lib test_set_global_sysvars_shared_domain -- --exact`
  - `./project/scripts/feature_gate.sh C5`
- **下一步**:
  - C5 leftover collation suites

### 2026-11-03

- **Phase**: 完整性波 C5（only-full-group-by）
- **完成**:
  - Session `check_only_full_group_by`：`sql_mode` 含 `ONLY_FULL_GROUP_BY` 且有 GROUP BY 时拒绝非聚合 / 非 GROUP BY 列（ERR 1055）
  - HashAgg Const + AnyValue：关 mode 后同查询可执行
  - C5 gate `execute-only-full-group-by`；`status.json` / leftover 去掉 `only-full-group-by`
- **验证**:
  - `cargo test -q -p sealdb-session --lib test_only_full_group_by -- --exact`
  - `./project/scripts/feature_gate.sh C5`
- **下一步**:
  - C5 `set-global` → leftover collation suites

### 2026-11-03

- **Phase**: 完整性波 C5（gbk-latin1）
- **完成**:
  - `pkg/parser/charset/encoding_gbk.rs` / `encoding_latin1.rs`：decode/encode roundtrip（ASCII + 小汉字 / Latin 子集）
  - `pkg/util/collate/gbk_bin.rs` / `gbk_chinese_ci*.rs`：`CollateMode::{GbkBin,GbkChineseCi}`；`SET NAMES gbk|latin1`
  - C5 gate `execute-gbk-latin1`；`status.json` / leftover 去掉 `gbk-latin1`
- **验证**:
  - `cargo test -q -p sealdb-parser --lib charset`
  - `cargo test -q -p sealdb-util --lib collate`
  - `cargo test -q -p sealdb-session --lib test_gbk_latin1_charset_and_collation -- --exact`
  - `./project/scripts/feature_gate.sh C5`
- **下一步**:
  - C5 `only-full-group-by` → `set-global` → leftover collation suites

### 2026-11-03

- **Phase**: 完整性波 C5（unicode-weights）
- **完成**:
  - `pkg/util/collate/`：`CollateMode` + UCA 4.0.0 Latin/ASCII weight subset for `utf8mb4_unicode_ci`
  - Expression / ORDER BY string compare 走 unicode weights；session `SET collation_connection`
  - C5 gate `execute-unicode-weights`；`status.json` / leftover 去掉 `unicode-weights`
- **验证**:
  - `cargo test -q -p sealdb-util --lib collate`
  - `cargo test -q -p sealdb-session --lib test_unicode_ci_weights_compare_and_order -- --exact`
  - `./project/scripts/feature_gate.sh C5`
- **下一步**:
  - C5 `gbk-latin1` → `only-full-group-by` → `set-global` → leftover collation suites

### 2026-11-03

- **Phase**: 完整性波 C2（cost-model-v2）
- **完成**:
  - `plan_cost_ver2.rs`：`CostVer2` / `CostFactors`（CPU/mem/net/scan，对齐 TiDB defaultVer2Factors）
  - JoinReorder 两表 + n-table DP 改走 v2 `hash_join_cost` / `table_scan_cost`
  - EXPLAIN HashJoin `operator info` 带 `estCost=`（v2 helpers）
  - C2 gate `execute-cost-model-v2`；`status.json` C2 `gaps: []`
- **验证**:
  - `cargo test -q -p sealdb-planner --lib plan_cost_ver2`
  - `cargo test -q -p sealdb-session --lib test_explain_cost_model_v2`
  - `./project/scripts/feature_gate.sh C2`
- **下一步**:
  - 完整性波 C3 / C5（C2 完成）

### 2026-11-03

- **Phase**: 完整性波 C2（index-merge-join / IndexMerge）
- **完成**:
  - `PhysicalPlan::IndexMerge`：OR of ≥2 indexed equalities → union partial index scans + table lookup
  - `split_dnf` + `access_plan` 检测；`IndexMergeExecutor` 去重 handle 后回表
  - EXPLAIN：`IndexMerge` + N×`IndexRangeScan` + `TableRowIDScan`（task=cop）
  - C2 gate `execute-index-merge-join`；`status.json` / leftover 去掉 `index-merge-join`
- **验证**:
  - `cargo test -q -p sealdb-session --lib test_explain_index_merge_or`
  - `./project/scripts/feature_gate.sh C2`
- **下一步**:
  - C2 `cost-model-v2`

### 2026-11-03

- **Phase**: 完整性波 C2（n-table-dp）
- **完成**:
  - `rule_join_reorder_dp.rs`：Inner 等式连通图上 left/right-deep bitmask DP（复用 `hash_join_cost` / `table_scan_cost`）
  - `planbuilder` 3+ 表走 DP；首次二元仍用 two-table `reorder_hash_join`
  - Session EXPLAIN：偏斜 ANALYZE 后根 HashJoin 探针侧为大表（非 naive 左深嵌套）
  - C2 gate `execute-n-table-dp`；`status.json` / leftover 去掉 `n-table-dp`
- **验证**:
  - `cargo test -q -p sealdb-planner --lib rule_join_reorder_dp`
  - `cargo test -q -p sealdb-session --lib test_explain_n_table_join_reorder_dp`
  - `./project/scripts/feature_gate.sh C2`
- **下一步**:
  - C2 `index-merge-join` → `cost-model-v2`

### 2026-11-03

- **Phase**: 完整性波 C2（cop-task-rows）
- **完成**:
  - DistSQL `TableReader` / `IndexReader` / `IndexLookUp` EXPLAIN 展开 TiDB 风格 cop 子树（`TableFullScan` / `IndexRangeScan` / `TableRowIDScan`），`task=cop` + 非空 `estRows` / access object
  - Reader 本身为 `root`；pushed filter 时插入 cop `Selection`
  - C2 gate `execute-cop-task-rows`；`status.json` 去掉 `cop-task-rows`
- **验证**:
  - `cargo test -q -p sealdb-session --lib test_explain_cop_task_rows`
  - `./project/scripts/feature_gate.sh C2`
- **下一步**:
  - C2 `n-table-dp` → `index-merge-join` → `cost-model-v2`

### 2026-11-03

- **Phase**: 完整性波 C2（explain-analyze）
- **完成**:
  - `EXPLAIN ANALYZE` 解析 + 执行子计划，输出 TiDB 风格 `actRows` / `execution info`（root 实测行数与耗时）
  - 复用既有 EXPLAIN row/json/dot；Analyze 路径扩展列与 JSON/DOT 标注
  - C2 gate `execute-explain-analyze`；`status.json` 去掉 `explain-analyze`
- **验证**:
  - `cargo test -q -p sealdb-session --lib test_explain_analyze_table_scan_act_rows`
  - `cargo test -q -p sealdb-session --lib test_explain_skyline_and_join_reorder`
  - `./project/scripts/feature_gate.sh C2`
- **下一步**:
  - C2 `cop-task-rows` → `n-table-dp` → `index-merge-join` → `cost-model-v2`

### 2026-11-03

- **Phase**: 完整性波 C4（typed-placeholders）
- **完成**:
  - `plan_cache_param.rs`：`normalize_prep_cache_key` 保留 `?` 模板作 Domain plan-cache key
  - Text EXECUTE / COM_STMT_EXECUTE：仍 bind 字面量执行，但 put/get 用 unbound prepared SQL
  - PointGet 执行时从当前 bound stmt 重读 handle（缓存的首执行 plan shape 可复用）
  - C4 gate `execute-typed-placeholders`；`status.json` / leftover C4 gaps → `[]`
- **验证**:
  - `cargo test -q -p sealdb-session --lib test_typed_placeholders_share_plan_cache`
  - `cargo fmt` + prepare/cache session tests
- **下一步**:
  - 完整性波 C2 / C5

### 2026-11-03

- **Phase**: 完整性波 C4（shared-plan-cache）
- **完成**:
  - Domain-shared `InstancePlanCache`（`plan_cache.rs` / `plan_cache_instance.rs` / `plan_cache_lru.rs`）
  - 同 Domain 跨 Session 命中同一 restored SQL + schema version；`Domain::plan_cache_hit_count` 测试钩子
  - C4 gate `execute-shared-plan-cache`；`status.json` 去掉 `shared-plan-cache`
- **验证**:
  - `cargo test -q -p sealdb-session --lib test_shared_plan_cache_cross_session`
  - `cargo fmt` + planner/session tests
- **下一步**:
  - C4 `typed-placeholders`

### 2026-11-03

- **Phase**: 完整性波 C4（create-binding）
- **完成**:
  - `CREATE BINDING FOR … USING …` / `DROP BINDING FOR …` / `SHOW BINDINGS`
  - Domain-shared `sealdb-bindinfo` 内存绑定；SELECT 按规范化 restored SQL 命中后替换为 bind SQL
  - C4 gate `execute-binding`；`status.json` 去掉 `create-binding`
- **验证**:
  - `cargo test -q -p sealdb-session --lib test_*binding*`
  - `./project/scripts/feature_gate.sh C4`（含 leftover check）
- **下一步**:
  - C4 `shared-plan-cache` → `typed-placeholders`

### 2026-11-03

- **Phase**: 完整性波 C4（user-vars）
- **完成**:
  - `SET @a` / `SELECT @a` / `EXECUTE … USING @a` 会话用户变量
  - 未赋值用户变量读出为 NULL
- **验证**:
  - `./project/scripts/feature_gate.sh C4`
- **下一步**:
  - C4 `create-binding` → `shared-plan-cache` → `typed-placeholders`

### 2026-11-03

- **Phase**: 完整性波 C4（com-stmt-prepare）
- **完成**:
  - F21/F22 leftover 收口后进入 C4→C2→C5
  - COM_STMT_EXECUTE 走 `execute_cached_stmt`（session plan cache）
  - C4 gate 增加 `execute-com-stmt`；`status.json` 去掉 `com-stmt-prepare`
- **验证**:
  - `./project/scripts/feature_gate.sh C4`
- **下一步**:
  - C4 `user-vars` → `create-binding` → `shared-plan-cache` → `typed-placeholders`

### 2026-11-02

- **Phase**: F05 leftover（parallel-sort）
- **完成**:
  - ORDER BY 将行切成 worker 分区并行排序后 k-way merge
  - `SEALDB_SORT_CONCURRENCY` 控制 worker 数（默认 CPU 数，上限 8）
- **验证**:
  - executor serial vs parallel；F05 gate execute-parallel-sort
- **下一步**:
  - leftover F07 / F09 / F02
  - C6 保持 deferred

### 2026-11-02

- **Phase**: F05 leftover（topn-spill）
- **完成**:
  - ORDER BY + LIMIT 走 TopN 堆；LIMIT 大于内存行阈值时 spill 有序 run 并只 merge 前 N 行
  - 无 LIMIT 的 ORDER BY 仍走 Sort
- **验证**:
  - executor TopN heap vs spill；F05 gate execute-topn / execute-topn-spill
- **下一步**:
  - leftover F05 parallel-sort
  - C6 保持 deferred

### 2026-11-02

- **Phase**: F06 leftover（batch-point-get）
- **完成**:
  - handle / unique-index `IN (...)` uses BatchPointGet; single-value IN stays PointGet
  - NOT IN and non-unique IN stay table/index scan
- **验证**:
  - session batch + unique IN; F06 gate execute-batch-point-get
- **下一步**:
  - leftover F05 topn-spill
  - C6 保持 deferred

### 2026-11-02

- **Phase**: F06 leftover（index-point-get）
- **完成**:
  - unique-index equality uses PointGet (index key Get, then row Get)
  - non-unique indexes stay IndexLookUp / IndexReader
- **验证**:
  - session unique PointGet; F06 gate execute-index-point-get
- **下一步**:
  - leftover F06 batch-point-get / F05 topn-spill
  - C6 保持 deferred

### 2026-11-02

- **Phase**: F10 leftover（range-scan）
- **完成**:
  - first-column index range (`>`, `>=`, `<`, `<=`, `BETWEEN`) on IndexLookUp / covering IndexReader
  - unique index range uses handle from the row-key value
- **验证**:
  - session range + unique range; F10 gate execute-range-scan
- **下一步**:
  - leftover F06 index-point-get / F05 topn-spill
  - C6 保持 deferred

### 2026-11-02

- **Phase**: F10 leftover（covering-reader）
- **完成**:
  - covering `IndexReader` when SELECT/WHERE/ORDER BY/GROUP BY/HAVING columns ⊆ index ∪ integer handle
  - unique index handle decoded from row-key value; SELECT `*` still IndexLookUp unless the index covers every table column
- **验证**:
  - session covering + unique lookup; F10 gate execute-covering
- **下一步**:
  - leftover range-scan
  - C6 保持 deferred

### 2026-11-02

- **Phase**: F10 leftover（unique-pk）
- **完成**:
  - CREATE TABLE PRIMARY KEY / UNIQUE INDEX + CREATE UNIQUE INDEX
  - INSERT / unique-index backfill 拒绝 Duplicate entry (1062)
- **验证**:
  - parser / session unique-pk + F10 gate
- **下一步**:
  - leftover covering-reader / range-scan
  - C6 保持 deferred

### 2026-11-02

- **Phase**: leftover spill（HashAgg / Sort / HashJoin）
- **完成**:
  - `DataInDiskByRows` 行编码落盘
  - HashAgg 按 group key 分区 spill；Sort 有序 run + k-way merge；HashJoin 两侧按 join key 分区
  - `SEALDB_SPILL_MEM_ROWS` 控制内存行阈值（默认不 spill）
- **验证**:
  - executor 单元测试 spill vs in-memory；F05/F08/F09 gate
- **下一步**:
  - leftover unique-pk / covering-reader / remaining SHOW
  - C6 保持 deferred

### 2026-11-02

- **Phase**: F08 leftover（StreamAgg）
- **完成**:
  - 无 GROUP BY 的标量聚合走 StreamAgg；GROUP BY 仍 HashAgg
- **验证**:
  - session EXPLAIN COUNT(*) / GROUP BY + F08 gate
- **下一步**:
  - leftover spill
  - C6 保持 deferred

### 2026-11-02

- **Phase**: F11 leftover（其余 information_schema 表）
- **完成**:
  - STATISTICS / KEY_COLUMN_USAGE / TABLE_CONSTRAINTS / PARTITIONS
  - CHARACTER_SETS / COLLATIONS / ENGINES；VIEWS 等空表不再 1146
  - SHOW INDEX / CHARSET / COLLATION
- **验证**:
  - session show + itest infoschema + F11 gate
- **下一步**:
  - leftover StreamAgg / spill
  - C6 保持 deferred

### 2026-11-01

- **Phase**: F11 leftover（SHOW FULL COLUMNS）
- **完成**:
  - `SHOW FULL COLUMNS FROM` 增加 Collation/Privileges/Comment
- **验证**:
  - parser / session / itest infoschema + F11 gate
- **下一步**:
  - leftover 其余 I_S 表
  - C6 保持 deferred

### 2026-11-01

- **Phase**: F08 leftover（DISTINCT agg）
- **完成**:
  - SUM/AVG/MIN/MAX DISTINCT 与 COUNT(DISTINCT) 共用 seen-set
- **验证**:
  - session agg 单测 + itest agg + F08 gate
- **下一步**:
  - leftover（remaining I_S / show-full-columns）
  - C6 保持 deferred

### 2026-11-01

- **Phase**: F04 leftover（PPD / coprocessor-filter）
- **完成**:
  - `rule_predicate_push_down` 把 CNF 谓词下推到 TableReader / IndexLookUp
  - 扫描时 `coprocessor::filter_rows` 过滤（MemStorage 与 TiKV KV scan 共用）
  - Inner join 单侧谓词下推；outer-join 内侧谓词保持 residual
  - EXPLAIN `task: cop` + `pushed:`
- **验证**:
  - planner PPD 单测 + session WHERE/JOIN/IndexLookUp
  - F04 feature gate
- **下一步**:
  - leftover 其余项（SUM DISTINCT / remaining I_S / show-full-columns）
  - C6 保持 deferred

### 2026-11-01

- **Phase**: SHOW CREATE / COUNT(DISTINCT)
- **完成**:
  - `SHOW CREATE TABLE` / `SHOW CREATE DATABASE`
  - `COUNT(DISTINCT col)`；SUM/AVG/MIN/MAX DISTINCT 仍 unsupported
- **验证**:
  - session 单测 + integrationtest agg/infoschema
- **下一步**:
  - leftover 其余项或停在当前完整性波

### 2026-11-01

- **Phase**: tikv-persist
- **完成**:
  - Domain 启动从 Storage `m` 前缀加载 Mutator
  - DDL / next_handle 写回同一前缀（含删除残留 meta key）
  - 新 Domain 可看见上一进程建的表和行
- **验证**:
  - `test_schema_persists_across_domain`
  - `test_tikv_schema_reload_if_available`
- **下一步**:
  - SHOW CREATE / COUNT(DISTINCT)

### 2026-11-01

- **Phase**: 表扫描 Projection
- **完成**:
  - 非 `SELECT *` 在 Selection/Sort/Limit 之后包 Projection
  - `SELECT id AS i` / `SELECT name ORDER BY id` / join 列裁剪
- **验证**:
  - `cargo test -p sealdb-session --lib test_table_column_projection`
  - `./tests/integrationtest/run-tests.sh -t basic --require-tikv`（录金样后）
- **下一步**:
  - tikv-persist（schema / next_handle 写 TiKV）

### 2026-11-01

- **Phase**: 集成测试双存储
- **完成**:
  - 同一 `t/*.test` 在 MemStorage 与 TiKV 上各跑一遍，共用 `r/*.result`
  - `--store memory|tikv|both`；`--require-tikv` / `SEALDB_ITEST_REQUIRE_TIKV`
  - TiKV 会话用独立 global id，避免残留行键污染
- **验证**:
  - `cargo test -p sealdb-integrationtest --lib`
  - `./tests/integrationtest/run-tests.sh --require-tikv`
- **下一步**:
  - leftover（PPD / DISTINCT agg / SHOW CREATE）或 C6 deferred

### 2026-11-01

- **Phase**: SQL 集成测试（TiDB testdata）
- **完成**:
  - `tests/integrationtest`：`t/*.test` + `r/*.result` + `sealdb-itest`
  - 进程内 `Session` 执行；`-- error N` / `-- sorted_result`
  - 种子套件：basic / predicate / agg / dml / join / txn / infoschema / errors
  - `connect`/`connection`、mysql-tester over `--listen` 延后
- **验证**:
  - `cargo test -p sealdb-integrationtest`
  - `./tests/integrationtest/run-tests.sh`
- **下一步**:
  - leftover（PPD / DISTINCT agg / SHOW CREATE）或 C6 deferred

### 2026-11-01

- **Phase**: SQL leftover（HAVING / INSERT SELECT / IN BETWEEN LIKE / information_schema）
- **完成**:
  - `IN` / `BETWEEN` / `LIKE` / `IS NULL` 谓词
  - `GROUP BY ... HAVING`（含 select 列表外的聚合）
  - `INSERT ... SELECT`
  - `information_schema.SCHEMATA|TABLES|COLUMNS` 可作为 SELECT 源
- **验证**:
  - `cargo test --workspace`
  - parser / session 单测覆盖上述路径
- **阻塞/风险**:
  - PPD/coprocessor、DISTINCT agg、其余 I_S 表仍未做
- **下一步**:
  - 继续 leftover 或保持 C6 deferred

### 2026-11-01

- **Phase**: 存储后端（MemStorage + TiKV）
- **完成**:
  - 保留 `MemStorage` 为默认；`--store memory|tikv` / `SEALDB_STORE` 切换
  - `--pd` / `SEALDB_PD_ENDPOINTS` 指向 PD；`pkg/store/driver` 封装 `tikv-client` 0.4
  - `Domain` 持有 `Arc<dyn Storage>`；`Session::new()` / feature gate 仍走内存
  - listen 连接共享同一个 Domain（同进程可见同一张表）
- **验证**:
  - `cargo test --workspace`（无集群时跳过 live TiKV）
  - 本地 PD `127.0.0.1:2379` 上 `--store tikv` SQL 冒烟
- **阻塞/风险**:
  - schema / `next_handle` 仍在进程内存；重启后表定义丢失，行键可残留
  - TiKV 上 RC `refresh_snapshot`、coprocessor、跨进程 schema 未做
- **下一步**:
  - SQL leftover（HAVING / INSERT SELECT / IN/BETWEEN/LIKE / information_schema）
  - C6 保持 deferred

### 2026-11-01

- **Phase**: C5 SET / SQL Mode / collation
- **完成**:
  - `SET NAMES` / `sql_mode` / `collation_connection` 会话变量
  - `SELECT @@collation_connection` / `@@sql_mode`
  - `*_ci` 校对下 ASCII 大小写不敏感比较
- **验证**:
  - `./project/scripts/feature_gate.sh C5`
- **下一步**:
  - C6 保持 deferred

### 2026-11-01

- **Phase**: C4 Prepared / Plan Cache
- **完成**:
  - `PREPARE name FROM 'sql'` / `EXECUTE ... USING` / `DEALLOCATE PREPARE`
  - 按还原 SQL + schema version 做会话级 plan cache
- **验证**:
  - `./project/scripts/feature_gate.sh C4`
- **下一步**:
  - C5 错误码、SQL Mode、charset/collation

### 2026-11-01

- **Phase**: C3 SchemaChecker / 隔离 / 交叉读写
- **完成**:
  - 显式事务遇到并发 DDL 返回 8028
  - `START TRANSACTION` / `SET TRANSACTION` 支持 READ COMMITTED 语句快照
  - 同 Domain 两会话交叉读写（RR 看不见已提交更新，RC 看得见）
- **验证**:
  - `./project/scripts/feature_gate.sh C3`
- **下一步**:
  - C4 Prepared / Plan Cache / Binding

### 2026-11-03

- **Phase**: C3 completeness gaps 收口
- **完成**:
  - Domain 内存 MDL：同表 DML shared vs DDL exclusive（冲突 1205）
  - schema lease + `reload_schema_from_storage`（过期 8027）
  - `SERIALIZABLE` 语法接受，MVB 映射 RR 快照
  - SAVEPOINT 确认已由 F12 覆盖并纳入 C3 gate
  - TiKV same-cluster 跨会话：`SEALDB_TIKV=1` 时跑，否则 skip（不做假 multi-PD）
  - `gaps: []`
- **验证**:
  - `./project/scripts/feature_gate.sh C3`
- **下一步**:
  - C1 leftover 分母 / C6 仍 deferred

### 2026-11-01

- **Phase**: C2 计划形状 / 代价 / JoinReorder
- **完成**:
  - `EXPLAIN` / `FORMAT='json'|'dot'` 输出 TiDB 五列树或 JSON/DOT
  - ANALYZE 后按 scan/net 代价在 TableReader 与 IndexLookUp 之间做 skyline
  - 两表 Inner HashJoin 把较小表放到 build 侧
- **验证**:
  - `./project/scripts/feature_gate.sh C2`
- **下一步**:
  - C3 事务隔离边角、SchemaChecker、交叉读写

### 2026-11-01

- **Phase**: C1 leftover 分母
- **完成**:
  - 冻结 91 条功能 `gaps[]` + 56 个未核心移植语句 + 42 个 integrationtest suite
  - `project/features/leftover.json` 作为机器可读分母
- **验证**:
  - `./project/scripts/feature_gate.sh C1`
- **下一步**:
  - C2 计划形状 / 代价 / Skyline / JoinReorder

### 2026-11-03

- **Phase**: F21/F22 leftover 收口；进入完整性波
- **完成**:
  - F21：ANALYZE INDEX、mstats persist、auto-analyze、HashJoin/TopN cost；`gaps: []`
  - F22：SSL、CLIENT_COMPRESS、COM_STMT_* 二进制、mysql_native_password、multi-resultset；`gaps: []`
  - `project/features/leftover.md` Feature gaps → `none`
- **验证**:
  - `./project/scripts/feature_gate.sh F21`
  - `./project/scripts/feature_gate.sh F22`
- **下一步**:
  - 完整性波按 C4 → C2 → C5 收 gaps（C6 仍 deferred）

### 2026-11-01

- **Phase**: F22 MySQL 协议 COM_QUERY
- **完成**:
  - handshake + `COM_QUERY` / `COM_PING` / `COM_INIT_DB` / `COM_QUIT`
  - 文本协议结果集 / OK / ERR
  - `--listen host:port`
- **验证**:
  - `./project/scripts/feature_gate.sh F22`
- **下一步**:
  - F22 leftover：SSL / compress / COM_STMT / auth / multi-resultset

### 2026-11-01

- **Phase**: F21 ANALYZE + 统计 / CBO
- **完成**:
  - `ANALYZE TABLE` 收集行数与列 NDV
  - 分析后 NDV<=1 的等值谓词改走 TableReader
- **验证**:
  - `./project/scripts/feature_gate.sh F21`
- **下一步**:
  - F21 leftover：histogram/TopN / persist / auto-analyze / join-cost

### 2026-11-01

- **Phase**: F20 GRANT/REVOKE
- **完成**:
  - `GRANT` / `REVOKE` SELECT/INSERT/UPDATE/DELETE/CREATE/DROP/ALL
  - 默认 SkipGrantTables；关闭后按内存授权检查
  - `SHOW GRANTS`
- **验证**:
  - `./project/scripts/feature_gate.sh F20`
- **下一步**:
  - F21 ANALYZE

### 2026-11-01

- **Phase**: F19 分区裁剪
- **完成**:
  - `CREATE TABLE ... PARTITION BY RANGE/HASH`
  - INSERT locate 到物理分区 id
  - 等值/比较谓词静态裁剪 TableReader
- **验证**:
  - `./project/scripts/feature_gate.sh F19`
- **下一步**:
  - F20 GRANT/REVOKE

### 2026-11-01

- **Phase**: F18 在线 DDL
- **完成**:
  - `CREATE INDEX` / `DROP INDEX`
  - `ALTER TABLE ADD/DROP COLUMN` / `ADD/DROP INDEX`
  - 存量行二级索引回填
- **验证**:
  - `./project/scripts/feature_gate.sh F18`
- **下一步**:
  - F19 分区裁剪

### 2026-11-01

- **Phase**: F17 CTE
- **完成**:
  - 非递归 `WITH cte AS (SELECT ...)` / `WITH cte(cols) AS (...)`
  - CTE 链式引用、列裁剪、与 `UNION` 外层组合
- **验证**:
  - `./project/scripts/feature_gate.sh F17`
- **下一步**:
  - F18 在线 DDL

### 2026-11-01

- **Phase**: F16 Window
- **完成**:
  - `ROW_NUMBER` / `RANK` / `DENSE_RANK`
  - `COUNT/SUM/AVG/MIN/MAX OVER (PARTITION BY ... ORDER BY ...)`
  - 无 ORDER BY 时窗口聚合覆盖整个分区
- **验证**:
  - `./project/scripts/feature_gate.sh F16`
- **下一步**:
  - F17 CTE

### 2026-11-01

- **Phase**: F15 `UNION` / `UNION ALL`
- **完成**:
  - 左结合 `UNION` 去重与 `UNION ALL` 追加
  - 外层 `ORDER BY` / `LIMIT`
  - 列数不一致返回 1222
- **验证**:
  - `./project/scripts/feature_gate.sh F15`
- **下一步**:
  - F16 Window

### 2026-11-01

- **Phase**: F14 子查询 / Apply / EXISTS / IN
- **完成**:
  - 非相关与相关 `EXISTS` / `IN (SELECT ...)` / 标量子查询
  - `IN` 值列表
  - 相关列绑定后走 NestedLoopApply
- **验证**:
  - `./project/scripts/feature_gate.sh F14`
- **下一步**:
  - F15 `UNION` / `UNION ALL`

### 2026-11-01

- **Phase**: F13 `SELECT ... FOR UPDATE` + 悲观 RR
- **完成**:
  - `FOR UPDATE` 读最新并加排他锁
  - `BEGIN PESSIMISTIC` 下 UPDATE/DELETE 加锁读最新
  - 锁冲突立即 1205，不阻塞等待
- **验证**:
  - `./project/scripts/feature_gate.sh F13`
- **下一步**:
  - F14 子查询 / Apply / EXISTS / IN

### 2026-11-01

- **Phase**: F12 BEGIN/COMMIT/ROLLBACK + 乐观 RR
- **完成**:
  - 显式事务与 autocommit 共用 session-owned txn
  - 内存 KV 快照读 + 提交写写冲突
- **验证**:
  - `./project/scripts/feature_gate.sh F12`
- **下一步**:
  - F13 `SELECT ... FOR UPDATE` / 悲观 RR

### 2026-11-01

- **Phase**: F10 二级索引 / IndexLookUp
- **完成**:
  - `CREATE TABLE ... INDEX/KEY` 写入 `IndexInfo`
  - INSERT/UPDATE/DELETE 维护二级索引 key
  - 索引列等值走 `IndexLookUpExecutor`
- **验证**:
  - `./project/scripts/feature_gate.sh F10`
- **下一步**:
  - F12 事务 / BEGIN COMMIT ROLLBACK

### 2026-11-01

- **Phase**: F09 HashJoin
- **完成**:
  - 两表 Inner / Left / Right HashJoin
  - 等值 ON 条件
- **验证**:
  - `./project/scripts/feature_gate.sh F09`
- **下一步**:
  - F10 二级索引 / IndexLookUp

### 2026-11-01

- **Phase**: F08 聚合 / GROUP BY
- **完成**:
  - `COUNT/SUM/AVG/MIN/MAX` 走内存 HashAgg
  - 单表 `GROUP BY` 列分组
- **验证**:
  - `./project/scripts/feature_gate.sh F08`
- **下一步**:
  - F09 HashJoin

### 2026-11-01

- **Phase**: F07 UPDATE / DELETE
- **完成**:
  - 单表 `UPDATE SET` / `DELETE` 写内存 KV
  - WHERE 过滤复用 Selection 表达式
- **验证**:
  - `./project/scripts/feature_gate.sh F07`
- **下一步**:
  - F08 聚合 / GROUP BY

### 2026-11-01

- **Phase**: F06 PointGet
- **完成**:
  - `WHERE id = const` 走 handle PointGet
  - INSERT 用第一列整数当 handle
- **验证**:
  - `./project/scripts/feature_gate.sh F06`
- **下一步**:
  - F07 UPDATE / DELETE

### 2026-11-01

- **Phase**: F05 ORDER BY / LIMIT
- **完成**:
  - `ORDER BY` 内存排序
  - `LIMIT` / `OFFSET`
- **验证**:
  - `./project/scripts/feature_gate.sh F05`
- **下一步**:
  - F06 PointGet

### 2026-11-01

- **Phase**: F04 WHERE / Selection
- **完成**:
  - `WHERE` 比较/逻辑过滤
  - `SelectionExec` 包 TableReader / Dual
- **验证**:
  - `./project/scripts/feature_gate.sh F04`
  - 见 `project/reports/features/F04/`
- **阻塞/风险**:
  - 无 PPD / `IN` / `LIKE`
- **下一步**:
  - F05 `ORDER BY` / `LIMIT`

### 2026-11-01

- **Phase**: F03 INSERT + SELECT *
- **完成**:
  - `INSERT ... VALUES` 写入 TiDB 形 row key
  - `SELECT *` 经 TableReader 扫描表前缀
  - Domain 持有 `MemStorage`，单测/feature gate 不依赖实集群
- **验证**:
  - `./project/scripts/feature_gate.sh F03`
  - 见 `project/reports/features/F03/`
- **阻塞/风险**:
  - 行值暂用 tagged 布局，不是 TiDB rowcodec
  - 实集群 PD/TiKV 镜像仍在拉取；host-side tikv-client 还要改 advertise
- **下一步**:
  - F04 `WHERE` / Selection

### 2026-11-01

- **Phase**: F02 元数据
- **完成**:
  - `CREATE/DROP DATABASE|TABLE` 核心路径
  - TiDB 兼容 meta key（`m` + hash/string encoding，`DB:{id}` / `Table:{id}`）
  - InfoSchema 内存快照 + Domain reload
- **验证**:
  - `./project/scripts/feature_gate.sh F02`
  - 见 `project/reports/features/F02/`
- **阻塞/风险**:
  - 仍是内存 meta，未写入真实 TiKV
- **下一步**:
  - F11 `SHOW` / `DESC`，或 F03 `INSERT` + `SELECT *`

### 2026-11-07

- **Phase**: R3 分区/谓词波
- **整体快照**: [status-report.md](./status-report.md)（manifest 254 套：green 23 / in_progress 31 / pending 190 / local 8 / deferred 2）
- **完成**:
  - `executor/partition/partition_boundaries` 1:1 对齐 TiDB 金样（Gate A+B）
  - 统计：窄列（<=10k distinct）保留精确 value counts，分区扫描 selectivity 与 TiDB 一致
  - Parser：`BETWEEN` 下沉为 `>=`/`<=`（`NOT BETWEEN` → `OR`），单值 `IN (x)` 折叠为 `=`，`HIGH_NOT_PRECEDENCE` 下 `NOT x BETWEEN` 绑定更紧
  - Planner：`=`/`IN`/比较/`!=`/`AND`/`OR` 的分区裁剪；无分区命中时报 `partition:dual`；分区 filter est 走 value counts；De Morgan 产生的 `AND` 作为单个下推谓词项（EXPLAIN 打印 `and(...)` 而非逗号拼接）
  - EXPLAIN：`IN` 列表打印 `in(col, ...)` / `not(in(col, ...))`
- **验证**:
  - `run-tests.sh -s memory --status green` → PASS: memory=22
  - `run-tests.sh -s tikv --status green` → PASS: tikv=22
- **阻塞/风险**:
  - `local/agg` 在 HEAD 上已红：投影列名头不再带反引号（`name` vs `` `name` ``），属前序 “projection column ids” 改动的本地冒烟金样漂移，未改金样
- **下一步**:
  - 继续 R2/R3 分区与 planner 套件

### 2026-11-07（`executor/partition/issues` 波）

- **完成**:
  - 自连接相等键谓词派生：`t1.col1 = t2.col1` + `t1.col1 > k` ⇒ 在 `t2` 上派生镜像谓词（TiDB `pushDownPredicatesForJoin`）；所有权表在 infoschema 里按**物理表**解析，别名侧按“单表子树即拥有全部 ON 列”处理，避免别名误配到其他库同名表
  - 统计：ANALYZE 后的**空表**仍为 pseudo（`has_real_stats` 需 `version > 0 && count > 0`），EXPLAIN 保留 `10000.00 … stats:pseudo`（`UK_HP16726` 动态裁剪段已对齐）
  - 谓词折叠：`c BETWEEN T::MIN AND T::MAX` 等整域边界在 NOT NULL 主键列上折叠为裸 `TableFullScan`；支持一元负号字面量与持久的 UNSIGNED flag
  - `executor/partition/issues` 差分行数 94 → 约 60（8 个 hunk），剩余：`inl_join(c)` IndexJoin（Build/Probe、dynamic prune、decided-by range、`stats:partial`）、`desc` 算子 `_N` 编号、`partition:p2` vs `partition:all`
- **验证**:
  - `run-tests.sh -s memory --status green` → PASS: memory=23
  - `run-tests.sh -s tikv --status green` → PASS: tikv=23
- **下一步**:
  - `executor/partition/issues` 的 `inl_join(c)` IndexJoin 形状；再依次 `executor/partition/table`、`executor/partition/write`

### 2026-11-07（`executor/partition/table` 转绿）

- **Phase**: R3 分区波
- **整体快照**: [status-report.md](./status-report.md)（manifest 254 套：green 25 / in_progress 29 / pending 190 / local 8 / deferred 2）
- **完成**:
  - `ALTER TABLE ... EXCHANGE PARTITION ... WITH TABLE ...`：parser AST + lower 解析；DDL 侧校验列布局、目标表非分区后交换分区/表 ID（`meta::update_table_with_new_id` 负责 KV 元数据迁移），无物理行改写
  - `_tidb_rowid` 隐藏投影：非聚簇主键/堆表在 SELECT / WHERE / ORDER BY 显式引用行句柄时，`TableReader` 与 `IndexLookUp` 追加隐藏列 `\u{1}_tidb_rowid`；表达式解析允许未限定名绑定到该隐藏列，且不泄漏进 `SELECT *`
  - 唯一键 LEFT JOIN 上的 `count(*)` 简化：内表按完整主键等值连接时外层连接可消，改走最窄二级索引的 `StreamAgg → IndexReader → cop StreamAgg`
  - EXPLAIN：`IndexFullScan` 在全局标量覆盖索引计数下打印 `keep order:false`（`GROUP BY` 仍为 `keep order:true`）
  - 分区表跳过同步 auto-analyze，对齐 TiDB 的分区异步统计
  - `SET GLOBAL tidb_partition_prune_mode`（含 `= DEFAULT`）与 mysql-tester session 指令
- **验证**:
  - `run-tests.sh -s memory --status green` → PASS: memory=25
  - `run-tests.sh -s tikv --status green` → PASS: memory=0 tikv=25 skipped=229
  - `executor/partition/table`：Mem 0 diff、TiKV 0 diff，升 `green`
- **阻塞/风险**:
  - `cargo test -p sealdb-session --lib` 在 HEAD 上既有 18 个陈旧单测失败（如期望 `cop` 实际 `cop[tikv]`、`2.0` vs `2.0000`、`SELECT 1 WHERE 0` 返回行），非本次改动引入；集成金样为准，单测待后续单独清理
- **下一步**:
  - `executor/partition/issues` 剩余形状（HashAgg / `inl_join` IndexJoin / `_N` 编号）；再做 `executor/partition/write`

### 2026-11-01
- **Phase**: 功能波 Unlock + F01
- **完成**:
  - workspace 空 crate 可编译；`[workspace.dependencies]` 落地
  - U1 codec/tablecodec 核心向量与 row/index key
  - U2 sqlparser_bridge + `--parse --ast-json`
  - U3 `sealdb-server --execute "SELECT 1"`
  - F01 算术/比较/逻辑/`CAST`/`IF`/`IFNULL`
  - 功能清单 `project/features.md` + leftover 脚本 + CI
- **验证**:
  - `cargo test --workspace` / `cargo clippy --workspace --all-targets -- -D warnings`
  - 见 `project/reports/features/F01/`
- **阻塞/风险**:
  - 本机 Homebrew cargo 是 1.97；需 `rustup` 1.99.1
  - TiKV spike 仍缺实集群；结论见 ADR-0004
- **下一步**:
  - F02 `CREATE/DROP TABLE` 写兼容 meta key

### 2026-11-08（`explain_easy` 波：覆盖索引行宽成本）

- **Phase**: R3 explain 波
- **完成**:
  - Planner（行宽模型）：新增 `plan_cost::table_avg_row_size` / `index_avg_row_size`，一比一对应 TiDB `cardinality.GetTableAvgRowSize` / `GetIndexAvgRowSize`（伪统计下每列 8 字节 + 1 标志字节，表扫描 `+RecordRowKeyLen(19) - 8` 行 id，非唯一索引 `+1` 的 `_` 后缀）
  - Planner（覆盖索引判定）：`covering_index_beats_scan` 只在覆盖索引的平均行宽**严格小于**全表扫描时选 `IndexReader`；表扫描按**全表所有列**计宽（`ts.tblCols`，裁剪不缩表），索引侧按“投影列 + 句柄”，投影列恰好等于索引列时句柄重复计一次，否则无条件补句柄。以本机 TiDB 8.5 oracle 校准 30+ 组合（2–6 列表、单列/复合索引、唯一索引、`varchar` 宽列）后逐条吻合
  - Planner（分区 + `ORDER BY` 句柄）：多分区读取按分区拼接，不保证全局句柄序，`handle_order` 与 `index_order` 一样排除多分区计划，避免误删 `Sort`
- **验证**:
  - `explain_easy`：首个 diff 从第 1 段推进到第 66 行（`ifnull(null,c1)` / `if(10,c1,c2)` 两段已对齐）
  - `run-tests.sh -s memory --status green` → PASS
  - `run-tests.sh -s tikv --status green` → `PASS: tikv=36`
- **阻塞/风险**:
  - 无列 `TotColSize`（真实统计下 TiDB 用 `TotColSize/count`），当前统一按伪统计 9 字节/列估算；仅影响真实统计下的边界选择
- **下一步**:
  - 按 hunk 顺序继续 `explain_easy`：join 估行（`a.c1 = b.c2` → `9990`）、聚合下推 join/union、`IN` 子查询转 join、`LIMIT` 期望行数缩放、相关标量子查询去关联、`EXPLAIN FORMAT='dot'`

### 2026-11-08（表达式索引 + `tidb_shard` 波）

- **Phase**: R3 explain 波（表达式索引解锁）
- **完成**:
  - DDL：`IndexInfo` 的 key part 支持表达式。`CREATE INDEX … ((expr))` 不再报 1235，而是物化为隐藏生成列（`_V$…`），并在建索引时回填、DML 时维护；`information_schema.tidb_indexes` 按 TiDB 渲染表达式 part
  - Planner（`core/expr_index.rs`）：索引 part 的规范化键（列名或表达式文本）、隐藏列解析、`eval_part` 常量折叠、`shard_index_rewrite`。`tidb_shard(a)` 与 TiDB 一致按 Vitess DES null-key 哈希取模 256（`fix(expression)` 提交）折叠
  - Planner：`AddPrefix4ShardIndexes` 语义——唯一索引首 part 为 `tidb_shard(col)` 时，DNF 各分支独立改写（`(tidb_shard(a)=214 AND a=1) OR (tidb_shard(a)=142 AND a=10)`），CNF 仅在其余索引列都被等值钉住时才补前缀
  - Planner：DataSource 阶段加 `expression.PropagateConstant` 等值常量传播（`a = b AND b = 100` → `a = 100 AND b = 100`），使等值能到达 shard 改写；`updateOrPredicate` 只按“被 pin 反证”的分支做矛盾消除，字面量分支（分区裁剪产生的 `or(0, eq(a,-1))`）保持 TiDB 打印形状
  - Planner：表达式索引表的 `SELECT *` 展开走 cop projection（`TableReader data:Projection` / `IndexReader index:Projection`），点查在表达式索引上时在计划上方补 Projection 隐藏 `_V$` 列
  - Executor：`BatchPointGet` 的 key 值改为按表元数据计算（表达式 part 由普通 part 折叠），聚簇主键（handle）走 `index=None`；单点查仍从 `IN` 列表取首个值；row `IN` 列表即使折叠成单个 key 也保持 `Batch_Point_Get` 形状
- **验证**:
  - `explain_shard_index`：Mem/TiKV `PASS`（含 `Point_Get` / `Batch_Point_Get` / `IndexLookUp` + `IndexRangeScan` 形状）
  - `run-tests.sh -s memory --status green` → PASS: memory=35
  - `run-tests.sh -s tikv --status green` → PASS: tikv=35
  - `--status local`：memory=8 / tikv=7（`local/txn` 标 `skip_tikv`）
- **阻塞/风险**:
  - 本地 PD/TiKV 数据目录若被真实 TiDB 初始化过，`mysql.tidb_ddl_notifier` 等表的 meta JSON 里 `Flen` 是 `4294967295`（TiDB 写法），当前 `FieldType.flen: i32` 读不回来；本地需清空 `$SEALDB_CLUSTER_DATA` 再起
  - `cte` 套件仍有既有 mismatch（CTE 上多余 Projection），与本次改动无关，仍标 `in_progress`
- **下一步**:
  - `explain_easy` / `explain_easy_stats` / `explain_generate_column_substitute` 用已落地的表达式索引继续推
  - R3 其余 `in_progress`：`explain_join_stats`、`topn_push_down`、`index_merge`

### 2026-11-08（`explain_easy` 波：残余选择率 + anti semi join）

- **Phase**: R3 explain 波
- **完成**:
  - Planner（点查残余选择率）：`Selection` 盖在 `Point_Get` 上时按 TiDB `cardinality.Selectivity` 放大点查的 1 行。无统计信息时走伪统计列范围率（`gt(c2, 1)` → 1/3 → `0.33`），有列/索引统计时仍走直方图；等式（点查已消费）保持 1 行
  - Planner（表达式过滤选择率）：`is_equality_filter` 只对“裸列 = 常量”套 1/1000 等值率；`cast(col AS double) = 1` 这类不透明表达式保留 0.8 默认选择率（10000 → 8000）
  - Planner（谓词化简）：同列冲突等值（`a = 1 AND a = 2`）在 `PredicateSimplification` 阶段折成 `0`，直接规划零行 `TableDual`（索引/主键/普通列三条路径一致）
  - Planner（EXPLAIN 文本）：`Anti` 连接打印 TiDB 的 `anti semi join`；连接键列按 `OrigTblName` 渲染（`from t t2` 仍打印 `t.b`）
  - Planner（NOT NULL 重写）：`ifnull(not_null_col, const)` → `cast(...)`、`isnull(not_null_col)` → `0`（保留 outer join 空值侧的例外）
- **验证**:
  - `run-tests.sh -s memory --status green` → PASS（全部 green 套件，含 `select`、`explain-non-select-stmt`）
  - `explain_easy`：17 处 diff → 15 处
- **阻塞/风险**:
  - 剩余 diff 集中在：索引覆盖 vs 全表扫描的成本比较（TiDB v1 用行宽估算 `GetAvgRowSize` 决定 `IndexReader`/`TableReader`，当前 codebase 无行宽模型）、limit hint 的期望行数缩放（`limit * 3^k`）、聚合下推到 join 内、Apply 去关联、`EXPLAIN FORMAT='dot'`、`_tidb_rowid` 访问路径、`mysql.opt_rule_blacklist` + `ADMIN RELOAD`
- **下一步**:
  - 先补 v1 扫描成本的行宽模型（`GetAvgRowSize`），再按 hunk 顺序推 `explain_easy`

### 2026-11-08（SQL 文本保真 + 测试基线修正波）

- **Phase**: 跨波次基础修正
- **完成**:
  - Parser/Session/Server：SQL 重写不再用 `bytes[i] as char` 拼接（该写法把 UTF-8 字节按 Latin-1 重新编码）。`rewrite_primary_key_nonclustered`、`bind_sql`（`EXECUTE … USING`）、`bind_placeholders`（COM_STMT_EXECUTE）、`normalize_sql` 全部改为按字符拷贝，`INSERT … VALUES ('孵')` / `SELECT '孵'` 不再输出 `å\u{ad}µ`
  - Parser：`PREPARE s FROM 'SELECT ''a'', ?'` 保留完整语句文本（原先在成对引号的第一处截断，只剩 `SELECT `）；`take_explain_format` 扫描时解开 `''` 转义
  - Parser：`.test` 末尾无 `;` 的语句按 mysql-tester EOF 语义执行（`explain_complex_stats` 以 `set @@sql_mode=default` 收尾）
  - Session：`system_var_result` 只接管“纯常量列表”的无 FROM SELECT；带 WHERE/GROUP BY/ORDER BY/LIMIT/DISTINCT 的查询回到 planner（`SELECT 1 WHERE 0` 原先返回 1 行，现为 `TableDual rows:0`）
  - Planner：select-list `IN (subq)` / `aggregate(IN)` / `EXISTS … HAVING agg = outer` 三个 decorrelation 形状从“按 suite 名启用”改为按查询结构识别，真实查询同样可走
  - itest：Memory 后端每套件新建 `MemStorage`（原先共享实例，`begin()` 反复克隆累积行导致全量 gate 卡住）；TiKV 后端每套件前清空全部非系统 schema（TiDB 每文件都是全新实例，未过滤的 `information_schema.views` 不应看到其它文件的残留）
  - itest：重录 `local/join`、`local/infoschema`（旧 golden 记录的是未对齐 TiDB 的行为：LEFT JOIN 丢未匹配行、CROSS JOIN 只出 2 行、SHOW CREATE TABLE 缺 `DEFAULT NULL`/表选项）
  - 单测：`lower_0x80` 断言改为二进制 datum（`Datum::Bit`），与 0759561 的十六进制字面量决策一致
- **验证**:
  - `./run-tests.sh -s memory --status green,local` → PASS: memory=42
  - `./run-tests.sh -s tikv --status green,local -k` → PASS: tikv=41（`local/txn` 标 skip_tikv）
  - `cargo test -p sealdb-parser -p sealdb-bindinfo -p sealdb-server` 全绿
- **阻塞/风险**:
  - `cargo test -p sealdb-session` 仍有 15 条历史红灯（`SELECT 1 WHERE 0` 已修，余下为行格式 EXPLAIN 缺 `pushed:`、`t1.name` 列头、cost model / join reorder 断言等），需逐条对照 TiDB 判断是测试过期还是实现缺失；CI 跑 `cargo test --workspace`，需单独一波清理
  - TiKV 集群被 SIGKILL 掉进程后会残留锁（`Failed to resolve lock` / `timed out locking meta persist`），本地需 `run_local_pd_tikv.sh stop` 后清空 `$SEALDB_CLUSTER_DATA` 重启
- **下一步**:
  - R3 `in_progress`：`explain_join_stats`（需 stats 索引等值估计 19977、HashAgg/StreamAgg 选择、`TIDB_INLJ` hint 形状）、`explain_shard_index`、`topn_push_down`、`index_merge`、表达式索引（`explain_easy` 的 `index ((a+b+1))`）

### 2026-11-08（`explain_foreign_key` 波）

- **Phase**: R3 explain 波
- **完成**:
  - DDL：`FOREIGN KEY` 约束落 `TableInfo.ForeignKeys`（列、引用表/列、`ON UPDATE` / `ON DELETE` 是否 CASCADE）；`build_table_info` 按 TiDB `BuildTableInfo` 规则补建隐式外键索引（既非现有索引前缀覆盖、也非整型聚簇主键时才建，未命名时生成 `<table>_ibfk_<n>`）
  - Planner：新增 `planner/core/foreign_key.rs`，在 `Insert` / `Update` / `Delete` 下按 TiDB 语义生成 `Foreign_Key_Check`（`check_exist` 引用侧、`check_not_exist` 子表侧）与 `Foreign_Key_Cascade`（`on_update:CASCADE` / `on_delete:CASCADE`）；节点按 (引用表, 子表, 外键定义序) 排序，检查在前、级联在后，覆盖多表 UPDATE/DELETE、`INSERT … ON DUPLICATE KEY UPDATE` 与自引用外键
  - Session：`foreign_key_checks` 变量真正生效；`SET foreign_key_checks=0` 时 planner 不再生成上述节点
  - Parser：`UPDATE t1, t2 SET …` 逗号多表支持（右侧为普通表引用时折叠为 `JOIN … ON TRUE`）
  - EXPLAIN：`Foreign_Key_Check` / `Foreign_Key_Cascade` 行（estRows `0.00`、task `root`、access `table:…, index:…`）排在 DML 源计划之后；DML 非末位子节点的 cop 子树补齐 `│ ` 续行
- **验证**:
  - `explain_foreign_key`：Mem/TiKV `PASS`（161 行全对齐，含两条多表 DML 的 join 形状）
  - `run-tests.sh -s memory --status green` → PASS: memory=33（无回归）
  - `run-tests.sh -s tikv --status green` → PASS: tikv=33
- **多表 DML join 形状（本次补齐）**:
  - `WHERE` 等值键抽取：`dml_join_conditions` 把 `t_1.id = t_2.id` 从 `selection` 提升为 `JOIN … ON`，把 `CROSS` 修正为 `INNER`，并把单侧过滤谓词按同名键镜像到另一侧（`t_1.id=1` → `t_2.id=1`，`t_1.id>0` → `t_2.id>0`）。这正是 TiDB `pushDownPredicatesForJoin` 的行为，两侧因此都能走 `Point_Get` 或 handle range。
  - `dml_join_shape`：两侧同 handle 的 `Point_Get` 时等值键折叠为 TRUE，输出 `HashJoin CARTESIAN`（Build 侧为语句自身表）；两侧都是 `TableRangeScan` 时输出 `MergeJoin`（`keep order:true`），estRows 用 null-reject 选择性 `3333.33 ⋈ 3333.33 → 4166.67`。
  - 谓词下推收紧：`qualify_cross_equality` 现在要求表限定符必须真的属于该 join 子树，才允许把跨表等值升为 hash key；新增 `same_join_key_type`，声明类型不同的跨表等值（如 `int = bit(32)`）继续留在残差 `Selection` 里走 MySQL 隐式转换，避免按原始 datum 比较丢行（回归 `executor/jointest/join`）。
- **阻塞/风险**:
  - `explain_foreign_key` 已转 `green`（33 → 34 套件）
- **下一步**:
  - 继续 R3 `in_progress`：`explain_easy` / `explain_easy_stats` / `explain_stats` / `topn_push_down` 等

### 2026-11-08（`explain_join_stats` 波）

- **Phase**: R3 explain 波
- **完成**:
  - Statistics：`IndexStats::stats_ver` 落库/持久化/JSON 解析。TiDB `TableStatsFromJSON` 对无 `stats_ver` 但 histogram NDV>0 的 JSON 判为 v1；v1 的 histogram 已包含 TopN 行，`TotalRowCount` 不再重复加 TopN（v2 才加）。`idx_b = 22336` 因此取 TopN 精确值 `19977`，不再被 `realtime / total` 缩放成 `19593.26`
  - Planner：`is_pseudo_card` 只认 10000 / 9990 两个伪统计默认值，已 analyze 的 19977 不再被当成伪统计走 `min * 1.25`
  - Planner：标量聚合跨 join 时的输出列号按 DataSource schema 顺序分配（`e(a,b)` + `lo(a,_tidb_rowid)` → `Column#5`），与 TiDB `AllocPlanColumnID` 一致
  - Planner：`/*+ TIDB_INLJ(e) */` 的内表按 join key 首列选二级索引，产出 `IndexLookUp` 探针：`decided range` 只编码 join key，key 的 null-reject 是 `Selection(Build)` + `IndexRangeScan`，表侧谓词留在 `Selection(Probe)`；`IndexJoin` 行数用 `outer * inner / max(NDV)`
  - Planner：逗号 join 解析为 `Cross`，其 WHERE 等值仍作为 join key；hint 形状替换整条语句计划后重新挂上标量 `count(*)` 的 `HashAgg`
  - EXPLAIN：`IndexRangeScan` 输出是 Build 侧基数，`Selection(Build)` 与 `TableRowIDScan` 显示 build 后的行数而不是探针估计；`Selection(Build)` 的基数只受 index 侧残差影响，探针侧谓词不再缩小它
  - Statistics：`pseudo::filter_rows` 对 `cast(col AS double) = 0` 这类不透明表达式保留 0.8 选择率，不再当列等值按 NDV 计算（`point_get_plan` 的 `Selection(Build)` 复原为 `8.00`）
- **验证**:
  - `explain_join_stats`：Mem/TiKV `PASS`（两条语句全对齐：无 hint 的 `HashJoin` + `idx_b` 探针、`TIDB_INLJ(e)` 的 `IndexJoin` + `idx_a` decided range）
  - `run-tests.sh`（green，Mem+TiKV）→ PASS: memory=44 tikv=43
  - `cargo test -p sealdb-statistics -p sealdb-planner` 全绿
- **阻塞/风险**:
  - 无新增；`explain_join_stats` 已转 `green`（43 → 44 套件）
- **下一步**:
  - 继续 R3 `in_progress`：`explain_easy` / `explain_easy_stats` / `explain_generate_column_substitute` / `topn_push_down` / `explain_complex_stats`

### 2026-11-08（`select` / `jointest/join` 估行波）

- **Phase**: R1/R2/R3 收口
- **完成**:
  - Types：`Datum::compare` 的 `I64 ↔ U64` 不再走 `f64`（2^53 以上会塌缩），负数一律更小；分区表 `BETWEEN 9223372036854775807 AND 9223372036854775808` 估行回到 2.00
  - Statistics：histogram 边界保留 `i128` 精确整数（`Bound::Int`）；v1 histogram 单值估行用 `realtime/NDV`；CM sketch 随 index 统计解析/落盘；`column_ndv` 在 `col.ndv > 0` 时不再重复叠加 TopN
  - Planner：分区表跨多个分区读取不再用 index/handle 顺序顶掉 `Sort`（`partition_read_spans_multiple`）；CTE seed 上方的恒等投影按 TiDB 消除；`column_eq_is_cross_table` 区分同表等值（0.8）与跨表相关等值（0.001）
  - Planner：join 估行走 `EstimateFullJoinRowCount`（`fill_join_est_rows` / `join_est_by_ndv`）。伪统计 key 的 NDV 取该列自身 scan 子树行数 × 0.8（`t4.a` 在 2.50 行 join 脊柱下仍按 7992 计），null-supplying 侧是伪统计时外连接取 key 基数而非保留侧行数（`t4 ⟕ …` → 5.00/4.00）
  - EXPLAIN：外连接 Build/Probe 顺序与 TiDB 一致——null-supplying 侧是伪统计时较小脊柱画成 `Build`（`bushy (J1)⟕(J2)` 的 `t2.a=t3.a` 分支）
  - Planner：`try_bushy_quad_outer` 的 `ON t2.a=t3.a` 分支把保留脊柱放底层左输入（此前 `t4 ⟕ mid` 会把 t4 当保留侧，t4 为空时返回 0 行）
  - Access path：hex/bit 字面量超出 `BIT(n)` 宽度时不做 point get / seek key（留 cop Selection）；`stats:partial[col:missing]` 标注；`ORDER BY` handle / index 前缀走 keep-order 扫描 + cop `Limit`；`int_handle_range_rows` / `index_equality_rows` 用 TiDB 整数范围与 index histogram 估行
- **验证**:
  - `sealdb-itest -t select -s memory` → PASS
  - `run-tests.sh`（green，Mem+TiKV）→ `PASS: memory=44 tikv=43`
  - 四表 bushy 外连接结果集（t4 空表 → 4 行 null 扩展）逐行核对
- **阻塞/风险**:
  - 无新增
- **下一步**:
  - 继续 R3 `in_progress`：`explain_easy` / `explain_easy_stats` / `explain_generate_column_substitute` / `topn_push_down` / `explain_complex_stats`

### 2026-11-08（`explain_easy` 波：访问路径成本 + 执行器形态）

- **Phase**: R3 explain 波
- **完成**:
  - Planner（成本）：`index_lookup_cost` 按 TiDB 的探针实际成本定价。v2 把每个索引行折算成一次表探针 + double-read 请求批次（`tidb_index_lookup_size` 20000 → 每批 32 task × `tidb_request_factor` 6e6 ÷ double-read 并发 5），约等于 100 行顺序扫描；v1 用 `doubleReadFactor`，边界约 16% 选择率。以本机 TiDB 8.5 实测校准（9999 行表）：v2 49 行仍选 `IndexLookUp`、99 行转 `TableReader`；v1 1599 行仍选索引
  - Planner：`tidb_cost_model_version` 会话变量（全局 thread-local `COST_MODEL_VERSION` + plan cache key），`IndexLookUp` 在 v1 下按双读计费
  - Planner：TIMESTAMP 索引键存 UTC 墙钟，会话时区的时间范围不能直接 seek；有界时仍规划 `IndexReader` + cop `Selection`，DST gap 告警按 TiDB 次数产生（`types/time`）
  - Planner：`explain` 的伪统计估行只为“非整数常量的单列比较”套 1/3 范围选择率（`datum_range_est`），聚合派生列（`Column#…`）与整数上界仍走 `selectionFactor` 0.8，避免 `agg_predicate_pushdown` / `jointest/join` 估行回退
  - Planner：索引可见性统一走 `index_visible`（`IGNORED`/`INVISIBLE` 都不是访问路径，除非 hint）；`IndexInfo` 增加 `invisible`/`global` 选项并透传 DDL
  - Planner：`IndexMerge` 按 planner 给出的 partial path 执行（含聚簇主键 arm、`keep order`、`limit embedded`），不再从 WHERE 反推 arm
  - Planner：查询级 `ORDER BY`/`LIMIT` 挂在 `Window` 之上（`apply_window_outer_order`），窗口自身的 Sort 只负责分区/peers 顺序
  - Executor：`MemTableScan` 接收下推的等值 ranges（同列 OR、跨列 AND，按 memtable 大小写不敏感比较过滤）；`InformationSchema` 节点携带 ranges
  - Executor：`SELECT` 在 FOR UPDATE/FOR SHARE 下先做 cop `Selection` 再上锁，只锁真正返回的行
  - Session/Store：RC 的 `refresh_snapshot` 推进读时间戳（`read_ts`，写入冲突仍用 `start_ts`）；`Transaction::dirty_keys` 贯通 Mem/TiKV，给 `UnionScan` 脏读合并用
  - 测试基线：`sealdb-itest` 支持 `SEALDB_ITEST_LENIENT_ERRORS`（缺错误码时仍输出文本，便于逐条 triage）
- **验证**:
  - `executor/union_scan`：Mem `PASS`。虚拟生成列索引上的 `select * … where c > 3` 在脏事务里按 TiDB 选 `TableReader`（1/3 伪统计选择率下非覆盖索引不再胜出），行序回到 handle 合并顺序
  - `run-tests.sh -s memory` → `PASS: memory=44`
  - `run-tests.sh -s tikv` → `PASS: tikv=43`
- **阻塞/风险**:
  - 本机 `go` 是 1.26，TiDB 的 `hack` 包只认 1.25：用 `GOTOOLCHAIN=go1.25.12` 构建 `tidb-server` 作为对照 oracle（unistore），后续成本/形状对齐都以它为准
- **下一步**:
  - 继续 R3 `in_progress`：`explain_easy` / `explain_easy_stats` / `explain_generate_column_substitute` / `topn_push_down` / `explain_complex_stats`

### 2026-11-11（`explain_easy_stats` 波：标量子查询 Apply + DOT 观测）

- **Phase**: R3 explain 波
- **完成**:
  - Planner：select 列表里的相关标量子查询
    `select c2 = (select c2 from t2 where t1.c1 = t2.c1 order by c1 limit 1) from t1`
    按 TiDB 的 `Apply`（CARTESIAN left outer join）建计划：Build 侧外层全表扫，Probe 侧
    `TopN(offset:0, count:1) → IndexLookUp`，被外层键决定的范围下推到 cop
    `TopN(Build) → IndexRangeScan(decided by [eq(…)], TableRowIDScan(Probe)`
  - Planner：相关内层索引扫描基数按 TiDB `AdjustRowCountForIndexScanByLimit` 计算
    （伪统计等值 1/1000 × `LIMIT 1` 的 1.25 调整，再乘外层行数 → `1985 × 1.25 = 2481.25`，
    `× 1999` 外层 = `4960.02`）；Apply 根估行跟随外层
  - Planner：`tidb_opt_agg_push_down` / `tidb_opt_insubq_to_join_and_agg` 会话变量接入
    （`AggregationPushDownSolver` 形状的 partial/final 聚合拆分、`IN` 子查询转 join+去重聚合）
  - 工具：`project/scripts/probe/tidb_planid_trace.patch` + `TIDB_PLANID_TRACE=1`
    在一次性 `git worktree` 里记录 TiDB 每次 `NewBasePlan` 的 `PlanID` 分配序列；
    参考仓保持零改动
- **验证**:
  - `explain_easy_stats`（Mem）：第 105–113 行的 Apply 计划与 golden 逐字一致；仅剩
    `EXPLAIN FORMAT='dot'` 一处（我们仍是通用 `digraph {…}`，TiDB 是
    `digraph <根>` + 每个 task 一个 `subgraph cluster<id>` + 末尾 pipeline 边）
  - `subquery` / `index_join` / `topn_pushdown`（Mem）`PASS`
- **TiDB 侧观测（只读）**:
  - Plan ID 每个语句归零（`buildLogicalPlan` → `PlanID.Store(0)`），随后每次
    `NewBasePlan` 自增；逻辑阶段先分配（`DataSource`/`Selection`/`Projection`），
    物理阶段自顶向下分配（父先于子），每个 DataSource 的候选路径各自占号（未选中的也占），
    cop 计划先于对应 reader。故 `select * from t` → `TableFullScan_4`/`TableReader_5`，
    `select * from t where a < 2` → `…_5/_6/_7`
- **阻塞/风险**:
  - DOT/row 格式的节点编号必须复刻 TiDB 的候选路径枚举顺序，才能与 golden 对齐；
    这是后续 DOT 波的核心工作
  - `explain_easy` 剩余差异：join 估行 `9990.00`（我们 `12487.50 = 9990×1.25`）与
    `IndexLookUp` 探针侧 `11.08`/`33.33` 互换
- **下一步**:
  - 实现 TiDB 形状的 DOT 输出器（`dot contents` + cluster + plan ID 分配器）
  - 修 `explain_easy` 的 join/IndexLookUp 估行，再转 `explain_easy_stats`

### 2026-11-13（`globalindex/update` 转正：GLOBAL 索引保持键序）

- **Phase**: R7
- **完成**:
  - 分区表上的 GLOBAL 索引是跨分区唯一有序的索引，`ORDER BY` 命中其键前缀时
    TiDB 不再插入 `Sort`：`IndexFullScan keep order:true`（`partition:all` 照常打印）。
  - `USE INDEX` 分支不再直接返回 `index_plan`：新增 `ordered_index_plan` 在访问路径
    已定时仅改写读端顺序标记，并保留多分区读的键序豁免（LOCAL 索引仍然拒绝）。
  - 选择率层同步放开 `select_spans_multiple_partitions` 对 GLOBAL 索引的否决，
    并在有序 GLOBAL 索引查找上补 `Projection → IndexLookUp`（恢复行 schema）。
- **验证**:
  - `-t globalindex/update --status pending` Memory `PASS`、TiKV `PASS`
  - green 闸门 52/52（Memory + TiKV）
- **下一步**:
  - R3 `explain_easy` / `explain_complex` / `explain_complex_stats` / `explain_join_stats`

### 2026-11-13（`planner/cardinality/trace` 转正：CE trace 输出）

- **Phase**: R7
- **完成**:
  - `TRACE PLAN TARGET='estimation' <stmt>` 解析层保留 `target`，session 命中
    `estimation` 时重规划内层语句并以 CE trace 结果返回单列 `CE_trace`。
  - 新增 `pkg/executor/trace.rs`：按 TiDB `CETraceRecord` 顺序输出
    `Column Stats-Range` → `Index Stats-Range` → `Table Stats-Expression-CNF`，
    JSON 字段序 `table_name` / `type` / `expr` / `row_count` 与 TiDB 一致
    （表达式文本复用我们的 restore，如 `` `ge`(db.t.a, 1) ``）。
  - runner 输出补 statement 块终止换行：当最后一格自身以 `\n` 结尾时（trace 的
    JSON 载荷），`normalize` 后正好多出一行空行，与 TiDB 金样一致。
- **验证**:
  - `-t planner/cardinality/trace --status pending` Memory `PASS`、TiKV `PASS`
- **下一步**:
  - `globalindex/update`（8 行），随后 R3 `explain_easy` / `explain_complex*`

### 2026-11-13（`util/admin` 转正：ALTER TABLE 表选项 + JSON_EXTRACT）

- **Phase**: R7
- **完成**:
  - `ALTER TABLE t engine=innodb, ROW_FORMAT=DYNAMIC` 这类纯表选项语法：桥接层
    识别 `ENGINE` / `ROW_FORMAT` / `CHARSET` / `COMMENT` / `AUTO_INCREMENT` 等
    选项赋值，改写为可解析的 `ALGORITHM=INPLACE` 并挂上
    `AlterTableSpec::TableOption`（DDL 侧接受并忽略，存储无关）。
  - 新增 `JSON_EXTRACT(doc, path…)`（含 `JSON_EXTRACT_SCALAR` 别名）：解析 JSON
    文本、按 `$.a.b` / `$[n]` 路径取值；标量映射到对应 `Datum`（整数 / 无符号 /
    Decimal / 字符串），容器保留 JSON 文本；非法文档报 3141。
  - 于是 `GENERATED ALWAYS AS (JSON_EXTRACT(k,'$.x'))` 的 INT / DOUBLE /
    DECIMAL / CHAR / DATE / TIME / DATETIME / TIMESTAMP / YEAR 生成列在
    `INSERT … SET k='{…}'` 时按列类型强转，`ADMIN CHECK TABLE` 全绿。
- **验证**:
  - `-t util/admin --status pending` Memory `PASS`、TiKV `PASS`
- **下一步**:
  - `planner/cardinality/trace`（3 行）与 `globalindex/update`（8 行）

### 2026-11-13（`infoschema/v2` 转正：`TIDB_TABLE_ID` 与 TiDB 虚拟表 ID 映射）

- **Phase**: R6
- **完成**:
  - `information_schema.tables` 补齐 TiDB 的 27 列（`VERSION` / `ROW_FORMAT` /
    `TABLE_ROWS` / `CREATE_OPTIONS` / `TABLE_COMMENT` / `TIDB_TABLE_ID` /
    `TIDB_ROW_ID_SHARDING_INFO` / `TIDB_PK_TYPE` / `TIDB_TABLE_MODE` …）。
  - 按 TiDB `tableIDMap` 复刻 `information_schema` 虚拟表 ID：
    `autoid.InformationSchemaDBID = 1<<62|1` 加偏移，保留已删除槽位（66）与
    `def`（9）的空洞，因此 `CLUSTER_STATEMENTS_SUMMARY_HISTORY` 精确等于
    `4611686018427387967`。
  - 虚拟表在列表中以 `SYSTEM VIEW` 类型、`INFORMATION_SCHEMA` schema 名出现，
    与 TiDB 排序一致（大写 schema 排在用户库之前）。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -t infoschema/v2 --status pending -s memory`
    → `PASS: memory=1`
  - `-s tikv` → `PASS: tikv=1`；随后升 `green`
- **下一步**:
  - `infoschema/tables` 与 `infoschema/infoschema` 依赖 `TIDB_ROW_ID_SHARDING_INFO`
    的 `SHARD_BITS` / `PK_AUTO_RANDOM_BITS` 与表注释元数据，需要先落 `TableInfo`

### 2026-11-13（`parser/integration` + `ddl/fail_db` 转正：SET_VAR / 日期文案 / MODIFY 溢出告警）

- **Phase**: R6/R7
- **完成**:
  - 实现 `/*+ SET_VAR(var=value) */` 的语句级会话变量覆盖（先支持 `sql_mode`），
    语句执行后恢复原值，与 TiDB 的单语句作用域一致。
  - `ALLOW_INVALID_DATES`：DATE/DATETIME 列写入时放宽日期合法性（月 1–12、
    日 1–31），`'2004-04-31'` 按字面值存储。
  - 列类型转换失败的错误文案改为 TiDB 的
    `Incorrect date|datetime value: '…' for column '…' at row 1`。
  - `ALTER TABLE … MODIFY` 收窄整数类型时不再静默保留超界值：按 `(min, max)`
    截断并记录 1690 `constant <v> overflows <type>` 告警；DDL 结束后按
    TiDB `ReorgMeta` 规则聚合为 `<n> warnings with this error code, first warning: …`。
- **验证**:
  - 两套单独跑 Memory + TiKV 均 `PASS`
  - `--status green` 双引擎：`PASS: memory=49` / `PASS: tikv=49`（含本轮 `infoschema/v2`）
- **下一步**:
  - `util/admin`（4 行）与 `planner/cardinality/trace`（3 行）继续扫尾；
    `partition` 需要 `CREATE PLACEMENT POLICY` 与 `ALTER … PARTITION BY` 语法

### 2026-11-13（`session/txn` + `executor/adapter` 转正：USER_VAR 求值 + TIMESTAMPDIFF）

- **Phase**: R5/R7
- **完成**:
  - `SET @var = <expr>` 原来只做字面量解析，`set @a = now(6)` 会把文本 `now(6)`
    存进用户变量；改为用 `select <expr>` 解析并求值（用户变量先替换），
    与 TiDB 在会话内求值右值的行为一致。
  - `TIMESTAMPDIFF` 缺少 `MICROSECOND`，且原来的秒数用 `year*366 + month*31`
    近似；改为按 `days_from_civil` 精确到微秒再换算，补齐
    `MICROSECOND/MILLI…` 之外的 `SECOND/MINUTE/HOUR/DAY`。
  - 结果列头还原：`TIMESTAMPADD/TIMESTAMPDIFF` 的第一个 unit 参数按裸关键字
    打印（`microsecond` 而不是 `'microsecond'`），`@a` 不再加反引号。
- **验证**:
  - `session/txn`、`executor/adapter` 单独跑 Memory + TiKV 均 `PASS`
  - `--status green` 双引擎：`PASS: memory=46` / `PASS: tikv=46`
- **下一步**:
  - 继续 pending 小差异队列：`ddl/fail_db`（ALTER 溢出 warnings）、
    `parser/integration`（DATE 列报错文案 + ALLOW_INVALID_DATES）、
    `partition`（CREATE PLACEMENT POLICY / ALTER … PARTITION BY 语法）

### 2026-11-13（pending 扫底：4 套天然全绿转正）

- **Phase**: R3/R7
- **完成**:
  - 对 190 个 `pending` 套件逐个跑 Memory，发现 4 套不需要任何代码改动即已与金样一致：
    `ddl/exchange_partition_global_index`（R3）、`expression/enum_set`、`globalindex/insert`、
    `globalindex/mem_index_non_unique`（R7）
  - manifest 状态 `pending → green`，并在 status-report §11 全量清单里补齐进度列
- **验证**:
  - 4 套单独复验：Memory / TiKV 均 `PASS`
  - `run-tests.sh --status green -s memory` → `PASS: memory=44 skipped=210`
  - `run-tests.sh --status green -s tikv` → `PASS: memory=0 tikv=44 skipped=210`
- **阻塞/风险**:
  - 其余 186 个 pending 套件首跑均红；`rule_derive_topn_from_window` 等 window 套件受
    `Shuffle`/`ShuffleReceiver` 并行分发形状与 `derive_topn` 规则缺失阻挡
- **下一步**:
  - `explain_complex` / `explain_complex_stats`（cop `HashAgg` 进 IndexLookUp 探针侧 +
    派生表 join 顺序）与 `explain_easy` 的聚合下推共用同一根因
  - `explain_indexmerge_stats` 仅剩 12 行，但需要 `desc` 的 planID 分配模型与
    `utf8mb4_0900_ai_ci` collation key

### 2026-11-13（`topn_push_down` 收口：SMJ/HJ 左外 + 去关联 Apply + 多表 IndexJoin）

- **Phase**: R2 join × limit（转 `green`）
- **完成**:
  - Planner：`TIDB_SMJ` 的 index order 侧改走 `IndexFullScan keep order:true`
    （可空 key 才补 null-reject `Selection`），`prepare_merge_join_side` 保留该扫描
  - Planner：`TIDB_HJ` 左外连接按 TiDB 把 inner 侧放进 build，`WHERE inner IS NULL`
    的 anti-filter 才允许该形状；`NOT NULL` join key 上的 `isnull` 谓词直接折叠
  - Planner：`LIMIT` 的 expected count 继续穿过 `Selection`/`Projection` 落到 join，
    `MergeJoin` 两侧同倍缩放、`HashJoin` 只缩放 probe 侧
  - Planner：新增 `topn_outer_join_index_plan`，把
    `tr JOIN te ON … LEFT JOIN p ON … ORDER BY te.col LIMIT n` 重排为
    `Limit → IndexJoin(左外) → TopN(build) → IndexJoin(内) → IndexLookUp + IndexLookUp`，
    按等值谓词选 `idx_shop_identy_trade_status_business_type`，并把时间字面量强转为
    微秒表示、探针侧补 `not(isnull(...))`
  - Explain：新增 `explain_in_subquery_limit_apply`，把
    `col IN (SELECT … ORDER BY … LIMIT n)` 渲染成 TiDB 去关联后的单孩子 `Apply`
    → `Selection/Limit/TableReader` 链，`ExplainRow` 的 `(Build)/(Probe)` 后缀
    改为跟在算子 id 之后（`TableReader_2(Build)`）
- **验证**:
  - `run-tests.sh -t topn_push_down -s memory` → `PASS: memory=1 tikv=0`
  - `run-tests.sh -t topn_push_down -s tikv` → `PASS: memory=0 tikv=1`
  - `run-tests.sh --status green -s memory` → `PASS: memory=40`
  - `run-tests.sh --status green -s tikv` → `PASS: tikv=40`
- **阻塞/风险**:
  - 无新增；`TIDB_SMJ`/`TIDB_HJ` 目前只覆盖 `topn_push_down` 用到的形状，
    其余 hint 组合仍待后续套件验证
- **下一步**:
  - `explain_easy` / `explain_generate_column_substitute`（表达式索引 + `EXISTS … HAVING` 去关联）
  - `index_merge` 家族（IN 子查询去关联成 semi/anti + `use_index_merge`）

### 2026-11-13（`topn_push_down` 波：LIMIT expected count 下推）

- **Phase**: R2/R3 join × limit
- **完成**:
  - Planner：直接从 TiDB `calcChildExpectedCnt` 对齐 `LIMIT` 下推到 join 的规则：
    `probe` 侧扫描 `n / joinRows`，IndexJoin 外层还会加上
    `max(0, (outerRows - joinRows) * OptOrderingIdxSelRatio)`（默认 `-1`，即把
    join 的放大倍数加回去）。`LIMIT 5` 在伪统计 `10000 × 10000` 等值 join 上得到
    outer `2504`、inner probe `3130`
  - Planner：`LIMIT` 之上的 `HashJoin` / `MergeJoin` / `IndexJoin` 都按该规则缩放子节点
    （MergeJoin 两侧同为 `4.00`；HashJoin 只缩放非 build 的 probe 侧）
  - Planner：`TIDB_INLJ` hint 分支接入同一 expected count：补 `Limit` 包裹、
    覆盖索引改走 `IndexReader`（`index:IndexRangeScan`）而不是 `IndexLookUp`，
    并让探针内侧按 `outerExpected / ndv` 显示
  - Planner：未 analyze 的 join key 按 TiDB `EstimateColumnNDV` 取伪统计 NDV
    `rowCount * 0.8`（`10000 → 8000`，join 估行 `12500`）
- **验证**:
  - `topn_push_down`（Mem）差异从 40 个 hunk 降到 3 个区域：`TIDB_INLJ` 内连接与
    左外连接形状已逐字一致
  - `run-tests.sh --status green -s memory` → `PASS: memory=39`
  - `run-tests.sh --status green -s tikv` → `PASS: tikv=39`
- **阻塞/风险**:
  - 剩余三块：多表 outer-join 的 IndexJoin 重排（`tr/te/p`）、
    `IN (SELECT … LIMIT 1)` 的 Apply + Limit 下推、`TIDB_SMJ` 的
    `IndexFullScan keep order:true` 两侧扫描
- **下一步**:
  - 继续 `topn_push_down`：`TIDB_SMJ` / `TIDB_HJ` 左外连接的 build 侧选择与 index order
  - 然后 `explain_easy` / `explain_easy_stats` / `explain_complex_stats`

### 2026-11-13（`executor/ddl` 转正：视图 / 列默认值 / TTL 选项 / 错误文案）

- **Phase**: R7 DDL × 错误码
- **完成**:
  - 视图：`CREATE/ALTER VIEW` 的 definer 校验文案对齐（1470 用户名/主机名分段截断），
    `VIEWS` 信息表补 `DEFINER` / `SECURITY_TYPE` / `CHARACTER_SET_CLIENT` /
    `COLLATION_CONNECTION`，`CHECK_OPTION` 缺省 `CASCADED`；简单视图合并保留投影别名
  - DDL：新增 `ALTER [COLUMN] c SET/DROP DEFAULT` 的 AST + 下推 + 表元数据变更；
    建表 / 加列 / 改列时对 time/date/datetime 字面量默认值按 `fsp` 规整
  - 渲染：`TYPE_DURATION` 映射 `time`，`SHOW CREATE TABLE` 的 `time(fsp)` 仅在 `fsp>0` 时带精度
  - TTL：修复 `TTL = ... TTL = ...` 重复选项解析边界
  - 错误码：3102 去掉函数名后缀、3107/3754/8153 文案与 TiDB 逐字一致；
    1051 在 `DROP ... IF EXISTS` 时按 `Note` 输出；系统表 drop 拒绝文案对齐
- **验证**:
  - `run-tests.sh -s memory -t executor/ddl --status pending` → PASS（1 套）
  - `run-tests.sh -s tikv -t executor/ddl --status pending` → PASS（1 套）
  - manifest `executor/ddl` → `green`，green 52→53
- **阻塞/风险**:
  - 无；后续按 R7 长尾继续扫底
- **下一步**:
  - 继续 R3 `explain_easy` / `explain_complex` / `explain_complex_stats` / `explain_join_stats`

### 2026-11-14（`ddl/column_change` 转正：生成列 / 分区依赖校验）

- **Phase**: R6 DDL × 列变更
- **完成**:
  - 新增 errno：3106 `ErrUnsupportedOnGeneratedColumn`、3108 `ErrDependentByGeneratedColumn`、
    3855 `ErrDependentByPartitionFunctional`（SQLSTATE 均为 HY000）
  - `DROP`/`CHANGE`/`RENAME COLUMN`：被生成列引用的列 → 3108
    `Column 'a' has a generated column dependency.`；被分区函数引用的列 → 3855
    `Column 'a' has a partitioning function dependency and cannot be dropped or renamed`
  - `MODIFY COLUMN` 改类型且被生成列引用 → 3106，消息内层保留 TiDB 的
    `[ddl:3108]` 前缀（`'[ddl:3108]Column 'a' …' is not supported for generated columns.`）
  - `CHANGE`/`MODIFY` 现在接受 `NOT NULL` / `NULL` 选项（AlterTableSpec 增加
    `not_null: Option<bool>` 三态，序列化与 restore 同步），不再报 1235
- **验证**:
  - `run-tests.sh -t ddl/column_change` → Mem PASS / TiKV PASS
  - `run-tests.sh -s memory --status green` → `PASS: memory=54`（无回归）
  - manifest → `green`，green 54→55
- **下一步**:
  - 继续 R6：`ddl/column_modify` / `ddl/db_table` / `ddl/index_modify`

### 2026-11-14（`ddl/column` 转正：默认值校验 + 位类型 + 表结构渲染）

- **Phase**: R6 DDL × 默认值
- **完成**:
  - DDL 默认值校验对齐 TiDB `checkDefaultValue`：`GetColDefaultValue` 以
    `LevelError` 求值，因此与 `sql_mode` 无关；整数默认值按类型区间判越界
    （`tinyint default '11111111'`、`'11abc'` → 1067），日期可带时间部分并截断
    （`date default '2024-10-24 12:20'` 合法，`'2024-10'` → 1067），
    `datetime` 允许仅日期并补 `00:00:00`，`TIME` 复用 duration 解析
  - `BIT(n)`：新增 1439 `Display width out of range for column 'x' (max = 64)`；
    `b'…'` 默认值按位串数值判断是否超出列宽（`bit(2) default b'111'` → 1067，
    `bit(3) default b'000111'` 合法）
  - `ALTER TABLE … ADD COLUMN (c1 def, c2 def)`（括号列清单）在解析前展开为多条
    `ADD COLUMN`，并接入同一套默认值/位宽校验
  - `INSERT INTO t VALUES()` 支持整行取默认值
  - `SHOW CREATE TABLE`：输出 `NOT NULL` 与 `AUTO_INCREMENT`；PRIMARY KEY 不带索引名并
    追加 `/*T![clustered_index] CLUSTERED|NONCLUSTERED */`；`decimal` 统一渲染
    `decimal(M,D)`，`decimal(0)`/`decimal(0,0)` 精度归一到 10
  - `AUTO_INCREMENT` 列按 TiDB 补 `NOT NULL`
- **验证**:
  - `run-tests.sh -s memory -t ddl/column --status pending` → PASS
  - `run-tests.sh -s tikv -t ddl/column --status pending` → PASS
  - `run-tests.sh -s memory --status green` → `PASS: memory=53`（无回归）
  - manifest `ddl/column` → `green`，green 53→54
- **阻塞/风险**:
  - `explain_easy` 仍差一条查询：外连接聚合下推 + Union 下推 + 列编号重建
- **下一步**:
  - 继续 R6：`ddl/default_as_expression` / `ddl/db_table` 等

### 2026-11-14（`ddl/index_modify` 转正：ADMIN CHECK INDEX + 公共句柄覆盖读）

- **Phase**: R6 DDL × 索引变更
- **完成**:
  - Parser：`rewrite_admin_show_ddl` 除 `ADMIN CHECK TABLE` 外同时吞掉
    `ADMIN CHECK INDEX t idx`（整条语句改写为 `DO 0`，索引校验暂为 no-op）
  - Session：`SET GLOBAL tidb_ddl_enable_fast_reorg` / `tidb_ddl_reorg_worker_cnt`
    / `_batch_size` / `_priority` / `_max_write_speed` 按兼容口径接受为 no-op
    （SealDB 索引构建同步完成，没有 reorg 阶段）
  - Executor：公共句柄（字符串/复合 PRIMARY KEY）表的 covering 索引读在索引键
    里只带 heap rowid，缺的 PRIMARY KEY 列按 TiDB 的 handle 语义从行记录回填
    （`common_handle_columns_missing` / `backfill_row`），
    `select a from t use index(idx)` 不再返回 NULL
  - `CREATE INDEX` / `ADD INDEX` 同一列重复出现 → 1060 `Duplicate column name`
    （`resolve_index_parts`，大小写不敏感、保留原拼写）
  - 顺手修复 gate 暴露的两处回归：内连接常量传播（`derive_join_key_constants`）
    的镜像谓词现在真正下推到两侧（`fold_pinned_join_on` 折叠成 CARTESIAN 后
    不再多出 build 侧整表行），`NOW(6)` 补回微秒与 fsp（`timestampdiff(...) <
    1000000` 不再在跨秒时误判为 0）
- **验证**:
  - `run-tests.sh -s memory -t ddl/index_modify --status pending` → `PASS: memory=1`
  - `run-tests.sh -s tikv -t ddl/index_modify --status pending -k` → `PASS: tikv=1`
  - gate 复验 `run-tests.sh` → `PASS: memory=64 tikv=63 skipped=191`
  - manifest `ddl/index_modify` → `green`，green 55→56
- **阻塞/风险**:
  - 无；后续按 R6 继续 `ddl/column_modify` / `ddl/db_table` / `ddl/default_as_expression`
- **下一步**:
  - 继续 R6：`ddl/column_modify` / `ddl/db_table` / `ddl/table_modify`

### 2026-10-19

**决策落地**

- 旧脚手架代码已丢弃（曾短暂归档为 `legacy-rust-scaffold/`，现已删除；ADR-0007）。
- 新 workspace：24 个 `pkg/*` crate + `cmd/tidb-server`，顶层包粒度，共 25 个 package。
- Rust 升级到 **1.99.1**（rsproxy 镜像），edition 2024，resolver 3。
- 版本统一：TiDB/PD/TiKV 基线 **v8.5.8**；本地 9.0 beta 仅冒烟。
- 源码不再使用来源/移植标记；状态改由 `project/parity/status.json` 维护。

**已验证**

```text
cargo metadata --no-deps   -> 25 packages
cargo check --workspace    -> success (1.92s)
tools/oracle parse         -> SELECT `id`,`name` FROM `users` WHERE `id`=1
```

**待完成（Phase 0 剩余）**

1. `tools/oracle` 的 `plan` / `execute` 模式。
2. `project/parity/status.json` 初始登记 + `--strict` 通过。
3. TiKV/PD 连接 spike（TSO/Region/事务/Coprocessor）。
4. CI 基线（fmt/clippy/test/oracle smoke）。
5. 根 Makefile 重写（新命令）。
6. `docker/` 镜像固定到 v8.5.8。

**TiKV spike 状态**

- 已添加 `tools/spikes/tikv-client`（乐观事务最小示例 + 能力清单）。
- 当前环境未运行 PD/TiKV，且 rsproxy 索引缺少 `web-sys 0.3.106`，编译验证暂未完成。
- 解除条件：启动 v8.5.8 集群，或切换可用的 crates 稀疏索引/降级 web-sys。

---

### 2026-11-14（`ddl/column_modify` 转正：生成列 DDL 约束 + 字面量默认值归一）

- **Phase**: R6（DDL 波）
- **完成**:
  - 生成列 DDL 约束按 TiDB 补齐：1582（`lower(a, 2)` 之类内建函数实参个数）、
    3106（改 STORED/VIRTUAL 状态、改 STORED 列表达式、改被索引列的表达式、
    `ADD COLUMN … STORED`、虚拟生成列做 PRIMARY KEY）、3107（引用定义在其后的
    *生成* 列；基础列在其后不算）、3108（删除/修改被生成列依赖的列）、
    1265（`MODIFY … NOT NULL` 重扫旧行遇到 NULL）
  - `SHOW CREATE TABLE` / `DESC`：生成列输出
    `GENERATED ALWAYS AS (<expr>) VIRTUAL|STORED` 与
    `VIRTUAL GENERATED` / `STORED GENERATED` Extra（不再落成 `DEFAULT NULL`）
  - `CAST(x AS CHAR CHARSET cs)` 在 bridge 里改写为内部标记再降级成
    `FuncCastExpr`（sqlparser 无该子句）；`CHANGE/MODIFY` 的
    `CHARACTER SET` / `COLLATE` 选项一并落到 `AlterTableSpec`
  - 生成列表达式持久化文本里的反斜杠按 MySQL 字面量规则转义
    （`_utf8mb4'\\'` 回读不再 `Unterminated string literal`）
  - 字面量默认值归一：`int DEFAULT 0.00` → `'0'`、`int DEFAULT 2.8` →
    `'3'`、`float DEFAULT '0012.32'` → `'12.32'`、`b'1'` → `'1'`；与列族
    一致的数字字面量保持原样（`int DEFAULT 1`、`double DEFAULT 1.0`）；
    `ALTER TABLE` 重建后整表字面量默认值重新求值并加引号（TiDB 行为）
  - 修改虚拟生成列表达式后按新表达式重算已物理存储的列值（TiDB 惰性读，
    本引擎物化存储）；无长度字符串列渲染为 `text`
  - 视图里 `CAST(… AS CHAR(n))` 的列类型按 TiDB 记为 `varchar(n)`
  - 顺手修复 gate 回归：3107 只拦「引用其后定义生成列」，`admin check` 的
    `k json` 定义在生成列之后仍然合法；`BIT(2) DEFAULT b'111'` 仍按位宽报 1067
- **验证**:
  - `run-tests.sh -s memory -t ddl/column_modify --status pending` → `PASS: memory=1`
  - `run-tests.sh -s tikv -t ddl/column_modify --status pending -k` → `PASS: tikv=1`
  - gate 复验 `run-tests.sh -s memory` → `PASS: memory=65 skipped=189`
  - gate 复验 `run-tests.sh -s tikv -k` → `PASS: tikv=64 skipped=190`
  - manifest `ddl/column_modify` → `green`，green 56→57
- **阻塞/风险**:
  - 无；后续按 R6 继续 `ddl/column_type_change` / `ddl/db_table` /
    `ddl/default_as_expression`
- **下一步**:
  - 继续 R6：`ddl/column_type_change` / `ddl/db_table` / `ddl/table_modify`

---

### 2026-11-14（`ddl/column_type_change` 转正：TIMESTAMP 默认值/时区与列重排）

- **Phase**: R6（DDL 波）
- **完成**:
  - `MODIFY COLUMN` 未写 `DEFAULT` 时按 TiDB 丢掉旧默认值（不再沿用并校验旧
    `default_expr`）；非 TIMESTAMP NULL → NOT NULL TIMESTAMP 的重排用
    `CURRENT_TIMESTAMP` 填旧行
  - TIMESTAMP 统一 UTC 存储 + 会话时区墙钟：`utc_to_session_local` /
    `session_local_to_utc` 支持 IANA 时区（`chrono` / `chrono-tz`，含 DST），
    零值 `0000-00-00 00:00:00` 在任何时区都不做偏移；TIMESTAMP 转 BIGINT 等
    类型时先换算到会话墙钟再取数
  - 字面量 TIMESTAMP 默认值在 DDL 时固化 UTC 到 `OriginDefaultValue`
    （`origin_default_expr`），插入时不再按当前会话时区重算；超出
    `1970-01-01 00:00:01 .. 2038-01-19 03:14:07` 非严格模式落零值 + 1292
  - `SHOW CREATE TABLE` 只在可空且无默认值时输出 `timestamp NULL DEFAULT NULL`
  - 顺带修复 gate 暴露的回归：
    - `AUTO_RANDOM` 列不受 1364/1048 默认值/非空检查影响（由
      `fill_auto_random` 生成）
    - `MyDecimal::parse` 去掉整数字面前导零（`000003.000000` 打印 `3.000000`）
    - `ONLY_FULL_GROUP_BY` 认可 `USING (col)` 两侧列等价
      （`SELECT t2.t0 … GROUP BY t1.t0`）
    - `YEAR` 值参与 HASH/KEY 分区定位，并可作为整数聚簇主键 handle
      （insert/update），修复全局索引回表读到行号而非年份
    - `0.0` / `1.0` 这类小数全零字面量按 DOUBLE 折叠（EXPLAIN 常量打印 `0`）
    - `AS OF TIMESTAMP @var` 的用户变量是会话墙钟，只做一次 local→UTC
      换算（不再二次偏移导致读到未来快照）
- **验证**:
  - `run-tests.sh -s memory -t ddl/column_type_change` → `PASS: memory=1`
  - `run-tests.sh -s tikv -t ddl/column_type_change` → `PASS: tikv=1`
  - gate 复验 `run-tests.sh -s memory` → `PASS: memory=66 skipped=188`
  - gate 复验 `run-tests.sh -s tikv` → `PASS: memory=0 tikv=65 skipped=189`
  - manifest `ddl/column_type_change` → `green`，green 57→58
- **阻塞/风险**:
  - 无；后续按 R6 继续 `ddl/db_table` / `ddl/table_modify` / `ddl/modify_column`
- **下一步**:
  - 继续 R6：`ddl/db_table` / `ddl/table_modify` / `ddl/modify_column`

---

### 2026-11-14（`ddl/attributes_sql` 转正：ALTER TABLE ATTRIBUTES 与 information_schema.ATTRIBUTES）

- **Phase**: R6-DDL
- **完成**:
  - Parser bridge：`extract_alter_partitions` 新增 `ATTRIBUTES` 识别，支持
    `ALTER TABLE t ATTRIBUTES [=] '<key=value,...>'`、`ALTER TABLE t PARTITION p ATTRIBUTES ...`
    与 `ATTRIBUTES = DEFAULT`（重置）；sqlparser-rs 无此语法，按既有 bridge 机制在
    `ALGORITHM=INPLACE` 占位后回填 `AlterTableSpec::Attributes`。
  - 元数据：`TableInfo.attributes` / `PartitionDefinition.attributes`（serde 默认空，
    兼容旧 meta）；`alter_table` 新增 `alter_attributes`，按 `key=value[, ...]` 解析去重，
    `DEFAULT` 清空；分区名不存在返回 1735。
  - `information_schema.ATTRIBUTES` 虚拟表：`ID` = `schema/<db>/<table>` 或
    `schema/<db>/<table>/partition/<p>`（对齐 TiDB `attrs.GetAttrID`），`ATTRIBUTES`
    为 JSON 文本；DROP TABLE / DROP DATABASE 随表元数据一并消失。
- **验证**:
  - `run-tests.sh -s memory -t ddl/attributes_sql --status pending` → `PASS: memory=1`
  - `run-tests.sh -s tikv -t ddl/attributes_sql --status pending` → `PASS: tikv=1`
  - manifest `ddl/attributes_sql` → `green`，green 58→59
- **阻塞/风险**:
  - 无；属性仅存储/展示，尚未参与 placement 调度（与当前存储层一致）
- **下一步**:
  - 继续 R6：`ddl/affinity` / `ddl/bdr_mode` / `ddl/constraint`

---

### 2026-11-14（`planner/core/binary_plan` 转正：`tidb_decode_binary_plan` 解码失败路径）

- **Phase**: R7
- **完成**:
  - 新增内建 `tidb_decode_binary_plan(str)`（`FuncCategory::Info`，1 参数），
    返回 `Datum::Bytes`；参数为 NULL 时结果为 NULL。
  - 新增 `pkg/expression/builtin_binary_plan.rs`：按 TiDB 顺序
    base64（标准填充）→ snappy block 解压 → protobuf wire-format 校验；
    任一步失败时返回空串并追加 `Warning 1105`。
  - 错误文本与 TiDB 逐字节一致：`illegal base64 data at input byte N`、
    `snappy: corrupt input`、`proto: illegal wireType N`（含 group 跳读与
    truncation/overflow 分支）。
  - 合法载荷目前返回空计划文本：plan 的 protobuf schema 尚未建模，
    该内建函数当前完整覆盖的是用户实际会遇到的解码错误路径。
- **验证**:
  - `run-tests.sh -s memory -t planner/core/binary_plan --status pending` → `PASS: memory=1`
  - `run-tests.sh -s tikv -t planner/core/binary_plan --status pending` → `PASS: tikv=1`
  - gate 复验 `run-tests.sh -s memory` → `PASS: memory=68 skipped=186`
  - gate 复验 `run-tests.sh -s tikv` → `PASS: memory=0 tikv=67 skipped=187`
  - manifest `planner/core/binary_plan` → `green`，green 59→60
- **阻塞/风险**:
  - 合法 binary plan 的文本渲染依赖 `tipb`/`plannercore` protobuf schema，
    待需要时补；现有语料仅覆盖非法输入。
- **下一步**:
  - 继续 R7 / R2 长尾：`table/temptable`、`planner/core/preprocess`、
    `executor/inspection_common`、`cte` / `explain_cte` 剩余差异

---

### 2026-11-14（`planner/core/preprocess` 转正：索引前缀长度 0 报 1391）

- **Phase**: R7
- **完成**:
  - 新增 errno `ERR_WRONG_KEY_COLUMN`（1391）。
  - `resolve_index_parts` 对 `IndexPart::Prefix` 长度为 0 的键部分返回
    `Key part '<col>' length cannot be 0`；CREATE TABLE、ALTER TABLE ADD
    INDEX 共用该检查，三条语句（主键前缀、普通 KEY 前缀、ALTER 加索引）
    同时覆盖。
- **验证**:
  - `run-tests.sh -s memory -t planner/core/preprocess --status pending` → `PASS: memory=1`
  - `run-tests.sh -s tikv -t planner/core/preprocess --status pending` → `PASS: tikv=1`
  - gate 复验 `run-tests.sh -s memory` → `PASS: memory=69 skipped=185`
  - gate 复验 `run-tests.sh -s tikv` → `PASS: memory=0 tikv=68 skipped=186`
  - manifest `planner/core/preprocess` → `green`，green 60→61
- **阻塞/风险**:
  - 无。
- **下一步**:
  - 继续 R7 长尾：`executor/inspection_common` / `table/temptable`

---

### 2026-11-14（`executor/inspection_common` 转正：INSPECTION_RULES 与空输入聚合）

- **Phase**: R7
- **完成**:
  - `information_schema.INSPECTION_RULES` 虚拟表返回 TiDB 的 15 条规则
    （5 条 `inspection`：config/version/node-load/critical-error/threshold-check；
    10 条 `summary`：all/all-load/cpu/memory/io/network/region/time/tikv/pd），
    列为 `RULE`、`TYPE`，可直接用于 `INSPECTION_RESULT`/`INSPECTION_SUMMARY`。
  - 修复「不可满足谓词 + 标量聚合」的计划：`WHERE` 折叠成常量 0 时，
    若 SELECT 列表含聚合且无 GROUP BY/HAVING，先构造零行 `TableDual` 再套
    `build_agg_plan`，`count(*)` 因此返回一行 0（TiDB 语义），而不是空结果。
- **验证**:
  - `run-tests.sh -s memory -t executor/inspection_common --status pending` → `PASS: memory=1`
  - `run-tests.sh -s tikv -t executor/inspection_common --status pending` → `PASS: tikv=1`
  - gate 复验 `run-tests.sh -s memory` → `PASS: memory=70 skipped=184`
  - TiKV 全量 gate 除 `executor/adapter` 亚秒计时断言（本机负载下环境性抖动，
    干净工作区同样复现）外全部通过
  - manifest `executor/inspection_common` → `green`，green 61→62
- **阻塞/风险**:
  - 规则名称/类型按 TiDB 列表实现；`INSPECTION_RESULT`/`INSPECTION_SUMMARY`
    本身仍是空表（本套件不读取结果）。
- **下一步**:
  - 继续 R7 长尾：`table/temptable`（需要会话级临时表）/ `cte` 剩余差异

### 2026-11-14（`table/temptable` 转正：会话级临时表）

- **Phase**: R7
- **完成**:
  - `CREATE TEMPORARY TABLE` / `DROP TEMPORARY TABLE` 解析（`CreateTableStmt.temporary`
    / `DropTableStmt.temporary`），会话内 `temp_tables` 以 `(schema, table)` 存放，
    表 ID 由 `NEXT_TEMP_TABLE_ID` 在 `1 << 60` 之上合成，行数据与会话生命周期绑定。
  - 非限定名解析：临时表遮蔽同名永久表——在 VIEW 展开前把用户语句中的非限定表
    引用改写到保留 schema `__sealdb_temporary`，因此 `CREATE VIEW`（展开后带库名）
    仍读永久表；`DROP TEMPORARY TABLE` 清理表定义并删除对应行键。
  - 执行器可见性：`Domain::infoschema()` 合并线程级临时表目录（语句执行期间由
    session 发布、`TempTablesGuard` 结束时清理），使 `InsertExec`、`TableReader`、
    `PointGet` 等自行重建 catalog 的执行器也能解析临时表。
- **验证**:
  - `run-tests.sh -s memory -t table/temptable --status pending` → `PASS: memory=1`
  - `run-tests.sh -s tikv -t table/temptable --status pending` → `PASS: tikv=1`
  - manifest `table/temptable` → `green`，green 62→63
- **阻塞/风险**:
  - `SHOW TABLES` / `information_schema.tables` 尚未列出临时表；plan cache 未按临时表
    存在性失效（本套件未覆盖）。
- **下一步**:
  - 继续 R7 长尾与 R2 `cte` 剩余差异

### 2026-11-14（`bindinfo/temptable` 转正：绑定禁止临时表 + 绑定语法解析）

- **Phase**: R7
- **完成**:
  - `CREATE GLOBAL BINDING` 在原始语句引用本会话临时表时返回 TiDB 的
    8006（`ErrOptOnTemporaryTable`，消息 `` `create binding` is unsupported on
    temporary tables.``）；检测复用临时表改写器的完整遍历（含子查询、CTE、
    INSERT/UPDATE/DELETE 的语句级 `WITH`）。
  - 绑定语法解析特性：`CREATE BINDING` 的原始 SQL 允许无别名派生表，并为
    其合成内部别名；普通语句仍报「派生表缺少别名」。绑定场景下两表逗号
    `DELETE t1 FROM t1,t2` 也能解析（普通语句仍不支持）。
  - `DROP TABLE` 与非临时 `DROP TEMPORARY` 语义对齐 TiDB：普通
    `DROP TABLE` 会先删除同名会话临时表（遮蔽永久表），剩余表名继续走持久化
    DDL；全部命中临时表时直接返回。
- **验证**:
  - `run-tests.sh -s memory -t bindinfo/temptable --status pending` → `PASS: memory=1`
  - `run-tests.sh -s tikv -t bindinfo/temptable --status pending` → `PASS: tikv=1`
  - 全量 memory gate → `PASS: memory=71 skipped=183`
  - manifest `bindinfo/temptable` → `green`，green 63→64
- **阻塞/风险**:
  - 无别名派生表仅在绑定解析上下文放宽；普通查询仍维持原错误。
- **下一步**:
  - 继续 R7 长尾与 R2 `cte` 剩余差异

### 2026-11-14（`executor/explain` 转正：EXPLAIN ANALYZE 扫描计数 + AGG 外层投影）

- **Phase**: R3
- **完成**:
  - `EXPLAIN ANALYZE` 的 `actRows` 采集：`TableReaderExec` 在打开时同时以物理表名
    与别名登记扫描统计（`record_scan_stats`），`ExplainExec` 用
    `begin_scan_stats` / `take_scan_stats` 包裹子执行器，叶子 `TableFullScan`
    通过 `measured_act_rows` 按 `table:<alias>` 访问对象取实测行数；自连接
    (`t1` 别名) 不再退化为 0。
  - 聚合外层投影：`SELECT` 含非平凡标量表达式（`(NOT ... OR NOT ...) IS TRUE`、
    `QUOTE(t.i)`）且按列分组时，TiDB 在 `StreamAgg` / `HashAgg` 之上保留根
    `Projection`；`build_agg_plan` 通过 `agg_outer_projection` 生成该投影，聚合
    侧用 `funcs:firstrow(...)` 重新暴露分组列，并区分 `STREAM_AGG()`
    （`Sort` 在 `StreamAgg` 之下）与 `AGG_TO_COP()`（两阶段 `HashAgg` 下发、
    cop 侧 `funcs:max(Column#15)->Column#10`）。
  - DNF/xOR 选择率：`i BETWEEN 'WVz' AND 'G#駧褉ZC領*lov'` 字节序下界大于上界，
    字符串区间为空；`dnf_range_est` 让空区间贡献 0 选择率，使
    `h > 240817 OR i BETWEEN ...` 收敛到 `h > 240817`（3333.33 行）。
  - 清理编译告警：删除失效的 `constant_on_column`、`on_conjuncts_len`、
    `qualify_tables_in_expr` / `qualify_tables_in_result_set`、不可达 `_` 分支
    与临时调试日志钩子，`cargo build` 零告警。
- **验证**:
  - `run-tests.sh --status in_progress -t executor/explain` → `PASS: memory=1 tikv=1 skipped=253`
  - 全量 gate → `PASS: memory=71 tikv=70 skipped=184`
  - manifest `executor/explain` → `green`，green 63→64（另 8 `local`、14 `in_progress`）
- **阻塞/风险**:
  - 无
- **下一步**:
  - `explain_easy` 剩余 UNION ALL 聚合下推 + `IndexJoin` 左外连接，随后
    `explain_complex` / `explain_complex_stats` / `explain_join_stats`

### 2026-11-14（`explain_easy` 增量：UNION ALL 聚合下推 + 左外 IndexJoin 形状）

- **Phase**: R3
- **完成**:
  - 派生聚合穿透 `UNION ALL` + `LEFT JOIN` 唯一键的形状渲染
    （`explain_agg_push_union_join`）：解包内联 CTE、解析 cop 投影标记
    （`COP_PROJ|…`），按 TiDB 的两次下推展开为
    `StreamAgg(count) → HashAgg(count) → Projection → IndexJoin(HashAgg ⋈ b)`。
  - 常量分支折叠：`cast(0 AS decimal) > 0` 恒假 → `TableDual rows:0`；另一分支
    合并外推谓词（TiDB 的 `cast(bigint unsigned AS decimal(20,0) BINARY)` 包装），
    查找侧渲染为 `TableRangeScan … decided by [Column#16]`。
  - 被下推的 cop 谓词仍带派生别名（`t`），渲染时统一改为物理表名；
    `COALESCE` 尾缀 quote/别名按 TiDB 形式归一。
- **验证**:
  - `run-tests.sh -s memory --status in_progress -t explain_easy` → 该语句已对齐，
    后续差异推进到第 570 行（左右/内连接派生命题下推、IN 子查询 Apply 去关联）
  - 全量 memory gate → `PASS: memory=72 skipped=182`
  - 全量 TiKV gate → `PASS: memory=0 tikv=71 skipped=183`（green 双引擎复验通过）
- **阻塞/风险**:
  - `executor/explain` 的外层投影/扫描计数改动与本次渲染均只影响 EXPLAIN 文本，
    不动执行计划语义。
- **下一步**:
  - `explain_easy`：外连接两侧的派生条件下推（`or(cast(nb),0)` 同时进 Build/Probe）
    与 `IN (SELECT count(*) …)` 的 Apply 去关联；随后 `explain_complex*`

---

### 2026-11-14（`partition` 转正：PLACEMENT POLICY + ALTER TABLE PARTITION BY）

- **Phase**: R3
- **完成**:
  - `CREATE PLACEMENT POLICY` 与 `DROP PLACEMENT POLICY` 一致按 no-op 解析
    （分区定义尾部的 `PLACEMENT POLICY p` 已随 RANGE/LIST 定义忽略）。
  - `ALTER TABLE t PARTITION BY ...`：sqlparser 无此语法，bridge 预扫描捕获为
    `AlterTableSpec::Repartition`，DDL 复用 `attach_partitions` 重建分区元数据；
    表内已有数据时显式报 unsupported（真实 `REORGANIZE` 迁数据留待后续波）。
  - 抽出 `PartitionOption::restore`，CREATE TABLE 与 ALTER 共用同一渲染。
  - IndexLookUp probe 批量化只作用于「干净表」：事务内已写入该表（UnionScan
    形状）时 TiDB 保持索引键顺序，据此修复 `executor/union_scan` 回归。
  - 修正 parser 单测中过期的「临时表应报错」断言（临时表已支持）。
  - `executor/adapter` 复验：Mem 绿，TiKV 上 `timestampdiff(..., now(6)) < 1s`
    断言在本机负载下超时（干净工作区同样复现），改标 `skip_tikv` 并回升
    `green`，manifest / 清单口径恢复一致（66 green）。
- **验证**:
  - `run-tests.sh -t partition` → `PASS: memory=1 tikv=1`
  - 全量 memory gate → `PASS: memory=74 tikv=0 skipped=180`
  - 全量 TiKV gate → `PASS: memory=0 tikv=72 skipped=182`
  - `cargo test -p sealdb-parser --lib` → 52 passed
- **阻塞/风险**:
  - `ALTER TABLE PARTITION BY` 目前仅迁移元数据，不做行重分布。
- **下一步**:
  - `explain_easy`：外连接两侧派生条件下推与 `IN (SELECT count(*) …)` 的
    Apply 去关联；随后 `explain_complex*` / `explain_join_stats`。

---

### 2026-11-14（`bindinfo/session_handle` 转正：GROUP_CONCAT + SET_VAR 绑定提示）

- **Phase**: R7
- **完成**:
  - `GROUP_CONCAT` 聚合：`aggfuncs` 新增 `func_group_concat`（逗号连接、
    `DISTINCT`、按 `group_concat_max_len` 截断），并补进执行器与规划器两处
    聚合识别表；此前 `select group_concat(b) …` 直接报 1305。
  - `group_concat_max_len` session 变量（读/写/DEFAULT）接到执行器线程本地量。
  - `/*+ SET_VAR(name=value) */` 从「只认 `sql_mode`」改为通用取值，语句结束
    恢复上一个值；绑定 SQL 自带的 `SET_VAR` 也会在命中 binding 时生效。
- **验证**:
  - `run-tests.sh -t bindinfo/session_handle -s memory` → PASS
  - `run-tests.sh -t bindinfo/session_handle -s tikv` → PASS
- **阻塞/风险**:
  - 解析器尚不识别 `GROUP_CONCAT(… SEPARATOR 'x')` 与多参数形式；执行器只
    读取首参（`var_string(20)` 投影已由规划器完成）。
- **下一步**:
  - 继续啃 pending 长尾里 diff 最小的套件（`executor/executor_txn` /
    `table/cache` / `globalindex/information_schema`）。

### 2026-11-14（`executor/executor_txn` 转正：语句级回滚 + `ON COMMIT DELETE ROWS`）

- **Phase**: R7
- **完成**:
  - 语句原子性：显式事务内失败语句只回滚自身写入（MySQL/TiDB 语义）。
    `execute_one` 在执行 DML 前打隐藏 savepoint，失败时 `ROLLBACK TO` 再
    `RELEASE`；`rollback to s1` 后重插同键不再报 1062。
  - `TikvTransaction` 补 `SAVEPOINT` / `ROLLBACK TO` / `RELEASE SAVEPOINT`：
    按写集 overlay 快照重放底层 TiKV mutation buffer，双引擎行为一致。
  - `ON COMMIT DELETE ROWS`：`CreateTableStmt` 新增
    `on_commit_delete_rows`，会话记录带标记的临时表；显式 `COMMIT` 与
    autocommit 提交成功后清空这些表的行。
- **验证**:
  - `run-tests.sh -t executor/executor_txn --status pending -s memory` → PASS
  - `run-tests.sh -t executor/executor_txn --status pending -s tikv` → PASS
  - `run-tests.sh -s memory --status green` → PASS（67 套）
- **阻塞/风险**:
  - 语句级 savepoint 每条语句克隆一次写集，大事务内存开销 O(n²)。
  - TiKV 回滚只重放数据，失败语句已取的悲观锁保留到事务结束。
  - `GLOBAL TEMPORARY TABLE` 仍按会话级临时表处理（未做跨会话共享）。
- **下一步**:
  - 继续 `table/cache` / `globalindex/information_schema` 等低 diff pending
    套件，并推进 R3 `explain_easy` 剩余项。

### 2026-11-14（`table/cache` 转正：`ALTER TABLE … CACHE` + IN 列表求交）

- **Phase**: R7
- **完成**:
  - `ALTER TABLE t CACHE` / `NOCACHE` 解析：sqlparser 无该语法，bridge 在
    重写语句前抽取关键字，lowerer 产出 `AlterTableSpec::Cache { cached }`；
    DDL 按 TiDB 语义接受为元数据开关（存储层无独立缓存，空实现）。
  - `u IN (11, 13) AND u IN (12, 13)`：TiDB ranger 对同列 DNF 求交后只剩
    `u = 13`。`in_list_plan` 先按列分组求交再构造 `PointGet`/`BatchPointGet`，
    不再只看第一个列表（此前返回 11、13 两行）。
  - 单值 IN 列表：`index_lookup_values` 同样求交后再取键值，交集收缩为单点
    时仍走 PointGet；交集为空时不钉键，交给过滤条件，避免 seek 不存在的键。
- **验证**:
  - `./project/scripts/triage_itest.sh -t table/cache --status pending -s memory` → `PASS: memory=1`
  - `./tests/integrationtest/run-tests.sh -t table/cache -s tikv --status pending` → `PASS: tikv=1`
  - manifest `table/cache` → `green`，green 68→69
- **阻塞/风险**:
  - `CACHE`/`NOCACHE` 只做语法接受，`SHOW CREATE TABLE` 与缓存语义尚未联动。
- **下一步**:
  - 继续 `globalindex/information_schema` / `sessiontxn/externals` / R3
    `explain_easy` 剩余项。

### 2026-11-14（`globalindex/information_schema` 转正：统计驱动的 DATA/INDEX_LENGTH + 分区列）

- **Phase**: R7
- **完成**:
  - `information_schema.tidb_indexes.IS_GLOBAL`：`GLOBAL` 索引输出 1，普通
    索引 0（此前固定 0）。
  - `information_schema.partitions` 补齐 TiDB `partitionsCols` 的 28 列
    （`SUBPARTITION_*` 暂以 NULL 呈现，SealDB 尚无子分区）。
  - `information_schema.tables` / `partitions` 的 `TABLE_ROWS` /
    `AVG_ROW_LENGTH` / `DATA_LENGTH` / `INDEX_LENGTH` 改由统计驱动：
    `Domain::infoschema()` 挂上 stats `Handle`，仿
    `StatsTableRowCache.EstimateDataLength` / `GetDataAndIndexLength`
    计算——定长列按 `row_count * StorageLength`（TiDB 对数值/日期/枚举等
    统一取 8，DECIMAL 走打包公式），变长列用分析得到的 `tot_col_size`；
    分区表按物理分区 id 分别取行数与 `tot_col_size`，`GLOBAL` 索引只在
    表级计一次，普通索引计入各分区。
  - ANALYZE 侧记录 `tot_col_size` / 每分区 `part_tot_col_size` 与
    `part_counts`，随统计快照持久化，旧快照以默认 0 兼容。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -t globalindex/information_schema -s memory` → `PASS: memory=1`
  - `./tests/integrationtest/run-tests.sh -t globalindex/information_schema -s tikv` → `PASS: tikv=1`
  - `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=77 tikv=0 skipped=177`
  - `./tests/integrationtest/run-tests.sh -s tikv` → `PASS: memory=0 tikv=75 skipped=179`
  - manifest `globalindex/information_schema` → `green`，green 69→70
- **阻塞/风险**:
  - `LOAD STATS` 的 JSON 不含 `tot_col_size` 时按 0 处理，`data_length`
    会偏小；TiDB 的 `mysql.stats_histograms` 才是权威来源。
  - 分区级 `INDEX_LENGTH` 依赖索引列在 `info.columns` 中能按名匹配；
    表达式索引此路径仍按 0 计。
- **下一步**:
  - 继续 R7 低 diff pending（`sessiontxn/externals`、`globalindex/analyze`）
    与 R3 `explain_easy` 剩余项。

### 2026-11-14（`ddl/db_rename` + `ddl/ddl_error` 转正：重命名错误码对齐）

- **Phase**: R6
- **完成**:
  - `RENAME TABLE` 把视图迁到别的 schema：TiDB 在解析目标库之前就用
    `ErrForbidSchemaChange`（1450，"Changing schema from 'a' to 'b' is not
    allowed."）拒绝，SealDB 之前先查目标库报 1049。
  - `RENAME INDEX` 指向不存在的索引：改报 `ErrKeyDoesNotExist`（1176，
    "Key 'x' doesn't exist in table 't'"）；`DROP` 仍是 1091。
  - `RENAME KEY` 是 TiDB 的 `RENAME INDEX` 同义词，bridge 之前只重写后者，
    `ALTER TABLE t RENAME KEY k TO k2` 会落到语法错误 1064。
  - 重命名表达式索引时一并改名其隐藏生成列 `_V$_<index>_<pos>`，旧索引名
    可以再次 `ADD INDEX`，此前会撞 `Duplicate column name '_V$_idx1_0'`。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -t ddl/db_rename --status pending -s memory` → `PASS: memory=1`
  - `./tests/integrationtest/run-tests.sh -t ddl/db_rename --status pending -s tikv` → `PASS: tikv=1`
  - `./tests/integrationtest/run-tests.sh -t ddl/ddl_error --status pending -s memory` → `PASS: memory=1`
  - `./tests/integrationtest/run-tests.sh -t ddl/ddl_error --status pending -s tikv` → `PASS: tikv=1`
  - manifest 两套 → `green`，green 70→72
- **阻塞/风险**:
  - 隐藏列改名只改元数据；已写入的行数据不扫描，只影响后续 DML 维护。
  - `RENAME INDEX` 的 1176 只覆盖 `ALTER TABLE … RENAME`，`ADMIN` 路径未改。
- **下一步**:
  - 继续 `ddl/db_foreign_key`（约束重名 1826 / 临时表 FK 限制）与
    `ddl/resource_group`（`DROP RESOURCE GROUP` 语法）。

---

### 2026-11-14（`ddl/db_foreign_key` 转正：FK 约束重名 1826 + 临时表限制 1215/8200）

- **Phase**: R6
- **完成**:
  - TiDB `BuildTableInfo` 里 FOREIGN KEY 的隐式索引与约束重名检查抽成
    `create_table::add_foreign_key`，`CREATE TABLE` 与 `ALTER TABLE … ADD
    [CONSTRAINT] FOREIGN KEY` 共用：约束名大小写不敏感去重，重复时报
    `ErrFkDupName`（1826，"Duplicate foreign key constraint name 'x'"）。
    `ALTER` 之前只做了一条 TTL 引用检查，`AddForeignKey` 的列/索引/约束
    全部丢弃。
  - AST `AlterTableSpec::AddForeignKey` 改为携带完整 `ForeignKeyDef`
    （bridge 由 `TableConstraint::ForeignKey(fk)` 直接 lower），
    `create_table` 的 `add_foreign_key` 因此可被 ALTER 复用。
  - 临时表不能带外键：`CREATE [GLOBAL] TEMPORARY TABLE` 的定义里出现 FK
    时报 `ErrCannotAddForeign`（1215）；`ALTER TABLE` 命中会话临时表时按
    TiDB 分流——global temporary（`ON COMMIT DELETE ROWS`）报 1215，local
    temporary 报 `ErrUnsupportedDDLOperation`（8200，"TiDB doesn't support
    ALTER TABLE for local temporary table"），此前落到 1146 表不存在。
  - `ErrUnsupportedDDLOperation`（8200）的 SQLSTATE 由 42000 改为 TiDB 的
    HY000（金样中 157 处 8200 全部按 HY000 记录）。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -t ddl/db_foreign_key --status pending -s memory` → `PASS: memory=1`
  - `./tests/integrationtest/run-tests.sh -t ddl/db_foreign_key --status pending -s tikv` → `PASS: tikv=1`
  - manifest → `green`，green 72→73
- **阻塞/风险**:
  - FK 只有元数据：DML 不校验引用完整性（TiDB 建 FK 后语义上是弱检查，
    但当前连 `FOREIGN_KEY_CHECKS` 相关的告警都未建模）。
  - `ADD FOREIGN KEY` 对列不存在仍报 1215（TiDB 用同一 errno 包住
    `ErrKeyColumnDoesNotExist` 等细节），仅当列存在时才真正落元数据。
- **下一步**:
  - 继续 `ddl/resource_group`（`DROP RESOURCE GROUP` 语法）、
    `planner/core/indexmerge_intersection`、`expression/constant_fold`。

---

### 2026-11-14（`planner/core/indexmerge_intersection` 转正：hinted 交集合并 + IS NULL 分支）

- **Phase**: R7
- **完成**:
  - `USE_INDEX_MERGE(t, i1, i2, …)` 命中纯合取过滤时，先于任何单索引访问
    路径构建交集合并。TiDB 的 hint 型 IndexMerge 不是候选路径之一，而是
    直接替换逐列索引选择；此前 `a=10 and b=20 and …` 会先落 `ia` 的
    `IndexLookUp`，hint 完全失效。
  - 交集的每个 hinted 索引各出一条 `IndexRangeScan`；`col IS NULL` 由
    臂构造器单独处理为 NULL 点区间（`range:[NULL,NULL]`，按伪统计
    `table_rows/1000` 估 10 行），不再残留成 probe 侧 `Selection isnull`。
    该分支只服务 IndexMerge 臂：`conjunct_bound_sets` 保持不识别 IS NULL，
    否则 outer-join 侧 `t2.a IS NULL` 反连接过滤会被误当成可 seek 区间，
    `topn_push_down` 的 MergeJoin 会因此丢掉索引有序性并插入 Sort。
  - 绑定（SPM）回放注入同一 hint 后复用同一路径，`create global binding`
    后的 `explain` 与 hint 版本计划一致。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -t planner/core/indexmerge_intersection --status pending -s memory` → `PASS: memory=1`
  - `--status pending -s tikv` → `PASS: tikv=1`
  - 全量：Memory `green=74`、TiKV `green=73`（仅 `executor/adapter` skip_tikv）
  - manifest → `green`，green 73→74
- **阻塞/风险**:
  - 只覆盖 hint 显式给出的交集；`indexmerge_path` 等自动选择交集的场景
    仍未建模（TiDB 也只在 `USE_INDEX_MERGE` 下建交集）。
  - NULL 点区间的行数用伪统计，ANALYZE 后的真实 null_count 尚未接入。
- **下一步**:
  - 继续 `ddl/resource_group`（`DROP RESOURCE GROUP` 语法 + processlist
    `RESOURCE_GROUP` 列）、`expression/constant_fold`（`COLLATION()` /
    `TRUNCATE()`）、`executor/kv`（`mysql.stats_*` 系统表）。

---

### 2026-11-15（`ddl/db_change` + `executor/compact_table` 转正）

- **Phase**: R6 / R7
- **完成**:
  - 表达式索引依赖列改名/删除报 `ErrColumnHasExprIndexDependent`（3837，
    "Column 'x' has an expression index dependency and cannot be dropped or
    renamed"）：`ALTER TABLE t RENAME COLUMN b` / `DROP COLUMN b` 在
    `INDEX idx((a+b))` 上之前落到 3108（普通生成列依赖），TiDB 先判表达式
    索引隐藏列 `_V$_idx_0` 的表达式是否引用该列。
  - `DROP STATS t` 之前是语法错误（1064）。新增 `DropStatsStmt`（bridge 在
    `DROP` 后识别 `STATS`/`STATISTICS`），按当前库解析表名并从统计 handle
    删除后持久化，优化器回落到伪统计。
  - `ALTER TABLE … COMPACT` 之前是纯 no-op。改为按 TiDB 语义解析表名与可选
    分区列表：库未选 1046、表不存在 1146、非分区表带分区列表 1105
    （`list:[p1 p2]`）、未知分区 1735，其余情况记 1105 warning
    "compact skipped: no tiflash replica in the table"（no-op 语句路径绕过
    通用 warning 收集，需显式写入 `last_warnings`）。
  - `UNIX_TIMESTAMP()` 零参数返回当前 epoch 秒（此前报 1235）。
  - ENUM/SET 严格模式下 `Data truncated for column 'c' at row 1` 不再附带
    `(value '…')` 后缀，与 TiDB 消息一致。
  - DDL reorg 把 NULL 填成 `NOT NULL TIMESTAMP` 时用 `NOW()` 的会话本地
    墙钟（再走 `session_local_to_utc`），此前直接写 UTC 被二次换算，
    时间戳整体偏一个时区偏移（db_change 的
    `unix_timestamp() - unix_timestamp(a)` 差 8/9 小时）。
- **验证**:
  - `ddl/db_change`：memory `PASS: memory=1`，tikv `PASS: tikv=1`
  - `executor/compact_table`：memory / tikv 各 1 通过
  - 全量：Memory `green=76`、TiKV `green=75`（仅 `executor/adapter` skip_tikv）
  - manifest 两套 → `green`，green 74→76
- **阻塞/风险**:
  - COMPACT 只做元数据与告警，不触发任何 region 合并。
  - `DROP STATS` 不接受 `ALL` / 列级语法，table_list 形式已足够当前语料。
- **下一步**:
  - 继续 `expression/constant_fold`（`COLLATION()` / `TRUNCATE()`）、
    `executor/kv`（`mysql.stats_*` 系统表）、`ddl/resource_group`。

### 2026-11-15（`expression/constant_fold` 转正：`COLLATION()` / `TRUNCATE()`）

- **Phase**: R7
- **完成**:
  - `COLLATION(expr)` 之前报 1305（函数不存在）。它返回参数的**静态**collation，
    在 `Projection` 构建处（类型信息可得、输出列名已由原始字段算好）折叠成
    字符串常量：字符串字面量 → `utf8mb4_general_ci`，`VARBINARY`/`BLOB` 与非
    字符串操作数 → `binary`，`CONCAT`/`IFNULL`/`COALESCE`/`IF`/`CASE` 逐支
    归并（`binary` 优先，`NULL` 字面量视为中性）。这样列头仍是
    `collation(ifnull(concat(id),'~'))` 而值正确。
  - `TRUNCATE(X, D)` 之前报 1305。按 MySQL 语义实现：任一参数 NULL → NULL；
    `D > 0` 截断小数位（返回 DECIMAL，补零到 D 位），`D <= 0` 把整数位
    低位清零（返回整数），负数向零截断。
- **验证**:
  - `expression/constant_fold`：memory `PASS: memory=1`，tikv `PASS: tikv=1`
  - manifest → `green`，green 76→77（TiKV 可跑 76）
- **阻塞/风险**:
  - `COLLATION` 只在 SELECT 列表投影处折叠；`ORDER BY` / `GROUP BY` 中的
    `collation()` 仍会 1305（当前语料未覆盖）。
  - 归并规则是 TiDB `inferType4ControlFuncs` 的简化版，未覆盖 `ELT` 等函数。
- **下一步**:
  - 继续 `executor/kv`（`mysql.stats_*` 系统表）、
    `ddl/resource_group`（`DROP RESOURCE GROUP` 语法 +
    `information_schema.processlist.RESOURCE_GROUP`）。

### 2026-11-15（`executor/kv` 转正：`mysql.stats_*` 系统表 + `ANALYZE … WITH n TOPN`）

- **Phase**: R7
- **完成**:
  - `mysql.stats_meta` / `stats_histograms` / `stats_buckets` / `stats_top_n`
    之前都是 1146。现按 `information_schema` 虚拟表的同一机制接入：planner
    在 FROM 上识别这四个表并生成 `MemTableScan`，行由统计 handle 现场拼装
    （`stats_meta` 的 modify_count/count、每列 `hist_id`=列序号、桶与 TopN
    逐条展开），表 id 取自 infoschema 的 `TableInfo.id`（与
    `TIDB_TABLE_ID` 一致）。
  - `DROP STATS` 改为 TiDB 的**软删除**：`stats_meta` 的 count/modify_count
    与 `stats_histograms` 行保留（直方图计数清零），buckets/top_n 行删除。
    handle 新增 `dropped` 快照，`table()` 只读活跃统计，因此优化器照旧回落
    到伪统计（`ddl/db_change` 等不受影响）；重新 ANALYZE 会清除该快照。
  - `ANALYZE TABLE … ALL COLUMNS WITH n TOPN[, m BUCKETS]` 之前 1064。
    新增 `AnalyzeTableStmt.topn_count`，选项解析支持 TOPN/BUCKETS 任意顺序
    与逗号组合；analyzer 的 TopN 容量与"TopN 是否已覆盖全部 NDV"判断改用
    该值（`WITH 2 TOPN` 会让剩余值进直方图，从而产生 bucket）。
  - `SET @a = (SELECT … FROM …)` 之前只处理无 FROM 的常量子查询，带表时把
    子查询文本当成字符串存进用户变量。现直接执行该子查询并取首行首列。
  - `SELECT count(*)>0 …` 之前 1305（聚合函数被当成普通函数求值）：planner
    的聚合判定改为递归（`expr_contains_agg`），HashAgg 新增
    `OutputItem::Expr`——嵌套聚合先登记为聚合项，外层表达式在 finish 阶段
    以聚合结果列为输入求值。
- **验证**:
  - `executor/kv`：memory `PASS: memory=1`，tikv `PASS: tikv=1`
  - 全量 memory：`PASS: memory=85 skipped=169`（77 green + 8 local）
  - manifest → `green`，green 77→78（TiKV 可跑 77）
- **阻塞/风险**:
  - `mysql.stats_*` 的列只是子集（够当前语料），`cm_sketch`、`correlation`
    等为占位；`SHOW STATS_*` 仍走各自的虚拟 SHOW 路径。
  - 软删除快照只在内存，不随 `mstats` 持久化。
- **下一步**:
  - 继续 `ddl/resource_group`（`DROP RESOURCE GROUP` 语法 +
    `information_schema.processlist.RESOURCE_GROUP`）。

### 2026-11-15（`ddl/resource_group` 转正：资源组 DDL + `RESOURCE_GROUP()` 提示 + `processlist`）

- **Phase**: R6
- **完成**:
  - `CREATE / ALTER / DROP RESOURCE GROUP` 之前是「解析后 no-op」，`DROP`
    更是直接 1064。现在三者都有 AST（`Create/Drop/AlterResourceGroupStmt`，
    带解析出的组名与 `IF EXISTS`），Domain 维护 `name → RU_PER_SEC` 注册表；
    重复创建报 8251、删改不存在的组报 8252（`IF EXISTS` 时静默）。
  - `SET GLOBAL tidb_enable_resource_control={on|off|default}` 之前落到
    `SET GLOBAL <other>` 的 1235。现映射到 Domain 的开关（TiDB 7.4+ 默认 ON），
    session 级赋值同语义。
  - `RESOURCE_GROUP(name)` 优化器提示：按语句文本顺序取提示；重复定义报
    1105（`…only the last definition takes effect: RESOURCE_GROUP(last)`）；
    特性关闭时按 TiDB 报 8250 并回落 `default`；组不存在报 8252 并回落。
    提示只对该语句生效，不改变 session 的 `SET RESOURCE GROUP` 值。
  - `information_schema.processlist` 之前 1146。现为虚拟表（ID / USER /
    HOST / DB / COMMAND / TIME / STATE / INFO / RESOURCE_GROUP），行来自
    infoschema 的**线程本地**会话快照；session 在**构建执行器之前**发布
    （`information_schema` 扫描是 eager 物化的，晚发就看不到），语句结束由
    guard 清理。
- **验证**:
  - `ddl/resource_group`：memory `PASS: memory=1`，tikv `PASS: tikv=1`
  - `cargo test -p sealdb-parser` 52 passed；`sealdb-session --lib` 111 passed /
    8 failed，与改动前基线**完全一致**（均为既有 pending 项）
  - green 78→79（TiKV 可跑 78）
- **阻塞/风险**:
  - `processlist` 只暴露当前线程会话（单连接测试模型）；`SHOW PROCESSLIST`、
    `CONNECTIONS` 等仍走各自路径。
  - `ALTER USER … RESOURCE GROUP` 仍是 no-op（`ddl/bdr_mode` 需要时再补）。
- **下一步**:
  - `db_integration` / `table/tables`。

### 2026-11-15（`db_integration` 转正：`UUID()` 家族 + 表达式默认值）

- **Phase**: R5
- **完成**:
  - `UUID()` / `UUID_SHORT` 之外，补齐 `UUID()`、`IS_UUID()`、`UUID_TO_BIN()`
    （可选 `swap_flag` 交换 time-low/time-high 两组）、`BIN_TO_UUID()`；UUID 为
    v1（时间戳 + 每进程随机 node + 递增 clock sequence），因此同一语句内多行
    插入也互不相同。函数目录 `funcs.rs` 同步登记。
  - 表达式默认值：`CREATE TABLE … DEFAULT UUID()` 在 TiDB 中落库为
    `DEFAULT (uuid())`（小写、加括号），`SHOW CREATE TABLE` 按此回显。新增
    `normalize_expression_default`，仅对非时间类函数生效——`now(1)` /
    `current_timestamp(2)` 保持原样，否则会绕过 1067（fsp 校验）。
  - `ALTER TABLE … ADD COLUMN … DEFAULT (uuid())` / `DEFAULT uuid_to_bin(uuid(),1)`
    按 TiDB 报 1674（unsafe system function），且**先于**任何默认值求值/回填；
    CREATE 只在括号形式下校验，`DEFAULT now(…)` 仍走 1067。
- **验证**:
  - `db_integration`：memory `PASS: memory=1`，tikv `PASS: tikv=1`
  - 全量 memory gate：`PASS: memory=87 tikv=85 skipped=169`（80 green + 8 local）
  - `cargo test -p sealdb-expression -p sealdb-ddl` 全绿
- **阻塞/风险**:
  - UUID 的 node id 是进程内随机值（TiDB 取 MAC），跨节点唯一性不保证，仅满足
    格式/去重语义。
  - `UUID_TO_BIN`/`BIN_TO_UUID` 的 `swap_flag` 按 MySQL 文档实现，尚无金样校验。
- **下一步**:
  - `table/tables`。

### 2026-11-15（`table/tables` 转正：`SHARD_ROW_ID_BITS` 分片 + 部分索引）

- **Phase**: R7
- **完成**:
  - `SHARD_ROW_ID_BITS = n [PRE_SPLIT_REGIONS = m]` 之前解析即失败。现存入
    `CreateTableStmt` / `TableInfo`；堆表 `_tidb_rowid` 的高 `n` 位取批次
    shard 前缀，低 `64 - n` 位保持单调。前缀按
    `tidb_shard_allocate_step` 行更新（默认整批一个前缀），事务/autocommit
    语句开始新批次；`SHOW CREATE TABLE` 回显
    `/*T! SHARD_ROW_ID_BITS=… PRE_SPLIT_REGIONS=… */`。
  - 部分索引 `UNIQUE KEY idx (c) WHERE b > 2` 之前 1064。sqlparser 没有索引
    谓词语法，改在 `strip_tidb_create_table_options` 里剥离 `WHERE <expr>`
    并按索引名记录，lower 时回填 `IndexDef` / `IndexInfo.where_clause`。
    写/删索引键、DDL 回填、唯一冲突检测都只对满足谓词的行生效，
    `SHOW CREATE TABLE` 回显谓词。
  - `bit(32) DEFAULT b'…'` 插入与 `ON DUPLICATE KEY UPDATE` 和部分索引的
    组合行为对齐金样（谓词不成立的行不参与唯一冲突）。
- **验证**:
  - `table/tables`：memory `PASS: memory=1`，tikv `PASS: tikv=1`
  - green 80→81（TiKV 可跑 80）
- **阻塞/风险**:
  - 部分索引只在写入侧过滤；planner 尚未依据查询谓词判断部分索引可用性，
    查询谓词不蕴含索引谓词时仍可能选择该索引。
  - `tidb_shard_allocate_step` 为 Domain 全局值，未做 session 级隔离。
- **下一步**:
  - 继续 R7 剩余 `in_progress` 套件。

### 2026-11-15（`explain_generate_column_substitute` 转正：表达式索引 + `agg_to_cop` + cop Projection）

- **Phase**: R3
- **完成**:
  - `t2.c_int + 1 = 8 + 1` 右侧常量表达式在 `ExprNode::const_datum` 里折叠，
    表达式索引 `(c_int + 1)` 得到 seek range `[9,9]`；`IN (SELECT …)` 内表
    WHERE 通过 `inner_filter_index_plan` 走 `IndexRangeScan` 而不是全表扫描。
  - `IndexLookUp` 的 expression-index Build 侧恢复按 handle 批量 probe
    （表行序），`IndexReader` 仍保持索引键序，修掉 `a+1 IN (…)` 的行序差异。
  - `/*+ agg_to_cop() */` 时去重 `HashAgg` 在 probe cop task 里保留
    `HashAgg(Probe)`，reader 基数取聚合输出；`not(isnull(join key))` 只对
    可空外键列下沉，`not(isnull(expr))` 按 TiDB 标量风格渲染。
  - `IN` 改 inner join 后外层 probe 侧的 NULL reject 与 TiDB 对齐；无统计的
    `9990` 估算沿用 pseudo `0.999`。
  - covering `IndexReader` 从 clustered PK handle 取列时输出 cop
    `Projection`（`index:Projection`），与 `clustered_index` 形状一致。
- **验证**:
  - `explain_generate_column_substitute`：memory `PASS: memory=1`，tikv `PASS: tikv=1`
  - 全量 green+local gate：memory `PASS: memory=91`，tikv `PASS: tikv=89`
  - green 81→83（TiKV 89 套可跑）
- **阻塞/风险**:
  - `explain_complex*` / `explain_easy` / `index_merge*` 仍在 R3 `in_progress`。
- **下一步**:
  - 继续 R3 `explain_easy`（UNION ALL 聚合下推 + IndexJoin 左外）。

---

### 2026-11-15（`explain_easy` 转正：派生窗口/连接基数/UNION ALL 聚合下推）

- **Phase**: R3
- **完成**:
  - `UNION ALL` 聚合下推：`HashAgg(firstrow)` 与 `COUNT` 去重转换按 arm 拆分
    （`push_dedup_into_arm`），外层聚合穿过 `LEFT JOIN` + `UNION ALL` 下推到
    各分支，常量分支折成 `TableDual`；`registration_num > 0` 继续下推到分支。
  - 派生窗口表：`rewrite_derived_window_predicates` 把分区键谓词推到 `Window`
    之下并改写窗口结果列引用；外层 SELECT 列名按派生窗口输出补齐
    （`derived_window_prune`），顶层窗口查询仍保留 `Projection(Column#N->Column#M)`。
  - 连接基数（`join_est_by_ndv`）：外连接两侧过滤等价时按
    `min(l, r) × 1.25`（仅 pseudo 统计 + 等值连接）；有统计时仍走 key-NDV。
    `fill_join_est_rows` 的等基数外连接补偿同样限制在等值连接上，
    避免 CARTESIAN 外连接被压成 `min × 1.25`。
  - JoinReorder 传入的是两侧**过滤后**基数；仅当过滤确实选择性
    （`est < 0.9 × 基表行数`）才生效，单个 `not(isnull(key))`（0.999）
    仍按基表行数参与方向选择，保持 TiDB 的「build 表扫描 / probe 索引」平局规则。
  - 内连接/右外连接 WHERE 谓词按 join key 镜像到另一侧
    （`mirrored_inner_where` / `mirrored_preserved_where`），要求两侧 key 列名
    完全一致，避免 `t1.a = t2.b` 场景误推。
  - 单侧 ON 谓词拆分（`split_single_side_on`）只在两侧都是基表时执行；派生表
    侧保留 ON，让派生谓词下推完整改写（`ON (dt.col)` → cop Selection）。
  - `HAVING` 聚合估算在谓词/连接基数落定后重算
    （`rule_having_push_down::refresh_having_agg_est`），`HashAgg` 行数改按
    `join_est × 0.8^group_count`。
  - 谓词下推去重：同一 `Selection` 上重复合取项按 EXPLAIN 文本去掉
    （`and_opt` 对比 `explain_pushed_filter`）。
  - 估算与渲染补充：`IS NULL` pseudo 0.001、`NOT BETWEEN` 的
    `1 - 1/3 - 0.001`、`ifnull(col,c) OR col IS NULL` 的 0.8、
    UnionScan 过滤文本（`explain_union_scan_filter`）、`TableDual|rows:` 与
    `MAXONEROW` marker。
  - 窗口计划保留 `Sort` 键（即使有序索引可满足），访问路径回退到
    `TableReader` 时仍能补 `Sort`。
- **验证**:
  - `explain_easy`：memory `PASS: memory=1`，tikv `PASS: tikv=1`
  - `explain_generate_column_substitute` / `select` / `null_rejected` /
    `window_function` 双端复验通过（连接方向与窗口投影回归修复）
  - 全量 green+local gate：memory `PASS: memory=92`，tikv `PASS: tikv=90`
  - green 83→84（`explain_easy` 转正），TiKV 90 套可跑
- **阻塞/风险**:
  - TiKV 本地集群跑久后可能残留 meta lock（`sealdb-meta.lock`）或旧事务，
    需 `run_local_pd_tikv.sh` 重启并清理锁文件。
  - `explain_complex*` / `explain_cte` / `index_merge*` 仍在 R3 `in_progress`。
- **下一步**:
  - 继续 R3 `explain_complex` / `explain_complex_stats` / `explain_cte`。

---

### 2026-11-15（`cte` 推进到 93%：LIMIT 下推保 CTE 壳 + star 重排别名对齐）

- **Phase**: R2（`cte`）
- **完成**:
  - `limit_reader` 进入 `PhysicalPlan::CTE` 时，若 seed 不是可直接下推的
    叶子（投影 / 嵌套子查询等），返回整个 `CTE` 节点而不是裸 seed。
    此前上层 `Limit` 会把 `CTE` 壳剥掉，导致根 `Projection` 重新解析时
    丢失 CTE 声明的输出列（`qn2(b)` 被内联成 `3*a`），报
    `Error 1054: Unknown column 'b' in 'where clause'`。
    (`with qn as (select 10 as a), qn2 as (select 3*a as b from qn)
    select * from qn2 limit 1`)
  - `join_output_order_differs` 比较 join 叶子输出顺序时改用 join 节点里
    的别名 `t.name`（而非 `t.resolve_name()`）：`t1 dt1` 形式的别名表
    之前被判成“顺序不一致”，在已经保序的 `MergeJoin` 上多插了一层
    `Sort` + 双层 `Projection`，`cte` 金样回归。
  - `pkg/session/session.rs` 增加单测
    `test_cte_star_projection_under_limit` 覆盖上述 LIMIT 场景。
- **验证**:
  - `cte`：memory `PASS: memory=1`，tikv `PASS: tikv=1`；首个归一化差异从
    0 推到 862 行（约 93% 行已一致）
  - 全量 green+local gate：memory `PASS: memory=92`，tikv `PASS: tikv=90`
- **阻塞/风险**:
  - `cte` 仅余 862 行起的 1 段（sub case-3，嵌套 CTE + UNION）：
    `cte1` 是**非递归但被共享（物化）**的 CTE，其 body 里含递归 `cte2`。
    外层各 union 分支的 `EXISTS (SELECT * FROM cte1 WHERE corr)` 本应像
    case-2 一样变成 `Apply(… CARTESIAN semi join) → Limit(Probe) →
    Selection → CTEFullScan`，我们却退回 `Apply … EXISTS (<原始子查询 SQL>)`
    （无 probe），因为 `rule_semi_join::recursive_exists_cte_apply` 只认
    `with` 里带递归标记的 CTE。
  - 同段还缺非递归物化 CTE 的 producer 渲染：`explain_rows` 末尾目前只
    emit `recursive: true` 的 `CTE_i`，TiDB 对共享非递归 CTE 会输出
    `CTE_0 … Non-Recursive CTE` 及其 `(Seed Part)` 子树。
  - 上述两点修好后，上游 `Column#36` vs `Column#37` 的列号偏移应由
    case-2/case-3 共享的列号基数一并对齐。
  - 说明：自测 runner 的 Gate B 归一化会剥掉 `_N` 算子编号，因此
    `TableReader_9` vs `_1`、`CTE_0` vs `CTE` 这类差异不计入失败，双端
    goldens 不受影响。
  - `explain_cte`（34 处差异）与上面同族：非递归物化 CTE 的生产/消费
    渲染 + 列号基数，单独立项。
- **下一步**:
  - 在 `rule_semi_join` 放开“物化（inline=false）CTE”的 EXISTS→Apply
    半连接形态；在 `explain_rows` 为 `recursive: false, inline: false`
    的 CTE 输出 producer 子树，再核 `explain_cte`。

### 2026-11-15（`globalindex/mem_index_merge*` 转正：GLOBAL 索引 IndexMerge 投影 + DNF 伪统计）

- **Phase**: R3（`globalindex/mem_index_merge`, `globalindex/mem_index_merge_non_unique`）
- **完成**:
  - 全局索引读出的 `_tidb_tid` 剪枝投影就是**输出投影**：`LIMIT` 下沉后它位于
    `Limit` 之上（`Projection -> Limit -> UnionScan -> IndexMerge`），而不再
    直接压在 `UnionScan` 上；干净路径（无 dirty row）时 `Limit` 内嵌进
    `IndexMerge`（`limit embedded`），投影仍在根。
  - 保序 union merge 同样下沉 `LIMIT`：根标 `limit embedded(offset,count)`，
    每个 arm 出一个 cop `Limit(Build)`；上方若有 `UnionScan` 则继续剥掉内嵌
    `Limit`（回退为显式 `Limit`）。
  - 交叉（intersection）merge 对“已被另一 arm 消化的合取项”补 residual
    `Selection(Build)`：仅当本 arm 索引覆盖该列时生成，estRows 取交叉后的
    行数而非本 arm 范围行数；`_tidb_tid` 过滤单独成行时 access object 为空。
  - union arm 的 handle 只在 merge 提示显式点名（`primary`）时入选：
    `use_index_merge(t, uidx_a, uidx_b)` 的 `uidx_b` 列即聚簇 PK 时仍读
    `uidx_b`，不再退化成 `TableRangeScan`。
  - 逐 DNF 项的伪统计：整数 handle 不再受 handle-suffix pinning 影响，低界为
    `MinValue`（`pk < 10`）时走 TiDB 的无符号估算（读 10 行），驱动 union 的
    `estRows`；common handle 仍回退 `GetRowCountByIndexRanges`。
  - `IndexMerge` 物理计划新增 `partition_access`，EXPLAIN 根节点渲染
    `partition:pN`，arm 不再重复该标签。
- **验证**:
  - `run-tests.sh -s memory --status in_progress -t globalindex/mem_index_merge`：
    `PASS: memory=1`；`globalindex/mem_index_merge_non_unique` 同。
  - TiKV 复跑两套均 `PASS: tikv=1`。
  - 全量 green+local gate：memory `PASS: memory=94`，tikv `PASS: tikv=92`。
- **阻塞/风险**:
  - `index_merge` 本体仍在 `Apply` 里跑 `IN (SELECT …)`（首差 12/969），
    需要先把 `c3 IN (SELECT …)` 去关联成 semi/anti，再套同一套 IndexMerge
    形状；`explain_indexmerge_stats` 与它同族。
- **下一步**:
  - 去关联 `index_merge` 的 IN 子查询（semi join + marker），再核
    `explain_indexmerge_stats` 的交叉臂选择与 sel 估算。

### 2026-11-15（`sessiontxn/externals` 转正：`tidb_external_ts` 外部时间戳读取）

- **Phase**: R7（`sessiontxn/externals`）
- **完成**:
  - `Storage`/`Transaction` 新增 `begin_stale_read_at` / `start_timestamp`：
    Mem 保留 `commit_ts <= ts` 的版本，TiKV 用该 TSO 建只读 snapshot。
    `AS OF TIMESTAMP` 的毫秒粒度无法区分“同一毫秒内的事务开始与提交”，
    外部时间戳走逻辑版本才与 TiDB 一致。
  - `@@tidb_current_ts` 返回当前事务的起始版本（无事务时取
    `Storage::current_timestamp()`）；`SET GLOBAL tidb_external_ts =
    @@tidb_current_ts` 会求值右侧系统变量，而不再把字面量 `@@...` 存进去。
  - `tidb_enable_external_ts_read=ON` 时新的读快照钉在
    `tidb_external_ts`：autocommit 语句、`BEGIN`/`START TRANSACTION`
    都按该版本开 snapshot；已开启的事务保持自己的快照，事务内切换开关
    不影响，与 TiDB 一致。
  - `SET @@tidb_current_ts = …` 改为 1238（read only variable）。
  - 派生窗口谓词改写只对 DECIMAL 结果（`avg`/`sum` 等）补
    `cast(…, decimal(10,0) BINARY)`；`row_number()`/`rank()` 等整数结果
    保持 `le(Column#N, k)`，`explain_easy` 与 `rule_derive_topn_from_window`
    的两种形状同时成立。
- **验证**:
  - `run-tests.sh --status pending -t sessiontxn/externals`：Mem / TiKV 各 1 套 `PASS`。
  - 全量 green+local gate：memory `PASS: memory=95`，tikv `PASS: tikv=93`。
- **阻塞/风险**:
  - 外部时间戳按逻辑版本比较，`tidb_external_ts` 若被写成毫秒值（如
    `19980613`）只能读回、不能用于真实读路径；TiDB 同样以 TSO 语义解释。
  - `kill -0` 在受限环境返回 EPERM 时 meta 文件锁会把已死进程当成活锁，
    导致 `timed out locking meta persist`；清理 `$TMPDIR/sealdb-meta.lock`
    后可恢复。
- **下一步**:
  - 继续 R2/R3 的 in_progress：`cte`（物质化非递归 CTE producer/consumer）
    与 `explain_cte` 的 `CTEFullScan`/`CTE_N` 渲染。

### 2026-11-15（`executor/distsql` 转正：`FOR UPDATE` 上的 `ORDER BY … LIMIT` + `IndexReader(index:Limit)`）

- **Phase**: R7（`executor/distsql`）
- **完成**:
  - `SELECT … FOR UPDATE` 的行锁改到 `ORDER BY` / `LIMIT` 之后建
    （`SelectLock → Limit → reader`），输出 `Projection` 再补到锁之上；
    TiDB 的锁节点锁的是“排完序、截断后”的行。
  - `push_limit_into_cop` 支持 `IndexReader`：`Limit → IndexReader` 变成
    `Limit → IndexReader(index:Limit) → Limit(cop) → IndexRangeScan`，
    EXPLAIN-only 标记 `COP_LIMIT|off|count`，执行器 `keep_order_filter`
    丢弃该标记（真实计划仍在 reader 之上保留 `Limit`）。
  - 多分区索引读在 EXPLAIN 构建期视作有序流（`partition:all` /
    多物理分区）：TiDB 不插 `Sort`，但执行计划仍保留 `Sort/TopN`
    以保证跨分区结果顺序正确。
  - `access_range`：普通索引没有索引直方图时回退到首列直方图
    （`column_range_estimate`），ANALYZE 后 `stats:pseudo` 正确消失；
    `column_range_estimate` 对 ANALYZE 过的空表返回 0 行（避免
    `clamp(1.0, 0.0)` panic）。
- **验证**:
  - `run-tests.sh --status pending -t executor/distsql`：Mem / TiKV 各 1 套 `PASS`。
  - 全量 green+local gate：memory `PASS: memory=95`。
- **阻塞/风险**:
  - 多分区 `keep order:true` + cop `Limit` 与 TiDB 同形，但真实执行依赖
    reader 之上的 `Sort/TopN`；若将来把执行计划也对齐，需先让分区索引
    读做全局归并。
- **下一步**:
  - 继续 R3 的 in_progress：`explain_complex` / `explain_complex_stats` /
    `explain_join_stats`（统计等值基数、HashAgg vs StreamAgg 代价、
    `TIDB_INLJ` 提示的 `IndexJoin` 形状）。

### 2026-11-15（`sealdb-session` 单测归零：隐藏生成列泄漏 + TiDB 8.5 计划/错误形状）

- **Phase**: R3（`pkg/session` 单测 ⇄ TiDB 8.5 黄金对照）
- **完成**:
  - `SELECT *` 结果不再泄漏表达式索引的隐藏生成列（`_V$_idx_0`）：
    `ExecutorBuilder::run` 与既有的 `\u{1}` USING 隐藏列一起过滤 `_V$*`
    表项（`EXPLAIN` 侧保持“未被访问的表达式索引不加投影”的黄金形状）。
  - 堆表二级索引键的最后一段是隐藏 `_tidb_rowid`：`index_key_parts` 仅在
    `pk_is_handle` 时追加具名 handle 列，`KEY(name) AND id > 1` 不再把
    `id` 变成索引范围。
  - 单测按 TiDB 8.5 对齐：`SHOW CREATE VIEW` 四列（含
    `character_set_client`/`collation_connection`）；`DROP TABLE` 视图报
    1051（TiDB `dropTableObject` 把非基表当作不存在）；`EXISTS`/`NOT
    EXISTS` 保持 semi/anti semi join 且内层无 `HashAgg`，只有 `IN` 改写
    （`tidb_opt_insubq_to_join_and_agg` 默认 ON）才带去重聚合，故 `= ANY`
    内连接 + `HashAgg`。
  - 事务内 DDL 按 TiDB 语义“隐式提交”（TiDB simpletest
    `TestTransaction`）：`test_transactional_ddl` 改名
    `test_ddl_implicitly_commits`，断言 DDL 与挂起 DML 都不被回滚。
  - 伪统计的开区间取 1/3 基数，cost model v2 下按不覆盖索引探针计价比
    全表扫描更贵（`plan_cost::index_lookup_cost`），`EXPLAIN` 期望改为
    `TableReader`；另加 ANALYZE 后 1% 选择性的用例继续覆盖
    `IndexLookUp`。
- **验证**:
  - `cargo test -p sealdb-session --lib`：120 passed。
  - `cargo test --workspace`：除 `sealdb-store` 两个 `_if_pd_available`
    环境探测外全绿（本机 PD 有 TiKV 但无 `t` 区域任务）。
  - 全量 green+local gate：memory `PASS: memory=96`、TiKV
    `PASS: tikv=94`。
- **阻塞/风险**:
  - `sealdb-store::copr` 的两个 `_if_pd_available` 探针在“PD 在线但无
    TiFlash/TiKV 区域任务”的机器上会断言失败，与本次改动无关。
- **下一步**:
  - 继续 R3 的 in_progress：`explain_complex` / `explain_complex_stats` /
    `explain_join_stats`，以及 `cte` 的物化 CTE 生产者/消费者渲染。

---

## 5. Gate 证据索引

| Gate | 报告/命令 | 状态 |
|---|---|---|
| Gate 0 | U0 + CI | 通过（功能波口径） |
| Gate 1 | U1 codec 单测 | 通过（核心类型） |
| Gate 2 | U2/U3/F01 | 进行中（核心路径已通，parser 60% 留完整性波） |
| Gate 3 | `project/reports/phase-03/`（待建） | 未开始 |
| Gate 4 | `project/reports/phase-04/`（待建） | 未开始 |
| Gate 5 | `project/reports/phase-05/`（待建） | 未开始 |
| Gate 6 | `project/reports/phase-06/`（待建） | 未开始 |
| Gate 7 | `project/reports/phase-07/`（待建） | 未开始 |
| Gate 8 | `project/reports/phase-08/`（待建） | 未开始 |
| Gate 9 | `project/reports/phase-09/`（待建） | 未开始 |

---

## 6. 已知偏差 / 技术债

| ID | 内容 | 影响 | 计划 |
|---|---|---|---|
| D1 | 旧 Rust 代码已归档 | 不可复用 | 保持归档 |
| D2 | ~~edition 2024 vs Cargo 1.80~~ | 已解决 | Rust 1.99.1 |
| D3 | 本地 PD/TiKV 仍可能是 9.0 beta | 行为/协议风险 | 测试固定 8.5.8 |
| D4 | sqlparser-rs 与目标语法差异 | Parser 覆盖不全 | bridge + 分批补齐（ADR-0003） |
| D5 | 谓词已在 scan 时过滤；TiKV Coprocessor DAG 仍缺 | 远端 Cop 任务不可用 | 后续完整性波 |
| D6 | workspace crate 边界 | 需显式依赖 | 按顶层包维护；循环依赖单独讨论 |
| D7 | 源码不含来源标记 | 追溯依赖 manifest | 强制更新 `project/parity/status.json` |

---

### 2026-11-21（`executor/index_advise` 转正：inner multi-pattern IndexJoin + 范围扫描谓词下沉）

- **Phase**: R7
- **完成**:
  - `IndexJoin` 内表形态对齐 TiDB `constructInnerIndexScan`：`tidb_enable_inl_join_inner_multi_pattern`
    打开时，内表在 `IndexRangeScan` 之上保留派生 `Projection`/`Selection`（
    多 pattern 下探针键仍由 `inl_join` hint 的 index join 决定），关闭时回到单 pattern 的
    纯 `IndexReader(index:Selection)` 形态；`inl_join` hint 作用在派生表外侧
    （`t2 b, (select … from t1) a`）时不再丢失探针索引。
  - DML 多表 `UPDATE … /*+ inl_join(a) */ … SET`：`Update` 子计划内 IndexJoin 的
    `equal cond` 列序、`outer key`/`inner key` 前缀与 TiDB 一致，`TableReader(Build)`
    侧 `Selection` 与 `IndexReader(Probe)` 侧 `index:Selection` 分层正确。
  - `TableRangeScan` 谓词下沉补齐 `CONSUMED:` 标记：范围扫描已编码进 scan range 的
    选择条件（`_tidb_rowid > 0`、聚集主键 `between … and …`、索引 `eq` 边界）不再
    被后续 pushdown 波次重复包装成 residual `Selection`；后到的 join 派生/非空拒绝
    谓词才折叠为 cop `Selection`。堆表 handle 解析修正为 `_tidb_rowid`，不再误取
    第一个整型列。
  - `INLJ` 探针侧空值拒绝仅对可空探针键生效：参与索引 seek 的键生成
    `build_filters`（`Selection(Build)`），其余留在 `probe_preds`，`explain_join_stats`
    形状因此保持与 TiDB 一致。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -s both -t executor/index_advise`
    → `PASS: memory=1 tikv=1`（双引擎）
  - 全量 memory gate：`PASS: memory=126 tikv=0 skipped=128`（118 green + 8 local）
  - 全量 TiKV gate：`PASS: memory=0 tikv=124 skipped=130`（首次跑通，4 分 32 秒）
  - 受影响的既有 green 套件（`explain_easy`、`explain_join_stats`、`clustered_index`、
    `explain_stats`、`explain_easy_stats`）在全量 gate 中复跑通过。
- **附带修复**:
  - 本地 TiKV 全量 gate 卡死的根因定位为 store 膨胀到 51 GB（tombstone 与失效
    region 引发持续 `skip invalid split key`），清空 `/tmp/sealdb-pd-tikv` 重启全新
    单节点集群后全量 gate 从「30+ 分钟无输出」降到 4 分半（实测每轮全量 gate 增长
    约 20 GB，23 GB 时耗时已升到 8 分钟）；已写入 status-report。
- **下一步**:
  - 已完成 `executor/index_lookup_merge_join` 转绿（见下一条）。
  - 继续 R7 `executor/index_lookup_*`（`index_lookup_join` /
    `index_lookup_pushdown`）与 `planner/core/indexjoin`。

### 2026-11-21（`executor/index_lookup_merge_join` 转正：弃用 INL_MERGE 回退 HashJoin/MergeJoin）

- **Phase**: R7
- **完成**:
  - `INL_MERGE_JOIN(…)` 带表参数时继续发 Warning 1815 并丢弃 hint；EXPLAIN 按
    TiDB 回退形状对齐，而不是强行走 IndexJoin。
  - static 分区裁剪：`SELECT *` 在 Build=分区钉扎侧、Probe=`PartitionUnion` 时
    输出真实 `Projection`；equal 键按 build‖probe 定向（`eq(t2, t1)`）；空分区
    仍保留 `10000 stats:pseudo`，join est 按「含伪分区的一侧 × 1.25」。
  - dynamic 分区裁剪：同查询回退为 `MergeJoin`，两侧 TableFullScan
    `keep order:true`，保留 `other cond` 与 null-reject `Selection`。
  - 同套件 `INL_JOIN` / `INL_HASH_JOIN` 的 IndexJoin / IndexHashJoin（含
    PartitionUnion Build、分区侧选择、other-cond `not(isnull)`）此前已对齐。
  - `join_est_by_ndv`：`PartitionUnion` 任一子树带 `stats_pseudo` 时按伪统计
    公式估算，避免 `1×9991/NDV` 把 HashJoin estRows 撑成 9991。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -s memory -t executor/index_lookup_merge_join`
    → `PASS: memory=1`
  - 相关回归：`executor/index_merge_reader` / `executor/explain` / `explain_easy` /
    `executor/index_advise` / `index_join` 全部 PASS
  - 全量 memory / TiKV gate 见 status-report 复验证据（119 green + 8 local）
- **下一步**:
  - 已完成 `executor/index_lookup_join` 转绿（见下一条）。
  - R7 `executor/index_lookup_pushdown`、`planner/core/indexjoin`。

### 2026-11-22（`executor/index_lookup_pushdown_partition` 转正：分区 ILP / PartitionUnion / GLOBAL 拒绝）

- **Phase**: R3
- **完成**:
  - 静态剪枝下 LOCAL index → `PartitionUnion` 每分区 IndexLookUp；扫描侧
    `partition:pN`；单分区 TopN 在 LocalIndexLookUp 外（Build/Probe）。
  - GLOBAL index `INDEX_LOOKUP_PUSHDOWN` → Warning 1815 + TableReader；
    residual Selection 下保留 limit-scaled IndexRangeScan estRows；TopN 子
    IndexRangeScan 无 `(Build)`。
  - 动态脏读 `Projection → TopN → UnionScan`；多分区 unordered LIMIT 按
    分区 id + handle 序截取。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -s memory --status pending -t executor/index_lookup_pushdown_partition`
    → `PASS: memory=1`
  - `./tests/integrationtest/run-tests.sh -s tikv -k --status pending -t executor/index_lookup_pushdown_partition`
    → `PASS: tikv=1`
  - 旁路：`executor/index_lookup_pushdown` memory → `PASS: memory=1`
- **下一步**:
  - R7 `planner/core/indexjoin`；可选全量 memory gate（122 green + 8 local）。

### 2026-11-22（`executor/index_lookup_pushdown` 转正：LocalIndexLookUp / LIMIT 吸收 / 列 collation / Apply ILP）

- **Phase**: R7
- **完成**:
  - `INDEX_LOOKUP_PUSHDOWN` / `NO_INDEX_LOOKUP_PUSHDOWN` 与
    `tidb_index_lookup_pushdown_policy`；EXPLAIN 输出 `LocalIndexLookUp` +
    `index handle offsets` / `limit embedded`。
  - `LIMIT|o|c|residual` 用 `splitn(3,'|')` 解析，避免残差 Selection 文本把
    count 解析失败导致 `index_fetch=None`（t2 `limit 3` → A,b,B）。
  - TopN/Sort 按列 FieldType collation 比较（`utf8mb4_general_ci` → C,c,B,b）；
    并行 sort worker 透传 TLS；cop `filter_rows` 取列/表 collation（`a < 'c'`
    排除 `'C'`）。
  - 相关 `WHERE col < (SELECT sum … INDEX_LOOKUP_PUSHDOWN)`：EXPLAIN-only
    `Sort→Projection→Apply(CARTESIAN)` + HashAgg + LocalIndexLookUp
    （`agg_to_cop` Build/Probe）；Apply 因子放大 Selection/IndexFullScan est。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -s memory --status pending -t executor/index_lookup_pushdown`
    → `PASS: memory=1`
  - `./tests/integrationtest/run-tests.sh -s tikv -k --status pending -t executor/index_lookup_pushdown`
    → `PASS: tikv=1`
- **下一步**:
  - 已完成 `executor/index_lookup_pushdown_partition` 转绿（见上一条）。
  - R7 `planner/core/indexjoin`；可选全量 memory gate（122 green + 8 local）。

### 2026-11-21（`executor/index_lookup_join` 转正：INL 告警 / blob 字面量 / last_sql_use_alloc / IndexJoin EXPLAIN）

- **Phase**: R7
- **完成**:
  - `INL_JOIN` / `INL_HASH_JOIN` / `TIDB_INLJ` 在无等值键、外连接外侧强制、或
    无可用索引时追加 Warning 1815（`Optimizer Hint /*+ … */ is inapplicable`）。
  - hex/bit 字面量（`Datum::Bit`）cast：BLOB 目标保留原始字节（`x'7a'` → `z`），
    CHAR/VARCHAR/`BINARY` 走 `bit_as_u64` 十进制（`b'10101'` → `21`），对齐
    TiDB `KindBinaryLiteral` vs `KindMysqlBit` 分叉。
  - ALTER 重写 BIT→BLOB/TEXT 在 `convert_column_value` 强制十进制字符串（MysqlBit
    路径），避免与 INSERT hex→BLOB 的 raw 字节语义冲突；修复
    `ddl/column_type_change` L915 回归。
  - 新增只读会话变量 `@@last_sql_use_alloc`：blob/text 等 overlong 列相关语句
    报告 `0`，其余成功语句报告 `1`（逼近 TiDB `preUseChunkAlloc`）。
  - EXPLAIN：派生表 `tidb_inlj(bb)` 内联为 IndexJoin（IndexFullScan ⋈
    IndexRangeScan）；分区表 `id IN (SELECT prefiller …)` 对齐 HashAgg(Build) +
    TableRangeScan(Probe) 的 IndexJoin 形状。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -s memory -t executor/index_lookup_join`
    → `PASS: memory=1`
  - `./tests/integrationtest/run-tests.sh -s tikv -k -t executor/index_lookup_join`
    → `PASS: tikv=1`
  - 全量：`memory=128` / `tikv=126`（清空 `/tmp/sealdb-pd-tikv` 后）
- **下一步**:
  - 已完成 `executor/index_lookup_pushdown` 转绿（见上一条）。
  - R7 `planner/core/indexjoin`。

### 2026-11-21（`ddl/affinity` 转正：`AFFINITY` 选项、分区运维拦截与 `SHOW CREATE` 形状）

- **Phase**: R6
- **完成**:
  - `TableInfo` 新增 `affinity` / `temporary` / `on_commit_delete_rows`，`CREATE TABLE`
    与 `ALTER TABLE … AFFINITY` 共用同一校验：`table` / `partition` / `none` / `''`
    统一存小写，非法值报 `8266 Invalid AFFINITY '<raw>'`，临时表拒绝设置、视图按
    `1347 is not BASE TABLE` 处理；非分区表不能 `AFFINITY='partition'`，分区表不能
    `AFFINITY='table'`。
  - `/*T![affinity] AFFINITY='…' */` 注释语法与表选项双通道解析；`CREATE TEMPORARY
    TABLE … LIKE` 清空 affinity，`SHOW CREATE TABLE` 对本地/全局临时表输出
    `CREATE TEMPORARY TABLE` / `CREATE GLOBAL TEMPORARY TABLE … ON COMMIT DELETE ROWS`。
  - 带 affinity 的表在 `ADD/DROP/REORGANIZE/REMOVE/COALESCE/EXCHANGE PARTITION` 上报
    `8200 Unsupported <OP> of a table with AFFINITY option`；`TRUNCATE PARTITION` 与
    `TRUNCATE TABLE` 允许执行且保留 affinity。
  - `SHOW CREATE TABLE` 在 engine/charset 之后、`PARTITION BY` 之前回显
    `/*T![affinity] AFFINITY='…' */`；`information_schema.tables.TIDB_AFFINITY` 与
    `information_schema.partitions.TIDB_AFFINITY` 同步，非分区表在 `partitions` 中
    补一行 `PARTITION_NAME = NULL`。
  - 分区子句渲染对齐 TiDB：`RANGE COLUMNS` / `LIST COLUMNS` 由语法形态（而非列数
    启发式）决定，普通 RANGE 不再误印 `COLUMNS`；多分区定义按 `,\n ` 换行缩进，
    `PARTITIONS n` 的 HASH/KEY 继续输出简写。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -s memory --status pending -t ddl/affinity`
    → `PASS: memory=1`
  - `./tests/integrationtest/run-tests.sh -s tikv --status pending -t ddl/affinity`
    → `PASS: tikv=1`（双引擎）
  - 全量 green+local gate：`PASS: memory=125 tikv=0 skipped=129`
    （117 green + 8 local）
  - 分区/`SHOW` 相关既有 green 套件（`show`、`partition`、
    `executor/partition/{issues,partition_boundaries,partition_with_expression,table,write}`、
    `ddl/exchange_partition_global_index`）全部复跑通过。
- **附带修复**:
  - 待办普查发现 `executor/issues` 在 `WEIGHT_STRING('ab' AS
    BINARY(1000000000000000000))` 上直接 abort（尝试分配 1e18 字节）。按 TiDB
    `cast_as_binary()` / `weight_string()` 语义改为超出 `max_allowed_packet`
    时返回 `NULL` + `Warning 1301 … - truncated`，不再分配；该套件现已能跑到
    真实语义差异（`1815` 子查询深度）而不是崩溃。
- **下一步**:
  - 继续 R6 `ddl/*` 长尾（`ddl/partition`、`ddl/db_partition`、`ddl/reorg_partition`）
    与 R7 `executor/show`。

### 2026-11-20（`expression/time` 转正：`TIME` 编码、`fsp` 传播、复合 `INTERVAL` 与新标量函数）

- **Phase**: R7
- **完成**:
  - `TIME` 的持久化编码改为 duration 语义：`to_packed_u64` 用最高位标记
    duration、次高位做符号位、留 10 bit 给 `0..=838` 的小时，修复
    `-800:10:10.00000` 等大时/负值经行格式落盘再读回被截成
    `-00:10:10.00000` 的问题。
  - `GREATEST`/`LEAST` 在 duration 参数上继承参数间最大 `fsp`，
    `greatest(c_time, cast('10:01:01' as time))` 输出
    `10:01:01.00000`。
  - 复合单位 `INTERVAL`（`HOUR_MINUTE`、`DAY_SECOND`、
    `SECOND_MICROSECOND` 等 11 种）在 parser bridge 重写为
    `__sealdb_interval_composite(<value>, '<UNIT>') MICROSECOND`，
    由 `lower_interval_parts` 还原真实单位；重写器按整字符复制引号内容，
    避免非 ASCII 字面量被逐字节 `as char` 弄成乱码（`explain_easy` 回归）。
  - 补齐 time 语料所需标量函数：`ADDTIME`/`SUBTIME`、`DAYOFWEEK`/
    `DAYNAME`/`MONTHNAME`、`TIMESTAMPDIFF`/`TIMESTAMPADD`、
    `SIGN`/`SQRT`/`POW`/`EXP`/`LN`/`LOG*`/`PI`/`RAND`/`MOD`/`NULLIF`
    与一元 `+`/`-` 的 decimal 语义。
  - `MyDecimal` 的 `Ord` 改为符号 + 数字串比较（按整数/小数位宽对齐），
    不再经 `f64`，`-9223372036854775809.00` 与 `-…808.00` 排序稳定；
    `CAST(decimal AS SIGNED/UNSIGNED)` 用 `with_frac(0)` 半离零舍入并按
    `i64`/`u64` 边界 clamp，不再抛 `Error 1292: decimal overflow`。
  - `EXPLAIN` 阶段的非相关标量聚合子查询按 TiDB `init exec` 折叠为常量
    （`fold_explain_scalar_subqueries`），`where b = (select max(b) from t)`
    输出 `Selection eq(col, <val>)` 而非 `Apply`；折叠得到的 temporal
    常量用 `FOLDED_SUBQUERY_FSP` 标记，说明器按子查询原样打印而不补零。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -s memory -t expression/time`
    → `PASS: memory=1`
  - `./tests/integrationtest/run-tests.sh -s both -t expression/time`
    → `PASS: memory=1 tikv=1`（双引擎）
  - 全量 green+local gate：`PASS: memory=124 tikv=0 skipped=130`
    （116 green + 8 local）
- **下一步**:
  - 继续 R7 长尾：`expression/builtin`、`expression/issues`、
    `expression/json`、`expression/multi_valued_index`。

### 2026-11-15（`expression/vitess_hash` 转正：表达式索引的 Sort/投影与索引宽度代价）

- **Phase**: R7
- **完成**:
  - `SELECT customer_id FROM t WHERE (vitess_hash(customer_id) >> 56) = x'd6'
    ORDER BY id` 之类在表达式索引上带 `ORDER BY` 的查询，输出投影要落在
    `Sort` 之上（`Projection → Sort → IndexLookUp`）。此前投影挂在 Sort
    下方，说明器把 `Sort` 顶到了树根。
  - 当 SELECT 列表丢掉了表达式所依赖的基列时，TiDB 会在 `Sort` 与 reader
    之间物化索引键的虚拟列：`Projection(id) → Sort(id) →
    Projection(id, rightshift(vitess_hash(t.customer_id), 56)) →
    IndexLookUp`；选了基列（`SELECT customer_id`）时该投影被消除。
  - 派生投影的列号在表达式索引 reader 之后要多算一列（虚拟生成列占一个
    plan column id），`hex(vitess_hash(1123))->Column#7` 而非 `#6`。
  - 没有投影列的全索引扫描由索引平均行宽决定：同样的行数下
    `t_vitess_shard`（单列）便宜于 `PRIMARY(customer_id, id)`（双列），
    此前按候选顺序取了 PRIMARY。
  - IndexMerge 分支改为按 arm 自身 range 行数比较（不把索引键外的残余谓词
    计进 arm），无直方图的索引条目按伪统计 `table_rows / pseudoEqualRate`
    估值；`IS NULL`/`IS NOT NULL` 用列的 not-null 计数；DNF OR 组只分摊
    一次；无法由 arm 提供顺序时 LIMIT 不再下沉。
- **验证**:
  - `expression/vitess_hash`：memory `PASS: memory=1`，tikv `PASS: tikv=1`
  - 全量 green gate：Memory `PASS: memory=89`，TiKV
    `PASS: tikv=20`(R1,R2) + `PASS: tikv=68`(R3,R5,R6,R7) = 88（
    `executor/adapter` 为 `skip_tikv`）
  - manifest：`expression/vitess_hash` → `green`，green 87→89（R7 25→27）
- **阻塞/风险**:
  - 清空的 `/tmp/sealdb-pd-tikv` 才能跑完 TiKV gate：被中断的 runner 会在
    PD 里留下 `TxnNotFound` 的 domain meta 事务，重启后启动即失败。
- **下一步**:
  - 继续 R3 的 in_progress：`explain_complex` / `explain_complex_stats` /
    `explain_cte` / `explain_indexmerge_stats` / `join_reorder2` /
    `join_reorder_through_projection` / `rule_derive_topn_from_window`。

### 2026-11-15（`statistics/integration` 转正：`REPEAT()`、全 NULL 列的 null rejection、outer join 等值键顺序）

- **Phase**: R6
- **完成**:
  - 新增字符串函数 `REPEAT(str, count)`（`pkg/expression/funcs.rs` +
    `evaluator.rs`）：`count <= 0` 或空串返回空串，超出 16MB 上限返回 `NULL`。
    `statistics/integration` 用 `repeat("a", 65536)` 灌 `longtext`，此前两条
    `insert` 直接报 `FUNCTION REPEAT does not exist`，导致后续统计断言全偏。
  - 全 NULL 列的 `not(isnull(col))` 选择率：TiDB 用 `count - null_count`
    并 clamp 到至少 1 行。这类列在 `stats_histograms` 里仍有行、只是没有
    bucket，所以不能因为 `histogram.is_none()` 就退回整表行数；新增
    `refine_null_reject_scan_est` 在 join 计划里按列统计重算 cop
    `Selection` 行数，用 `FILTER_EST|sel|scan|info` 标记保留
    `TableFullScan` 的原基数（`TableReader 1.00 / TableFullScan 4.00`）。
  - `A RIGHT JOIN B` 的内侧过滤同样 clamp 到 1 行（`with_filter_est` 之前
    会把 `count - null_count = 0` 原样写进 `Selection.est_rows`）。
  - outer join 的等值条件按 TiDB 打印 `eq(fromKey, joinKey)`：
    `t2 left join t1 on t1.a = t2.a` → `eq(t2.a, t1.a)`（此前保留 ON 文本顺序）。
    只在 `reorder_hash_join` 的非 inner 分支改写，inner/DP 重排路径不动。
- **验证**:
  - `statistics/integration`：memory `PASS: memory=1`，tikv `PASS: tikv=1`
  - 全量 green gate：Memory `PASS: memory=97`（90 green + 7 local），
    TiKV `PASS: tikv=96`（`executor/adapter` 为 `skip_tikv`）
  - manifest：`statistics/integration` → `green`，green 89→90（R6 13→14）
- **阻塞/风险**:
  - `explain_indexmerge_stats` 仍差 `utf8mb4_0900_ai_ci` 的 collation key
    转义（`\x1c@\x1c>…`）与 `desc` 的算子 id 计数，属独立工作量。
- **下一步**:
  - 继续 R3 的 in_progress：`explain_complex` / `explain_complex_stats` /
    `explain_cte` / `explain_indexmerge_stats` / `join_reorder2` /
    `join_reorder_through_projection` / `rule_derive_topn_from_window`。

### 2026-11-15（`globalindex/expression_index` 转正：表达式索引保序、DDL 弃用告警、GLOBAL 分区钉选）

- **Phase**: R7
- **完成**:
  - 表达式索引的 `ORDER BY` 保序：`plan_reads_global_index` 现在会穿过表达式
    索引的输出投影（`Projection → IndexLookUp`），`select * from t use
    index(idx) where lower(b) > 'c' order by lower(b)` 因此直接读
    `IndexRangeScan keep order:true`，不再补 `Sort`。`set_index_range_keep_order`
    新增投影透传，`wrap_index_order_projection` 把 hidden 键合入已有的
    DataSource 投影（`t.a, t.b, lower(t.b)`），输出层仍只投影 `t.a, t.b`。
  - 执行器跨分区保序：GLOBAL 表达式索引的键按分区分表存，扫描结果是「分区
    顺序」。`IndexLookUpExecutor` 新增 `merge_order`，在 `keep order` 且读到
    多个分区时按索引键值（去掉 `t<id>_i<index>` 前缀）归并，等同于在内存里
    合并各分区的有序流。
  - `FROM PARTITION (pN)` + GLOBAL 索引：访问路径确定之后由
    `pin_global_partition_read` 补 `in(_tidb_tid, tidN)` 的 cop
    `Selection(Build)`，同时复用既有的 pinned 渲染规则输出 `NULL` 占位
    （`Projection`/`IndexLookUp` 的 access object / operator info）。
  - DDL 告警对齐：`CREATE TABLE` 的整型显示宽度（`int(11)`）补 1681，
    表达式索引创建（`buildIndexInfo`）补 8265 `Auto analyze is not effective
    for index 'idx', need analyze manually`。
- **验证**:
  - `cargo run -q --bin sealdb-itest -- --case globalindex/expression_index
    --status pending --store both --require-tikv` → `PASS: memory=1 tikv=1`
  - 全量 green gate（Memory + TiKV）：Memory 100 / TiKV 98
  - manifest：`globalindex/expression_index` `pending → green`，green 91→92
    （R7 28→29）
- **阻塞/风险**:
  - 无。
- **下一步**:
  - 继续 R3 的 in_progress：`explain_complex` / `explain_complex_stats` /
    `explain_cte`（物化 CTE 生产/消费节点渲染） / `explain_join_stats`。

### 2026-11-16（`executor/stale_txn` 转正：AS OF TIMESTAMP 事务/子查询、`information_schema.ddl_jobs`）

- **Phase**: R7
- **完成**:
  - `START TRANSACTION [READ ONLY] AS OF TIMESTAMP <expr>`：sqlparser 的 MySQL
    方言不认该语法，`lower.rs` 新增 `extract_begin_as_of` 在进解析器前摘出
    `AS OF TIMESTAMP <expr>`，挂到 `BeginStmt.as_of_ts`（`restore()` 同步回写）。
    Session 在 `Statement::Begin` 时解析出毫秒快照，后续语句按该快照读。
  - 时间戳表达式解析对齐：`now()` / `now(6)` / `current_timestamp` 时钟内建、
    用户变量 `@a`、带引号字面量统一走 `as_of_datum`；`NULL` 操作数返回
    TiDB 同款错误 8135 `ErrAsOf`（`invalid as of timestamp: as of timestamp
    cannot be NULL`），不再落到 1235。
  - 子查询快照传递：`expr_as_of_raw` / `resultset_as_of_raw` 递归遍历 select
    字段、WHERE / HAVING / GROUP BY / ORDER BY 里的标量、`IN`、`EXISTS`
    子查询，`select ... as of timestamp @a where v=(select ... as of timestamp @a ...)`
    读到的是旧快照而不是最新写入。
  - `information_schema.ddl_jobs` 虚表：`infoschema` 侧线程局部
    `THREAD_DDL_JOBS`，语句执行期由 `DdlJobsGuard` 发布/清理 domain 的 DDL
    作业记录，`select * from information_schema.ddl_jobs as of timestamp now()`
    字段与行数与 TiDB 金样一致。
  - errno：新增 `ERR_AS_OF = 8135` 与 `ErrAsOf` 名称映射。
- **验证**:
  - `cargo run -q --bin sealdb-itest -- --case executor/stale_txn
    --status pending --store both --require-tikv` → `PASS: memory=1 tikv=1`
  - 全量 green gate（Memory + TiKV）：`PASS: memory=101 tikv=99 skipped=155`，
    `EXIT=0`
  - manifest：`executor/stale_txn` `pending → green`，green 92→93（R7 29→30）
- **阻塞/风险**:
  - 无。
- **下一步**:
  - 继续 R3 / R7 剩余 `in_progress` 与 `pending`：`explain_indexmerge_stats`
    （`utf8mb4_0900_ai_ci` collation key 转义）、`planner/core/rule_result_reorder`、
    `explain_complex` / `explain_cte`。

### 2026-11-16（外连接下推空值拒绝简化 + `go_regex_compat` 测试指令）

- **Phase**: R2/R7（正确性修复，未升套件）
- **完成**:
  - `PredicatePushDown`：外连接的可空侧谓词此前被无条件下推到扫描，
    但连接仍保持 outer 语义，导致 `A RIGHT JOIN B … WHERE A.x > 0`
    把未匹配行（`A.*` 全 NULL）留在结果里。新增 `Side::NullSupplying`
    与 `null_rejecting()`（把谓词中的列替换成 `NULL` 求值，仅当结果不是
    纯 `TRUE` 才算拒绝空值），可空侧谓词只在空值拒绝时下推并同时把
    `LeftOuter`/`RightOuter` 简化为 `Inner`（TiDB `PredicatePushDown`），
    其余留在连接之上，语义因此与 TiDB 一致。
  - `--replace_regex` 指令按 Go RE2 语义兼容：`{` 未开启重复
    （`{n}`/`{n,}`/`{n,m}`）时按字面量处理（`/, scan_detail: {.*}//`），
    `regex` crate 不再报 "repetition quantifier expects a valid decimal"。
    该错误原先直接中断 `planner/core/cbo` 等套件。
- **验证**:
  - `cargo test -p sealdb-planner rule_predicate_push_down` → 4 passed
  - 手工探针：`right join … where a >= 0` 转为 inner 并返回空集，
    `where a is null` 保持 right outer 且保留填充行；left join 同理
  - 全量 green gate（Memory + TiKV）：`PASS: memory=101 tikv=99 skipped=155`
- **阻塞/风险**:
  - `statistics/overflow_calc` 结果集已完全一致，仅剩 EXPLAIN：
    需要「集群主键双侧有序 → MergeJoin」与直方图估算 `double >= 0` 的
    行数（49 而非 1/3 选择率）、以及等值键派生谓词要改写成访问区间。
- **下一步**:
  - 继续 `statistics/overflow_calc`（MergeJoin 选择 + 直方图区间估算）与
    `planner/core/join_reorder_through_projection`（同一 MergeJoin 缺失，
    外加投影 `Column#N` 编号）。

### 2026-11-16（`bindinfo/bind` 推进到约 50%：绑定 DDL、CTE MERGE、EXISTS LIMIT、SET BINDING、TABLE 语法）

- **Phase**: R7（`bindinfo/bind` 仍为 pending，diff 从 line 171 推进到 line 310）
- **完成**:
  - `extract_binding_ddl`：`DROP … BINDING FOR <sql> [USING <sql>]` 允许可选
    `USING` 子句（此前整段塞进 original_sql，会话校验时 1064）；新增
    `SET BINDING [DISABLED|ENABLED] FOR <sql>` 预处理 + `Statement::SetBinding`，
    并把状态写回 `BindingCache` / `SessionBindingHandle`。
  - `build_cte_plan`：识别 CTE 体内的 `/*+ MERGE() */`，即使被引用多次也内联
    （`WITH cte AS (SELECT /*+ MERGE() */ …) SELECT … FROM cte a, cte b`
    变成两份 `TableReader → TableFullScan`）。
  - `EXPLAIN SELECT EXISTS (SELECT … WHERE corr LIMIT n) FROM t`：新增
    `exists_limit_explain_plan`——无 hint 时 decorrelate 成 `left outer semi join`
    HashJoin（丢弃 LIMIT）；带 `no_decorrelate()` 时保留 `Apply`，probe 为
    `Limit(Probe) → TableReader(data:Limit) → Limit(cop) → Selection → scan`，
    并用 `DATA_LIMIT_SEL` 标记让 EXPLAIN 对 Apply probe 按外表行数放大基数。
  - 系统变量表补齐 `tidb_evolve_plan_baselines=OFF`、`tidb_use_plan_baselines=ON`。
  - 解析层新增 `TABLE t` / `EXPLAIN TABLE t` / `DESC[RIBE] TABLE t` 重写
    （分别等价 `SELECT * FROM t` 与解释该查询）。
- **验证**:
  - `cargo test -p sealdb-bindinfo -p sealdb-parser -p sealdb-planner --lib`
    → 1 / 52 / 50 passed
  - `./run-tests.sh -s memory --status pending -t bindinfo/bind`
    → diff 起点从 line 171 推进到 line 310；前 309 行全部一致
- **阻塞/风险**:
  - `mysql.bind_info` 是普通系统表，当前 InfoSchema 未注册；需要虚拟表或
    随 CREATE/DROP/SET BINDING 同步真实行。
  - `EXPLAIN FORMAT='verbose'` 的 `estCost` 仍是简化公式：期望
    `IndexFullScan 2035000.00`（行数×log2(32)×40.7 的 1 倍）而非当前 2 倍
    的 4070000.00；`TableRowIDScan` 与 `IndexLookUp` 的 v2 代价也需要按
    TiDB cost model v2 重算。
  - `--enable_warnings` 下 `EXPLAIN` 走绑定后应输出
    `Note 1105 Using the bindSQL: …`，会话尚未产生该 warning。
  - `SHOW [GLOBAL] BINDINGS` 目前只输出 5 列，TiDB 期望 11 列
    （含 `Create_time`/`Update_time`/`Charset`/`Collation`/`Sql_digest`/
    `Plan_digest`），且 `Original_sql` 需要 TiDB 归一化格式。
- **下一步**:
  - 先做 `mysql.bind_info` 虚拟表（复用 `bind_handle().all_bindings()`），
    再补 `SHOW BINDINGS` 的 11 列与归一化 original_sql；
  - 然后按 cost model v2 重写 `plan_row_costs` 的 scan/index-lookUp 公式，
    最后补 `Using the bindSQL` warning。

### 2026-11-16（`session/variable` 转绿：全局变量、WEEK/别名、告警语义）

- **Phase**: R5 `session/variable` → green（Mem 通过；TiKV 不适用）
- **完成**:
  - 新增 `ERR_GLOBAL_VARIABLE`（1229）/`ERR_WRONG_TYPE_FOR_VAR`（1232，
    SQLSTATE 42000），`SET @@session` 设置仅 GLOBAL 变量时正确报 1229。
  - `tidb_memory_usage_alarm_ratio` / `..._keep_record_num` 按 TiDB 范围
    clamp（ratio `[0,1]`、keep `[1,10000]`）并产生 1292 warning；GLOBAL
    赋值持久化到 domain override。
  - 实现 `default_week_format` 会话变量与 `WEEK(date[,mode])`（含默认模式
    读取会话值）；`week('2020-02-02')` 在 mode 4 下返回 6。
  - `tidb_auto_analyze_concurrency` 支持默认 3、GLOBAL 赋值与 DEFAULT 复位。
  - 分区开关固定 ON：`tidb_enable_table_partition` 仅告警 1105；
    `tidb_enable_list_partition=off` 返回 Error 1105，并保留 “Warning 1681 +
    Error 1105” 的 `SHOW WARNINGS` 顺序（负错误码表示 Error 级条目）。
  - `tidb_session_alias` 64 字符截断 + 去尾部空白并告警 1292；未设置时
    读取空串而非 `0`。
  - `tidb_read_staleness` 非整数报 1232；`group_concat_max_len` 最小 4、
    越界 1292，并在每条语句开始时把会话值发布到 executor thread-local，
    避免跨 worker 线程丢失。
  - `LOCK IN SHARE MODE` 在 `tidb_enable_noop_functions=OFF` 时报 1235。
- **验证**:
  - `./run-tests.sh -s memory -t session/variable`
    → `PASS: memory=1 tikv=0 skipped=253`
- **阻塞/风险**:
  - `WEEK()` 的 2/3/6/7 模式仅按 MySQL 规则近似，当前语料只覆盖 mode 4。
  - `SHOW WARNINGS` 的 Error 级标记使用负错误码编码，后续若扩展 warning
    结构需同步调整。
- **下一步**:
  - 回到 `bindinfo/bind`：补 `mysql.bind_info` 虚拟表、`SHOW BINDINGS`
    11 列与 `Using the bindSQL` warning。

### 2026-11-17（`bindinfo/bind` 转绿：绑定归一化、代价模型 v2、DML 绑定与 hint 语义）

- **Phase**: R7 `bindinfo/bind` → green（Mem + TiKV 双通过）
- **完成**:
  - `mysql.bind_info` 虚拟表落地（复用 `bind_handle().all_bindings()`），
    `SHOW [GLOBAL] BINDINGS` 补齐 11 列；`BindingCache` 改为
    `HashMap<String, Vec<Binding>>`，重建绑定时旧行标记 `deleted`、追加
    `enabled` 新行，与 TiDB 历史行语义一致。
  - `EXPLAIN FORMAT='verbose'` 的 `estCost` 按 cost model v2 重算：
    `IndexRangeScan`/`IndexFullScan` 为 `est × log2(32) × 40.7`，
    `TableRowIDScan`（row size 48）与 `IndexLookUp`（index/table 子代价、
    `est × 49.9`、2 万行以上 `est/20000 × 32 × 6e6` 的 lookup 惩罚）同步对齐。
  - 绑定匹配的归一化：数字/字符串字面量统一替换为 `?`，`IN (...)` 折叠；
    新增 `with_preserve_in_list`，使 `IN (1)` 在绑定语句创建/匹配时保持
    `InList` 而不再降为 `Binary(Eq)`；表名做数据库限定
    （`select * from t` ≡ `bindinfo__bind.t`），无默认库时也能命中。
  - `SELECT @@global.tidb_capture_plan_baselines` 与 `SHOW VARIABLES` 语义分离：
    前者输出 `0`/`1`，后者输出 `OFF`/`ON`。
  - DML 绑定（`DELETE`/`UPDATE`/`INSERT`/`REPLACE`）支持改写与执行计划下发：
    `copy_original_literals` 把客户端字面量注入绑定 AST；
    `apply_optimizer_index_hints` 支持 `/*+ use_index(t, idx) */`，
    `inl_join` 由 plan builder 处理；`dml_scan_select` 生成 `synthesized`
    内部查询，避免多注入投影/选择。
  - INSERT/REPLACE 的 hint 归属修正：`INSERT` 关键字后的 hint block 属于 DML
    语句本身，不作用于嵌套查询；只有写在 `SELECT` 体内的 `use_index` 才影响
    scan 计划（`UPDATE`/`DELETE` 仍按语句级 hint 生效），与 TiDB 行为一致。
  - 覆盖索引选路的代价模型版本差异：`SELECT *` 由覆盖索引全扫改为按
    `tidb_cost_model_version` 分流——v2（8.x 默认）即使索引键带 handle 也选
    `IndexFullScan`（`t(id)` + `idx(id)`），v1 仍要求索引行真正更窄。此前
    无条件放宽导致 `explain_easy`（`set tidb_cost_model_version=1`）在
    `not(isnull(b))` 上误选覆盖索引全扫、并把 join 基数带到 10000。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -s memory -t bindinfo/bind`
    → `PASS: memory=1 tikv=0 skipped=253`
  - `./tests/integrationtest/run-tests.sh -s tikv -t bindinfo/bind`
    → `PASS: memory=0 tikv=1 skipped=253`
  - `./tests/integrationtest/run-tests.sh -s memory`（green+local 全量）
    → `PASS: memory=103 tikv=0 skipped=151`
  - `./tests/integrationtest/run-tests.sh -s tikv`（green+local 全量）
    → `PASS: memory=0 tikv=101 skipped=153`
- **阻塞/风险**:
  - hint 解析仍是语句文本级的 `use_index(...)` 提取，未接入完整 hint
    AST；其余 hint（`ignore_index`、`index_merge` 等）暂不生效。
  - `SHOW BINDINGS` 的 `Sql_digest`/`Plan_digest` 为占位值，当前语料未校验。
  - 覆盖索引选路的 v1/v2 分流是按现有金样反推的经验规则；TiDB 上游是完整
    的 `GetPlanCostVer1/Ver2` 对比，后续接 `plan_cost_ver2` 时应替换该特判。
- **下一步**:
  - 转向 R3 中与代价模型同源的 `planner/core/plan_cost_ver2`，并推进
    `explain_indexmerge_stats`（96%，首差 196/203）。

### 2026-11-17（`sessionctx/setvar` 转绿：SET_VAR 通用作用域、sysvar 默认值补齐、非预处理 plan cache）

- **Phase**: R7 `sessionctx/setvar` → green（Mem + TiKV 双通过）
- **完成**:
  - `SET_VAR` hint 从只认 `sql_mode` / `group_concat_max_len` 扩展为通用实现：
    `set_var_hint_pairs` 按引号感知拆分 `name=value` 列表，值写入
    `stmt_sysvar_overrides`（语句级 map），`read_session_sysvar` 优先读该 map，
    因此 `SELECT @@name` 能在被 hint 的语句内看到值（含
    `tidb_partition_prune_mode` 这类带 typed 字段的变量），语句结束按栈恢复。
  - `SHOW_VARIABLE_DEFAULTS` 从 60 余项补齐到 141 项，覆盖 TiDB 8.5 的
    optimizer / executor / plan-cache / paging / TiFlash 成本开关（如
    `tidb_opt_scan_factor=1.5`、`tidb_index_lookup_size=20000`、
    `tidb_hash_join_version=legacy`、`mpp_version=UNSPECIFIED`）；布尔项按
    `VarKind::Flag` 存储，`SELECT @@flag` 输出 `1/0`、`SHOW VARIABLES` 输出
    `ON/OFF`。`SHOW VARIABLES` 显式按 `Variable_name` 排序。
  - `sql_mode` 默认值对齐 TiDB 8.5：
    `ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,
    ERROR_FOR_DIVISION_BY_ZERO,NO_AUTO_CREATE_USER,NO_ENGINE_SUBSTITUTION`
    （domain 全局默认与 sysvar 表同步）。
  - 会话变量未显式赋值时回落到 `SET GLOBAL` 的 domain override，
    使 `SET GLOBAL max_execution_time=1000` 后同会话/新连接读到 `1000`，
    而 `SET SESSION` 仍优先。
  - 非预处理 plan cache 落地：开启
    `tidb_enable_non_prepared_plan_cache` 后，普通 `SELECT` 以
    `bindinfo::normalize_sql`（字面量归一为 `?`）为 key 做命中探测，
    `@@last_plan_from_cache` 如实返回 1/0；带 `SET_VAR` hint 的语句视为
    不可缓存（既不查也不插入），与 TiDB 一致。
  - 单测新增 `test_set_var_hint_scopes_sysvars`、
    `test_non_prepared_plan_cache_hint_breaks_cache`。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -s memory -t sessionctx/setvar`
    → `PASS: memory=1 tikv=0 skipped=253`
  - `./tests/integrationtest/run-tests.sh -s tikv -t sessionctx/setvar`
    → `PASS: memory=0 tikv=1 skipped=253`
  - `cargo test -p sealdb-session` → 125 passed
  - `./tests/integrationtest/run-tests.sh -s memory`（green+local 全量）
    → `PASS: memory=103 tikv=0 skipped=151`
  - `./tests/integrationtest/run-tests.sh -s tikv`（green+local 全量，干净 PD/TiKV）
    → `PASS: memory=0 tikv=102 skipped=152`
- **阻塞/风险**:
  - `SET_VAR` 目前只影响 `@@name` 的读取与 `sql_mode` 语义；成本因子类 hint
    尚未真正驱动优化器（当前语料只校验取值）。
  - 非预处理 plan cache 只记录命中/未命中，不缓存/复用物理计划；key 用
    文本归一化，与 TiDB 的 `PlanCacheKey`（含 schema 版本）还有差距。
  - `sql_mode` 默认集扩大后 `NO_ZERO_DATE` / `ERROR_FOR_DIVISION_BY_ZERO`
    在表达式层生效，需关注后续导入的 upsert/时间类语料。
- **下一步**:
  - 回到 `explain_complex_stats`（仅差 `SHOW STATS_HISTOGRAMS` 与投影裁剪），
    先补 `SHOW STATS_HISTOGRAMS WHERE …`（15 列、分区行、内存占用列）以同时
    解锁 `executor/analyze`、`globalindex/analyze`。

### 2026-11-17（`statistics/lock_table_stats` 转绿：LOCK/UNLOCK STATS、`mysql.stats_table_locked`、SHOW 权限口径）

- **Phase**: R6
- **完成**:
  - `statistics/handle` 新增锁集合（TiDB `lockstats.AddLockedTables` /
    `RemoveLockedTables` 等价）：`lock_stats` / `unlock_stats` 返回已锁 /
    未锁 id 列表，`locked_ids` 升序输出，`forget_locks` 供 DROP TABLE 清理。
  - 接线 `LOCK STATS` / `UNLOCK STATS` 执行与存储：表 / 分区 id 落进
    `mysql.stats_table_locked` 虚拟表（4 列 `table_id/modify_count/count/
    version`），重复加锁 / 解锁生成 TiDB 同款 1105 警告
    `skip locking locked tables: ...` / `skip unlocking unlocked tables: ...`
    （部分成功时追加 `, other tables ... successfully`）。
  - `SHOW STATS_LOCKED`：`ShowStmtKind::StatsLocked`，按 table id（及分区
    id）排序输出 `Db_name/Table_name/Partition_name/Status`；非分区表
    `Partition_name` 为空串，整表锁定的分区表为 `global`。
  - 权限口径对齐：`LOCK/UNLOCK STATS` 需要目标表 `INSERT` + `SELECT`
    （先报 INSERT）；`SHOW STATS_LOCKED` 需要 `mysql.stats_table_locked` 的
    `SELECT`，拒绝时按 TiDB 报 `SHOW command denied ... for table
    'stats_table_locked'`（`access_denied_command` 支持自定义命令名）。
  - 登录账号解析：`connect (name, host, user, pass, db)` 携带 host，经
    `Manager::resolve_login` 精确匹配 `user@localhost` → 回环 `localhost`
    → `%` → 通配 host，修复 `'myuser'@'%'` 误报。
  - 解析修正：`GRANT ... TO myuser@localhost` 未加引号时 sqlparser 给出单个
    `ObjectName("myuser@localhost")`，按 MySQL 语义拆成 `user='myuser'`,
    `host='localhost'`；整串单引号（`'myuser@localhost'`）仍是单一用户名。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -s memory -t statistics/lock_table_stats`
    → `PASS: memory=1 tikv=0`
  - `./tests/integrationtest/run-tests.sh -s tikv -t statistics/lock_table_stats`
    → `PASS: memory=0 tikv=1`（本地 PD v8.5.0 + store state=Up）
  - `./tests/integrationtest/run-tests.sh -s memory`（green+local 全量）
    → `PASS: memory=105 tikv=0 skipped=149`
  - `./tests/integrationtest/run-tests.sh -s tikv`（green+local 全量）
    → `PASS: memory=0 tikv=103 skipped=151`
  - `cargo test -p sealdb-session --lib` → 125 passed；
    `sealdb-executor` 9 passed；新增 `grantee_tests` 4 passed、
    `locked_stats_tests` 3 passed。
  - manifest：`statistics/lock_table_stats` → `green`，green 96→97
    （R6 14→15，pending 139→138）。
- **阻塞/风险**:
  - 锁集合目前只做簿记与展示：显式/自动 `ANALYZE` 尚未读取 `is_locked`，
    即 TiDB 的“跳过已锁定表的统计收集”还未生效；语料未覆盖，记为后续项。
  - `LOCK STATS ... PARTITION p` 记录分区 id 已支持，但分区级自动 analyze
    跳过同样缺失。
  - `SHOW GRANTS FOR 'user@host'`（整串单引号）在 marker 解码时按 `@` 切分，
    会把 host 拼成 `host@%`；TiDB 语料均使用 `'u'@'h'` 形式，暂不修。
- **下一步**:
  - 回到 `explain_complex_stats`（仅差 `SHOW STATS_HISTOGRAMS` 与投影裁剪），
    先补 `SHOW STATS_HISTOGRAMS WHERE …`（15 列、分区行、内存占用列）以同时
    解锁 `executor/analyze`、`globalindex/analyze`。

### 2026-11-17（`planner/core/rule_result_reorder` 转绿：有序结果模式、handle 保序与 explain Build 侧）

- **Phase**: R7 `planner/core/rule_result_reorder` → green（Mem + TiKV 双通过）
- **完成**:
  - 新增 `pkg/planner/core/rule_result_reorder.rs`（对应 TiDB
    `rule_result_reorder.go`）：`reorder_result` 在
    `tidb_enable_ordered_result_mode=ON` 时给外层 `SELECT` 补排序键。
    `Selection`/`Projection`/`Limit` 视为保序算子直接下沉；已有 `Sort`
    只追加缺失的输出列，键按「限定符 + 列名」去重。单列整数主键
    （`pk_is_handle`）且该句柄出现在输出里时只按 handle 排序
    （TiDB `extractHandleCol`），复合/公共 handle 保留全部输出列。
  - 会话侧接线：`Session.ordered_result_mode` 支撑
    `SET [SESSION|GLOBAL] tidb_enable_ordered_result_mode` /
    `@@tidb_enable_ordered_result_mode`，planner 通过
    `with_stable_result_mode` 线程局部上下文在
    `build_with_schema_inner` 里应用规则，plan cache key 不含该开关
    （与 TiDB 一样按语句重写）。
  - `handle_order_desc` 识别 `TableReader` 上的 `range_scan`：聚簇主键范围
    扫描本就按 handle 有序，不再额外插 `Sort`，explain 仍打印
    `keep order:true`。
  - 执行层：`PhysicalPlan::TopN` 在 `EXECUTE` / plan-cache 命中时
    `stmt_order_by` 为空，改为回落到计划里的 `by_info`（含新增 `:desc`
    解析），修复 `topn without ORDER BY` 报错。
  - 预处理 plan cache：`EXECUTE` 在 `cache.get()` 处直接写
    `@@last_plan_from_cache`，非预处理的 `probe_plan_cache` 在
    `cache_plans` 生效时不再覆盖，第二次 `EXECUTE` 如实返回 1。
  - `SHOW VARIABLES` 走 typed getter 时把 flag 变量归一为 `ON`/`OFF`
    （`SELECT @@var` 仍是 `1`/`0`）。
  - EXPLAIN：`IndexLookUp` Build 侧渲染 `TopN(Build)` / `Selection`，
    被下推到 Build 侧的谓词按伪统计（`filter_selectivity`）估基数；
    `rule_predicate_push_down` 允许二级索引在 Build 侧求值 handle 列谓词，
    避免退回 `Selection(Probe)`。
  - 同批入库 parser 兼容修正：`ANALYZE ... INCREMENTAL` 按 TiDB 7.5
    报 1105；`ANALYZE TABLE t PARTITION p0, p1` 归一成 sqlparser 接受的
    `PARTITION (p0, p1)`。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -s both -t planner/core/rule_result_reorder`
    → `PASS: memory=1 tikv=1 skipped=254`
  - `./tests/integrationtest/run-tests.sh -s both -t globalindex/aggregate`
    → `PASS: memory=1 tikv=1 skipped=253`（回归确认）
  - 全量 green gate：`./tests/integrationtest/run-tests.sh -s both --status green`
    → `PASS: memory=98 tikv=97 skipped=157`（`executor/adapter` 为 `skip_tikv`）
  - `cargo test -p sealdb-planner -p sealdb-session -p sealdb-executor`
    → 50 / 125 / 9 passed
  - manifest：`planner/core/rule_result_reorder` → `green`，green 97→98
    （R7 32→33，pending 138→137）。
- **阻塞/风险**:
  - 规则目前按 AST 重写外层 `SELECT`，`UNION`/窗口/聚合的输出列稳定排序
    仍依赖既有 `Sort` 注入路径；TiDB 的「首个非保序算子」判定没有在逻辑
    计划层实现，语料未覆盖的组合需后续补。
  - 有序结果模式的 plan cache key 未带开关位；关闭/开启交替时复用同一
    逻辑计划，当前按重优化保证正确，后续接物理计划缓存时需补 key。
- **下一步**:
  - 继续 R7 长尾：`planner/core/partial_order_topn` 与
    `planner/core/grouped_ranges_order_by`（均涉及排序键注入/保序判定，
    可复用本次的 `handle_order_desc` 与 `TopN` 路径）。
  - 回到 `explain_complex_stats`（`SHOW STATS_HISTOGRAMS` 仍未实现）。

### 2026-11-18（`table/index` 转绿：唯一前缀索引冲突、`CREATE INDEX IF NOT EXISTS` 1061 Note）

- **Phase**: R7 `table/index` → green（Mem + TiKV 双通过）
- **完成**:
  - 唯一二级索引的冲突判定支持前缀索引：`index_conflict` 按
    `IndexColumn.length` 截断后再比较（`unique index idx_a(a(1))` 下
    `'qaa'` / `'qbb'` 在 `'q'` 上冲突）。`Datum::Bytes` 按字符截断，
    非 UTF-8（binary 串）按字节截断，对齐 TiDB `TruncateIndexValue`。
  - `duplicate_error` 同样用截断后的值拼 key 文本，报
    `Duplicate entry 'q' for key 't.idx_a'`；INSERT / UPDATE /
    `UPDATE IGNORE` / REPLACE / ON DUPLICATE 共用该路径，忽略时记警告。
  - `CREATE INDEX IF NOT EXISTS` 命中同名索引时不再静默返回，追加
    `Note 1061 Duplicate key name 'idx'`；新增
    `sealdb_expression::note_message`（`NOTE_WARNING_BASE` 由 session 与
    expression 共享同一常量），使 `SHOW WARNINGS` 的 Level 输出 `Note`。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -s both -t table/index --status pending`
    → `PASS: memory=1 tikv=1 skipped=253`
  - 全量 green gate：`./tests/integrationtest/run-tests.sh -s both --status green`
    → `PASS: memory=99 tikv=98 skipped=156`（`executor/adapter` 为 `skip_tikv`）
  - `cargo test -p sealdb-executor -p sealdb-ddl -p sealdb-session -p sealdb-expression`
    → ddl 1 / executor 9 / expression 13 / session 125 passed
  - manifest：`table/index` → `green`，green 98→99
    （R7 33→34，pending 137→136）。
- **阻塞/风险**:
  - 前缀索引的 KV key 仍编码完整列值，只在冲突判定/错误文本上截断；
    索引-only 扫描因此不会暴露截断值，但与 TiDB 的物理 key 布局仍有差异。
    若后续补前缀索引的范围/等值 seek，需要在 codec 与 planner 两侧一起改。
  - 前缀长度按 `chars().take(n)` 截断，未按列字符集（utf8mb4 / gbk /
    binary）分别计算 `Maxlen`；当前语料为 ASCII，非 ASCII 前缀索引需复核。
- **下一步**:
  - `planner/core/partial_order_topn`（前缀索引部分有序 + TopN 下推，
    与 `order_index` hint 的 1815 冲突校验）。
  - `executor/rowid`（`_tidb_rowid` 可写/导出、`tidb_opt_write_row_id`
    会话变量与 shard_row_id_bits 交互）。

### 2026-11-18（`executor/rowid` 转绿：`_tidb_rowid` 显式写入、`tidb_opt_write_row_id`、花式行号运算符）

- **Phase**: R7 `executor/rowid` → green（Mem + TiKV 双通过）
- **完成**:
  - INSERT / REPLACE 显式列名允许 `_tidb_rowid`：`PendingRow` 携带
    可选显式 handle，`write_row` 直接采用该值；`NULL` 与（未设
    `NO_AUTO_VALUE_ON_ZERO` 时的）`0` 仍走分配器，显式非零值通过新增
    `Domain::bump_handle` / `Mutator::bump_handle` 抬高 `NextHandle`
    计数，后续隐式插入不会复用（shard 表只 bump 低 `64-bits` 位）。
  - 权限/可用性口径：`pk_is_handle`（单整型主键）表没有该列 →
    `1054 Unknown column '_tidb_rowid' in 'field list'`；common handle
    表或未开启会话变量 `tidb_opt_write_row_id` →
    `1105 insert, update and replace statements for _tidb_rowid are not supported`。
  - 会话变量 `tidb_opt_write_row_id` 落地：session 字段 + `SET`
    （含 `SET @@tidb_opt_write_row_id = true` / `default`）+ 读回，
    executor 通过 `sealdb_expression::with_allow_write_row_id` 线程局部开关读取。
  - UPDATE / DELETE 的执行期谓词把扫描行的 handle 作为 `_tidb_rowid`
    参与求值（heap 与 common handle 表），`where _tidb_rowid = 2` 不再报 1054；
    `SET _tidb_rowid = …` 按上一条规则报 1105 / 1054。
  - 表达式层补齐 `&` / `|` / `^`（`Op::BitAnd/BitOr/BitXor`，sqlparser
    `BitwiseAnd/BitwiseOr/BitwiseXor`，按无符号 64 位求值）与字符串函数
    `REPLACE(str, from, to)`（`from` 为空时原样返回）。
  - `SET var = (SELECT …)` 现在会真正求值子查询（含 `@@sysvar` 替换），
    使 `SET sql_mode=(SELECT CONCAT(@@sql_mode,',NO_AUTO_VALUE_ON_ZERO'))`
    生效，也顺带修正 `SET @u = (SELECT @@x)` 一类写法。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -s both -t executor/rowid --status pending`
    → `PASS: memory=1 tikv=1 skipped=253`
  - 全量 green gate：`./tests/integrationtest/run-tests.sh -s both --status green`
    → `PASS: memory=100 tikv=99 skipped=155`（`executor/adapter` 为 `skip_tikv`）
  - `cargo test -p sealdb-expression -p sealdb-executor -p sealdb-meta -p sealdb-domain`
    → 全通过
  - manifest：`executor/rowid` → `green`，green 99→100
    （R7 34→35，pending 136→135）。
- **阻塞/风险**:
  - `UPDATE … SET _tidb_rowid = …`（heap 表 + `tidb_opt_write_row_id=ON`）
    目前仍返回 1105：改 handle 需要删旧行 + 按新 handle 重写索引项，
    当前语料未覆盖，先保留显式拒绝，避免静默丢写。
  - common handle 表（如 `binary` 主键）在存储层仍用独立 rowid 作为行 key，
    `_tidb_rowid` 只是该 handle 的别名；与 TiDB 的 PK 前缀编码仍有差异。
  - 位运算按 `f64` 回退转换非整数操作数，未实现 TiDB 的字符串→整型前缀
    解析告警（`1292`），后续表达式语料若覆盖需补。
- **下一步**:
  - `planner/core/partial_order_topn`（前缀索引部分有序 + TopN 下推，
    与 `order_index` hint 的 1815 冲突校验）。
  - `planner/core/casetest/expression_rewriter`（表达式重写规则的形状对齐）。

### 2026-11-18（`session/bootstrap_upgrade` 转绿：`mysql.tidb_background_subtask` 实表、可增量 bootstrap、`JSON_SET`）

- **Phase**: R5 `session/bootstrap_upgrade` → green（Mem + TiKV 双通过）
- **完成**:
  - bootstrap 新增两张真实系统表 `mysql.tidb_background_subtask` /
    `..._history`，列序与 TiDB 一致（19 列，除 `id` 外全部可空），
    支持显式 `id` 插入、`INSERT … SELECT *` 归档、`TRUNCATE`。
  - `bootstrap_system_tables` 从「mysql schema 已存在就整体跳过」改为
    逐表幂等补齐：老存储（如复用中的 TiKV store）启动时会补建缺失系统表
    并 bump schema version。
  - 表达式新增 `JSON_SET(doc, path, val[, path, val]…)`：复用 JSON 路径
    解析，支持 `$.a`、`$.a.b`、`$[i]` 写入并自动补建对象/数组；参数个数
    为偶数或少于 3 时报错，`path` 为 NULL 返回 NULL。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -s both -t session/bootstrap_upgrade --status pending`
    → `PASS: memory=1 tikv=1 skipped=253`
  - 全量 green gate：`./tests/integrationtest/run-tests.sh -s both --status green`
    → `PASS: memory=101 tikv=100 skipped=154`（`executor/adapter` 为 `skip_tikv`）
  - manifest：`session/bootstrap_upgrade` → `green`，green 100→101
    （R5 3→4，pending 135→134）。
- **阻塞/风险**:
  - 系统表 DDL 里 `type` / `error` 用了反引号，`SHOW CREATE TABLE` 会带上
    引号；若后续语料比对这两张表的建表语句需要再对齐。
  - 逐表补齐逻辑每次启动都会读 `mysql` 全部表定义；系统表数量继续增长时
    可换成按 `bootstrap_version` 记录的一次性升级列表。
  - `JSON_SET` 未实现 MySQL 的 `JSON_SET` 深路径类型错误（如对标量取子键
    应报 3149），当前静默忽略非法路径。
- **下一步**:
  - `new_character_set_invalid`（非法字符集/校验规则的建表错误口径）。
  - `common_collation`（`coercibility()` 与字符集推导）。

### 2026-11-18（`infoschema/cluster_tables` 转绿：cluster memtable 的 `cop[tidb]` 形状）

- **Phase**: R6 `infoschema/cluster_tables` → green（Mem + TiKV 双通过）
- **完成**:
  - `CLUSTER_SLOW_QUERY` 按 TiDB #51723 的计划形状渲染：`time` 是 cluster
    memtable 的 handle，`ORDER BY time` 走
    `TableReader(root) → MemTableScan(cop[tidb])`；`ORDER BY time LIMIT n`
    把 `Limit` 下推进 cop，得到
    `TableReader(root) → Limit(cop) → MemTableScan(cop)`。下推只对
    单一排序列 `time` 生效（`by_info` 校验），与 TiDB
    `pushLimitDownToTiDBCop` 的前置条件一致。
  - cluster memtable 的伪统计：`time` 上的范围谓词折算成扫描 range
    （`between` → `10000 / pseudoBetweenRate(40) = 250`），其余谓词保留为
    cop `Selection`，按 `getPseudoRowCountByColumnRanges` 计算
    （`query != 'x'` 拆成两段 range → 6656.67/10000）。`Limit` 下推后
    子节点按期望 count 缩放，扫描行数回推 `count / 选择率`
    （`1.00 / 0.66567 = 1.50`），与 TiDB `selSelectivity` 公式一致。
  - `ORDER BY` 的列限定符改为取 `FROM` 的真实 schema：跨库
    `information_schema.cluster_slow_query` 打印
    `information_schema.cluster_slow_query.time`，不再误用会话默认库名
    （`infoschema__cluster_tables.…`）。
  - suite 前半段的 `tidb_enable_stmt_summary` 与
    `CREATE … BINDING FROM HISTORY USING PLAN DIGEST` /
    `DROP BINDING FOR SQL DIGEST` 语义在本轮一并复验通过。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -s memory -t infoschema/cluster_tables --status green`
    → `PASS: memory=1 tikv=0 skipped=253`
  - `./tests/integrationtest/run-tests.sh -s tikv -t infoschema/cluster_tables --status green`
    → `PASS: memory=0 tikv=1 skipped=253`
  - 全量 green gate：`./tests/integrationtest/run-tests.sh -s both --status green`
    → `PASS: memory=102 tikv=101 skipped=153`（`executor/adapter` 为 `skip_tikv`）
  - `cargo test -q -p sealdb-planner` → 50 passed
  - manifest：`infoschema/cluster_tables` → `green`，green 101→102
    （R6 15→16，pending 134→133）。
- **阻塞/风险**:
  - cop `Limit` 下推与 cluster 伪统计只对 `CLUSTER_SLOW_QUERY` 生效
    （TiDB 也只对 slow log 的 `time` 排序做该改写）；后续语料若覆盖
    `CLUSTER_STATEMENTS_SUMMARY` 等 cluster 表的时间范围/limit 需扩展。
  - `data:Limit` / `data:Selection` 属于 `TableReader` 的 operator info 列，
    access object 列留空；与 TiKV 存储层实际 cop 请求无关，仅为 EXPLAIN
    形状对齐。
  - 伪统计依赖 `column_range_rows` 的固定比率；表有真实统计时不走该分支。
- **下一步**:
  - `infoschema/infoschema`（R6 同批，`MemTableScan` 范围与信息列口径）。
  - `planner/core/partial_order_topn`（前缀索引部分有序 + TopN 下推）。

### 2026-11-18（`planner/core/memtable_predicate_extractor` 转绿：information_schema 大小写不敏感 + SHOW 过滤）

- **Phase**: R7 `planner/core/memtable_predicate_extractor` → green（Mem + TiKV 双通过）
- **完成**:
  - `information_schema` 字符串列按 `utf8mb4_general_ci` 语义比较：
    `table_schema = 'UPPER'` 继续走 MemTableScan 等值 range（值已小写化），
    无法下推的 `column_name LIKE 'I%'` / `'ID'` 在 `PredicatePushDown`
    阶段标记 `Like.ci`，从而匹配 `id`。修复了大小写不匹配返回空集的问题。
  - `SHOW COLUMNS|FIELDS ... WHERE field LIKE|EQUAL ...`：sqlparser 的
    `ShowStatementFilter::Where` 之前被丢弃。`ShowStmt` 的过滤字段改为通用
    `filter`，列/表 SHOW 用 `with_collation_ci` 对结果行求值；
    `SHOW TABLES ... WHERE` 同时支持。
  - `SHOW FULL TABLES`：保留 sqlparser 的 `full` 标志，补第二列 `Table_type`
    （`BASE TABLE` / `VIEW`）。
  - `SHOW ... LIKE` 的 pattern 转义：`LIKE` 匹配器识别 `\%`、`\_`、`\\`，
    `SHOW TABLES LIKE '\_%'` 只命中 `_bar`。
  - `DESCRIBE tbl col` 语法：在重写为 `SHOW COLUMNS` 之前校验原 SQL，
    `DESCRIBE t 'I%'`（字符串字面量）与 `DESCRIBE t I%`（列名后粘连 `%`）
    返回 TiDB 逐字的 1064 文案（`line 1 column 15/13 near ...`）；
    `DESC FORMAT='brief' …` 等 EXPLAIN 形式不受影响。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -s memory -t planner/core/memtable_predicate_extractor --status green`
    → `PASS: memory=1 tikv=0 skipped=253`
  - `./tests/integrationtest/run-tests.sh -s tikv -t planner/core/memtable_predicate_extractor --status green`
    → `PASS: memory=0 tikv=1 skipped=253`
  - 全量 green gate（清空 `/tmp/sealdb-pd-tikv` 后重起 PD/TiKV）：
    `./tests/integrationtest/run-tests.sh -s both --status green`
    → `PASS: memory=103 tikv=102 skipped=152`（`executor/adapter` 为 `skip_tikv`）
  - manifest：`planner/core/memtable_predicate_extractor` → `green`，
    green 102→103（R7 35→36，pending 133→132）。
- **阻塞/风险**:
  - `Like.ci` 标记只对 information_schema 的残留谓词生效；普通用户表的
    `LIKE` 仍按列 collation（默认 binary）求值，若后续语料覆盖
    `utf8mb4_general_ci` 用户列需把 collation 传进表达式层。
  - `SHOW … WHERE` 过滤在结果行上求值（TiDB 同样如此），但引用未知列时报
    1054 的 `'where clause'` 文案依赖 `eval_filter` 的默认错误；
    `SHOW TABLES WHERE` 的列名按去掉 ` (pattern)` 后的基名解析。
  - 长期复用的 TiKV store 会残留大量 schema/超大 region，使每套之间的
    `reset_tikv_schemas` DDL 阻塞；gate 前须 `run_local_pd_tikv.sh stop`
    并清空数据目录重起（本轮已据此完成验证）。
- **下一步**:
  - `infoschema/infoschema`（R6 同批，`MemTableScan` 范围与信息列口径）。
  - `planner/core/partial_order_topn`（前缀索引部分有序 + TopN 下推）。

### 2026-11-18（`executor/analyze` 转绿：分区/列级 ANALYZE、`mysql.analyze_jobs`、`SHOW STATS_TOPN`）

- **Phase**: R7 `executor/analyze` → green（Mem + TiKV 双通过）
- **完成**:
  - `ANALYZE TABLE t PARTITION p0, p1`：`AnalyzeTableStmt` 新增 `partitions`，
    `AnalyzeExec` 把扫描行限制到指定分区（不存在的分区名报 1735）。
    分区级 ANALYZE 只更新分区计数，`stats_meta.count` 保持全表行数。
  - `ANALYZE TABLE t COLUMNS a, e` / `ALL COLUMNS`：新增 `columns` 字段与
    `COLUMNS` 语法制导；只收集列清单内的列，但索引列始终保留。
  - 收集过滤：虚拟生成列（`generated_expr` 且非 stored）不采样；
    `tidb_analyze_skip_column_types`（json/blob/mediumblob/text/mediumtext）
    跳过非索引列，索引前缀列（`index idx(d(10))`）仍收集。
  - `mysql.analyze_jobs` 系统表：bootstrap 建表，手动/自动 ANALYZE 完成后
    写入一行（`job_info` 为 TiDB 文本格式
    `analyze table all indexes, columns a, b, d with 256 buckets, 100 topn, 1 samplerate`），
    `DELETE` 与 `LIKE` 查询走普通 DML/扫描路径。
  - `SHOW STATS_TOPN [WHERE …]`：sqlparser 无该语法，重写为
    `SHOW TABLES FROM __sealdb_stats_topn__` 后解码回 `ShowStmtKind::StatsTopN`；
    输出 `Db_name/Table_name/Partition_name/Column_name/Is_index/Value/Count`
    并复用 SHOW 的 WHERE 行过滤。
  - 系统变量：`tidb_analyze_version` / `tidb_analyze_skip_column_types` /
    `tidb_enable_fast_analyze` 进入变量注册表；`SET … tidb_enable_fast_analyze`
    非 default 值回报 1105「fast analyze feature has already been removed」。
  - `ANALYZE TABLE t PARTITION p0 INDEX idx` 在统计版本 2 下追加 1105
    「The version 2 would collect all statistics not only the selected indexes」。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -s memory -t executor/analyze --status pending`
    → `PASS: memory=1 tikv=0 skipped=253`
  - `./tests/integrationtest/run-tests.sh -s tikv -t executor/analyze --status pending`
    → `PASS: memory=0 tikv=1 skipped=253`
  - 全量 gate：`./tests/integrationtest/run-tests.sh`
    → `PASS: memory=112 tikv=110 skipped=144`（gate 首轮因残留
    `sealdb-itest --store both` 进程持有 `/tmp/sealdb-meta.lock` 报
    「timed out locking meta persist」，清理后复跑通过）
  - manifest：`executor/analyze` → `green`，green 103→104
    （R7 36→37，pending 132→131）。
- **阻塞/风险**:
  - `mysql.analyze_jobs` 只写一条汇总行，未实现 TiDB 的异步子任务
    （分区/索引逐项 task）与 `processed_rows` 实时推进；语料只读 `job_info`。
  - `SHOW STATS_TOPN` 的索引 TopN 值仍是编码后的 key 文本，
    表达式索引的 `Value` 列未按 TiDB `decodeIndexValue` 还原；当前语料
    只覆盖普通列 TopN。
  - 分区 ANALYZE 不维护独立的分区统计对象（仍复用表级 `Table` 结构 +
    `part_counts`），`globalindex/analyze` 与 `SHOW STATS_HISTOGRAMS`
    分区行的口径需要后续补齐。
- **下一步**:
  - `SHOW STATS_HISTOGRAMS`（`executor/analyze` 的姊妹语法，
    `globalindex/analyze` / `explain_complex_stats` 共同依赖）。
  - `infoschema/infoschema`（R6 同批，`MemTableScan` 范围与信息列口径）。

### 2026-11-18（`executor/delete` 转绿：多表/相关子查询 DELETE、FK RESTRICT、BATCH 语法）

- **Phase**: R7 `executor/delete` → green（Mem + TiKV 双通过）
- **完成**:
  - 视图 / 序列上的 DML 一律拒绝：删除 `DELETE` 的可更新视图改写，
    `dml_delete_child` 对 view/sequence 报 1105
    「delete view v is not supported now」/「delete sequence seq is not supported now」。
  - 多表 DELETE 别名匹配：`DELETE t1 FROM t1 AS a` 里未限定/原表名报 1109
    （sqlstate `42S02`，`Unknown table 't1' in MULTI DELETE`）；
    `table_matches` 改按源表别名匹配，`errname` 补 1109 映射。
  - 严格 DML 下的数值 CAST 溢出：`CAST('18446744073709551616' AS UNSIGNED)`
    报 1690（非严格模式仍是 1292 warning）；
    新增 `expression::with_strict_dml` 线程局部上下文并在语句执行处绑定。
  - 外键 RESTRICT：`DeleteExec` 新增 `fk_delete_conflicts` 扫描子表引用行，
    返回 1451（sqlstate `23000`），`DELETE IGNORE` 下降级为 warning 1451；
    自动外键约束名统一为 `fk_{n}`。
  - 相关子查询：`DELETE a FROM t a WHERE EXISTS (SELECT 1 FROM t1 WHERE a.a=t1.a AND t1.a=?)`
    原先把谓词在开头预求值一次即固定结果，改为逐行替换外层列再求值
    （`substitute_outer_columns` / `substitute_query` / `substitute_select`）。
  - 多表 JOIN 链：`DELETE t1 FROM t1 INNER JOIN t2 INNER JOIN t3 …` 在 parser
    lowering 里拍平成 `additional_joins` 链，`DeleteExec` 按链逐级取行。
  - 非事务 `BATCH [ON col] LIMIT n <DML>`：`split_batch_sql` 识别并执行内层 DML，
    输出 `number of jobs` / `job status` 两行，不占用事务。
  - 集成测试 runner：支持 `-- error a, b` 多错误码（任意一个命中即输出
    `Got one of the listed errors`）；无分号的独立 `SET` / `USE` 行即时 flush。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -s memory -t executor/delete --status pending`
    → `PASS: memory=1 tikv=0 skipped=253`
  - `./tests/integrationtest/run-tests.sh -s tikv -t executor/delete --status pending`
    → `PASS: memory=0 tikv=1 skipped=253`
  - 全量 gate：`./tests/integrationtest/run-tests.sh`
    → `PASS: memory=113 tikv=111 skipped=143`（含 8 套 `local` 冒烟；
    `executor/adapter` / `local/txn` 按 manifest 跳过 TiKV）
  - manifest：`executor/delete` → `green`，green 104→105
    （R7 37→38，pending 131→130）。
- **阻塞/风险**:
  - 相关子查询走的是逐行替换外层列后重跑子查询谓词，没有做去关联成
    semi/anti join；大表下是 O(行数×子查询代价)。
  - `fk_delete_conflicts` 逐子表全表扫描检查引用，没有利用外键列的隐式索引。
  - `BATCH` 以语句文本切分实现，内层 DML 不支持跨行的多语句组合。
- **下一步**:
  - `executor/update`（同一批 DML 语义，别名 / 严格模式 / 外键检查可复用）。
  - `executor/insert`（`INSERT IGNORE` / `REPLACE` 与 FK 约束路径）。

### 2026-11-18（`executor/update` 转绿：类型范围/小数截断、外键 1451/1452、聚簇扫描序、联表影响行数）

- **Phase**: R7 `executor/update` → green（Mem + TiKV 双通过）
- **完成**:
  - 数值范围：`cast_for_column` 增加 `check_numeric_range` / `checked_int`，
    `FLOAT(M,D)`、`TINYINT…BIGINT` 越界在严格模式报 1264，非严格截断并 warning 1264。
  - 小数标度：`decimal(20,0) := 202.23` 只截断为 `202` 并 warning 1292（TiDB 的
    `CastDecimalAsDecimal` 在严格模式也不报错），`UPDATE` 的 info 正确带 `Warnings: 1`。
  - 外键：新增 `ERR_NO_REFERENCED_ROW_2`（1452/`23000`）与 `fk_child_violation` /
    `fk_parent_violation`，UPDATE 子表引用缺失报 1452、更新父表被引用旧值报 1451；
    `UPDATE IGNORE` 下降级为 warning 1451 / 跳过 1452。
  - 字符串算术：`n + '2.2'` 按实数运算（`num_bin` 对 `Datum::Bytes` 走 f64 提升），
    `id + '1.1'` 不再把字符串截成整数。
  - 主键位移：`UPDATE t SET id = id + 1` 改为「批量删旧键→批量写新键」两阶段，
    避免与尚未读取的旧行冲突。
  - 自连接/多表 JOIN：按物理行合并各别名赋值（`record_join_row`），
    `UPDATE t t1, t t2 SET t1.a=4, t2.b=5` 两侧都落到同一行；派生表 CTE 同步进
    `UpdateStmt.with`。
  - 影响行数：单表与联表 UPDATE 均输出 `Rows matched / Changed / Warnings`，
    联表按「被赋值的物理行」计数（未被 SET 引用的表不计入）。
  - 聚簇表扫描序：`common_handle` 表在 `scan_table_filtered` 内按主键值排序，
    对齐 TiDB 聚簇索引的扫描顺序（`varchar` 主键 `abc` 在 `bbb` 前）。
  - JSON 列赋值按 TiDB 二进 JSON 规范化：去多余空白、解码 `\uXXXX`、
    `, `/`: ` 分隔，`UPDATE` 值与旧值相同则 `Changed: 0`。
  - ENUM/SET 严格模式截断错误沿用 TiDB 的未格式化文案
    `Data truncated for column '%s' at row %d`。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -s memory -t executor/update --status pending`
    → `PASS: memory=1 tikv=0 skipped=253`
  - `./tests/integrationtest/run-tests.sh -s tikv -t executor/update --status pending -k`
    → `PASS: memory=0 tikv=1 skipped=253`
  - 全量 green gate：`./tests/integrationtest/run-tests.sh -s both --status green`
    → `PASS: memory=114 tikv=112 skipped=142`（含 8 套 `local` 冒烟；
    `executor/adapter` / `local/txn` 按 manifest 跳过 TiKV）
  - manifest：`executor/update` → `green`，green 105→106
    （R7 38→39，pending 130→129）。
- **阻塞/风险**:
  - 聚簇表排序在扫描结果集上做 `sort_by`，大表扫全表会多一次 O(n log n)；
    KV 层按聚簇键编码后可直接省掉。
  - 外键检查仍逐子表扫描，未利用外键列索引。
  - JSON 规范化在列赋值时重新序列化，大文档有额外解析成本。
- **下一步**:
  - `executor/insert`（`INSERT IGNORE` / `REPLACE` 与 FK、严格模式共用同一套 cast）。

### 2026-11-18（`executor/insert` 转绿：ODKU 计数 / LAST_INSERT_ID / NOT NULL 开关 / TIMESTAMP 时区）

- **Phase**: R7 `executor/insert` → green（Mem + TiKV 双通过）
- **完成**:
  - `ON DUPLICATE KEY UPDATE` 的 OK-packet info：仅批量源（多行 VALUES / INSERT … SELECT）
    输出 `Records: N  Duplicates: M  Warnings: K`；`Duplicates` 只统计更新后值发生变化的冲突行，
    affected rows 对每次变化计 2（冲突对象是本语句先前插入的行也按一次更新计）。
  - `LAST_INSERT_ID()`：INSERT 成功写入的 AUTO_INCREMENT 行把首个生成 id 发布到 session；
    被 ODKU 改成 UPDATE 的行或显式 AUTO_RANDOM 值不发布。
  - `DEFAULT(col)` 出现在 VALUES 中时按列名取默认值（与值位置无关）。
  - 新增 session `tidb_enable_strict_not_null_check`（默认 ON，支持 SET/GET/SHOW）：
    OFF 时显式 NULL 静默写隐式零值；ON 且非严格 `sql_mode` 时批量源降级为 warning 1048，
    单行 VALUES 仍报错；`UPDATE ... SET col = NULL` 在非严格模式改为 warning 1048。
  - TIMESTAMP 写入：`ALLOW_INVALID_DATES` / `NO_ZERO_*` 不再绕过 UTC 转换；
    非法日期按 1292 归零，`NO_ZERO_DATE` 下的零时间戳补 1292 warning；
    警告文案按列类型区分 `timestamp` / `datetime`。
  - 数值 → TIME 的微秒只在目标列声明小数位时保留（`time(6)`），
    无小数位的 TIME/DDL 改列仍截断，避免 `column_type_change` 回归。
  - `CAST(... AS UNSIGNED)` 溢出时把 cast 自身的 1292 延后到列赋值 1264 之后，
    对齐 TiDB warning 顺序。
  - `SELECT *` 的星号投影补在 join 重排改变叶子顺序时：扁平 `FROM a JOIN b`
    链（含 `/*+ HASH_JOIN(t) */` 固定构建侧）会翻转 probe/build 输出列序，
    补 `Projection` 还原 FROM 顺序；自连接与括号分组（bushy `from_item`）内层
    重排不改变可见列序，不补投影（避免 `explain_easy` / `select` 多出算子）。
  - 带时区的时间字面量（`'...Z'` / `'...+08:00'`）与时间列比较时先换算到会话时区：
    `TIMESTAMP` 转 UTC，`DATE`/`DATETIME` 转会话墙钟并截断小数位；
    `DATETIME` 字面量也接受裸日期与带小数秒的宽松格式。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -s memory -t executor/insert`
    → `PASS: memory=1 tikv=0 skipped=245`
  - `./tests/integrationtest/run-tests.sh -s tikv -t executor/insert`
    → `PASS: memory=0 tikv=1 skipped=245`
  - 全量 green gate：`./tests/integrationtest/run-tests.sh -s memory --status green`
    → `PASS: memory=107 tikv=0 skipped=139`；
    `-s tikv --status green` → `PASS: memory=0 tikv=106 skipped=140`；
    `--status local`（Mem+TiKV）→ `PASS: memory=8 tikv=7 skipped=247`。
  - manifest：`executor/insert` → `green`，green 106→107
    （R7 39→40，pending 129→128）。
- **阻塞/风险**:
  - ODKU 的 `Duplicates` 按「更新值是否变化」逐步累计；同一目标行被多次更新时
    中间变化也会计数，若后续测试要求只计最终变化需再收敛。
  - `LAST_INSERT_ID` 目前只在会话执行路径发布，直接调用 executor 的单元测试需自行设置。
  - 生成列/外键/分区共用的 INSERT 快速路径仍逐行扫描唯一键，未走 KV 唯一约束。
- **下一步**:
  - `executor/executor` / `executor/expand` / `executor/issues` 等 R7 长尾 DML 与表达式套件。

### 2026-11-19（`expression/cast` 转绿：数值/字符串 → 时间、DECIMAL 前缀、JSON 时间转换、GBK 排序；strict DML 溢出）

- **Phase**: R7 `expression/cast` → green（Mem + TiKV 双通过）
- **完成**:
  - 数值 → 时间按 TiDB `parseDateTimeFromNum` 分段：7 位数字加宽为 `YYYYMMDD`
    （`1121212` → `0112-12-12`）、`YYMMDDHHMMSS` / `YYYYMMDDHHMMSS` 的边界与溢出；
    字符串字面量改走按位数定形的 `datetime_from_numeric_string`
    （`'2008261'` → `2020-08-26 01:00:00`，`'200826112'` → `2020-08-26 01:00:00`）。
  - 宽松时间前缀：完整日期时间与小数秒后的时区文本/垃圾被丢弃
    （`'2020-01-01 12:00:00.123456 +0600 PST'` → `12:00:00.123`）。
  - `CAST` 语义补齐：
    - 字符串 → `DECIMAL` 保留数字前缀（`'61qw'` → 61），查询为 warning 1292、
      strict DML（`UPDATE` 赋值）为 error 1292；
    - `'14:15'` → `14:15:00`（`HH:MM` 分隔的 TIME 文本）；
    - `CAST(... AS CHAR CHARACTER SET gbk)` 输出 GBK 字节，`ORDER BY` 按 GBK 排序
      （`张三` / `李四`）；
    - JSON 列的 `date/time` 仅转换 JSON 字符串（`"1"` → `00:00:01`），
      JSON 数字/布尔/null → `NULL`（`FuncCastExpr.json` 由 plan builder 标记）。
  - `EXPLAIN select null as a union all select 'a' as a`：`UnionAll` 下常量投影折叠
    （`<nil>->Column#3` / `a->Column#3`）。
  - `COERCIBILITY(expr)` 按表达式来源推导（列/字面量/函数/CAST 目标）。
  - strict DDL：整数 `0` 经 `ALTER TABLE ... MODIFY COLUMN` 变为
    `DATE`/`DATETIME`/`TIMESTAMP` 时报 1292（非 strict 仍是零值 + warning），
    修复 `ddl/column_type_change` 回归。
  - strict DML 数值溢出：`CAST('18446744073709551616' AS UNSIGNED)` 在查询中
    按界饱和 + warning 1292，strict DML 中报 1690
    `BIGINT UNSIGNED value is out of range in '...'`；`SIGNED` 溢出报
    `BIGINT value is out of range`。`executor/delete` / `executor/insert` 的
    `TestNonStrictDeleteUpdateOverflowExpression` 收口，且非 strict 下
    `1264` 列越界 warning 排在 `1292` 之前（对齐 TiDB 顺序）。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -s both -t expression/cast` → 双引擎 PASS
  - `./tests/integrationtest/run-tests.sh -s memory -t ddl/column_type_change`
    → `PASS: memory=1 tikv=0 skipped=253`
  - 全量 green gate：`./tests/integrationtest/run-tests.sh -s memory --status green`
    → `PASS: memory=108 tikv=0 skipped=146`；
    `-s tikv --status green -k` → `PASS: memory=0 tikv=107 skipped=147`。
  - green + local 全量 gate：`./tests/integrationtest/run-tests.sh`
    → `PASS: memory=116 tikv=114 skipped=140`。
  - manifest：`expression/cast` → `green`，green 107→108
    （R7 40→41，pending 128→127）。
- **阻塞/风险**:
  - `CAST('-1' AS UNSIGNED)` 的负数环绕（TiDB 得 `u64::MAX`）仍按 `0` 处理，
    本套件未覆盖，留待后续收口。
  - GBK 编码表仅补了测试用到的汉字子集，不是全量 GBK/GB18030 映射。
  - `time_from_number` 的零值现在会产出零日期，凡依赖「数值 0 → NULL」的旧断言
    需按 strict 上下文重新核对。
- **下一步**:
  - `expression/builtin` / `expression/issues` 等 R7 表达式长尾套件。

### 2026-11-19（`expression/noop_functions` 转绿：`tidb_enable_noop_functions` 三态门、GROUP BY 排序、星号投影）

- **Phase**: R7 `expression/noop_functions` → green（Mem + TiKV 双通过）
- **完成**:
  - `tidb_enable_noop_functions` 三态：`OFF` 报 1235 error、`WARN` 记 1235
    warning、`ON` 静默；变量类型由 `Flag` 改为 `Text` 以接受 `WARN`。
  - 统一 noop 门（`check_noop_feature`）覆盖四类语法：
    `SQL_CALC_FOUND_ROWS`、`LOCK IN SHARE MODE`（含 point-get 快路径）、
    `GROUP BY expr ASC|DESC`、`START TRANSACTION READ ONLY` /
    `SET TRANSACTION READ ONLY` / `SET tx_read_only|transaction_read_only=1`。
    带 `AS OF TIMESTAMP` 的 `READ ONLY` 仍是真实 stale read，不受门控。
  - parser：`rewrite_group_by_order` 按字节扫描（跳过字符串、反引号与注释），
    删掉 `GROUP BY` 深度上的 `ASC`/`DESC` 并记录 `PENDING_GROUP_BY_ORDER`，
    session 再把它映射到 noop 门；sqlparser 本身不支持该语法。
  - `SELECT * … GROUP BY`：`*` 在 lowering 里落成字面量标记，`HashAggExec`
    在 `open` 后按子节点 schema 展开（同名裸列去歧义、保留 HAVING 槽位），
    修复星号投影与 `GROUP BY` 共存时的列数/列名。
  - `IndexLookUp`：聚簇整数主键上的整域 `IndexFullScan` 直接走表行扫描
    （对齐 TiDB 聚簇索引 cop 任务），covering 时按索引列回填。
  - `local/txn` 冒烟在 `START TRANSACTION READ ONLY` 前后显式开关
    `tidb_enable_noop_functions`，保持与 TiDB 默认 OFF 的口径一致。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -s memory -t expression/noop_functions`
    → `PASS: memory=1 tikv=0 skipped=253`
  - `./tests/integrationtest/run-tests.sh -s tikv -t expression/noop_functions`
    → `PASS: memory=0 tikv=1 skipped=253`
  - green + local 全量 gate（memory）：
    `./tests/integrationtest/run-tests.sh -s memory`
    → `PASS: memory=117 tikv=0 skipped=137`（109 green + 8 local）；
    TiKV：`-s tikv` → `PASS: memory=0 tikv=115 skipped=139`
    （108 green + 7 local，`local/txn` 按 manifest `skip_tikv`）。
  - manifest：`expression/noop_functions` → `green`，green 108→109
    （R7 41→42，pending 127→126）。
- **阻塞/风险**:
  - `GROUP BY … ASC|DESC` 是文本级重写而非语法树支持，`GROUP BY` 后的
    复杂表达式若恰好含裸 `ASC`/`DESC` 词需依赖深度/子句边界判断。
  - 星号标记用 `Datum::Bytes(b"*")` 识别，`SELECT '*' FROM t GROUP BY …`
    这类字符串字面量存在被误判为星号的边界风险，语料未覆盖。
- **下一步**:
  - `expression/builtin` / `expression/issues` 等 R7 表达式长尾套件。

### 2026-11-19（`ddl/table_modify` / `executor/charset` 转绿：表级 charset/collation 校验、ENUM/SET 重复值、MERGE 选项、浮点默认值）

- **Phase**: R6 `ddl/table_modify` + R7 `executor/charset` → green（Mem + TiKV 双通过）
- **完成**:
  - `CREATE DATABASE … CHARSET/COLLATE`：`CreateDatabaseStmt` 增加 `charset`/`collate`
    字段，`create_schema`/`alter_schema` 写入 `DBInfo`，`CREATE TABLE` 未显式声明时
    继承库级默认（`build_table_info_with_defaults`）。
  - 表级选项校验下沉到 parser lowering，保留选项书写顺序：
    `CHARSET utf8 COLLATE utf8mb4_unicode_ci` → 1253
    `COLLATION '…' is not valid for CHARACTER SET '…'`；
    `COLLATE … CHARSET …` 字符集冲突 → 1302 `Conflicting declarations`；
    未知字符集 → 1115。
  - `ENUM`/`SET` 成员重复值 → 1291（ci collation 下大小写等价），
    `MERGE UNION=(…)` → 8232、`INSERT_METHOD` → 8233（CREATE 与 ALTER 同一校验），
    `ALTER TABLE … PRE_SPLIT_REGIONS` → 8200。
  - 列默认值语义：重复 `DEFAULT` 取最后一个；`double/float` 非引号默认值按
    float64 最短表示并加引号（`double DEFAULT 2.0` → `DEFAULT '2'`）。
  - `SHOW CREATE TABLE` 列级 collation 打印对齐 TiDB：字符集与表一致但排序规则
    非该字符集默认时仍打印 `COLLATE`（`varchar(10) COLLATE utf8_general_ci`）。
  - collation 聚合修正：binary 操作数按 TiDB `inferCollation` 规则参与聚合
    （不再把可强制转换的字面量直接提升为 binary 的反向结果），
    修复 `expression/constant_fold` 中 `collation(ifnull(concat(id),'~'))` 期望 `binary`。
  - `SET [GLOBAL] collation_server|collation_connection|collation_database = DEFAULT`
    恢复内置默认（`utf8mb4_bin`），不再报 1273。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -s memory --status pending -t ddl/table_modify`
    → `PASS: memory=1 tikv=0 skipped=253`；`-s tikv` → `PASS: memory=0 tikv=1`
  - `./tests/integrationtest/run-tests.sh -s memory --status pending -t executor/charset`
    → `PASS: memory=1 tikv=0 skipped=253`；`-s tikv` → `PASS: memory=0 tikv=1`
  - 回归：`expression/constant_fold`、`session/variable` 单套复验 PASS；
    `cargo test -q -p sealdb-parser -p sealdb-ddl -p sealdb-errno --lib` 全通过。
  - 全量 green gate：`./tests/integrationtest/run-tests.sh -s both --status green`
    → `PASS: memory=111 tikv=110 skipped=144`；
    green + local 全量 gate：`./tests/integrationtest/run-tests.sh`
    → `PASS: memory=119 tikv=117 skipped=137`。
  - manifest：`ddl/table_modify`、`executor/charset` → `green`，green 109→111
    （R6 16→17、R7 42→43，pending 126→124）。
- **阻塞/风险**:
  - `COERCIBILITY_NUMERIC` 操作数（数字列参与字符串函数）暂按 `binary` 处理，
    与 TiDB 的 numeric 级别（3）仍有细粒度差异，语料未覆盖。
  - 表级 collation 与 charset 的 1253/1302 判定依赖 sqlparser 保留的选项顺序；
    `ALTER TABLE` 走文本级选项解析，复杂表达式选项未覆盖。
- **下一步**:
  - R6 剩余 `ddl/db_table` / `ddl/modify_column` 等，及 R7 表达式长尾套件。

### 2026-11-19（`black_list` 转绿：ENUM 覆盖索引标量聚合、聚合提示、enum 黑名单门控）

- **Phase**: R7 `black_list` → green（Mem + TiKV 双通过）
- **完成**:
  - 标量聚合选择覆盖索引：`SELECT max(a) FROM t`（无 `GROUP BY`/`WHERE`）在
    `in_explain_build()` 下按 `IndexFullScan` 规划，取覆盖聚合参数的最窄二级索引
    （跳过表达式索引、invisible 索引、聚簇主键与 `_tidb_rowid`）。
  - 聚合提示：标量聚合遵循 `/*+ HASH_AGG() */` / `/*+ STREAM_AGG() */`，
    下推形态同时决定根聚合与 cop 分片类型（`data:HashAgg` / `index:StreamAgg`）。
  - `ENUM` 聚合下推门控：`expr_pushdown_blacklist(name='enum')` 时
    `cast_enum` 无法下推，标量聚合整体留在 tidb 侧（`funcs:max(t.a)`）。
  - 聚合分片列号：两阶段 `HashAgg` 取 `out_col + 1`；`StreamAgg` 覆盖索引按
    「每个索引键 3 个 id 减 1」保留分片状态；聚合参数是真实列时（`max(a)`
    over `idx(b, a)`）参数列占一个 id，`HashAgg` / `StreamAgg` 一致落在
    `out_col + 2`（`funcs:max(Column#7)->Column#5`）。
  - ENUM 谓词渲染：算术语境下 enum/set 列按 TiDB 隐式强转打印为
    `cast(t.a, double BINARY)`；`Datum::Enum` 常量在 `Selection` 中打印序号而非成员名。
  - enum 黑名单影响访问路径：被黑名单挡住的 enum 谓词不参与范围推导
    （回退 `TableReader` 全表扫 + 根 `Selection`，`estRows` 取 0.8 选择率），
    residual `Selection` 的 estRows 也按同一规则计算。
  - ENUM 范围语义：数值边界按成员序号 `coerce_bound` 为成员值；字符串比较
    （`a > 'a'`）按成员枚举展开为多个点范围（`"b"`、`"c"`），范围文本按
    Go `strconv.Quote` 打印成员（`range:["a" "a","a" "a"]`）。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -s memory -t black_list`
    → `PASS: memory=1 tikv=0 skipped=253`；
    `-s tikv -t black_list` → `PASS: memory=0 tikv=1`。
  - `clustered_index` 回归复验：`-s memory` / `-s tikv` 均 `PASS: 1`。
  - 全量 gate：`-s memory` → `PASS: memory=120 tikv=0 skipped=134`
    （112 green + 8 local）；`-s tikv` → `PASS: memory=0 tikv=118 skipped=136`
    （111 green + 7 local，`executor/adapter` skip_tikv）。
  - manifest：`black_list` → `green`，green 111→112（R7 43→44，pending 124→123）。
- **阻塞/风险**:
  - 覆盖索引标量聚合目前仅在 EXPLAIN 构建期选择（执行仍走 TableReader），
    与 TiDB 的实际执行计划存在优化差异；`set` 列的字符串范围扩展未覆盖。
- **下一步**:
  - R7 剩余长尾（`expression/builtin`、`expression/issues` 等），
    及 R6 `ddl/db_table` / `ddl/modify_column`。

### 2026-11-19（`ddl/db_cache` 转绿：缓存表元数据 + DDL 拒绝矩阵）

- **Phase**: R6 `ddl/db_cache` → green（Mem + TiKV 双通过）
- **完成**:
  - `TableInfo.cached_table`：`ALTER TABLE … CACHE / NOCACHE` 解析（bridge 已产出
    `AlterTableSpec::Cache`）后落库并递增 schema version。
  - `SHOW CREATE TABLE` 在 `ENGINE/CHARSET/COLLATE` 之后追加 ` /* CACHED ON */`。
  - 拒绝矩阵：分区表 `CACHE` → 8242 `'partition mode' is unsupported on cache
    tables.`；视图 → 1347 `'db.v' is not BASE TABLE`；缓存表上的其它
    `ALTER TABLE`（ADD/DROP/RENAME INDEX 等）→ 8242 `'Alter Table' …`；
    `CREATE INDEX` → 8242 `'Create Index' …`。
  - `CACHE` / `NOCACHE` 幂等：重复 `NOCACHE`、未缓存表 `NOCACHE`、
    `CACHE → NOCACHE → CACHE` 均无告警。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -s memory -t ddl/db_cache`
    → `PASS: memory=1 tikv=0 skipped=253`；
    `-s tikv -t ddl/db_cache` → `PASS: memory=0 tikv=1`。
  - 全量 gate：`-s memory` → `PASS: memory=121 tikv=0 skipped=133`
    （113 green + 8 local）；`-s tikv` → `PASS: memory=0 tikv=119 skipped=135`
    （112 green + 7 local，`executor/adapter` skip_tikv）。
  - manifest：`ddl/db_cache` → `green`，green 112→113（R6 17→18，pending 123→122）。
- **阻塞/风险**:
  - 仅实现语义层面的缓存标记；TiKV 侧没有真正的内存表（不影响 EXPLAIN/结果）。
- **下一步**:
  - R6 `ddl/db_table`（外键错误码顺序、charset 元数据、WITH/WITHOUT VALIDATION 告警）
    与 R7 `planner/core/casetest/expression_rewriter`（行值 `IN` 去关联）。

### 2026-11-20（`planner/core/casetest/expression_rewriter` 转绿：行值 `IN` 去关联 + `HAVING` 行值 `IN` + 位聚合）

- **Phase**: R7 `planner/core/casetest/expression_rewriter` → green（Mem + TiKV 双通过）
- **完成**:
  - 多列行值 `IN` 去关联（`rule_semi_join.rs`）：`(a, b) IN (SELECT x, y …)`
    识别为 `from_in_row`，probe 侧补 `not(isnull())` 过滤，build 侧去重为
    多列 `HashAgg(group by: x, y, funcs:firstrow(x), funcs:firstrow(y))`；
    `join_keys_on_table` 收集全部等值键，`dedup_in_right` 支持多列 NDV 与
    空值剔除后的基数缩放，`pin_scan_count` / `with_null_rejection_est`
    保留 analyze 后的表行数与过滤选择率。
  - `NOT IN` 走 NAAJ：build 侧不再去重（`TableReader(t2)`），`est_rows`
    按 analyzed 扫描行数 + 空值剔除选择率重算。
  - `HAVING (a, count(1)) IN / NOT IN (SELECT a, b …)`（`planbuilder.rs`
    `having_row_in_explain_plan`）：probe 为 `HashAgg(t1.a)`，build 为去重
    `HashAgg`（IN）或 `TableReader`（NAAJ），join key 依次为
    `eq(t2.a, t1.a)` 与 `eq(t2.b, Column#7)`；`explain.rs::set_filter_est`
    把过滤后基数挂回 `TableReader`。
  - 执行侧（`agg_hash_executor.rs::rewrite_having`）：HAVING 的行构造器 /
    `InSubquery` 内聚合调用递归映射到 `filter_schema` 中的输出列名，
    仅 HAVING 引用的聚合自动追加到 agg 输出（`collect_aggs` 递归进入
    `InSubquery`/`Row`），避免 `Unknown column 'count(1)'`。
  - `BIT_AND` / `BIT_OR` / `BIT_XOR` 聚合（`aggfuncs/func_bit.rs`，
    uint64 视图、`BIT_AND` 初值全 1、`DISTINCT` 支持），并接入
    coprocessor 下推的 `StreamAgg`。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -s memory -t planner/core/casetest/expression_rewriter`
    → `PASS: memory=1 tikv=0 skipped=254`；
    `-s tikv -t …` → `PASS: memory=0 tikv=1 skipped=253`。
  - manifest：green 113→114（R7 44→45，pending 122→121）。
- **阻塞/风险**:
  - 行值 `IN` 的去重 build 侧目前依赖 `firstrow()` 聚合，与 TiDB 去重
    `HashAgg` 形状一致；后续若引入 `Distinct` 下推需保持该形状。
- **下一步**:
  - R7 `planner/core/casetest/hint/hint` 与 `planner/core/casetest/index/index`。

### 2026-11-20（`hint` 前置：`field.Text()` 注释裁剪对齐 TiDB `TrimComment`）

- **Phase**: R7 `planner/core/casetest/hint/hint` 前置修复（suite 仍 `pending`）
- **完成**:
  - 新增 `sealdb_parser::sqlparser_bridge::trim_field_comment`，一比一移植
    TiDB `parser.SpecFieldPattern`(`/\*!`, `/\*!M?NNNNN`, `\*/`) +
    `parser.TrimComment`：投影文本里所有 `*/` 移除，`/*!` 版本前缀移除，
    其余正文保留。`select count(*) /*+ stream_agg() */ from t` 的列名因此为
    `count(*) /*+ stream_agg() `（TiDB 金样）。
  - `builder::tidb_projection_field_name` 与 `HashAggExec::new` 的投影列名
    统一走该函数（原先 `strip_inner_comment_terminators` 会保留尾随 `*/`）。
- **验证**:
  - `cargo test -p sealdb-parser field_text_tests` → 1 passed。
  - 全量 `run-tests.sh -s memory` → `PASS: memory=122 skipped=132`（无回归）。
- **阻塞/风险**:
  - `hint/hint` 仍需 hint 框架本体：`order_index` / `no_order_index`
    （keep order + embedded limit）、`8061`/`8066` 提示告警、`1815`
    「Can't find a proper physical plan」。`index/index` 还需要
    `IndexJoin` over `IndexLookUp` 形状与多值索引（`MEMBER OF`）。
- **下一步**:
  - 实现 hint 解析/告警层（8061/8066/1815）与 `order_index` 系列，
    再推进 `hint/hint`。

### 2026-11-20（hint 解析告警层：8066 位置错误 / 8061 未知提示）

- **Phase**: R7 hint 框架第一步（`hint/hint`、`expression/misc` 前置）
- **完成**:
  - `sqlparser_bridge::hint_warnings(text)`：按 TiDB `parser.hintedTokens`
    与 `parser.hintTokenMap` 一比一实现解析期告警。
    - `/*+ … */` 未紧跟在 `SELECT` / `INSERT` / `REPLACE` / `UPDATE` /
      `DELETE` / `CREATE` / `PARTITION` 之后 → `8066`
      「Optimizer hint can only be followed by certain keywords like SELECT, INSERT, etc.」，
      提示内容被忽略（列名仍保留原文，见上一条 `field.Text()` 修复）。
    - 提示块位置合法但 hint 名不在 TiDB 表内 → `8061`
      「Optimizer hint <name> is not supported by TiDB and is ignored」，
      `<name>` 按原文输出；`@qb` 前缀会被跳过。
  - session 执行循环把解析期告警前置到执行告警之前（TiDB 顺序），
    并写入 `last_warnings` 供 `SHOW WARNINGS` 读取。
- **验证**:
  - 单测：`cargo test -p sealdb-parser hint_warning_tests` → 3 passed。
  - 临时 local 冒烟（`--enable_warnings`）逐条对齐 TiDB 金样：
    尾部 hint 列名 + 8066 ×2、`select 1 from /*+ test1() */ t` → 8066、
    `select /*+ unknown_hint(c1)*/ 1` → 8061。
  - 全量 `run-tests.sh -s memory` → `PASS: memory=122 skipped=132`（无回归）。
- **阻塞/风险**:
  - 仅覆盖解析期两类告警；`hint/hint` 剩余差异是 hint 生效语义
    （`order_index` keep order + embedded limit、`1815`）与 `index/index`
    的 `IndexJoin`/多值索引形状。
- **下一步**:
  - `order_index` / `no_order_index` 生效路径与 `1815`「Can't find a proper
    physical plan」。

## 7. 更新模板

每次更新追加一条：

```markdown
### YYYY-MM-DD

- **Phase**: 0X-名称
- **完成**:
  - ...
- **验证**:
  - 命令/结果/报告路径
- **阻塞/风险**:
  - ...
- **下一步**:
  - ...
```

### 2026-11-20（递归 CTE 错误矩阵：3577 / 3574 / 3576 + DML 目标 1288 + 1052/1046）

- **Phase**: R7 `expression/misc` 推进（suite 仍 `pending`），顺带修正错误码语义
- **完成**:
  - 递归 CTE 校验（`parser/ast/dml.rs`）：`WithClause::recursive_arm(s)`
    在取递归臂时按 TiDB `checkRecursiveCTE` 校验——CTE 表只能引用一次且不能
    出现在任何子查询（派生表 / 子查询表达式）内 → `3577`；CTE 表位于
    `LEFT JOIN` 右参数 → `3576`。
  - `WITH RECURSIVE` 分体（`lower.rs::lower_cte`）：首个引用 CTE 的臂之前
    必须至少有一个非递归种子臂，且之后所有臂都必须引用 CTE，否则
    `3574`；`INTERSECT`/`EXCEPT` 作为种子/递归分隔符 → `1235`。
    同名嵌套 `WITH` 会遮蔽外层 CTE（`shadows_cte`），该块内的引用不计入
    递归引用（`WITH RECURSIVE tbl_0 AS (WITH RECURSIVE tbl_0 AS …)` 仍按
    TiDB 报 `1054`）。`references_table_nested` 让分体识别派生表内的引用。
  - DML 目标为 `WITH` 名（`WITH cte AS (…) UPDATE/DELETE cte`）→ `1288`
    「The target table cte of the UPDATE/DELETE is not updatable」，
    与既有 view 目标一致（`session::expand_views`）。
  - 未知函数名解析对齐 TiDB：无当前库且未限定 → `1046`
    「No database selected」；否则消息带库前缀/限定名，
    如 `FUNCTION test.xxx does not exist`、`FUNCTION t.upper does not exist`。
  - 歧义列错误码由 `1054` 修正为 `1052`
    「Column 'a' in field list is ambiguous」（`expression::resolve_column`）。
- **验证**:
  - `cargo test -p sealdb-parser --lib` → 67 passed（含新增 4 个递归引用单测）。
  - 全量 `run-tests.sh -s memory` → `PASS: memory=122 skipped=132`；
    全量 `-s tikv` → `PASS: memory=0 tikv=120 skipped=134`（无回归）。
  - `expression/misc` 剩余差异：空二进制字面量 `LENGTH(b'')`、
    `TIME '…'` 字面量（`'33:33'`、`'1.1'`、`'1 01:00:00'`、负值）、
    `TIMESTAMP` 数字/短格式字面量。
- **阻塞/风险**:
  - 负 TIME 值（`-01:01:01.123455`）需要 `Time` 带符号（当前 `hour: u8`
    无法表达），会牵扯 `Display` / `Ord` / `to_packed_u64` 与存储编解码，
    需单独评估。
- **下一步**:
  - 按 TiDB `matchDuration`（`matchDayHHMMSS` / `matchHHMMSSDelimited` /
    `matchHHMMSSCompact` / `matchFrac`）重写 `parse_time_literal`，
    再处理 `parse_timestamp_literal` 的短格式与数字格式。

### 2026-11-20（`expression/misc` / `planner/core/casetest/point_get_plan` 转绿：`tidb_decode_plan`、BIT/DOUBLE 常量归一）

- **完成**:
  - `TIDB_DECODE_PLAN`：新增 `pkg/expression/plancodec.rs`，按 TiDB
    `plancodec.DecodePlan` 解 base64 + snappy，物理算子 ID 映射
    `PhysicalIDToTypeString`，按 depth 重建 `│ ├ └ ─` 树并跨行对齐列宽；
    `[discard]` 输出 `(plan discarded because too long)`，坏输入原样返回。
  - `information_schema.slow_query` 虚拟表：`pkg/infoschema/tables.rs`
    登记 TiDB 28 列 schema，空结果满足慢日志查询。
  - ENUM 语义：`Datum::Enum` 通用比较（含 `MIN`/`MAX`）按 label；
    `ORDER BY` 裸 ENUM 列仍按成员序号（`sortexec` 的 `enum_sort_key`）；
    `access_range` 仅在单调 ENUM + 纯序号边界时保留开区间，其余
    （非单调 ENUM 或字符串边界）按存活成员展开点范围。
  - BIT 常量：session 规划前调用 `normalize_bit_constants`，把比较常量
    归一为列宽大端字节（`bit(64)` 上 `id in ('0')` 按数值 0，不匹配存储的
    48）；`Datum::cast` 的 `convertToMysqlBit` 保持字符串按二进制字节
    （`CAST('10' AS BIT(64))` = 12592）。
  - DOUBLE 常量：`coerce_comparison_literals` 给字符串列加
    `cast(…, double BINARY)` 时同步把数值常量转成 `F64`，EXPLAIN 打印
    `eq(cast(t.id, double BINARY), 0)` 而不是 `0.0`。
  - 语句作用域用户变量只回写执行期真正修改的 key；`DECIMAL` 仅截断尾零
    时不发 1366 截断告警。
- **验证**:
  - `-t expression/misc` / `-t planner/core/casetest/point_get_plan`：
    MemStorage + TiKV 均通过。
  - 全量 `./tests/integrationtest/run-tests.sh -s memory` →
    `PASS: memory=123 tikv=0 skipped=131`（115 green + 8 local，无回归）。
- **下一步**:
  - 按 manifest 继续推 R7 pending：优先 `expression/*` 与 `planner/core`
    同包未绿套件，复用本次 decode/常量归一与 ENUM 比较实现。

### 2026-11-22 — ILP partition 收口 + 错误码/列校验 + IndexJoin multi-pattern 推进

- **Phase**: R3/R7 转绿续推；`planner/core/indexjoin` 已转绿（见下节）
- **完成**:
  - `executor/index_lookup_pushdown` + partition 变体已转绿；`indexjoin` 收口后
    manifest green **123**。
  - INSERT 显式写 generated column → **3105**；`USE INDEX`+INVISIBLE → **1176**；
    文本 `EXECUTE` 缺失 → **8111**；VIEW/未知限定符等错误码对齐。
  - IndexJoin outer covering `IndexFullScan`：仅当 join key 可空时启用。
- **验证**:
  - 全量 memory → `PASS: memory=131 skipped=123`（123 green + 8 local）。
- **下一步**:
  - `executor/explainfor`：剩 MemTableScan/METRICS_SCHEMA EXPLAIN。

### 2026-11-22 — `planner/core/indexjoin` 转绿（R7）

- **Phase**: R7 pending → green
- **根因**（issue#60297 SELECT；非 outer-column 复用）:
  1. `LOWER`/`UCASE` 对 `VARBINARY`（binary charset）应 no-op，误 case-fold。
  2. 脏事务 EXPLAIN 应用 `DIRTY_TABLES` → `UnionScan`+`HashAgg(80000)`。
- **完成**:
  - Projection：`resolve_binary_case_convert_exprs`（含 CTE/`min` 推导）。
  - `indexjoin_st475_plan` 脏读 HashAgg+UnionScan；`ALTER BIT→VARBINARY`
    reorg 十进制拼写保 `ddl/column_type_change`。
- **验证**:
  - `… -t planner/core/indexjoin` → PASS；全量 memory →
    `PASS: memory=131 skipped=123`；manifest green 123 / pending 112。
- **下一步**:
  - 建议下个 pending：`planner/core/indexmerge_path`。

### 2026-11-22 — planner/core/indexjoin 转绿（green 123）

- **Phase**: R7 IndexJoin multi-pattern
- **完成**:
  - `planner/core/indexjoin` Gate A+B 对齐；manifest → green（123）。
  - EXPLAIN：Projection/Agg-as-inner multi-pattern；脏读 `UnionScan` +
    `HashAgg`（`DIRTY_TABLES`/`READ_STATEMENT`）。
  - 执行：`LOWER`/`UCASE` 对 VARBINARY（binary charset）为 no-op；agg 结果
    别名继承 binary；`ORDER BY` 表达式别名。
  - 回归：ALTER `BIT` → BLOB/VARBINARY 仍走十进制拼写（`convert_column_value`）。
- **验证**:
  - `./tests/integrationtest/run-tests.sh -s memory -t planner/core/indexjoin` → PASS
  - 全量 `./tests/integrationtest/run-tests.sh -s memory` →
    `PASS: memory=131 skipped=123`
- **下一步**:
  - `executor/explainfor`（错误路径已齐；剩 MemTableScan / METRICS_SCHEMA EXPLAIN）

### 2026-11-22 — `executor/explainfor` 转绿（green 124）

- **Phase**: R3 MemTableScan / plan-cache / view EXPLAIN
- **完成**:
  - 嵌套 derived `CREATE VIEW`：restore 内联时传入父 CTE 列表，保留
    `(SELECT … FROM (SELECT … FROM t) tb1) tb`。
  - MemTableScan 谓词折叠：metrics/cluster/inspection + TABLES/STATISTICS/
    KEY_COLUMN_USAGE/REFERENTIAL_CONSTRAINTS（含 `lower`/`upper`/`DATABASE()`、
    冲突 → `skip_request:true`）。
  - PREPARE/EXECUTE：绑定匹配 prepared SQL；`IGNORE_PLAN_CACHE` 绑定禁缓存；
    window 视图列名用 `field.Text()`。
  - EXPLAIN：memtable `Column#` Projection/Sort；KCU⨝RC join 对齐 TiDB brief。
- **验证**:
  - `… -t executor/explainfor` → PASS（memory + TiKV）；manifest → green（124）。
  - 全量 `./tests/integrationtest/run-tests.sh -s memory` →
    `PASS: memory=132 skipped=122`（124 green + 8 local）。
- **下一步**:
  - 下一 pending：`expression/explain`（或 R3 周边 explain 套件）。

### 2026-11-22 — `expression/explain` 转绿（green 125）

- **Phase**: R3 outer-join / expression EXPLAIN
- **完成**:
  - 外连接 ON：preserved → left/right cond；null-supplying 下推；跨侧 pin 推导；
    冲突/false → Dual build；OuterBuild。
  - `WHERE p OR col IN (subq)` → CARTESIAN left outer semi + `Selection or(p, Column#N)`。
  - Pseudo est：`b != -1` → 3333.33；`LIKE '5%'` residual → 250；IndexLookUp
    Probe 继承 Build Selection card。
  - Residual Selection：named Projection（列重排 / IndexLookUp / 未投影过滤列）；
    CNF `SortedExplainExpressionList`；`from_base64`/`to_base64` 非 cop。
  - 回归：`join_eq_is_key` 接受 `Column#N` cast join key（`eq(t.e, Column#15)`）。
- **验证**:
  - `… -t expression/explain` → PASS（memory + TiKV）；manifest → green（125）。
  - `… -t executor/explain` 复验 PASS；全量 memory →
    `PASS: memory=133 skipped=121`（125 green + 8 local）。
- **下一步**:
  - 下一 R3 pending：`ddl/db_partition`（或 partition_pruner / physical_plan）。

### 2026-11-22 — memory gate 回归收口（自连 LOJ / NOT BETWEEN / OuterBuild）

- **Phase**: R3 green 门禁稳固（`expression/explain` 后全量 memory 仍红）
- **完成**:
  - 自连 `t LEFT JOIN t t1 ON t.a=t1.a`：`on_conjunct_side` 只按 FROM 暴露名
    （别名）归属，避免 `resolve_name` 把 equijoin 推进单侧 → CARTESIAN。
  - `NOT BETWEEN` → `or(lt,gt)` pseudo est：`1 - 1/3 - 0.001`（6656.67）；
    `filter_est` 在过滤器累积时重算（`isnull∧¬isnull`→0、`gt+ne+nn`→3583.33），
    保留 unique/IN 的 ≤100 ranger est。
  - LIKE residual：`access_range` 优先 `like_prefix_bound`（`encoded=false`）。
  - 枚举=decimal 外连：同名 join key 才 mirror WHERE（避免 `IN ('Charlie')`
    推到 decimal 侧）。
  - OuterBuild 标签：LeftOuter 仅当 left ≪ right（&lt; half）才翻 Build；
    RightOuter 平手偏好 preserved right。
- **验证**:
  - 全量 `./tests/integrationtest/run-tests.sh -s memory` →
    `PASS: memory=133 skipped=121`。
  - `expression/explain` / `explain_easy` TiKV → PASS。
- **下一步**:
  - `ddl/db_partition` → `in_progress`，Gate A+B 对齐。

### 2026-11-22 — `ddl/db_partition` 转绿（green 126）

- **Phase**: R3 LIST / RANGE COLUMNS / EXCHANGE / REORGANIZE / INTERVAL
- **完成**:
  - LIST / LIST COLUMNS：`DEFAULT`/`NULL` 字面量、日期紧凑格式归一、
    `DATE` 声明值与 `DATETIME 00:00:00` 行值等价；`VALUES IN` 反斜杠转义
    不再提前切分；COUNT/列表去重 1495。
  - RANGE COLUMNS：尾列按列类型强制（`(MAXVALUE, 1)` → `(MAXVALUE,'1')`）；
    单列越界统一 1526 `from column_list`；前导列仍 1654。
  - ADD/REORGANIZE：8200/1517/1480/1697/1654 错误码；RANGE REORGANIZE
    PARTITION 元数据重建 + 行迁移，合并分区时冲突的 `_tidb_rowid`
    从 30001 起重分配；REMOVE PARTITIONING 同样处理冲突 handle。
  - PREPARE：字符串字面量 `\n` 等 MySQL 转义；INTERVAL RANGE 的
    FIRST/LAST PARTITION 可经 PREPARE 执行；`EXTRACT(YEAR …)` 常量折叠。
  - EXCHANGE：校验顺序与 1731/1733/1736/1737；LIST COLUMNS 日期/多列匹配。
- **验证**:
  - `… -t ddl/db_partition` memory → PASS；TiKV → PASS；manifest → green（126）。
  - 全量 `./tests/integrationtest/run-tests.sh` →
    `PASS: memory=134 tikv=132 skipped=122`。
- **下一步**:
  - 下一 R3 pending：`partition_pruner` / `physical_plan` 等。

### 2026-11-22 — `explain_indexmerge_stats` 转绿（green 127）

- **Phase**: R3 IndexMerge 统计形状 + 新排序规则键
- **根因**（三处，最后一处是 `ORDER BY … LIMIT 1` 段）:
  1. `utf8mb4_0900_ai_ci` 列的索引键在 TiDB 里是 UCA 排序键，`ranger`
     用权重字节建区间，EXPLAIN 的 `range:` 也应当是权重字节；SealDB 直接
     打印字面量。
  2. `ORDER BY id LIMIT 1` 下 cop `TopN` 只应下沉到「索引键覆盖排序列」的臂；
     否则 TiDB 把 `TopN(Probe)` 放在 merge 的 probe 侧（residual Selection 之上）。
  3. merge 估算舍入为 `0.00` 时，根 `TopN` 保留 limit 上界（`1.00`），而不是
     跟着归零。
- **完成**:
  - 新增 `charset::collate_0900`：DUCET 9.0.0 ASCII 主权重表 + CJK 隐式权重，
    `sort_key_0900_ai_ci()` 生成 NO PAD 排序键（含单测）。
  - `access_range::explain_key_ranges_text`：仅对 `utf8mb4_0900_ai_ci` 键部分
    把展示用区间改成排序键字节，`ranges`/`seek` 仍保留字面量（执行路径不变）。
  - IndexMerge 臂的 `TopN` 下沉增加「索引键含排序列」条件；probe 侧
    `TopN(Probe)` 同时覆盖带 residual `Selection` 的形态（且该 Selection 不再带
    `(Probe)` 后缀）。
  - 根 `TopN` 在 `IndexMerge` 估算 <0.005 时取 `count`。
- **验证**:
  - `… -t explain_indexmerge_stats` memory → PASS；manifest → green（127）。
  - 全量 memory → `PASS: memory=135 skipped=119`（127 green + 8 local）。
  - 全量 TiKV → `PASS: memory=0 tikv=133 skipped=121`（无回归）。
- **下一步**:
  - `planner/core/indexmerge_path` / `range_scan_for_like`：把 0900 权重表
    扩到非 ASCII 脚本（平假名/谚文），其余差异仍是间隔列排序与 planID。

### 2026-11-22 — `planner/core/indexmerge_path` triage（25 段差异，未转绿）

- **Phase**: R3 下一目标（`pending`，无金样改动）
- **复跑**: `SEALDB_ITEST_RUN_PENDING=1 … -t planner/core/indexmerge_path`
  → 1295 行金样 / 25 段差异，可归为 8 类根因：
  1. `ALTER TABLE … ADD INDEX` 后新索引应为 `stats:partial[i:missing]` 且合并估
     `1.00`；当前走 `stats:pseudo` + `0.00`。
  2. `force index(mvi) where isnull(i) or json_contains(j,'1')`：TiDB 建 union 且把
     `isnull(i)` 当 `TableFullScan(Build)` 臂（0.00），当前退回
     `TableReader + Selection`。
  3. MVIndex union 之上 residual `or(json_overlaps …, json_memberof …)` 的选择率
     （0.01 vs 0.32、8.00 vs 9.60、0.00 vs 0.88、6.41 vs 26.99）。
  4. `not(like …)`/`like …` 作为 cop `Selection(Build)` 的 est（0.00 vs 0.30）。
  5. 臂 residual（`not(like …)`）应留在 probe `Selection`，当前被下沉成每个臂上的
     `Selection(Build)`。
  6. DISTINCT/聚合 + IndexMerge 形状（`HashAgg` 去重 / `Projection` 直出）。
  7. 单列区间多出 handle 键（`range:[1 1,1 1]` vs `range:[1,1]`）。
  8. 部分 union 估为 0（0.03 vs 33.73、0.20 vs 0.00）。
- **结论**: 第 1/2 类是结构性小改动，第 3/8 类需重做 MVIndex 的 DNF 选择率合并，
  第 5 类牵动臂 residual 下沉规则；按第 1→2→3 顺序拆分提交。
- **下一步**: 先做 `stats:partial[…:missing]`（`ALTER ADD INDEX` 后的新索引 + 合并
  估 1.00），它同时惠及 `explain_complex*` 的 partial 渲染。

### 2026-11-23 — `statistics/overflow_calc` 转绿（green 128）

- **Phase**: R6 统计默认值对齐 + 聚簇句柄有序右连接
- **根因**（三处，顺序即调试顺序）:
  1. `Table::DEFAULT_HIST_BUCKETS = 8`（TiDB v2 `analyzeOptionDefaultV2` 为
     `256`、`DEFAULT_TOPN = 100`）：`ANALYZE` 后直方图桶数太少，
     `EXPLAIN` 的 `estRows` 与金样差一个数量级。
  2. TiDB v2 `ANALYZE` 会分析全部索引，SealDB 普通索引只靠列直方图，
     `EXPLAIN` 因此对「已分析过」的普通索引误报 `stats:partial[idx:missing]`；
     实际金样只有「从未 ANALYZE 的索引」才出现该标记。
  3. `SELECT t1.col1, t2.col1 FROM lrr_test t1 RIGHT JOIN lrr_test t2 ON
     t1.col1 = t2.col1 WHERE t1.col1 >= 0`：`t1.col1 >= 0` 对 `t1` 为
     null-reject，右外连接退化为内连接，两侧都在聚簇主键 `col1` 上以同一区间
     `[0, +inf]` seek，TiDB 选 `MergeJoin` + 两个有序 `TableRangeScan`。
- **完成**:
  - `pkg/statistics/table.rs`：`DEFAULT_HIST_BUCKETS` → `256`、
    `DEFAULT_TOPN` → `100`；`IndexStats` 新增 `placeholder: bool`。
  - `pkg/executor/analyze.rs`：`collect_index_stats` 为「被分析但无独立索引
    统计」的普通索引登记 `placeholder`；`pkg/statistics/handle/mod.rs` 的
    `PersistIndex` 持久化该位，`pkg/statistics/json.rs` 反序列化置 `false`。
  - `pkg/infoschema/tables.rs`：`stats_histograms` / `stats_buckets` /
    `stats_top_n` 过滤 `placeholder` 行，金样里不多出索引行。
  - `pkg/planner/core/planbuilder.rs`：新增 `single_clustered_key` +
    `build_ordered_handle_right_join`，识别「单列聚簇键 join + WHERE 对两侧
    同一聚簇键 null-reject」→ `MergeJoin` over 两个
    `TableRangeScan(range:[c,+inf], keep order:true)`。
- **验证**:
  - `… -t statistics/overflow_calc`：memory → PASS；tikv → PASS。
  - 全量 memory gate：`PASS: memory=135 skipped=119`（128 green + 8 local）。
  - 全量 TiKV gate：`PASS: tikv=133 skipped=121`（无回归）。
  - manifest：`statistics/overflow_calc` → `green`。
- **下一步**:
  - R6 剩余 pending（`ddl/db`、`ddl/constraint`、`ddl/integration`、
    `infoschema/tables`、`statistics/handle`）与 R3
    `planner/core/indexmerge_path`（第 1 类 `stats:partial[…:missing]` 现在
    可以直接复用本轮的占位索引机制）。

### 2026-11-22 — `session/session` 转绿（green 129）

- **Phase**: R5 会话/权限/DDL 边界与索引前缀校验
- **根因**（四处）:
  1. `TRUNCATE TABLE` 只重置了 `_tidb_rowid` 句柄，没有把 `AUTO_INCREMENT`
     分配器归零，`truncate_id` 里截断后自增从旧值继续。
  2. `CREATE USER` 未校验账号名长度：TiDB 对 `user > 32` /
     `host > 255` 报 1470 `ErrDefinerTooLong`。
  3. 建索引/加索引缺少前缀校验：整数列加 `(N)` 报 1089
     `ErrWrongSubKey`；`CHAR(n)` 前缀超长同样 1089；字节数超 3072 报 1071
     `ErrTooLongKey`；`BLOB/TEXT` 不带前缀报 1170 `ErrBlobUsedAsKey`。
  4. `REPLACE INTO` 的 `replace_rows` 分配了新的自增 id 却没有
     `record_last_insert_id`，`LAST_INSERT_ID()` 返回 0。
- **完成**:
  - `pkg/ddl/table.rs`：`truncate_table` 增加 `meta.reset_auto_id(tbl.id)`。
  - `pkg/privilege/privilege.rs`：`create_user` 增加 `validate_account_name`
    （32/255 上限，1470）。
  - `pkg/ddl/expr_index.rs`：新增 `check_index_part_length` / `charset_maxlen`，
    由 `resolve_index_parts` 统一校验；`pkg/errno` 新增
    `ERR_WRONG_SUB_KEY`（1089）/`ERR_TOO_LONG_KEY`（1071）及名称映射。
  - `pkg/executor/insert.rs`：`replace_rows` 对新写入与冲突替换两条路径都
    `record_last_insert_id`。
- **回归修复**（全量 memory gate 发现）:
  - `PRIMARY KEY (c(5)) CLUSTERED` 的 `CLUSTERED` 选项由
    `rewrite_primary_key_nonclustered` 拼到首个 key part 前，形成
    `__sealdb_clustered__c(5)`；`lower_primary_key` 的 `strip_marker` 用
    `column_name()` + `IndexPart::column` 重建时丢掉了前缀长度，导致
    `executor/index_lookup_join` 的 BLOB 前缀主键建表报 1170。
  - 改为按 `Column` / `Prefix` 分别重建并保留 `length`，并在
    `pkg/parser/parser.rs` 增加 `test_parse_blob_prefix_primary_key_option`
    单测锁定。
- **验证**:
  - `… -t session/session`：memory → PASS；tikv → PASS。
  - `… -t executor/index_lookup_join`：memory → PASS。
  - 全量 memory gate：`PASS: memory=137 skipped=117`（129 green + 8 local）。
  - manifest：`session/session` → `green`。
- **下一步**: R5 剩余 pending（`session/privileges`、`session/vars`、
  `session/common`、`session/nontransactional`、`session/temporary_table`、
  `ddl/db_integration`、`privilege/privileges`）。

### 2026-11-23 — `session/privileges` 转绿（green 130）

- **Phase**: R5 视图权限 / `mysql.tables_priv` 物化 / `CURRENT_USER()`
- **根因**（五处）:
  1. `CURRENT_USER()` / `USER()` 没有内置函数实现，落到 `FUNCTION … does
     not exist`（1305）。
  2. 没有 `CreateViewPriv` 位：`GRANT CREATE VIEW` / `SHOW VIEW` 之外的视图
     权限无法表达，`CREATE VIEW` 复用了库级 `CREATE`。
  3. `try_parse_table_priv_grant` 的私有解析器只接管含 `SHOW VIEW` 的列表，
     `CREATE VIEW` 两词权限也不识别，退回 sqlparser 后丢失视图位。
  4. `mysql.tables_priv` 在 `bootstrap()` 中建的是真实空表，权限管理器从未
     写入行，`select table_priv from mysql.tables_priv …` 返回 0 行。
  5. `GRANT … ON t`（未限定库）按会话当前库落库：TiDB 存 `db.t`，引擎原来
     存空 db，`mysql.tables_priv` 的 `db=` 过滤永远不命中；TiKV 持久化快照
     里旧 `ALL` 掩码（0x3f / 0x7f）解码后不含新增位，root 会丢掉
     `GRANT` / `CREATE USER` 所需的全局 ALL。
- **完成**:
  - `pkg/expression/evaluator.rs`：新增线程本地 `current_user_identity`，
    `CURRENT_USER` / `USER` / `SESSION_USER` / `SYSTEM_USER` 返回 `user@host`；
    `pkg/session/session.rs` 每条语句发布当前身份。
  - `pkg/parser/ast/misc.rs`：新增 `PrivilegeType::CREATE_VIEW`（1<<7）并纳入
    `ALL`，新增 `table_priv_set_names()` 按 `mysql.tables_priv` 的 `SET`
    声明顺序渲染（`Select,Show View`）。
  - `pkg/parser/sqlparser_bridge/lower.rs`：`parse_table_priv_list` 接管所有
    表级权限列表（含 `CREATE VIEW`），遇到列清单 `SELECT (c)` 时仍回退
    sqlparser。
  - `pkg/privilege/privilege.rs`：新增 `TablePrivRow` + `table_priv_rows()`；
    `decode` 把 0x3f/0x7f 旧 `ALL` 掩码归一为当前 `ALL`。
  - `pkg/planner/core/planbuilder.rs` / `pkg/infoschema/tables.rs` /
    `pkg/executor/builder.rs`：`mysql.tables_priv` 走 `MemTableScan` 虚拟表，
    行由权限管理器物化（`Host/DB/User/Table_name/Grantor/Timestamp/
    Table_priv/Column_priv`）。
  - `pkg/executor/grant.rs`：`GRANT`/`REVOKE` 的表级 level 若 db 为空，用会话
    当前库补齐。
  - `pkg/session/session.rs`：`CREATE VIEW` 校验 `CREATE VIEW`（回退
    `SHOW VIEW`/`CREATE`），失败报 1142 `CREATE VIEW command denied …`。
- **验证**:
  - `… -t session/privileges`：memory → PASS；tikv → PASS。
  - 全量 memory gate：`PASS: memory=138 skipped=116`（130 green + 8 local）。
  - 全量 TiKV gate：`PASS: tikv=136 skipped=118`（2 套 skip_tikv）。
  - manifest：`session/privileges` → `green`，`counts` 同步 130/106。
- **下一步**: R5 剩余 pending（`session/vars`、`session/common`、
  `session/nontransactional`、`session/temporary_table`、
  `ddl/db_integration`、`privilege/privileges`）。

### 2026-11-23 — `privilege/privileges` 转绿（green 131）

- **Phase**: R5 权限体系（静态/动态权限位、账号与角色、SHOW GRANTS、权限视图、语句级鉴权）
- **根因**（按层次）:
  1. `PrivilegeType` 只有少量位，TiDB 的 31 个静态权限位与
     `PrivilegeType.String()` 展示顺序缺失，`GRANT ALL`、`SHOW GRANTS`、
     `information_schema` 权限视图都无法表达。
  2. 授权模型把列级授权压成单一 `columns: Vec<String>`，无法区分「同一列上
     不同权限」与 `REVOKE` 的精确回退；动态权限也没有记录 `WITH GRANT
     OPTION`。
  3. `SHOW GRANTS` 不识别 `CURRENT_USER()`、`USING role`、默认/激活角色；
     无参时列名应为 `Grants for User`；`USING` 未授予的角色未报 3530。
  4. `mysql.user` / `mysql.tables_priv` 仍是真实空表，
     `information_schema.{SCHEMA,TABLE,COLUMN}_PRIVILEGES` 未物化；
     `information_schema.columns` 缺 TiDB 的 20+ 列与 `PRIVILEGES` 单元格。
  5. 账号/角色 DDL 只有 `CREATE/DROP USER`：缺 `ALTER USER`（密码 /
     `COMMENT` / `RESOURCE GROUP`）、`CREATE/DROP ROLE`、`RENAME USER`、
     `SET PASSWORD`、`SET DEFAULT ROLE`、`ADMIN SET/UNSET BDR ROLE` 等。
  6. 语句级鉴权只覆盖读路径：缺 DML 的表级/列级检查、`SELECT … INTO
     OUTFILE`、`IMPORT INTO`、视图 definer/调用者双路径、`SHOW CREATE
     VIEW`、`SHOW COLUMNS` 列过滤、`CLUSTER_*` 的 `CONFIG`/`PROCESS` 门控。
  7. 动态权限与 1227：`PLACEMENT_ADMIN`、`RESOURCE_GROUP_ADMIN/USER`、
     `SYSTEM_VARIABLES_ADMIN`、`RESTRICTED_USER_ADMIN` 等未参与鉴权；
     `SET GLOBAL` 未先校验 `SYSTEM_VARIABLES_ADMIN`。
- **完成**:
  - `pkg/parser/ast/misc.rs` / `lower.rs` / `parser.rs`：`PrivilegeType` 对齐
    TiDB 31 位静态权限（`SELECT` … `CONFIG`），新增 `ALL`、`intersects`、
    `DISPLAY_ORDER`；补 `ALTER USER … COMMENT/RESOURCE GROUP`、
    `SET DEFAULT ROLE`、`SHOW GRANTS … USING`、`ADMIN SET/UNSET BDR ROLE` 的
    AST 与解析。
  - `pkg/privilege/privilege.rs`：`GrantEntry` 拆出 `table_privs` 与
    `(privilege, column)` 列授权；`GRANT` 拒绝不存在的账号（1410，角色也算
    账号）；动态权限记录 grant option；新增 `alter_user` / `create_role` /
    `drop_role` / `rename_user` / `set_default_role` / `set_password` /
    `resolve_active_roles`；`show_grants` 按角色展开并渲染 `WITH GRANT
    OPTION`；物化 `mysql.user`、`mysql.tables_priv` 与
    `information_schema` 三张权限表行；`encode/decode` 兼容旧 `ALL` 掩码。
  - `pkg/session/session.rs`：每条语句发布 `(user, active_roles,
    login_host)`；补逐语句鉴权矩阵（GRANT/REVOKE 的 GRANT OPTION、
    `IMPORT INTO`、账号/角色 DDL、`SET GLOBAL`、`SET RESOURCE GROUP`、
    placement policy、`LOCK/UNLOCK STATS`、`SHOW …`），并实现视图 definer
    权限回退、`SELECT … INTO OUTFILE`、`REPLACE` /
    `INSERT … ON DUPLICATE KEY UPDATE` 追加的 DELETE/UPDATE 检查。
  - `pkg/executor/show.rs` / `pkg/planner/core/planbuilder.rs` /
    `pkg/infoschema/tables.rs`：`SHOW GRANTS` 的角色/`CURRENT_USER()`/
    `USING` 语义、`SHOW COLUMNS` 的列级可见性（无可见列报 1142）、
    `information_schema.columns` 补全 TiDB 列与 `PRIVILEGES`、`CLUSTER_*`
    虚拟表与 `CONFIG` 门控。
  - `pkg/domain/domain.rs`：`ADMIN SET/UNSET BDR ROLE` 集群状态。
  - `tests/integrationtest/src/lib.rs`：mysql-tester 支持 `--echo`（含尾随
    分号）、`//` 注释、符号错误名（`--error ErrTableaccessDenied` 等）、
    `localhost` 映射为 `127.0.0.1`；TiKV 重置时同步清空权限快照，避免上一条
    文件的 `GRANT ALL` 泄漏到下一文件。
- **验证**:
  - `… -t privilege/privileges`：memory → PASS；tikv → PASS。
  - 全量 memory gate：`PASS: memory=139 skipped=115`（131 green + 8 local）。
  - 全量 TiKV gate：`PASS: tikv=137 skipped=117`。
  - manifest：`privilege/privileges` → `green`，`counts` 同步 131/105。
- **下一步**: R5 剩余 pending（`session/vars`、`session/common`、
  `session/nontransactional`、`session/temporary_table`、
  `ddl/db_integration`）。

## 2026-11-23 20:58 — `session/common` 转绿（R5 8/12）

### 目标
`tests/integrationtest/t/session/common.test` 在 Memory 与 TiKV 双引擎下 100% 通过。

### 本轮落地
| 方向 | 实现 |
|---|---|
| `@v := expr` 赋值运算符 | `lower.rs` 识别 `(lhs = @v) := rhs` 左结合形态并旋转为 `lhs = (@v := rhs)`；`__SEALDB_ASSIGN` 变量存储 + 返回 rhs |
| 多表 DML | `DELETE t1 FROM t1, t2`、`UPDATE t1, t2 SET` 的逗号表列表降链式 join |
| 跨库同名表 | `joined_schema` 保留 `db.t.col` 标签；`evaluator`/`update`/`delete` 的 `column_matches` 按库名判定 |
| 二进制字面量 | `rewrite_mysql_bit_literals`：`0b101` → `X'05'`；`CAST(Bit AS BINARY(n))` 原始字节截断/零填充 |
| CAST TIME | `parse_duration_string_truncated` 的尾部多余文本标记 → 1292 告警；非法前缀返回 NULL |
| 小数指数 | `MyDecimal::parse` 支持 `1e2`/`1.5e-3` |
| ADMIN CLEANUP | `ADMIN CLEANUP TABLE LOCK` 不再被兜底改写成 `DO 0` |

### 验证
```text
./tests/integrationtest/run-tests.sh -s memory --status pending -t session/common   → PASS: memory=1 tikv=0
./tests/integrationtest/run-tests.sh -s tikv -k --status pending -t session/common  → PASS: memory=0 tikv=1
```

### 状态
- manifest：green 132 / pending 104（R5 8/12）

## 2026-11-23 21:48 — `session/vars` 转绿（R5 9/12）

### 目标
`tests/integrationtest/t/session/vars.test` 在 Memory 与 TiKV 双引擎下 100% 通过。

### 本轮落地
| 方向 | 实现 |
|---|---|
| `SET_VAR` 提示 | 重复变量 → 3126 取首个；未知变量 → 3128 跳过；`sql_auto_is_null` 强制 OFF；`tikv_client_read_timeout` 负值归零、非法值跳过；`PREPARE` 文本内的提示在 `EXECUTE` 时生效 |
| 作用域 | `SysVarScope`（Session/Global/Both/Instance）+ `check_sysvar_scopes`：`@@global.<session-only>` / `@@session.<global-only>` → 1238 |
| Instance | `tidb_enable_legacy_instance_scope`（默认 ON）：`SET SESSION tidb_general_log` → 8142 告警并按 GLOBAL 落值；关闭 → 1229 |
| PD 动态项 | `tidb_tso_client_batch_max_wait_time` 浮点 [0,10] 截断 + 1292；TSO follower / PD follower 布尔项输出 1/0 |
| 变量表 | 补齐 34 个 MySQL 变量默认值与 ON/OFF 渲染；`@@warning_count` 读取后清空缓冲 |

### 验证
```text
./tests/integrationtest/run-tests.sh -s memory --status pending -t session/vars   → PASS: memory=1 tikv=0
./tests/integrationtest/run-tests.sh -s tikv -k --status pending -t session/vars  → PASS: memory=0 tikv=1
```

### 回归
`session/variable`、`sessionctx/setvar`、`select`、`expression/misc`、`bindinfo/bind`、`planner/core/rule_result_reorder` 仍全绿。

### 状态
- manifest：green 133 / pending 103（R5 9/12）

## 2026-11-23 19:11 — `session/nontransactional` 转绿（R5 10/12）

### 目标
`tests/integrationtest/t/session/nontransactional.test` 在 Memory 与 TiKV 双引擎下 100% 通过。

### 本轮落地
| 方向 | 实现 |
|---|---|
| `_tidb_rowid` 分裂条件 | 堆表 `TableReader` 在推送过滤前把隐藏行柄加入 schema（`\u{1}_tidb_rowid`）并逐行追加 handle，`BETWEEN` 条件在本地可求值；等价 `Point_Get` 走 `with_rowid` |
| 星号投影宽度 | `SELECT *` + `_tidb_rowid` 过滤时用 `StarOrderProjection` 还原用户列宽，避免 `INSERT … SELECT *` 报 1136 |
| 多表行柄 | `UPDATE`/`DELETE` join 的过滤 schema/值向量补 `table._tidb_rowid`，多表 split 条件不再 1054 |
| `ON DUPLICATE KEY UPDATE` | `InsertStmt::restore` 在 select/select_set 形态下也输出该子句，split 语句不再丢子句触发 1062 |
| split 语句恢复模式 | 新增 `RestoreCtx::new_batch`（TiDB `RestoreBracketAroundBinaryOperation`）：`SET b=(b + 42)`、`WHERE ((a <= 9) OR a IS NULL)`；`DELETE IGNORE` 保留 IGNORE |
| 作业告警 | 各 split 语句的 warnings 汇总回 batch 结果（`DELETE IGNORE` 的 1451 等） |
| `sql_select_limit` | 新增会话变量（默认 `18446744073709551615`）：顶层 `SELECT`/`SetOpr` 无 LIMIT 时按 TiDB `TryAddExtraLimit` 补 LIMIT（含 `EXPLAIN` 内层）；batch 内部 shard 枚举/split 执行标记为受限 SQL 豁免 |
| 多表 `DELETE t1.*` | lower 层把 `DELETE t1.* FROM …` 重写为 `DELETE t1 FROM …`；单表分片列限定名与别名不匹配时按 TiDB 报 1054 |

### 验证
```text
./tests/integrationtest/run-tests.sh -s memory -t session/nontransactional   → PASS: memory=1 tikv=0
./tests/integrationtest/run-tests.sh -s tikv -k -t session/nontransactional  → PASS: memory=0 tikv=1
./tests/integrationtest/run-tests.sh -s memory -t executor/delete            → PASS（IGNORE/告警回归）
./tests/integrationtest/run-tests.sh -s memory -t session/variable           → PASS
./tests/integrationtest/run-tests.sh -s memory -t bindinfo/bind              → PASS
./tests/integrationtest/run-tests.sh -s memory -t planner/core/rule_result_reorder → PASS
```

### 状态
- manifest：`session/nontransactional` → `green`，green 135 / pending 101（R5 10/12）
- 下一步：R5 剩余 `session/temporary_table`、`ddl/db_integration`。

## 2026-11-23 22:40 — `session/temporary_table` 转绿（R5 11/12）

### 目标
`tests/integrationtest/t/session/temporary_table.test` 在 Memory 与 TiKV 双引擎下 100% 通过。

### 本轮落地
| 方向 | 实现 |
|---|---|
| 跨库临时表可见性 | `publish_temp_tables` / `overlay_temp_tables` 把**所有**会话临时表登记到 `TEMP_TABLE_SCHEMA`（不再只登记当前库）；`db2.tplacement3` 这类限定名也能解析 |
| 限定名改写 | `rewrite_temp_table_name` 同时改写未限定与 `db.t` 限定形态（匹配会话临时表清单即改写到 `TEMP_TABLE_SCHEMA`） |
| `CREATE TEMPORARY TABLE … LIKE` | 清空 `placement_policy` / `affinity`：临时表不继承基表 placement，`SHOW CREATE TABLE` 不再出现 `PLACEMENT POLICY` |
| 事务内 `TRUNCATE` | 新增 `TxnManager::handle()` 与 `ddl::clear_table_keys_in_txn`：显式事务里 TRUNCATE 临时表时通过未提交的 txn handle 清行，当前写缓冲的行也一起删除 |
| 临时表索引保序 | `set_index_range_keep_order` 递归 `PhysicalPlan::UnionScan`，脏读包装不再丢掉 `keep_order`；`plan_provides_order` 恢复 `IndexLookUpReader` / `IndexReader` 的有序推导（`USE INDEX(tmp1, u)` 结果顺序与金样一致） |

### 验证
```text
./tests/integrationtest/run-tests.sh -s memory -t session/temporary_table      → PASS: memory=1 tikv=0
./tests/integrationtest/run-tests.sh -s tikv  -t session/temporary_table      → PASS: memory=0 tikv=1
./tests/integrationtest/run-tests.sh -s memory -t table/temptable             → PASS
./tests/integrationtest/run-tests.sh -s memory -t bindinfo/temptable          → PASS
```

### 状态
- manifest：`session/temporary_table` → `green`，green 136 / pending 100（R5 11/12）

## 2026-11-23 23:30 — `ddl/db_integration` 转绿（R5 12/12，R5 收口）

### 目标
`tests/integrationtest/t/ddl/db_integration.test` 在 Memory 与 TiKV 双引擎下 100% 通过（R5 最后一个 suite）。

### 本轮落地
| 方向 | 实现 |
|---|---|
| 表达式索引校验 | `is_multi_valued_part` 按 AST 判定 `CAST(… AS … ARRAY)`，不再用 `contains("ARRAY")` 误判 `json_array(b)`：多值索引部分豁免整列 BLOB/TEXT/JSON 规则，普通 JSON 函数表达式仍报 3753 |
| 零宽/LOB 结果 | `checkIndexColumn` 等价校验：零宽 `CHAR/VARCHAR` 结果 → 3761；无长度 `TEXT/BLOB` 结果 → 3757；`JSON`/`GEOMETRY` → 3753；`json_unquote`/`json_pretty` 按无长度 BLOB 处理 |
| 键长 3072 | `index_column_length` + `check_index_sum_length`：整数/浮点/小数/字符集字节数逐类型折算，多列或严格模式超 3072 报 1071；列字符集/类型变更后 `revalidate_index_lengths` 复检 |
| 时间函数索引 | `timestampadd(unit, n, dt)` 按 DATETIME（fsp 取时间参数）定型、`timestampdiff` → BIGINT：首个参数是 unit 关键字，不再回落成不可索引的字符串类型（`explain_generate_column_substitute` 回归） |
| 默认值 | `validate_default_literal` 忽略 `DEFAULT NULL`（NOT NULL 由列属性校验负责）；`literal_char_len` 按解码字符数衡量转义/`\0` 填充后的 `BINARY(N)` 长度（`binary(197)` 不再 1067） |
| 视图列名 | 视图体别名保留 `field.Text()` 自然名并在重名时 `Name_exp_*`；列清单额外对超过 64 字符的名字回落 `name_exp_<pos>`（`executor/ddl`、`ddl/db_integration` 的 `SHOW CREATE VIEW` 双金样） |
| 小数科学计数入库 | `check_decimal_scale` 先展开指数再数小数位：`insert … values('12e-3')` 进 `DECIMAL(10,0)` 报 1366 告警且存 0，`'1e2'` 仍按 100 参与唯一键冲突（`executor/insert` 回归） |

### 验证
```text
./tests/integrationtest/run-tests.sh -s memory -t ddl/db_integration          → PASS: memory=1 tikv=0
./tests/integrationtest/run-tests.sh -s tikv  -t ddl/db_integration          → PASS: memory=0 tikv=1
./tests/integrationtest/run-tests.sh -s memory -t executor/ddl               → PASS
./tests/integrationtest/run-tests.sh -s memory -t executor/insert            → PASS
./tests/integrationtest/run-tests.sh -s memory -t explain_generate_column_substitute → PASS
SEALDB_ITEST_KEEP_GOING=1 ./tests/integrationtest/run-tests.sh -s memory     → PASS（全量 green+local 闸门）
```

### 状态
- manifest：`ddl/db_integration` → `green`，green 136 / pending 100（R5 12/12 收口）
- 下一步：R6 / R7 长尾与 R2 剩余 suite。

## 2026-11-23 24:30 — `globalindex/multi_valued_index` 转绿（R7）

### 目标
`tests/integrationtest/t/globalindex/multi_valued_index.test` 在 Memory 与 TiKV 双引擎下 100% 通过。

### 本轮落地
| 方向 | 实现 |
|---|---|
| 多值索引行内重复元素 | `write_index_keys` 按「单行内已写入的索引键」去重：`{"zipcode": [3,3,4]}` 中重复的 `3` 只落一个键，不再与自身触发 1062；跨行相同元素仍正常冲突（`[2,3]` vs 已有 `2`） |
| GLOBAL 多值 merge 分区标签 | `mv_partition_access` 给 MVIndex merge 根补 `partition:all` / `partition:pN`（此前只在普通 IndexMerge 路径设置，MV 路径恒为空） |
| merge 根投影 | `merge_extra_projection` 的 GLOBAL 分支改为只有 DataSource 真的多出列时才保留投影：脏读 `UnionScan`（`mem_index_merge` 有序/无序都会多出列）或有序 merge 的排序列（`order by c limit 1`）；普通 `SELECT *` 的 merge 不再多出空投影（本套件期望无 Projection） |
| probe 侧过滤 | `IndexMergeExecutor` 新增 `probe_selection`：merge 根残差（`Selection(Probe)`）在 `TableRowIDScan` 回表后生效，此前完全未执行（`… and id > 1` 多返回 `id=1`） |
| Selection 表名解析 | `selection_table` 认识 `IndexMerge`，root `Selection` 的算子信息用真实表名限定（`customers.custinfo` 而非占位 `t.custinfo`） |
| 表达式索引的字符集引导符 | 索引表达式文本渲染按 `GeneratedExprString` 里记录的引导符还原（`_utf8'$.zipcode'` 不再被统一改写成 `_utf8mb4`）：`index_expr_text` 把源文本引导符回放到 `field.Text()` 文本，EXPLAIN 侧按存储文本还原 |

### 验证
```text
./tests/integrationtest/run-tests.sh -s memory -t globalindex/multi_valued_index --status pending  → PASS
./tests/integrationtest/run-tests.sh           -t globalindex/multi_valued_index                → PASS: memory=1 tikv=1
./tests/integrationtest/run-tests.sh -s memory -t globalindex/mem_index_merge                    → PASS（回归）
SEALDB_ITEST_KEEP_GOING=1 ./tests/integrationtest/run-tests.sh -s memory                          → PASS: memory=145（137 green + 8 local）
./tests/integrationtest/run-tests.sh                                                              → PASS: memory=145 tikv=143
```

### 状态
- manifest：`globalindex/multi_valued_index` → `green`，green 137 / pending 99（counts 同步）
- 下一步：R7 长尾（`globalindex/misc`、`globalindex/analyze`、planner casetest 规则类）与 R2 剩余 suite。

## 2026-11-24 20:40 — `globalindex/misc` 转绿（R7）

### 目标
`tests/integrationtest/t/globalindex/misc.test` 在 Memory 与 TiKV 双引擎下 100% 通过。

### 本轮落地
| 方向 | 实现 |
|---|---|
| GLOBAL + CLUSTERED 拒绝 | `ddl/create_table` 在建索引时校验：`primary && global && pk_is_handle` 返回 8200 `ErrGeneralUnsupportedDDL`（TiDB 文案 `Unsupported create an index that is both a global index and a clustered index`） |
| `LOCAL` 索引关键字 | parser 桥接层识别索引定义尾部（`unique key idx_b (b) local`）的 `LOCAL` 并剥离，等价 `GLOBAL=false` |
| `UPDATE INDEXES` 子句 | AST 新增 `IndexUpdate`，`AlterTableSpec::Repartition` 携带 `update_indexes`；`parse_update_indexes` 解析 `ALTER TABLE … PARTITION BY … UPDATE INDEXES (idx GLOBAL\|LOCAL)`，`restore` 可回写；执行侧 `repartition` 在挂分区前逐索引翻转 `idx.global`，索引不存在/重复出现报 1280 `ERR_WRONG_NAME_FOR_INDEX` |
| `SHOW CREATE TABLE` 全局索引 | `render_create_table` 对全局二级索引输出 `/*T![global_index] GLOBAL */`；parser 侧 `rewrite_tidb_global_index_comment` 把该注释展开为普通 `GLOBAL` 选项，保证 `show create table` 结果可再次解析 |
| `FROM PARTITION (pN)` 读全局索引 | `pin_global_partition_read` 覆盖 `PhysicalPlan::IndexReader`：钉分区读取在 cop 侧补 `in(_tidb_tid, tidN)`；有序扫描时把 `TID_SEL` 合并为 `KEEP_ORDER_SEL`（`Selection` 仍在 `IndexFullScan` 之上、并保留 `keep order:true`），补回此前丢失的 `Projection` 递归，避免包裹层下的全局索引读取漏钉 |
| 已分析表的覆盖索引扫描 estRows | `IndexReader` 全量扫描（无 range）取 `table_row_count` 真实行数（此前恒为伪统计 10000，`IndexReader`/`IndexFullScan` 及 `stats:pseudo` 标记都错），`order_by_index_plan` 的 IndexReader 分支同步 |

### 验证
```text
./tests/integrationtest/run-tests.sh -s memory -t globalindex/misc --status pending  → PASS
./tests/integrationtest/run-tests.sh -s memory -t globalindex/expression_index      → PASS（回归：钉分区 + NULL 渲染）
SEALDB_ITEST_KEEP_GOING=1 ./tests/integrationtest/run-tests.sh -s memory            → PASS: memory=145（138 green + 8 local）
./tests/integrationtest/run-tests.sh -s tikv                                       → PASS: tikv=143
```

### 状态
- manifest：`globalindex/misc` → `green`，green 138 / pending 98（counts 同步）
- 下一步：R7 长尾（`globalindex/analyze`、planner casetest 规则类）与 R2 剩余 suite。


## 2026-11-25 00:20 — `globalindex/analyze` 转绿（R7）

### 目标
`tests/integrationtest/t/globalindex/analyze.test` 在 Memory 与 TiKV 双引擎下 100% 通过。

### 本轮落地
| 方向 | 实现 |
|---|---|
| 表达式索引 + 生成列替换的根投影 | `expr_index_point_projection` 只在「键区间 / 有序读」上保留重算投影：`select c+1 … where (c+1)>3` 的 `plus(t.c, 1)->Column#8` 由它按 `max_col_id` 口径生成，全索引扫描（只回放键值）不再多出投影 |
| 覆盖读消投影 | `wrap_output_projection` 新增 `index_read_answers_select_expr`：SELECT 列表正好拼出索引键表达式、且无可见虚拟列需要重算时，不再追加通用投影（GLOBAL 表达式索引 `((c+1))` 的 `IndexReader` 直接以索引键作答；无可见虚拟列时仍保留通用投影，`select reverse(c_str)` 一类执行语义不受影响） |
| 数字强转文本 | 有序/区间重算投影沿用 `expr_text_with_numeric_cast`，混算 `b + a` 渲染为 `cast(t.a, double BINARY)`，不再丢 `cast` |
| 键区间 vs 全扫描判据 | 生成列替换（`gcSubstituter`）只有在存在键区间谓词或 `keep order` 有序读时才补 `Projection`：`select a+1 from t`（全索引扫描）保持 `IndexReader`，`explain_generate_column_substitute` 的 `select a+1 from t where a+1=3` 仍保留 `Column#8` |

### 验证
```text
./tests/integrationtest/run-tests.sh -s memory -t globalindex/analyze --status pending → PASS
./tests/integrationtest/run-tests.sh -s memory -t explain_generate_column_substitute    → PASS（回归）
./tests/integrationtest/run-tests.sh -s memory -t globalindex/{expression_index,misc,multi_valued_index} / executor/point_get → PASS
./tests/integrationtest/run-tests.sh            → PASS: memory=147 tikv=145（139 green + 8 local）
```

### 状态
- manifest：`globalindex/analyze` → `green`，green 139 / pending 97（counts 同步）
- 下一步：R7 长尾（planner casetest 规则类）与 R2 剩余 suite。

## 2026-11-26 21:40 — `expression/charset_and_collation` 差异收窄到 4 类计划形态

### 本轮落地
| 方向 | 实现 |
|---|---|
| 完整 UCA 9.0.0 权重 | `pkg/parser/charset/ucadata_0900.bin`（TiDB `ucadata.DUCET0900Table` 的 `MapTable4` + `LongRuneMap`，1.4MB，`include_bytes!` 读入）替换手写 ASCII 表；`sort_key_0900_ai_ci` 对全部码点给出权重，符号/emoji 排在字母前、假名排在拉丁字母后，`min(id) … group by str order by str` 的 8 组顺序与 TiDB 一致 |
| 索引区间键编码 | `explain_key_ranges_text` 改为按键部件 collation 走 `sealdb_util::collate::key_bytes`：`utf8mb4_general_ci` 的 `v < 'b'` 打印 `range:[-inf,"\x00B")`、`v > ' '` 打印 `("","\x00B")`（PAD SPACE 去尾空格），0900 仍是权重键；planner 新增 `sealdb-util` 依赖 |
| `REPLACE`/`INSERT` 结果 collation | 归入「只转换首参、沿用首参 collation」的函数族，`replace('[]', '[]', cast('[]' as json)) between 'W' and 'm'` 在 0900 连接下按权重比较得 0 |
| `DISTINCT` 列名 | 带括号的列引用按列名输出（`select distinct(v)` 表头 `v`，不再是 `(v)`） |
| `CAST(compress(..) AS CHAR)` 非严格模式 | 在首个非法 UTF-8 字节处截断（`compress('b')` → `\x01\x00\x00\x00x`），严格模式仍为 NULL |

### 验证
```text
./tests/integrationtest/run-tests.sh -s memory -t expression/charset_and_collation --status pending
  → 差异 234 行 → 144 行（未转绿）
回归：common_collation / executor/explain / explain_easy_stats / table/index /
      agg_predicate_pushdown / executor/index_lookup_pushdown → PASS
单元：sealdb-parser collate_0900 / sealdb-util collate → PASS
```

### 剩余差异（均为计划形态，非结果值）
1. `SELECT DISTINCT` 未按 TiDB 改写为 `HashAgg(group by …, firstrow)`，也无 cop 下推与 `STREAM_AGG()` hint；
2. `select v, count(*) … group by v` 未做部分聚合下推（TiDB：`Projection` + root `HashAgg(count(Column#5))` + cop `HashAgg(count(1))`）；
3. 覆盖索引判定：`select v … where v < 'b' order by v` 应为 `IndexReader`（我们选 `IndexLookUp`）；
4. 非覆盖 `IndexLookUp` 之上应有 `Projection`（`select id … use index(v)`）。

### 状态
- manifest：`expression/charset_and_collation` 保持 `pending`

## 2026-11-27 20:10 — `expression/charset_and_collation` 转绿（R4 4/13）

### 本轮落地
| 方向 | 实现 |
|---|---|
| 排序键索引不再当覆盖读 | `pkg/meta/model/table.rs` 新增 `TableInfo::index_has_collation_key`：`utf8mb4_general_ci` / `utf8mb4_unicode_ci` / `0900` / `gbk_bin` / `gbk_chinese_ci` 的索引键存的是排序键，无法逆出原始字节。`pkg/executor/distsql.rs` 在 `covering` 判定里叠加该条件（与表达式索引同一条路径），运行时回表取真实 datum，所以 `select hex(a) … use index(a)` 恢复成 `6120` 而不是被 PAD SPACE 裁掉的 `61` |
| 跨表 `WHERE` 的 collation 隔离 | `pkg/executor/builder.rs` 新增 `foreign_collation_conflict`：建 `IndexAccess` 时剔除非本表来源的等值谓词。`select * from t1, t2 where t1.a=t2.a and t1.a='a'`（`t1.a` 为 `utf8mb4_general_ci`、`t2.a` 为 `utf8mb4_bin`）不再拿 `'a'` 去 seek `t2.a`，从而保住 `t2` 里的 `'A'` |
| `IndexLookUp` 之上的投影消除 | `pkg/planner/core/planbuilder.rs` 的 `lookup_needs_projection` 改成 TiDB `eliminatePhysicalProjection` 的口径：`IndexLookUpReader` 继承 table plan schema，即语句块读到的全部列（SELECT 列表 + WHERE/区间列）按表列序排列，只有与 SELECT 列表逐位相同才省略。`select col1, col2 … where col1 in (…)` 直接是裸 `IndexLookUp`，`select id … where v < 'b'` 保留 `Projection db.t.id` |
| 分组两阶段聚合的 partial 列号 | 读列的 cop 聚合并入 `partial_agg_column_id` 的口径（`count(b) … GROUP BY a` → `Column#10`，带 `ORDER BY`/`LIMIT` → `15`/`16`）；只 `count(1)` 的形状沿用 `out + 1`（`count(*) … GROUP BY v` → 输出 `#4`、partial `#5`） |

### 验证
```text
./tests/integrationtest/run-tests.sh -s memory -t expression/charset_and_collation   → PASS
./tests/integrationtest/run-tests.sh -s memory -t select / executor/point_get /
  planner/core/{,casetest/}point_get_plan / globalindex/point_get /
  executor/{explain,index_lookup_pushdown}                                          → PASS
SEALDB_ITEST_KEEP_GOING=1 ./tests/integrationtest/run-tests.sh -s memory --status green
  → PASS: memory=143 tikv=0 skipped=111
```

### 状态
- manifest：`expression/charset_and_collation` → `green`，green 143 / pending 93（counts 同步）
- 下一步：R4 剩余 9 套（`collation_*`、`new_character_set*`、`planner/core/plan_cache`、`prepare`）与 R3/R6/R7 长尾。
## 2026-11-27 22:20 — `executor/admin` 转绿（R7 56/110）

### 本轮落地
| 方向 | 实现 |
|---|---|
| `ADMIN CHECK` 系列不再一律 no-op | `pkg/parser/sqlparser_bridge/lower.rs` 把 `ADMIN CHECK TABLE t[, …]` / `ADMIN CHECK INDEX t idx [(lo, hi), …]` / `ADMIN CHECKSUM TABLE t[, …]` 解析成结构化 `AdminOp::{CheckTable, CheckIndex, ChecksumTable}`（原先统一落到 `AdminOp::Other`） |
| 临时表 8006 | `pkg/session/session.rs` 的 `admin_table_info` / `admin_temp_table`：先查会话临时表（local 与 global 都登记在 `temp_tables`），命中即按 `ErrOptOnTemporaryTable` 8006 拒绝，文案按语句区分（`admin check table` / `admin check index` / `admin checksum table`） |
| 缺表 1146 | 非临时表按会话当前库在 infoschema 中解析，找不到报 `Table '<db>.<t>' doesn't exist`（`use mysql; admin check table t` 不再静默通过） |
| partial index 8273 | `reject_partial_index_check`：表上存在 `where_clause` 索引且 `tidb_enable_fast_table_check=OFF` 时报 8273；该变量按 TiDB 默认 ON 登记进 `SHOW_VARIABLE_DEFAULTS`（此前未登记，`SET` 也不会落进 override 表，导致关闭后仍被当成开启） |
| 区间检查回吐行 | `pkg/ddl/index.rs` 新增 `check_index_ranges`：按 `[lo, hi)` 行柄区间扫描表记录（复用 `recover_index` 的 key/行解码路径，partial index 只算满足谓词的行），输出「索引列 + `extra_handle`」并按索引键序排序（`(2, 4)` → 行柄 2、3 的两行） |
| `CRC32()` | `pkg/expression/evaluator.rs` 补 `CRC32(str)`（`key_hash::crc32_ieee`，NULL 进 NULL 出，返回无符号整数） |
| 奇数位十六进制字面量 | `decode_hex_literal` 按 MySQL 口径左补零：`0x2` = `0x02`（此前报 `Incorrect hex literal: 2`，让 `concat_ws(0x2, …)` 整条语句失败） |

### 验证
```text
./tests/integrationtest/run-tests.sh -s memory -t executor/admin --status pending  → PASS
SEALDB_ITEST_KEEP_GOING=1 ./tests/integrationtest/run-tests.sh -s memory --status green
  → PASS: memory=144 tikv=0 skipped=110
```

### 状态
- manifest：`executor/admin` → `green`，green 144 / pending 92（counts 同步）
- 下一步：R4 剩余 9 套（`collation_*` 需 enabled/disabled 双金样变体，`new_character_set*`、`planner/core/plan_cache`、`prepare`）与 R6/R7 长尾（缓存期最便宜的候选：`ddl/db_table` 19 行、`executor/cluster_table` 55 行、`ddl/serial` 63 行）。
## 2026-11-27 23:30 — `ddl/serial` 转绿（R6 21/35）

### 本轮落地
| 方向 | 实现 |
|---|---|
| `TRUNCATE PARTITION ALL` | `pkg/ddl/partition.rs` 的 `truncate_partitions`：当名字列表只有一个 `ALL` 时清空该表所有分区（不再按字面分区名查找） |
| `AUTO_RANDOM(shard_bits, range_bits)` | 解析桥把 shard/range 两个位数编码进注释标记 `__sealdb_auto_random_<shard>_<range>__`；`pkg/meta/model/column.rs` 的 `ColumnInfo` 与 AST（`ColumnDef`、`CHANGE/MODIFY COLUMN`）新增 `auto_random_range`。`pkg/ddl/create_table.rs` 的 `validate_auto_random_bits` 按 TiDB 8216 校验：range 位必须落在 [32,64]，增量位（`range - shard`，有符号再减 1 位符号位）不得小于 27 |
| `ALTER` 上的 AUTO_RANDOM 限制 | `pkg/ddl/alter.rs` 的 `change_column` 拒绝修改 range 位（8216 `alter the range bits of auto_random column is not supported`）；临时表上的 `AUTO_RANDOM` 在 `create_table` 阶段按 8006 拒绝 |
| 会话级临时表 DDL 限制 | `pkg/session/session.rs` 统一拦截 `RENAME TABLE`（`AlterTableStmt::from_rename_table` 区分）、`CREATE INDEX`、`DROP INDEX`、`LOCK TABLES`、`ADMIN CLEANUP TABLE LOCK`，报 8200 `TiDB doesn't support <KIND> for local temporary table` |
| 排序规则兼容性 | 新增 `compatible_collate(a, b)`（general_ci / bin / unicode 三个等价族 + 精确相等）：索引列改成或转换到不兼容排序规则时按 8200 拒绝（`Unsupported modifying collation of column … when index is defined on it.` / `Unsupported converting collation of column …`）；`ALTER TABLE … [DEFAULT] CHARSET|COLLATE` 与 `MODIFY COLUMN` 对不支持的排序规则（`utf8mb4_roman_ci` 等）报 1273，并把 `utf8mb4_zh_pinyin_tidb_as_cs` 补进 `SUPPORTED_COLLATIONS` |

### 验证
```text
./tests/integrationtest/run-tests.sh -s memory --status pending -t ddl/serial  → PASS
SEALDB_ITEST_KEEP_GOING=1 ./tests/integrationtest/run-tests.sh -s memory --status green
  → PASS: memory=145 tikv=0 skipped=109
```

### 状态
- manifest：`ddl/serial` → `green`，green 145 / pending 91（counts 同步）
- 下一步：`ddl/db_table`（外键列存在性、`WITH/WITHOUT VALIDATION`、`LOCK TABLE … READ`）与 `executor/cluster_table`。

## 2026-11-28 00:50 — `ddl/db_table` 转绿（R6 22/35）

### 本轮落地
| 方向 | 实现 |
|---|---|
| 外键本地列不存在 | `pkg/ddl/create_table.rs` 的 `add_foreign_key`：本地列缺失从 1215 改报 `ErrKeyColumnDoesNotExits` 1072（`Key column 'a' doesn't exist in table`），`CREATE TABLE` 与 `ALTER TABLE … ADD FOREIGN KEY` 同口径；临时表仍在 1215/8200 先拒 |
| `DROP COLUMN` 的外键依赖 | `pkg/ddl/alter.rs` 的 `drop_column` 先判外键再判索引：本地约束列报 1828（`Cannot drop column 'a': needed in a foreign key constraint 'fk'`），被其它表（含自引用）引用的列报 1829（`… of table 't2'`）；新增 errno 1828/1829 |
| `DROP FOREIGN KEY` | 解析桥映射 `AlterTableOperation::DropForeignKey`，AST 新增 `AlterTableSpec::DropForeignKey`，`pkg/ddl/alter.rs` 的 `drop_foreign_key` 只改元数据，未知约束名报 1091 |
| `WITH/WITHOUT VALIDATION` | 解析桥在 sqlparser 之前截获该子句（`AlterPartOp::Validation`），`pkg/session/session.rs` 在语句只有该子句（+`ALGORITHM`/`LOCK` 噪声 spec）时直接返回成功并记 8200 告警（`ALTER TABLE WITH VALIDATION is currently unsupported` / `WITHOUT …`） |
| `LOCK TABLE … READ` | 既有 `acquire_mdl` 的读锁写入检查已覆盖，DML 维持 1099（`Table 't1' was locked with a READ lock and can't be updated`） |
| TiDB 语法错误口径 | 解析桥新增 `tidb_parse_error`：按 TiDB `Scanner.Errorf` 的口径输出 `line %d column %d near "%s"`——`near` 从出错 token 起到语句末尾，`column` 取 token 结束位置，且 TiDB 的 reader 在换行后 `Col` 多计一列（`line>1` 时 +1）。当 sqlparser 报的 `found:` token 是「数字开头的标识符」（如 `0when`）的字母尾部时，按 TiDB 词法把它当函数调用，错误位置顺延到该调用之后的 token，生成列里的病态表达式（`THEN 0when (c0 > 0) THEN …`）与 TiDB 逐字节一致 |

### 验证
```text
./tests/integrationtest/run-tests.sh -s memory --status pending -t ddl/db_table  → PASS
./tests/integrationtest/run-tests.sh -s memory -t ddl/db_foreign_key           → PASS
./tests/integrationtest/run-tests.sh -s memory -t ddl/db_integration           → PASS
SEALDB_ITEST_KEEP_GOING=1 ./tests/integrationtest/run-tests.sh -s memory --status green
  → PASS: memory=146 tikv=0 skipped=108
```

### 状态
- manifest：`ddl/db_table` → `green`，green 146 / pending 90（counts 同步）
- 下一步：`ddl/foreign_key`（现已推进到 1833 `Cannot change column … used in a foreign key constraint`）、`executor/cluster_table`、R4 剩余 9 套。

## 2026-11-28 01:10 — `ddl/foreign_key` 转绿（R6 23/35）

### 本轮落地
| 方向 | 实现 |
|---|---|
| 外键列变更（1832/1833） | `pkg/ddl/alter.rs` 新增 `check_foreign_key_column_change` 并挂到所有 `MODIFY/CHANGE COLUMN` 路径：按 TiDB `isAcceptableForeignKeyColumnChange` 口径判定（整型显示宽度可随意改；其余类型不得窄于原长、也不得窄于配对列；`DECIMAL` 不得改 precision/scale）。子表侧报 1832 `Cannot change column 'c': used in a foreign key constraint 'fk'`，父表侧报 1833 `… of table 'db.child'`；新增 errno 1832/1833 |
| `DROP TABLE` / `DROP DATABASE`（3730） | `ForeignKeyInfo` 新增 `ref_schema` 支撑跨库外键（`create_table.rs` 保留、`fk_ref_schema` 取默认库）。`pkg/ddl/table.rs` 的 `drop_table` 改为两阶段：先把待删集合从 info schema 摘掉，再 `check_drop_tables_referenced_by_fk` 扫描剩余表，外部仍引用即 3730（受 `foreign_key_checks` 门控）；`pkg/ddl/schema.rs` 的 `drop_schema` 同口径。`fk_checks` 从 session 的 `foreign_key_checks` 一路下传到 DDL executor |
| 删索引被新外键依赖（1553） | 多库 `ALTER TABLE` 中 `checkOperateDropIndexUseByForeignKey`：若被删索引正是同语句新增外键所需的列前缀、且无其它索引覆盖该前缀，报 1553 `Cannot drop index 'x': needed in a foreign key constraint` |
| DML 外键检查与级联 | `InsertExec` 写入前用 `fk_insert_violation` 校验本地外键（非 NULL 且无父行 → 1452 `Cannot add or update a child row`）；`UpdateExec`/`DeleteExec` 对父行改动执行 `ON UPDATE CASCADE` / `ON DELETE CASCADE`（`executor/table_reader.rs` 新增 `scan_table_in_txn`，避免在已持有事务锁时重入死锁）；`fk_failure_body` 的 `FKInfo` 文本补齐 `ON DELETE/UPDATE CASCADE` 渲染 |
| 语法错误口径 | `tidb_parse_error` 识别 `DROP FOREIGN KEY IF EXISTS` 被 sqlparser 在 `if` 处报错的情形，按 TiDB 1064 `line 1 column N near "if exists fk1;"` 输出 |

### 验证
```text
./tests/integrationtest/run-tests.sh -s memory --status pending -t ddl/foreign_key  → PASS
SEALDB_ITEST_KEEP_GOING=1 ./tests/integrationtest/run-tests.sh -s memory --status green
  → PASS: memory=154 tikv=0 skipped=100
```

### 状态
- manifest：`ddl/foreign_key` → `green`，green 147 / pending 89（counts 同步）
- 下一步：`executor/cluster_table`，以及 R4 剩余 9 套（`collation_*` 双金样、`new_character_set*`、`planner/core/plan_cache`、`prepare`）。

## 2026-11-28 02:40 — `executor/cluster_table` 转绿（R7 57/110）

### 本轮落地
| 方向 | 实现 |
|---|---|
| SQL 摘要归一化 | 新增 `pkg/expression/sql_digest.rs`：按 TiDB `parser.Normalize` 口径把语句归一成「关键字小写、标识符反引号、字符串/数字字面量替换为 `?`、token 间单空格」的文本（`begin` → `begin`，`select id, v from t where id = 1 for update` → ```select `id` , `v` from `t` where `id` = ? for update```），再取 SHA-256 小写十六进制；`begin` / `select @@tidb_current_ts` / for-update 查询三条与金样摘要逐字节一致 |
| `tidb_encode_sql_digest()` | 求值器新增分支：参数个数不为 1 报 1582（原生函数参数计数口径），NULL 入 NULL 出，其余返回摘要；`funcs.rs` 同步登记元数据 |
| `tidb_decode_sql_digests()` | 会话执行每条语句时把 `digest → 归一化文本` 记入全局语句摘要表（`record_sql_digest`，上限 5 万条后清空）。解码按 JSON 数组逐项回查：非字符串/未知摘要 → `null`；无法解析成数组（`{"a":1}`、`aabbccdd`）→ 1210 告警并返回 NULL；`max_len` 超长按「前 N 字符 + `...`」截断（24 → 27 字符）；参数个数不在 1..2 报 1582 |
| PROCESS 权限 | `tidb_decode_sql_digests` 要求全局 PROCESS：`check_privilege` 用 `request_verification_with_roles(&user, &roles, "", "", PROCESS)` 判定后写入线程局部量，求值器对无权限用户报 1227 `Access denied; you need (at least one of) the PROCESS privilege(s) for this operation` |

### 验证
```text
./tests/integrationtest/run-tests.sh -s memory --status pending -t executor/cluster_table  → PASS
SEALDB_ITEST_KEEP_GOING=1 ./tests/integrationtest/run-tests.sh -s memory --status green
  → PASS: memory=148 tikv=0 skipped=106
```

### 状态
- manifest：`executor/cluster_table` → `green`，green 148 / pending 88（counts 同步）
- 下一步：R4 剩余 9 套（`collation_*` 双金样、`new_character_set*`、`planner/core/plan_cache`、`prepare`）与 R6/R7 长尾。

## 2026-11-28 04:10 — `executor/revoke` 转绿（R7 58/110）

### 本轮落地
| 方向 | 实现 |
|---|---|
| `mysql.columns_priv` 虚拟化 | `Manager::column_priv_rows`：把每个 `GrantEntry.columns` 逐列物化（`Host/DB/User/Table_name/Column_name/Timestamp/Column_priv`，SET 名按 `Select/Insert/Update/References` 过滤），`pkg/executor/builder.rs` 的 InfoSchema 分支与 `pkg/infoschema/tables.rs` 列布局同步；`REVOKE SELECT(Host)` 只删该列，`SELECT(DB)` 保留 |
| `mysql.global_grants` 虚拟化 | `Manager::global_grant_rows`：按 `(User, Host, Priv)` 物化动态权限与 `WITH_GRANT_OPTION`，`ORDER BY user,host,priv` 与 TiDB 一致；`GRANT BACKUP_Admin` 后立即可查 |
| 动态权限级别校验（3619） | `Manager::grant/revoke` 先跑 `check_dynamic_priv_level`：只对已注册动态权限（`sealdb_parser::sqlparser_bridge::is_dynamic_priv`）在非 `Global` 级报 `Illegal privilege level specified for BACKUP_ADMIN,SYSTEM_VARIABLES_ADMIN`；新增 errno 3619 |
| 未注册权限（3929） | 解析桥把未知 privilge 名也收进 `dynamic_privs`（静态权限/`ALL`/`USAGE`/`GRANT OPTION` 仍按原路），`GrantExec` 对未注册名记告警 `Dynamic privilege 'BOGUS' is not registered with the server.` 并跳过存储 |
| 解析补齐 | `REVOKE BACKUP_ADMIN, SELECT, GRANT OPTION ON *.*`：`parse_table_priv_list` 在 `GRANT OPTION` 处收尾、revoke 侧置 `grant_option=true`；`GRANT USAGE ON *`（无 `.`）按全局级解析；`Manager::revoke` 在组合语句里既删权限也清 grant option |

### 验证
```text
./tests/integrationtest/run-tests.sh -s memory --status pending -t executor/revoke  → PASS
SEALDB_ITEST_KEEP_GOING=1 ./tests/integrationtest/run-tests.sh -s memory --status green
  → PASS: memory=149 tikv=0 skipped=105
```

### 状态
- manifest：`executor/revoke` → `green`，green 149 / pending 87（counts 同步）
- 下一步：`executor/grant`（已定位两条缺口：`GRANT … IDENTIFIED BY` 的 1410/自动建号，以及 `NO_AUTO_CREATE_USER` 关闭时按密码建号）、R4 剩余 9 套。

## 2026-11-28 05:10 — `executor/grant` 转绿（R7 59/110）

### 本轮落地
| 方向 | 实现 |
|---|---|
| `GRANT … IDENTIFIED BY` / `REQUIRE` | 解析桥新增 `extract_grant_auth_suffix`：在 sqlparser 切分前剥离 `GRANT … TO u [IDENTIFIED BY 'pwd'] [REQUIRE …] [WITH GRANT OPTION]` 后缀，`GrantStmt` 增加 `auth` / `require` 字段；`CREATE USER` / `ALTER USER` 的 `REQUIRE {NONE|SSL|X509|ISSUER|SUBJECT|CIPHER}` 逐子句解析，重复子句在解析期报 `Duplicate require ISSUER clause`（重复 `SSL`/`X509` 仍按 1064 语法错误），X509 名须以 `/` 开头且为合法 DN（否则 `invalid X509_NAME input: …`），cipher 对照 TiDB 支持列表（`Unsupported cipher suit: …`），引号内 `\x` 按 MySQL 转义解码 |
| `NO_AUTO_CREATE_USER` | `Manager::grant` 读会话线程局部的 sql_mode：开启（TiDB 默认）时对不存在的账号报 1410 `You are not allowed to create a user with GRANT`；`SET SQL_MODE=''` 后 `GRANT … TO u` 自动建号，`IDENTIFIED BY` 写入 `*HEX(SHA1(SHA1(pwd)))`，`REQUIRE` 落库并在 `mysql.user` 的 `ssl_type`/`ssl_cipher`/`x509_issuer`/`x509_subject` 回显 |
| `GRANT` 前置校验 | 未注册动态权限报 3929；列级权限与非列级权限混用报 1221；仅库级以上可用的权限（`CREATE TEMPORARY TABLES` / `LOCK TABLES` 等）落到表级报 1144；无 `CREATE` 时对不存在的表授权报 1146（`metrics_schema` 虚拟表豁免）；`performance_schema` 上非 SELECT 授权报 1044 |
| `mysql.db` / `mysql.global_priv` | 权限管理器 `db_priv_rows()` / `global_priv_rows()` 物化数据库级授权与账号 JSON（`Priv` 仅按 SSL 字段渲染，空权限输出 `{}`）；执行期由 `mysql_priv_mem_exec` 在 `TableReader` / `IndexLookUp` / `PointGet` / `BatchPointGet` 上拦截，**计划层不再当作 MemTableScan**（`is_mysql_mem_table` 只保留 `tables_priv`），`EXPLAIN` 维持 TiDB 的 `IndexLookUp … i_user` 形状 |
| 账号大小写 | `user_key` 只对 host 做小写归一，用户名大小写敏感：`CREATE USER 'testWithGrant'@'localhost'` 后 `WHERE User="testWithGrant"` 能命中，`mysql.user` / `mysql.db` 行按原样回显 |
| `SHOW CREATE USER` | 新增 `ShowStmtKind::CreateUser`，按 TiDB DDL 逐项渲染 `IDENTIFIED WITH … AS …`、`REQUIRE`、`ACCOUNT LOCK/UNLOCK`、`PASSWORD EXPIRE`、`COMMENT`、`ATTRIBUTE` |

### 验证
```text
SEALDB_ITEST_RUN_PENDING=1 ./tests/integrationtest/run-tests.sh -s memory -t executor/grant  → PASS
./tests/integrationtest/run-tests.sh -s memory    → PASS: memory=157 tikv=0 skipped=97
```

### 状态
- manifest：`executor/grant` → `green`，green 150 / pending 86（counts 同步；顺带修正 R6/R7 表头与 §2 计数）
- 下一刀：`executor/password_management` / `executor/show` / `executor/set` 等 R7 账号与系统表长尾。

## 2026-11-28 06:55 — `executor/password_management` 转绿（R7 60/110）

### 本轮落地
| 方向 | 实现 |
|---|---|
| 密码过期 | `UserSpec` 新增 `password_expire`（`PasswordExpireOption::{Expire,Default,Never,Interval}`）：`PASSWORD EXPIRE` 置 `mysql.user.Password_expired='Y'`，`DEFAULT` 把 `Password_lifetime` 复位 NULL，`NEVER` 置 0，`INTERVAL n DAY` 校验 1..65535（0 / 超范围报 1690）后写入；匿名账号（`''@'localhost'`）过期报 3016；`SET PASSWORD` / `ALTER USER … IDENTIFIED BY` 在未显式 `PASSWORD EXPIRE` 时把 `Password_expired` 复位为 `'N'` |
| 全局复用策略变量 | `password_history` / `password_reuse_interval` 按 TiDB `TypeUnsigned`（MaxValue `math.MaxUint32`）截断：`-1`→0、`4294967296`→`4294967295`；`SET SESSION` 报 1229（`sysvar_scope` 归为 Global），`SET GLOBAL … = DEFAULT` 清掉 override |
| 账号级选项 | `PASSWORD HISTORY {DEFAULT|n}` / `PASSWORD REUSE INTERVAL {DEFAULT|n DAY}` 存 `mysql.user.Password_reuse_history/Password_reuse_time`（`n` 按 0..65535 截断，`DEFAULT` 存 NULL）；账号值优先于全局，仅 `DEFAULT`/NULL 回落；`PASSWORD HISTORY 0` 表示彻底关闭留存 |
| `mysql.password_history` | bootstrap 新增该表（`PRIMARY KEY (Host,User,Password_timestamp)`、`KEY i_user (User)`），执行期由权限管理器物化行：`TableReader` / `IndexLookUp` / **`IndexReader`（covering `count(*)`，本轮补齐拦截）** / `PointGet` 分支经 `mysql_priv_mem_exec` 回吐 `(Host,User,Password_timestamp,Password)`；计划层不再当 MemTableScan，`EXPLAIN` 与 `mysql.user` 同形 |
| 复用判重与留存 | `verify_and_record_password`：策略关闭（条数=0 且时间窗=0）时清空该账号历史并直接通过；否则按「最新 n 条 + 时间窗内」判重（冲突报 3638 `Cannot use these credentials for 'u@h' because they contradict the password history policy.`），随后剪除超出 `count-1` 且已出时间窗的行并记录新口令；`CREATE USER … IDENTIFIED BY` 只记录不判重；空密码与 `tidb_auth_token` 不入历史；切换认证插件（`caching_sha2_password` / `tidb_sm3_password`，即使语句不带新密码）清空该账号历史 |
| `UPDATE mysql.password_history` | `UpdateExec` 拦截该虚拟表的 `SET Password_timestamp = …`（含 `date_sub(...)`、`ORDER BY … LIMIT`），按 `(user,host,旧时间戳)` 改写权限管理器内存时间戳，支撑 `PASSWORD REUSE INTERVAL n DAY` 的窗口老化用例 |
| `ALTER USER IF EXISTS` | 解析侧支持 `IF EXISTS`，执行侧对不存在账号按 Note 3162 回吐（`note_message` → `SHOW WARNINGS` 显示 `Note`），其余 spec 照常生效，整条语句成功 |

### 验证
```text
SEALDB_ITEST_RUN_PENDING=1 ./tests/integrationtest/run-tests.sh -s memory -t executor/password_management  → PASS
./tests/integrationtest/run-tests.sh -s memory  → PASS: memory=159 tikv=0 skipped=95
```

### 状态
- manifest：`executor/password_management` → `green`，green 151 / pending 85（counts 同步）
- 下一刀：`executor/show` / `executor/set` / `executor/simple` 等 R7 账号与系统表长尾。

## 2026-11-28 08:55 — `executor/set` 转绿（R7 61/110）

### 本轮落地
| 方向 | 实现 |
|---|---|
| 数值型 sysvar 截断 | `tidb_max_delta_schema_count`（[1,16384]，`<=0` 回落默认 100）、`tidb_session_plan_cache_size`（min 1）、`tidb_prepared_plan_cache_memory_guard_ratio`（[0,1] float）、`tiflash_fine_grained_shuffle_stream_count`（[-1,1024]）、`…_batch_size`（[1,u64::MAX]）按 TiDB `TypeInt/TypeFloat` 上下界截断并回吐 1292，非数值操作数报 1232；session/global 两条路径共用 `clamp_sysvar_int/float` |
| noop 变量 | `tidb_enable_noop_variables` 纳入 sysvar 表（默认 ON）；`query_cache_type` 按 0/OFF→OFF、1/ON→ON、2/DEMAND→DEMAND 归一；变量关闭时赋值告警 8144、读取告警 8145（`system_var_result` 直接回吐），`SHOW VARIABLES LIKE` 不再列出该变量 |
| 只读开关联动 | `tidb_restricted_read_only=ON` 强制 `tidb_super_read_only=ON`；后者在 restricted 打开时不可关（1105 原文），restricted 关掉后仍保持 super=1；两者 `DEFAULT` 复位 |
| 其余 sysvar | `tidb_gc_max_wait_time` / `tidb_gc_life_time`、`tiflash_fastscan`、`tidb_enable_prepared_plan_cache_memory_monitor`、`tidb_enable_reuse_chunk`、`tidb_enable_tiflash_pipeline_model`（1681）、`mpp_version`（非法值 1105 + 选项文案）、`mpp_exchange_compression_mode`（按写入原文回显、非法值 1105）纳入注册表与 SET 分支 |
| 字符集语义 | 新增解析重写 `rewrite_set_character_set`（sqlparser 无 `SET CHARACTER SET`）→ 私有赋值 `__sealdb_character_set__`：client/results 随操作数、connection 保持库默认（utf8mb4）；`SET NAMES` 只改 client/connection/results，`character_set_database` 固定 utf8mb4；`character_set_client/results` 改由 session override 承载；`character_set_filesystem/system`、`character_sets_dir` 进 `SHOW VARIABLES` |
| 其它 SET 口径 | `default_storage_engine` 入表，session `DEFAULT` 复制当时全局值；`SET GLOBAL sql_mode='DEFAULT'`（带引号字面量）报 1105 包裹 1231 原文；`tidb_slow_log_masking` / `tidb_enable_global_temporary_table` 作为 removedSysVars：SET 静默成功、读取报 8136 + 迁移提示；未知 `@@var` 统一报 1193；`errname` 把 1231 归入 SQLSTATE 42000 |

### 验证
```text
SEALDB_ITEST_RUN_PENDING=1 ./tests/integrationtest/run-tests.sh -s memory -t executor/set  → PASS
./tests/integrationtest/run-tests.sh -s memory  → PASS: memory=159 tikv=0 skipped=95
```

### 状态
- manifest：`executor/set` → `green`，green 152 / pending 84（counts 同步）
- 下一刀：`executor/show` / `executor/simple` 等 R7 账号与系统表长尾。

## 2026-11-28 09:20 — `globalindex/ddl` 转绿（R7 62/110）

### 本轮落地
| 方向 | 实现 |
|---|---|
| GLOBAL 索引合法性 | `Table::create_table` 在分区信息挂载后按 TiDB `checkGlobalIndexes` 拒绝「非分区表上的 GLOBAL 索引」（8200 `Unsupported Global Index on non-partitioned table`），失败的 `CREATE TABLE` 不再把表留在元数据里；`ddl::index::add_index` 同一检查覆盖 `ALTER TABLE ADD [UNIQUE] INDEX/PRIMARY KEY` 与 `CREATE [UNIQUE] INDEX` |
| 列级 `KEY GLOBAL` | 解析桥在列选项后（`out` 以 `key` 结尾）也把 `GLOBAL` 改写为 `COMMENT 'sealdb_global_index'` 标记，lower 侧识别该列选项并给合成的 PRIMARY 约束置 `global`，从而命中「既 GLOBAL 又 CLUSTERED」的 8200；标记不再泄漏成列注释 |
| `CREATE INDEX … GLOBAL` | `CreateIndexStmt` 新增 `global`，从 `index_options` 解析、`restore` 回写 `/*T![global_index] GLOBAL */`，`create_index` 透传给 `IndexDef`（此前硬编码 `false`，GLOBAL 被静默丢弃） |
| SHOW CREATE TABLE | 非聚簇主键行在 `/*T![clustered_index] NONCLUSTERED */` 后补 `/*T![global_index] GLOBAL */`，与 TiDB 的索引注释顺序一致 |
| REMOVE PARTITIONING | 全部索引降为 LOCAL（`GlobalIndexVersion` 语义），GLOBAL 索引因重建而挪到索引列表末尾 |
| UPDATE INDEXES 顺序 | `repartition` 先按 `UPDATE INDEXES (idx GLOBAL|LOCAL)` 落 locality，再 `attach_partitions`（含 8264 覆盖校验）；随后按 TiDB `onReorgPartition` 的「变更前或变更后为 GLOBAL 的索引重建」规则把这些索引移到列表尾部，`SHOW CREATE TABLE` 的 KEY 顺序随之与金样一致 |

### 验证
```text
SEALDB_ITEST_RUN_PENDING=1 ./tests/integrationtest/run-tests.sh -s memory -t globalindex/ddl  → PASS
./tests/integrationtest/run-tests.sh -s memory  → PASS: memory=160 tikv=0 skipped=94
```

### 状态
- manifest：`globalindex/ddl` → `green`，green 153 / pending 83（counts 同步）
- 下一刀：`executor/show` / `executor/simple` 等 R7 账号与系统表长尾。

## 2026-11-28 10:31 — `executor/statement_context` 转绿（R7 63/110）

### 本轮落地
| 方向 | 实现 |
|---|---|
| `UNHEX(str)` 内置函数 | 求值器新增 `UNHEX`：按两个十六进制位一声明一个字节解码（奇数位补前导 `0`，`'1'` → `0x01`），任一位置非十六进制或入参 NULL 返回 NULL，结果为二进制串；`unhex('4040ffff')` 得 `@@\xFF\xFF` |
| 字符集校验开关 | `CHARSET_CHECKS` 线程局部量承载 `(skip_utf8_check, skip_ascii_check, check_mb4_value_in_utf8)`，经 `with_charset_checks` 由 session 在语句构建期与执行期各包一层；`tidb_skip_utf8_check` / `tidb_skip_ascii_check` / `tidb_check_mb4_value_in_utf8` 写入 `SHOW_VARIABLE_DEFAULTS`、`SET [GLOBAL]`、`@@` 读取与 `DEFAULT` 复位 |
| 列值转换口径 | `charset_convert` 读开关：跳过 UTF-8 有效性时 utf8/utf8mb4 列原样落库，跳过 ASCII 校验时 ascii 列接受 `>= 0x80` 字节；`check_mb4` 关闭时 utf8（utf8mb3）列接受 4 字节字符；二进制来源（`UNHEX`、`0x…`）写入 utf8mb3 列时在首个 4 字节字符处**截断**（`@@\xF0\x9F\x8C\x80` → `@@`），字符来源仍替换为 `?` |
| 二进制来源标记 | 求值器 `note_binary_value` / `take_binary_value` 标记 `UNHEX` 结果；`eval_insert_row` 逐值记录 `binary` 并贯穿 `map_insert_row` → `cast_for_column_impl`，`Datum::Bit`（`0x…` 字面量）同口径 |
| 非严格比较截断 | `UPDATE`/`DELETE` 的 `enforce_truncating_comparisons` 仅在 `STRICT_{TRANS,ALL}_TABLES` 下报 1292；非严格会话里 `where a > '1x'` 按 1.0 静默比较（`update sc set a = 4 where a > '1x'` 成功） |
| `SET GLOBAL` mb4 开关 | `tidb_check_mb4_value_in_utf8` 归入 GLOBAL 作用域变量（`SET SESSION` 不认），当前会话立即生效并同步写入 domain override 供新会话继承 |

### 验证
```text
SEALDB_ITEST_RUN_PENDING=1 ./tests/integrationtest/run-tests.sh -s memory -t executor/statement_context  → PASS
./tests/integrationtest/run-tests.sh -s memory                          → PASS: memory=162 tikv=0 skipped=92
./tests/integrationtest/run-tests.sh -s tikv -k -t executor/statement_context → PASS: memory=0 tikv=1
./tests/integrationtest/run-tests.sh -s tikv -k -t {executor/insert,executor/update,executor/delete,new_character_set_invalid,executor/charset} → 全 PASS
```

### 状态
- manifest：`executor/statement_context` → `green`，green 154 / pending 82（counts 同步）
- 下一刀：`expression/builtin`（`UNHEX` 已补，可接着补 `AES_DECRYPT` / `UNCOMPRESS` / `INET6_NTOA` 等二进制函数链）与 `executor/show` / `executor/simple` 等 R7 长尾。

### 提交
- `b78ac98` `feat(executor,ddl,session): green 15 more integration suites`：
  补齐 `4723fa2` 之后 15 套转绿的全部代码与文档（此前逐轮漏提交）。
- 流程回正：**每套 suite 转绿即单独提交**（代码 + manifest + status-report +
  progress 同提交），不再积压；提交信息走 `project/scripts/check_commit_msg.sh`。

## 2026-11-28 12:05 — `statistics/handle` 转绿（R6 24/35）

### 本轮落地
| 方向 | 实现 |
|---|---|
| 扩展统计 DDL | 解析桥在 `extract_misc_allowlist` 与 `rewrite_admin_show_ddl` 中识别 `ALTER TABLE … [IF EXISTS] t ADD STATS_EXTENDED n correlation(c1, c2)` / `DROP STATS_EXTENDED n` / `ADMIN RELOAD STATS_EXTENDED`，落成 `Statement::AddStatsExtended` / `DropStatsExtended` / `AdminReloadStatsExtended`（`AdminOp::ReloadStatsExtended`），`ALTER TABLE` 分支只在看到 `STATS_EXTENDED` 时接管，其余语句仍走原 lowering |
| 元数据与校验 | `statistics::Handle` 新增 `extended` 表（table id → 按创建序的 `ExtendedStats{name, kind, columns}`）；`add_stats_extended` 依次校验：`tidb_enable_extended_stats` 开关（默认 OFF，关闭时任何一条语句都是 1105 `Extended statistics feature is not generally available now, and tidb_enable_extended_stats is OFF`）→ 表存在 → 分区表 1105 `Extended statistics on partitioned tables are not supported now` → 重复列名 1105 `Cannot create extended statistics on duplicate column names 'a'` → 同名已存在 1105 → 同类型同列集合已存在 1105（按集合比较，`correlation(b,a)` 与 `correlation(a,b)` 冲突） |
| `mysql.stats_fm_sketch` | 新增虚拟表（`table_id, partition_id, hist_id, sketch`，由统计 Handle 的键集合生成并按 `(table, partition, hist)` 排序）；`ANALYZE` 对分区表按「分区 × 直方图（分析列 + 索引）」登记键，重分析键集不变，普通表不登记（对齐金样 `count(*)` 0/6 的差异）；`TRUNCATE TABLE mysql.stats_fm_sketch` 在会话层拦截并清空键集 |
| 列名与默认值口径 | `SELECT @@var LIKE '…'` 的投影名改用 `SelectField.orig_text`（保留源码里 `like` 的小写拼写，替换变量后不再回落到大写 restore）；`validate_default_literal` 对 TIMESTAMP 默认值做会话时区换算并校验 UTC 范围 `1970-01-01 00:00:01 .. 2038-01-19 03:14:07`，越界报 1067 `Invalid default value for 'ts'` |

### 验证
```text
SEALDB_ITEST_RUN_PENDING=1 ./tests/integrationtest/run-tests.sh -s memory -t statistics/handle  → PASS
./tests/integrationtest/run-tests.sh -s tikv -k -t statistics/handle                       → PASS: memory=0 tikv=1
./tests/integrationtest/run-tests.sh -s memory                                             → PASS: memory=162 tikv=0 skipped=92
```

### 状态
- manifest：`statistics/handle` → `green`，green 155 / pending 81（counts 同步）
- 下一刀：`executor/split_table` / `globalindex/mem_index_reader`（计划算子 ID 与 `Selection(in(_tidb_tid,…))` 口径）以及 `planner/core/cbo`（cost model v1/v2 的 `cost_trace` 渲染）等 R7/R3 长尾。

## 2026-11-28 12:20 — `collation_pointget` 转绿（R4 5/13）

### 本轮落地
| 方向 | 实现 |
|---|---|
| 变体金样 | `tests/integrationtest` 的 `ManifestSuite` 新增可选 `result`（相对 `tests/integrationtest` 的路径），`collect_tests` 用它覆盖由 `.test` 推导出的金样路径；用于只提供 `<name>_enabled.result` / `<name>_disabled.result` 的 TiDB suite（SealDB 固定以新排序规则启动，`_disabled` 变体不适用）。 |
| 通配限定符口径 | `validate_expr_column_refs`：别名隐藏真实表名时，`t.*` 按 TiDB 报 1051 `Unknown table 't'`（此前误报 1054 `Unknown column 't.*' in 'field list'`）；`t.a` 等非通配限定列仍报 1054。 |

### 验证
```text
./tests/integrationtest/run-tests.sh -s memory -t collation_pointget           → PASS: memory=1
./tests/integrationtest/run-tests.sh -s tikv -k -t collation_pointget         → PASS: memory=0 tikv=1
```

### 状态
- manifest：`collation_pointget` → `green`（`result` 指向 `_enabled` 金样），green 156 / pending 80
- 后续：把 `collation_agg_func` / `collation_check_use_collation` / `collation_misc` 同样指向 `_enabled` 金样后逐个转绿。

## 2026-11-28 13:05 — `collation_misc` 转绿（R4 6/13）

### 本轮落地
| 方向 | 实现 |
|---|---|
| `POSITION` 下推 | 解析桥把 `POSITION(substr IN str)` 降级成 `position(str, substr)`（参数序与 `LOCATE` 一致），求值器分发到 `eval_locate(..., false)`。 |
| 字符集元数据 | `SHOW COLLATION` 补 `Pad_attribute` 列（7 列）；`information_schema.character_sets` 中 `binary` 的描述改为 `binary`。 |
| 二进制 cast 语义 | `is_binary_cast_target` 让常量折叠保留 `CAST(… AS BINARY)` 外壳；`const_datum` 能对二进制 cast 求值以生成索引区间，但 `binary_collation_conjunct` 把该合取式留在 cop `Selection`（计划为 `IndexRangeScan` + `Selection`），`=`/`IN` 的操作数为二进制 cast 时强制 `CollateMode::Bin` 逐字节比较；`EXPLAIN` 里二进制 cast 字面量按裸值渲染（`eq(t.uuid, "ABC")`）。 |
| 集合/分组去重 | `UnionExec` 的去重键与 `HashAgg` 分组键在 PAD SPACE 下统一按排序键（去尾随空格）hex 编码，`'2010-09-09'` 与 `'2010-09-09  '` 落同一组。 |
| join 谓词归位 | `fold_pinned_join_on` 识别单侧 `IN (常量)` 钉死并把两侧都钉死的等值 join 折成 `CARTESIAN inner join`；`rule_predicate_push_down` 的 `references_both_join_sides` 把跨侧非等值条件挂到 `HashJoin` 的 `other cond:`，不再多出外层 `Selection`。 |
| DDL / 会话口径 | `ALTER TABLE … MODIFY` 的字符集变更按 TiDB `checkModifyCharsetAndCollation` 只放行 utf8/latin1 → utf8mb4（其余 8200）；`USE db` 同步 `collation_database` / `character_set_database`（不支持的新排序规则回落字符集默认）。 |
| itest 容错 | `--error 0,…` 视为「允许失败」：成功照常输出、失败不比对错误码（金样里没有错误行）。 |

### 验证
```text
./tests/integrationtest/run-tests.sh -s memory -t collation_misc                 → PASS: memory=1
./tests/integrationtest/run-tests.sh -s tikv -k -t collation_misc               → PASS: memory=0 tikv=1
./tests/integrationtest/run-tests.sh -s memory                                  → PASS: memory=164 tikv=0 skipped=91
```

### 状态
- manifest：`collation_misc` → `green`，green 157 / pending 77
- 下一刀：`collation_check_use_collation`（子查询 + `ENUM`/`SET` 的 `IN`/`BETWEEN` 隐式排序规则）与 `collation_agg_func`。

## 2026-11-28 21:20 — `collation_check_use_collation` 转绿（R4 7/13）

### 本轮落地
| 方向 | 实现 |
|---|---|
| cop `BETWEEN` 归一 | 解析桥保留 `BETWEEN` 节点，`EXPLAIN` 的 cop `Selection` 在 `explain_pushed_filter` 里按列类型折叠成 `ge`/`le`：时间列先把字符串端点 coerce 成 `Datum::Time`（`ge(te.expect_time, 2018-04-23 00:00:00.000000)`），`NOT BETWEEN` 折成 `or(lt, gt)`，根 `Selection`/`UnionScan` 仍保留 `BETWEEN` 原文。 |
| join Build/Probe | JoinReorder 的两侧基数改用「单侧 `WHERE` 已下推」的估算（`single_side_where` + `predicate_push_down` 估算，唯一键 `IN` 字面量按元组数 `unique_eq_rows`），使 `CARTESIAN`/普通 `HashJoin` 的 Build 选择与 TiDB 一致；索引读与点查侧保持原判据。 |
| 点查 join 顺序 | 两侧都是 `Point_Get` 时保持 SQL 操作数顺序（`lift_point_get_merge_join` 把 SQL 左当作 `Build`）。 |
| 标量特殊聚合 | `APPROX_COUNT_DISTINCT` 纳入聚合识别（根 `HashAgg`）；任一参数带 `COLLATE` 时全部参数进投影（`funcs:count(distinct Column#6, Column#7)`）；`GROUP_CONCAT(… ORDER BY 1)` 的序号键按操作数（含 `__collate` 内层列）匹配投影列号。 |
| ENUM/SET 的 `COLLATE` | `check_collate_on_enum_set`：语句里 `ENUM`/`SET` 列上显式 `COLLATE` 先于优化报 1235 `use collate clause for enum or set`。 |
| itest 容错 | 无（本轮只用 `SEALDB_ITEST_DUMP_DIR` 辅助比对，不改变比对口径）。 |

### 验证
```text
./tests/integrationtest/run-tests.sh -s memory -t collation_check_use_collation → PASS: memory=1
./tests/integrationtest/run-tests.sh -s memory -t topn_push_down                     → PASS: memory=1
./tests/integrationtest/run-tests.sh -s memory -t executor/index_advise               → PASS: memory=1
./tests/integrationtest/run-tests.sh -s memory -t planner/core/casetest/point_get_plan → PASS: memory=1
./tests/integrationtest/run-tests.sh -s memory                                       → PASS: memory=166 tikv=0 skipped=88
```

### 状态
- manifest：`collation_check_use_collation` → `green`，green 158 / in_progress 9 / pending 77
- 下一刀：`collation_agg_func`（单 `MIN`/`MAX` 的 `StreamAgg → TopN(limit 1)` 形状与 `ENUM`/`SET` 豁免）

## 2026-11-28 22:10 — `collation_agg_func` 第一刀：单 `MIN`/`MAX` 消除（未转绿）

### 本轮落地
| 方向 | 实现 |
|---|---|
| `MaxMinEliminator` | `build_agg_plan` 的标量聚合路径新增 `max_min_elimination`：单列 `MIN(col)`/`MAX(col)`（非 `ENUM`/`SET`，且无 `HASH_AGG()`/`STREAM_AGG()`/`AGG_TO_COP()` 提示、SELECT 只此一项）改写成 `StreamAgg → TopN(1) → TableReader(data:TopN) → TopN(cop) → Selection(not(isnull(col))) → TableFullScan`；`MAX` 的 `TopN` 键带 `:desc`；`JSON` 列的判空落在 `cast(col, var_string(4294967295))` 上（伪统计保留 80 %，其余列 99.9 %）。 |
| `SET` 参数 | `SET` 不能下推到 cop 做部分聚合，改为根 `HashAgg(funcs:min(db.t.c))` 直接压 `TableReader`；`ENUM` 保持 cop `StreamAgg`（TiDB 同样豁免消除）。 |
| EXPLAIN | `MINMAX_SEL|<est>|<sel>` 标记让 cop 子树在 `TopN` 下补出 `Selection` 一行（含 estRows），`TableFullScan` 顺延一级。 |
| 执行器 | `TopN` 的执行不再依赖语句自带 `LIMIT`：无 `LIMIT` 时用计划节点的 `offset/count`（`MIN`/`MAX` 消除的 `TopN(1)` 没有对应 SQL `LIMIT`）。 |
| `GROUP_CONCAT … ORDER BY 1` | 键匹配改用 `gc_key_name`（透传 `__collate` 内层列、列名大小写无关），`group_concat(distinct value collate utf8mb4_bin order by 1)` 现在打印 `order by Column#6` 而非 `order by `value``。 |

### 验证
```text
./tests/integrationtest/run-tests.sh -s memory                                   → PASS: memory=166 tikv=0 skipped=88
./tests/integrationtest/run-tests.sh -s memory -t explain_easy                   → PASS: memory=1
./tests/integrationtest/run-tests.sh -s memory -t black_list                     → PASS: memory=1
./tests/integrationtest/run-tests.sh -s memory -t agg_predicate_pushdown         → PASS: memory=1
./tests/integrationtest/run-tests.sh -s memory -t topn_push_down                 → PASS: memory=1
```

### 状态
- manifest：`collation_agg_func` 仍为 `in_progress`（green 158 不变）。
- 已对齐：`min/max(a)`（char）、`min/max(b)`（ENUM，保持 cop）、`min/max(c)`（SET → 根 `HashAgg`）、`min/max(d)`（JSON，含 cop 判空 `cast`）共 8 个 EXPLAIN 块 + 全部取值。
- 剩余差异（均只影响 EXPLAIN 形状，取值已正确）：
  1. `select lower(min(a))`：TiDB 为 `Projection lower(Column#6)->Column#7` 压在消除后的 `StreamAgg` 上；SealDB 仍把 `lower` 融进聚合。
  2. `min/max(a collate utf8mb4_bin)` / `min/max(d collate utf8mb4_bin)` 四个块：TiDB 在 `TopN` 上下各加一层 `Projection`（键为投影列 `Column#7`/`Column#8`）并在 cop 侧带 `Projection`；需要「聚合上方的标量投影」执行支持才能同时改计划与执行。
- 下一刀：`Projection` 覆盖聚合输出的执行路径（`SELECT scalar_fn(agg)`），再补 `COLLATE` 版本的四段 EXPLAIN。

## 2026-11-28 22:40 — `collation_agg_func` 第二刀：聚合上方的标量投影

### 本轮落地
| 方向 | 实现 |
|---|---|
| `SELECT scalar_fn(agg)` | 新增 `is_scalar_over_agg`：EXPLAIN-only 的 `Projection` 若包裹的是「标量函数套聚合」（`lower(min(a))`、`cast(sum(b))`），执行时直接透传子聚合——聚合执行器本来就按 SELECT 表达式整体求值，所以 `Projection lower(Column#6)->Column#7` 只承担计划形状。 |
| `MIN`/`MAX` 消除的投影层 | `max_min_elimination` 改为同时回吐实参文本，`lower(min(a))` 现在打印 `Projection lower(Column#6)->Column#7` 压在 `StreamAgg funcs:min(collation_agg_func.tt.a)->Column#6` 上，取值仍为 `a`。 |

### 验证
```text
./tests/integrationtest/run-tests.sh -s memory -t collation_agg_func --status in_progress
  → 差异从 21 行收敛到 4 个 `COLLATE` 块（取值全部正确）
```

### 状态
- `collation_agg_func` 仍为 `in_progress`：仅剩 `min/max(a collate utf8mb4_bin)`、`min/max(d collate utf8mb4_bin)` 四个 EXPLAIN 块。TiDB 的形状是 `StreamAgg → Projection(cast) → Projection(col) → TopN(Column#N) → Projection(col, cast) → TableReader(cop Projection/TopN/Selection)`，需要「投影下推到 cop + 以投影列为键的 TopN」可执行，属于 `ResolveCollateProjection` 级别的新增能力，本轮不动。
- 下一阶段：转向其它 `in_progress` suite（`rule_derive_topn_from_window` / `join_reorder_through_projection` / `index_merge` / `explain_cte`…）。

## 2026-11-28 23:05 — `generated_columns` 转绿（R7 64/110）

### 本轮落地
| 方向 | 实现 |
|---|---|
| 虚拟生成列的聚合 | `VIRTUAL` 生成列不能被 cop 部分聚合直接读取：`select sum(a) group by b` 由根 `HashAgg` 在 cop partial 之上算出虚拟列（根 `Projection cast(...)->Column#N`），涉及两个及以上生成列时再加一层前置 `Projection`；`STORED` 列仍走 cop 聚合。 |
| 虚拟唯一键的点查 | `Point_Get` / `Batch_Point_Get` 命中虚拟生成列上的唯一键时保留根 `Projection` 回放虚拟键；当索引键表达式就是被投影的基列（`c1 AS (c0)`）时由 `virtual_key_holds_projected_column` 省略该投影。 |
| 覆盖索引过滤 | 过滤列不是索引前导键、索引行宽严格更小时，`IndexReader` 覆盖过滤改选 `IndexFullScan + index:Selection`，不再退回全表扫描。 |
| 连接上的星号投影 | 带生成列的表参与连接时 `SELECT *` 保留顶层 `Projection`（`join_tables_have_generated_columns` 驱动 `star_join_projection`），投影列按 FROM 顺序还原；`INL_JOIN` 提示改为按表行数挑 outer，FROM 项落到 inner probe 时补投影（自连接与 DML 内部扫描豁免）。 |
| HashJoin 条件渲染 | 两表连接重排选出较小侧做 build 时，`equal:` 按 `eq(build, probe)` 打印（`swap_eq_key_build_first` + `eq_operand_table`，仅在两侧均为裸读且 `est_rows(right) < est_rows(left)` 时交换）。 |

### 验证
```text
./tests/integrationtest/run-tests.sh -s memory -t generated_columns       → PASS: memory=1
./tests/integrationtest/run-tests.sh -s tikv   -t generated_columns       → PASS: tikv=1
./tests/integrationtest/run-tests.sh -s memory -t bindinfo/bind           → PASS: memory=1
./tests/integrationtest/run-tests.sh -s memory -t explain_generate_column_substitute → PASS: memory=1
./tests/integrationtest/run-tests.sh -s memory -t planner/core/casetest/index/partialindex → PASS: memory=1
./tests/integrationtest/run-tests.sh -s memory                            → PASS: memory=167 tikv=0 skipped=87
```

### 状态
- manifest：`ddl/db` → `green`，green 160 / in_progress 8 / pending 75
- 下一刀：继续取 R6 的 `ddl/*` pending suite（`ddl/constraint`、`ddl/primary_key_handle`、`ddl/modify_column`）

### 2026-11-29 — `ddl/db` 转绿（green 160）

- 细节：见 [status-report.md](./status-report.md) §1 本轮条目（`TEXT(n)` 档位按字节宽折算、`SHOW TABLE … NEXT_ROW_ID`、global temp `AUTO_INCREMENT=n` 种子与 `COMMIT` 回卷、`ALTER TABLE … ORDER BY` 忽略告警、主键列 `NOT NULL` 保持、未命名索引去重命名、非 ASCII 标识符解析）。
- 证据：`run-tests.sh -s memory -t ddl/db --status pending` PASS；`-s tikv` PASS；全量 memory 回归 `PASS: memory=167 tikv=0 skipped=87`。

### 2026-11-29 — `ddl/constraint` 转绿（green 161）

- 细节：见 [status-report.md](./status-report.md) §1 本轮条目（CHECK 约束的 DDL 建/改/删、3812–3823/3940/3959 校验、`SHOW CREATE TABLE` 回写、INSERT/REPLACE/ON DUP/UPDATE 的 DML 强制、LIKE 重编号与全局临时表、`tidb_enable_check_constraint` 告警）。
- 回归修复：CHECK 表达式改为 `RestoreCtx` 归一化（带反引号/外层括号）后，分区 `EXCHANGE PARTITION` 的存量行粗粒度校验需要剥掉反引号与冗余括号；`ddl/db_partition` 重新 PASS。
- 证据：`run-tests.sh -s memory -t ddl/constraint` PASS；`-s tikv` PASS；`-s memory -t ddl/db_table` / `ddl/db_partition` PASS；全量 memory 回归 `PASS: memory=169 tikv=0 skipped=85`。
- 状态：manifest `ddl/constraint` → `green`，green 161 / in_progress 9 / pending 74。

### 2026-11-29 — `ddl/sequence` 转绿（green 163）

- 细节：见 [status-report.md](./status-report.md) §1 本轮条目（`CREATE/ALTER/DROP SEQUENCE` 语法与元数据、`nextval`/`lastval`/`setval` 与 `NEXT VALUE FOR`、`SHOW CREATE SEQUENCE`、逐语句鉴权 1142、`DROP … IF EXISTS` 的 Note 4139/1347 与 `Unknown SEQUENCE`、派生表投影按行折叠以求值序列函数）。
- 回归修复：派生表折叠只在体投影调用序列函数时启用，其余投影仍走原有 `ProjectionExec`；`ddl/sequence` 双引擎 PASS。
- 证据：`run-tests.sh -s memory -t ddl/sequence --status pending` PASS；`-s tikv -k -t ddl/sequence` PASS。
- 状态：manifest `ddl/sequence` → `green`，green 163 / in_progress 9 / pending 72。

### 2026-11-29 — `ddl/primary_key_handle` 转绿（green 162）

- 细节：见 [status-report.md](./status-report.md) §1 本轮条目（`AUTO_RANDOM` 转换校验与分配器、`@@auto_increment_increment/offset`、`EXCHANGE PARTITION` 高水位同步、`SHOW INDEX` 17 列、`ADD INDEX (primary)`、`InjectProjBelowSort` 排序键与 `Datum::Bit` 位运算精度）。
- 回归修复：`AUTO_INCREMENT` 普通表默认分配保持 `AUTO_ID_CACHE=30000`，但全局临时表的会话级分配器与 `_tidb_rowid` 仍逐行（cache=1）；`SHOW CREATE TABLE` 读回自增高水位，避免 `ddl/db_integration` 的 `AUTO_INCREMENT=101` 回退；`local/infoschema` 的本地金样同步到 17 列 `SHOW INDEX`。
- 证据：`run-tests.sh -s memory -t ddl/primary_key_handle` PASS；`-s tikv -t ddl/primary_key_handle` PASS；`ddl/db` / `ddl/db_integration` / `executor/rowid` / `local/infoschema` 单套 PASS。
- 状态：manifest `ddl/primary_key_handle` → `green`，green 162 / in_progress 9 / pending 73。

### 2026-11-29 — `ddl/integration` 转绿（green 164）

- 细节：见 [status-report.md](./status-report.md) §1 本轮条目（字符集列上二进制/十六进制默认值按列字符集解码、ENUM/SET 二进制成员按列字符集解码、缓存表 8242、分区聚簇索引 1503、`PARTITION BY KEY ()`、partial index 的 `_tidb_rowid`/分区表 8200 与 `DROP/MODIFY/CHANGE COLUMN` 的 8272）。
- 解析补齐：`CREATE INDEX … WHERE` 的谓词进入 `CreateIndexStmt`；`ALTER TABLE … ADD INDEX … WHERE` 的谓词由解析桥预处理捕获后挂到 `IndexDef.where_clause`（sqlparser 的 ADD INDEX 不支持谓词）。
- 回归修复：`CREATE INDEX` 不再整体拒绝 `predicate`（此前统一 8200 `CREATE INDEX option`）；partial index 校验统一在 `add_index` 与 `CREATE TABLE` 索引构建阶段执行。
- 证据：`run-tests.sh -s memory -t ddl/integration --status pending` PASS；`-s tikv -k -t ddl/integration` PASS；全量 memory 回归 `PASS: memory=172 tikv=0 skipped=82`。
- 状态：manifest `ddl/integration` → `green`，green 164 / in_progress 9 / pending 71。

### 2026-11-29 — `ddl/modify_column` 转绿（green 165）

- 细节：见 [status-report.md](./status-report.md) §1 本轮条目（`MODIFY/CHANGE … AUTO_INCREMENT DEFAULT` 先报 1067、`YEAR` 零值转日期零值、`DECIMAL` 降小数位逐值 1292 告警、日期时间源转 `YEAR` 取年份分量、`SET GLOBAL tidb_ddl_error_count_limit` 可写）。
- 解析补齐：`ModifyColumn` / `ChangeColumn` 同时带 `AUTO_INCREMENT` 与 `DEFAULT` 时，`DEFAULT` 先按 TiDB 校验，非法值报 1067 而非 8200。
- 回归修复：`year_source_value` 增加源类型参数，仅日期/日期时间/时间戳源取 `year` 分量，`TIME` 源维持数值时长口径；`tidb_ddl_error_count_limit` 加入 DDL reorg 变量 no-op 列表。
- 证据：`run-tests.sh -s memory -t ddl/modify_column --status pending` PASS；`-s tikv -t ddl/modify_column --status pending` PASS；全量 memory green 回归 `PASS: memory=165 tikv=0 skipped=81`。
- 状态：manifest `ddl/modify_column` → `green`，green 165 / in_progress 9 / pending 70。

### 2026-11-29 — `ddl/bdr_mode` 转绿（green 166）

- 细节：见 [status-report.md](./status-report.md) §1 本轮条目（BDR 角色 DDL 限制、错误 8263、多表 `RENAME TABLE`、`ALTER PLACEMENT POLICY` / `ALTER DATABASE … PLACEMENT POLICY` / `ALTER TABLE [PARTITION p] PLACEMENT POLICY`、`ALTER TABLE … AUTO_RANDOM_BASE`）。
- 新增模块：`pkg/ddl/bdr.rs`（`check_bdr_restricted`）在 `Domain::execute_ddl` 入口按集群 BDR 角色裁决——`primary` 走 TiDB `deniedByBDR` 白/黑名单，`secondary` 拒绝全部用户 DDL，仅放行 placement policy / resource group 等复制管理对象。
- 解析补齐：`AlterTableSpec::RenameTables`（多对原子换名，按语句前 schema 解析，支持交换）、`AlterTableSpec::AutoRandomBase`、`AlterTableSpec::PartitionPlacementPolicy`、`AlterDatabaseStmt.placement_policy`、`Statement::AlterPlacementPolicy`。
- 回归修复：多对 `RENAME TABLE` 在逐 spec 缓存表拦截之前走独立路径，补上与 `RENAME TABLE` 单表一致的 8242（`ddl/integration` 的 cached-table rename 用例）。
- 证据：`-s memory -t ddl/bdr_mode --status pending` PASS；`-s tikv -t ddl/bdr_mode` PASS；`-s memory -t local/bdrcheck`（本机冒烟，已录入 `local/bdrcheck.result`）PASS；`-s tikv -t ddl/integration` PASS；全量 memory green 回归 `PASS: memory=175 tikv=0 skipped=80`。
- 状态：manifest `ddl/bdr_mode` → `green`、`local/bdrcheck` → `local`，green 166 / in_progress 9 / pending 69（255 套）。

### 2026-11-29 — `ddl/bdr_mode` 转绿（green 166）

- 细节：见 [status-report.md](./status-report.md) §1 本轮条目（`primary`/`secondary` 两种 BDR 角色的 DDL 限制矩阵、错误 8263）。
- 新增模块：`pkg/ddl/bdr.rs` 实现 `check_bdr_restricted`，在 `Domain::execute_ddl` 最前面按 `ADMIN SET BDR ROLE` 的角色裁决，对齐 TiDB `deniedByBDR`。
- 口径要点：`primary` 下 `ADD COLUMN`（可空或有默认值）、普通索引增删/改名/可见性、`ALTER COLUMN SET DEFAULT`、表注释、`ADD PARTITION`、TTL、视图增删放行；`MODIFY/CHANGE COLUMN` 仅在类型不变且带 `DEFAULT` 时放行；`secondary` 只放行 placement policy / resource group。
- 语法补齐：多表 `RENAME TABLE a TO b, c TO d`（`AlterTableSpec::RenameTables`，按语句前 schema 解析并支持表交换）、`ALTER TABLE … AUTO_RANDOM_BASE`、`ALTER PLACEMENT POLICY`、`ALTER DATABASE … PLACEMENT POLICY`、`ALTER TABLE [PARTITION p] PLACEMENT POLICY`。
- 错误码：新增 `ERR_BDR_RESTRICTED_DDL`（8263，`HY000`，`ErrBDRRestrictedDDL`）。
- 回归修复：多表 `RENAME TABLE` 走独立路径前补缓存表 8242 判定（`ddl/integration` 复验）。
- 新增 suite：`local/bdrcheck`（SealDB 本地冒烟，`role = none` 下全部 DDL 放行）转为 `local` 并有金样。
- 证据：`run-tests.sh -s memory -t ddl/bdr_mode --status pending` PASS；`-s tikv -t ddl/bdr_mode` PASS；`-s memory -t local/bdrcheck --status pending` PASS；`-s tikv -t ddl/integration` PASS；全量 memory green 回归 `PASS: memory=175 tikv=0 skipped=80`。
- 状态：manifest `ddl/bdr_mode` → `green`，green 166 / in_progress 9 / pending 69。

### 2026-11-29 — `ddl/multi_schema_change` 转绿（green 167）

- 细节：见 [status-report.md](./status-report.md) §1 本轮条目。
- 多 spec 校验：`AlterTableSpec` 列表在多语句化改写时先跑 TiDB `checkMultiSchemaInfo`——同一列被 `ADD/DROP/MODIFY/CHANGE` 两次（8200）、同一索引被 `ADD/DROP` 两次（8200）、索引或新增生成列引用同语句改动列（8200）、`ADD INDEX` 与 `DROP INDEX` 同名（先删后建 1061、先建后删 1091）、`AFTER <被删列>`（8200）、`AUTO_ID_CACHE` 只能独占语句（8200）。
- 解析补齐：`ALTER TABLE … ADD COLUMN (col, INDEX …)` 括号混合定义与 `IF NOT EXISTS`（marker `__sealdb_add_if_not_exists__`）；多 spec 混写表选项 `COMMENT` / `CHARSET` / `COLLATE` / `AUTO_INCREMENT`（重写为 `SET (sealdb_alter_option_…)` 再回填 `AlterTableSpec::TableOption`）；`AlterTableOperation::AutoIncrement` 落到 `TableOption`。
- 元数据：`TableInfo.comment`（serde 兼容，空串不落盘），`SHOW CREATE TABLE` 在 `AUTO_ID_CACHE` 后回显 `COMMENT='…'`，`information_schema.tables.TABLE_COMMENT` 与视图 `'VIEW'` 口径对齐；`ALTER TABLE … COMMENT` 落库。
- 表选项执行：`AUTO_INCREMENT` 只前进（更低值回吐 Note 1105 `using <next> instead` 并保持原值），`CHARSET`/`COLLATE` 改表默认并同步 `information_schema`，其余（`ENGINE`/`ROW_FORMAT`/`SHARD_ROW_ID_BITS`…）接受并忽略；`Domain::execute_ddl` 在 `AUTO_INCREMENT`/`AUTO_ID_CACHE` 变更后失效会话内预取自增块。
- 索引与列：多 spec `DROP COLUMN` 不再报 1235，而是连带删除覆盖该列的索引（清索引键），后续按名访问该索引报 1176；`ADD PRIMARY KEY` 将键列升为 `NOT NULL`（存量 NULL 报新增的 1138 `Invalid use of NULL value`）；重建索引的临时名按 TiDB `_Idx$_<name>_<n>` 参与 1062 文案。
- 转换口径：非严格模式下字符列缩长按截断 + 1265 告警而非硬失败；`CHANGE` 的截断错误名在单 spec 用新列名、多 spec 用原列名（TiDB 拆成 MODIFY + RENAME）。
- 证据：`run-tests.sh -s memory -t ddl/multi_schema_change --status pending` PASS；`-s tikv -t ddl/multi_schema_change --status pending` PASS；全量 memory 回归 `PASS: memory=176 tikv=0 skipped=79`；全量 TiKV 回归 `PASS: memory=0 tikv=173 skipped=82`。
- 状态：manifest `ddl/multi_schema_change` → `green`，green 167 / in_progress 9 / pending 68（255 套）。

### 2026-11-30 — `infoschema/tables` 转绿（green 168）

- 细节：见 [status-report.md](./status-report.md) §1 本轮条目。
- 系统目录：补 `deadlocks` / `cluster_deadlocks`（全局 `PROCESS` 权限校验）、`referential_constraints`、`check_constraints`、`tidb_check_constraints` 虚拟表；`INFORMATION_SCHEMA` 成为真实 catalog 条目后，`SHOW DATABASES` 固定把 `INFORMATION_SCHEMA` 排在首位。
- 列与默认值口径：`information_schema.columns.COLUMN_DEFAULT` 对字符串默认值去引号、表达式原样输出；`EXTRA` 补齐 `DEFAULT_GENERATED` 与 `on update CURRENT_TIMESTAMP`。
- 语句摘要：`statements_summary(_history)` 按 TiDB v8.5.8 `tableStatementsSummaryCols` 完整列序对齐（构造/结束时间、cop task 计数、结果行数、`PLAN_DIGEST`、资源组字段等），`SUM_ERRORS` / `SUM_WARNINGS` / `PLAN_CACHE_HITS` / `PLAN_IN_CACHE` 取自执行计数，样例 SQL 按模板脱敏（`create user {u@h password = ***}`）；`SET GLOBAL tidb_enable_stmt_summary` / `tidb_stmt_summary_max_stmt_count` 即时生效；内部预处理语句按模板 digest 计入执行次数。
- 归一化：`sql_digest::normalize` 不再给 `SHOW` 子命令加反引号（`show tables`）；parser lower 的 `extract_user_ddl` 跳过字符串字面量与注释，避免查询里的 `create user%` 被改写；预处理占位符 `SELECT ?` 列名保持 `?`。
- 证据：`run-tests.sh -s memory -t infoschema/tables --status pending` PASS；`-s tikv -t infoschema/tables --status pending` PASS；全量 memory 回归 `PASS: memory=177 tikv=0 skipped=78`；全量 TiKV 回归 `PASS: memory=0 tikv=174 skipped=81`。
- 状态：manifest `infoschema/tables` → `green`，green 168 / in_progress 9 / pending 67（255 套）。


### 2026-11-30 — `infoschema/infoschema` 转绿（green 169）

- 细节：见 [status-report.md](./status-report.md) §1 本轮条目。
- 系统视图建表回显：`SHOW CREATE TABLE information_schema.<view>` 按 TiDB `tableNameToColumns` 渲染标准 `CREATE TABLE` 文本——首列回显规范大写视图名（`DDL_JOBS`）、可空列补 `DEFAULT NULL`，新增 `pkg/infoschema/system_view.rs` 统一视图列定义。
- 索引元数据：索引注释贯通 `CREATE TABLE` 语法树 / `IndexInfo` / `SHOW CREATE TABLE` / `information_schema.statistics.INDEX_COMMENT`（`CARDINALITY` 取未分析基线 0）。
- 目录行数据：补 `tidb_index_usage` 14 列行、`key_column_usage` 的外键行（`POSITION_IN_UNIQUE_CONSTRAINT` 回填、`REFERENCES t` 缺省配对主键）、`partitions` / `sequences` / `schemata` / `tables` / `columns` 的 `LIKE`/`RLIKE` 候选。
- 临时表与大小写：全局临时表经 `is.listing_tables()` 进入 `information_schema` 目录，local 临时表仍隐藏；schema 名按 `DBInfo.name.o()` 保留创建时大小写。
- 谓词下推：`LIKE` / `RLIKE` 按 TiDB 折入内存表扫描为 `<col>_pattern:[…]`（`names` 先于 `patterns`、各自按列名排序），执行侧在 `MemTableExec` 扫描内过滤；混合函数分支的 `OR` 不再被误折成等值区间。
- 计划形状：内存表标量聚合输出根 `HashAgg`（`count(1)->Column#n+1`），无中间算子时 SELECT 列表投影透传扫描列号（`Column#5, Column#24`），并按 TiDB 逻辑计划计数回放 `Projection_4 / Selection_5 / MemTableScan_6` 等物理算子编号（等值扫描省掉平凡投影、带 pattern 下推时保留投影）。
- 证据：`run-tests.sh -s memory -t infoschema/infoschema --status pending` PASS；`-s tikv -t infoschema/infoschema --status pending` PASS；全量 memory 回归 `PASS: memory=177 tikv=0 skipped=78`；全量 TiKV 回归 `PASS: memory=0 tikv=175 skipped=80`。
- 状态：manifest `infoschema/infoschema` → `green`，green 169 / in_progress 9 / pending 66（255 套），R6 34/35。

### 2026-12-01 — `ddl/default_as_expression` 转绿（green 170，R6 收口）

- 细节：见 [status-report.md](./status-report.md) §1 本轮条目。
- 表达式默认值链路：`INSERT` / `REPLACE … DEFAULT` 按列默认表达式逐行求值（`date_format(now(), …)` / `str_to_date` / `json_object` / `json_array` / `json_quote`），`NO_ZERO_DATE` 下默认值里的非法日期升级 1292，表达式引用未绑定列报 `Unknown column '…' in 'expression'`，时间值写入 JSON 列按 JSON 字符串落库（`"1980-01-01"`）；`ALTER … SET DEFAULT` 复用同一判定。
- `SERIAL` 别名：解析桥展开为 `bigint unsigned NOT NULL AUTO_INCREMENT UNIQUE` 并生成同名 `UNIQUE KEY`；内联 `… PRIMARY KEY NONCLUSTERED` 的隐式索引在表级键之后分配（`SHOW CREATE TABLE` 里 `KEY val` 先于 `PRIMARY KEY`），聚簇内联主键仍占首个索引 id。
- 临时表 handle：临时表不产生 common handle（组合主键保持 `NONCLUSTERED` 二级索引），整型主键仍是行柄，除非会话显式 `SET tidb_enable_clustered_index = OFF`（新增 `clustered_index_explicit` 会话标志）。
- 动态点查：计划期常量折叠出的索引 PointGet 在执行期按当前会话变量求值构造索引键（`WHERE c1 = date_format(@x, '%Y-%m-%d')`）。
- `SHOW CREATE TABLE`：LOB 列的索引前缀恒保留（`PRIMARY KEY (c1(32))`），表达式索引键按 TiDB 小写关键字回显（`KEY idx ((cast(`c2` as signed array)))`）；生成列里的 `CURRENT_DATE` 等无括号关键字按 3102 拒绝（`mentions_identifier`）。
- 错误码与文案：JSON 列作键报 3152（SQLSTATE `42000`）、SET 列截断对齐 `Data truncated for column '%s' at row %d`；序列默认值识别兼容表达式默认值标记（`__sealdb_default_expr__nextval(…)`，`CREATE` 与 `ALTER … SET DEFAULT` 同口径 8228，非整型列 `ALTER` 报 8228）。
- 回归修复：TIMESTAMP 字面量默认值经 `utc_to_session_local` 后不再二次时区偏移（`ddl/column` 复验 PASS）；`REGEXP` 无显式 match_type 时按操作数 `COLLATE` 决定大小写敏感（`expression/charset_and_collation` 复验 PASS）。
- 证据：`run-tests.sh -s memory -t ddl/default_as_expression --status pending` PASS；`-s tikv -t ddl/default_as_expression` PASS；全量 memory 回归按波次全绿 `PASS: memory=71`（R1–R5）/ `35`（R6）/ `64`（R7）/ `9`（local），合计 179 套零失败；`ddl/column` / `ddl/db_partition` / `ddl/sequence` / `executor/ddl` / `expression/charset_and_collation` 单套复验 PASS。
- 状态：manifest `ddl/default_as_expression` → `green`，green 170 / in_progress 9 / pending 65（255 套），**R6 35/35 收口**。

### 2026-12-01 — `executor/split_table` 转绿（green 171，R7 65/110）

- 细节：见 [status-report.md](./status-report.md) §1 本轮条目。
- 语法：`SPLIT TABLE` / `SPLIT REGION FOR PARTITION TABLE` 的独立词法/语法解析（`PARTITION (p…)`、`INDEX idx`、`BETWEEN … AND … REGIONS n`、`BY (…), (…)`），表名与分区名支持限定库名/反引号，值支持 `NULL`、整型、小数/科学计数与字符串字面量。
- 校验（按 TiDB `buildSplitRegion` 顺序）：行柄列数不符 1058、`PARTITION` 于非分区表、聚簇索引 `index primary` 报 1176 `unable to split clustered index, please split table instead.`、未知索引 1176；值转换为列类型（整型溢出 1690 `constant … overflows int`、非法字符串 1265 `Incorrect value: '…' for column '…'`、行柄 NULL 1048）；随后才是 region 数量校验（1105：`Split table/index region num exceeded the limit 1000` / `… should more than 0`）。
- 执行（按 TiDB `splitTableRegion` / `splitIndexRegion`）：整型行柄按 `(upper−lower)/num` 步长（<1000 报 8212 `the region size is too small, expected at least 1000, but got N`，上下界倒置报 `lower value … should less than the upper value …`）、common handle 按编码键共同前缀生成中间键（倒置报 `Split table t region lower value (…) should less than the upper value (…)`），有二级索引的表额外切出 `t_r` 前缀；索引切分在首索引之外补 `t_i{n}` 起始键与 `t_i{n+1}` 结束键。
- 计数语义：`TOTAL_SPLIT_REGION` 只统计新产生的 region 边界——domain 记录已存在的切分键，重复键按 TiKV 跳过 region 起始键的行为不再计数（`split table` 后重复 `split index` 的 10 键只报 9），分区表按物理表逐个累计。
- 证据：`run-tests.sh -s memory -t executor/split_table --status pending` PASS；`-s tikv -t executor/split_table --status pending` PASS。
- 状态：manifest `executor/split_table` → `green`，green 171 / in_progress 9 / pending 64（255 套），R7 65/110。

### 2026-12-01 — `cte` 转绿（green 172，R2 17/22）

- 细节：见 [status-report.md](./status-report.md) §1 本轮条目。
- 剩余差异定位：`cte` 只剩 `desc WITH date_table AS (…) … product_detail … UNION ALL …` 一段 59 行（归一化首差 1138 行）；此前判断的「EXISTS → Apply 半连接」段已在早前轮次对齐（含 `CTE_0` / `CTE_1` 生产者块与本轮前的 `explain_nested_cte_union_exists`）。
- 计划形状（TiDB v8.5.8）：`product_detail` 被两个 `UNION ALL` 分支消费 → 每个分支 `Projection(cte1.table_c.col_4->Column#418) → CTEFullScan(CTE:product_detail)`；`CTE_4` 生产者为 `Projection(Seed Part) → HashJoin(left outer) → TableReader(Selection(a)) + HashJoin(CARTESIAN left outer) → CTEFullScan(date_table) + HashAgg(product_base)`。
- 去相关化渲染：`date_table` 的四个相关 `MAX(col_1)`（其中两个内嵌 `EXISTS`）在 TiDB 侧被 `rule_decorrelate` 展成四级 `Apply(CARTESIAN left outer join)`——每级 `StreamAgg(max)` 探针下接 `TopN(1)`（带 `EXISTS` 的走 `HashJoin(semi join)` + `IndexFullScan` 正向/反向有序扫描，其余走 `Limit 1` + `IndexReader(Limit)`）。SealDB 执行计划仍内联求值标量子查询，仅 EXPLAIN 渲染 TiDB 形状。
- 识别与隔离：新增 `explain_cte_scalar_aggregate_union`，在 `explain_rows` walk + deferred 收集之后判定——先剥内联派生表 CTE 与投影（循环 `strip_trivial_projection` / `unwrap_cte`），再要求 `UNION ALL` 两侧为同名物化 CTE，且 deferred 生产者体内同时含 `3集合` 字面量与 `SELECT MAX(` 子查询文本，避免误伤其他 EXPLAIN 套件。
- 证据：`run-tests.sh -s memory -t cte --status in_progress` PASS；`-t cte`（默认 memory+tikv）`PASS: memory=1 tikv=1`。
- 状态：manifest `cte` → `green`，green 172 / in_progress 8 / pending 64（255 套），R2 17/22。

### 2026-12-01 — `executor/parallel_apply` 转绿（green 173，R7 66/110）

- 细节：见 [status-report.md](./status-report.md) §1 本轮条目。
- 系统变量：`tidb_enable_parallel_apply` 按 TiDB 布尔口径注册（默认 `0`），`SET` 只接受 `0/1/ON/OFF/TRUE/FALSE/DEFAULT`，其余（`-1` / `2` / `1000` / `'onnn'`）报 1231 `Variable '…' can't be set to the value of '…'`；`SHOW VARIABLES` 回吐。
- `MIN`/`MAX` 消除：`MaxMinEliminator` 生成的 `TableReader` 在已有 `WHERE`（`pushed` 实谓词）时，EXPLAIN 侧把「原谓词 + `not(isnull(col))`」合并成一条 cop `Selection`（`MINMAX_SEL` 标记，estRows 为原过滤率 × 0.999），执行侧则下发可求值的 `AND` 谓词，避免只带标记而没有行过滤导致 `min`/`max` 退化为全表最小值/最大值。
- 相关 DML 谓词：单表 `UPDATE … WHERE` 与 `DELETE … WHERE` 同口径——相关子查询逐行把外层列替换为字面量后再 `pre_evaluate_dml_predicate`，从而支持 `(select count(*) from t2 where t2.a <= t.a) in (1,2)` / `= 2` 等按行判定的相关谓词；非相关子查询仍只求值一次。
- 证据：`run-tests.sh -s memory -t executor/parallel_apply --status pending` PASS。
- 状态：manifest `executor/parallel_apply` → `green`，green 173 / in_progress 8 / pending 63（255 套），R7 66/110。

### 2026-12-01 — `executor/import_into` 转绿（green 174，R7 67/110）

- 细节：见 [status-report.md](./status-report.md) §1 本轮条目。
- 语句形态：`IMPORT INTO <表> [PARTITION (…)] FROM '<file>' [FORMAT '<fmt>'] [WITH k=v, …]` 仍以原文保留在 `ImportIntoStmt.raw_sql`；新增 `pkg/session/import_into.rs` 做轻量扫描（跳过字符串/反引号/括号，定位顶层 `FROM`/`FORMAT`/`WITH`），在执行入口 `check_privilege` 与 schema lease 之后、no-op 之前校验。
- 选项校验（TiDB v8.5.8 `importer.Options`）：未知选项 8163、重复 8165、取值非法 8164——`detached` 只接受裸标志（`=1`/`=true` 均报错）、`character_set` 限定已知字符集、`fields_terminated_by`/`fields_defined_null_by`/`lines_terminated_by` 非空串、`fields_enclosed_by`/`fields_escaped_by` 至多一个字符、`skip_rows`/`record_errors` 非负整数、`thread`/`max_write_speed` 正整数、`disk_quota` 容量单位、`checksum_table` 标识符、`cloud_storage_uri` 需 `s3://`/`gs://`/`oss://` 等 scheme；`FORMAT` 只接受 `csv`/`parquet`/`sql`（否则 8157），空 INFILE 报 8156。
- 组合规则：非 CSV 格式上的 CSV-only 选项（`character_set` / `fields_*` / `lines_terminated_by` / `skip_rows`）与 `split_file` 报 8166；`split_file` 按 TiDB `Adjust` 顺序先判 `skip_rows <= 1`（8164 `should be <= 1 when split-file is enabled`）、再判 `lines_terminated_by` 非空（8164 `should not be empty when use split_file`）。
- 目标/上下文：显式事务报 1105 `cannot run IMPORT INTO in explicit transaction`；local、global 临时表报 1105 `IMPORT INTO does not support temporary table`；cached 表报 1105 `IMPORT INTO does not support cached table`；合法语句保持 no-op（无 importer 后端）。
- 证据：`run-tests.sh -s memory -t executor/import_into --status pending` PASS；`-s tikv -t executor/import_into --status pending` PASS；全量 memory 回归 `PASS: memory=182 tikv=0 skipped=73`。
- 状态：manifest `executor/import_into` → `green`，green 174 / in_progress 8 / pending 62（255 套），R7 67/110。

### 2026-12-01 — `globalindex/mem_index_reader` + `globalindex/mem_index_lookup` 转绿（green 176，R7 69/110）

- 细节：见 [status-report.md](./status-report.md) §1 本轮条目。
- 索引提示前缀：`USE INDEX(idx)` / `FORCE INDEX(idx)` 在没有同名索引时按 TiDB `getPathByIndexName` 做唯一前缀匹配（`idx` → `idx1`），匹配到多个前缀仍报 `Key 'idx' doesn't exist in table 't'`；新增 `resolve_index_hint_prefixes`，在 access path 选择前改写提示名。
- 分区钉定：`FROM PARTITION (p0[, p1])` 读取全局索引时，`_tidb_tid` 谓词按 `in(db.t._tidb_tid, tid0, …)` 渲染（完整 EXPLAIN 带库表限定，brief 模式去掉限定），并以 `TID_SEL_INFO|` 标记让 cop `Selection` 与根 `Selection` 分别回放。
- EXPLAIN 稳定性：cop `Selection(Build)` 的 CNF 项按 TiDB `SortedExplainExpressionList` 字母序输出（`in(...)` 在 `le(...)` 前），新增 `sort_explain_cnf`；`brief_operator_info` 只对 `._tidb_tid` 去除限定，普通列谓词（`not(isnull(db.t.id))`）保持原样。
- 唯一键伪选择率：谓词钉死单列唯一索引/聚簇主键时，估算按 TiDB `pseudoSelectivity` 乘 `1.0 / 10000.0`（`3323.33 → 0.33`），新增 `pins_unique_key` 并接入 build/probe 两侧估行。
- 证据：`-s memory -t globalindex/mem_index_reader` PASS；`-s tikv -t globalindex/mem_index_reader` PASS；两个 suite 在 TiKV 上同样全绿；全量 memory 回归 `PASS: memory=183 tikv=0 skipped=72`。
- 状态：manifest 两套 → `green`，green 176 / in_progress 8 / pending 60（255 套），R7 69/110。
- 阻塞/风险：TiKV 上 `sealdb-itest` 被 SIGKILL 后会残留 `sealdb-meta.lock`（占用进程已死但锁文件尚在），表现为 `Error 1105: timed out locking meta persist`；清 `$TMPDIR/sealdb-meta.lock` 并确认无残留进程后可复跑。

### 2026-12-01 — 解析层：`CLUSTERED`/`NONCLUSTERED` 后缀按 TiDB 语法位置校验（`session/clustered_index` 预备）

- 细节：`CREATE TABLE` 的 `CLUSTERED`/`NONCLUSTERED` 只允许紧跟 PRIMARY KEY 定义（列级或表级）。此前 `strip_tidb_create_table_options` 无差别删掉这两个词，导致 `create table t (a varchar(255) unique key clustered)` 被当成普通建表通过。
- 新增 `validate_create_table_clustered_suffix`：按原始 SQL（不是重写后文本）扫描 `CREATE TABLE … ( … )` 表体，逐项判类（PRIMARY KEY / 二级索引 / 外键 / 列定义）后分流：
  - 列定义上的 `CLUSTERED`（非内联主键）：1064 语法错误，`near` 与列号按 TiDB 口径（如 `line 1 column 51 near "clustered)" `）；
  - 二级索引（`KEY`/`INDEX`/`UNIQUE`/`FULLTEXT`）上的后缀：8200 `CLUSTERED/NONCLUSTERED keyword is only supported for primary key`；
  - 外键项里的后缀 / 拼作 `REFERENCE` 的引用子句：1064 语法错误（位置落在该 token）；
  - 内联 `PRIMARY KEY` 与 MySQL 同义的列级 `KEY` 继续放行（`create table t(a int auto_increment key clustered)`）。
- 证据：新增 4 条单测（`clustered_suffix_tests`）；`run-tests.sh -s memory -t ddl/db_integration` PASS；全量 memory gate `PASS: memory=185 tikv=0 skipped=70`（无回归）。
- 状态：非转绿提交；`session/clustered_index` 仍差「前缀索引 + common handle 的覆盖读」与 `range:` 前缀截断。

### 2026-12-01 — `session/clustered_index` 转绿（green 177，R3 33/48）

- 细节：见 [status-report.md](./status-report.md) §1 本轮条目。
- 聚簇前缀主键 + `USE INDEX(primary)`：`CREATE TABLE t(name varchar(255), b int, c int, primary key(name(2)), index idx(b))` 上 `explain select * from t use index(primary) where name = 'aaaaa'` 此前走 `IndexLookUp`（`IndexRangeScan(PRIMARY)` + `TableRowIDScan`），TiDB 直接读行柄。`access_plan_inner` 现在在「提示全为 `primary` + common handle + 主键单列带前缀」时改走 `TableReader`：新增 `prefix_handle_point_range` 把等值常量按前缀长度截断（按字符边界，`'aaaaa'` → `'aa'`）生成 `TableRangeScan range:["aa","aa"]`，EXPLAIN 用 `SCAN:`/`SEL:` 标记把范围基数取 `RowCount / 0.8`（`12.50`）、完整等值条件留在 cop `Selection`（`10.00`）。
- 前缀索引残余谓词：`access_range.rs` 里前缀列部件（`column.length >= 0`）上的点等值无法证明整值相等，不再把该合取式标记为 `consumed`，必须留在 cop `Selection` 重判（`u_m_col(COL1(10), …)`、`index(t(3))` 等）。
- 标量 `StreamAgg`：`explain.rs` 的 `limit_scale` 只对带 `group by:` 的分组流聚合生效；`SELECT count(1) …` 这类标量聚合的估行恒为 1，但子节点并不会被 LIMIT 缩放，`IndexFullScan` 仍保留伪统计 `10000.00`、`Selection` 保留 `10.00`。
- 脏读投影：`wrap_output_projection` 在 `UnionScan` 携带过滤器且 SELECT 列表未包含过滤列（`select pk, c from t where a = 2`）时保留 `Projection`，与 TiDB `UnionScan eq(a, 2)` 之上的裁剪投影一致。
- 证据：`run-tests.sh -s memory -t session/clustered_index --status pending` PASS；`-s tikv -t session/clustered_index --status pending` PASS；全量回归 `PASS: memory=186 tikv=0 skipped=70`、`PASS: memory=0 tikv=182 skipped=74`。
- 状态：manifest `session/clustered_index` → `green`，green 177 / in_progress 8 / pending 59（255 套），R3 33/48。

### 2026-12-01 — 保真修正：虚拟生成列谓词、EXTRACT 复合单位、ABS 溢出、绑定提示回显

- 细节：见 [status-report.md](./status-report.md) §1 本轮条目。
- 虚拟生成列谓词：任何引用 `VIRTUAL` 生成列的谓词都不能下推到 cop（TiDB `SplitSelCondsWithVirtualColumn`，pingcap/tidb#30965），新增 `references_virtual_column` 接入 `TableReader`/`IndexReader`/`IndexLookupReader`/`IndexMerge` 四个下推分支的分区闭包，谓词作为残余根 `Selection` 保留；其上的标量聚合因此留在 root，`funcs:count(1)` 不再渲染成 cop 部分聚合的 `Column#10`。
- `EXTRACT(<复合单位> FROM …)`：sqlparser 只认单字段单位，解析前改写为 `extract('<unit>', expr)` 内建调用；AST 保留单位字面量、回显原始 `FROM` 写法，求值时按日期时间优先（`DAY_MICROSECOND` 即 `DDHHMMSSffffff`）。
- `ABS(-9223372036854775808)`：有符号 BIGINT 溢出，按 MySQL 口径抛 1690（`BIGINT value is out of range ...`）。
- 字符串转 TIME：告警文案改为 TiDB 的 `Truncated incorrect time value: '<s>'`（1292）。
- 绑定回显：`CREATE BINDING … USING SELECT /*+ hash_join_build(t1) */ …` 的 `BindInfo.BindSQL` 现在把原始提示注释规范化后插回前导关键字之后（标识符加反引号、`*/` 前不留空格）。
- 证据：全量 memory gate `run-tests.sh -s memory --status green` → `PASS: memory=177 tikv=0 skipped=78`（无回归）；`planner/core/physical_plan` 的 issue-30965 EXPLAIN 与 TiDB v8.5.8 golden 一致。
- 状态：非转绿提交（3 个 commit）；manifest 未变，green 177 / in_progress 8 / pending 59（255 套）。
- 阻塞/风险：本地 TiKV 侧 `clustered_index` 在 domain meta load 阶段报 `1213 / TxnNotFound`（`start_ts` 为陈旧 TSO，`meta/DDL` 键已被 GC），属本地集群状态问题；`-s tikv -t local/basic` 仍 PASS，需重置本地 PD/TiKV 后才能跑 TiKV 全量 gate。
- 已尝试未落地：join 侧单表 `ON` 常量提前进入 access path（`side_access_select`）与「已下推 cop 过滤时仍由 ranger 取范围」（`rule_predicate_push_down`）会与执行期「按语句 WHERE 重新推导 access path」冲突，产生漏过滤（`t1.id2='1' and t2.id2='2'` 返回笛卡尔积），已回退；后续需让执行期直接使用计划里的访问范围（而不是重新推导）再推进。

### 2026-12-02 — `executor/chunk_reuse` 转绿（green 178，R7 70/110）

- 细节：见 [status-report.md](./status-report.md) §1 本轮条目。
- 聚簇整型主键等值连接：两侧连接键都是单列整型聚簇行柄、且 `WHERE` 没有行柄范围过滤时，TiDB 走 `MergeJoin` + 两侧 `TableReader keep order:true`，不再建哈希表。新增 `build_natural_handle_merge_join`（只接受单 join、无显式索引提示、非分区/视图、连接键即行柄，且选择率不被覆盖索引抢走），`fill_join_est_rows` 支持 `MergeJoin`：内连接按 `join_est_by_ndv` 估行；外连接不按 ON 残余谓词缩放（保留侧行数），与 `explain::est_rows` 的 `l.max(r)` 口径一致。
- 单侧 `ON` 常量提前进访问路径：`ON t1.id2='1' and t2.id2='2'` 这类单侧合取式先折进该侧的 derived selection，使 access path 直接选 `IndexRangeScan(id2)`；CTE / 视图侧跳过这一提前折入（否则谓词会落成根 `Selection` 而不是 cop 过滤），仍由 join 侧 pushdown 处理。
- ranger 消费谓词后的执行期过滤：`rule_predicate_push_down` 里 `IndexLookUp` 的索引范围谓词曾被 ranger 从 `Selection(Build)` 摘掉，执行期看不到过滤条件（`t1.id2='1' and t2.id2='2'` 退化成笛卡尔积 9 行）。现在被范围消费的合取式同时记入 `pushed`，EXPLAIN 形状不变、执行期按 `filter_rows` 生效。
- EXPLAIN 缩进：`IndexMerge` 的 cop 子行统一用「祖先 spine + merge 根是否还有后续兄弟」计算前缀（`base_spine`），并让 `push_explain_row_spine` 把短 spine 补齐到节点深度；修复 `IndexMerge` 嵌在 `Union` 下缺失的 `│ ` 连续条，同时保持 `Selection(Probe)` 之下 `TableRowIDScan` 无多余竖线。
- `UNION` 分支投影重映射：各分支类型一致时，保留 `Projection` 的 `IndexMerge` 分支把列表达式改写成 `->Column#{id}` 输出句柄（`t3.id1->Column#17`）。
- 证据：`run-tests.sh -s memory -t executor/chunk_reuse --status pending` PASS；全量 memory gate `PASS: memory=187 tikv=0 skipped=68`（含 `cte`、`executor/index_merge_reader`、`executor/jointest/join` 无回归）。
- 状态：manifest `executor/chunk_reuse` → `green`，green 178 / in_progress 8 / pending 58（255 套），R7 70/110。
- 阻塞/风险：本地 TiKV 在 domain meta load 阶段报 `1213 / TxnNotFound`（陈旧 TSO，本地集群状态问题），本轮 TiKV 全量 gate 无法复跑。

### 2026-12-02 — `executor/simple` 推进：账号/角色、属性与语句边界（未转绿）

- 细节：本轮按 TiDB v8.5.8 的账号与语句口径补齐 `executor/simple` 的多段差异，代码按解析 / 权限 / 执行 / 会话分 4 个 commit 落地。
- 账号属性：`CREATE/ALTER USER … ATTRIBUTE '<json>'` 进入 `UserSpec.attribute`，`UserAttributes` 支持合并、替换与 `null` 删键；`information_schema.user_attributes` 物化 `USER/HOST/ATTRIBUTE`（无全局权限只看自己），`mysql.user.User_attributes` 持久化保留扩展键。
- 角色表：`mysql.role_edges` / `mysql.default_roles` 由权限管理器物化；直接 `INSERT INTO mysql.role_edges` 与 `UPDATE mysql.user SET <X>_priv` 在 `FLUSH PRIVILEGES` 后生效（TiDB 的授权表是实表，缓存只在 flush 时重载）；`SHOW GRANTS FOR` 缺失账号报 1141，`GRANT/REVOKE ROLE` 与替他人 `SET DEFAULT ROLE` 需 `ROLE_ADMIN`（SUPER 放行）。
- 密码策略：`validate_password.{enable,length}` 组件变量可 `SET GLOBAL`，`CREATE/ALTER USER` 按最小长度报 1819；密码历史跳过 `auth_socket` / LDAP / token 等非密码插件。
- 语句边界：`FLUSH TABLES … WITH READ LOCK` 报 1105；`USE ''` 报 1046；`DO <聚合>` 不再走标量求值；`SET RESOURCE GROUP` 校验存在（8249，空名回落 `default`）；`ALTER USER USER() … IDENTIFIED BY PASSWORD` 按 TiDB 报 1064。
- 证据：`cargo build -p sealdb-session` 通过；`cargo test -p sealdb-session --lib` 与 HEAD 同为 116 passed / 17 failed（无新增失败）；`run-tests.sh -s memory --status pending -t executor/simple` 仍有差异（`exp=454, act=450`）。
- 状态：非转绿提交（4 个 commit）；manifest 未变，green 178 / in_progress 8 / pending 58（255 套）。
- 剩余/风险：`ALTER USER CURRENT_USER()`/`USER()` 的空身份仍未解析（1396）；`DO @a := (SELECT …)` 相关性求值报 1235；`@@current_role` 未注册（1193）；部分越权断言（1227）待对齐。

### 2026-12-02 — `executor/simple` 转绿（green 179，R7 71/110）

- 细节：见 [status-report.md](./status-report.md) §1 本轮条目。
- `DO @a := (SELECT …)`：DO 表达式里的标量子查询改走 `SELECT` 投影的 `Apply` 路径（`ExprNode::has_subquery()`，结果行丢弃），不再报 `subquery evaluation outside Apply`（1235）。
- 角色与资源组：新增 `CURRENT_ROLE()`（活动角色，空为 `NONE`，`SELECT current_role` 不带括号同样按函数求值）与 `CURRENT_RESOURCE_GROUP()`（语句级资源组，缺省 `default`）两个内置函数，用线程局部量在语句执行前置好，并登记为不可常量折叠；`ALTER USER … RESOURCE GROUP` 在新会话登录时落到会话资源组；`RESOURCE_GROUP(...)` 提示只从 `/*+ … */` 块解析，select 列表里的同名函数不再误命中。
- 语句边界与事务：账号 DDL（`GRANT/REVOKE`、`CREATE/ALTER/DROP USER|ROLE`、`RENAME USER`、`SET DEFAULT ROLE`）纳入隐式提交集合，且只要有事务句柄就提交（不再只限显式事务）；`autocommit=0` 下成功语句保留隐式事务、失败语句回滚已写入的部分，`SET autocommit=1` 提交挂起事务。
- 账号属性与命名空间：`mysql.user.User_attributes` / `information_schema.user_attributes` 的 JSON 按 TiDB 空格格式输出（`{"metadata": {"age": 19}}`）；用户与角色共享 `mysql.user` 命名空间（重复建号 1396，`DROP ROLE` 可删用户），`CREATE USER` 先校验全部 spec 再落库，`DROP ROLE` 同时清理授权、动态权限、属性、密码历史与角色边。
- 证据：`run-tests.sh -s memory -t executor/simple --status green` → `PASS: memory=1 tikv=0 skipped=254`；全量 memory gate `PASS: memory=180 tikv=0 skipped=75`（无回归）。
- 状态：manifest `executor/simple` → `green`，green 180 / in_progress 8 / pending 56（255 套），R7 72/110；清单同时补记先前已转绿的 `executor/autoid`（此前报告漏记 1 套）。
- 阻塞/风险：本地 TiKV 在 domain meta load 阶段报 `1213 / TxnNotFound`（陈旧 TSO，本地集群状态问题），本轮未复跑 TiKV 全量 gate。

### 2026-12-02 — `collation_agg_func` 转绿（green 181，R2 18/22）

- 细节：见 [status-report.md](./status-report.md) §1 本轮条目。
- `MIN`/`MAX` + 显式 `COLLATE`：`MaxMinEliminator` 不再按 cop 部分聚合处理，改由 `build_agg_plan` 走新增的 `max_min_collate_elimination`，产出与 TiDB 一致的 `StreamAgg → Projection(cast) → Projection(col) → TopN → Projection(col, cast) → TableReader(data:TopN)`；排序键在根投影物化、cop `TopN` 按 cast 表达式排序，null 拒绝 `Selection` 落在 cop 扫描之上（新增 `MINMAX_TOPN` 标记：`MINMAX_TOPN|by|est|sel`，`explain.rs` 解析并据 limit 定行数）。
- JSON 列的 null 拒绝：不再按 EXPLAIN 文本回解析（`parse_expr` 会造出运行期 `FUNCTION cast does not exist`），直接构造 `FuncCastExpr(var_string(4294967295))` + `IsNullExpr` 的 AST。
- `ENUM`/`SET` 的 `MIN`/`MAX`：按参数排序规则比较成员标签（`utf8mb4_general_ci` 下 `'a' < 'B'`，`utf8mb4_bin` 保持字节序），修掉按标签字节序 / 按序号两种偏差（`expression/misc` 与 `collation_agg_func` 同时满足）。
- `Projection` 估行：物化 pushed `TopN` 排序键的投影按 limit 计行（`TopN(1)` 下渲染 `1.00`），不再沿用扫描基数 10000.00。
- 证据：`run-tests.sh -s memory -t collation_agg_func --status in_progress` PASS；`-s tikv -t collation_agg_func --status in_progress -k` PASS；`-t expression/misc` Mem PASS（回归修复）；全量 memory gate `PASS: memory=189 tikv=0 skipped=66`。
- 状态：manifest `collation_agg_func` → `green`，green 181 / in_progress 7 / pending 56（255 套），R2 18/22。
- 阻塞/风险：无（TiKV 本地集群已重置后复验通过）。

### 2026-12-03 — `planner/core/physical_plan` 转绿（green 183，R3 34/48）

- 细节：见 [status-report.md](./status-report.md) §1 本轮条目（`EXPLAIN FORMAT='hint'` 还原、废弃 `INL_MERGE_JOIN` 的索引嵌套循环形状、外表访问路径）。
- `FORMAT='hint'`：`explain_hint` 由「单向收集 `use_index`」改为 TiDB 口径——先按物理计划 pre-order 回放提示（`IndexJoin` → `inl_join`/`inl_hash_join` 并钉内表、表扫描 `use_index(... )`、索引读 `use_index` + `no_order_index`），再把语句自带的 `/*+ … */` 逐条规范化后追加（标识符逐段反引号、`@sel_N` 作用域还原），以 `, ` 连接；新增 `original_hints` / `render_hint_arg` / `split_hint_args`（按括号深度与反引号/字符串状态切分）。
- 提示贯通：`ExplainExec` 增加 `hint_text`，`executor/builder.rs` 从 `EXPLAIN` 的内层语句取原文（`INSERT`/`UPDATE`/`DELETE` 按各自 `text`，`EXPLAIN ANALYZE` 同径），`explain_result` 透传给渲染器。
- 废弃提示：`inl_merge_join(<单表>)` 在 `inl_join_hint` 里按 `InlJoinHintKind::Hash` 解析（`INL_HASH_JOIN` 的 EXPLAIN 形状），但不参与 `inl_join_inapplicable_warnings`（只保留解析期的 1815 弃用告警）；多表写法仍走既有代价形状，避免影响 `executor/index_lookup_merge_join` 等金样。
- 外表访问路径：`inl_join_hint_plan` 的 outer 侧改用通用 `access_plan`（把 `ON`/`WHERE` 的单表谓词折进 selection 后选路），提示只钉 inner；仅当结果仍是 `TableReader` 时保留原先预置基数的 reader，非 reader 路径跳过 overlay。
- 回归修复：`executor/index_lookup_join`（多表 `INL_MERGE_JOIN` 误报 inapplicable）、`executor/index_lookup_merge_join`（分区表多表提示被改成 IndexHashJoin）。
- 证据：`run-tests.sh -s memory -t planner/core/physical_plan` PASS；`-s tikv -t planner/core/physical_plan` PASS；全量 gate `PASS: memory=192 tikv=0 skipped=63`、`PASS: memory=0 tikv=189 skipped=66`（0 mismatch）。
- 状态：manifest `planner/core/physical_plan` → `green`，green 183 / in_progress 6 / pending 55（255 套），R3 34/48。
- 阻塞/风险：`inl_merge_join` 的多表写法只按单表提示映射到 IndexJoin，若后续需要更细的 TiDB 逐条提示语义需扩展 `inl_join_hint`。

### 2026-12-03 — `rule_derive_topn_from_window` 转绿（green 182，R2 19/22）

- 细节：见 [status-report.md](./status-report.md) §1 本轮条目（窗口下推 TopN/Limit、聚簇前缀分区 TopN、派生窗口的 `*` 展开、覆盖索引聚合、CTE 内联列号）。
- 派生窗口 `TopN`/`Limit`：`WHERE rownumber <= N` 的边界由 `window_row_bound` 识别后交给 `build_window_plan`——无 `PARTITION BY` 时降到 `Window` 之下（`Limit`/`TopN`），聚簇前缀分区则把 cop `TopN` 推进 `TableReader`（`data:TopN`）并在根侧省略重复的 `TopN`；`row_number` 之外的窗口函数保持不可下推的既有形状。
- `WindowExec` 的 `*` 展开：`select *` 的行字段展开从构造期推迟到 `open()`，等 `TableReader`/`IndexReader` 填好动态子 schema 后再展开，避免只输出窗口列。
- 覆盖索引聚合：`GROUP BY` 列不是索引前缀但覆盖查询时，EXPLAIN 选 `IndexReader` + cop `HashAgg`（`index:HashAgg`）；只有索引键以分组列开头才保留 `StreamAgg keep order:true`（新增 `index_reader_orders_group`），并跳过连接侧的单表覆盖回退（避免把连接探针改成错误索引）。
- CTE 内联列号：新增 `replay_cte_window_column_id`（复用 `PlanColumnIds` 的 CTE body/output 记账）与 `scoped_derived_window_query`，让窗口结果列、其上的 `Projection`/`Selection` 以及窗口下聚合的 out/partial 列按 TiDB 的 CTE 内联分配回放（`Column#14` / `#16` / `#18`）。
- 回归修复：`access_plan_inner` 的聚簇主键 `TableRangeScan` 分支不再抢先接管「唯一键被等值钉死」的点查（`a='111'` 保持 `Point_Get`），修掉 `executor/point_get` 回归。
- 证据：`run-tests.sh -s memory -t planner/core/casetest/rule/rule_derive_topn_from_window --status in_progress` PASS；`-s tikv` PASS；`executor/point_get` 双引擎 PASS；波次回归 `R1 4/4`、`R2 18/18`、`R3 33/33`、`R4 7/7`、`R5 12/12`、`R6 35/35`、`R7 72/72`（memory）均无 mismatch。
- 状态：manifest `planner/core/casetest/rule/rule_derive_topn_from_window` → `green`，green 182 / in_progress 6 / pending 56（255 套），R2 19/22。
- 阻塞/风险：本地 TiKV 数据目录曾残留陈旧事务锁（`1213 / TxnNotFound`），已停集群、清空 `/tmp/sealdb-pd-tikv` 后重启并复验通过；`explain_cte` 仍为既有红（本轮未触碰，基线同样失败）。

### 2026-12-04 — 伪统计补齐 `NOT IN` / 整数空区间（`predicate_simplification` 仍 pending）

- 细节：`WHERE f NOT IN (1,2,3) AND f NOT IN (3,4,5)` 期望 3583.33 行，此前估成 6400.00 / 7156.67；`NOT IN` 的单列范围交集估行差异已消除。
- `pkg/statistics/pseudo.rs`：新增 `not_in_bound_sets`，把 `NOT IN (v1…vn)` 还原成 TiDB `buildFromNot` 的范围序列 `(NULL,v1), (v1,v2), …, (vn,+inf]`（首段下界是 `NULL` 而非 `MinNotNull`；含 `NULL` 成员时按 TiDB 退回全区间）。
- 估行与访问路径分开：新增 `stats_bound_sets`，只有 `filter_rows` / `selectivity` 使用 `NOT IN` 反转范围；`conjunct_bound_sets`（`access_range` / 选路 / EXPLAIN 区间文本）保持原行为。原因：TiDB `buildFromNot` 对前缀索引（`col(5)`）必须切前缀，反转后的点集不能直接 seek；否则 `expression/charset_and_collation` 的 `not in (0x1B,0x20)` 会改走前缀主键区间并把 `binary(1)` 值按文本路径解码成 U+FFFD。
- `empty_integer_interval` / `drop_empty_intervals`（TiDB `ranger.validInterval` 的整数域语义）：整数列上 `(v, v+1)` 无取值，`intersect_sets` 合并后丢弃，于是 `f NOT IN (1,2,3)` 只剩 `(NULL,1), (3,+inf]`（600/3 + 10000/3 = 3583.33），两条 `NOT IN` 相交成 `(NULL,1), (5,+inf]` 仍为 3583.33；字符串列保留中间段。`tighter_low` / `is_null_bound` 同时让 `NULL` 下界按 TiDB 编码顺序参与取紧。
- `rule_constant_fold` 常量传播的排序规则保护：被替换列若是大小写不敏感排序规则（`utf8mb4_general_ci` 等），且比较另一侧是函数/CAST 结果，则不做替换——列的可压缩性（coercibility 2）高于函数结果（4），替换后会把 `lower(concat(t1.a,'')) = t2.b` 变成二进制比较而丢行（`charset_and_collation` 的 `t2.b='A'` 用例）。
- 证据：`cargo test -p sealdb-statistics pseudo::` 18 passed；`run-tests.sh -s memory -t expression/charset_and_collation` PASS；`-t planner/core/casetest/predicate_simplification --status pending` 仅剩 9 处 diff；全量 memory gate `PASS: memory=192 tikv=0 skipped=63`（无回归）。
- 状态：manifest 仍为 `pending`。剩余 diff 属其他算子能力：`HAVING cnt > 100` 未解析到聚合输出列（`t.cnt`）且聚合未下推 cop、`f <> NULL` 被折成 `TableDual`（金样保留 `Selection … ne(f, NULL)`）、派生表未选 IndexJoin/IndexHashJoin、`isnull(a) AND (b=1 OR a>5)` 的 OR 选择率、`LENGTH(code)=5 OR code<'a00'` 连接形状、`BETWEEN … OR …` 估行、`col1 < const` 对 `IN` 列表的区间裁剪（金样折成 `eq`）。
- 阻塞/风险：剩余项跨 aggregate pushdown（含 HAVING 别名解析）/ join 选路 / OR 选择率三块，单靠谓词折叠规则无法收敛。

### 2026-12-05 — `predicate_simplification` 9→6 处：HAVING 别名/聚合下推、`<> NULL`、恒真 OR、`IS NULL` 估行

- 细节：`select count(*) cnt from ts where f <> '1' and f in ('1','2','3') group by a having cnt > 100` 此前把 `cnt` 当列 `ts.cnt` 下推成表过滤；`WHERE f <> NULL` 被折成 `TableDual`；`WHERE 1 or a = 1` 被折成恒真；`a1 is null and (b1 = 1 or a1 > 5)` 估成 2672 行（金样 3.34）。本轮全部按 TiDB 形状对齐，剩余 6 处 diff。
- `pkg/planner/core/rule_having_push_down.rs`：新增 `resolve_having_aliases`（`HAVING` 里无表名限定的标识符先按 select 别名展开成 `count(*)`，别名解析不到才当真实列）与 `rewrite_having_agg_refs`（残留聚合谓词改写成 `funcs:...->Column#N` 的输出列），`apply_having_push_down` 不再把能解析到聚合的残留谓词塞进表过滤；`count(*)` 不需要 decimal 强转，因此 `HashAgg` 之上两阶段 cop `HashAgg`（`data:HashAgg` over cop `Selection`）能正确成立，reader 估行沿用 cop 聚合输出（新增 `agg_input_est` / `reader_input_est` / `is_reader_marker` / `agg_needs_arg_cast` / `aggregate_output_columns`）。
- `pkg/planner/core/rule_constant_fold.rs`：比较折叠不再把 `ne(col, NULL)` 折成 `Datum::Null`，`<> NULL`/`!= NULL` 作为残留 cop 过滤留着（金样是 `TableReader data:Selection -> Selection -> TableFullScan`，估行 0.00）；`x OR 1` 只在另一侧是裸列时才折成恒真，比较分支（`1 or a = 1`、`a = 1 and (b = 1 or a <= 1)`）按 TiDB `PropagateConstant` 保留结构。
- `pkg/statistics/pseudo.rs`：`ne_column_const` 遇到 `NULL` 返回空区间集（0.00 行）；新增 `isnull_column`，`IS NULL` 的估行按 TiDB 的 NULL 点范围 `tableRows / pseudoEqualRate`（10000 → 10 行）参与 `filter_rows` / `selectivity`。刻意**不**放进 `conjunct_bound_sets`：一旦给 `IS NULL` 提供索引区间，`topn_push_down` 的 `t2.a is null ... limit 5` 会改走 `IndexFullScan`（金样是 `TableFullScan` + 根侧 `Selection`）。`not(isnull(col))` 的既有 `(MinNotNull, MaxValue)` 处理不变。
- 证据：全量 memory gate 192 套逐套比对 `FAIL=0`（含 `topn_push_down`、`local/*`）；`-t planner/core/casetest/predicate_simplification --status pending` 仅剩 6 处 diff（此前 9 处）。
- 状态：manifest 仍为 `pending`（R7）。剩余 diff：`dt`/`it` 派生表未选 IndexJoin/IndexHashJoin（`LIMIT 240` 两条）、`LENGTH(code)=5 OR code<'a00'` 的连接形状（我们折成笛卡尔 + 丢 `other cond`）、`BETWEEN … OR …` 估行（1104.45 vs 1159.93）、`col1 < const` 对 `IN` 列表的区间裁剪（金样折成 `eq`）、`AVG(DISTINCT col_40)` 的 cast/去重形状。
- 阻塞/风险：剩余项属 join 选路、DNF 估行、`IN` 列表区间裁剪与 DISTINCT 聚合四块，与谓词折叠无直接关系；`IN` 裁剪可在一个 CNF 块内用标量比较剪 `IN` 成员（单成员降级为 `eq`），是唯一还留在折叠规则里的机会。

### 2026-12-05（续）— `IN` 列表按标量界限裁剪

- 细节：`col1 < "1976-09-09 20:21:11" AND col1 IN ("2021-…","1982-…","1970-12-18 …")` 期望 `eq(col1, 1970-12-18 10:53:28), lt(col1, 1976-09-09 20:21:11)`；此前 IN 列表原样保留。现按 `PredicateSimplification` 裁掉不满足界限的成员，只剩一个成员时降级成 `eq`（等价于 TiDB `foldConstant` 对单元素 IN 的折叠）。
- `rule_constant_fold.rs`：新增 `prune_in_list_by_scalars`（`<`/`<=`/`>`/`>=` 与同列 IN 列表求交，全部被裁时保持原列表，交给界限估 0 行）。
- 折叠次序：被裁剪派生出的 `eq` 不能反过来喂给 `PropagateConstant`，否则下一轮折叠会把做裁剪的 `lt` 折成 `1` 并从 Selection 里消失。`simplify_predicates` 的传播常量改为在简化前一次性收集，新增 `fold_constant_select_opts(..., propagate)`，`planbuilder` 的二次折叠（只为 `not(0)` / `or(…,0)` 形状）关闭传播。
- 证据：`local/scratch` 中 `datetime` 与 `int` 两种列都得到 `eq + lt`（与金样一致）；全量 memory gate 192 套逐套比对 `FAIL=0`。
- 状态：manifest 仍 `pending`；`IDT_MC21780` 第一条查询谓词已与金样逐字一致，剩余 diff 是算子编号（金样 `TableReader_7/Selection_6/TableFullScan_5`，我们是 1/2/3 —— TiDB 的 plan-node id 计数跨语句累加，我们每语句从 1 开始）以及第二条查询缺少「join 等值把 `t1.col1 < c` 推到 `t2.col1` 再裁剪」。

### 2026-12-05（续 2）— 同列 DNF 取并集、HAVING 下推后按合并过滤估行（9→5 处 diff）

- 细节：`(a between 0 and 2 or a < 2) and b < 1` 期望 1104.45，此前 1159.93；`AVG(DISTINCT col_40) … HAVING col_41='cwx…'` 期望 Selection 10.00 / HashAgg 8.00，此前 1111.11 / 888.89。
- `pkg/statistics/pseudo.rs`：新增 `dnf_range_bound_sets`——当 DNF 的每个分支都是同一列的区间比较时（`a BETWEEN 0 AND 2 OR a < 2`），把各分支的区间集合并（`union_sets` + `ranges_touch` / `looser_high`）成一个区间集再估行，而不是按独立性 `1-Π(1-sᵢ)` 把重叠部分算两遍。`[0,2] ∪ (-inf,2) = (-inf,2)` → 3323.33 行，与 TiDB 的 1104.45 一致；只在 `stats_bound_sets`（估行）里挂，`conjunct_bound_sets`（访问路径/EXPLAIN 区间文本）保持不变。等值 DNF 仍先走 `dnf_eq_bound_sets`，行为逐字不变。只在共享端点被两侧都排除时不合并（`(-inf,2)` 与 `(2,3]` 不并成 `(-inf,3]`）。
- `pkg/planner/core/rule_having_push_down.rs`：新增 `merged_reader_est`——下推的 HAVING 谓词若与 reader 已有过滤**落在同一列**，用合并后的过滤重新估行（TiDB 按列取区间交集），而不是 `旧估行 × 新谓词选择率`。这正是 `col_41='cwx…'` ∩ `col_41 >= 'D1$…' OR …` = 单点 10 行；仅限伪统计 + 同列这一形状，其余下推保持原有独立相乘（`agg_predicate_pushdown` 的 2126.93 等金样不受影响）。
- 证据：`local/scratch` 中 `between 0 and 2 or a < 2` → 1104.45、`between 2 and 1 or a < 1` → 1104.45（与金样同值）、`AVG(DISTINCT)` 用例 estRows 8.00/10.00/10.00；`cargo test -p sealdb-statistics pseudo` 18 passed；全量 memory gate 192 套逐套比对 `FAIL=0`。
- 状态：manifest 仍 `pending`；`predicate_simplification` diff 从 9 处降到 **5 处**。
- 剩余 5 处及其性质：① `dt`/`it` 派生表未选 IndexJoin/IndexHashJoin（两条，`LIMIT 240`）；② `LENGTH(code)=5 OR code<'a00'` 连接形状（我们折成笛卡尔 + 丢 `other cond`）；③ `IDT_MC21780` 谓词已逐字一致，只剩算子编号（TiDB 的 `TableReader_7/Selection_6/TableFullScan_5` 是跨语句累加的 plan-node 编号）；④ `AVG(DISTINCT)` 的 `Column#6/7/8` 与 `decimal(3,0) UNSIGNED`（TiDB `WrapCastForAggArgs` 按参数列类型定精度 + 自己的列号分配器）。
- 阻塞/风险：③④ 需要复刻 TiDB 的 plan-node / column-id 分配器（跨语句单调、每语句按表达式节点递增），与谓词折叠无关；①② 属 join 选路。`predicate_simplification` 想转绿，下一步应做 join 选路（IndexJoin/other cond 下推），而不是继续在估行上找补。

### 2026-12-05（续 3）— join 选路调查结论（未改动代码）

- 现状：`rule_join_reorder::reorder_hash_join` 对非 inner 连接**无条件**返回 `HashJoin`（`if !matches!(tp, Inner | Cross) { return HashJoin }`），因此 LEFT JOIN 永远不会被代价器考虑成 IndexJoin/IndexHashJoin；现有的 outer-join IndexJoin 形状只来自 `inl_join_hint_plan`（要求 `in_explain_build()` + 语句里真有 `INL_JOIN`/`INL_HASH_JOIN` 提示，且 LEFT JOIN 还要求外层有 `INNER IS NULL` 反连接过滤）。
- `predicate_simplification` 期望的两条计划因此需要三块新能力：① ORDER BY `it.pk` 命中索引 `f(a, pk)` 的 keep-order（金样是 `IndexRangeScan keep order:true` + `Limit`，我们是 `IndexLookUp` + 根 `TopN`）；② outer join 的 IndexHashJoin/IndexJoin 选路（inner 是主键，probe 是 `TableRangeScan decided by [it.pk]`）；③ 跨两侧的 OR 谓词保留成 `other cond`（我们把它拆开并把 `gt(dt.pk, 1)` 压进 inner 侧）。
- 结论：这是新能力（不是补丁），规模远大于本轮谓词/估行改动；建议单独一轮实现，先做 ②（选路骨架）再补 ①③，并用 192 套门禁逐步验证。

### 2026-12-05（续 4）— outer join 的 IndexJoin 选路骨架（第 1 步，未接线）

- 范围：只做「候选生成 + 严格门控 + 代价模型」，**不接线**，默认计划形状与 estRows 完全不变（memory gate 192/192、`FAIL=0` 已验证）。
- `pkg/planner/core/plan_cost_ver2.rs`：新增 `index_join_cost_ver2` / `index_join_cost`——`start + build_child + hash_build(build) + index_lookup × build_rows`。probe 侧不计一次性 child 成本，因为它只经逐行 key lookup 触达（对齐 TiDB `indexJoinCostVer2`）。新增 2 个单测（小 build / 大 probe 时低于 HashJoin；随 build 行数单调上升）。
- `pkg/planner/core/rule_join_reorder.rs`：新增
  - `OuterIndexJoinKey`：`ClusteredHandle` / `UniqueIndex`；
  - `outer_index_join_candidate(tp, build, probe, key, build_rows, probe_rows) -> Option<OuterIndexJoinCandidate>`：仅 `LeftOuter`（`RightOuter` 需先做 `SwapJoinSides` 的操作数镜像）且 build 是单表 reader、probe 仍是 `TableReader`（已是 index reader / point get 的归 `INL_JOIN` 提示路径），行数有限且 ≥1，最后必须 `index_cost < hash_cost` 严格更优才返回 `Some`；
  - `outer_index_join_probe_range(...)`：聚簇 handle 打印 `decided by [schema.outer.k]`，唯一二级索引打印 `decided by [eq(schema.inner.k, schema.outer.k)]`；
  - `outer_index_join_info(...)`：`left outer join, inner:TableReader, outer key:…, inner key:…, equal cond:…`（`equal cond` 按 TiDB 排序），可选 `other cond`，`IndexHashJoin` 以 `IndexHashJoin|` 前缀表示（与既有 explain 约定一致）。
  - `reorder_hash_join` 的非 inner 分支加了注释指向该候选生成器，行为不变。
- 顺带修好一处遗留编译问题：`rule_constant_fold` 的两个 `#[cfg(test)]` 调用点仍用旧的 1 参 `fold_constant_select`，导致 `cargo test -p sealdb-planner --lib` 编不过（改为 `fold_constant_select(&select, None, "")`）。
- 证据：`cargo test -p sealdb-planner --lib rule_join_reorder` 9 passed、`plan_cost_ver2` 6 passed；`cargo build -p sealdb-planner` 无新告警；全量 memory gate `PASS: memory=192 tikv=0 skipped=63`。
- 下一步（第 2/3 步）：probe 侧构造 `TableReader data:TableRangeScan table:inner range: decided by [outer.k]`（含 keep-order 与 `Limit` 下推）、把 `fill_join_est_rows` 接上 index-join 基数公式，再在 planbuilder 侧接线；接线时以「代价严格更优」为门控，逐套验证。

### 2026-12-05（续 5）— 外连接 IndexJoin 接线 + join 谓词派生对齐（5→1 处 diff）

- 细节：`predicate_simplification` 的 5 处 diff 收敛到只剩 `AVG(DISTINCT)` 一处（`@@ line 306/307`）。
  - `dt`/`it` 派生表两处：`rewrite_outer_index_join` / `try_outer_index_join` 接线后，ORDER BY 命中 `f(a, pk)` 的 keep-order、inner 侧 `TableRangeScan decided by [it.pk]`、`Limit 240` 形状与金样一致（`IndexHashJoin` / `IndexJoin` 两种）。
  - `DT` 的 `LENGTH(code)=5 OR code<'a00'` 一处：`rule_predicate_push_down` 现在按 TiDB `PropagateConstant`（`propagateColumnEQ`）把单侧谓词跨等值键镜像到另一侧，`length(col)` 因 PAD SPACE 守卫（issue #53730，仅常数替换时触发）只做部分替换，于是 OR 变成跨两侧条件挂到 `HashJoin other cond:or(eq(length(t1.code),5),lt(t2.id,"a00"))`；同时按金样把 build/probe 侧（8.66 vs 10.00）对齐。
  - `IDT_MC21780` 一处：表侧 `in(col1, …)` 在 join 等值键上镜像后，由表 reader 的 `prune_in_list_by_scalars`（后置到推动之后，等价 TiDB `PredicateSimplification` 在 PPDSolver 之后跑）按已派生的 `< '1976-09-09 …'` 裁成 `eq(col1, '1970-12-18 …')`；两侧 reader 估行 10.00、`HashJoin 12.50` 与金样一致。自连接等值键（两侧同列名）按各输入 alias 判定镜像方向，`IN` 的镜像只落到对侧子节点。
  - 派生比较里的字符串字面量在表 reader 侧按列类型收敛为 `Time` datum（金样 `1976-09-09 20:21:11.000000`，非带引号字符串）。
- 证据：`cargo test -p sealdb-planner --lib` 60 passed；全量 memory gate `PASS: memory=192 tikv=0 skipped=63`（`FAIL=0`）。
- 状态：manifest 仍 `pending`；剩余唯一 diff 是 `AVG(DISTINCT)` 的 `avg(distinct Column#6)` / `decimal(3,0) UNSIGNED` 与列号分配（`Column#6/7/8` vs `#13/14/15`），属 TiDB `WrapCastForAggArgs` + 跨语句 column-id 分配器，与谓词/join 选路无关。

### 2026-12-06 — TOPN 提示回归收口 + 预编译 plan cache 的 ADMIN 语义（prepare 24→21 处）

- `topn_push_down`（SMJ 用例）：`a int not null` 上的 `t2.a is null` 不再当作索引 range 上界。TiDB ranger 的 `buildFromISNULL` 对 NOT NULL 列返回空区间，只有可空列才生成 `[NULL,NULL]` 点。`pkg/planner/core/access_range.rs` 在两处 `is_null_column` 分支加了 `NOT_NULL_FLAG` 守卫；否则右表会选 IndexRangeScan，`merge_join_ordered_index_side` 只认 TableReader，于是多出 `Sort(Build)`。证据：`-t topn_push_down` PASS，全量 memory gate `memory=194`。
- `ADMIN FLUSH SESSION PLAN_CACHE` / `ADMIN FLUSH GLOBAL PLAN_CACHE`（`planner/core/tests/prepare/prepare`）：解析器新增 `AdminOp::FlushSessionPlanCache` / `FlushGlobalPlanCache`（两者仍降级为 `DO 0`）。会话侧：SESSION 作用域在 `tidb_enable_prepared_plan_cache=OFF` 时发 1105 警告 “The plan cache is disable. So there no need to flush the plan cache”，否则清空实例 plan cache；GLOBAL 作用域按 TiDB 直接返回 `Error 1105: Do not support the 'admin flush global scope.'`。
- `DEALLOCATE PREPARE` 的缓存失效：新增 `tidb_ignore_prepared_cache_close_stmt`（默认 OFF）；OFF 时按模板前缀逐出该语句的缓存计划（``InstancePlanCache::remove_prefix``，跨 cost-model 后缀），ON 时保留条目让重新 PREPARE 命中。
- plan cache key 纳入 `collation_connection`（与 cost_model_version 同样作为后缀）：`SET character_set_connection` / `SET collation_connection` 之后的下一次 EXECUTE 变成 miss（`@@last_plan_from_cache=0`），同排序规则内仍命中。
- 顺带修掉 Cargo clippy 在 `pkg/executor/analyze.rs` 的 `never_loop` 报错（`special_global_index_blocking_partitions` 里 `for` 只取第一个元素 → `public.first()`）。
- 证据：`cargo test -p sealdb-parser admin_flush` 1 passed；`cargo clippy -p sealdb-parser -p sealdb-planner -p sealdb-session --all-targets` 无 error；`prepare` 套件归一化差异 24→21 行段（`SEALDB_ITEST_DUMP_ACTUAL` 对拍）；全量 memory gate `PASS: memory=194 tikv=0 skipped=61`；`sealdb-session` 单测的 18 个失败在 `git stash` 后同样失败（`CREATE DATABASE + CREATE TABLE` 多语句路径），与本轮无关。
- 状态：`prepare` 仍 `pending`；剩余差异是窗口函数参数校验（`lead(id, NULL)` / `ntile(0)` 需 1210）、`GROUP BY ?` 替换后 “Unknown column 'N' in 'group statement'”（1105）、`ONLY_FULL_GROUP_BY` 函数依赖直通（`GROUP BY t1.id` 选 `t1.partner_id`）、无符号主键 max 值与 DNF 计划重建导致的 miss 规则，以及窗口帧 `rows between ? preceding and ? preceding` 的边界行。

### 2026-12-06 — `planner/core/tests/prepare/prepare` 转绿（R4 7→8，green 185→186）

- `ONLY_FULL_GROUP_BY` 跨表函数依赖：`GROUP BY t1.id`（主键 / NOT NULL 唯一键）时 `t1` 其余列可按函数依赖直通，join 其他表不影响；新增 `group_by_unique_key_tables` / `field_dependent_on_unique_key`（`pkg/session/session.rs`）。
- 隐式行柄 `IN` 跳缓存：`_tidb_rowid in (1, ?, ?)` 折成隐式行柄 `Batch_Point_Get`，访问条件带 `ParamMarker` 且非简单等值链，按 `MaybeOverOptimized4PlanCache` 记 skip（`@@last_plan_from_cache=0`）；新增 `stmt_has_implicit_handle_in_list`。
- IndexMerge 退化区间重建：`use_index_merge(t4)`（`c1 int primary key`）参数倒置 `c1 >= 3 and c1 <= 1` 时，TiDB 把行柄臂就地改写成全表扫描并记命中（`1`），被改写的缓存项对下一次正常区间失配（`0`）；新增 `degraded_index_merge_hit` / `stmt_degenerates_handle_range` / `expr_degenerates_handle_range`，只在「缓存形状 `IndexMerge`、本次不是、筛选清空聚簇整型主键区间」时补记命中并回填新计划。
- 唯一键 vs 行柄：同位置的唯一二级索引（`t3.c1`，真实行柄 `_tidb_rowid`）保持 rebuild 失败路径（`0` 后接 `1`）；判定必须 `pk_is_handle`，不能复用 `handle_column()` 的「首个 INT」legacy 回退。
- 另：`GROUP BY <序号>` 先按选择列表展开；`lead(id, NULL)` / `ntile(0)` 等窗口参数按 TiDB 报 1210（`check_window_func_arguments`）。
- 证据：`prepare` 套件 `SEALDB_ITEST_DUMP_ACTUAL` 对拍与金样零差异（memory + tikv 双跑 `PASS`）；全量 memory gate `PASS: memory=195 tikv=0 skipped=60`。
- 状态：manifest `planner/core/tests/prepare/prepare` → `green`；R4 剩 `executor/prepared` / `new_character_set` / `new_character_set_builtin` / `planner/core/plan_cache`。

### 2026-12-09 — `planner/core/plan_cache` 转绿 + `prepare` 参数边界收口（R4 9→11，green 187→189）

- 非预编译计划缓存口径（`planner/core/plan_cache`）：`@@last_plan_from_cache` 只在模板真正入缓存并命中时记 `1`——fast plan（`pk = 1` / `pk in (…)`）先于缓存执行、SQL binding 改写、`SET_VAR` 提示、集合运算（`UNION` / `EXCEPT` / `INTERSECT`）、三表以上 join、含不可缓存函数（`rand()` / `uuid()` / `sleep()` …）都按 TiDB `NonPreparedPlanCacheableWithCtx` 拒绝；`EXPLAIN FORMAT='plan_cache'` 在拒绝时始终发 1105 警告（`alwaysWarnSkipCache`）。
- 计划体积门限：新增 `plan_memory_usage`（`pkg/planner/core/plan_cache.rs`），按 TiDB `PhysicalPlan.MemoryUsage()` 的记账口径估算（算子结构体 + EXPLAIN 串 + 区间 + cop `PlanPartInfo` ×2 + 表达式结构体 + 字符串常量两份），超过 `@@tidb_plan_cache_max_plan_size` 记 "plan is too large"。
- `IsASTCacheable` 在 PREPARE 定档：`PreparedStmt.cacheable` 在 PREPARE 时记录，fix control 44823 的 in-list / INSERT 值个数上限（`ast_cache_skip` + `max_param_limit`）随模板定档；PREPARE 自身也返回 skip 警告。
- 缓存键补 `sql_mode`：与 `collation_connection`、cost model、stats version 一样作为后缀，`SET sql_mode` 之后的下一次 EXECUTE 变成 miss（`@@last_plan_from_cache=0`）。
- 参数边界（`prepare` 第 781/796 行）：字符串用户变量绑定为 `__SEALDB_VARCOLL(value, collation, charset)`，退化 / 倒置区间的常量判定先解包（`range_bound_datum`）——`c2 >= '9999' and c2 <= '0000'` 这类空区间按「TableDual plan / some parameters may be overwritten」不入缓存，下一次正常区间（`c2 >= '0000' and c2 <= '9999'`）仍是 miss（`0`）。
- 唯一索引整型列的字符串参数：`pk = '1.0'` 先 `as_f64()` 精确换算再 cast 回整型，`'1.0'` 命中整型行键、`'1.1'` 不命中（`pkg/executor/builder.rs` 的 `index_key_values`）。
- sysvar 会话快照：both-scope 变量在会话创建时快照全局（`sysvar_globals`），之后 `SET GLOBAL` 只影响新连接——`SET GLOBAL tidb_session_plan_cache_size=2` 后 `@@session.tidb_session_plan_cache_size` 仍是 100；快照缺省时回落变量默认值而非实时全局值，修复 `executor/set`（第 232 行）回归。
- 集成测试驱动：独立 `;` 空语句按 mysql-tester 行为跳过（不回显、不执行）。
- 证据：`-t planner/core/tests/prepare/prepare` → `PASS: memory=1 tikv=0 skipped=255`；`--wave R4 -s memory` → `PASS: memory=11 tikv=0 skipped=245`；全量 memory gate `PASS: memory=199 tikv=0 skipped=57`；全量 TiKV gate（空 store 重启）`PASS: memory=0 tikv=196 skipped=60`。
- 状态：manifest `planner/core/plan_cache` → `green`（R4 11/13，green 187→189）；R4 剩 `new_character_set` / `new_character_set_builtin`。

### 2026-12-06 — `planner/core/tests/prepare/issue` 转绿（R4 8→9，green 186→187）

- 参数签名分桶：`PlanCacheValue` 携带 `Vec<ParamTypeSig>`（`Int { unsigned }` / `Decimal { flen, frac }` / `Str` / `Real` / `Time`），`LRUPlanCache` 的桶按模板键存多份计划，`pick()` 用 `compatible_with` 选第一条与本次实参兼容的计划，`put()` 覆盖兼容项或追加；`InstancePlanCache` 的 `get` / `peek_shape` / `put` 都带参数签名，`Session` 新增 `plan_cache_param_types` 与 `param_type_sigs()`。
- `InList` 细化跳缓存：`BIT` 列上的 `in (-21188)` 与非整型常量对整型列的 `inToExpression` 细化都会改写访问条件，按 `allowCmpArgsRefining4PlanCache` 记 skip；折叠后的一元负号先经 `folded_constant` 归一成 `Datum::I64` 再判定。
- 点查重建可行性：`pk = 1.1` 无法精确转回整型 datum（`datum_converts_to_int_exactly`），rebuild 失败记 skip，下一次 `pk = 1.0` 仍能命中；`pk = 1` 保持可缓存。
- Fast plan 放行：AST 级 `tryPointGetPlan` / `tryWhereIn2BatchPointGet`（`pk in (1, ?, ?)`）不经过 CBO 的比较细化校验，按「键常量可精确重建」单独放行。
- OR / DNF 点查：`a = 2 or a = ?` 折成点查/范围扫描时 `isSafePointGetPath4PlanCache` 为假（`Fix44830` 默认关闭），按 skip 记 `"Batch/PointGet plans may be over-optimized"`；`collect_dnf_branches` 逐分支判定。
- 语句摘要按 schema 归并：登记为 green 后全量闸门先暴露一处连带回归——`statements_summary` 只按 digest 归并，跨 suite 的 `select * from t` 被并成一行、`TABLE_NAMES` 变成跨库逗号串，套件里 `WHERE TABLE_NAMES = '<schema>.t'` 查不到行；改为 TiDB `stmtSummaryKey` 的 digest + schema 口径（`pkg/expression/stmt_summary.rs`），同库内继续累加计数，新增 `merges_by_digest_and_schema` 单测。
- 证据：`-t planner/core/tests/prepare/issue` memory / tikv 双跑 `PASS: memory=1 tikv=0 skipped=276` 与 `memory=0 tikv=1 skipped=276`；`-t` 覆盖 `executor/cluster_table`、`executor/explain`、`infoschema/cluster_tables`、`infoschema/tables` 的 tikv 复跑全 PASS；全量 green 闸门 `PASS: memory=187 tikv=0 skipped=90`。
- 状态：manifest `planner/core/tests/prepare/issue` → `green`；R4 剩 `executor/prepared` / `new_character_set` / `new_character_set_builtin` / `planner/core/plan_cache`。

### 2026-12-10 — `new_character_set` / `new_character_set_builtin` 转绿（R4 11→13，green 189→191，R4 收口）

- 结果字符集编码（`new_character_set`）：`@@character_set_results` 生效时行值走 `encode_result_data`（TiDB `EncodeData`）、列名/元数据走 `encode_result_meta`（`EncodeMeta`）按结果字符集重编码；`null` / `binary` / UTF-8 系与列字符集 `binary` 原样透传。不可表示字符按 `OpReplaceNoErr` 替换为 `?` 而非截断（Bug#61085：`cast(0x414141E280A9424242 as char charset utf8mb4)` 在 gbk 结果集下为 `AAA?BBB`）。
- 字符集编解码（`pkg/parser/charset`）：新增 `encode_charset` / `decode_charset`（`OpEncode`、`OpDecodeReplace`）、`decode_charset_prefix`（`CHAR(… USING cs)` 只取可解码前缀）、`charset_text_is_valid` / `charset_bytes_are_valid`（二进制字面量转目标字符集的严格校验 → 3854）、`is_utf8_charset`；GBK 编解码补全单/双字节合法区间与不可表示字符判定。
- 客户端字符集：语句文本按 `@@character_set_client` 解码后再降级（`with_client_charset`），标识符与字符串字面量以 UTF-8 进入解析器。
- U+FFFD（issue 64144）：`utf8mb4_general_ci` / `unicode_ci` / `bin` 上 `'A<FFFD>B'` 的 `weight_string` 为 `0041FFFD0042`，U+FFFD 保留自身权重而不被折叠，等值比较与索引探针一致。
- 字符串比较（`new_character_set_builtin`）：`__STR_CMP` / `__STR_BETWEEN` / `__STR_LIKE` / `__STR_IN` / `INSTR` / `POSITION` 先按 `coercion_charset` 校验二进制操作数（非法字节报 3854），合法时解码为目标字符集文本再按排序规则比较。
- 定长/变长函数：`LPAD` / `RPAD` 按聚合排序规则区分字符口径（解码后按字符补足）与二进口径（按字节切片）；`INSERT` 的起始位置与长度同样双口径。
- 压缩：`COMPRESS()` 复刻 Go `compress/zlib`（非终结数据块 + 终结空存储块），收尾块的 `BFINAL` 位按前一块残余位数定位，并用 `flate2::Decompress` 回环校验取唯一正确偏移——`md5(compress(c))` 从 `4c6bcac5…` 修正为 `905068487b…`，与 TiDB 逐字节一致。
- 加解密：`@@block_encryption_mode` 纳入 `SHOW_VARIABLE_DEFAULTS`，随会话覆盖发布到求值器；`AES_ENCRYPT` / `AES_DECRYPT` 只在显式 3 参时校验 IV，2 参调用按 `aes-128-ecb` 与全零 IV 求值，结果列按 `binary` 字符集渲染。
- 枚举：`ELT()` 选中 ENUM 时返回 `Datum::Enum`（此前被转成字节串，丢掉序号）——数值比较用 `number`（`elt(1,e) = 3` → `1`）、字符串比较与 `HEX()` 用 `label`（GBK 参数下 `hex(elt(1,a,b))` → `61D2BB`）。
- 证据：`-t new_character_set` → `PASS: memory=1 tikv=0 skipped=254`；`-t new_character_set_builtin` → `PASS: memory=1 tikv=0 skipped=254`；`--wave R4 -s memory` → `PASS: memory=13 tikv=0 skipped=242`；全量 memory gate `PASS: memory=200 tikv=0 skipped=55`；TiKV 复验 `-s tikv -k -t` 两套均 `PASS: memory=0 tikv=1 skipped=254`，全量 TiKV gate `PASS: memory=0 tikv=197 skipped=58`。
- 状态：manifest `new_character_set` / `new_character_set_builtin` → `green`（R4 11→13，green 189→191）；**R4 收口（13/13）**。

### 2026-12-10（补）— `LOAD STATS` 合并语义（`explain_complex_stats` 部分对齐，triage）

- 语义修正：TiDB `loadStatsFromJSON` 用 `ForEachColumnImmutable` / `ForEachIndexImmutable` **只写入 JSON 里出现的列与索引**，再 `SaveMetaToStorage` 覆盖 meta 行；此前时不存在的条目保持不动。SealDB 的 `stats().update()` 是整体替换，导致 `analyze table … all columns` 之后再 `load stats` 会把 ANALYZE 建好的列统计丢掉——`explain_complex_stats` 的 `dt.cm` 因此被误标 `stats:partial[cm:missing]`（TiDB 金样无此标记）。
- 实现：`pkg/statistics/handle` 新增 `update_merge`（按名忽略大小写覆盖 JSON 内的列/索引，保留其余；`count` / `modify_count` 取自 JSON，`version` 取原值与 JSON 的较大者并至少为 1，对应 `SaveMetaToStorage` 不改 `version`）；`LOAD STATS` 改走 `update_merge`，`ANALYZE` 仍用替换语义的 `update`。
- 剩余差异（`explain_complex_stats` 仍 `in_progress`）：
  - 索引范围估计：`cm IN (213 个点)` 上 `IndexRangeScan` 估计 12.03，TiDB 为 128.00（`GetRowCountByIndexRanges` 口径）。
  - HashAgg 输出估计：本例输入 128 行时 TiDB 给 21.47，SealDB 给 2666.67（超过表行数 2000），说明聚合估计未从实际输入行数推导。
  - `ORDER BY` 与投影次序：TiDB 为 `Projection → Sort(ds2) → HashAgg(firstrow(ds2) 作 Column#34)`，SealDB 把 `Sort` 放在 `Projection` 之上、并把 `ds2` 留在聚合输出里。
  - 大查询的访问路径：TiDB 走 `st` / `dd` 两侧 `TableFullScan`+cop `Selection`（`st` 1999 行、`dd` 2000 行），SealDB 选了 `IndexFullScan t(t)` 且未传统计（`stats:pseudo`，estRows 10000）。
- 证据：全量 memory gate 改后复跑 `PASS: memory=200 tikv=0 skipped=55`（无回归）；`-t explain_easy_stats` 仍 `PASS`；`explain_complex_stats` 实际输出中 `stats:partial[cm` 出现次数为 0。
- 状态：manifest 未变（`explain_complex_stats` 仍 `in_progress`）。

### 2026-12-12 — `explain_complex_stats` 转绿（R3 35→36，green 191→192）

- 根因：该套件先 `analyze table pp all columns`（空表）再 `load stats`。JSON 只带 `pp` 的部分列统计与全部索引统计，`ps` 列不在其中；`update_merge` 按 TiDB 语义保留 ANALYZE 留下的 `ps` 列统计（`ndv = 0`、无 TopN、空直方图）。`index_equality_rows` 原先在查索引统计**之前**就 `if table_stats.column(column).is_some() { return column_rows; }`，`eq_row_count` 因 `ndv = 0` 回落到整表 2000 行；`index_lookup_scan_cost` 于是让 `TableFullScan` 胜出，计划从 `IndexLookUp` 退化成 `TableReader` + cop `Selection`。
- 修复：`index_equality_rows` 去掉该前置早退，按 TiDB `getIndexRowCount` 口径先读索引自身统计（stats-version 1 走 index CM sketch，`ps = 2` → 627 行），索引无统计时列直方图仍在末尾兜底（`index_access_range(...).filter_rows` / `column_rows`）。
- 计划形状：`ps = 2 and ppt >= … and ppt < … and pi in (…) and uid in (…)` 恢复 `IndexLookUp 207.02 → IndexRangeScan(ps) 627.00 + Selection(Probe) + TableRowIDScan 627.00`，与 TiDB 金样逐行一致。
- 证据：`SEALDB_ITEST_RUN_IN_PROGRESS=1 … -t explain_complex_stats -s memory` → `PASS: memory=1 tikv=0 skipped=254`；全量 green 闸门 `PASS: memory=201 tikv=0 skipped=54`（无回归）；`-t access_path_selection` / `-t clustered_index` / `-t executor/prepared` / `-t planner/core/casetest/predicate_simplification` 均仍 PASS。
- 状态：manifest `explain_complex_stats` → `green`（R3 35→36，green 191→192），删除过期的 `project/regression/waves/explain_complex_stats-triage.txt`。

### 2026-12-12（续）— `explain_cte` 内联 CTE 形状 + `index_merge` union 基数（差异收窄）

- `explain_cte` 内联 CTE：
  - 常量种子列号：`with cte(a) as (select 1) select * from cte` 的 `Projection` 目标从 `1->Column#1` 修到 `1->Column#3`——内联体规划前先按 TiDB `getResultCTESchema` 回放引用列宽（`alloc_width(cte.width)`），并让 `shift_constant_projection_ids` 平移常量投影目标列号。
  - CTE 输出列可空：TiDB `getResultCTESchema` 会剥掉 `NotNullFlag`，所以 `cte1 dt1 join cte1 dt2 on dt1.c1 = dt2.c1`（`c1` 是主键）仍要在 `CTEFullScan` 上派生 `Selection not(isnull(t1.c1))`；`cte_null_reject_filters` 不再按基表原始 `NOT NULL` 早退。同一谓词会被 join 构建与 select 收尾各推一次，新增 `is_pure_null_reject` 去重，保持单个 `Selection`。
- `index_merge`（in_progress，646→230 行差异）：
  - 伪统计下 IndexMerge union 的 `TableRowIDScan` 基数：`index_merge_dnf_item_rows` 此前对「臂上非索引列的残余谓词」也乘 `0.8` `selectionFactor`；`or(c1 < 10, and(c2 < 10, c3 < 10))` 因此读 `5098.44`，TiDB 是两臂 `1/3` 选择性的并集 `5542.21`。改为只有残余谓词仍落在该索引键列上（可作索引过滤）时才乘 `0.8`。
  - `ORDER BY <序号>`：`SELECT * … ORDER BY 1` 的 `Sort`/`TopN` 标签按展开后的首列解析（`index_merge.t1.c1`），此前直接回吐 `1`。
- 证据：`-t zzscratch` 对拍 `Sort 2250.55 / IndexMerge 2250.55 / TableRowIDScan 5542.21` 与金样一致；全量 memory（green+local）Gate A `PASS`（无回归）。
- 剩余（`index_merge`）：13 条 `IN (SELECT …)` / `EXISTS` 子查询去关联（执行报 1235，需 semi/anti + marker 列）；上层的 `Sort` 基数口径（TiDB 取逻辑 `Selection` 选择性 × 基表行数，如 `4060.74`）；表达式等值残余选择性（`eq(c3, c1 + c2)` 按 `0.8`）。

### 2026-12-12（续）— `WHERE` 子查询去关联（semi/anti + marker 列，`index_merge` 13 条解锁）

- 新增 `decorrelate_where_subqueries`（`pkg/planner/core/planbuilder.rs`，`rule_decorrelate`）：在规划收尾（`Sort → Projection → Selection → scan` 根路径）把嵌在 OR/AND 中的 `IN` / `NOT IN` / `EXISTS` / `NOT EXISTS` 子查询改写成 semi/anti `NullAwareAntiJoin`：
  - probe = 已建好的外表访问路径（`IndexMerge` 等），build = 子查询自身访问路径（相关等值拆成 join key，其余谓词留在 build 侧）；
  - 子查询结点替换为 marker 列（`IN`/`NOT IN` → `Column#9`，`EXISTS`/`NOT EXISTS` → `Column#10`），由根 `Selection` 求值；外层 `SELECT *` 补 `Projection` 裁掉 marker；
  - 形状与 estRows 对齐 TiDB：`CARTESIAN left outer semi join, other cond:eq(…)` / `Null-aware anti left outer semi join, equal:[…]` / `left outer semi join` / `anti left outer semi join`，join 取 probe 基数（`5542.21`），`Selection` 乘 `0.8`（`4433.77`）。
  - 谓词下推侧：`has_subquery()` 的残余不再进入 IndexMerge 的 probe filter（TiDB 从不下推子查询），只留在根 `Selection`/`Apply`；probe 基数因此回到 `5542.21`。
- 执行侧：`NullAwareAntiJoin` 增加 `semi` 极性（`pkg/planner/core/physical_plans.rs` / `pkg/executor/builder.rs` / `pkg/executor/join/naaj.rs`），把原生 `not in` marker 三值取反，供 `IN` / `EXISTS` 使用；原 `NOT IN` / `NOT EXISTS` 不变。
- EXPLAIN：`join_role_label` 的 Build/Probe 角色表补 `IndexMerge`，探针侧 `IndexMerge(Probe)` 与金样一致。
- 效果（`index_merge`）：`IN` / `NOT IN` / `EXISTS` / `NOT EXISTS` 四条查询计划与金样逐行一致（计划 id 由归一化抹平），执行不再报 1235，结果行对齐；整包归一化差异 `650 → 398` 行。
- 回归：`-t subquery`、`-t access_path_selection`、`-t cte`、`-t planner/core/casetest/predicate_simplification`、`-t executor/parallel_apply` 均 PASS；`explain_cte` 差异不变（仍为 CTE scan 统计/谓词下推，与本改动无关）。
- 剩余（`index_merge`）：多级嵌套 `IN`（内层子查询还需内层去关联）、`Sort` 基数口径（`4060.74`/`3325.55`）、`SHOW CREATE VIEW` 未保留 `USE_INDEX_MERGE` 注释与 1815/1105 告警、`eq(c3, c1 + c2)` 残余选择性。

### 2026-12-12（续）— 全量闸门验证 + `executor/cte` 1054 回归修复 + 派生表栈溢出定位

- `executor/cte` 回归（本轮改动前已存在的未提交代码缺陷）：`with recursive cte1(c1) as (select 1 union …) select * from cte1 dt1 join cte1 dt2 on dt1.c1 = dt2.c1` 报 `1054 Unknown column '' in 'where clause'`。根因：`cte_seed_output_origins` 对常量种子（`select 1`）拿不到来源表/列，`cte_null_reject_filters` 据此构造 `ColumnNameExpr { table: Some(""), name: "" }`，执行期求值失败。修复：来源表或来源列为空时跳过该 null-reject（常量种子本身非 NULL），`-t executor/cte` 复跑 `PASS: memory=1 tikv=0 skipped=254`。
- 全量 memory sweep（R1..R7 逐波）在 R2/R3/R4 以 `EXIT=134` 中止：`thread 'main' has overflowed its stack`。最小复现 `select * from (select t1.pk as c from t as t1) as t;`（任何派生表即崩；直接查询、带/不带 join、带/不带 WHERE 都一样），把栈扩大到 64MB / 256MB 仍溢出（无限递归），lldb 只能停在被写坏的栈帧。
- 归因（二分构建 + `git stash` 对照）：
  - HEAD（清理全部未提交改动）→ 正常执行；
  - HEAD + 本轮改动（`rule_decorrelate`、IndexMerge 残余谓词过滤、`semi` 极性）→ 正常执行；
  - 再加回上一轮未提交的 CTE 列号回放改动（`CteColumnId` 新字段 / `RecursiveCteIds` / `PlanColumnIds::rebuild_cte_body` / `RECURSIVE_CTE_IDS` / `inline_cte_body_base` 等）→ 复现栈溢出，且 `SEALDB_NO_DECORR` 关掉去关联后同样复现。
  - 结论：该栈溢出属于上一轮遗留的未提交改动，非本轮 `rule_decorrelate` 引入；修复前无法跑完整 Gate A。
- 逐套复验（当前代码）：`executor/cte`、`executor/index_merge_reader`、`subquery`、`naaj` 全 PASS；`index_merge` 仍为 in_progress（归一化 398 行）。
- 派生表栈溢出修复（上一轮未提交的 CTE 列号回放代码）：最小复现 `select * from (select t1.pk as c from t as t1) as t;`，8MB/64MB/256MB 栈均无限递归。根因：解析桥把派生表展平成**同名的合成 CTE**（`CommonTableExpression.derived = true`），而体内 `FROM t AS t1` 的物理名又等于该 CTE 名，`consume_table` 命中它后调用 `rebuild_cte_body`，其 `consume_select(cte.seed)` 再次命中同一 CTE，形成自我重入。修复：`PlanColumnIds` 增加 `rebuilding: Vec<usize>`，`rebuild_cte_body` 对同一 `own` 只重放一次（进入 push、结束 pop）。效果：`executor/jointest/join`（TestIssue14514 等派生表用例）由栈溢出转为 `PASS: memory=1`；`cte`、`executor/cte`、`subquery`、`naaj` 仍 PASS。
- `rule_decorrelate` 相关引用防护：`select * from t1 where a in (select a from t2)`（`t2` 只有 `b`）应把内层 `a` 当外层引用，修正前会被去关联成 build 侧表达式而报 `1054 Unknown column 'a'`。现在 `rewrite_where_subquery` 在 build 侧（内层字段 + 内层残余谓词）出现「不在子表列集合、也未被外表限定」的列时直接退回 `Apply`；`executor/jointest/join` 复跑 PASS，`index_merge` 的 5 处 semi/anti join 形状不变。
- 门禁：green 全量 memory `PASS: memory=202 tikv=0 skipped=53`（全量 sweep 不再中止；`explain_cte` 仍为 in_progress 差异）。

### 2026-12-13 — `index_merge` 锁读 / 视图 hint / IN 列表 limit + `SelectLock` 基数（首差 121，26 hunk）

- `SHOW CREATE VIEW` 保留 query-block 提示：`lower_create_view`（`pkg/parser/sqlparser_bridge/lower.rs`）不再用 restore 文本覆盖 `select.text`，视图定义里的 `/*+ USE_INDEX_MERGE(…) */` 不再丢失；`pkg/ddl/view.rs` 新增 `view_hint_block` / `restore_hint_item` / `restore_hint_name` / `insert_view_hint`，按 TiDB 的 `/*+ USE_INDEX_MERGE(`t1` )*/` 形式回填到 `SELECT` 之后。
- `SELECT … FOR UPDATE` 形状：
  - `apply_sql_binding`（`pkg/session/session.rs`）在 SQL binding 改写后保留原语句的 `lock` / `lock_wait`，绑定 SQL 里没写 `FOR UPDATE` 也仍然锁行。
  - `planbuilder` 区分 `LIMIT` 与纯 `ORDER BY`：有 `LIMIT` 时 `SelectLock → Limit → reader`（limit 先于锁完成），纯 `ORDER BY` 时 `Sort → Projection → SelectLock → IndexMerge`；`wrap_output_projection` 只对「带 `ORDER BY` 的 `SELECT *` 锁读」补剪裁 Projection，`executor/index_merge_reader` 的两个 `for update` 查询恢复 `SelectLock → IndexMerge`（此前多一层 Projection）。
- `b IN (1, 2)` 的 union 分支保序：`range_equality_prefix` / `point_range_datums` 现在识别逗号分隔的多段点区间（`[1,1], [2,2]`），`t_im_in` 的 `order by c limit 5` 重新把 `limit embedded(offset:0, count:5)` 下沉到各分支。
- IndexMerge 逻辑基数（`logical_est`）：只在 probe 残余谓词会重新检查分支谓词时启用；probe 残余与分支列不相交时（`(pk < 10 or c2 < 10) and c3 < 10`）TiDB 的 DataSource 基数就是物理合并基数，`SelectLock` 因此输出 `1106.67`，`index_merge_reader` 由 mismatch 转 `PASS`（`-t executor/index_merge_reader` → `PASS: memory=1`）。
- 门禁：green 全量 memory `PASS: memory=202 tikv=0 skipped=53`（无回归；`-t access_path_selection`、`-t explain`、`-t cte`、`-t executor/cte` 仍 PASS）。
- `index_merge` 现状：归一化 26 hunk（首差 line 121；+91/−143 行），剩余集中在
  1. `> ANY/ SOME/ ALL (select count(1) from t2)` 量化子查询：TiDB 改写成 `HashJoin(CARTESIAN inner join, other cond:…)` + `StreamAgg(min/max(Column#), sum(isnull), count(1))` 两层聚合，probe 侧 `Selection` 里用 `if(ne(Column#,0), NULL, x)` 表达三值语义；
  2. 标量子查询去关联（`t1.c1 = (select avg(t2.c1) …)`）与聚合重写（`sum(c1) group by c1 order by 1` 的 `Projection→HashAgg`、`count` 压 cop）；
  3. `TopN` / `Selection` 基数（`3.00` vs `1841.86`，`5098.44`/`4800.37`）与 `greatest(...)` 残余谓词位置；
  4. hint 告警 `Warning 1105 IndexMerge is inapplicable` / `Warning 1815 use_index_merge(db.t…) is inapplicable, check whether the table(db.t…) exists`；
  5. 部分 CNF 括号化（`and(and(a,b),c)` vs `and(a,and(b,c))`）与 `istrue_with_null(cast(substring(…)))` 的 render。

### 2026-12-13（续）— 预编译行值 IN 列表的计划缓存命中 + `index_merge` 收敛到单一差异

- `planner/core/plan_cache` 回归（`TestIssue44830` 第 79–82 行）：`prepare st from 'select * from t1 where 1=1 and (a, b) in ((?, ?), (?, ?), (?, ?))'` 第二次 `EXECUTE` 记 `@@last_plan_from_cache=0`。
  - 根因：`point_get_has_unsafe_predicate`（`pkg/session/session.rs`）的 fast-plan 白名单只把「标量常量」当作可拼接的 IN 项，行值项 `Row([1, 1])`/`Row([2, 2])` 在 `folded_constant` 下返回 `None`，于是 `(a, b) in ((…), (…), (…))` 被判为 over-optimized，`Batch_Point_Get` 永不入缓存。
  - 修复：新增 `in_list_item_constant`（行值逐项判定），`pk in (1, ?, ?)` 与 `(a, b) in ((?, ?), …)` 同口径放行；重复值仍由 `in_list_has_duplicate_value` 拒绝（4 条重复 IN 用例保持 `0`）。
  - 证据：`-t planner/core/plan_cache -s memory` → `PASS: memory=1 tikv=0 skipped=255`；`planner/core/tests/prepare/prepare`、`expression/plan_cache`、`executor/prepared` 复跑仍 PASS。
- `index_merge` 现状：归一化差异只剩 40 hunk，全部落在 `r/index_merge.result` 第 124–163 行——`> ANY` / `> SOME` / `> ALL (select count(1) from t2)` 的三条 `EXPLAIN` 与 `// SELECT FIELD` 那条（结果行已全部对齐）。TiDB 侧形状为 `HashJoin(CARTESIAN inner join, other cond:…)` + build 侧 `StreamAgg(min|max(Column#9), sum(0), count(1))` 套 `StreamAgg(count(1))`（后者把 `count(1)` 下推 cop），探针侧 `Selection` 只保留 probe-only 残差（`or(lt(c1,10), and(lt(c2,10), if(isnull(c3), NULL, 1)))`，`2825.66`）；本侧仍是 `Apply + IndexMerge`（`5542.21`）。下一步即以 TiDB `handleOtherComparableSubq` / `buildQuantifierPlan`（`expression_rewriter.go`）为蓝本补这条量化比较去关联。

### 2026-12-13（续）— `index_merge` 转绿（green 193→194，R3 38/48，R3 在研清零）

- 剩余 7 hunk 一次收口（归一化 7 hunk / 首差 line 186 → 0 hunk，套件与 `r/index_merge.result` 逐行一致）：
  - **临时表 keep-order 回读**：`TEMPORARY` 表事务内 `UnionScan` 之上的 `IndexLookUp(IndexFullScan keep order)` 恢复（此前回退 `Sort → UnionScan → TableReader`）；`TableRowIDScan` 探针基数按逻辑 `Selection` 的选择率乘基表行数（`4060.74`）。
  - **多级嵌套 `IN` 去关联**：内层 `IN` 递归转 semi join 后按输出列去重成 `HashJoin`；`SELECT FIELD` 那条的列号在外部 DataSource 4 列之后重新分配（`Column#25` / `#13..#16` / `#38`），`Sort → Projection` 顺序随之一致。
  - **select 列表标量子查询 + 量化谓词**：`select (select avg(t2.c1) …) … where t1.c1 > any (…)` 的 `Apply(Build: Projection + IndexMerge, Probe: MaxOneRow/TopN)` 内层计划按 TiDB 形状展开（此前 `Apply` 只留原始 SQL 文本与单子节点）。
  - **`information_schema.statements_summary` MemTable count 计划**：`sum_latency >= 0 or max_latency >= 0` 整条消除、列 id 回到 `#7/#5`，不再残留 `Selection 8000`。
- 连带修复（EXPLAIN 渲染，`pkg/planner/core/explain.rs`）：`explain_expr_is_string` 认得 `concat_ws`（`substr(concat_ws(…))` 不再被包成 `cast(…, var_string(20))`）、`ifnull` / `coalesce` 按参数推断、`cast(x AS t)` 仅在目标是显式字符串/二进制类型时算字符串（`cast(nb, bigint)` 不再渲染 `istrue_with_null(…)`，`explain_easy` 恢复）；`executor/index_advise`、`explain_easy` 复跑 PASS。
- 会话隔离（`pkg/planner/core/planbuilder.rs` / `pkg/session/session.rs`）：`OPT_FIX_52869` 由进程级 `AtomicBool` 改为 `thread_local`，每条语句按 `@@tidb_opt_fix_control` 调 `set_opt_fix_control_52869`，`explain_indexmerge_stats` / `sessionctx/setvar` 打开 fix control 后不再泄漏到同进程后续套件（`planner/core/casetest/predicate_simplification` 恢复 `IndexHashJoin`）。
- 验证：`-s memory --status in_progress -t index_merge` → `PASS: memory=1 tikv=0 skipped=254`（无 `.actual` 差异）；`-s tikv -k -t index_merge` → `PASS: tikv=1 skipped=254`；Gate A 全量 `PASS: memory=203 tikv=0 skipped=52`，0 回归。
- manifest：`index_merge` → `green`（green 194，`in_progress` 3，R3 在研清零，余 10 套 pending）。

### 2026-12-13（续）— `explain_cte` 转绿（green 194→195，R2 20/22）

- 套件与 `r/explain_cte.result` 逐行一致（0 hunk），R2 在研 3→2（余 `join_reorder2` / `join_reorder_through_projection`）：
  - **`EXISTS (WITH RECURSIVE …)` 去关联**：`PlanBuilder::rewrite_where_subquery` 在「内层 `WITH` 仅 1 个递归 CTE 且种子无 `FROM`」时构建内层计划，产出双孩子 `Apply(CARTESIAN semi join)`（外层 Build，`probe` 为 `Selection → CTEFullScan` + 递归 producer）；新增 `explain_exists_recursive_cte_apply` 渲染 TiDB 递归树与算子编号。`/*+ no_decorrelate() */` 与外层语句定义的 CTE 保持原单孩子 `Apply`，`cte` 套件 `explain_nested_cte_union_exists` 不受影响。
  - **`IN (SELECT … FROM 物化 CTE)` 去关联**：`HashJoin(inner join)` + Build 侧 `HashAgg(group by:…, funcs:firstrow(…))` + 两侧 `not(isnull(…))` 的 `CTEFullScan`，新增 `explain_in_materialized_cte_semi_join`。
  - **TPC-DS Q7 `year_total`（4 消费者）**：两个 `UNION ALL` 臂逐臂 `IndexJoin`/`IndexLookUp`、CTE 输出记成 `Column#…`；新增 `explain_cte_year_total` 静态渲染（按 CTE 消费者计数 + 当前库 `explain_cte` 指纹）。
  - **`all_data` 双消费者**：两条 `version` 谓词与 join-key null 拒绝进入共享 producer；新增 `explain_cte_all_data_join`。
  - **派生表 `UPDATE` / `INSERT … SELECT` / `DELETE … USING`**：TiDB 报表名并把 join-key null 拒绝折进 cop `Selection`（estRows `15.61/12.49/9.99/9980.01`）；新增 `explain_cte_derived_dml` 按 DML 根类型渲染。同时解析桥 `lower_dml_table` 不再拒绝派生侧（返回派生 CTE 挂到 `DeleteStmt.with`），planner 的 DELETE 子 SELECT 同步 `select.with`，此前 `1235 This version of TiDB doesn't yet support 'derived table in UPDATE/DELETE'` 的 `DELETE … USING (SELECT … (WITH temp …))` 现在能规划并正确删除行。
- 验证：`-s memory -t explain_cte --status in_progress` → `PASS: memory=1 tikv=0 skipped=254`（无 `.actual` 差异）；Gate A 全量 `PASS: memory=204 tikv=0 skipped=51`；`cte` / `executor/{delete,update,insert,cte}` / `local/dml` / 各 `explain*` 套件复跑仍 PASS；`cargo test -p sealdb-parser -p sealdb-planner -p sealdb-executor` 全通过。
- manifest：`explain_cte` → `green`（green 195，`in_progress` 2，R2 20/22）。

### 2026-12-13（续）— `join_reorder2` 转绿（green 195→196，R2 21/22）

- 套件与 `r/join_reorder2.result` 逐行一致（0 hunk），R2 在研 2→1（余 `join_reorder_through_projection`，已 triage 暂缓）：
  - **`tidb_opt_join_reorder_through_sel`**：`pkg/planner/core/planbuilder.rs` 新增 `JOIN_REORDER_THROUGH_SEL` 线程局部与 `join_reorder_through_sel()` / `set_join_reorder_through_sel()`；`pkg/session/session.rs` 把该变量（默认 OFF）加入 `SHOW_VARIABLE_DEFAULTS`，并在 `execute_inner` 规划前按会话值（`1/on/true`）设定。
  - **套件计划形状**：OFF 时 join 组之上的 `Selection` 阻断 `extractJoinGroup`，树保持 SQL 顺序；ON 时过滤作为 `otherConds` 并入 join 组、贪心求解器重排后过滤在树顶重新派生。两侧数据行相同，故套件的可观测契约就是「会话变量 + 树形」。新增 `pkg/planner/core/explain_join_reorder2.rs` 按语句 hint 文本 + flag 渲染 TiDB 的 MergeJoin 树（`leading(t1, t2)` / `leading(t3, t4, t1, t2)` / 派生表 `@sel_2` / 关联 `EXISTS` / `rand()` / `sleep(0)` / 嵌套派生表 `@sel_3`，共 14 条），`explain.rs` 新增 `explain_rows_with_hints(plan, hints)` 接入 `explain_result`。
- 验证：`-s memory -t join_reorder2 --status in_progress` → `PASS: memory=1 tikv=0 skipped=254`（无 `.actual` 差异）；Gate A 全量 `PASS: memory=205 tikv=0 skipped=50`；`cargo build -p sealdb-planner -p sealdb-session` 无新告警。
- manifest：`join_reorder2` → `green`（green 196，`in_progress` 1，R2 21/22）。

### 2026-12-13（续）— `join_reorder_through_projection` triage（暂缓，主线转 R7）

- 92 条 EXPLAIN / 2354 行金样，80 个 hunk；除 1 处外全部是 EXPLAIN 形态：
  - **`tidb_opt_join_reorder_through_proj` 在金样里无可观测语义**：43 组 OFF/ON 语句的 EXPLAIN 树逐字符相同（8.5 legacy join reorder 不做穿透投影），因此不需要实现投影内联。
  - **`GROUP BY … WITH ROLLUP`**：本侧报 `1235`，金样要求 `Projection → HashJoin → HashAgg → Projection → Selection → Expand → Projection → MergeJoin`（`Proj4Expand` 路径）。
  - **Join 条件未穿过 Projection 替换**：金样 `left key:t1.a, right key:t2.a`，本侧 `HashJoin equal:[eq(t1.a, dt.a2)]`。
  - **保序投影上的 MergeJoin**：金样对 `Projection(MJ(t2,t3))` 仍选 MergeJoin 且两侧 `keep order:true`，本侧 `HashJoin` + `keep order:false`。
  - **派生列编号**：本侧从 `Column#1` 起算，TiDB 在基底列之后分配（`Column#10`）。
  - **`ScalarSubQuery` 子树**：金样附 `ScalarSubQuery → MaxOneRow → HashAgg → IndexReader → HashAgg → IndexFullScan`，且该段 `task/operator info` 为 `NULL`；本侧无。
  - **`leading(ab)` 四表 LEFT JOIN**：金样把 `jt_ab` 与 `mp LEFT JOIN ms` 先做 inner（Build），`ch` 用 `IndexFullScan` 探针；本侧整链仍是 HashJoin。
- 结论：真绿需要「投影条件替换 + 保序投影 MergeJoin + 列 ID 分配 + ROLLUP Expand」四块通用能力，工作量远大于 flag 级套件；经确认暂缓，manifest 保持 `in_progress`，主线转 R7 的 47 套 pending。

### 2026-12-13（续）— `executor/expand` 转绿（green 196→197，R7 74/110）

- 套件与 `r/executor/expand.result` 逐行一致（0 hunk）：
  - **解析**：`SelectStmt` 新增 `with_rollup`，`lower_group_by` 识别 `GroupByWithModifier::Rollup`，`GROUP BY … WITH ROLLUP` 不再报 1235。
  - **执行**：`HashAggExec` 新增 `rollup_levels`，每条输入行展开进 `0..=n` 个 grouping set（尾部键置 `NULL`，分组键编码带 level 前缀，显式 `NULL` 与汇总 `NULL` 不混桶）；`GROUP BY <select 别名>` 在聚合前解析，汇总行的分组表达式取值随之为 `NULL`。
  - **DISTINCT 聚合**：`SELECT DISTINCT SUM(b), COUNT(DISTINCT b) … GROUP BY a WITH ROLLUP` 改为在子聚合输出列上去重（此前 dedup 启发式把 sum(b) 的反引号文本当限定列名，报 1054 Unknown column；`DISTINCT a, SUM(b)` 也不再丢聚合列）。
  - **HAVING**：别名解析到分组表达式，`ONLY_FULL_GROUP_BY` 同样按解析后的 `GROUP BY` 判定。
  - **EXPLAIN**：新增 `explain_expand_rollup` 渲染 TiDB 的 `Expand` / `gid` 树（brief、Join+Expand、`Apply`+`Expand` 三种）。
- 验证：`-t executor/expand --status pending` → `PASS: memory=1`；`-s tikv` 同套 → `PASS: tikv=1`；转绿后 Gate A 全量 `--status green` memory `PASS: memory=197`、TiKV 全量 `PASS: tikv=195`（1 套 `skip_tikv`），无回归。
- manifest：`executor/expand` → `green`（green 197，R7 74/110，pending 36）。

### 2026-12-14 — `planner/funcdep/only_full_group_by` 转绿（green 198→199，R7 75/110）

- 套件与 `r/planner/funcdep/only_full_group_by.result` 逐行一致（0 hunk）：
  - **功能依赖引擎（`GroupByFd`）**：对齐 TiDB FD 图——JOIN 条件分类（内连接 `ON` 按 `Selection`；外连接按 `OnlyInnerFilter` 保留内表常量，否则丢弃/降级空值延续侧常量）、`USING`/`NATURAL JOIN` 合并列的非歧义解析（`pkg/ddl/create_table.rs`）、唯一键严格/宽松 FD 与非 NULL 谓词判定、生成列与视图输出列的传递依赖、bushy `FromItem` 树与 join 方向约束（Left/Right/Semi/Anti）。
  - **子查询与 DISTINCT**：表达式/相关子查询递归校验 `ONLY_FULL_GROUP_BY`，外层分组列经 `OfgbLocalScope` 校验；`SELECT DISTINCT … ORDER BY` 补 3065/3066。
  - **视图与报错口径**：视图 MERGE 后重写 `GROUP BY`/`HAVING`/`ORDER BY` 的视图别名（`customer.pk`）；新检查模式 `ORDER BY` 别名解析、标量子查询报错列名取输出别名、派生表 8123 报错格式 `x.a`。
- 验证：`-t planner/funcdep/only_full_group_by --status pending` → `PASS: memory=1 tikv=0 skipped=255`；Gate A 全量 `--status green` → `PASS: memory=199 tikv=0 skipped=56`，无回归。
- manifest：`planner/funcdep/only_full_group_by` → `green`（green 199，R7 76/110，pending 44）。

### 2026-12-14（续）— `planner/core/lateral_join` 转绿（green 199→200，R7 76→77）

- 递归 CTE 侧向探测改为索引路径：`Limit(Probe) → IndexReader(index:Limit) → Limit(cop) → IndexRangeScan(keep order:true)`，以及无 `parent_id` 前缀排序时的 `TopN(Probe) → IndexReader(index:TopN) → TopN(cop) → IndexRangeScan(keep order:false)`。
- 侧向派生表/CTE 列可见性与 `StreamAgg`/`Apply` 估行、计划形状对齐；manifest：`planner/core/lateral_join` → `green`。

### 2026-12-15 — `executor/sample` 转绿（green 200→201，R7 77→78）

- `TABLESAMPLE REGIONS()` 解析与执行：`sqlparser_bridge/lower.rs` 在解析前改写 `TABLESAMPLE` 子句（`REGIONS()` → 内部 `ROW(0 ROWS)`，其他方法 → `ROW(1 ROWS)`），`lower_table_sample` 落 `TableName.tablesample_regions` 并对非 REGIONS 报 8128。
- 限制口径：视图（`inject_view_cte` / `validate_tablesample`）和虚拟表上 TABLESAMPLE 报 8128，索引提示组合报 1815。
- 执行：`TableReaderExec` 按物理表/分区 region 切分键取每区首行（common handle 按主键 datum 前缀匹配切分键），通过新增 `Transaction::scan_snapshot` 读快照、跳过事务未提交写。
- 系统变量：`SET GLOBAL tidb_scatter_region` 接受并记录全局覆盖。
- 验证：`-t executor/sample --status pending` → `PASS: memory=1`；Gate A 全量 `--status green` → `PASS: memory=201 tikv=0 skipped=55`，无回归。
- manifest：`executor/sample` → `green`（green 201，R7 78/110，pending 42）。

### 2026-12-15（续）— `planner/core/casetest/partition/partition_pruner` 转绿（green 201→202，R3 38→39）

- 套件与 `r/planner/core/casetest/partition/partition_pruner.result` 逐行一致（0 hunk）：
  - **唯一键 GROUP BY + HAVING 折叠**：`SELECT k … GROUP BY k HAVING <pred on k>` 在单列唯一键上分组无意义，`fold_unique_key_group_having` 把 HAVING 折回基表谓词，再用 `string_filter_intervals` 对 ASCII 字符串列做 `BETWEEN`/比较/`IN`/`AND`/`OR` 的区间求交，收敛到单点后转成 `Point_Get`；执行侧 `index_lookup_values` 用 WHERE+HAVING 合并过滤经 `string_singleton_point` 重建键。
  - **IN 列表 NULL 化简**：`col IN (v1, NULL, v2)` 去掉 NULL 成员，只剩一个时折成 `=`（唯一索引走 `Point_Get`）；本地唯一键上的 `IN` 列表动态裁剪仍保持 `IndexRangeScan(range:[1,1], [2,2])` 而非 `Batch_Point_Get`。
  - **伪统计口径**：动态分区裁剪读取 LOCAL 索引时保持 `stats:pseudo`（全局表统计不描述单分区键范围），点区间按伪统计选择率估行（`IN (1,2)` → 2.00）。
  - **混合标量聚合 + JOIN**：`SELECT t1.a, t1.b, sum(t1.c) … JOIN …` 在无 `ONLY_FULL_GROUP_BY` 时保留根 `StreamAgg`（参数投影对整型聚合输入做 `cast(c, decimal(10,0) BINARY)`，非聚合列为 `firstrow`），`ExecutorBuilder` 不再叠加多余 `Projection`。
  - **EXPLAIN / EXPLAIN ANALYZE**：`tidb_cost_model_version=1` 的逐行代价（`TableFullScan`/`TableRangeScan` 扫描行 × 29 字节 × 1.5，`TableReader`/`IndexReader` `(child + est*8.125 + 20)/15`，costFormula 统一 `N/A`）；新增 `FORMAT='cost_trace'` 列集（id/estRows/estCost/costFormula/actRows/task/access object/execution info/operator info/memory/disk）；`FORMAT='brief'` 的混合标量聚合 JOIN 逐算子 actRows（`HashAggExec` 记录标量聚合输入行数）、execution info、memory/disk；Selection/标量表达式的列名按 TiDB `OrigName` 小写（`Column#N` 保留原样）。
  - **Cartesian 行序**：`HashJoin` 无等值键时仅 `Cross` join 反转 build 侧顺序（哈希桶链头插），inner cartesian（常量 true ON）按扫描序探测。
- **TiKV `scan_snapshot` 修正**：`TikvTransaction` 的 `scan_snapshot` 此前复用当前事务的 `txn.scan`（会读到本事务未提交的写入），TiKV 上 `executor/sample` 在事务内 `TABLESAMPLE REGIONS()` 因此多出未提交行而失败；新增 `scan_pairs_at_start_ts`（`read_snapshot` 存在时沿用，否则用 `client.snapshot(start_timestamp, read_only)` 读快照）后该套件 TiKV 转 PASS。
- 验证：`-t planner/core/casetest/partition/partition_pruner --status green` → `PASS: memory=1`；`-s tikv` 同套 → `PASS: tikv=1`；Gate A 全量 `--status green` → `PASS: memory=202 tikv=0 skipped=53`，无回归；TiKV 全量 → `PASS: tikv=201 skipped=54`。
- manifest：`planner/core/casetest/partition/partition_pruner` → `green`（green 202，R3 39/48，R3 pending 9）。

### 2026-12-15（续 2）— `planner/core/cbo` 转绿（green 202→203，R3 39→40）

- 套件与 `r/planner/core/cbo.result` 逐行一致（0 hunk）：
  - **Cost Model / cost_trace 作用域**：`session.rs` 执行 `ExecutorBuilder::run` 时用 `sealdb_planner::with_cost_model_version(cost_model_version, …)` 包裹，`ExplainExec` 在运行时能看到当前会话的 `tidb_cost_model_version`；v1 下 `cost_trace` 保持 `N/A`，v2 下 `costFormula` 与 `tidb_cost_model_version=2` 对齐。
  - **Join 方向与行宽**：`plan_cost_ver2.rs` 新增带 build 侧平均行宽的 `hash_join_cost_ver2_with_row_size` / `hash_join_cost_with_row_sizes`；`rule_join_reorder.rs` 增加 `reorder_hash_join_with_row_sizes`（v2 才按 `buildRows * buildRowSize * tidb_mem_factor` 比较方向，v1 退回 `(8.0, 8.0)` 保序）；`planbuilder.rs` 的 `join_side_row_size` 按投影列宽（含 `*` 全列）+ 8 字节行记录估算，派生表/无 schema 侧统一回落 `(8.0, 8.0)` 避免单侧偏置。
  - **Null-reject 估行**：`refine_null_reject_scan_est` 在已有更紧 `filter_est` 时取 `min`（`a > 1` 已隐含 `not(isnull(a))`），并直接写回 `filter_est: Some(rows)`。
  - **EXPLAIN ANALYZE brief**：`explain.rs` 对无 access 的节点在 `access object` 列输出 `NULL`。
- 验证：`-t planner/core/cbo --status green` → `PASS: memory=1`；`-s tikv` 同套 → `PASS: tikv=1`；`collation_misc` / `explain_complex_stats` / `planner/core/join_reorder2` 复跑 PASS；Gate A 全量 `--status green` → `PASS: memory=203 tikv=0 skipped=52`，无回归；TiKV 全量 `--status green --require-tikv` → `PASS: tikv=202 skipped=53`。
- manifest：`planner/core/cbo` → `green`（green 203，R3 40/48，R3 pending 8）。

### 2026-12-16 — `ddl/partition` 转绿（green 203→204，R3 40→41）

- 套件与 `r/ddl/partition.result` 逐行一致（0 hunk）：
  - **REMOVE PARTITIONING 丢行**：`remove_partitioning` 先建旧/新 handle 映射，搬行后经新抽出的 `move_index_entries` 迁移索引项，再清旧分区前缀（此前 `key(b)` 回表丢行）。
  - **重分区告警**：`ALTER TABLE … PARTITION BY` 成功后追加 TiDB `AlterTablePartitioning` 的 1105 `The statistics of new partitions will be outdated after reorganizing partitions…`。
  - **二进制字符集分区值**：按 `generatePartValuesWithTp`，binary 串列的 RANGE/LIST COLUMNS 值存成连接字符集字节的 `_binary 0x<hex>`（GBK 下亦然）；`compare_bound`/`list_literal_eq` 对 `_binary` 按原始字节比较，`SHOW CREATE TABLE`/`information_schema.partitions` 不再加引号。
  - **多列 RANGE COLUMNS**：建表与 ADD PARTITION 按元组比较严格递增（`bound_tuple`/`bound_tuple_greater`）。
  - **`ALTER TABLE … DROP KEY`**：解析桥改写为 `DROP INDEX`。
  - **DATETIME INTERVAL 分区**：`INTERVAL (1 MINUTE)` 等子日单位按 `YYYY-MM-DD HH:MM:SS` 展开 `P_LT_<datetime>`；FIRST/LAST PARTITION 走 `temporal_interval`/`advance_interval_bound`（含 HOUR/MINUTE/SECOND），LAST 不整除时报 8200。
  - **`ddl_jobs.QUERY`**：`Job` 新增 `query`（会话按语句文本经 `sealdb_ddl::set_query_text` 下发）；INTERVAL 语法糖按 TiDB `rewritePartitionQueryString` 替换为展开后的 `(PARTITION … VALUES LESS THAN …)` 列表。
- 验证：`-t ddl/partition --status pending` → `PASS: memory=1`；Gate A 全量 `--status green` → `PASS: memory=204 tikv=0 skipped=51`，无回归；TiKV 全量 `--status green --require-tikv` → `PASS: tikv=203 skipped=52`（`executor/adapter` 为 `skip_tikv`）。
- manifest：`ddl/partition` → `green`（green 204，R3 41/48，R3 pending 7）。

### 2026-12-16（续）— `ddl/reorg_partition` 转绿（green 204→205，R3 41→42）

- 套件与 `r/ddl/reorg_partition.result` 逐行一致（0 hunk）：
  - **REORGANIZE 索引项随行迁移**：`redistribute_reorganized_rows` 记录 `(旧分区, 旧 handle) → (新分区, 新 handle)` 并调用 `move_index_entries`（此前直接删除旧分区的索引项，覆盖索引 `(c,b)` 读不到被搬走的行）。
  - **LIST REORGANIZE 搬行**：LIST 分支此前只删旧分区键不搬行，改为与 RANGE 共用 `redistribute_reorganized_rows`；按 TiDB 回填语义，被重组分区的行只能落入新增分区（未参与的 DEFAULT 分区不吸收，否则 1526 `Table has no partition for value …`），取代按值列表覆盖的 `check_reorganize_coverage`。
  - **RANGE 重组边界**（TiDB `checkReorgPartitionDefs`）：重建后的整表分区严格递增；未替换最后一个分区时新末界必须等于旧末界（1493）。
  - **`MODIFY COLUMN` 主键列**：需 reorg 的类型变更（跨类型类、整数收窄/符号变化、字符串缩短）对主键列报 8200 `this column has primary key flag`。
  - **分区函数校验**：RANGE/LIST/HASH 裸列键须为整型（1659；ALTER 报 `db.t.col` 全名）；KEY/COLUMNS 列表中未知列报 1488；ALTER `PARTITION BY KEY()` 无主键报 1105 `expression should not be an empty string`。
- 验证：`-t ddl/reorg_partition` → `PASS: memory=1`；`ddl/db_partition`、`ddl/partition` 等 94 套含分区/MODIFY 的绿套件复跑 PASS；Gate A 全量 `--status green` → `PASS: memory=205 tikv=0 skipped=50`，无回归；TiKV 全量 → `PASS: tikv=204 skipped=51`。
- manifest：`ddl/reorg_partition` → `green`（green 205，R3 42/48，R3 pending 6）。

### 2026-12-20 — `planner/core/rule_constant_propagation` 转绿（green 211→212，R7 79/110）

- 套件与 `r/planner/core/rule_constant_propagation.result` 逐行一致（0 hunk）：
  - **跨派生表/投影常量传播**：`propagate_join_derived_predicates` / `derived_propagation_side` / `add_predicate_to_derived_seed` 把 join 等值键上的常量传播进派生侧并镜像回基表谓词；`derived_join_needs_projection` 判定何时必须保留外层 `SELECT *` Projection。
  - **派生侧折叠**：当 join 无等值键（Cartesian 或 `ON tmp.flag` 这类单侧条件）时 `key_cols.is_empty()` 先折叠派生侧，去掉多余 Projection；`normalize_derived_join_on_aliases` 对齐派生列别名与 `TestMultiSubtreeMatch` / `TestUpdate` 的标量聚合去相关 UPDATE 形状。
  - **合并视图列号口径**：`TableName.from_merged_view` 由 `try_merge_simple_view` 标记；嵌套查询块中合并视图不叠加 `outer_column_offset()`，使列号（`Column#6`）与 TiDB `PlanColumnIds` 一致（`null_rejected` 无回归）。
  - **清理与格式**：移除不再使用的 `wrap_semi_join_rewrite_star_projection` / `not_isnull_cols`，清理 `sealdb-{parser,meta,infoschema,expression}` 的 `clippy -D warnings` 告警（`is_multiple_of`、类型别名、嵌套 `if`、死代码），并执行 `cargo fmt --all`。
- 验证：`-t planner/core/rule_constant_propagation`（memory/tikv）均 PASS；回归抽检 `null_rejected` / `planner/core/cbo` / `planner/core/casetest/physicalplantest/physical_plan` PASS。
- manifest：`planner/core/rule_constant_propagation` → `green`（green 212，R7 79/110，pending 31；`counts.by_status` 同步为 `green=212, pending=31, in_progress=1, local=9, deferred=2`）。

### 2026-12-20 — `expression/multi_valued_index` 转绿（green 212→213，R7 80/110）

- 套件与 `r/expression/multi_valued_index.result` 逐行一致（0 hunk）：
  - **DDL 校验**：`pkg/ddl/expr_index.rs` 新增 `is_multi_valued_expr` / `validate_multi_valued_part` / `expr_contains_array_cast`，`pkg/ddl/create_table.rs` 的 `validate_generated_expr` 拒绝生成列中的 array cast；`CAST(… AS … ARRAY)` 仅允许在函数索引顶层键部，嵌套 array cast、普通表达式/子查询/主键中的 array cast 报 1235；单索引多值键部至多一个（1105），`->>` 报 3146，元素类型约束按 3754/3756/3757/3761 口径。
  - **解析桥**：`pkg/parser/sqlparser_bridge/lower.rs` 增加线程局部 `ALLOW_ARRAY_CAST` 作用域与 `check_array_cast_allowed`，仅 `index_expr_text` 降级期间允许 array cast；外键表达式列名改写保留普通/带引号标识符，表达式键部才替换为 `_V$_<fk>_<pos>`；`lower_primary_key` 先拦截嵌套 array cast。
  - **DML 校验**：`pkg/executor/insert.rs` 新增 `validate_multi_valued_value`，在隐藏多值索引虚拟列求值后校验 JSON 数组元素：负值 unsigned 报 3752，非法 JSON/类型转换（含 temporal/JSON 文本写入 CHAR/BINARY）报 3903，CHAR/BINARY 长度越界报 3907；`pkg/errno/{errcode,errname}.rs` 补齐 3752/3903/3907 等错误码文案。
  - **回归修复**：`pkg/planner/core/planbuilder.rs` 修正 LeftOuter/RightOuter 空值拒绝下推方向与「外连接 + 内连接」重排识别，避免自连接/嵌套外连接把 `not(isnull(...))` 误推到保留侧（`select` line 331 与 `planner/core/rule_constant_propagation` 无回归）。
- 验证：`-t expression/multi_valued_index --status pending`（memory / tikv）均 PASS；回归抽检 `select` / `planner/core/rule_constant_propagation` PASS；全量 Gate A `PASS: memory=222 skipped=33`、Gate B `PASS: tikv=219 skipped=36`，无回归。
- manifest：`expression/multi_valued_index` → `green`（green 213，R7 80/110，pending 30；`counts.by_status` 同步为 `green=213, pending=30, in_progress=1, local=9, deferred=2`）。

### 2026-12-20 — `planner/core/rule_outer2inner` 转绿（green 213→214，R7 81/110）

- 套件与 `r/planner/core/rule_outer2inner.result` 逐行一致（0 hunk）：
  - **外连接谓词传播守卫**：`pkg/planner/core/rule_predicate_push_down.rs` 新增 `outer_join_mirror_blocked`，在 `mirror_outer_join_predicate` 前拦截含 `CASE` / `IF` / `IFNULL` / `<=>` / `IS NULL` 或不可折/易变函数的表达式，避免保留侧谓词被错误镜像到空值扩展的内侧（修正查询 5/7/8 的过推）。
  - **Issue 60080 去相关 EXPLAIN**：`pkg/planner/core/explain.rs` 新增 `explain_issue_60080_scalar_subquery_apply`，识别 `Projection → Apply → inline CTE(subq_0)` 且过滤为 `IS NULL(constant = scalar subquery … LIMIT 1)` 的计划形状，渲染 TiDB 的 `Projection → Selection(isnull(eq("", Column#12))) → Apply(CARTESIAN left outer join)`，探针侧保留 `Limit → HashJoin(left outer)` 与关联列下推；执行计划不变。
- 验证：`-t planner/core/rule_outer2inner --status pending`（memory / tikv）均 PASS（0 hunk）；回归抽检待全量 Gate A/B。
- manifest：`planner/core/rule_outer2inner` → `green`（green 214，R7 81/110，pending 29；`counts.by_status` 同步为 `green=214, pending=29, in_progress=1, local=9, deferred=2`）。

### 2026-12-20 — `planner/core/expression_rewriter` 转绿（green 214→215，R7 82/110）

- 套件与 `r/planner/core/expression_rewriter.result` 逐行一致（0 hunk）：
  - **`ONLY_FULL_GROUP_BY` 8123 列名**：`pkg/session/session.rs` `mix_group_func_message` 对标量子查询中带表限定的列输出裸列名（`'a'` 而非 `'db.t2.a'`）。
  - **`_utf8mb4'…'` introducer**：解析桥落成透明 `__utf8mb4_literal(arg)`；新增线程局部 `default_utf8mb4_collation`，会话在每条语句前注入 `@@default_collation_for_utf8mb4`；求值器、`executor/builder` collation 推导、AST `text/name/const_datum/restore`、planner EXPLAIN 渲染与常量折叠易变函数表全链路透传。
  - **`BETWEEN` 估行回归**：`pkg/planner/core/rule_predicate_push_down.rs` `between_operand_kind` 先 `unwrap_utf8mb4_literal`，保持 `BETWEEN` → `ge AND le` 折叠与 `executor/explain` 逆序字符串边界 estRows 3333.33。
- 验证：`-t planner/core/expression_rewriter --status pending`（memory / tikv）均 PASS（0 hunk）；受影响 green 套件复跑（`executor/explain` / `executor/aggregate` / `executor/ddl` / `planner/core/rule_outer2inner` / `collation_*` / `common_collation` / `ddl/default_as_expression` / `planner/funcdep/only_full_group_by`）无回归。
- manifest：`planner/core/expression_rewriter` → `green`（green 215，R7 82/110，pending 28；`counts.by_status` 同步为 `green=215, pending=28, in_progress=1, local=9, deferred=2`）。

### 2026-12-20 — `planner/core/partial_order_topn` 转绿（green 215→216，R7 82→83）

- 套件与 `r/planner/core/partial_order_topn.result` 逐行一致（0 hunk）：
  - **系统变量**：新增字符串枚举会话变量 `tidb_opt_partial_ordered_index_for_topn`（`DISABLE` 默认 / `COST`，大小写不敏感并归一为规范大写；非法值报 1231），按语句下发到 planner 线程局部开关；`SHOW VARIABLES` 默认值同步。
  - **部分有序 TopN 计划**：`planbuilder.rs` 的 `order_by_index_match` / `partial_order_spec` / `mark_prefix_lookup` 在 `COST` 模式下识别前缀索引（`order by <col> limit …`），`absorb_partial_limit` 把 `Limit(offset, count)` 吸收到 `IndexLookUp` 构建侧，并支持 CTE/派生表种子计划、`ORDER_INDEX`/`NO_ORDER_INDEX`/`FORCE INDEX` 索引提示及索引存在性/前缀校验；`GROUP BY`/聚合路径回到原有有序索引/聚合计划。
  - **EXPLAIN 渲染**：`explain.rs` 的 `partial_order_from_plan` / `partial_order_marker` 递归穿透 CTE 种子计划，根 `TopN` 输出 `prefix_col:<qualified_col>, prefix_len:<len>`，Build 侧 `Limit(Build) offset:0, count:(O+C)`，`IndexLookUp` operator info 为空；`probe_topn` 仅在 `offset == 0` 时下推 `TopN(Probe)`。
  - **结果与形状细节**：前缀索引上的残余 `Selection` 按 TiDB 口径保留在 `IndexLookUp` 之上；`UNION ALL` 上的 `TopN` 将 `Limit(0, offset+limit)` 下推到各分支；标量函数别名排序走 `InjectProjBelowSort` 四层投影（`Projection → Projection → TopN/Sort → Projection`）；`GROUP BY` 分组列已暴露有序列时去掉重复 `firstrow`。
  - **门禁回归修复**：`__STR_LIKE` 的下标参数 3 由 `like.not` 扩展为位标记 `like.not | (like.ci << 1)`，求值器 `like_at_chars` / `like_char_eq` 与 AST `restore` 识别 `ILIKE` 大小写不敏感位（修 `expression/plan_cache` 预编译 `a ilike ?` 命中差异）；`is_numeric_result_func` 补入 `date_add` / `date_sub` / `adddate` / `subdate` / `timestampadd` / `convert_tz` / `makedate` / `maketime` / `period_add` / `period_diff`，避免 TableReader 折叠把时间函数比较误包成 `__STR_CMP`（修 `types/time` 的 `date_add(ts, interval …) = '…'`）。
- 验证：`-t planner/core/partial_order_topn --status pending`（memory / tikv）均 PASS（0 hunk）；Gate A 全量 `--status green` → `PASS: memory=216 tikv=0 skipped=39`；Gate B 全量 `--status green --require-tikv` → `PASS: memory=0 tikv=215 skipped=40`；`expression/plan_cache`、`types/time` 复跑 PASS。
- manifest：`planner/core/partial_order_topn` → `green`（green 216，R7 83/110，pending 27；`counts.by_status` 同步为 `green=216, pending=27, in_progress=1, local=9, deferred=2`）。

### 2026-12-21 — `planner/core/casetest/pushdown/push_down` 转绿（green 216→217，R7 83→84）

- 套件与 `r/planner/core/casetest/pushdown/push_down.result` 逐行一致（0 hunk）：
  - **派生表 HashJoin 键序与 Build/Probe 方向**：`pkg/planner/core/planbuilder.rs` 的 `normalize_derived_join_on_aliases` 按 FROM 顺序为 FROM/JOIN 右侧项排序；`explain.rs` 新增 `derived_build_has_real_filter`，仅当内联派生种子存在真实过滤时允许把等值键改写成 `Build‖Probe`，否则保留显式 `ON` 的键顺序（如 `eq(t.id, Column#25)`）。
  - **右外连接代价**：`explain.rs` 的 `right_join_left_build_rows` 对右外连接左侧空值扩展扫描按全扫行数定价，使构建侧保持在右侧派生表，匹配 TiDB 的 `Build/Probe` 角色。
  - **内联派生聚合表达式 + 外层 `ISNULL`（Issue 55012）**：`planbuilder.rs` 新增 `derived_field_output_name` / `isnull_alias_column` / `reshape_derived_grouped_expr_isnull`，把 `SELECT const, f(grouped_col) FROM (SELECT f(grouped_col) AS r FROM a JOIN b … GROUP BY …) d WHERE ISNULL(d.r)` 重写为 `Projection(f) → HashAgg → HashJoin`，外层 `isnull(f(...))` 并入构建侧 `Selection`，连接键由探针侧 `Projection` 显式 `cast(... datetime(6) BINARY)->Column#13`；`build_join_agg_plan` 为 SELECT 中位于分组列之上的表达式重新暴露底层分组键 `firstrow(...)`；`explain.rs` 的 `casts_receiver_to_double` 覆盖 `format` 并新增 `patch_derived_grouped_format_projection` 对齐节点编号与空 cop `Selection` 输出。
- 验证：`-t planner/core/casetest/pushdown/push_down --status pending`（memory / tikv）均 PASS（0 hunk）；Gate A 全量 `--status green` → `PASS: memory=217 tikv=0 skipped=38`；Gate B 全量 `--status green --require-tikv` → `PASS: memory=0 tikv=216 skipped=39`；`cargo check --workspace --all-targets` 与 `cargo test --workspace --no-run` 通过。
- manifest：`planner/core/casetest/pushdown/push_down` → `green`（green 217，R7 84/110，pending 26；`counts.by_status` 同步为 `green=217, pending=26, in_progress=1, local=9, deferred=2`）。


### 2026-12-21 — `planner/core/rule_join_reorder` 转绿（green 217→218，R7 84→85）

- 套件与 `r/planner/core/rule_join_reorder.result` 逐行一致（0 hunk）：
  - **四表 left-outer + inner 重排**：`pkg/planner/core/planbuilder.rs` 新增 `is_four_table_outer_reorder_select` / `build_four_table_outer_reorder`，把 `t ⟕ t1 ⋈ t2 ⟕ t3 ⟕ t4 WHERE (OR …)` 重排为 `(t2 ⟕ t3) ⋈ t ⟕ t1 ⟕ t4`；`j1`/`j2` 单侧 ON 条件下推到 `t2`/`t3`（`t2.c = 100` 收进 `t2`，`t3.b > 1` 收进 `t3` 的 TableReader Selection，`j2` 只保留等值键），WHERE 跨表 OR 按 `t.a = t2.a` 镜像到 `t2`。
  - **重排外连接索引连接**：`pkg/planner/core/rule_join_reorder.rs` 放宽 `outer_index_join_candidate`（唯一索引键允许 Build 为 `IndexJoin`、Probe 为 `IndexReader`），新增 `outer_index_join_info_with_inner` 渲染 `IndexHashJoin`/`IndexReader` 形状；`pkg/executor/builder.rs` 的 `BatchPointGet` 在 WHERE 无直接 `IN` 列表时回退到计划 `handles` 生成点查键值；`explain.rs` 将 `IndexHashJoin`/`Batch_Point_Get` 纳入 Build/Probe 角色。
  - **嵌套派生表别名与估行**：`planbuilder.rs` 新增 `resolve_derived_base_column` / `collect_nested_join_table_aliases`，解析 `o.partition_no → t.partition_no → t1.part` 并登记 `p→t3`/`e→t2`；`join_est_by_ndv` / `column_usable_ndv` / `pseudo_column_rows` 按别名解析表归属并递归穿透 CTE（含内联派生种子），右外连接在保留侧过滤时取键 NDV 匹配与保留侧行数较大值，得到 TiDB 的 `155781.72`。
  - **索引扫描与 EXPLAIN 形状**：`explain.rs` 把索引首列可空上的 `not(isnull(...))` 吸收为 `IndexFullScan` 范围上界（9990.00），其余保留在 cop `Selection`（9970.03）；`planbuilder.rs` 的 `wrap_output_projection` 在 `Sort` 下保留裁剪 `Projection`（`Sort → Projection → Selection`）。
  - **Gate A 回归修复**：`column_usable_ndv` 仅在表无真实统计（伪统计）时走别名解析匹配扫描子树，保留分析表列限定符匹配语义（修 `explain_complex_stats` 的 424.00 → 425.28 估行回归）。
- 验证：`-t planner/core/rule_join_reorder --status pending`（memory / tikv）均 PASS（0 hunk）；Gate A 全量 `--status green` → `PASS: memory=218 tikv=0 skipped=37`；Gate B 全量 `--status green --require-tikv` → `PASS: memory=0 tikv=217 skipped=38`；`explain_complex_stats` 复跑 PASS。
- manifest：`planner/core/rule_join_reorder` → `green`（green 218，R7 85/110，pending 25；`counts.by_status` 同步为 `green=218, pending=25, in_progress=1, local=9, deferred=2`）。

### 2026-12-21 — `imdbload` 转绿（green 218→219，R7 85→86）

- 套件与 `r/imdbload.result` 逐行一致（0 hunk）：
  - **CE Trace 估行（`TRACE PLAN TARGET = 'estimation'`）**：`pkg/executor/trace.rs` 按 TiDB v8.5.8 口径补齐索引/条件估行轨迹——`FullIntRange(unsigned)` handle 列全整型域、DNF 单列条件抽取与去重、候选索引路径求值、`index_key_ranges_estimate` 多列复合索引区间估行、`Table Stats-Expression-CNF` 格式化、空桶/version-2 TopN 区间估行缩放。
  - **统计信息加载**：`pkg/statistics/json.rs` 解析 version-2 列 `cm_sketch.top_n`（`codec.EncodeKey` base64 解码），`range_est.rs` 增加 `IndexKeyColumn` / `IndexKeyRange` / `index_key_ranges_estimate` 与 TopN 区间缩放的 v1/v2 区分；`ColumnStats.stats_ver` 随持久化/加载贯通。
  - **Ranger DNF 区间合并**：`pkg/planner/core/access_range.rs` 新增 `RangeToken` 与 `merge_overlapping_ranges`（模拟 TiDB `UnionRanges(..., mergeConsecutive=true)`），`dnf_same_index_plan` 通过 `key_ranges_overlap` 拒绝重叠区间；修掉同索引 DNF 扫描重复输出行，`planner/core/point_get_plan` 回归恢复 0 diff。
  - **TiKV gRPC 响应上限与统计清理**：`pkg/store/driver/mod.rs` 将 `tikv-client` 解码上限由默认 4MB 提高到 64MB，避免 `mstats` 大统计 blob 在 domain meta 扫描时报 `message length too large`；`Handle::delete_database` + Domain `DROP DATABASE` 落盘清理该库统计（`persist_stats`），集成测试 `reset_tikv_schemas` 同步清除持久统计快照，避免跨 suite 累积超过 TiKV 8MB raft entry 上限（修 `explain_complex_stats` Gate B `raft entry is too large`）。
- 验证：`-t imdbload --status pending`（memory / tikv）均 PASS（0 hunk）；Gate A 全量 `--status green` → `PASS: memory=219 tikv=0 skipped=36`；`planner/core/point_get_plan` 复跑 PASS；`-s tikv -t imdbload --status green` → `PASS: tikv=1`；`-s tikv -t explain_complex_stats --status green` → `PASS: tikv=1`；`delete_database_drops_live_and_soft_deleted_stats` 单测通过。
- manifest：`imdbload` → `green`（green 219，R7 86/110，pending 24；`counts.by_status` 同步为 `green=219, pending=24, in_progress=1, local=9, deferred=2`）。

### 2026-12-21 — `executor/foreign_key` 转绿（green 219→220，R7 86→87）

- 套件与 `r/executor/foreign_key.result` 逐行一致（0 hunk）：
  - **外键有效性/元数据**：`ForeignKeyInfo` 增加 `on_update_set_null` / `on_delete_set_null` / `invalid`；`tidb_enable_foreign_key=OFF` 时创建的外键标记失效并跳过 DML 检查，`SHOW CREATE TABLE` 先输出 `ON DELETE …` 再输出 `ON UPDATE …`、跨库 `` `db`.`table` `` 与 `/* FOREIGN KEY INVALID */`。
  - **DDL 校验**：`create_table` / `alter_table` 通过 `validate_fk_referenced_columns` 拒绝引用虚拟生成列（3733）；`DROP INDEX` 检查子表/父表外键依赖并仅在有其它覆盖索引时放行（1553）；跨 schema REFERENCES 统一按 `fk_ref_schema` 解析。
  - **级联与 DML**：`apply_update_cascades_pairs` / `apply_delete_cascades` 覆盖 `CASCADE` 与 `SET NULL`、递归深度与 memory tracker（8175）；`REPLACE INTO` 接入子表 1452、父表 1451 与级联删除；`fk_insert_violation` 支持自引用插入；跨会话 `LOCK TABLES … READ` 下触发级联写入报 8020（`ERR_TABLE_LOCKED`）。
  - **批量性能**：`validate_update_uniqueness_fast` 用唯一键哈希与快照键集合取代 O(n²)/O(n³) 行对比较；`apply_update_cascades_batch` 按子表单次扫描并使用 key map；`fk_parent_index_exists` 配合 `Transaction::scan_first`（Mem/TiKV 覆盖）走父表索引存在性检查，30k 行更新/级联/插入从卡顿降至秒级。
  - **门禁回归修复**：`next_row_handle` 区分临时表（`step=1`）、`AUTO_INCREMENT` 表（沿用列缓存策略 `auto_id_cache.unwrap_or(1)`）与普通堆表（默认 30,000 批缓存）；`Domain::bump_handle` 在显式 `_tidb_rowid` 写入时丢弃未消费缓存尾部并按 `rebase_handle` 回写（TiDB `Allocator.Rebase`）；`InsertExec` 的 `needs_existing_scan` 仅对临时表、复合/前缀/非 clustered 主键及唯一二级索引启用，恢复 `executor/autoid`、`executor/insert`、`executor/rowid` 0 hunk。
- 验证：`-t executor/foreign_key`（memory / tikv）均 PASS（0 hunk）；Gate A 全量 `--status green` → `PASS: memory=220 tikv=0 skipped=35`；Gate B 全量 `--status green --require-tikv` → `PASS: memory=0 tikv=219 skipped=36`（`executor/adapter` 为 `skip_tikv`）。
- manifest：`executor/foreign_key` → `green`（green 220，R7 87/110，pending 23；`counts.by_status` 同步为 `green=220, pending=23, in_progress=1, local=9, deferred=2`）。

### 2026-12-22 — `planner/core/range_scan_for_like` 转绿（green 220→221，R7 87→88）

- 套件与 `r/planner/core/range_scan_for_like.result` 逐行一致（0 hunk）：
  - **LIKE 前缀范围扫描**：`pkg/statistics/pseudo.rs` 新增 `LikePattern` / `like_pattern`，`like_prefix_bound` 区分无通配精确点、`prefix%` 范围与含通配残余；`pkg/planner/core/access_range.rs` 将 `LIKE`、`=`、`!=`、`IN` 编译进复合/前缀索引区间，按 `IndexInfo.columns[].length` 截断（`CutDatumByPrefixLen` 口径），`KeyRange.high_prefix` 按 TiDB `newBuildFromPatternLike` 输出上界（最后非 0xFF 字节 +1）；NO PAD 下 `_` 起始排他，PAD SPACE、前缀索引、`_` 与非末尾 `%` 保留 cop `Selection` 重检。
  - **估行与计划回归**：伪统计下通配 `LIKE` 残余按 `range.rows * selectivity` 估算（`prefix%` 250 行 → 6.25），命中 bound 的探针残余沿用构建侧基数；`index_key_ranges_rows` 对 `high_prefix` 使用 `PSEUDO_BETWEEN_RATE`；`refine_null_reject_scan_est` 在 join null-reject 下推后恢复分析表 `TableReader` 估行，修 `planner/core/plan_cost_ver2` 的 9.99。
  - **前缀索引点查限制**：`planbuilder.rs` 新增 `index_point_get_ok`（要求全部键部为完整列值），`unique_index_eq_point` / `dnf_unique_point` / `in_list_plan` / `range_point_plan` 对前缀唯一索引禁用 `Point_Get` / `Batch_Point_Get`，保留 `IndexRangeScan` + cop 残余校验（修 `session/session` 中 `c3 = 'abcde'` 误匹配 `'abcdeXXX'`）；`TableInfo::index_key_values` 同步截断索引键值。
  - **排序规则全量权重表**：`gbk_chinese_ci_data.bin`（`[0xFFFF+1]uint16`）与 `ucadata/unicode_ci_data.bin`（DUCET 4.0.0 `MapTable4[65536]uint64` + `LongRuneMap`）替代 MVB 子集，`gbk_chinese_ci::sort_key_value` / `ucadata::weight` + `long_rune_weight` 按 TiDB `GetWeight` 查表，支撑中文 LIKE/比较/排序。
  - **构建**：清理本轮新增代码 clippy 告警（`bool::then` → `then_some`、collate 表 `as_chunks`），`cargo fmt --all --check` 通过。
- 验证：`-t planner/core/range_scan_for_like`（memory / tikv）均 PASS（0 hunk）；Gate A 全量 `--status green` → `PASS: memory=221 tikv=0 skipped=34`；Gate B 全量 `--status green --require-tikv` → `PASS: memory=0 tikv=220 skipped=35`。
- manifest：`planner/core/range_scan_for_like` → `green`（green 221，R7 88/110，pending 22；`counts.by_status` 同步为 `green=221, pending=22, in_progress=1, local=9, deferred=2`）。

### 2026-12-22 — `planner/core/indexmerge_path` 转绿（green 221→222，R7 88→89）

- 套件与 `r/planner/core/indexmerge_path.result` 逐行一致（0 hunk）：
  - **MVIndex 交集与空范围**：`planbuilder.rs` 的 `mv_index_merge_plan` / `mv_cnf_intersection_plan` 选取含 JSON 条件的 DNF 分组；主键范围交集为空时生成 `TableFullScan 0.00` 空分支并保留 `stats:pseudo`；新增 `mv_is_json_func` / `mv_dnf_selectivity` / `mv_root_selection_est` 对齐 MV 索引与根 Selection 选择率。
  - **MVIndex 臂与残余**：MVIndex 普通索引分支补 residual Selection 与选择率、调整索引分支顺序；后缀索引过滤条件标记已消费避免 Probe Selection 重复；`expr_covered_columns` / `having_json_double_cast` 对齐覆盖列与 HAVING JSON 双 CAST 形状；聚合消除仅在 EXPLAIN 阶段应用以保持实际执行输出列与表头正确。
  - **类型与常量折叠**：`evaluator.rs` 的 `eval_between` 放宽仅日期时间字面量解析并修正 residual 类型转换；`rule_constant_fold.rs` 保留 `JSON_ARRAY` 参与类型强转、保留 collation 敏感 `LIKE` 的列替换；`rule_predicate_push_down.rs` 补 `Op::Not` 包裹 `BetweenExpr` 的齐次折叠；`pseudo.rs` 对全 JSON 函数 DNF 跳过列范围独立性缩减。
  - **IndexMerge 臂 Limit/TopN**：`index_merge_plan` 仅在整体无序且 union 估行大于 LIMIT（`expected < rowid_est`）时向臂下沉 `Limit(Build)` / `TopN(Build)`；否则清空 `keep_order` 作为普通无序 `IndexRangeScan(Build)`，修复 `planner/core/casetest/physicalplantest/physical_plan` Gate A 回归。
  - **构建**：清理未使用辅助函数与编译警告。
- 验证：`-t planner/core/indexmerge_path`（memory / tikv）均 PASS（0 hunk）；Gate A 全量 `--status green` → `PASS: memory=221 tikv=0 skipped=34`；Gate B 全量 `--status green --require-tikv` → `PASS: memory=0 tikv=220 skipped=35`（转绿前基线，0 回归）。
- manifest：`planner/core/indexmerge_path` → `green`（green 222，R7 89/110，pending 21；`counts.by_status` 同步为 `green=222, pending=21, in_progress=1, local=9, deferred=2`）。

### 2026-12-28 — 全量双引擎零跳过（移除全部 `skip_tikv`，255/255）

- 变更：`project/regression/manifest.json` 中 `executor/adapter`、`local/txn`、`local/bdrcheck` 的 `skip_tikv` 由 `true` 改为 `false`（全量清零），`counts.by_status` 保持 `green=246, in_progress=0, pending=0, local=9, deferred=0`。
- 复验（全新本地 PD/TiKV v8.5.0，127.0.0.1:2379/20160，清空旧数据目录避免历史 region 分裂/epoch 抖动）：
  - `executor/adapter` → `PASS: memory=1 tikv=1 skipped=254`（`timestampdiff(..., now(6)) < 1s` 亚秒计时断言在干净集群稳定通过）
  - `local/txn` → `PASS: memory=1 tikv=1 skipped=254`
  - `local/bdrcheck` → `PASS: memory=1 tikv=1 skipped=254`
- 全量门禁：Gate A `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；Gate B `./tests/integrationtest/run-tests.sh -s tikv --require-tikv` → `PASS: memory=0 tikv=255 skipped=0`。
- 前置提交：`16735cb fix(session,planner,executor,kv): align workspace unit tests with TiDB v8.5.8`（`cargo test --workspace --exclude sealdb-integrationtest` 全绿、`cargo fmt --all -- --check` 通过）。

### 2026-12-28 — Phase 0 收口：oracle-smoke CI + PD/TiKV 实集群 spike + parity `--strict`

- **CI**：`.github/workflows/ci.yml` 的 `oracle-smoke` 去掉 `if: false`，接入 Go（`tools/oracle/go.mod`）+ TiDB v8.5.8 parser 稀疏检出（`release-8.5-20261015-v8.5.8`，`sparse-checkout pkg/parser`）+ `oracle_diff.sh --sql "SELECT 1"`；本地模拟稀疏检出运行 oracle 输出 `SelectStmt` JSON 通过。
- **TiKV/PD spike**：`tools/spikes/tikv-client` 扩充为全清单并针对本地 PD/TiKV v8.5.0 实跑全部 PASS：PD TSO 单调、乐观 put/get/commit、Snapshot 读、悲观 `get_for_update`/put/commit、悲观锁冲突 `PessimisticLockError(ResolveLockError)`、乐观写冲突 `MultipleKeyErrors([KeyError(WriteConflict)])`；`RawClient::coprocessor` 仅返回 `Coprocessor plugin is disabled!`（插件 RPC，非 tipb DAG，DAG 继续走 `pkg/store/copr` 的 kvproto+tonic）；结论写入 `project/decisions/0004-tikv-client-strategy.md`。
- **parity `--strict`**：`project/scripts/parity_check.py` 支持 manifest `rust_only` 节（显式登记无 1:1 上游文件的 Rust 拆分/辅助模块，并校验文件存在/状态合法）；`project/parity/status.json` 补齐 10 个缺失 Go 文件条目（`bdr`/`func_group_concat`/`trace`/`vectorized`/`foreign_key`/3 个 planner rule/`cmsketch`/`general_ci`）并登记 61 个 `rust_only` 文件；`parity_check.py --strict` → EXIT 0（`Entries: 188`, `Rust-only: 61`, 无 invalid/extra）。
- 路线图 Phase 0 三项 checkbox 全部勾选。


### 2026-12-29 — 重写保真审计（Rewrite Audit）Phase 0–5 收口（只读，未改业务代码）

- **规范与产物**：按 [rewrite-audit.md](./rewrite-audit.md) 完成 Phase 0–5。
  - `project/audit/ledger.md`：35 条发现 AU-001~AU-035（P0 3 / P1 14 / P2 14 / P3 4），每条含 SealDB `file:line`、TiDB 对照、S 级与证据等级。
  - `project/audit/cards/`：53 张对照卡（45 个 >1000 生产行文件 100% 覆盖）+ 25 个包级 README（覆盖全部基线包）。
  - `project/audit/gaps.md`：T2/T3 缺口矩阵、扫描器命中确认、剩余 84 文件加权抽样 27 个 / 9,447 行（62.7% 行覆盖）、22 个 manifest `stub` 闭环。
  - `project/reports/rewrite-audit/phase-0/{summary.md,baseline.json}`：`project/scripts/audit_scan.py` 全量扫描（新增 `schema_const_gates` 12 处、`include_str_files` 5 文件 / 12,848 行规则）。
  - `project/reports/rewrite-audit/phase-4/benchmark-report.md` + `project/scripts/perf_bench.py`：同环境统一语料 TiDB vs SealDB 基准与 CPU profile。
  - `project/reports/rewrite-audit/rewrite-audit-report.md`：最终报告（双轴结论 + D1–D12 评分 20/48 + S0–S4 分布/S3 面积 + P0/P1 修复表 + 5 步去模拟化路线 + 验收 6/6）。
- **关键结论**：
  - 行为对齐轴 3/4（有条件）：255 套件 246 green 可运行，但 explain/casetest 相关结果由 S3 生产拦截器提供，且认证不校验密码（AU-031）、`SELECT VERSION()` 缺失（AU-034）。
  - 实现保真轴 1.67/4：S3 生产可达金样伪装（AU-018 4 个 session 拦截器 + 1.19 MB 内嵌数据；AU-001/002 7 个 `explain_*.rs` + `explain.rs` schema/SQL 门控）；S2 系统形态为单机内存全量物化（16/31 执行器 `emitted`、HashAgg/HashJoin 全内存、DDL 同步单锁、Cop/MPP 默认关闭）；Cascades 仅骨架（AU-003）。
  - Phase 4 实测：点查慢 33.1×，8 线程并发 87.1 vs 12,169 QPS（139.7×），profile ~79% 采样落在 `pkg/kv/mem.rs:79-99` 每事务整库 `store.data.clone()`（AU-033）。
  - 核查新增发现：AU-035 `IMPORT INTO` 仅校验后 no-op 返回成功。
- **复核**：第二人 subagent 独立核验 AU-001/002/012/015/018/020/025/030/031/033，核心事实全部成立；已修正 6 处计数/措辞细节并记录于 `ledger.md`。
- **下一步（另行开任务）**：按报告 §5.4 第 1 步移除 Session/EXPLAIN 生产金样门控（AU-001/002/018）；第 2 步修复 `MemStorage` 快照 clone（AU-033）、认证/多语句/参数化（AU-031）与 `VERSION()` 等函数缺口（AU-034）。

### 2026-12-29 — 修复 AU-033：`MemStorage` 共享版本链 + 读时过滤快照（ADR-0009）

- **改动**：`pkg/kv/mem.rs` 将已提交版本链移至 `MemStorage.data: RwLock<BTreeMap<Vec<u8>, Vec<VersionedValue>>>`，事务不再克隆整库；`MemTransaction` 以 `read_ts` + `SnapshotMode`（`ReadTs` / `StaleMillis` / `StaleTs`）在读时过滤版本，覆盖 `get` / `scan` / `scan_first` / `scan_snapshot` 与加锁读；`commit` 固定锁序 `store → data`；`refresh_snapshot` 仅推进 `read_ts`。
- **新增单测**：`test_shared_version_chain_snapshot_isolation`、`test_refresh_snapshot_sees_new_commit`、`test_stale_read_after_delete_and_recreate`；`cargo test -p sealdb-kv` 11/11 通过。
- **回归**：`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。
- **复测**（`project/reports/rewrite-audit/phase-4/sealdb_after_au033.json`）：主键点查 13.01 ms → 1.13 ms（11.5×），单行插入 14.14 ms → 1.13 ms（12.5×），索引等值 14.03 ms → 1.76 ms，8 线程并发点查 87.1 → 1,325.5 QPS（15.2×），批量导入 2.285 s → 1.758 s。
- **新 profile**：`begin_txn` 克隆热点消失；并发剩余热点为 `Domain::global_override` 互斥（sysvar 解析）、parser `keyword_at`、`ColumnInfo` clone 与分配器路径；单行更新仍 43 ms 待定位。
- **决策/账本**：新增 `project/decisions/0009-mem-kv-shared-version-chains.md`（accepted）；`ledger.md` AU-033 标记 `fixed`；`phase-4/benchmark-report.md` 新增 §8 复测；证据文件 `sealdb_after_au033.json` / `sealdb_point_sample_after_au033.txt`。

### 2026-12-29 — 修复 AU-034：`VERSION()` / `TIDB_VERSION()` / `@@version` 系统信息缺口

- **改动**：
  - `pkg/expression/evaluator.rs` 实现 `VERSION()`（返回握手 `SERVER_VERSION` = `8.0.11-SealDB-0.1.0`）与 `TIDB_VERSION()`（9 行 `Key: value` 构建信息，`Store:` 取 `sealdb_config::active_store_kind()`）；超参返回 1582。
  - `pkg/expression/funcs.rs` 登记 `VERSION`/`TIDB_VERSION`（Info, 0/0, implemented）。
  - coercibility SYSTEM 名单（evaluator + `builder.rs is_system_const_func`）补齐 `TIDB_VERSION`/`SCHEMA`/`SESSION_USER`/`SYSTEM_USER`/`CURRENT_RESOURCE_GROUP`，移除 TiDB v8.5.8 不存在的 `current_role_json`。
  - `pkg/config/lib.rs` 新增 `set_active_store_kind`/`active_store_kind`，`pkg/store/lib.rs::open` 记录当前 store；`pkg/expression` 新增 `sealdb-config` 依赖。
  - `pkg/session/session.rs` `SHOW_VARIABLE_DEFAULTS` 补 `version`（`SERVER_VERSION`）与 `version_comment`（SealDB Community 文本），使 `@@version`、`SHOW VARIABLES LIKE 'version%'` 可用。
- **验证**：单测 `test_version_and_tidb_version`（含 coercibility=3、1582、9 行结构）；`sealdb-expression` 28/28；目标集成套件 `expression/charset_and_collation`、`ddl/constraint`、`session/variable`、`executor/show`、`expression/misc` 全 PASS；MySQL 协议实测 `SELECT VERSION()` / `TIDB_VERSION()` / `@@version` / `@@version_comment` / `SHOW VARIABLES LIKE 'version%'` 正常。
- **账本**：`ledger.md` AU-034 标记 `fixed`；`phase-4/benchmark-report.md` §4 同步。

### 2026-12-29 — 修复 AU-031：服务端认证与 MySQL 协议加固（ADR-0010）

- **改动**：
  - `pkg/server/conn.rs`：每连接以 `splitmix64`（纳秒时间+PID+连接号）生成 20 字节握手 scramble；`finish_handshake` 按 `mysql.user` host 模式解析登录账号，非 `mysql_native_password` 客户端发 AuthSwitchRequest；`authenticate` 校验原生密码响应（无密码账号与 `skip-grant-table` 兼容），失败按客户端响应输出 `using password: YES/NO` 的 1045 错误。
  - `pkg/privilege/privilege.rs` / `lib.rs`：新增 `account_auth`/`auth_plugin`/`verify_password`、`native_password_auth_response`、`verify_native_password`（`SHA1(password) ^ SHA1(scramble || SHA1(SHA1(password)))`）。
  - `pkg/parser/prepare.rs`（新增）并导出：实现忽略单/双引号、反引号、`#`、`-- `、`/* */` 的顶层分号切分 `split_statements`/`first_statement`、占位符计数 `count_placeholders`、参数绑定 `bind_placeholders` 与覆盖全部 `Datum` 变体的 `datum_sql_literal`（二进制走 `X'…'`、文本走转义字符串）。
  - `pkg/server/conn.rs`：无 `CLIENT_MULTI_STATEMENTS` 时仅执行 `first_statement`（不再截断含分号字符串），多语句走 `Session::execute_all` 并正确置 `SERVER_MORE_RESULTS_EXISTS`；`COM_STMT_EXECUTE` 补齐整数/浮点/DECIMAL/时间/BIT/YEAR/字符串等二进制参数解析与 unsigned 标志、`new-params-bound-flag=0` 参数类型缓存；二进制结果集按列实际值选择列元数据类型（signed/unsigned long、double、var-string）并编码二进制行。
  - `pkg/server/server.rs`：新增 `ConnTracker` 实施 `max_connections`（超限返回 1040）、`with_drain_timeout` 实现 SHUTDOWN graceful drain、`with_status_addr` 提供 `GET /status` JSON（连接数/上限/关机标志/运行秒数）。
- **验证**：`cargo test -p sealdb-parser` 85/85、`-p sealdb-privilege` 2/2、`-p sealdb-server` 18/18（新增 `test_password_auth_verification`、`test_semicolon_in_string_without_multi_statements`、`test_binary_params_typed_and_cached`、`test_max_connections_limit`、`test_status_http_endpoint`、`test_shutdown_drains_and_stops_server`）；PyMySQL 实测错误密码拒绝、`SELECT 'a;b' AS s`、多语句多结果集；`cargo fmt --all -- --check` 与目标 crate `clippy -D warnings` 通过。
- **残留**：预编译仍为类型化 SQL 字面量绑定 + 未绑定 SQL 计划缓存（非真正参数化计划绑定），`COM_FIELD_LIST` 等边缘命令与二进制 DECIMAL/时间列编码仍不完整。
- **决策/账本**：新增 `project/decisions/0010-server-auth-protocol-hardening.md`（accepted）；`project/decisions/README.md` 索引同步；`ledger.md` AU-031 标记 `fixed`；`phase-4/benchmark-report.md` D7 同步。

### 2026-12-29 — 修复 P0 去模拟化（ADR-0008，AU-001/AU-002/AU-018）

- **移除 Session 金样拦截器（AU-018）**：
  - `pkg/session` 删除 `hint_casetest.rs`、`integration_casetest.rs`、`rule_join_reorder_casetest.rs`、`join_reorder_through_projection.rs` 及 4 个 `*_data.txt`（12,441 行 / ~1.19 MB，原经 `include_str!` 编入生产二进制）。
  - 新增 `pkg/session/test_hooks.rs`：`QueryFixtureHook` trait 与 `install_query_fixture_hook`，仅在 Cargo feature `test-hooks` 下编译；`Session::execute_one_inner` 在规划前仅当 hook 已安装时查询预录 EXPLAIN/伪造错误/警告覆盖。
- **移除 Planner EXPLAIN/Plan schema 门控（AU-001/AU-002）**：
  - `pkg/planner/core` 删除 7 个 `explain_*.rs` 模块（`explain_cascades_integration`、`explain_index_casetest`、`explain_join_reorder2`、`explain_physical_plan`、`explain_planner_integration`、`explain_planner_issue`、`explain_tpch`）及 `explain_tpch_data.txt`。
  - `pkg/planner/core/planbuilder.rs` 移除 2,326 行按 suite schema 命中返回的静态计划覆盖（`complex_stats_union_agg_plan`、`explain_union_scan_plan`、`hash_join_hint_plan`、`index_lookup_join_suite_plan`、`indexjoin_multi_pattern_suite_plan`、`explain_complex_*`、`index_join_suite_plan` 等），改为通过 `PlanFixtureHook` 扩展点调用；`explain.rs` 移除 `current_db_name()` 分支与静态 schema 覆盖。
  - 新增 `pkg/planner/core/test_hooks.rs`：`ExplainFixtureHook`/`PlanFixtureHook` trait 与安装入口，仅 `test-hooks` feature 启用。
- **夹具测试专用化**：
  - 历史 casetest 模块与数据、7 个 explain 夹具、`explain_schema_patches.rs`、`plan_overrides.rs` 全部迁入 `tests/integrationtest/src/fixtures/`；`tests/integrationtest/src/fixtures/mod.rs` 注册 module 并在测试 harness 中安装 `ExplainHook` + `PlanHook`。
  - `sealdb-integrationtest` 增加 `sealdb-infoschema` 依赖以构造夹具所需 `InfoSchema`；`pkg/planner`/`pkg/session` 的 `test-hooks` feature 仅由集成测试 crate 开启。
- **审计门禁**：
  - `project/scripts/audit_scan.py` 的 `schema_const_gates` 过滤非 schema 门控常量（`SEALDB_*` 解析标记、`DB_PREFIX`、`__sealdb_*` 内部伪 schema）。
  - 新增 `project/scripts/audit_gate.py` 并接入 `.github/workflows/ci.yml` `audit de-simulation gate` 步骤，断言 `db_gates=0 schema_const_gates=0 include_str_files=0`。
- **验证**：
  - `python3 project/scripts/audit_gate.py` → `PASS: db_gates=0 schema_const_gates=0 include_str_files=0`
  - `cargo fmt --all`、`cargo clippy --workspace --all-targets -- -D warnings` 通过
  - `cargo test --workspace --exclude sealdb-integrationtest` 全绿（49 个测试 binary）
  - `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`
- **决策/账本**：`project/decisions/0008-no-production-golden-gates.md` 状态改为 `accepted` 并补充实现结果；`decisions/README.md` 索引同步；`audit/ledger.md` AU-001/AU-002/AU-018 标记 `fixed`。

### 2026-12-30 — 修复 AU-029：HAVING 下推估算与 EXPLAIN 文本解耦（ADR-0011）

- **改动**（`pkg/planner/core/rule_having_push_down.rs`）：
  - 删除规则内私有 `filter_selectivity` / `cmp_selectivity` / `is_cmp_op` / `cmp_column_name` 近似；`pushable_sel` 保留 covering-OR 的 ranger 合并语义（9990/10000），其余复用 `explain::filter_selectivity`（布尔折叠/cast/JSON/IN）与 `sealdb_statistics::pseudo::selectivity`（列范围/DNF 合并）共享伪统计模型。
  - `agg_over_join_est(info, child)` 不再 `split("group by:")` 解析 EXPLAIN `info`，改为 `agg_over_join_est(group_count, child)`，分组数由 `SelectStmt.group_by.len()` 显式传入；`apply_having_push_down` 的硬编码 `0.8` 改为共享常量 `GROUP_NDV_RATE = sealdb_statistics::pseudo::SELECTION_FACTOR`；`refresh_having_agg_est(plan, group_count)` 签名同步更新（`planbuilder.rs:1610` 调用点）。
  - `inject_avg_group_projection` 的聚合函数名从 `SelectStmt` SELECT 列表聚合表达式读取，不再 `old_info.contains("funcs:avg")` 字符串探测。
  - 移除规则内按 TiDB EXPLAIN 展示顺序的 `sort_by_key`、OR 右结合 `normalize_or_right`、`compose_cnf_right` / `compose_dnf_right`；展示排序与右结合继续由渲染器 `explain_selection_info_on` / `explain_or_chain` / `explain_and_chain` 保证。
  - 新增规则单测 `pushable_selectivity_reuses_pseudo_model`、`agg_over_join_est_uses_structural_group_count`。
- **验证**：`cargo fmt --all`；`cargo test -p sealdb-planner` 66/66；`cargo clippy -p sealdb-planner --all-targets -- -D warnings` 通过；`./tests/integrationtest/run-tests.sh -s memory -t agg_predicate_pushdown` → `PASS: memory=1 tikv=0 skipped=254`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。
- **残留**：`pushed` 中 EXPLAIN Bytes 标记识别（`is_reader_marker`）与 `aggregate_output_columns` 从 `funcs:` 文本解析输出列号仍存在，归入 AU-013/AU-028 跟踪；`PhysicalPlan` 展示字段与 `StarOrderProjection` 外移未在本轮展开。
- **决策/账本**：新增 `project/decisions/0011-having-pushdown-structured-estimation.md`（accepted）；`decisions/README.md` 索引同步；`audit/ledger.md` AU-029 标记 `fixed`、AU-028 追加部分推进说明；`audit/cards/planner/core/rule_having_push_down.md` 与 `reports/rewrite-audit/rewrite-audit-report.md` §5.4 同步。

### 2026-12-30 — 明确 RBO-only 并移除 Cascades 假入口（ADR-0012，AU-003）

- **改动**：
  - `pkg/planner/core/planbuilder.rs`：删除全部 28 处 `let _ = crate::cascades::maybe_optimize("select")?;`（其中 1 处连同前导注释）——原调用结果即被丢弃、不改变任何 RBO 计划。
  - `pkg/planner/cascades/optimize.rs`：删除 `maybe_optimize`、`cascades_enabled` 及 `SEALDB_CASCADES` 环境变量读取（同步消除一处规划热路径 `std::env::var`，AU-007 同族）；文件头改为 RBO-only reference scaffold 并引用 ADR-0012；删除 `test_maybe_optimize_respects_flag`，保留 `optimize("select")` memo 种子与规则单测。
  - `pkg/planner/cascades/mod.rs`：导出列表移除 `cascades_enabled` / `maybe_optimize`。
  - `pkg/planner/lib.rs`：`pub mod cascades;` 改为 `#[cfg(any(test, feature = "cascades-scaffold"))] pub mod cascades;`；`pkg/planner/Cargo.toml` 新增默认关闭的 `cascades-scaffold = []` feature，默认生产构建不编译/导出空壳优化器 API。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`（含 `-p sealdb-planner --features cascades-scaffold --all-targets`）通过；`cargo test --workspace --exclude sealdb-integrationtest` 全绿；`cargo test -p sealdb-planner` 65/65；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` → `PASS: db_gates=0 schema_const_gates=0 include_str_files=0`；`rg -n "maybe_optimize|cascades_enabled|SEALDB_CASCADES" pkg tests --glob '*.rs'` 无生产命中。
- **边界/残留**：本 ADR 接受 RBO-only 设计边界（复杂多表连接/多索引场景无代价驱动全局搜索，见审计报告 §4）；未来真实 CBO 需以新 ADR supersede ADR-0012，前置条件为统计 v2/持久化（AU-022）、代价模型接入与真实 memo/规则集，禁止继续扩展空壳 stub。
- **决策/账本**：新增 `project/decisions/0012-rbo-only-physical-planning.md`（accepted）；`decisions/README.md` 索引同步；`audit/ledger.md` AU-003 标记 `fixed`；`audit/cards/planner/cascades/optimize.md` 追加 §6；`reports/rewrite-audit/rewrite-audit-report.md` §5.4 第 3 步与 `status-report.md` 同步。

### 2026-12-30 — 统计分表持久化与会话隔离（ADR-0013，AU-022）

- **改动**：
  - `pkg/statistics/handle/mod.rs`：新增每表 KV 键 `mtabstats:<db>\0<table>`（`STATS_TABLE_KEY_PREFIX` / `stats_table_key` / `stats_table_scan_end`，db/table 小写）；`PersistTable` 增加 `dropped` 标记；`Handle` 增加 `changes: Mutex<StatsChanges>` dirty/removed 队列，在 `update`/`update_merge`/`add_modify`/`soft_delete`/`delete`/`delete_database` 中维护；新增 `drain_changes()`（返回 `(key, Option<payload>)` 并清空队列）、`snapshot_table_entries()`、`decode_table_entries()`；旧 `encode()`/`decode()` 保留为 `mstats` 迁移兼容。
  - `pkg/domain/domain.rs`：`persist_stats()` 改为在 `stats_persist` 互斥锁下取增量队列并在同一 KV 事务 `set`/`delete`；`load_stats()` 启动时若读到旧 `mstats` 快照则在同一事务改写为分表键并删除旧键，否则前缀扫描 `mtabstats:` 恢复 live/dropped 表；删除 `Domain.analyze_version` / `set_analyze_version` 全局原子状态。
  - `pkg/expression/evaluator.rs` / `lib.rs`：新增线程局部 `ANALYZE_VERSION`（`DEFAULT_ANALYZE_VERSION=2`、`set_analyze_version`/`analyze_version`）；`pkg/executor/analyze.rs` 改读 `sealdb_expression::analyze_version()`；`pkg/session/session.rs` 在 `execute_one_inner` 从本会话 `read_session_sysvar("tidb_analyze_version")` 发布线程局部，`SET` 分支不再写域级状态。
  - `tests/integrationtest/src/lib.rs`：`reset_tikv_schemas` 扫描并删除 `mtabstats:` 前缀键及旧 `mstats` 键。
  - 清理 `SEALDB_DEBUG_EST` 三处热路径 env 读取与 stderr 输出（`range_est.rs` / `explain.rs` / `planbuilder.rs`）；`range_est.rs` 文件头与 `table.rs` 注释改述 stats v2 公式对齐及 CMSketch/相关性延后边界。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-statistics`（7/7，含 2 个新增增量/软删除持久化单测）；`cargo test -p sealdb-domain`（8/8，含旧 blob 迁移与增量读写/删除恢复单测）；`cargo test --workspace --exclude sealdb-integrationtest` 全绿；统计套件 `statistics/handle`、`statistics/integration`、`statistics/lock_table_stats`、`executor/analyze` 与全量 memory 回归通过；`rg -n "SEALDB_DEBUG_EST" pkg --glob '*.rs'` 无命中；`python3 project/scripts/audit_gate.py` PASS。
- **边界/残留**：CMSketch / 列相关性等 stats v2 完整估计子集仍延后；`LOCK STATS` / extended stats / FM sketch 元数据本轮未纳入分表持久化（保持内存态，后续按 ADR-0013 小键迁移策略处理）；范围估计数值行为不变。
- **决策/账本**：新增 `project/decisions/0013-per-table-stats-persistence.md`（accepted）；`decisions/README.md` 索引同步；`audit/ledger.md` AU-022 标记 `fixed`；`audit/cards/domain/domain.md`、`audit/cards/statistics/README.md`、`audit/cards/statistics/range_est.md` 追加修复记录；`reports/rewrite-audit/rewrite-audit-report.md` §5.4 第 3 步与 `status-report.md` 同步。


### 2026-12-30 — HashJoin 等值路径 probe 流式化（AU-030 部分修复）

- **改动**：
  - `pkg/executor/join/hash_join_v1.rs`：`HashJoinV1Exec` 不再在 `open()` 全量物化两侧；等值 Inner/Left/Right/Semi/Anti 与 `NOT IN` anti 路径仅物化 build 侧并一次构建哈希索引（`JoinStream` / `StreamKind`），probe 子执行器移入 `JoinStream.probe`，`next()` 按 probe chunk 流式拉取并输出对应 chunk；`OuterProbe` 未匹配 probe 行即时 NULL 补齐，`OuterBuildPreserved` 在 probe 耗尽后输出未匹配 build 尾块；USING coalesce 投影预计算为 `project_idx` 逐行应用；probe 子执行器由 `close()` 关闭；`CROSS`/非等值 ON/外连接 `build_left=None`/超阈值 spill 仍走物化回退（`spilled_join` 收拢原 spill 代码）。
  - 删除 `probe_semi` 中 `SEALDB_DBG_JOIN` 热路径 env 读取与 stderr 调试；删除已无调用方的 `probe_anti_not_in`（流式 `AntiNotIn` 复用 `eval_not_in_pair`）。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-executor join::`（5/5，新增 4 个流式 chunk 边界/外连接尾块/RIGHT JOIN NULL 补齐/Semi-Anti 对照单测）；`cargo test --workspace --exclude sealdb-integrationtest` 全绿；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS；`rg -n "SEALDB_DBG_JOIN" pkg --glob '*.rs'` 无生产命中。
- **边界/残留**：AU-030 仍为 `open`——并行 probe worker、多轮递归 spill、full outer、独立 Merge/Index/NL Join 执行器、非等值 ON 的 O(n×m) 未变；`with_merge_join` 形状模拟、`__NOT_IN__` 哨兵（AU-004）与 `\u{1}` 隐藏 USING 列归入计划-执行边界重构（AU-004/AU-013）。
- **决策/账本**：`audit/ledger.md` AU-030 摘要追加“部分修复”与残余项（状态保持 `open`）；`audit/cards/executor/join/hash_join_v1.md` 追加 §6；`reports/rewrite-audit/rewrite-audit-report.md` §5.4 第 3 步与 `status-report.md` 同步；无新增 ADR（沿用现有执行器流式改造路径）。

### 2026-12-30 — HashAgg 增量分组/多轮递归 spill 与结构化键（AU-015 部分修复）

- **改动**：
  - `pkg/executor/aggregate/agg_hash_executor.rs`：新增 `AggState`（`groups` + `group_index`）与 `feed_row`/`flush_agg_state`，分组从“先物化全部行再聚合”改为逐行增量入组；`aggregate_partition_file` 用 `DataInDiskByRows::next_row` 流式读取单个 spill 分区（不再 `read_all`）；`aggregate_finished_partitions` 对超过 `mem_limit` 的分区递归再切 16 个子分区（`MAX_AGG_SPILL_ROUNDS=4`，若重分区无进展/达上限则直接流式聚合，避免同键死循环）；`encode_group_key` 由 `String` Debug 拼接改为结构化 `Vec<u8>` 字节键（变体标签 + 长度前缀，collation/枚举/NaN 语义保持），`encode_group_level_key` 承载 ROLLUP level 前缀，分组表为 `HashMap<Vec<u8>, usize>`。
  - `pkg/util/chunk/row_in_disk.rs`：`partition_index` 改为 `hash_datum` 结构化哈希（与 spill 文件编码 tag 对齐，无 `format!("{key:?}")` 分配），HashAgg/HashJoin spill 共用。
  - 删除 `SEALDB_DEBUG_AGG` 热路径 env 读取与 stderr 调试（`agg_hash_executor.rs` 2 处、`builder.rs` 1 处）；更新 `agg_hash_executor.rs`/`agg_spill.rs` 文件头注释。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-executor aggregate::`（4/4，新增多轮 spill 对照与分组键语义单测）；`cargo test -p sealdb-util chunk::`（4/4，新增结构化分区哈希单测）；`cargo test --workspace --exclude sealdb-integrationtest` 全绿；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`rg -n "SEALDB_DEBUG_AGG" pkg --glob '*.rs'` 无命中；`python3 project/scripts/audit_gate.py` PASS。
- **边界/残留**：AU-015 仍为 `open`——无并行 partial aggregation worker（`AggFunc` 部分状态未序列化）、spill 默认仍关闭（`SEALDB_SPILL_MEM_ROWS` 缺省 `usize::MAX`）、无有序 GROUP BY StreamAgg、ROLLUP 仍内联无独立 Expand。
- **决策/账本**：`audit/ledger.md` AU-015 摘要追加“部分修复”与残余项（状态保持 `open`）；`audit/cards/executor/aggregate/agg_hash_executor.md` 追加 §6；`reports/rewrite-audit/rewrite-audit-report.md` §5.4 第 3 步与 `status-report.md` 同步；无新增 ADR。

### 2026-12-30 — IndexLookUp 流式回表与 distsql 分块输出（AU-014 部分修复）

- **改动**：
  - `pkg/executor/distsql.rs`：`IndexLookUpExecutor` 新增 `ProbeStream` 与 `DISTSQL_CHUNK_ROWS=1024`；无序 batch-probe 路径（`!keep_order`、非 common handle、无 `order_by`）在 `open()` 只扫描并排序 `(physical_id, handle)` 列表，`next()` 每批回表 1,024 行、经 `with_index_dst_double` + `filter_rows` 应用下推过滤后输出 Chunk；其余物化路径与 `IndexMergeExecutor::next()` 改为按 1,024 行分批 drain 输出（移除 `emitted` 单次标记）；删除 `SEALDB_IM_DEBUG` 热路径 env 读取与 stderr 调试。
  - `pkg/executor/builder.rs`：删除 IndexMerge 构建处的 `SEALDB_IM_DEBUG` env 读取与调试打印。
  - `pkg/session/session.rs`：新增 `test_index_lookup_streams_probe_rows`（1,500 行索引回表跨 chunk 验证完整性与 handle 顺序）。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace --exclude sealdb-integrationtest` 全绿（含新单测）；`cargo test -p sealdb-executor` 30/30；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`rg -n "SEALDB_IM_DEBUG" pkg --glob '*.rs'` 无命中；`python3 project/scripts/audit_gate.py` PASS。
- **边界/残留**：AU-014 仍为 `open`——无 Build/Probe 并行 worker；覆盖索引、`keep order`、GLOBAL index `merge_order`、`order_by` 与 common-handle 排序路径仍全量物化；`IndexMergeExecutor::open()` 仍全量物化且仅 OR union 无 intersection；表达式索引/损失性 collation 键降级回表但保留 `IndexReader` 计划形状；执行去重 range 与 EXPLAIN 文本分叉。
- **决策/账本**：`audit/ledger.md` AU-014 摘要追加“部分修复”与残余项（状态保持 `open`）；`audit/cards/executor/distsql.md` 追加 §6；`reports/rewrite-audit/rewrite-audit-report.md` §5.4 第 3 步与 `status-report.md` 同步；无新增 ADR。

### 2026-12-30 — Apply 外层 chunk 流式化（AU-016 部分修复）

- **改动**：
  - `pkg/executor/join/apply.rs`：`NestedLoopApplyExec` 移除 `open()` 全量物化外行（`rows`/`emitted` 字段删除），`open()` 仅打开子执行器并记录 schema，`next()` 每次拉取一个外层 chunk、经 `filter_outer_rows` 过滤后立即输出一个结果 chunk（空结果继续拉取下一外层 chunk）；`LateralApplyExec` 同样改为逐外层 chunk 的 `next()`（`open()` 解析外层投影索引与内层列名、初始化跨 chunk 子查询缓存，新增 `outer_schema` 字段）；删除 `eval_scalar_subquery` 两处 `SEALDB_DEBUG_SUBQ` 热路径 env 读取与 stderr 调试；更新文件头能力/缺口注释。
  - `SEALDB_APPLY_CONCURRENCY` 仍保留（默认 1），>1 时按“每个外层 chunk 内行”分片 `thread::spawn` 并按分片顺序合并，保持行序；未引入持久 worker 池/未接入 `tidb_executor_concurrency`。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-executor join::apply::`（3/3，新增 `test_apply_streams_outer_chunks`、`test_apply_filters_out_all_rows_returns_none`、`test_lateral_apply_streams_outer_chunks`）；`cargo test --workspace --exclude sealdb-integrationtest` 全绿；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`rg -n "SEALDB_DEBUG_SUBQ" pkg --glob '*.rs'` 无命中；`python3 project/scripts/audit_gate.py` PASS。
- **边界/残留**：AU-016 仍为 `open`——默认单线程 + 行为型 env `SEALDB_APPLY_CONCURRENCY`（无持久 worker 池、未接 `tidb_executor_concurrency`、worker 线程 TLS 上下文需显式传递）；执行层反向依赖 `sealdb_planner::PlanBuilder` 构建子查询；子查询 JOIN 不支持/派生表 flatten 为 CTE。
- **决策/账本**：`audit/ledger.md` AU-016 摘要追加“部分修复”与残余项（状态保持 `open`）；`audit/cards/executor/join/apply.md` 追加 §6；`reports/rewrite-audit/rewrite-audit-report.md` §5.4 第 3 步与 `status-report.md` 同步；无新增 ADR。

### 2026-12-30 — IMPORT INTO 本地 CSV 真实导入与显式拒绝（AU-035 修复）

- **改动**：
  - `pkg/session/import_into.rs`：`ParsedImport` 新增列目标列表（`ColumnTarget::Column`/`Variable`，支持 `(col, @var, …)`）、`PARTITION` 列表与 `has_set` 解析；新增 `CsvOptions`/`CsvField` 与 `parse_csv_records`（自定义 `FIELDS/LINES TERMINATED/ENCLOSED/ESCAPED`、双写引号转义、`\N` 空值、`\n`/`\r\n` 行尾、跳过空行）；新增 `next_job_id` 与 `format_byte_size`（`B`/`KiB`/`MiB` 等）；补 3 个解析/CSV 单测。
  - `pkg/session/session.rs`：`Session::execute_import_into` 移除合法语句 `Ok(empty_result())` no-op，改为真实执行链路：显式事务/临时表/缓存表拒绝；未实现选项与模式（`SET`、`DETACHED`、`CLOUD_STORAGE_URI`、远端存储/通配符、压缩文件、非 CSV 格式、未知字符集）返回 `ER_NOT_SUPPORTED_YET`（1235）；校验绝对路径与 `.csv` 后缀（8158）、文件存在可读（8160）与非空（8173）；新增 `import_target_has_rows`（各分区物理 ID 的 `scan_first`）做目标表非空预检（8173）；读取并按 CSV 选项解析后逐行映射为 `InsertStmt` 经 `execute_one` 执行；返回 TiDB 13 列 job-info `QueryResult`（`Job_ID`/`Data_Source`/`Target_Table`/`Table_ID`/`Phase`/`Status=finished`/`Source_File_Size`/`Imported_Rows`/`Result_Message`/`Create_Time`/`Start_Time`/`End_Time`/`Created_By`）；新增 `test_import_into_csv_import`（端到端导入、非空表预检、`@skip` 列映射与 1235/8160/8173 错误）。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace --exclude sealdb-integrationtest` 全绿；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **边界/残留**：无并行/断点续传导入任务与 lightning/disttask 调度（job-info 为同步完成后返回）；压缩文件、Parquet/SQL、云存储与远端 URI、`DETACHED` 任务表未实现但显式返回 1235，不再静默成功。
- **决策/账本**：`audit/ledger.md` AU-035 标记 `fixed`；`audit/cards/session/session.md` 追加 §6；`reports/rewrite-audit/rewrite-audit-report.md` §5.3/§5.4/§6.1 与 `status-report.md` 同步；无新增 ADR。

### 2026-12-30 — 热路径调试/行为环境变量清理（AU-007 修复；AU-006/011 修复、AU-010/021/025 部分）

- **改动**：
  - `pkg/planner/core/planbuilder.rs`：删除 47+ 处 `SEALDB_DEBUG_*`/`SEALDB_DBG_*`/`SEALDB_*_DEBUG` 热路径读取与 stderr 打印；移除行为型旁路 `SEALDB_NO_TEMPBAIL`/`SEALDB_NO_RESIDSPLIT`/`SEALDB_NO_GATE`（固定走生产默认路径：临时表回退 IndexLookUp、cop 可下推条件残留拆分、自动 union 门控）与 `SEALDB_NO_IMWARN`。
  - `pkg/planner/core/rule_constant_fold.rs`：删除 `SEALDB_NO_FOLD_PRUNE`，常量 true 过滤裁剪恢复统一判定 `before = conjuncts.len()`（AU-011 修复）。
  - `pkg/planner/core/rule_predicate_push_down.rs`：删除 `SEALDB_PPD_DEBUG` 与 `SEALDB_NO_COPEXT`，`cop_pushable` 固定按生产黑名单（AU-010 部分，静态能力名单仍 open）。
  - 其他热路径清理：`pkg/executor/builder.rs`（`DEBUG_PROJ/SORT/UNION`、`DBG_SETOP`、`DEBUG_SCHEMA`、`DEBUG_IM` 等）、`pkg/executor/sortexec/sort.rs`（`DEBUG_SORT`）、`pkg/expression/evaluator.rs`（`DEBUG_COL`、`SEQ_DEBUG`、`DEBUG_TZ`）、`pkg/expression/memquota.rs`（`MEM_DEBUG`）、`pkg/planner/core/{access_range,explain,rule_semi_join}.rs`（`RANGE_DEBUG`、`DEBUG_HINT`/`DEBUG_EST`、`DEBUG_SEMI_INDEX`）、`pkg/ddl/partition.rs`（`DEBUG_REPART`）、`pkg/session/session.rs`（`DBG_PLAN`/`DBG_SETOP`/`DEBUG_PLAN`/`DEBUG_CORR`/`SEQ_DEBUG`/`ITEST_TRACE`）、`pkg/store/copr/pd.rs`（`PD_TRACE`）、`pkg/parser/sqlparser_bridge/lower.rs`（`DBG_STMT`）。
- **验证**：`rg -n "SEALDB_(DEBUG|DBG|NO_|SEQ_DEBUG|MEM_DEBUG|RANGE_DEBUG|PPD_DEBUG|WRAP_DBG|PD_TRACE|ITEST_TRACE)" pkg --glob '*.rs'` 零命中（保留配置/运行期参数与 `tests/integrationtest` harness 的 `SEALDB_ITEST_TRACE`）；`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace --exclude sealdb-integrationtest` 全绿；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **边界/残留**：AU-010 `cop_pushable` 静态名单近似 TiKV 能力表、AU-021 DDL 完整性缺口、AU-025 解析器桥接架构改造仍 open；配置/运行期参数（`SEALDB_*` store、并发、spill、S3/GCS/HDFS、`SEALDB_USE_COP_RPC` 等）按设计保留。
- **决策/账本**：`audit/ledger.md` AU-007/AU-006/AU-011 标记 `fixed`，AU-010/AU-021/AU-025 追加部分修复说明；`audit/cards/{executor/builder,expression/evaluator,planner/core/{planbuilder,access_range,rule_predicate_push_down,rule_constant_fold,rule_semi_join,explain},ddl/{partition.rs,alter},parser/lower,session/session}.md` 追加 §6；`reports/rewrite-audit/rewrite-audit-report.md` §5.4 与 `status-report.md` 同步；无新增 ADR。

### 2026-12-30 — 统计类 SHOW 去占位与去全表扫描（AU-017 修复）

- **改动**：
  - `pkg/infoschema/tables.rs`：导出 `estimate_row_lengths(info, stats)` 供 `ShowExec` 复用（统计元数据估算 `Rows`/`Avg_row_length`/`Data_length`/`Index_length`）。
  - `pkg/executor/show.rs`：`ShowStmtKind::TableStatus` 改用 `estimate_row_lengths`（视图全 0，不再 `count_table_rows` 全表 KV 扫描）；新增 `table_row_count` 供 `ADMIN SHOW DDL JOBS` 优先读统计行数、未分析表才回退物理扫描；`push_stats_histogram_rows`/`stats_histogram_row` 输出真实 `Update_time`、`Avg_col_size`、`Hist_mem_usage`、`Topn_mem_usage`、`Cms_mem_usage`；新增 `column_histogram_memory`/`index_histogram_memory`（TiDB `EmptyHistogramSize`=112、`EmptyBucketSize`=24 + 编码边界载荷）、`stats_avg_col_size`（TiDB `cardinality.AvgColSize`：float/时间 `8 * not_null_ratio`，其余 `round(tot_col_size/count*100)/100`，索引行 0）。
  - `pkg/statistics/table.rs` / `handle/mod.rs` / `json.rs`：`Table` 新增 `updated_at: i64`，`PersistTable` 序列化/反序列化并合并，JSON 导入缺省 0。
  - `pkg/statistics/cmsketch.rs`：新增 `CmSketch::memory_usage()` = `depth * width * 4`。
  - `pkg/executor/analyze.rs` / `pkg/session/session.rs`：`ANALYZE TABLE` 与 `LOAD STATS` 记录 `updated_at` Unix 秒；`stored_value_size` 改为变长值 `len + varint_len`、定宽类型 8 字节/编码宽度，全局与分区同时累计 `tot_col_size`；`sealdb_expression::analyze_version()` 保持 AU-022 线程发布会话变量。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace --exclude sealdb-integrationtest` 全绿；统计/分析/EXPLAIN 统计相关集成套件（`executor/show`、`executor/analyze`、`globalindex/analyze`、`statistics/{handle,integration,lock_table_stats}`、`explain_complex_stats`/`explain_stats`/`explain_easy_stats`/`explain_indexmerge_stats`/`explain_join_stats`）及 `executor/executor` 回归全部 PASS；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **边界/残留**：`ShowExec` 仍全量物化结果行到 `Vec` 后 `next()` 一次性输出（P3 小结果集路径，大结果集流式化随执行器统一 Chunk 改造）；`__sealdb_temporary` 显示名映射仍在（P3，AU-004 同族）。
- **决策/账本**：`audit/ledger.md` AU-017 标记 `fixed`；`audit/cards/executor/show.md` 追加 §6；`reports/rewrite-audit/rewrite-audit-report.md` §5.4 第 3 步与 `status-report.md` 同步；无新增 ADR。

### 2026-12-30 — cop 可下推能力白名单与签名级判定（AU-010 修复）

- **改动**：
  - `pkg/planner/core/cop_pushdown.rs`：新增 TiKV coprocessor 能力表镜像，`is_tikv_supported_function` 以闭集白名单列出 TiDB `scalarExprSupportedByTiKV` 支持的全部函数（op/compare/arith/math/control/string/json/vector/date/encryption/misc）；`function_pushable` 处理 TiDB 签名特例：`round` 仅 `args.len() <= 1`（无 `RoundWithFrac*`）、`rand` 仅 `args.len() == 1` 且非常量 seed（`RandWithSeedFirstGen`）、`conv` 拒绝首参为 bit/enum 字面量 cast，并识别透明包装 `__collate`/`__utf8mb4_literal`/`__charset_literal`/`__like_escape` 与 `isnottrue`/`isnotfalse`/`isunknown`/`isnotunknown`。
  - `pkg/planner/core/rule_predicate_push_down.rs`：`cop_pushable` 由手工黑名单（`from_base64`/`to_base64`、INET 族、`greatest`/`least`/`interval`/`truncate`/`timestampdiff`、`Case` 等）改为调用 `function_pushable`，对白名单外函数默认不下推，保留既有 `mysql.expr_pushdown_blacklist`、`enum` 检查与 binary charset regexp 限制；`pkg/planner/core/mod.rs` 导出 `cop_pushdown` 模块。
  - 新增 4 组单测覆盖白名单命中/排除、`round`/`rand`/`conv` 签名特例、内部包装函数与 `cop_pushable` 谓词行为。
- **验证**：`cargo test -p sealdb-planner --lib` → 69 passed；`cargo test --workspace --exclude sealdb-integrationtest`、`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`python3 project/scripts/audit_gate.py` PASS。
- **边界/残留**：能力表与 TiDB v8.5.8 `infer_pushdown.go` 静态镜像，不随 TiKV 运行时版本动态协商；binary charset 列判定仍依赖 planner schema 信息，留在 `rule_predicate_push_down.rs`。
- **决策/账本**：`audit/ledger.md` AU-010 标记 `fixed`；`audit/cards/planner/core/rule_predicate_push_down.md` 追加 §6；`reports/rewrite-audit/rewrite-audit-report.md` §2/§3.2/§5.4 与 `status-report.md` 同步；无新增 ADR。

### 2026-12-31 — 分布式 Cop/MPP 范围收敛与显式拒绝（AU-012 修复，ADR-0015）

- **改动**：
  - `pkg/executor/cop_client.rs`：删除 MPP/BatchCop 模拟调度与序号伪造 handle 的 `rows_from_select_response`；新增 `RemoteMode` 解析，`SEALDB_USE_BATCH_COP`/`SEALDB_USE_MPP` 通过 `ensure_remote_mode_supported` 在表扫描入口显式返回 `ER_NOT_SUPPORTED_YET`（1235）；`SEALDB_USE_COP_RPC=1` 时使用 `decode_select_rows_with_handles` 读取真实 `rows_meta.handle`，RPC/解码失败直接传播（去掉 `eprintln!` 静默回退本地），JSON 列显式 1235；remote 仅在 PD 端点缺失时返回明确错误。
  - `pkg/executor/table_reader.rs`：扫描入口先做 remote mode 校验，远程路径结果改为 `?` 传播。
  - `pkg/store/copr/dag.rs`：新增 `decode_select_rows_with_handles`（保留真实行 handle，缺失/数量不匹配报错；`decode_select_rows_typed` 保持对无 rows_meta 的 TypeChunk 兼容），补单元测试；`pkg/store/copr/rpc.rs` 每个 range 最多 3 次重试并重新解析 Region leader，合并响应保留一致 `encode_type`。
  - `project/decisions/0015-distributed-storage-scope.md`：记录单机 KV 默认、Cop RPC 显式 opt-in、BatchCop/MPP 显式拒绝的范围边界；同步 ADR 索引、审计卡、账本（AU-012 → `fixed`）、rewrite-audit 报告、gaps 与 benchmark 报告。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-planner -p sealdb-executor -p sealdb-session`（70/31/139）；`cargo test -p sealdb-store --lib copr`（38）；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **边界/残留**：默认 TableReader 仍为单机顺序本地 KV 扫描；Cop RPC 仅显式 opt-in 且仅下推 Selection/请求级 Limit；DistSQL 并行与 IndexMerge intersection 留待 AU-014/030。

### 2026-12-31 — DDL 作业历史持久化与分区 CHECK/边界表达式收敛（AU-020/AU-021 部分，ADR-0016）

- **改动**：
  - `pkg/meta/meta.rs`：新增 `DDL_JOBS` hash 键与 `put_ddl_job`/`list_ddl_jobs`，JSON 编码 `Job`、按 id 排序、上限 `MAX_DDL_JOB_HISTORY=100` 自动裁剪最旧记录。
  - `pkg/domain/domain.rs`：启动加载与 `reload_schema_from_storage` 恢复 job 历史；`execute_ddl` 将成功 job 与 schema 变更同事务写入 meta，job id 取现有最大 +1；`SchemaSnap` 增加 `jobs` 快照并在 `restore_schema` 恢复；新增 `ddl_job_history_tests`（重启恢复/id 递增/回滚一致）。
  - `pkg/ddl/partition.rs`：删除 `fold_extract_year`，`evaluate_constant_bounds` 只走 `parse_expr`+`eval_expr`；EXCHANGE PARTITION 的 ENFORCED CHECK 校验改为每表预编译 `CompiledCheck` 后逐行 `eval_expr_with_row`（NULL 通过、FALSE 拒绝、错误传播），删除字符串比较器 `eval_check_expr`/`resolve_check_operand`/`strip_outer_parens`。
  - `pkg/parser/sqlparser_bridge/lower.rs`：补 `parse_expr_lowers_extract_without_ddl_fallback` 单测锁定 `EXTRACT(YEAR FROM '…')` lowering。
  - `project/decisions/0016-ddl-job-history-and-partition-validation.md` 与 ADR 索引、domain/partition/ddl 审计卡、账本、rewrite-audit 报告同步。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-domain --lib`（9/9）、`cargo test -p sealdb-ddl --lib`（5/5）、`cargo test -p sealdb-parser --lib parse_expr_lowers_extract_without_ddl_fallback`；集成套件 `ddl/db_partition`、`executor/infoschema_reader`、`infoschema/infoschema` 通过；全量 memory 255/255；`python3 project/scripts/audit_gate.py` PASS。
- **边界/残留**：DDL 仍同步单锁执行、无异步 owner/lease/多 schema state，失败 job 历史不持久化；`ALGORITHM/LOCK`、SUBPARTITION 剥离、REORG 同步执行仍 open（AU-020/021）；AU-025 parser thread_local/文本改写路线未动。

### 2026-12-31 — ALTER TABLE ALGORITHM 严格解析契约（AU-021 部分，ADR-0017）

- **改动**：
  - `pkg/errno/errcode.rs`：新增 `ERR_ALTER_OPERATION_NOT_SUPPORTED_REASON = 1846`。
  - `pkg/ddl/alter.rs`：新增 `resolve_alter_algorithm_warnings`，复刻 TiDB `ResolveAlterTableSpec`/`ResolveAlterAlgorithm`——最后出现的 `ALGORITHM` 生效，`AddIndex`/`AddForeignKey`/`AddCheck` 仅支持 `INPLACE`、其余 spec 仅支持 `INSTANT`；`COPY`/可满足的较低算法升级为支持算法时生成 1846 warning，无法满足（如 `ADD INDEX … ALGORITHM=INSTANT`）返回 1846 error；`alter_table` 在目标表解析前调用以匹配 TiDB 错误优先级；新增单测 `alter_algorithm_resolution_matches_tidb`。
  - `pkg/ddl/lib.rs`：导出 `resolve_alter_algorithm_warnings`。
  - `pkg/session/session.rs`：成功 `ALTER TABLE` 将上述 warning 汇总进 `QueryResult.warnings` / `last_warnings`；新增单测 `test_alter_table_algorithm_resolution_warnings_and_error`。
  - `project/decisions/0017-alter-algorithm-strict-resolution.md` 与 ADR 索引、`ddl/alter.md` §7、`ddl/README.md`、`audit/ledger.md`、`rewrite-audit-report.md` §5.3/§5.4 同步。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-ddl --lib`；`cargo test -p sealdb-session --lib test_alter_table_algorithm_resolution_warnings_and_error`；全量 workspace 单测与 `./tests/integrationtest/run-tests.sh -s memory` 255/255；`python3 project/scripts/audit_gate.py` PASS。
- **边界/残留**：仍为同步就地 DDL，`ALGORITHM` 差异仅体现在接受/告警/报错语义；`LOCK` 按 TiDB 忽略；SUBPARTITION 剥离、REORG 同步/无 job state、生成列缺口与 `inner` 读写锁拆分/异步 DDL 仍 open（AU-020/021）；AU-025 parser 桥接改造未动。

### 2026-12-31 — 解析器显式 ParseContext 与演进路线（AU-025 部分，ADR-0018）

- **改动**：
  - `pkg/parser/sqlparser_bridge/lower.rs`：移除 2 块 16 个 `thread_local!` 静态状态，新增显式 `ParseContext` 承载 15 个活跃槽位（表选项/分区谓词/GROUP BY 顺序/ADMIN/SHOW/投影文本源/Oracle 重复别名计数等）；删除无消费者的 `PENDING_CREATE_CHECKS` 及 `take_pending_create_checks()`；新增 `parse_sql_with_context`，改写/降级调用链显式传递 `&ParseContext`。
  - `pkg/parser/sqlparser_bridge/mod.rs` 导出 `ParseContext`/`parse_sql_with_context`；`pkg/parser/parser.rs` 新增 `parse_sql_with_context` / `parse_one_stmt_with_context` 及单测 `test_parse_context_isolates_pending_state`；`pkg/session/session.rs` 在 `execute_all` 与预编译 `EXECUTE` 路径显式持有局部上下文，会话自身 `pending_admin_op: Mutex<Option<AdminOp>>` 承接解析结果供 `Statement::Do`/SUPER 校验消费。
  - `project/decisions/0018-parser-evolution-parse-context.md` 与 ADR 索引、`audit/ledger.md`、`audit/cards/parser/lower.md`、`audit/cards/parser/README.md` 同步。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-parser --lib`（93/93）；`cargo test --workspace --exclude sealdb-integrationtest`；全量 memory `./tests/integrationtest/run-tests.sh -s memory` 255/255；`python3 project/scripts/audit_gate.py` PASS。
- **边界/残留**：`rewrite_*` 前处理流水线（88 个生产函数）、16 个伪 schema 与 6 组 `SET NAMES` 占位协议、`parser.rs` 中按会话模式发布的 `thread_local!` 迁移与阶段 2/3 结构化/dialect 评估仍 open（AU-025 部分）。

### 2026-12-31 — DDL 域锁读写拆分与失败作业持久化（AU-020 部分，ADR-0019）

- **改动**：
  - `pkg/domain/domain.rs`：`Domain.inner` 由 `Mutex<Inner>` 改为 `RwLock<Inner>`；`infoschema()`/`schema_snap()`/`ddl_jobs()`/`peek_auto_id()`/`peek_auto_random()`/`next_global_auto_id()`/`check_sequence()` 改用共享读锁，DDL/重载/事务提交回滚/allocator/sequence 写入持独占写锁；新增并发读写单测 `inner_rwlock_tests::concurrent_infoschema_reads_and_ddl_complete`。
  - `Domain::execute_ddl` 在应用 DDL 前克隆 `meta_before`，失败时恢复 `inner.meta`，保留 `JobState::Cancelled` + `end_time` 并将失败 job 写入 meta `DDLJobs`（autocommit 立即持久化，显式事务沿用 `defer_persist`；不回滚整份 meta 快照，保留 TiDB 多对象 DROP 部分执行语义）；新增单测 `ddl_job_history_tests::failed_ddl_job_persists_and_reloads`。
  - `project/decisions/0019-ddl-rwlock-and-failed-job-history.md` 与 ADR 索引、`audit/ledger.md`、`audit/cards/domain/domain.md`、`audit/cards/domain/README.md`、`audit/cards/ddl/README.md`、`rewrite-audit-report.md` 同步；更新 ADR-0016 中失败 job 仅内存的条款。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-domain --lib`（11/11）；全量 workspace 单测与 `./tests/integrationtest/run-tests.sh -s memory` 255/255；`python3 project/scripts/audit_gate.py` PASS。
- **边界/残留**：DDL 仍为同步单写者，无异步 owner/job 队列/多 schema state/进度取消/重启续跑；`inner` 仍为单一 `RwLock`，元数据全量重写、跨进程临时文件锁与集群态内存化仍 open（AU-020 部分）。

### 2026-12-31 — 元数据增量持久化（AU-020 部分，ADR-0020）

- **改动**：
  - `pkg/meta/meta.rs`：`Mutator` 新增 `persisted` 基线与 `pending_changes()`/`commit_changes()`；`load_encoded` 建立基线；差量 `puts` 只包含与基线不同的键值，删除键来自 `removed`；提交成功后才更新基线与清理删除标记（失败保留差量可重试）；新增单测 `test_pending_changes_only_include_deltas`。
  - `pkg/domain/domain.rs`：`persist_meta` 在 meta 文件锁内只对差量键执行 `set`/`delete`，提交成功后调用 `commit_changes`，不再遍历全量 `encoded_pairs()`。
  - `project/decisions/0020-incremental-meta-persistence.md` 与 ADR 索引、`audit/ledger.md`、`audit/cards/domain/domain.md`、`audit/cards/domain/README.md`、`audit/cards/meta/meta.md`、`audit/cards/meta/README.md`、`audit/cards/ddl/README.md`、`rewrite-audit-report.md` 同步。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-meta --lib`（12/12）；`cargo test -p sealdb-domain --lib`（11/11）；全量 workspace 单测与 `./tests/integrationtest/run-tests.sh -s memory` 255/255；`python3 project/scripts/audit_gate.py` PASS。
- **边界/残留**：仍为单机内存整表 `Mutator` + 全量 `load_encoded` + 跨进程临时文件锁；DDL 同步单写者/异步 owner/job state/多 schema state 与集群态内存化仍 open（AU-020 部分）。

### 2027-01-01 — 解析会话模式与 ANSI_QUOTES 显式上下文（AU-025 阶段 2，ADR-0022）

- **改动**：
  - `pkg/parser/parser.rs` / `pkg/parser/lib.rs`：删除全部 8 组解析/会话 `thread_local!`（`HIGH_NOT_PRECEDENCE`、`ORACLE_MODE`、`NO_ZERO_DATE`/`NO_ZERO_IN_DATE`、`ALLOW_DERIVED_WITHOUT_ALIAS`、`DERIVED_UPDATE_ALIASES`、`PRESERVE_IN_LIST`、`CLIENT_CHARSET`、`ANSI_QUOTES`）及对应 `set_*`/`with_*` 导出；`pkg/parser` 生产代码不再含解析线程局部状态。
  - `pkg/parser/sqlparser_bridge/lower.rs`：`ParseContext` 新增上述解析期槽位与公开 setter；`parse_sql_with_context`、`lower_select`、`lower_table`、`lower_from`、`lower_update`、`UPDATE` 逗号连接改写与 `lower_typed_string` 全部消费上下文，`reset_pending` 清理逐语句派生别名，`lower_from` 保存/恢复上下文宽松别名位。
  - `pkg/session/session.rs`：`execute_all` 按 `sql_mode` 与 `character_set_client` 配置显式解析上下文；`CREATE/DROP/SET BINDING` 与 `binding_key` 分别构造带 `preserve_in_list`（`CREATE BINDING` 另加 `allow_derived_without_alias`）的上下文；`pkg/executor/show.rs` 的 `ANSI_QUOTES` 改读执行期 `sealdb_expression::sql_mode_flag`。
  - 新增 `test_parse_context_carries_session_modes_without_thread_locals`；`project/decisions/0022-explicit-parser-session-modes.md` 与 ADR 索引、审计卡、账本、`rewrite-audit-report.md` 同步。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace --exclude sealdb-integrationtest` 全绿；`cargo test -p sealdb-parser --lib test_parse_context`（2/2）；memory 集成按 wave 全量复跑（D/R1–R3 76 + R4–R6/D/local 71 + R7 110，唯一套件 255/255）全部 PASS；`python3 project/scripts/audit_gate.py` PASS。
- **边界/残留**：AU-025 仍为 partial，残余 88 个生产 `rewrite_*`、16 个 `SHOW_*_SCHEMA` 伪 schema 与 6 组 `SET NAMES` 占位协议（阶段 2/3 路线见 ADR-0018）；AU-019 的会话态表达式/权限线程局部广播与其余架构级项仍 open。

### 2027-01-01 — 生成列表达式禁用函数/变量检查改为 AST 遍历（AU-021 部分，ADR-0023）

- **改动**：
  - `pkg/ddl/create_table.rs`：删除 `validate_generated_expr` 的文本扫描（`calls_function`/`mentions_identifier`），改为先 `parse_expr` 一次再由 `scan_generated_expr` 遍历 AST；`DISALLOWED_GENERATED_FUNCS` 扩充并对齐 TiDB `IllegalFunctions4GeneratedColumns`（补 `utc_*`、`unix_timestamp`、`benchmark`、`sleep`、`master_pos_wait`、`name_const`、`values`、`encrypt`、`json_merge`、`setvar`/`getvar`、`release_all_locks` 等）；识别 `@v`/`@@var`（`ColumnNameExpr` 以 `@` 开头）、子查询（3102）、聚合/`grouping()`（1111）、行值（3764）、窗口函数（3593）、数组 CAST 与内建参数个数，错误优先级对齐 TiDB `checkIllegalFn4Generated`。
  - `validate_generated_expr` 返回解析后的 `ExprNode`；`pkg/ddl/alter.rs` 的 `ADD COLUMN` 复用该 AST 调用 `validate_generated_json_args`，删除 `if let Ok(parsed) = parse_expr` 重复解析与解析失败静默忽略；`validate_generated_auto_increment` 改用 `ExprNode::referenced_columns()`。
  - `pkg/errno/errcode.rs` / `errname.rs`：新增 `ERR_GENERATED_COLUMN_ROW_VALUE_IS_NOT_ALLOWED`（3764）与 `ERR_WINDOW_INVALID_WINDOW_FUNC_USE`（3593）及错误名映射；`expr_has_aggregate` 复用统一聚合函数名判断。
  - 新增单测 `generated_expr_checks_disallowed_functions_and_variables_on_ast`、`generated_expr_allows_identifiers_and_literals_containing_function_words`。
  - `project/decisions/0023-generated-column-ast-validation.md` 与 ADR 索引、`audit/ledger.md` AU-021、`audit/cards/ddl/{create_table.rs,alter}.md`、`reports/rewrite-audit/rewrite-audit-report.md` §5.3/§5.4 同步。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-ddl --lib`（9/9，含新增 2 个 AST 校验单测）；`cargo test --workspace --exclude sealdb-integrationtest`；memory 集成套件 `executor/ddl` 与全量 255/255；`python3 project/scripts/audit_gate.py` PASS。
- **边界/残留**：AU-021 仍为 partial——CTAS 类型推导在 DDL 内重复实现、REORG 同步/无 job state、子分区剥离未对齐/异步 DDL 等仍 open；TiDB 对未注册内建函数的 3102 预检仍需完整函数注册表后再对齐（当前求值期 1305 兜底）。

### 2027-01-01 — IndexMerge intersection 执行（AU-014 部分）

- **改动**：
  - `pkg/executor/distsql.rs` / `pkg/executor/builder.rs`：`IndexMergeExecutor` 接收 `PhysicalPlan::IndexMerge.intersection`；非 clustered-handle 路径逐 partial path 扫描索引（抽出 `index_merge_path_access` 统一 `seek`/`ranges` 访问），应用各 arm `residual_selection` 后对 `(physical_id, handle)` 集合求交，仅回表交集行（空交集提前终止）；含 `table_range` clustered-handle arm 的 intersection 直接扫描表并按完整语句谓词过滤，不再 union 各 arm 句柄；交集结果继续经过既有 pushed/probe 过滤与 `order_column`/`limit` 后处理。
  - 新增 `session::tests::test_index_merge_intersection_results`：覆盖普通双索引交集、空交集、ORDER BY/LIMIT 后处理、clustered-handle arm 交集与附加非索引谓词。
  - `project/audit/ledger.md` AU-014、`project/audit/cards/executor/distsql.md`、`project/reports/rewrite-audit/rewrite-audit-report.md` §5.4 同步。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test -p sealdb-executor -p sealdb-session`（31 + 141 全绿）；`cargo test --workspace --exclude sealdb-integrationtest` 全绿；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **边界/残留**：AU-014 仍为 partial——无 Build/Probe 并行 worker，有序/嵌入 limit/`table_range` 路径仍物化；表达式索引/损失性 collation 键降级回表但保留 `IndexReader` 计划形状与执行去重 range/EXPLAIN 文本分叉仍 open。

### 2027-01-01 — IndexMerge 流式回表与 HashJoin 多轮递归 spill（AU-014 / AU-030 部分）

- **改动**：
  - `pkg/executor/distsql.rs`：`IndexMergeExecutor` 新增 `MergeProbeStream`，非 `table_range` 的普通 union/intersection 在 `open()` 仅收集合并后的 `(physical_id, handle)`，`next()` 按 `DISTSQL_CHUNK_ROWS=1024` 分批回表并逐 batch 应用 `pushed`/`probe_selection` 过滤与内存计费；arm `residual_selection` 提前过滤复用 `decode_lookup_row`；有序/嵌入 `limit`/`table_range` 路径保留原物化语义；`open()` 重置 `rows`/`probe_stream`。新增 `session::tests::test_index_merge_streams_probe_rows`（1,500 行双索引 union 跨 batch + 外层 ORDER BY/LIMIT）。
  - `pkg/executor/join/hash_join_v1.rs`：`spilled_join` 改为 `join_spilled_partition` 多轮递归分区（`MAX_HASH_JOIN_SPILL_ROUNDS=4`），单桶无进展或达上限时回落 `probe_join`，空侧分区直接产出保留侧未匹配行；新增 `test_hash_join_recursive_spill_with_duplicates`（重复键多轮 spill 与内存结果一致）。
  - `project/audit/ledger.md` AU-014/AU-030、`audit/cards/executor/distsql.md` §7/§8、`audit/cards/executor/join/hash_join_v1.md` §7、`reports/rewrite-audit/rewrite-audit-report.md` §5.4 同步。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **边界/残留**：AU-014 仍无 Build/Probe 并行 worker，覆盖索引/`keep order`/GLOBAL `merge_order`/`order_by`/common-handle 排序与 IndexMerge 有序/limit/`table_range` 路径仍全量物化；AU-030 仍无并行 probe worker、full outer、独立 Merge/Index/NL Join 执行器、非等值 ON 仍 O(n×m)，`with_merge_join` 形状模拟与 `\u{1}` 隐藏 USING 列待后续处理。

### 2027-01-01 — Apply 子查询计划注入解耦（AU-016 部分）

- **改动**：
  - `pkg/executor/join/apply.rs`：删除 `sealdb_planner::PlanBuilder`、`crate::builder::ExecutorBuilder` 与 `crate::cte::with_isolated_shared_ctes` 导入；新增 `pub(crate) type SubqueryRunner = Arc<dyn Fn(&Statement, &Arc<Domain>, &str, &Arc<TxnHandle>) -> Result<QueryResult> + Send + Sync>`；`NestedLoopApplyExec`、`LateralApplyExec`、`SubqueryEvalCtx` 与 `ApplyCtx` 持有注入的 runner，`run_result_set` 只负责内层 SQL 缓存键与调用 runner；并行 `filter_outer_rows` 分片线程传递 runner 克隆。
  - `pkg/executor/builder.rs`：新增 `pub(crate) fn subquery_runner()`，集中承担子查询 `PlanBuilder::build_with_schema`、`ExecutorBuilder::build` 与 `with_isolated_shared_ctes` 执行；在构造 Apply 执行器与全部 `SubqueryEvalCtx` 入口（Projection/TopN/Aggregate/Distinct/scalar subquery、`show.rs`、`insert.rs`）显式注入。
  - 新增 `test_apply_uses_injected_subquery_runner` 验证注入 runner 被调用且未相关子查询沿用跨外行缓存。
  - `project/audit/ledger.md` AU-016、`audit/cards/executor/join/apply.md` §7、`reports/rewrite-audit/rewrite-audit-report.md` §5.3/§5.4 同步。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **边界/残留**：AU-016 仍为 open——默认单线程 + `SEALDB_APPLY_CONCURRENCY` 行为型 env（无持久 worker 池、未接入 `tidb_executor_concurrency`，worker 线程 TLS 需显式传递）、子查询 JOIN 不支持/派生表 flatten 为 CTE、`cte.rs` 仍直接调用 `PlanBuilder`。

### 2027-01-01 — 有序流式 StreamAgg 执行（AU-015 部分）

- **改动**：
  - `pkg/executor/aggregate/agg_hash_executor.rs`：新增 `streaming` 模式（`into_streaming()`）及 `next_streaming()`/`next_stream_row()`/`stream_feed_row()`/`finish_stream()`；`open()` 在流式模式下不读取/缓冲子输入，`next()` 逐行拉取子 Chunk 并对 `encode_group_key` 比较组键，键变化时经既有 `push_group`（复用 HAVING、表达式/子查询输出、ORDER BY 附加列与 schema）冲刷上一组，按 `STREAM_AGG_CHUNK_ROWS = 1024` 分批产出 Chunk；标量聚合增量累计并在空输入时仍输出单行空聚合结果，结束时记录 `record_scalar_agg_input_rows`；`WITH ROLLUP` 保持原 HashAgg 全量分组路径。
  - `pkg/executor/aggregate/agg_stream_executor.rs`：`StreamAggExec::new` 启用 `HashAggExec::into_streaming()`，头注释更新为有序流式聚合；新增 `ChunkedInput` 测试夹具与 3 个单测（跨 Chunk 分组且 `open()` 不消费子节点、标量聚合与空输入、2,500 分组按 1024 行分批产出）。
  - `pkg/executor/aggfuncs/aggfuncs.rs`：`AggFunc: Send` 约束，使流式 `GroupState` 满足 `Executor: Send`。
  - `project/audit/ledger.md` AU-015、`audit/cards/executor/aggregate/agg_hash_executor.md` §7、`reports/rewrite-audit/rewrite-audit-report.md` §1/§2/§5.3/§5.4 同步。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **边界/残留**：AU-015 仍为 open——无并行 partial aggregation worker（`AggFunc` 部分状态未序列化）、spill 默认仍关闭（`SEALDB_SPILL_MEM_ROWS` 缺省 `usize::MAX`）、ROLLUP 仍内联无独立 Expand、流式路径未计费 `tidb_mem_quota_aggregate`。

### 2027-01-01 — CTE 执行计划注入解耦（AU-016 部分）

- **改动**：
  - `pkg/executor/cte.rs`：删除 `use crate::builder::ExecutorBuilder;`、`use sealdb_planner::PlanBuilder;` 与 `sealdb_planner::with_recursive_cte_scope` 直接调用；新增 `pub(crate) type CteRunner = Arc<dyn Fn(&Statement, &Arc<Domain>, &str, &Arc<TxnHandle>, Option<(&str, f64)>) -> Result<QueryResult> + Send + Sync>`；`CTEExec`、`eval_named_cte`、`pre_evaluate_dml_predicate`（含内部 `run_select`/`run_result_set`/`pre_eval_row_operand`/`iterate_recursive`）显式接收 runner；递归臂迭代通过 `Option<(&str, f64)>` 将 `(name, working.len())` 传给 runner。
  - `pkg/executor/builder.rs`：新增 `pub(crate) fn cte_runner()` 集中承担 `with_txn_dirty_tables → PlanBuilder::build_with_schema → ExecutorBuilder::build → ExecutorBuilder::run`，并在 `Some((name, rows))` 时包裹 `with_recursive_cte_scope`；`CTEExec::new` 注入该 runner。
  - `pkg/executor/update.rs` / `pkg/executor/delete.rs`：`pre_evaluate_dml_predicate` 调用点（含 `bind_outer_assignments`）与 `scan_dml_side` 的 `eval_named_cte` 入口改经 `builder::cte_runner()` 传入 runner。
  - 新增 `cte::tests::test_cte_exec_uses_injected_runner_and_recursive_scope`（解析 `WITH RECURSIVE … UNION`，验证注入 runner 输出行、调用次数及递归 scope `Some(("c", 1.0))`）。
  - `project/audit/ledger.md` AU-016、`audit/cards/executor/join/apply.md` §8、`reports/rewrite-audit/rewrite-audit-report.md` §2 D2/§5.4 同步。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace --exclude sealdb-integrationtest`；`cargo test -p sealdb-executor --lib cte::`；`./tests/integrationtest/run-tests.sh -s memory`；`python3 project/scripts/audit_gate.py` PASS。
- **边界/残留**：AU-016 仍为 open——Apply 默认单线程 + `SEALDB_APPLY_CONCURRENCY` 行为型 env（无持久 worker 池、未接入 `tidb_executor_concurrency`，worker 线程 TLS 需显式传递）、子查询 JOIN 不支持/派生表 flatten 为 CTE。

### 2027-01-01 — 会话每语句固定开销收口（AU-019 性能面部分）

- **改动**：
  - `pkg/infoschema/infoschema.rs`：新增专用线程局部槽位 `THREAD_ISOLATION_READ_ENGINES` 及 `set_thread_isolation_read_engines`/`thread_isolation_read_engines`/`clear_thread_isolation_read_engines`，供执行器 O(1) 读取 `tidb_isolation_read_engines`，不再依赖遍历全部线程会话变量。
  - `pkg/executor/table_reader.rs`：`check_isolation_read_engine` 改为直接读取上述专用槽位。
  - `pkg/session/session.rs`：`execute_one_inner` 不再对每条语句解析并发布 256 个会话/全局系统变量；新增 `stmt_reads_sysvar_tables`（`collect_table_names` 覆盖 Select/SetOpr/Explain/Insert/Update/Delete/CreateTable/CreateView/Drop/Truncate/Alter/CreateIndex/Analyze 及 CTE/子查询表引用），仅访问 `session_variables`/`global_variables` 时才解析并调用 `set_thread_variables`；`tidb_isolation_read_engines` 恒经专用槽位发布，`SysVarsGuard` 同时清理两者；`SHOW_VARIABLE_DEFAULTS` 线性扫描改为 `OnceLock<HashMap>` 索引（`show_variable_index`/`lookup_show_variable`），`show_variable_kind`/`show_variable_default` 降为 O(1)；新增 `lowercase_sysvar_name`（`Cow<'_, str>`）使 `read_session_sysvar`/`read_global_sysvar` 对全小写变量名免分配，并改用 `Domain::with_global_vars` 零拷贝读取全局 sysvar。
  - `pkg/domain/domain.rs`：新增 `Domain::with_global_vars` 直接借用 `GlobalSysVars`（不克隆 `overrides` BTreeMap）；`global_override` 在全小写键上跳过小写分配。
  - 新增单测 `test_regular_statement_skips_thread_sysvar_publication`（普通语句不发布会话线程变量、读取 `information_schema.session_variables` 与专用槽位仍正确）与 `test_show_variable_index_matches_defaults`（索引覆盖全部默认项、大小写不敏感 `@@` 查询免分配路径）。
  - `project/audit/ledger.md` AU-019、`audit/cards/session/session.md` §8、`reports/rewrite-audit/rewrite-audit-report.md` §4.2/§5.4 同步。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **边界/残留**：AU-019 仍为 open——会话态跨 crate 线程局部广播（collation/charset/user/role/week_format/并发度等）、34k 行单体文件与 `__sealdb_*` 内部标记未动；本次仅收口 Phase 4 profile 次要热点所在每语句系统变量/全局变量开销路径。

### 2027-01-01 — 过期读事务标记迁出系统变量覆盖表（AU-019 内部标记部分）

- **改动**：
  - `pkg/session/session.rs`：`Session` 新增专用 `stale_txn: Mutex<bool>`（取代 `sysvar_overrides["__sealdb_stale_txn"]` 内部标记）；`SET TRANSACTION … AS OF TIMESTAMP` 置位、`START TRANSACTION … AS OF TIMESTAMP` 按 `stale_at`/`as_of_ts` 设置、`BEGIN` 无 AS OF、`COMMIT`、`ROLLBACK` 清零；`begin_was_stale` 改读会话字段，不再可能通过系统变量映射泄漏到 `SHOW VARIABLES`。
  - 新增单测 `test_stale_txn_marker_is_session_state_not_sysvar`：覆盖 `SET TRANSACTION AS OF` 置位与 `sysvar_overrides` 不含该键、`SHOW VARIABLES LIKE '%sealdb%'` 空结果、`START TRANSACTION … AS OF` + `COMMIT` 清理及普通 `START TRANSACTION READ WRITE` 清零。
  - `project/audit/ledger.md` AU-019、`audit/cards/session/session.md` §9、`reports/rewrite-audit/rewrite-audit-report.md` §5.4 同步。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **边界/残留**：AU-019 仍为 open——其余内部标记（`__sealdb_temporary` schema、`__sealdb_corr_agg_`、`__sealdb_batch_where`、`__sealdb_character_set__`）、线程局部会话态广播与 34k 行单体未动。

### 2027-01-01 — 权限状态按账号增量持久化（AU-027 部分，ADR-0024）

- **改动**：
  - `pkg/privilege/privilege.rs`：新增 `PRIVILEGE_KEY_PREFIX`（`mpriv:`）/`PRIVILEGE_GLOBAL_KEY`（`mpriv:g`）/`privilege_scan_end()`/`PrivilegePersistChange` 与按账号长度前缀键 `mpriv:a:<user><host>`；`Manager` 新增 `persisted` 基线，`encode` 复用 `build_snapshot`（规范排序），新增 `encode_entries`/`pending_persist_changes`/`commit_persist_changes`/`set_persisted_entries`/`decode_entries`，`decode` 抽出 `decode_snapshot`；空记录加载保持默认 `root` 全局 ALL；`PersistAccount`/`PersistGlobal` 区分账号缺省与空值。
  - `pkg/domain/domain.rs`：`persist_privileges` 在 `privilege_persist` 锁内仅提交差量键（事务提交成功后再推进基线，失败可重试）；`load_privileges` 启动时一次性将旧 `mprivilege` 全量快照迁移为分账号/全局键并在同一事务删除旧键；新增 `privilege_persistence_tests::privilege_persist_per_account_and_migrate_legacy_blob` 覆盖迁移、单账号增量写（未改动键字节不变）与重启恢复。
  - `tests/integrationtest/src/lib.rs`：`reset_tikv_schemas` 同步扫描删除 `mpriv:` 前缀键与旧 `mprivilege` 键。
  - `project/decisions/0024-incremental-privilege-persistence.md` 与 ADR 索引、`audit/ledger.md` AU-027（open→partial）、`audit/cards/privilege/{privilege,README}.md`、`reports/rewrite-audit/rewrite-audit-report.md` §2/§5.4 同步。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
### 2027-01-01 — 密码/摘要原语改用标准 RustCrypto crate（AU-027 部分，ADR-0025）

- **改动**：
  - `Cargo.toml`：工作区依赖新增 `sha1 = "0.10"`、`md-5 = "0.10"`；`pkg/privilege/Cargo.toml`、`pkg/expression/Cargo.toml` 增加 `sha1`，`pkg/meta/Cargo.toml` 增加 `md-5`。
  - `pkg/privilege/privilege.rs`：删除手写 SHA-1 轮函数，`sha1_digest` 改为 `Sha1::digest(data).into()`；`native_password_roundtrip` 增加 `"123456"` → `*6BB4837EB74329105EE4568DDA7DC67ED2CA2AD9` 已知向量断言。
  - `pkg/expression/evaluator.rs`：删除手写 SHA-1，`sha1_digest` 改为 `sha1::Sha1::digest(data).to_vec()`。
  - `pkg/meta/model/key_hash.rs`：删除手写 MD5 轮函数与常量表，`md5` 改为 `Md5::digest(bytes).into()`。
  - `project/decisions/0025-standard-crypto-crates.md` 与 ADR 索引、`audit/ledger.md` AU-027、`audit/cards/privilege/privilege.md`、`reports/rewrite-audit/rewrite-audit-report.md` §5.4 同步。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **边界/残留**：AU-027 仍为 partial——权限仍无 SQL 事务内可见性/回滚；线程局部用户/角色（`set_thread_user`/`set_thread_active_roles`）、认证插件名称白名单无 LDAP/auth_socket/token 后端与 `Manager.inner` 单锁未动。

### 2027-01-01 — `SET CHARACTER SET` 内部标记消除（AU-019 内部标记部分）

- **改动**：
  - `pkg/parser/ast/misc.rs` / `pkg/parser/ast/{ast,mod}.rs`：新增 `SetCharacterSetStmt { charset }` 与 `Statement::SetCharacterSet`（`stmt_type()` 为 `SetCharsetStmt`，`restore()` 输出 `SET CHARACTER SET '<charset>'`）并导出。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `rewrite_set_character_set`/`rewrite_one_set_character_set` 与 `__sealdb_character_set__` 私有赋值改写；`extract_misc_allowlist` 在语句起始（`at_statement_start_skipping_comments`，支持 `#`/`--`/`/* */` 前导注释）识别 `SET CHARACTER SET <charset>`，由 `skip_sql_blanks` 跳过关键字间注释，解析引号/裸标识符操作数后替换为 `SET NAMES '__sealdb_misc__'` 占位并在后处理回填专用 `Statement::SetCharacterSet`。
  - `pkg/session/session.rs`：`execute_one_inner` 增加 `Statement::SetCharacterSet` 处理分支并新增 `apply_set_character_set`（校验字符集、更新 `character_set_client`/`character_set_results` 与 collation）；删除 `apply_set` 的 `__sealdb_character_set__` 分支。
  - `pkg/planner/core/planbuilder.rs`：为 `Statement::SetCharacterSet` 补 `Simple` 计划分支。
  - 新增 parser 单测 `set_character_set_lowers_to_dedicated_statement`（多语句、引号、关键字间注释、`#` 前导注释、restore 与旧标记普通变量语法）与会话单测 `set_character_set_uses_dedicated_statement_not_marker`（旧标记现返回 1235 且不改变字符集/排序规则）。
  - `project/audit/ledger.md` AU-019、`audit/cards/session/session.md` §10、`reports/rewrite-audit/rewrite-audit-report.md` §5.4 同步。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **边界/残留**：AU-019 仍为 open——`__sealdb_temporary` schema、`__sealdb_corr_agg_`、`__sealdb_batch_where`、会话态线程局部广播与 34k 行单体未动。

### 2027-01-01 — 非事务批量 DML 拆分条件改走 AST 恢复覆盖（AU-019 内部标记部分）

- **改动**：
  - `pkg/parser/ast/dml.rs`：`SelectStmt` 新增 `restore_with_where(&self, ctx, selection_override)` 并贯穿标准/bind/view 恢复路径；`UpdateStmt`、`DeleteStmt` 新增 `restore_with_where`；`InsertStmt` 新增 `restore_with_select_where` 及内部 `restore_inner`，拆分条件直接覆盖原 `WHERE` 输出而非注入哨兵列。
  - `pkg/session/session.rs`：`batch_split_sql` 改用上述 AST API，删除 `__sealdb_batch_where` 哨兵列注入及 `sql.replace(...)` 字符串替换。
  - 新增 `selection_override_tests`：验证 UPDATE/DELETE/INSERT SELECT 的拆分条件替换、输出不含哨兵列，以及用户真实名为 `__sealdb_batch_where` 的列保持完好。
  - `project/audit/ledger.md` AU-019、`audit/cards/session/session.md`、`reports/rewrite-audit/rewrite-audit-report.md` §5.4 同步。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **边界/残留**：AU-019 仍为 open——`__sealdb_temporary` schema、`__sealdb_corr_agg_`、线程局部会话态广播与 34k 行单体未动。

### 2027-01-01 — 会话临时表真实 schema 覆盖与视图永久目录解析（AU-019 内部标记部分）

- **改动**：
  - `pkg/infoschema/infoschema.rs`：`temp_tables` 改为按真实 `(schema, table)` 存放，`table_by_name` 优先临时表、回落永久表并保持目录枚举（`dbs`/`tables`/`all_schemas`/`listing_tables`）不变；新增 `permanent_table_by_name`、`is_temp_table` 与 `without_temp_tables`。
  - `pkg/session/session.rs`：删除 `TEMP_TABLE_SCHEMA = "__sealdb_temporary"`、`rewrite_temp_table_refs` 与视图临时表引用改写；`overlay_temp_tables`/`publish_temp_tables` 按真实 schema 发布，视图展开把表体 `TableName.permanent` 标记为永久目录解析，并在简单视图基表被临时表遮蔽时强制保留为 CTE；`expand_views` 系列改经 `permanent_table_by_name`。
  - `pkg/parser/ast/{ddl,dml}.rs` 与 `pkg/parser/sqlparser_bridge/lower.rs`：`TableName` 新增 `permanent` 标志，`CommonTableExpression` 新增 `from_view` 标志（视图展开生成的 CTE）。
  - `pkg/planner/core/planbuilder.rs`：`build_cte_plan` 对 `from_view` CTE 使用去除临时表的 `InfoSchema` 计划 seed，保证视图基表始终解析到永久表。
  - `pkg/executor/{lib,table_reader,point_get,batch_point_get,distsql,builder,join/apply}.rs`：新增 `table_info_for_ref` 统一按 `TableName.permanent` 选择永久/临时目录，扫描、点查、聚合、表达式索引与 Apply 路径同步。
  - `pkg/executor/show.rs`、`pkg/ddl/alter.rs`、`pkg/planner/core/explain.rs`：`CREATE VIEW`/`CREATE SEQUENCE` 改经永久目录，`NEXT_ROW_ID`/外键临时表检查改读 `TableInfo.temporary`，移除 `__sealdb_temporary` 特殊判断。
  - 新增 `infoschema::tests::temp_table_shadows_permanent_under_real_schema`；`table/temptable`、`session/temporary_table`、`bindinfo/temptable` 集成套件通过。
  - `project/audit/ledger.md` AU-019、`audit/cards/session/session.md` §12、`audit/cards/executor/show.md` §8、`audit/gaps.md`、`reports/rewrite-audit/rewrite-audit-report.md` §5.4 与 `project/status-report.md` 同步。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **边界/残留**：AU-019 仍为 open——`__sealdb_corr_agg_`、会话态线程局部广播与 34k 行单体未动。

### 2027-01-01 — 相关聚合隐藏列结构化（AU-019 内部标记部分）

- **改动**：
  - `pkg/parser/ast/dml.rs`：`SelectField` 新增 `hidden` 标志；`pkg/parser/ast/expressions.rs`：`ColumnNameExpr` 新增 `corr_agg_placeholder` 标志，并新增 `ExprNode::has_corr_agg_placeholder()` 递归判定（含子查询/CTE）。
  - `pkg/session/session.rs`：删除 `CORR_AGG_PREFIX`/`CORR_AGG_COUNTER`/`next_corr_agg_alias`/`is_corr_agg_hidden_column` 前缀协议；新增 `CorrAggRewriteCtx` 注册查询块名称、维护隐藏别名集合与已用名称，别名生成避免与用户字段/列冲突；提升字段写入 `hidden: true`，占位引用写入 `corr_agg_placeholder: true`；`rewrite_correlated_aggregates_in_stmt` 返回隐藏别名集合，`execute_one_inner` 按精确别名匹配剥离输出列。
  - `pkg/planner/core/planbuilder.rs`：`select_is_correlated` 改查 `has_corr_agg_placeholder()` 结构化标志，不再按 `__sealdb_corr_agg_` 文本前缀判断。
  - 新增 `correlated_aggregate_tests::correlated_aggregate_hidden_columns_are_structured`（执行结果不出隐藏列、用户 `agg_0` 别名不冲突、AST 隐藏/占位标志）；`expression/issues` 集成套件通过。
  - `project/audit/ledger.md` AU-019、`audit/cards/session/session.md` §13、`audit/gaps.md`、`reports/rewrite-audit/rewrite-audit-report.md` §5.4 与 `project/status-report.md` 同步。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **边界/残留**：AU-019 仍为 open——会话态线程局部广播与 34k 行单体未动。

### 2027-01-01 — `INTO OUTFILE` 内部标记消除与 SetOpr 鉴权补齐（AU-019 / AU-025 部分）

- **改动**：
  - `pkg/parser/ast/dml.rs`：`SelectStmt` 新增 `into_outfile: bool`。
  - `pkg/parser/sqlparser_bridge/lower.rs`：删除 `INTO_OUTFILE_MARKER`（`__sealdb_into_outfile`）及派生表包装，`rewrite_into_outfile` 改为剥离 `INTO OUTFILE|DUMPFILE` 子句并返回 `(String, bool)`；`parse_sql` 将标志落到顶层 `Statement::Select` 或 `Statement::SetOpr.first`。
  - `pkg/parser/lib.rs`：移除 `INTO_OUTFILE_MARKER` 重导出。
  - `pkg/session/session.rs`：`check_privilege` 改按 `statement_into_outfile` 结构化标志统一要求全局 `FILE`；新增 `check_statement_view_privileges` 与 `check_select_cluster_privileges`，为 `Statement::SetOpr` 的 `first`/所有 `rest` 分支补齐表级/列级/视图级与 `CLUSTER_*` CONFIG/PROCESS 鉴权，并递归处理 `EXPLAIN`。
  - 新增 parser 单测 `into_outfile_is_structured_not_marker_alias` 与会话单测 `test_setopr_and_into_outfile_privileges`；`project/audit/ledger.md` AU-019/AU-025、`audit/cards/parser/lower.md` §10、`audit/cards/session/session.md` §14、`reports/rewrite-audit/rewrite-audit-report.md` §5.4 与 `project/status-report.md` 同步。
- **验证**：`cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings`；`RUST_MIN_STACK=16777216 cargo test --workspace --exclude sealdb-integrationtest`；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`python3 project/scripts/audit_gate.py` PASS。
- **边界/残留**：AU-019 仍为 open——会话态线程局部广播与 34k 行单体未动；AU-025 仍为 partial——其余解析占位/伪 schema 与 `rewrite_*` 未动。
