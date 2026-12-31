# 审计卡：pkg/executor/builder.rs

- **包/层级**：T1 · `sealdb-executor`
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读 + E2 扫描，Phase 2 / Wave 2）
- **抽样依据**：文件大小（8,822 行）、风险信号（3 个 ≥300 行函数、10 处 `SEALDB_*`、`__SEALDB_VARCOLL` 合成符号、EXPLAIN marker 处理）
- **关联账本**：AU-004, AU-013, AU-007

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/executor/builder.go`（`executorBuilder` 按 `*plannercore.*` 类型 switch 构造算子） | `pkg/executor/builder.rs`（8,822 行） |
| 行数（非测试） | — | 8,822 |
| 关键类型 | `executorBuilder`、`baseExecutor`、`ExecContext` | `ExecutorBuilder` 结构体（`build` 返回 `Box<dyn Executor>`） |
| 关键函数 | `build()`、`buildTableReader`、`buildIndexLookUpReader`、`buildIndexMergeReader`、`buildHashJoin`、`buildAggregation`… | `ExecutorBuilder::build`（长 match）、`is_explain_marker` :3370、`keep_order_filter` :3393、`pushed_marker_text` :3415、`select_with_join_on_filters` :3431、`index_access` :3550、`index_lookup_values` :3044、`localize_timestamp_row` :2473 |
| 调用链 | `session → executorBuilder.build(planNode) → executor` | `session → ExecutorBuilder::build(PhysicalPlan, Statement) → Box<dyn Executor>`；**执行器同时依赖 `Statement` AST 重建语义** |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| 入口签名 | `build(node plannercore.Plan)` ——执行器只读计划节点（含预计算 range、filter、类型） | 执行器构造同时传入 `PhysicalPlan` 与 `Statement`（AST），从 AST 重新推导索引范围/排序/limit（见 §2.1） | **S2/S3** | 执行输入不再是纯计划，见 AU-013 |
| EXPLAIN 信息存放 | 执行器不看 EXPLAIN 字符串；计划节点只存执行语义（`Selection`、`Ranges` 等） | `PhysicalPlan` 的 `pushed: Option<ExprNode>` 槽位被复用为“EXPLAIN 标记存储”：`KEEP_ORDER`、`COP_LIMIT|`、`COP_PROJ|`、`RANGE_SEL|`、`FILTER_EST|`、`PARTIAL_SEL|`、`TID_SEL|`、`TID_SEL_INFO|`、`MINMAX_SEL|`、`MINMAX_TOPN|`、`TOPN_PUSH|`（:3370-3386） | **S2/S3** | 执行器必须在 `keep_order_filter`/`is_explain_marker` 中剥离这些魔法字符串，否则会当谓词求值；见 AU-013 |
| 索引范围来源 | planner 算好 `kv.Ranges` 放入 `IndexLookUpReader` 计划节点，执行器直接使用 | `index_access()` :3550 从 **statement WHERE** + infoschema 重新调用 `planner::access_range::index_key_ranges` 计算范围；`select_with_join_on_filters` 再把 join ON 里仅引用本表的连接项补回选择；`foreign_collation_conflict` 过滤跨表 collation 冲突 | **S2/S3** | 执行器反向依赖 planner core 重建访问路径（D2 反向依赖 + D3 重复推导；见 AU-013） |
| 主流程 | 按 plan node 类型构造执行器 | 同一 match 但夹杂大量“按语句文本/形状修补”函数：`rewrite_order_by_aggregates_for_select` :4119、`remap_injected_sort_keys` :4162、`strip_window_internal_chain` :3973、`trim_order_columns` :2636、`fold_mixed_set_execs` :2280、`take_order_agg_specs` :2600 等 | S2 | 大量“从 Statement 反推节点语义”的补偿性逻辑 |
| 错误分支 | errno 透传 | 多数返回 `Result` | S1 | — |
| 边界语义 | 与 executor 实现耦合的语义在计划节点 | `localize_timestamp_row` :2473 等在构造阶段重写行数据；`decode_charset_bytes` :3207 | S2 | — |

### 2.1 关键信号核实（E1）

1. **EXPLAIN 标记混入执行字段**（AU-004 延续，独立登记 AU-013）：
   - `is_explain_marker` :3370-3386 列举 11 类前缀；`keep_order_filter` :3393-3412 在构造时剥离；`IndexMergeExecutor` 构造处 `pushed.as_ref().filter(|p| !is_explain_marker(p))`（:817）。
   - 标记生产点横跨 planner：`rule_predicate_push_down.rs:1100`（`FILTER_EST|`）、`window.rs:137`（`KEEP_ORDER`）、`rule_inject_extra_projection.rs:153`（`TOPN_PUSH|`）、`explain.rs:13824-13900`（`COP_PROJ_SEL|`、`COP_LIMIT|`、`COP_LIMIT_SEL|` 等）。
   - 即**一个计划字段同时承载执行谓词与 EXPLAIN 排版元数据**，执行器靠字符串前缀区分。
2. **执行器从 AST 重建索引访问**：`index_access` :3550-3640 注释明确“The executor derives index ranges from the whole statement `WHERE` clause（key ranges match a conjunct to the index column by name）… The planner … drops them from the statement selection, but the executor rebuilds index access from the statement and must see them again or it falls back to a full index scan”（`select_with_join_on_filters` :3431-3432）。
3. **合成函数**：`SEALDB_VARCOLL_FN = "__SEALDB_VARCOLL"` :4588，在 :6063 分支处理；相关逻辑贯穿 builder（AU-008）。
4. **Env 开关**：`SEALDB_DEBUG_PROJ`/`SORT`/`IM_DEBUG`/`DEBUG_UNION`/`DBG_SETOP`/`DEBUG_SCHEMA`/`DEBUG_AGG`（:243,318,799,1542,1574,2143,2316,2383,2606,4077）为调试打印（P3）。
5. `mysql`/`information_schema` 特判（:7267,:7892）属系统库正常路径，非测试门控。

## 3. 性能设计评述（非语言本身）

- **架构/算法**：TiDB 执行器只消费计划；SealDB 构造阶段需重复解析 AST、重建索引范围并修补排序/聚合形态，增加每次查询的构造开销，且导致“计划—执行”可能不一致（EXPLAIN 与实际访问路径分叉，见 distsql 卡）。
- **执行模型**：builder 构造出的执行器多为 `open()` 全量物化（16/31 个 `impl Executor` 使用 `emitted` 一次性模式），内存与流式能力弱于 TiDB chunk 流式模型。
- **资源与退化风险**：`index_access` 重新推导范围若与 planner 推导存在细微差异，会退化为全索引扫描（注释已承认该风险并靠补偿逻辑兜底）。
- **实测证据**：待 Phase 4（规划+构造总开销、`EXPLAIN` 与执行访问路径一致性测试）。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| EXPLAIN 排版元数据以魔法前缀字符串存于 `PhysicalPlan.pushed` 等执行字段，执行器需识别/剥离 | `builder.rs:3370-3420,817`；生产点 `rule_predicate_push_down.rs:1100`、`window.rs:137`、`rule_inject_extra_projection.rs:153`、`explain.rs:13824+` | S2/S3 / D1,D2,D8 | P1 | E1 |
| 执行器从 statement AST + infoschema 重建索引范围/访问路径，而非使用 planner 预计算范围（反向依赖 planner core） | `builder.rs:3044,3431,3550-3640`（`index_access`、`select_with_join_on_filters`、`foreign_collation_conflict` :3646） | S2 / D2,D3 | P1 | E1 |
| 大量按语句形状的修补/重映射函数（窗口链剥离、排序键重映射、ORDER BY 聚合重写等） | `builder.rs:2636,3973,4119,4162` 等 | S2 / D3,D11 | P2 | E1 |
| 8,822 行单文件含 3 个 ≥300 行函数 | `builder.rs` 全文 | S2 / D11 | P2 | E1+E2 |
| 调试 env 位于构造路径（10 处 `SEALDB_DEBUG_*`） | `builder.rs:243,318,799,1542,1574,2143,2316,2383,2606,4077` | S1 / D11 | P3 | E1 |

## 5. 结论

- **模块结论**：`simplified`
- **置信度**：中高（EXPLAIN 标记与 AST 重建访问路径两处架构偏差已 E1 定位到具体行；8,822 行未逐分支覆盖）
- **未覆盖分支 / 下一步**：
  1. 列出所有 planner 侧 EXPLAIN 标记生产者及其消费者（形成“魔法字符串协议”清单）。
  2. 对比 planner `access_range` 推导与 builder `index_access` 重建的差异用例，确认兜底是否覆盖完整。
  3. Phase 4 验证 `EXPLAIN` 与执行访问路径一致性。

## 6. 修复记录（2026-12-30，AU-007）

- 已删除构造路径全部调试 env 读取与 stderr 打印：`SEALDB_DEBUG_PROJ`、`SEALDB_DEBUG_SORT`、`SEALDB_DEBUG_UNION`、`SEALDB_DBG_SETOP`、`SEALDB_DEBUG_SCHEMA`、`SEALDB_DEBUG_IM`/`SEALDB_IM_DEBUG`、`SEALDB_DEBUG_AGG`、`SEALDB_DBG_PLAN` 等；`pkg/executor` 生产代码不再读取 `SEALDB_DEBUG_*`/`SEALDB_DBG_*`。
- AU-004/AU-013 的 EXPLAIN 标记混入执行字段、执行器从 AST 重建索引范围仍 open，未在本轮改变。
- **AU-013（部分，2026-12-30，ADR-0014）**：`is_explain_marker`、`keep_order_pushed`、`pushed_marker_text` 不再维护本地前缀表/字符串判断，统一委托 `sealdb_planner::core::explain_marker`；执行器从 AST 重建索引范围（`index_access`/`select_with_join_on_filters`/`foreign_collation_conflict`）仍 open。

- **AU-004（部分，2026-12-30，ADR-0014 第二批 a）**：`build_hash_join` 不再通过 `join_on_has_in_rewrite_marker` 扫描 `HashJoin.on` 中的 `__SEALDB_IN_REWRITE__` Bytes 哨兵，改由 `PhysicalPlan::HashJoin` 的结构化 `in_rewrite`/`not_in` 字段传入；`HashJoinV1Exec::with_not_in` 驱动 NOT IN 三值路径。
- **AU-013（部分，2026-12-30，ADR-0014 第三批 f）**：IndexLookUp/IndexReader 的 keep-order 执行语义改读 `ExplainMeta.keep_order`；`keep_order_residual_filter` 以结构化 keep-order 标志恢复残留 WHERE；删除 `keep_order_pushed` 与 `pushed_marker_text`。
- **AU-028（部分，2026-12-30，ADR-0014 第四批 d）**：`HashAgg`/`StreamAgg` 的 dedup 与 `in_rewrite` 判定改从 `explain_meta.info` 读取，执行器不再访问已移除的 `info`/`cop_info` 执行字段。

- **AU-028（部分，2026-12-30，ADR-0014 第四批 e）**：`Apply` 执行路径的 `CARTESIAN inner join` lateral 判定改读 `explain_meta.info`，不再访问已移除的执行字段 `info`。

- **AU-028（部分，2026-12-30，ADR-0014 第四批 f）**：`ExecutorBuilder::build` 的 `Sort`/`TopN` 路径改从 `explain_meta.info` 恢复缺失的 ORDER BY 键（`order_by_from_plan_info`），不再访问已移除的执行字段 `by_info`。

- **AU-028（部分，2026-12-31，ADR-0014 第四批 g）**：`ExecutorBuilder::build` 的 lateral `Apply` 判定改读 `ExplainMeta.apply_form == ApplyForm::CartesianInner`，不再比较 `explain_meta.info` 文案。

- **AU-028（部分，2026-12-31，ADR-0014 第四批 h）**：`ExecutorBuilder::build` 删除对已移除 `StarOrderProjection` 变体的匹配，执行投影（含隐藏列重排投影）统一走 `PhysicalPlan::Projection`；EXPLAIN 对隐藏投影的剥离改由 `ExplainMeta.hidden` 在渲染层完成。

- **AU-013/AU-004/AU-028（部分，2026-12-31，ADR-0014 第四批 p）**：删除 `is_explain_marker`，`keep_order_filter` 简化为直接返回 `pushed.clone()`，IndexMerge 构建直接透传 `pushed`；reader 的 `pushed` 槽不再承载 EXPLAIN 标记。`explain_marker` 兼容垫片随之删除。

- **AU-013/AU-004/AU-028（部分，2026-12-31，ADR-0014 第四批 w）**：`IndexLookUpReader` 执行构建与 `index_fetch` 的 `LIMIT` 下推推导改读 `explain_meta.selection_info`（侧车已承载展示/统计元数据），执行语义不变。

- **AU-004/AU-028（部分，2026-12-31，ADR-0014 第四批 y）**：`HashJoin` 执行构建模式匹配改为忽略新增的 `explain_meta` 侧车字段，不再绑定已移除的 `est_rows`；执行语义不变。

- **AU-028（部分，2026-12-31，ADR-0014 第四批 aa）**：`HashJoin` 执行构建模式匹配移除已删除的 `join_info` 字段，继续忽略 `explain_meta` 侧车；执行语义不变。

### 修复记录（2026-12-31，ADR-0014 第四批 ab，AU-013②）

- `IndexLookUpReader`/`IndexReader` 执行构建改为直接消费计划携带的结构化 `seek_ranges`，经 `index_access_from_plan` 转换为 `IndexAccess`；计划未携带范围时返回显式 `index lookup without planned seek ranges` 错误而非隐式重推。
- 删除 `select_with_join_on_filters`、`index_access`、`foreign_collation_conflict` 三处 AST/infoschema 范围重推逻辑，执行器不再从 statement AST 重新推导索引 seek 范围；`from` 定位与残留 keep-order/probe 过滤语义保持不变。
- 验证：fmt/clippy、单元测试（70/30/139）、全量 memory 集成 `PASS: memory=255 tikv=0 skipped=0`、`audit_gate.py` 通过。
