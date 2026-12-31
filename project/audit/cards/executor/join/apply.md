# 审计卡：pkg/executor/join/apply.rs

- **包/层级**：T1 · `sealdb-executor`（join）
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读，Phase 2 / Wave 2）
- **抽样依据**：文件大小（1,777 行，3 处 `SEALDB_*`：`SEALDB_APPLY_CONCURRENCY`、`SEALDB_DEBUG_SUBQ`、1 个 ≥300 行函数）
- **关联账本**：AU-016

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/executor/join.go`（`NestedLoopApplyExec` / `NestedLoopJoinExec`） | `pkg/executor/join/apply.rs`（1,777 行） |
| 行数（非测试） | — | 1,777 |
| 关键类型 | `NestedLoopApplyExec`、`applyExecInner`、`Chunk` 级外循环 | `NestedLoopApplyExec` :47、`SubqueryEvalCtx`、`Chunk` |
| 关键函数 | `Next`、`fetchAllInners`、`fetchOuterChunk` | `open` :73、`next` :95、`filter_outer_rows` :341、`filter_outer_rows_serial`、`apply_concurrency` :330 |
| 调用链 | `builder → NestedLoopApplyExec → 逐 chunk 外行 → 内子查询 plan（复用）` | `builder → NestedLoopApplyExec::open → 取全部外行 → filter_outer_rows`（串行或 thread 并行）→ `next` 输出 |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| 数据结构 | 流式 chunk，外循环每次取外 chunk 处理 | `open()` 先把孩子全部行收进 `outer: Vec`，再一次性过滤/求值写入 `self.rows` | S2 | 全量物化外行；`next` 一次性输出 |
| 主流程 | `NestedLoopApplyExec` 执行子查询并与外行拼接/过滤 | `filter_outer_rows`：匹配 EXISTS / IN / 标量 / ANY/ALL 语义，内部用 `PlanBuilder` 重建/执行子查询（子查询可走 `ResultSetNode`：UnionExec 等） | S2 | 子查询执行直接调用 `PlanBuilder`（本层反向依赖 planner，见 §2.1） |
| 并行 | TiDB 有 `tidb_apply_concurrency` 配置与 chunk 并行 | `apply_concurrency()` :330-337 读 `SEALDB_APPLY_CONCURRENCY`，默认 1（串行）；>1 时 `thread::spawn` 按行分片 | S2 | 默认关闭，且按外层**行**而非 chunk 分片 |
| 错误分支 | errno 透传 | `ERR_SUBQUERY_NO_1_ROW`、`ERR_VIEW_WRONG_LIST` 等 | S1 | 文档注释显示出对齐意识 |
| 边界语义 | 标量 subquery 多行报错、IN 的 NULL 三值语义、相关引用绑定 | 有 `SubqueryEvalCtx`、`ERR_SUBQUERY_NO_1_ROW`；细节由 `filter_outer_rows` 实现 | S1/S2 | 完整性待后续精读 |

### 2.1 关键信号核实（E1）

- 文件头 :1-4 自述：`Completeness wave / not this feature: subquery JOIN. Derived tables flatten to CTEs. SELECT-list scalar subqueries reuse SubqueryEvalCtx.`
- `apply_concurrency` :330-337 读环境变量 `SEALDB_APPLY_CONCURRENCY`（默认 1）——并发默认关闭的行为开关。
- `SEALDB_DEBUG_SUBQ` :921/:933 调试打印。
- 文件内直接 `use sealdb_planner::PlanBuilder;`（:33）并在执行算子里构造/执行子查询——执行层直接调用规划器（TiDB 中变量/前向引用子查询由 `apply` 与 `paramMarker`/`Lazy` 机制或 `Resolve` 阶段处理，执行层不会重新 build 计划）。
- `open()` :73-93 全量 `outer.push(chunk.get_row(i))`。

## 3. 性能设计评述（非语言本身）

- **算法/数据结构**：Nested Loop Apply 本质是 O(外行数 × 子查询成本)；TiDB 通过 chunk 批处理与 `tidb_apply_concurrency` 缓解。SealDB 默认串行，且默认先物化全部外行。
- **执行模型**：`thread::spawn` 按行分片并行（默认 1）；并发时每个 worker 都带 `Arc<TxnHandle>` 与 `Domain`，需要核对事务读视图隔离与 `with_current_db`/TLS 状态在子线程的传递（线程局部状态不会自动跨线程继承）。
- **资源与退化风险**：外层全量物化 + 子查询逐行重规划（`PlanBuilder` 在每次执行内部调用？需核对）可能在大外表下产生严重开销；线程局部（`current_db_name`、charset 标记等）在 worker 线程可能丢失。
- **实测证据**：待 Phase 4。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| Apply 默认单线程、`open()` 全量物化外行 | `apply.rs:73-93,330-337` | S2 / D5 | P1 | E1 |
| 并行度由行为型 env `SEALDB_APPLY_CONCURRENCY` 控制（默认 1），且按行而非 chunk 分片 | `apply.rs:330-337`, `filter_outer_rows` :341 | S2 / D5,D7 | P2 | E1 |
| 子查询 JOIN 不支持；派生表 flatten 为 CTE 的实现简化 | `apply.rs:1-4` 注释 | S2 / D4 | P2 | E1 |
| 执行层引入 `sealdb_planner::PlanBuilder` 反向依赖（执行期构建子查询计划） | `apply.rs:33` 及 `filter_outer_rows*` 内调用 | S2 / D2 | P2 | E1 |

## 5. 结论

- **模块结论**：`simplified`
- **置信度**：中（执行模型/并发开关/依赖方向已 E1 确认；`filter_outer_rows` 1,700 行内的语义分支未逐条对照 TiDB `join.go`）
- **未覆盖分支 / 下一步**：
  1. 核对子查询标量多行/空集/NULL、IN 三值逻辑、ANY/ALL 语义与 TiDB 的差异。
  2. Phase 4 压测相关子查询（含 `SEALDB_APPLY_CONCURRENCY=4`）的线程安全与性能。

## 6. 复核更新（2026-12-30，AU-016 部分修复）

- **流式外循环**：`NestedLoopApplyExec` 不再在 `open()` 里 `while let Some(chunk) = child.next()` 收集全部外行并写入 `self.rows`；`open()` 只打开子执行器并记录 schema，`next()` 每次拉取一个外层 chunk、调用 `filter_outer_rows` 过滤，立即返回过滤后的 chunk（全被过滤则继续拉取下一个外层 chunk，直至返回 `None`）。移除 `rows`/`emitted` 字段。
- **Lateral 流式化**：`LateralApplyExec` 同样改为逐外层 chunk 的 `next()`：`open()` 仅解析/缓存外层投影索引（新增 `outer_schema` 字段保存外层 schema）与内层列名、初始化 `cache`；每外层 chunk 逐行绑定并运行 lateral 子查询，输出拼接行 chunk。子查询结果缓存改为跨 chunk 保留在结构体中。
- **并发**：保留 `SEALDB_APPLY_CONCURRENCY` 可选并行（默认 1），现在以“每个外层 chunk”为单位分片调 `thread::spawn`，仍按分片顺序合并结果以保持行序；未引入持久 worker 池、未接入 `tidb_executor_concurrency`。
- **清理**：删除 `eval_scalar_subquery` 内 2 处 `SEALDB_DEBUG_SUBQ` 热路径 env 读取与 stderr 调试；文件头注释更新为“chunk 流式 + 残余缺口”。
- **测试**：新增 `test_apply_streams_outer_chunks`（2 行 + 1 行两 chunk 立即输出）、`test_apply_filters_out_all_rows_returns_none`、`test_lateral_apply_streams_outer_chunks`；`cargo test -p sealdb-executor join::apply::` 3/3、全 workspace 单测、`./tests/integrationtest/run-tests.sh -s memory`（`PASS: memory=255 tikv=0 skipped=0`）、`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 与 `audit_gate.py` 通过。
- **仍为 open 的残余**：默认单线程 + 行为型 env `SEALDB_APPLY_CONCURRENCY`（无持久 worker 池、未接 `tidb_executor_concurrency`、worker 线程 TLS 上下文需显式传递）；执行层 `PlanBuilder` 反向依赖；子查询 JOIN/派生表 flatten 边界。

## 7. 复核更新（2027-01-01，AU-016 子查询计划注入解耦）

- **解耦**：删除 `apply.rs` 的 `use sealdb_planner::PlanBuilder;`、`use crate::builder::ExecutorBuilder;` 与 `use crate::cte::with_isolated_shared_ctes;`；新增 `pub(crate) type SubqueryRunner = Arc<dyn Fn(&Statement, &Arc<Domain>, &str, &Arc<TxnHandle>) -> Result<QueryResult> + Send + Sync>`，由 `ExecutorBuilder` 构造（`builder::subquery_runner()`）并在构造 `NestedLoopApplyExec`/`LateralApplyExec`/`SubqueryEvalCtx`（scalar subquery 投影/聚合/INSERT/SHOW）时显式注入；`ApplyCtx` 携带 runner，`run_result_set` 仅负责恢复 SQL 缓存键与调用注入的 runner，子查询的 `PlanBuilder::build_with_schema`、`ExecutorBuilder::build` 与 `with_isolated_shared_ctes` 全部留在 `pkg/executor/builder.rs`。
- **测试**：新增 `test_apply_uses_injected_subquery_runner`，以自定义 runner 断言 Apply 确实调用注入实现并遵循未相关子查询跨外行缓存语义。
- **仍为 open 的残余**：默认单线程 + 行为型 env `SEALDB_APPLY_CONCURRENCY`（无持久 worker 池、未接 `tidb_executor_concurrency`、worker 线程 TLS 上下文需显式传递）；子查询 JOIN 不支持/派生表 flatten 为 CTE。

## 8. 复核更新（2027-01-01，AU-016 CTE 执行计划注入解耦）

- **解耦**：`pkg/executor/cte.rs` 删除 `use crate::builder::ExecutorBuilder;`、`use sealdb_planner::PlanBuilder;` 与 `sealdb_planner::with_recursive_cte_scope` 直接调用；新增 `pub(crate) type CteRunner = Arc<dyn Fn(&Statement, &Arc<Domain>, &str, &Arc<TxnHandle>, Option<(&str, f64)>) -> Result<QueryResult> + Send + Sync>`；`CTEExec`、`eval_named_cte`、`pre_evaluate_dml_predicate`（及内部 `run_select`/`run_result_set`/`pre_eval_row_operand`/`iterate_recursive`）显式接收 runner；递归臂迭代通过 `Option<(&str, f64)>` 将 `(name, working_rows)` 交给 runner 包裹 planner scope。
- **注入点**：`pkg/executor/builder.rs` 新增 `pub(crate) fn cte_runner()`，集中执行 `with_txn_dirty_tables → PlanBuilder::build_with_schema → ExecutorBuilder::build → ExecutorBuilder::run`，并在 `Some((name, rows))` 时包一层 `with_recursive_cte_scope`；`CTEExec::new` 由 builder 注入；`update.rs`/`delete.rs` 的 `pre_evaluate_dml_predicate`/`eval_named_cte` 入口通过 `crate::builder::cte_runner()` 传入。
- **测试**：新增 `cte::tests::test_cte_exec_uses_injected_runner_and_recursive_scope`（解析 `WITH RECURSIVE … UNION`，注入自定义 runner 断言输出行、调用次数与两次 `Some(("c", 1.0))` 递归 scope）。
- **仍为 open 的残余**：默认单线程 + 行为型 env `SEALDB_APPLY_CONCURRENCY`（无持久 worker 池、未接 `tidb_executor_concurrency`、worker 线程 TLS 上下文需显式传递）；子查询 JOIN 不支持/派生表 flatten 为 CTE。
