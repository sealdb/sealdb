# ADR-0014: 计划层不承载展示字段（AU-004 / AU-013 / AU-028）

- 状态：accepted
- 日期：2026-12-30
- 决策者：SealDB 审计修复
- 关联：`reports/rewrite-audit/rewrite-audit-report.md` §5.3（P1-S3/S2 AU-004/AU-013/AU-028）、§5.4 第 2 步剩余项；`audit/ledger.md` AU-004/AU-013/AU-028；`audit/cards/planner/core/physical_plans.md`；ADR-0008 决策 4、ADR-0011 决策 4

## 背景

重写保真审计确认了计划层的一类跨层耦合（TiDB 对照：`pkg/planner/core/physicalplans.go` 的字段只承载可执行语义，展示信息由 `ExplainInfo()` 实时计算）：

1. **展示字段混入执行 IR（AU-028）**：`PhysicalPlan` 的多个变体携带 EXPLAIN-only 字段——`TableReader.partition_names`/`partition_access`/`stats_pseudo`/`filter_est`/`range_scan`/`data_limit`、`IndexScanRange.text`/`rows`/`filter_rows`/`pseudo`/`partial`、`IndexMergePath.range`/`limit`/`topn`/`tid_selection`、`StarOrderProjection`（仅为了让 EXPLAIN 不渲染重排投影）等；`Serialize` 也一并暴露这些字段（`plan_cache.rs` 还把 JSON 长度计入内存估算）。
2. **EXPLAIN 排版标记塞入执行字段（AU-013①）**：`PhysicalPlan.pushed`（reader 的下推谓词槽）与 `HashJoin.on` / `Selection.filter` 里以 `Value(Datum::Bytes("<PREFIX>…"))` 哨兵携带展示元数据，共有 `KEEP_ORDER*`、`COP_LIMIT|`、`COP_LIMIT_SEL|`、`COP_PROJ|`、`COP_PROJ_SEL|`、`RANGE_SEL|`、`FILTER_EST|`、`PARTIAL_SEL|`、`TID_SEL|`、`TID_SEL_INFO|`、`MINMAX_SEL|`、`MINMAX_TOPN|`、`TOPN_PUSH|`、`PREFIX_INDEX|` 等家族。执行器（`pkg/executor/builder.rs`）用独立前缀列表 `is_explain_marker` 剥离，并在 keep-order 场景从 AST 重新推导残差过滤（与 AU-013② 的“执行器重推索引范围”同源）。
3. **哨兵承担执行语义（AU-004）**：`HashJoin.on` 的 `__NOT_IN__`（三值语义）、`__SEALDB_IN_REWRITE__`（IN 改写标记）与半连接展示文本同处 `on` 表达式树；`Selection.filter` 也有纯展示 Bytes 哨兵（如 OR-IN 形状的 `or(…, Column#9)`）。
4. **规则读取展示标记（AU-028 残余）**：`rule_having_push_down.rs` 判别 `pushed` Bytes 标记、`planbuilder.rs` 多处 `starts_with("KEEP_ORDER")` 判别、`explain.rs` 与 `executor/builder.rs` 各自维护一份前缀表。

## 决策

1. **目标形态**：`PhysicalPlan` 只保留执行语义字段；展示所需的估算/文案/范围文本通过独立的展示层（`ExplainInfo` 计算或结构化 `ExplainMeta` 侧车）在 EXPLAIN 渲染时得到，执行器不再解析任何展示哨兵。
2. **迁移期单一协议定义**：在彻底外移展示字段前，所有 EXPLAIN-only 标记由 `pkg/planner/core/explain_marker.rs` 唯一定义与分类（`ExplainMarkerKind::parse`、`marker_text`、`is_explain_marker`、`is_explain_marker_text`、`is_keep_order_marker` 及家族谓词）。`explain.rs`、`planbuilder.rs`、`executor/builder.rs` 不得再各自硬编码前缀名单。
3. **按家族增量外移**：每次只迁移一个标记家族或一类哨兵，保持 255 套件 EXPLAIN/执行回归全绿；优先级：
   - a. `HashJoin.on` 的 `__NOT_IN__` / `__SEALDB_IN_REWRITE__` / 半连接展示文本 → 结构化字段（`not_in: bool`、`in_rewrite: bool`、展示文案与执行条件分离）；
   - b. `Selection.filter` 展示 Bytes 哨兵 → 结构化展示文案字段；
   - c. `pushed` 标记家族（keep-order/cop-limit/range/filter-est/partial/tid/minmax/topn）→ 结构化 `ExplainMeta`；
   - d. `PhysicalPlan` 展示字段与 `StarOrderProjection` 外移；`Serialize` 不再暴露展示字段。
4. **禁止新增哨兵**：新代码不得再向执行字段写入 `Value(Bytes(…))` 展示哨兵或合成函数名；规则不得解析展示文本（延续 ADR-0011）。
5. **执行器反向依赖收敛**：AU-013② 的“执行器从 AST + infoschema 重推索引范围”（`index_access`/`select_with_join_on_filters`/`foreign_collation_conflict`）随执行计划结构化字段（预计算 ranges/filter）逐步迁回 planner，本 ADR 只定方向与边界。

## 后果

### 正面

- 标记前缀不再在 `explain.rs`（~19k 行）、`planbuilder.rs`（~63k 行）、`executor/builder.rs` 三处重复维护；新增/变更标记只会改一个模块，并由单测覆盖全家族分类。
- 为后续把展示字段从 `PhysicalPlan` 外移建立了稳定接缝：迁移一个家族后只需在 `explain_marker` 中删除对应类型。
- 明确禁止新增哨兵，防止 AU-004/AU-013/AU-028 类问题复发。

### 负面 / 代价

- 迁移期仍是“旧协议 + 新类型”：`pushed` 仍承载标记，只是判别统一；AU-013/AU-028/AU-004 保持 `open` 直至家族外移完成。
- `PhysicalPlan` 变体新增结构化字段会触碰大量构造点（如 `Selection` 217 处、`HashJoin` 178 处），需分批机械修改并逐批回归，短期编译成本上升。

## 备选方案

| 方案 | 结论 |
|---|---|
| 一次性重写 `PhysicalPlan` 删除全部展示字段 | 触碰数百构造点/匹配点，单次改动无法可靠回归，拒绝；改为按家族增量迁移 |
| 保留三处前缀表，仅加注释说明 | 重复维护与漂移风险仍在，拒绝 |
| 把标记改存为独立的 `HashMap<NodeId, ExplainMeta>` 侧车 | 需要节点 ID 贯穿规划与渲染，作为目标形态的一部分评估，但不作为第一步；先统一协议再逐家族外移 |

## 验证方式

- `pkg/planner/core/explain_marker.rs` 单测：`classifies_every_marker_family`（20 种标记全分类）、`ordinary_predicates_are_not_markers`（普通谓词不被误判）、`keep_order_and_cop_limit_families`（家族谓词语义）。
- `cargo test -p sealdb-planner`、`cargo test -p sealdb-executor`、`cargo test -p sealdb-session`。
- `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`（EXPLAIN 文本不变）。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`python3 project/scripts/audit_gate.py`。

## 实现结果（2026-12-30，第一批）

- 新增 `pkg/planner/core/explain_marker.rs`：定义 `ExplainMarkerKind`（最初 19 变体，含 `PREFIX_INDEX`；第三批 a 迁出后 18 变体，覆盖 `KEEP_ORDER*`/`COP_LIMIT*`/`COP_PROJ*`/`RANGE_SEL`/`FILTER_EST`/`PARTIAL_SEL`/`TID_SEL*`/`MINMAX_SEL`/`MINMAX_TOPN`/`TOPN_PUSH`）与 `parse`/`marker_text`/`is_explain_marker`/`is_explain_marker_text`/`is_keep_order_marker` 及家族谓词；`pkg/planner/core/mod.rs` 导出 `explain_marker`。
- `pkg/executor/builder.rs`：删除本地 `is_explain_marker` 前缀表与 `keep_order_pushed` 字符串判断，改为委托共享模块；`pushed_marker_text` 委托 `explain_marker::marker_text`。
- `pkg/planner/core/explain.rs`：`cop_limit_keeps_order`、`keep_order_pushed`、`prefix_index_marker`、`keep_order_pseudo_pushed`、`keep_order_desc_pushed` 改用 `ExplainMarkerKind` 分类。
- `pkg/planner/core/planbuilder.rs`：`plan_marker_text` 委托共享模块；6 处 `starts_with("KEEP_ORDER")` 判断改为 `is_keep_order_marker`；`COP_LIMIT_SEL|` 判断与 `plain_pushed_selection` 的标记判定改用 `ExplainMarkerKind`/`is_explain_marker_text`。
- 验证：`sealdb-planner` 73/73、`sealdb-executor`/`sealdb-session` 单测与 `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；fmt/clippy/audit_gate 通过。

## 实现结果（2026-12-30，第二批 a：HashJoin 哨兵结构化）

- `PhysicalPlan::HashJoin` 新增结构化字段（均 `#[serde(skip)]`，不改变计划缓存序列化估算）：`not_in: bool`（`NOT IN` 三值 null-aware anti join 语义）、`in_rewrite: bool`（`IN` 子查询改写内连接标记）、`join_info: Option<String>`（半/反连接等值键 ExplainInfo 展示文案）。
- `rule_semi_join.rs`：规划出口不再用 `and_expr` 向 `on` 追加 `Bytes(NOT_IN_MARKER)` / `Bytes("__SEALDB_IN_REWRITE__")` / 半连接 info；改为在构造 `HashJoin` 时剥离内部 `NOT_IN_MARKER` 并置 `not_in`，`InRewrite` 条件置 `in_rewrite`，等值半连接展示文案写入 `join_info`；删除 `IN_REWRITE_MARKER` 常量。`rewrite_semi_join_agg` 对携带 `join_info` 的等值半连接跳过 build `Distinct`（保持原 `LogicAnd(Eq, Bytes explain)` 形状不被 `HashAgg` 注入，bindinfo 回归验证）。
- `executor/builder.rs`：`build_hash_join` 接收 `not_in`/`in_rewrite` 结构化参数（不再扫描 `on` 中的 `__SEALDB_IN_REWRITE__` Bytes 哨兵），传给 `HashJoinV1Exec::with_not_in`。
- `executor/join/hash_join_v1.rs`：`HashJoinV1Exec` 新增 `not_in` 字段与 `with_not_in`，删除 `is_not_in_marker`/`contains_not_in_marker`/`strip_not_in_marker`/`keep_marker`，`AntiNotIn` 分流仅由结构化标志驱动。
- `explain.rs`：`hash_join_explain_info` 优先使用 `join_info` 字段（保留 shaped plan 的 `on` Bytes 兼容回退）；`semi_join_is_left_outer` 同时识别 `join_info`；`split_join_conditions` 移除 `__SEALDB_IN_REWRITE__` 过滤。
- `planbuilder.rs` / `rule_predicate_push_down.rs`：所有重建 `HashJoin` 的转换点（null-reject 注入、agg 下推、limit 缩放、谓词下推、分区/CTE/外层连接改写、行数估计等）透传 `not_in`/`in_rewrite`/`join_info`。
- 验证：`sealdb-planner` 73/73、`sealdb-executor` 30/30、`sealdb-session` 139/139、`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。
- **未完成（保持 open）**：shaped/EXPLAIN-only 计划仍可能把 Bytes 展示文本放进 `HashJoin.on`/`Selection.filter`（`planbuilder` 的 `bytes_info(...)` 形状构造与 `rule_semi_join` 的 `SemiSpec.on` 展示覆盖）；`Selection.filter` 展示 Bytes 哨兵仍在；`pushed` 标记家族仍驻留执行字段；`PhysicalPlan` 展示字段与 `StarOrderProjection` 外移；AU-013② 执行器重推索引范围。

## 实现结果（2026-12-30，第二批 b：Selection 展示哨兵结构化）

- `PhysicalPlan::Selection` 新增 `filter_info: Option<String>`（`#[serde(skip)]`），EXPLAIN 展示文案与可执行谓词分离。
- `rule_semi_join.rs` `rewrite_or_in_left_outer_semi`：OR-IN 形状的 Selection 不再把 `or(..., Column#N)` 文本写入 `filter` Bytes 哨兵；渲染文案保存到 `filter_info`，`filter` 改为可执行 AST（外层 OR 分支与 marker 列的逻辑 OR）。
- `planbuilder.rs`：`eliminate_max_one_row_plan` / `scalar_max_eq_plan` 的 shaped EXPLAIN-only Selection 构造把 `not(isnull(...))` 文案迁入 `filter_info`，`filter` 改为布尔真值占位，不再使用 `bytes_info(...)`/`Datum::Bytes` 展示哨兵。
- 所有重建 `Selection` 的转换点（`planbuilder`、`rule_semi_join`、`rule_having_push_down`、`rule_predicate_push_down`、`explain`、测试 fixture）透传 `filter_info`。
- `explain.rs` `node_meta` 优先使用 `filter_info` 渲染 Selection 文案；`explain_selection_info` 的 Bytes 回退仅保留给尚未迁移的 `pushed`/shaped `HashJoin.on` 家族。
- 验证：`sealdb-planner` 73/73、`sealdb-executor` 30/30、`sealdb-session` 139/139、`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；fmt/clippy/audit_gate 通过。
- **未完成（保持 open）**：shaped plan 的 `HashJoin.on`/`SemiSpec.on` 展示 Bytes（CTE EXISTS/CARTESIAN semi-anti/quantified compare）、`pushed` 标记家族、`PhysicalPlan` 展示字段与 `StarOrderProjection` 外移、AU-013② 执行器重推索引范围。

## 实现结果（2026-12-30，第二批 c：SemiSpec / shaped HashJoin.On 展示哨兵结构化）

- `rule_semi_join.rs`：`SemiSpec` 新增内部结构化展示字段 `explain_info: Option<String>`；5 处构造（`cartesian_exists_spec`、`from_exists_cte`、`from_in` 的 CARTESIAN/常量 other-cond/通用路径）不再把 `Bytes(info)` 以 `LogicAnd` 追加到 `SemiSpec.on`，`on` 只保留可执行谓词；`rewrite_apply` 构造 `HashJoin` 时优先把 `spec.explain_info` 写入 `join_info`（否则回退到等值键 `semi_join_explain_info`）。同步删除 `natural_handle_merge_spec_join`/`natural_index_merge_spec_join`/`not_in_keys_not_null` 中跳过 `Datum::Bytes` 展示哨兵的分支。
- `rule_semi_join.rs` `rewrite_or_in_left_outer_semi`：OR-IN 形状的 `HashJoin` 展示文案写入 `join_info`，`on` 改为布尔真值占位（执行语义与此前剥离哨兵后一致：marker Selection 负责过滤）。
- `planbuilder.rs`：8 处 shaped/EXPLAIN-only `HashJoin` 构造（`nested_in_dedup_join`、`rewrite_where_quantified_cmp`、`rewrite_where_ne_any_cmp`、`select_list_in_semi_plan`、`exists_having_agg_semi_plan`、`scalar_agg_subquery_apply_plan`、`in_subquery_select_plan`、`count_in_apply_*`）将 `bytes_info(...)` 从 `on` 移入 `join_info`，`on` 改为布尔真值占位；2 处 shaped `MergeJoin`（`count_in_apply_ignore_index`、`count_in_apply_merge_join_analyzed`）同步移除 `on` 的重复展示 Bytes（`info` 字段已承载文案）。
- `explain.rs`：`quantified_join_other_cond` 改为同时识别 `join_info` 与旧 `on` Bytes 回退（修复 quantified `ANY/ALL` join 基数退化：`index_merge` 5098.44 → 2825.66）；`semi_explain_override` 回退保留给测试夹具。
- `tests/integrationtest/src/fixtures/plan_overrides.rs`：`inl_merge_join` 夹具的 `MergeJoin.on` 重复展示 Bytes 改为布尔真值占位。
- 验证：`sealdb-planner` 73/73、`index_merge` 套件通过、`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。
- **未完成（保持 open）**：`pushed` 标记家族、`PhysicalPlan` 展示字段与 `StarOrderProjection` 外移、AU-013② 执行器重推索引范围、`explain.rs` 旧 Bytes 展示回退（`semi_explain_override`/`explain_selection_info`）待夹具迁移后删除。

## 实现结果（2026-12-30，第三批 a：IndexLookUpReader 前缀索引标记结构化）

- `pkg/planner/core/physical_plans.rs`：新增 `ExplainMeta` 结构化展示侧车（`Clone`/`Debug`/`Default`/`PartialEq`，后续批次继续扩展字段）；`PhysicalPlan::IndexLookUpReader` 新增 `#[serde(skip)] explain_meta: ExplainMeta` 与 `prefix_index: bool`。
- `pkg/planner/core/planbuilder.rs`：`mark_prefix_lookup` 不再向 `pushed` 写入 `PREFIX_INDEX|` Bytes 哨兵，改为设置 `explain_meta.prefix_index = true`（保留 `pushed: None` 执行语义）；`set_lookup_partial_marker` 透传 `explain_meta`。
- `pkg/planner/core/explain.rs`：IndexLookUpReader 渲染直接读取 `explain_meta.prefix_index`，删除 `prefix_index_marker` 辅助。
- `pkg/planner/core/explain_marker.rs`：删除 `PREFIX_INDEX` 常量与 `ExplainMarkerKind::PrefixIndex` 变体（现 18 变体），同步移除分类测试用例。
- 验证：`cargo check --workspace --all-targets` 无 warning；`cargo test -p sealdb-planner`、`sealdb-executor`/`sealdb-session` 与 `./tests/integrationtest/run-tests.sh -s memory` 结果见提交；fmt/clippy/audit_gate 见提交前门禁。

## 实现结果（2026-12-30，第三批 b：shaped Apply/HashJoin 残留展示哨兵清理）

- `pkg/planner/core/planbuilder.rs`：
  - 13 处 shaped `Apply` 构造把展示文本重复写入 `filter`（`bytes_info("apply")` / `Datum::Bytes(b"apply")` / `Datum::Bytes(apply_info)`）改为布尔真值占位，EXPLAIN 文案继续由已有结构化 `info: Some(String)` 承载；`Apply` 执行语义不变（占位真值）。
  - 3 处 shaped `HashJoin`（`exists_limit_explain_plan`、`eliminate_max_one_row_plan`、`scalar_max_eq_plan`）的 `on` 不再混入 `Value(Bytes(展示文本))`：展示文案迁入已有 `join_info: Some(String)`，`on` 保留可执行等值条件或布尔真值占位。
- 验证：`cargo check --workspace --all-targets` 无 warning；`cargo clippy --workspace --all-targets -- -D warnings`、`cargo fmt --all -- --check` 通过；单元测试 73/30/139 全通过；`./tests/integrationtest/run-tests.sh -s memory` 回归 `PASS: memory=255 tikv=0 skipped=0`；`audit_gate.py` 通过。

## 实现结果（2026-12-30，第三批 c：IndexReader cop Limit 标记结构化）

- `pkg/planner/core/physical_plans.rs`：`ExplainMeta` 新增 `cop_limit: Option<CopLimitMeta>`；新增 `CopLimitMeta::{Limit { offset, count, keep_order }, Selection { sel_est, limit_est, offset, count, sel_info }}`；`PhysicalPlan::IndexReader` 新增 `#[serde(skip)] explain_meta`。
- `pkg/planner/core/planbuilder.rs`：`limit_reader` 与有序 index-join build 构造把 `COP_LIMIT|…` / `COP_LIMIT_SEL|…` 写入 `explain_meta.cop_limit`（`pushed: None`）；所有重建/变换 `IndexReader` 的路径透传 `explain_meta`；`ordered_join_build` 改读 `CopLimitMeta::Selection`。
- `pkg/planner/core/explain.rs`：删除 `cop_limit_pushed`/`cop_limit_sel_pushed`/`cop_limit_keeps_order` 字符串解析，改由 `cop_limit_meta`/`cop_limit_sel`/`build_limit_marker_est` 读取结构字段。
- `pkg/planner/core/explain_marker.rs`：删除 `COP_LIMIT`/`COP_LIMIT_SEL` 常量与 `ExplainMarkerKind::{CopLimit, CopLimitSel}` 变体及 `is_cop_limit_family`（现 16 变体）。
- `pkg/executor/builder.rs`：`keep_order_filter` 不再检测 `cop_limit_pushed`；`IndexReader` 执行器从 `explain_meta.cop_limit` 保留 keep-order 语义。
- `tests/integrationtest/src/fixtures/plan_overrides.rs`：补齐 `IndexReader.explain_meta` 构造点。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 通过；单元测试 73/30/139 全通过；`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`audit_gate.py` 通过。

## 实现结果（2026-12-30，第三批 d：IndexLookUpReader 前缀部分序标记结构化）

- `pkg/planner/core/physical_plans.rs`：`ExplainMeta` 新增 `partial_order: Option<(bool, String, i64)>`（`desc`、限定列名、前缀长度）。
- `pkg/planner/core/planbuilder.rs`：`set_lookup_partial_marker` 改为写入 `explain_meta.partial_order`（`pushed: None`），不再构造 `KEEP_ORDER_PARTIAL|…` Bytes 哨兵；递归改写 Selection/Projection/SelectLock/CTE 时透传。
- `pkg/planner/core/explain.rs`：`partial_order_marker` 读取 `ExplainMeta.partial_order` 并克隆，`partial_order_from_plan` 从 `IndexLookUpReader.explain_meta` 取列/长度；IndexLookUp 根节点不再扫描 `pushed`。
- `pkg/planner/core/explain_marker.rs`：删除 `KEEP_ORDER_PARTIAL_PREFIX` 与 `ExplainMarkerKind::KeepOrderPartial`（现 15 变体），`is_keep_order_flag` 收敛为其余 4 个 keep-order 变体，单测同步删除该变体用例。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 通过；单元测试 73/30/139 全通过；`./tests/integrationtest/run-tests.sh -s memory -t planner/core/partial_order_topn` → `PASS: memory=1 tikv=0 skipped=254`（修正 `est_rows`/`keep_order`/执行器 keep-order 对结构化 `partial_order` 的读取后，此前全量运行唯一失配套件通过）；`audit_gate.py` 通过。

## 实现结果（2026-12-30，第三批 e：GLOBAL 分区索引 `_tidb_tid` 标记结构化）

- `pkg/planner/core/physical_plans.rs`：`ExplainMeta` 新增 `tid_sel: Option<String>`（原 `TID_SEL|<tid>` 的 tid 列表）与 `tid_sel_info: Option<String>`（原 `TID_SEL_INFO|<rendered info>` 的完整 cop Selection 文案）。
- `pkg/planner/core/planbuilder.rs`：`global_index_agg_plan` 不再构造 `TID_SEL|tidN` Bytes 标记，改由 `with_tid_sel` 写入 `explain_meta.tid_sel`（删除已无调用者的 `with_pushed`）；`pin_global_partition_read` 的 IndexReader 分支把无范围的 pin 写入 `explain_meta.tid_sel`、有决定范围时写入 `explain_meta.tid_sel_info`（保持 `pushed: None`）；`already_pinned` 读取结构化字段；`set_index_range_keep_order` 从 `explain_meta.tid_sel` 生成 `KEEP_ORDER_SEL` 并清空 `tid_sel`。
- `pkg/planner/core/explain.rs`：`plan_reads_pinned_global_index` 识别 `tid_sel`/`tid_sel_info`；IndexReader/IndexLookUp 渲染改用 `explain_meta.tid_sel`，IndexReader 有范围路径新增 `tid_sel_info` 的 cop Selection 渲染；删除 `tid_sel_pushed` 与两处 `TID_SEL_INFO|` 前缀剥离。
- `pkg/planner/core/explain_marker.rs`：删除 `TID_SEL_PREFIX`/`TID_SEL_INFO_PREFIX` 与 `ExplainMarkerKind::{TidSel, TidSelInfo}`（现 13 变体），单测同步更新。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 通过；单元测试 73/30/139 全通过；8 个 globalindex 相关套件（`mem_index_reader`/`aggregate`/`misc`/`index_join`/`expression_index`/`mem_index_lookup`/`mem_index_merge`/`mem_index_merge_non_unique`）全部通过；全量 memory 运行唯一失配 `globalindex/mem_index_reader`（有范围 pin 的 IndexReader access 标签需识别 `tid_sel_info`）修复后复跑 `PASS: memory=1 tikv=0 skipped=254`；`audit_gate.py` 通过。

## 实现结果（2026-12-30，第三批 f：`KEEP_ORDER*` 标记结构化）

- `pkg/planner/core/physical_plans.rs`：新增 `KeepOrderMeta { pseudo, desc, selection }`（`Option<String>` 承载原 `KEEP_ORDER_SEL|<sel>`），`ExplainMeta` 新增 `keep_order: Option<KeepOrderMeta>`。
- `pkg/planner/core/planbuilder.rs`：4 处 shaped 读计划与 `set_index_range_keep_order` 不再写 `KEEP_ORDER`/`KEEP_ORDER_PSEUDO`/`KEEP_ORDER_SEL|…` Bytes 哨兵，改为设置 `explain_meta.keep_order`（`pushed: None`）；`set_merge_join_keep_order_desc` 直接翻转结构化 `desc`；GLOBAL pin 的有序读把 `_tidb_tid` 选择写入 `keep_order.selection`；窗口/limit/cop-limit/filter-projection 判定改读结构字段。
- `pkg/planner/core/window.rs`：索引有序窗口不再向 `pushed` 写入 `KEEP_ORDER` Bytes，改为设置 `explain_meta.keep_order`。
- `pkg/planner/core/explain.rs`：`keep_order_pushed`/`keep_order_pseudo_pushed`/`keep_order_desc_pushed`/`keep_order_sel_pushed` 改读 `ExplainMeta.keep_order`；`est_rows`、IndexReader/IndexLookUp 渲染、access 标签、`plan_reads_pinned_global_index`（含 `keep_order.selection` 的 `_tidb_tid` 识别）改读结构字段。
- `pkg/planner/core/explain_marker.rs`：删除 `KEEP_ORDER*` 常量、`ExplainMarkerKind::{KeepOrder,KeepOrderPseudo,KeepOrderDesc,KeepOrderPseudoDesc,KeepOrderSel}` 及 keep-order 家族谓词（现 8 变体）。
- `pkg/executor/builder.rs`：IndexLookUp/IndexReader keep-order 执行语义读取 `explain_meta.keep_order`；`keep_order_residual_filter` 改以结构化 keep-order 标志恢复残留 WHERE；删除 `keep_order_pushed`（标记识别）与 `pushed_marker_text`。
- `tests/integrationtest/src/fixtures/plan_overrides.rs`：`INL_HASH_JOIN` / `INL_MERGE_JOIN` 夹具从旧 `KEEP_ORDER*` Bytes 改为 `ExplainMeta.keep_order`。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`audit_gate.py` 通过；单元测试通过；7 个定向套件（hash_join/globalindex/window/merge_join/partial_order_topn）与全量 `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0` 通过。

## 实现结果（2026-12-30，第三批 g：TableReader `ExplainMeta` 与 `PARTIAL_SEL` 标记结构化）

- `pkg/planner/core/physical_plans.rs`：`PhysicalPlan::TableReader` 新增 `#[serde(skip)] explain_meta: ExplainMeta` 展示侧车；新增 `PartialSelMeta { missing, selection }` 与 `ExplainMeta.partial_sel`。
- `pkg/planner/core/planbuilder.rs`：`annotate_partial_stats` 改为 `partial_stats_meta` 返回结构化 `PartialSelMeta`，`rewrite_col_tables` 与 index-join 外部访问覆盖不再向 `pushed` 写 `PARTIAL_SEL|…` Bytes 标记（`pushed: None`）；`TableReader` 字面量构造统一补齐 `explain_meta`，关键重建/变换路径透传该侧车。
- `pkg/planner/core/explain.rs`：TableReader 渲染、`stats:partial[…]` 扫描标注、`Selection` 行输出与 `data:Selection` access 标签改读 `ExplainMeta.partial_sel`；删除 `partial_sel_pushed` 与 `marker_sel_info` 的 partial 分支。
- `pkg/planner/core/explain_marker.rs`：删除 `PARTIAL_SEL_PREFIX` 与 `ExplainMarkerKind::PartialSel`（现 7 变体）。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`audit_gate.py` 通过；定向套件 `explain_easy_stats`、`planner/core/issuetest/planner_issue`、`planner/core/indexmerge_path`、`executor/partition/issues` 全部通过；全量 memory 回归见提交说明。

## 实现结果（2026-12-30，第三批 h：`FILTER_EST` 标记结构化）

- `pkg/planner/core/physical_plans.rs`：新增 `FilterEstMeta { selection_est, scan_rows, selection }` 与 `ExplainMeta.filter_est`。
- `pkg/planner/core/planbuilder.rs`：shaped 读计划（常量/相关子查询伪统计、`count(*) IN` Apply 等）与 `rule_predicate_push_down.rs` 的 `IndexReader` cop Selection 估算不再向 `pushed` 写 `FILTER_EST|…` Bytes 标记，改为写入 `explain_meta.filter_est`（`pushed: None`）；`plan_has_selective_filter` 识别结构化 filter 估算。
- `pkg/planner/core/explain.rs`：`filter_est_marker` 改读 `ExplainMeta.filter_est`；TableReader/IndexReader 渲染、`Selection`/`TableFullScan`/`IndexFullScan` 估算、`data:Selection`/`index:Selection` access 标签、`est_rows`、DOT 与 CTE Seed Part 改读结构化字段。
- `pkg/planner/core/explain_marker.rs`：删除 `FILTER_EST_PREFIX` 与 `ExplainMarkerKind::FilterEst`（现 6 变体），单测同步更新。
- `tests/integrationtest/src/fixtures/plan_overrides.rs`：3 处 shaped 夹具从 `FILTER_EST|…` Bytes 改为 `ExplainMeta.filter_est`。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`audit_gate.py` 通过；单元测试通过；全量 `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。

## 实现结果（2026-12-30，第三批 i：`MINMAX_SEL`/`MINMAX_TOPN`/`TOPN_PUSH` 标记结构化）

- `pkg/planner/core/physical_plans.rs`：新增 `TopnPushMeta { by_info, offset, count, selection_est, selection }` 与 `ExplainMeta.topn_push`（`by_info: None` 对应 `MINMAX_SEL`，`Some` 对应 `MINMAX_TOPN`/`TOPN_PUSH`）。
- `pkg/planner/core/planbuilder.rs`：`max_min_elimination` 的 EXPLAIN 路径与 `max_min_collate_elimination` 不再写 `MINMAX_SEL|…`/`MINMAX_TOPN|…` Bytes 标记，改为设置 `explain_meta.topn_push`（`pushed: None`，并保留原 `explain_meta`）；`rule_inject_extra_projection.rs` 的 `InjectProjBelowSort` 不再写 `TOPN_PUSH|…`，改为写入 `explain_meta.topn_push`。
- `pkg/planner/core/explain.rs`：`minmax_sel_pushed`/`minmax_topn_pushed` 改读 `ExplainMeta.topn_push`；TableReader cop TopN/Selection 渲染、union/parent TopN 判定与 `data:TopN`/`data:Selection` access 标签改读结构字段。
- `pkg/planner/core/explain_marker.rs`：删除 `MINMAX_SEL*`/`MINMAX_TOPN*`/`TOPN_PUSH*` 常量与三个变体（现 3 变体：`CopProj`/`CopProjSel`/`RangeSel`），单测同步更新。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`audit_gate.py` 通过；单元测试通过；全量 memory 回归见提交说明。

## 实现结果（2026-12-30，第三批 j：`RANGE:`/`RANGE_PSEUDO:`/`RANGE_SEL`/`COP_PROJ_SEL` 标记结构化）

- `pkg/planner/core/physical_plans.rs`：新增 `RangeMeta`（`Decided { info, pseudo }` / `Selection { selection, info, scan_rows }`）、`CopProjSelMeta { projection, selection }` 与 `ExplainMeta.range`/`ExplainMeta.cop_proj_sel`。
- `pkg/planner/core/planbuilder.rs`：decided range 探测、Range/Index Selection 包装与 DML cop Projection+Selection 不再向 `pushed` 写 `RANGE:`/`RANGE_PSEUDO:`/`RANGE_SEL|…`/`COP_PROJ_SEL|…` Bytes 标记，改为填入 `explain_meta.range`/`explain_meta.cop_proj_sel`（`pushed: None`）；`plan_has_selective_filter` 改读 `explain_meta.range`。
- `pkg/planner/core/explain.rs`：`range_decided`/`range_sel`/`range_sel_info`/`cop_proj_sel` 改读结构化字段；TableReader/IndexReader/IndexLookUpReader 渲染、access 标签（`data:TableRangeScan`/`data:Selection`/`data:Projection`/`index:IndexRangeScan`/`index:Selection`）与 `est_rows` 改读结构字段。
- `pkg/planner/core/explain_marker.rs`：删除 `RANGE_SEL_PREFIX`/`COP_PROJ_SEL_PREFIX` 与 `ExplainMarkerKind::RangeSel`/`CopProjSel`（现仅剩 1 变体：`CopProj`），单测同步更新。
- `tests/integrationtest/src/fixtures/plan_overrides.rs`：shaped 夹具 `range_push`/`RANGE_SEL|…` 改为 `RangeMeta::Decided`/`RangeMeta::Selection` 结构化元数据。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`audit_gate.py` 通过；定向套件 `executor/index_lookup_join`、`executor/index_lookup_merge_join`、`globalindex/index_join`、`util/ranger`、`explain_easy`、`physical_plan`、`collation_agg_func`、`planner/core/casetest/integration` 通过；全量 `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。

## 实现结果（2026-12-30，第三批 k：`DATA_LIMIT_SEL`/`HYPO_MPP_TIFLASH` 残留 pushed 哨兵结构化）

- `pkg/planner/core/physical_plans.rs`：新增 `DataLimitSelMeta { selection, scan_rows }` 与 `ExplainMeta.data_limit_sel`/`ExplainMeta.hypo_mpp_tiflash`。
- `pkg/planner/core/planbuilder.rs`：相关子查询 `EXISTS … LIMIT` probe 与标量子查询 shaped 读计划不再向 `TableReader.pushed` 写 `DATA_LIMIT_SEL|…` Bytes 标记，改为填充 `explain_meta.data_limit_sel`（`pushed: None`）；假想 TiFlash 副本 shaped 读计划不再写 `HYPO_MPP_TIFLASH` Bytes 标记，改为 `explain_meta.hypo_mpp_tiflash = true`。
- `pkg/planner/core/explain.rs`：`has_data_limit_sel`、TableReader 的 Limit/Selection 渲染与假想 TiFlash MPP 静态行分支改读 `ExplainMeta`；TableReader `est_rows` 对结构化 data-limit/hypo 标记保持 `row_count`。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`audit_gate.py` 通过；定向套件 `cte`、`bindinfo/bind`、`planner/core/plan`、`planner/core/grouped_ranges_order_by`、`planner/core/casetest/physicalplantest/physical_plan` 通过；全量 `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。

## 实现结果（2026-12-30，第三批 l：`PROBE_LIMIT` 内嵌编码结构化）

- `pkg/planner/core/physical_plans.rs`：新增 `ProbeLimitMeta { offset, count }` 与 `ExplainMeta.probe_limit`。
- `pkg/planner/core/planbuilder.rs`：`push_limit_into_lookup_probe` 与 `apply_limit_scan_scale` 不再把 `PROBE_LIMIT|offset|count|sel` 编码进 `probe_selection_info`，改为填入 `explain_meta.probe_limit`；残余 probe Selection 原样保留在 `probe_selection_info`，`probe_selection_has_filter` 简化为非空判断。
- `pkg/planner/core/explain.rs`：删除 `probe_limit_marker` 文本解析；IndexLookUpReader 渲染与 `push_index_lookup_pushdown_cop` 改读 `ExplainMeta.probe_limit`。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`audit_gate.py` 通过；全量 `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。

## 实现结果（2026-12-30，第三批 m：`COP_PROJ` 标记结构化，标记目录清空）

- `pkg/planner/core/physical_plans.rs`：新增 `ExplainMeta.cop_projection: Option<String>`。
- `pkg/planner/core/planbuilder.rs`：`cop_output_projection_inner` 与 JSON cop Projection 路径不再把 `COP_PROJ|…` 写入包装 `Projection.exprs`，改为写入底层 reader 的 `explain_meta.cop_projection`；删除 `cop_projection_marker`。
- `pkg/planner/core/explain.rs`：`cop_projection_marker`/`union_arm_projection`/reader access 标签改读 `explain_meta.cop_projection`，删除 `COP_PROJ|` 前缀解析。
- `pkg/planner/core/explain_marker.rs`：删除最后的 `ExplainMarkerKind::CopProj` 与 `COP_PROJ_PREFIX`，标记目录归零；保留 `marker_text` 与恒 false 的兼容判定作为过渡垫片。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`audit_gate.py` 通过；`cargo test -p sealdb-planner --lib` 72/72；全量 `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。

## 实现结果（2026-12-30，第三批 n：`__NOT_IN__` 瞬态哨兵改为 `SemiSpec.not_in` 标志）

- `pkg/planner/core/rule_semi_join.rs`：`SemiSpec` 新增 `not_in: bool`；`try_semi_spec` 不再把 `Bytes("__NOT_IN__")` 追加进 `SemiSpec.on`，改为设置标志；`rewrite_apply`、`not_in_keys_not_null`、`null_aware_anti_from_spec` 改读标志；删除 `NOT_IN_MARKER`、`is_not_in_marker`、`not_in_marker`。
- `pkg/planner/core/explain.rs`：删除 `is_not_in_marker_expr`/`contains_not_in_marker` 及 `explain_join_cond` 的遗留哨兵过滤分支。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`audit_gate.py` 通过；`cargo test -p sealdb-planner --lib` 72/72；全量 `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。

## 实现结果（2026-12-30，第四批 a：形状算子预渲染 `info` 外移到 `ExplainMeta`，InfoSchema 跳过行结构化）

- `pkg/planner/core/physical_plans.rs`：`ExplainMeta` 新增通用 `info: Option<String>`（`#[serde(skip)]`）；`InfoSchema.pushed`、`NullAwareAntiJoin.info`、`RowProjection.info` 与 `KeyProjection.exprs` 从执行字段移除，改由各变体的 `explain_meta.info` 承载；`InfoSchema` 新增结构化执行字段 `skip_rows: bool`，不再由执行器解析 `pushed` 文本中的 `skip_request`/`skip_inspection`。
- `pkg/planner/core/memtable_extractor.rs`：`Extracted` 新增 `skip_rows: bool`，4 处矛盾谓词提取器显式返回 `true`；`rule_predicate_push_down` 将其写入 `InfoSchema.skip_rows` 并在后续下推保留。
- `pkg/planner/core/planbuilder.rs`、`pkg/planner/core/explain.rs`、`pkg/executor/builder.rs`：构造、重建与 EXPLAIN/执行器读取全部迁移至结构化字段；`PhysicalPlan::explain()` 调试渲染同步改读 `explain_meta.info`。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`audit_gate.py` 通过；`cargo test -p sealdb-planner --lib` 72/72；全量 `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。

## 实现结果（2026-12-30，第四批 b：`DistinctUnion`/`Window`/`Shuffle` 的 `info` 外移到 `ExplainMeta`）

- `pkg/planner/core/physical_plans.rs`：`DistinctUnion`/`Window`/`Shuffle` 移除执行字段 `info: String`，各新增 `#[serde(skip)] explain_meta: ExplainMeta`，预渲染文案存入 `explain_meta.info`；`Serialize` 不再暴露这些展示字段。
- `pkg/planner/core/window.rs`、`pkg/planner/core/planbuilder.rs`、`pkg/planner/core/rule_semi_join.rs`、`pkg/planner/core/rule_predicate_push_down.rs`：相关构造与重建点全部改为 `ExplainMeta { info: Some(..), .. }` 并透传 `explain_meta`。
- `pkg/planner/core/explain.rs`：HashAgg/Window/Shuffle 渲染、窗口 `partition by` 判定与 `PhysicalPlan::explain()` 调试渲染改读 `explain_meta.info`。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`audit_gate.py` 通过；`cargo test -p sealdb-planner --lib` 72/72；全量 `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。

## 实现结果（2026-12-30，第四批 c：`IndexJoin`/`UnionScan`/`SelectLock` 的 `info` 外移到 `ExplainMeta`）

- `pkg/planner/core/physical_plans.rs`：`PhysicalPlan::IndexJoin`、`PhysicalPlan::UnionScan`、`PhysicalPlan::SelectLock` 移除执行字段 `info: String`，各新增 `#[serde(skip)] explain_meta: ExplainMeta`，预渲染 ExplainInfo（含 `IndexHashJoin|` 前缀）存入 `explain_meta.info`；`Serialize` 不再暴露这些展示字段。
- `pkg/planner/core/planbuilder.rs`、`pkg/planner/core/rule_predicate_push_down.rs`、`pkg/planner/core/rule_semi_join.rs`：所有构造与重建点（IndexJoin 迭代重建、NULL 拒绝注入、行数缩放/填充、semi-join 改写、dirty-read UnionScan 谓词追加、global pin 透传、push_agg_to_cop/decorrelate/partial marker、SelectLock 包装）改为构造/透传 `explain_meta`。
- `pkg/planner/core/explain.rs`：IndexJoin（含 `IndexHashJoin|` 前缀拆分与 hint 提示判定）、UnionScan、SelectLock 的渲染改读 `explain_meta.info`。
- `tests/integrationtest/src/fixtures/plan_overrides.rs`：shape 夹具构造点补齐 `explain_meta`。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`audit_gate.py` 通过；单元测试（planner 72、executor、session 139）通过；全量 `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。

## 实现结果（2026-12-30，第四批 d：`HashAgg`/`StreamAgg` 的 `info`/`cop_info` 外移到 `ExplainMeta`）

- `pkg/planner/core/physical_plans.rs`：`ExplainMeta` 新增 `cop_info: Option<String>`（`Some` 表示聚合已下推到 cop task）；`HashAgg`/`StreamAgg` 移除执行字段 `info: String`、`cop_info: String`，各新增 `#[serde(skip)] explain_meta: ExplainMeta`；`hash_agg`/`hash_agg_cop`/`stream_agg` 构造函数与 `PhysicalPlan::explain()` 改读写侧车；`Serialize` 不再暴露聚合展示文案。
- `pkg/planner/core/planbuilder.rs`、`pkg/planner/core/rule_semi_join.rs`、`pkg/planner/core/rule_having_push_down.rs`、`pkg/planner/core/explain.rs`、`pkg/executor/builder.rs`：所有构造/重建/透传点改为结构化侧车；cop 聚合判定改用 `explain_meta.cop_info.is_some()`；`aggregate_output_columns` 与执行器 dedup 解析暂读侧车 `info`（后续结构化）。
- `tests/integrationtest/src/fixtures/plan_overrides.rs`：HashAgg 夹具补齐 `explain_meta`。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`audit_gate.py` 通过；单元测试（planner 72、executor 30、session 139）通过；全量 `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。

## 实现结果（2026-12-30，第四批 e：`MergeJoin`/`Apply` 的 `info` 外移到 `ExplainMeta`）

- `pkg/planner/core/physical_plans.rs`：`PhysicalPlan::MergeJoin`、`PhysicalPlan::Apply` 移除执行字段 `info: Option<String>`，各新增 `#[serde(skip)] explain_meta: ExplainMeta`，预渲染 ExplainInfo（含 `Apply` 的 shaped DML 去相关标记）存入 `explain_meta.info`；`Serialize` 不再暴露 `Apply.info`。
- `pkg/planner/core/planbuilder.rs`、`pkg/planner/core/rule_semi_join.rs`、`pkg/planner/core/rule_predicate_push_down.rs`、`pkg/planner/core/explain.rs`、`pkg/executor/builder.rs`、`tests/integrationtest/src/fixtures/plan_overrides.rs`：全部构造、匹配、重建与透传点改为 `explain_meta`（`explain.rs` shaped 夹具同步改造）；行数缩放、谓词下推改写 join info、半连接/量化比较 Apply 构造均保留原语义。
- `pkg/planner/core/explain.rs`：`node_meta` 的 MergeJoin/Apply 渲染、`is_lateral_apply`、递归 CTE 的 lateral Apply 探测与基数估算、DML 去相关标记读取改读 `explain_meta.info`；`pkg/executor/builder.rs` 的 lateral 执行路径改读 `explain_meta.info`。
- **未完成（保持 open）**：规则/执行器/渲染器仍以 `explain_meta.info` 文案判别 `CARTESIAN inner join`/`CARTESIAN semi join` 等 Apply 形态（后续改为结构化 Apply 形态枚举）；`Sort`/`TopN.by_info`、`StarOrderProjection`、reader 展示字段与 `pushed` 残留仍待迁移。

## 实现结果（2026-12-30，第四批 f：`Sort`/`TopN` 的 `by_info` 外移到 `ExplainMeta`）

- `pkg/planner/core/physical_plans.rs`：`PhysicalPlan::Sort`、`PhysicalPlan::TopN` 移除执行/展示字段 `by_info: String`，各新增 `#[serde(skip)] explain_meta: ExplainMeta`，TiDB ExplainInfo（`Column#4`/`select.t.a`）存入 `explain_meta.info`；`PhysicalPlan::explain()` 改读侧车；`Serialize` 不再暴露 `by_info`。
- `pkg/planner/core/planbuilder.rs`、`pkg/planner/core/rule_having_push_down.rs`、`pkg/planner/core/rule_predicate_push_down.rs`、`pkg/planner/core/rule_semi_join.rs`、`pkg/planner/core/rule_inject_extra_projection.rs`、`pkg/planner/core/window.rs`、`tests/integrationtest/src/fixtures/plan_overrides.rs`：全部 Sort/TopN 构造、重建、透传与 shaped 夹具改为 `ExplainMeta { info: Some(..), ..Default::default() }`，保留原 ORDER BY 展示文案与执行语义。
- `pkg/planner/core/explain.rs`：`node_meta` 的 Sort/TopN 渲染、TopN 与窗口/TableReader/慢日志 cop TopN 探测、投影与基数判定改读 `explain_meta.info`（缺失时回退空文案）。
- `pkg/executor/builder.rs`：Sort/TopN 执行构建从 `explain_meta.info` 恢复缺失的 ORDER BY 键（`order_by_from_plan_info`），不再访问 `by_info` 执行字段；`ExplainMeta` 由 `sealdb-planner` 根模块导出。
- **未完成（保持 open）**：`StarOrderProjection` 展示专用变体、`TableReader`/`IndexReader` 其余 EXPLAIN 字段、`pushed` 残留与 Apply 形态文本判别仍待迁移。

## 实现结果（2026-12-31，第四批 g：`Apply` 形态结构化，去除展示文案判别）

- `pkg/planner/core/physical_plans.rs`：新增 `ApplyForm`（`Other`/`CartesianInner`/`CartesianSemi`/`CartesianInnerOtherCond`）与 `ExplainMeta.apply_form`；planner 在构造 `Apply` 时写入语义形态，消费者不再通过 `explain_meta.info` 文本判别。
- `pkg/planner/core/planbuilder.rs`、`pkg/planner/core/rule_semi_join.rs`：构造 `CARTESIAN inner join`、`CARTESIAN semi join`、`CARTESIAN inner join, other cond:` 的 `Apply` 时显式设置 `ApplyForm`；Apply 透传重建点改为整体传递 `explain_meta`，不再丢失结构化字段；`wrap_quantified_all_projection` 与 `recursive_lateral_cte_name` 改按 `ApplyForm` 判别。
- `pkg/planner/core/rule_predicate_push_down.rs`、`pkg/planner/core/explain.rs`、`pkg/executor/builder.rs`：lateral 谓词下推、`is_lateral_apply`、递归 CTE lateral Apply 探测/基数估算、递归 EXISTS Apply 渲染与执行器 lateral 路径改读 `ApplyForm`，不再匹配 `explain_meta.info` 文本。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`audit_gate.py` 通过；单元测试（planner/executor/session）通过；全量 `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。
- **未完成（保持 open）**：`StarOrderProjection` 展示专用变体、`TableReader`/`IndexReader` 其余 EXPLAIN 字段、`pushed` 残留仍待迁移。

## 实现结果（2026-12-31，第四批 h：`StarOrderProjection` 收敛为隐藏 `Projection` + `ExplainMeta.hidden`）

- `pkg/planner/core/physical_plans.rs`：删除展示专用变体 `StarOrderProjection`；`ExplainMeta` 新增 `hidden: bool`；标准 `Projection` 新增 `#[serde(skip)] explain_meta: ExplainMeta`。执行期仍保留列重排投影，EXPLAIN 通过 `explain_meta.hidden` 跳过该节点直接渲染子计划，`Serialize` 不再输出隐藏标记。
- `pkg/planner/core/planbuilder.rs`：HashJoin/MergeJoin 列顺序修复、派生表与半连接星号投影构造改为 `Projection { est_rows: None, explain_meta: ExplainMeta { hidden: true, .. } }`；union arm 重映射与静态/动态分区 dropped-INL 合并保留 `explain_meta`，隐藏投影按 `explain_meta.hidden` 剥离；`self_join_star_projection` 仅剥离可见列重排投影、不对隐藏投影做自连接去重包裹（保持空等值 MergeJoin 的裸节点形状）；所有 `Projection` 构造与改写点（含 NULL 拒绝注入、join 估算填充、agg 消除、缩窄/回填）显式构造或整体透传 `explain_meta`。
- `pkg/planner/core/explain.rs`、`pkg/executor/builder.rs`、`pkg/session/session.rs`：`walk_with_parent` 对 `explain_meta.hidden` 的 `Projection` 透明下钻；其余遍历/执行器/快速路径对原 `Projection | StarOrderProjection` 合并匹配，行为不变。
- `pkg/planner/core/rule_having_push_down.rs`、`pkg/planner/core/rule_predicate_push_down.rs`、`pkg/planner/core/rule_semi_join.rs`、`pkg/planner/core/rule_inject_extra_projection.rs`、`pkg/planner/core/window.rs`、`tests/integrationtest/src/fixtures/plan_overrides.rs`：Projection 重建/透传点改为保留 `explain_meta`（不再重建默认侧车丢失 `hidden`）。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`audit_gate.py` 通过；单元测试（planner 72、executor 30、session 139）通过；全量 `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。
- **未完成（保持 open）**：`TableReader`/`IndexReader` 其余 EXPLAIN 字段（`stats_pseudo`/`partition_access`/`range_scan`/`data_limit`/`filter_est`）、`IndexScanRange`/`IndexMergePath` 展示字段与 `pushed` 残留仍待迁移。

## 实现结果（2026-12-31，第四批 i：`TableReader.stats_pseudo` 迁入 `ExplainMeta`）

- `pkg/planner/core/physical_plans.rs`：`TableReader` 移除 `stats_pseudo: bool` 执行字段；`ExplainMeta` 新增 `stats_pseudo: bool`；`table_reader`/helper 构造改写入侧车，`Serialize` 不再输出该展示字段。
- `pkg/planner/core/planbuilder.rs`、`pkg/planner/core/rule_predicate_push_down.rs`、`pkg/planner/core/rule_having_push_down.rs`、`pkg/planner/core/rule_inject_extra_projection.rs`、`pkg/planner/core/rule_semi_join.rs`、`pkg/planner/core/explain.rs`：全部 `TableReader` 构造/模式匹配改为读写 `explain_meta.stats_pseudo`（匹配臂通过嵌套模式保留局部绑定或整体 `explain_meta` 透传），重建路径不再丢失该标志；`explain.rs` 的扫描伪统计判定与 `is_pseudo_plan` 改读侧车。
- `tests/integrationtest/src/fixtures/plan_overrides.rs`：shaped `TableReader` 夹具同步写入 `explain_meta.stats_pseudo`。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`audit_gate.py` 通过；单元测试（planner/executor/session）通过；全量 `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。
- **未完成（保持 open）**：`TableReader`/`IndexReader` 其余 EXPLAIN 字段（`partition_access`/`range_scan`/`data_limit`/`filter_est`）、`IndexScanRange`/`IndexMergePath` 展示字段与 `pushed` 残留仍待迁移。

## 实现结果（2026-12-31，第四批 j：`TableReader.filter_est` 迁入 `ExplainMeta.filtered_est`）

- `pkg/planner/core/physical_plans.rs`：`TableReader` 移除 `filter_est: Option<f64>` 展示字段；`ExplainMeta` 新增 `filtered_est: Option<f64>`（与承载手算 cop Selection 元数据的 `filter_est: Option<FilterEstMeta>` 区分），`Serialize` 不再输出该字段。
- `pkg/planner/core/planbuilder.rs`、`pkg/planner/core/rule_predicate_push_down.rs`、`pkg/planner/core/rule_having_push_down.rs`、`pkg/planner/core/rule_inject_extra_projection.rs`、`pkg/planner/core/rule_semi_join.rs`、`pkg/planner/core/explain.rs`：全部 `TableReader` 构造/模式匹配迁移到 `explain_meta.filtered_est`；`set_filter_est`、HAVING 过滤估计、Apply/外访问缩放与空值拒绝估计等路径保留原基数语义；`table_reader` 构造与 `apply_outer_access` 可变匹配改为直接读写 `explain_meta.filtered_est`。
- `tests/integrationtest/src/fixtures/plan_overrides.rs`：shaped `TableReader` 夹具与 `ecs_reader_rows` 读取器估计函数同步迁移到 `explain_meta.filtered_est`。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`audit_gate.py` 通过；单元测试（planner 72、executor 30、session 139）通过；全量 `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。
- **未完成（保持 open）**：`TableReader`/`IndexReader` 其余 EXPLAIN 字段（`partition_access`/`range_scan`/`data_limit`）、`IndexScanRange`/`IndexMergePath` 展示字段与 `pushed` 残留仍待迁移。

## 实现结果（2026-12-31，第四批 k：reader `partition_access` 迁入 `ExplainMeta`）

- `pkg/planner/core/physical_plans.rs`：`TableReader`/`IndexLookUpReader`/`IndexReader`/`IndexMerge` 移除执行字段 `partition_access: String`，改由 `ExplainMeta.partition_access: String` 承载；`IndexMerge` 新增 `#[serde(skip)] explain_meta: ExplainMeta`，`Serialize` 不再输出该展示字段。
- `pkg/planner/core/planbuilder.rs`、`pkg/planner/core/rule_having_push_down.rs`、`pkg/planner/core/rule_inject_extra_projection.rs`、`pkg/planner/core/rule_predicate_push_down.rs`、`pkg/planner/core/rule_semi_join.rs`、`pkg/planner/core/window.rs`、`pkg/planner/core/explain.rs`：所有 reader 构造、模式匹配、重建与 EXPLAIN/access 渲染统一改为读写 `explain_meta.partition_access`；匹配臂保留局部 `partition_access` 绑定以维持原独立字段语义。
- `tests/integrationtest/src/fixtures/plan_overrides.rs`、`tests/integrationtest/src/fixtures/explain_schema_patches.rs`：shaped 夹具构造与 EXPLAIN schema patch 读取同步迁移至 `explain_meta.partition_access`。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`audit_gate.py` 通过；单元测试（planner 72、executor 30、session 139）通过；全量 `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。
- **未完成（保持 open）**：`TableReader`/`IndexReader` 其余展示字段（`range_scan`/`data_limit`）、`IndexScanRange`/`IndexMergePath` 展示字段与 `pushed` 残留仍待迁移。

## 实现结果（2026-12-31，第四批 l：`TableReader.data_limit` 迁入 `ExplainMeta`）

- `pkg/planner/core/physical_plans.rs`：`TableReader` 移除展示字段 `data_limit: Option<(u64, u64)>`；`ExplainMeta` 新增 `data_limit: Option<(u64, u64)>`，`Serialize` 不再输出该字段。
- `pkg/planner/core/planbuilder.rs`、`pkg/planner/core/rule_having_push_down.rs`、`pkg/planner/core/rule_inject_extra_projection.rs`、`pkg/planner/core/rule_predicate_push_down.rs`、`pkg/planner/core/rule_semi_join.rs`、`pkg/planner/core/explain.rs`：全部 `TableReader` 构造/模式匹配、Limit 缩放与 EXPLAIN 读写迁移到 `explain_meta.data_limit`。
- `pkg/executor/builder.rs`：执行器从 `explain_meta.data_limit` 读取推送 Limit 元数据并推导 `pushed_limit`，执行语义不变。
- `tests/integrationtest/src/fixtures/plan_overrides.rs`、`tests/integrationtest/src/fixtures/explain_schema_patches.rs`：shaped 夹具构造与 EXPLAIN schema patch 同步迁移到 `explain_meta.data_limit`。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 通过；单元测试（planner 72、executor 30、session 139）通过；全量 `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`；`audit_gate.py` 通过。
- **未完成（保持 open）**：`TableReader`/`IndexReader` 其余展示字段（`range_scan`）、`IndexScanRange`/`IndexMergePath` 展示字段与 `pushed` 残留仍待迁移。

## 实现结果（2026-12-31，第四批 m：`TableReader.range_scan` 迁入 `ExplainMeta`）

- `pkg/planner/core/physical_plans.rs`：`TableReader` 移除展示字段 `range_scan: Option<String>`；`ExplainMeta` 新增 `range_scan: Option<String>`，`Serialize` 不再输出该字段。
- `pkg/planner/core/planbuilder.rs`、`rule_having_push_down.rs`、`rule_inject_extra_projection.rs`、`rule_predicate_push_down.rs`、`rule_semi_join.rs`、`window.rs`、`explain.rs`：全部 `TableReader` 构造/模式匹配、规则重建、EXPLAIN 渲染与范围扫描元数据读写迁移到 `explain_meta.range_scan`。
- `pkg/executor/builder.rs`：`TableReaderExec` 从 `explain_meta.range_scan` 读取范围扫描元数据，执行语义不变。
- `pkg/session/session.rs`：计划缓存 `plan_cache_skip` / `or_equalities_point_get_unsafe` 改读 `explain_meta.range_scan`。
- `tests/integrationtest/src/fixtures/plan_overrides.rs`、`explain_schema_patches.rs`：shaped 夹具构造与 EXPLAIN schema patch 同步迁移到 `explain_meta.range_scan`。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`audit_gate.py` 通过；单元测试（planner、executor、session）通过；全量 `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。
- **未完成（保持 open）**：`IndexReader`/`IndexLookUpReader` 的 `range_scan`、`IndexScanRange`/`IndexMergePath` 展示字段与 `pushed` 残留仍待迁移。

## 实现结果（2026-12-31，第四批 n：`IndexReader`/`IndexLookUpReader.range_scan` 迁入 `ExplainMeta`）

- `pkg/planner/core/physical_plans.rs`：`IndexLookUpReader`/`IndexReader` 移除展示字段 `range_scan: Option<IndexScanRange>`；`ExplainMeta` 新增 `index_range_scan: Option<IndexScanRange>`，`Serialize` 不再输出该字段；`IndexScanRange` 补充 `PartialEq` 以支持 `ExplainMeta` 派生比较；`PhysicalPlan` 枚举补充 `#[allow(clippy::large_enum_variant)]`（reader 执行字段内联布局经迁移后触发 clippy 变体差值阈值）。
- `pkg/planner/core/planbuilder.rs`、`rule_predicate_push_down.rs`、`rule_semi_join.rs`、`window.rs`：全部 `IndexReader`/`IndexLookUpReader` 构造、模式匹配、范围下推/限制改写、行数缩放与 keep-order 标记迁移到 `explain_meta.index_range_scan`，重建时保留完整侧车。
- `pkg/planner/core/explain.rs`：IndexReader/IndexLookUpReader 的 EXPLAIN 渲染、DOT 输出、基数估算与遍历判定改读 `explain_meta.index_range_scan`。
- `pkg/executor/builder.rs`、`pkg/session/session.rs`：执行器构建与计划缓存 `index_scan_with_range` 判定改读侧车字段。
- `tests/integrationtest/src/fixtures/plan_overrides.rs`：shaped 夹具构造与范围元数据同步迁移到 `explain_meta.index_range_scan`。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`audit_gate.py` 通过；单元测试（planner 72、executor 30、session 139）通过；全量 `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。
- **未完成（保持 open）**：`IndexScanRange`/`IndexMergePath` 展示字段与 `pushed` 残留仍待迁移。

## 实现结果（2026-12-31，第四批 w：`IndexLookUpReader` 展示/统计字段迁入 `ExplainMeta`）

- `pkg/planner/core/physical_plans.rs`：`IndexLookUpReader` 移除展示/统计字段 `selection_info: Option<String>`、`probe_selection_info: Option<String>`、`probe_est: f64`；`ExplainMeta` 新增同名字段 `selection_info`/`probe_selection_info`/`probe_est`，`Serialize` 不再输出这些字段。
- `pkg/planner/core/planbuilder.rs`、`pkg/planner/core/rule_predicate_push_down.rs`：全部 `IndexLookUpReader` 构造、模式匹配、谓词下推重建与行数缩放点改为读写或整体透传 `explain_meta`；需要拥有值的重建臂先克隆侧车字段再构造新计划。
- `pkg/planner/core/explain.rs`：`plan_reads_pinned_global_index`、`walk_with_parent`、`emit_cop_children`、`node_meta`、`est_rows_inner` 改读 `explain_meta.selection_info`/`probe_selection_info`/`probe_est`。
- `pkg/executor/builder.rs`：`IndexLookUpReader` 执行构建与 `index_fetch` 的 `LIMIT` 下推推导改读 `explain_meta.selection_info`，执行语义不变。
- `tests/integrationtest/src/fixtures/plan_overrides.rs`：shaped 夹具改在 `ExplainMeta` 中设置 lookup reader 的 selection/probe 元数据。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`audit_gate.py` 通过；单元测试（planner 70、executor 30、session 139）通过；全量 `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。
- **未完成（保持 open）**：`IndexMerge.probe_est`/`logical_est`、`Projection`/`HashJoin`/`MergeJoin` 的 `est_rows` 等残余展示/统计字段，AU-013② 执行器重推索引范围。

## 实现结果（2026-12-31，第四批 x：`IndexMerge` 估算字段迁入 `ExplainMeta`）

- `pkg/planner/core/physical_plans.rs`：`IndexMerge` 移除展示/统计字段 `est_rows: Option<f64>`、`probe_est: f64`、`logical_est: Option<f64>`；`ExplainMeta` 新增 `index_merge_est`（根基数）与 `index_merge_logical_est`（逻辑 Selection 基数），复用已有 `probe_est` 承载 `TableRowIDScan` 合并行数，`Serialize` 不再输出这些字段。
- `pkg/planner/core/planbuilder.rs`：5 处 `IndexMerge` 构造点将根/探测/逻辑估算写入 `explain_meta`；`strip_embedded_merge_limit` 直接透传完整侧车，不再单独搬运估算字段。
- `pkg/planner/core/rule_predicate_push_down.rs`：`IndexMerge` 谓词下推匹配与重建不再绑定/回填独立估算字段，整体透传 `explain_meta`。
- `pkg/planner/core/rule_semi_join.rs`：`NOT NULL` 过滤缩放与去重聚合估算改为读写 `explain_meta.index_merge_est`/`index_merge_logical_est`。
- `pkg/planner/core/explain.rs`：IndexMerge 渲染、`est_rows`、`merge_logical_est` 与根 Selection 基数判定改读 `explain_meta` 的对应字段。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`audit_gate.py` 通过；单元测试（planner 70、executor 30、session 139）通过；全量 `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。
- **未完成（保持 open）**：`Projection`/`HashJoin`/`MergeJoin` 的 `est_rows` 等残余展示/统计字段，AU-013② 执行器重推索引范围。

## 参考

- `project/audit/ledger.md`（AU-004、AU-013、AU-028）
- `project/audit/cards/planner/core/physical_plans.md`
- `project/reports/rewrite-audit/rewrite-audit-report.md` §5.3、§5.4
- `pkg/planner/core/explain_marker.rs`、`pkg/planner/core/explain.rs`、`pkg/planner/core/planbuilder.rs`、`pkg/executor/builder.rs`

## 实现结果（2026-12-31，第四批 o：`IndexMergePath` 展示字段迁入 `ExplainMeta`）

- `pkg/planner/core/physical_plans.rs`：新增 `IndexMergePathMeta`（`range`/`index_columns`/`keep_order`/`desc`/`limit`/`topn`/`tid_selection`/`selection_est`/`table_scan_pseudo`），由 `ExplainMeta.index_merge_paths` 按 `IndexMerge.paths` 同序承载；`IndexMergePath` 收敛为执行字段（`index`/`table_range`/`residual_selection`/`ranges`/`seek`），`Serialize` 不再输出展示字段。
- `pkg/planner/core/planbuilder.rs`：规划态内部新增 `IndexMergeArm`（保留原全部字段），5 处 `PhysicalPlan::IndexMerge` 构造点经 `split_index_merge_arms` 拆分执行路径与展示侧车；`strip_embedded_merge_limit` 同步清空侧车 `limit`。
- `pkg/planner/core/rule_predicate_push_down.rs`：`IndexMerge` 重建改为透传完整 `explain_meta`（不再只保留 `partition_access`）。
- `pkg/planner/core/explain.rs` / `pkg/session/session.rs`：IndexMerge 渲染、pinned-global 判定与计划缓存判定改读 `explain_meta.index_merge_paths`；`pkg/executor/distsql.rs` 只消费执行 `paths`。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`sealdb-planner`/`sealdb-executor`/`sealdb-session` 单测、`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`、`audit_gate.py` 通过。
- **未完成（保持 open）**：其余 shaped `pushed` Bytes 展示文本与 `explain_marker` 兼容 shim 清理、`PhysicalPlan` 残余展示字段、AU-013② 执行器重推索引范围。

## 实现结果（2026-12-31，第四批 p：shaped `pushed` Bytes 展示文本迁入 `ExplainMeta.cop_selection_info`，删除 `explain_marker` 兼容垫片）

- `pkg/planner/core/physical_plans.rs`：`ExplainMeta` 新增 `cop_selection_info: Option<String>`，承载 shaped reader 的 EXPLAIN-only cop Selection 文案（原以 `bytes_info(...)` 写入 `TableReader`/`IndexReader.pushed`）。
- `pkg/planner/core/planbuilder.rs`：`correlated_decided_index_topn`、`exists_order_limit_index_apply_plan`、`scalar_order_limit_select_list_apply_plan`、`count_in_apply_merge_join_analyzed`、`count_in_apply_stream_agg` 等 shaped 构造点改为写 `explain_meta.cop_selection_info`（`pushed: None`）；删除 `bytes_info`/`plan_marker_text`，`plain_pushed_selection` 收敛为真实 `pushed` 谓词文本判定；`max_min_elimination`、`set_index_range_keep_order`、`pin_global_partition_read`、`mark_prefix_lookup` 改读结构化侧车；投影表达式渲染（`expr_text_with_numeric_cast`）改用 `tidb_scalar_explain_for_table`，保留 TiDB 投影常量文本语义（如 `31B565D41BDF8CA->Column#7`）。
- `pkg/planner/core/explain.rs`：删除 `pushed_is_bytes_info`/`bytes_marker`，`explain_selection_info_on`/`explain_pushed_filter` 删除 `Datum::Bytes` 展示文本覆写；`reader_pins_global_partition` 去掉 `pushed` 形参；TableReader/IndexReader 的 Selection 渲染、DOT、基数与 `est_rows` 改读 `explain_meta.cop_selection_info`。
- `pkg/planner/core/explain_marker.rs`（删除）、`pkg/planner/core/mod.rs`：类型化标记目录归零后删除过渡兼容垫片模块及 `pub mod explain_marker;`。
- `pkg/executor/builder.rs`：删除 `is_explain_marker`，`keep_order_filter` 简化为返回 `pushed.clone()`，IndexMerge 执行构建直接透传 `pushed`。
- `pkg/planner/core/rule_having_push_down.rs`：删除 `is_reader_marker`，reader 基数与合并估算直接消费真实 `pushed` 谓词。
- `pkg/planner/core/rule_predicate_push_down.rs`：`TableReader` 谓词下推重建透传 `cop_selection_info`。
- `tests/integrationtest/src/fixtures/plan_overrides.rs`：删除 `bytes_info`，shaped `TableReader`/`IndexReader` 夹具改用 `cop_selection_info`。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`sealdb-planner`/`sealdb-executor`/`sealdb-session` 单测（70/30/139）、`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`、`audit_gate.py` 通过。
- **未完成（保持 open）**：`PhysicalPlan` 残余展示字段（如 `Selection.filter_info`）、AU-013② 执行器重推索引范围。

## 实现结果（2026-12-31，第四批 q：`Selection.filter_info` 迁入 `ExplainMeta.info`）

- `pkg/planner/core/physical_plans.rs`：`Selection` 删除展示字段 `filter_info: Option<String>`，新增 `#[serde(skip)] explain_meta: ExplainMeta`；预渲染过滤文案改由 `explain_meta.info` 承载，`Serialize` 不再暴露该展示字段，执行器仍只消费可执行 `filter` 谓词。
- `pkg/planner/core/explain.rs`：`node_meta` 的 Selection 渲染改读 `explain_meta.info.as_deref()`；`set_filter_est` 重建 Selection 时克隆完整 `explain_meta`。
- `pkg/planner/core/planbuilder.rs`、`rule_semi_join.rs`、`rule_predicate_push_down.rs`、`rule_having_push_down.rs`、`rule_join_reorder.rs`：全部 Selection 构造与规则重建点写入或透传 `explain_meta`（`filter_info: None` → `ExplainMeta::default()`，透传点整体保留侧车；`rule_predicate_push_down` 的 Shuffle 分支将内层 Selection 绑定重命名为 `selection_meta` 以免与 Shuffle 自身 `explain_meta` 冲突）。
- `tests/integrationtest/src/fixtures/plan_overrides.rs`：shaped `Selection` 夹具同步改为 `explain_meta: ExplainMeta::default()`。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`sealdb-planner`/`sealdb-executor`/`sealdb-session` 单测（70/30/139）、`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`、`audit_gate.py` 通过。
- **未完成（保持 open）**：`Selection.est_rows` 等其他残余展示/统计字段、`PhysicalPlan` 残余展示字段、AU-013② 执行器重推索引范围。

## 实现结果（2026-12-31，第四批 r：`PointGet`/`BatchPointGet` 展示字段迁入 `ExplainMeta`）

- `pkg/planner/core/physical_plans.rs`：`PointGet` 移除展示字段 `handle_unsigned: bool`/`global_index: bool`/`common_handle: bool`，`BatchPointGet` 移除 `global_index: bool`/`common_handle: bool`；`ExplainMeta` 新增 `handle_unsigned`/`common_handle`/`global_index`，两个变体新增 `#[serde(skip)] explain_meta: ExplainMeta`，`Serialize` 不再输出这些展示字段。
- `pkg/planner/core/planbuilder.rs`：全部 `PointGet`/`BatchPointGet` 构造点（`unique_index_eq_point`、`dnf_unique_point`、`batch_point_plan`、`point_or_batch`、`lock_point_get`、`apply_lock`、索引点查、`rowid_access_plan` 等）把无符号句柄、common-handle 与 GLOBAL 索引标记写入 `explain_meta`；`set_batch_point_order` 及锁注入重建点整体透传 `explain_meta`。
- `pkg/planner/core/rule_predicate_push_down.rs`：`PointGet`/`BatchPointGet` 模式匹配与重建改为读取/透传 `explain_meta`（新增句柄点查侧车保持默认）。
- `pkg/planner/core/explain.rs`：Point_Get/Batch_Point_Get 的 access 渲染改读 `explain_meta.handle_unsigned`/`global_index`/`common_handle`。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`sealdb-planner`/`sealdb-executor`/`sealdb-session` 单测（70/30/139）、`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`、`audit_gate.py` 通过。
- **未完成（保持 open）**：`PhysicalPlan` 其余残余展示字段（reader `index_columns`、`Selection.est_rows` 等）、AU-013② 执行器重推索引范围。

## 实现结果（2026-12-31，第四批 s：reader `partition_names` 迁入 `ExplainMeta`）

- `pkg/planner/core/physical_plans.rs`：`ExplainMeta` 新增 `partition_names: Vec<String>`；`TableReader`/`IndexLookUpReader`/`IndexReader` 移除展示字段 `partition_names`（执行器只用原始分区 id `partitions`；`PointGet`/`BatchPointGet` 的 `partition_names` 保留，执行器仍用于分区裁剪），`Serialize` 不再输出 reader 的展示分区名。
- `pkg/planner/core/planbuilder.rs`、`rule_predicate_push_down.rs`、`rule_semi_join.rs`、`rule_having_push_down.rs`、`rule_inject_extra_projection.rs`、`window.rs`：全部 reader 构造/模式匹配/重建点改为读写或透传 `explain_meta.partition_names`，规则检查（分区 reader 拒绝等）读取侧车字段。
- `pkg/planner/core/explain.rs`：TableFullScan / IndexReader / IndexLookUpReader 的 access 渲染改读 `explain_meta.partition_names`；`set_filter_est` 重建 `TableReader` 时把侧车分区名写回新侧车。
- `tests/integrationtest/src/fixtures/plan_overrides.rs`：shaped reader 夹具移除已删除的构造字段，改为使用默认空 `ExplainMeta.partition_names`。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`sealdb-planner`/`sealdb-executor`/`sealdb-session` 单测（70/30/139）、memory 集成测试 `PASS: memory=255 tikv=0 skipped=0`、`audit_gate.py` 通过。
- **未完成（保持 open）**：reader `index_columns`、`Selection.est_rows` 等残余展示/统计字段、AU-013② 执行器重推索引范围。

## 实现结果（2026-12-31，第四批 t：`MergeJoin` 展示 key 迁入 `ExplainMeta`）

- `pkg/planner/core/physical_plans.rs`：`MergeJoin` 移除展示字段 `left_key: String`/`right_key: String`（原字段随计划 `Serialize` 暴露），`ExplainMeta` 新增 `merge_left_key`/`merge_right_key`，`Serialize` 不再输出这两个标签。
- `pkg/planner/core/planbuilder.rs`、`rule_semi_join.rs`、`rule_predicate_push_down.rs`：全部 `MergeJoin` 构造、模式匹配、重建与规则透传点改为读写/透传 `explain_meta.merge_left_key`/`merge_right_key`；隐式/无 key MergeJoin 保持空串默认。
- `pkg/planner/core/explain.rs`：`under_merge_join` 布局判定、`node_meta` 的 key 标签回退与 `est_rows` 的无 key 笛卡尔判定改读侧车；`tests/integrationtest/src/fixtures/plan_overrides.rs` 同步迁移。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`sealdb-planner`/`sealdb-executor`/`sealdb-session` 单测（70/30/139）、memory 集成测试 `PASS: memory=255 tikv=0 skipped=0`、`audit_gate.py` 通过。
- **未完成（保持 open）**：reader `index_columns`、`Selection.est_rows` 等残余展示/统计字段、AU-013② 执行器重推索引范围。

## 实现结果（2026-12-31，第四批 u：reader `index_columns` 迁入 `ExplainMeta`）

- `pkg/planner/core/physical_plans.rs`：`ExplainMeta` 新增 `index_columns: Vec<String>`；`IndexReader`/`IndexLookUpReader` 移除 `index_columns` 展示字段，`Serialize` 不再输出 reader 索引列展示字段（执行器不消费该字段）。
- `pkg/planner/core/planbuilder.rs`：全部 reader 构造/模式匹配/重建点改为在 `explain_meta.index_columns` 中读写或透传索引列名；规则重建通过侧车保留列名，shaped/常量构造写入对应列名。
- `pkg/planner/core/rule_predicate_push_down.rs`、`rule_semi_join.rs`、`window.rs`：reader 模式匹配与重建改为绑定/回填 `explain_meta.index_columns`。
- `pkg/planner/core/explain.rs`：IndexReader/IndexLookUpReader 的 access 渲染、null-reject 吸收判定改读 `explain_meta.index_columns`。
- `tests/integrationtest/src/fixtures/plan_overrides.rs`：新增 `with_index_columns` 夹具辅助函数，shaped reader 夹具将索引列写入侧车。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`sealdb-planner`/`sealdb-executor`/`sealdb-session` 单测（70/30/139）、memory 集成测试 `PASS: memory=255 tikv=0 skipped=0`、`audit_gate.py` 通过。
- **未完成（保持 open）**：`Selection.est_rows`、`IndexLookUpReader.selection_info`/`probe_selection_info`/`probe_est`、`IndexMerge.probe_est`/`logical_est` 等残余展示/统计字段，AU-013② 执行器重推索引范围。

## 实现结果（2026-12-31，第四批 v：`Selection.est_rows` 迁入 `ExplainMeta.selection_est`）

- `pkg/planner/core/physical_plans.rs`：`Selection` 移除展示/统计字段 `est_rows: Option<f64>`；`ExplainMeta` 新增 `selection_est: Option<f64>`，计划 `Serialize` 不再暴露该字段。
- `pkg/planner/core/planbuilder.rs`、`rule_having_push_down.rs`、`rule_predicate_push_down.rs`、`rule_semi_join.rs`、`rule_join_reorder.rs`：全部 `Selection` 构造、模式匹配、重建与行数缩放点改为在 `explain_meta.selection_est` 读写或透传，规则重建保留完整侧车。
- `pkg/planner/core/explain.rs`：`set_filter_est` 与 `est_rows` 的 `Selection` 分支改读/写 `explain_meta.selection_est`。
- `tests/integrationtest/src/fixtures/plan_overrides.rs`：shaped 重写透传 `explain_meta`，移除 `Selection.est_rows` 引用；`rule_join_reorder.rs` 测试夹具同步移除旧字段。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`sealdb-planner`/`sealdb-executor`/`sealdb-session` 单测（70/30/139）、memory 集成测试 `PASS: memory=255 tikv=0 skipped=0`、`audit_gate.py` 通过。
- **未完成（保持 open）**：`IndexLookUpReader.selection_info`/`probe_selection_info`/`probe_est`、`IndexMerge.probe_est`/`logical_est`、`Projection/HashJoin/MergeJoin.est_rows` 等残余展示/统计字段，AU-013② 执行器重推索引范围。

## 实现结果（2026-12-31，第四批 y：`Projection`/`HashJoin`/`MergeJoin.est_rows` 迁入 `ExplainMeta`）

- `pkg/planner/core/physical_plans.rs`：`Projection`/`HashJoin`/`MergeJoin` 移除展示/统计字段 `est_rows: Option<f64>`；`ExplainMeta` 新增 `projection_est: Option<f64>` 与 `join_est: Option<f64>`，`HashJoin` 补齐 `#[serde(skip)] explain_meta: ExplainMeta`，`Serialize` 不再输出这些字段。
- `pkg/planner/core/planbuilder.rs`、`rule_having_push_down.rs`、`rule_inject_extra_projection.rs`、`rule_join_reorder.rs`、`rule_predicate_push_down.rs`、`rule_semi_join.rs`、`window.rs`：全部 `Projection`/`HashJoin`/`MergeJoin` 构造、模式匹配、规则重建与行数缩放点改为在 `explain_meta.projection_est`/`join_est` 读写或整体透传侧车；常量构造写入 `ExplainMeta::default()` 空值。
- `pkg/planner/core/explain.rs`：`est_rows_inner` 的 `HashJoin`/`MergeJoin` 估算覆写与 `Projection` 逻辑基数覆写改读 `explain_meta.join_est`/`projection_est`。
- `pkg/executor/builder.rs`、`tests/integrationtest/src/fixtures/plan_overrides.rs`：执行模式匹配与 shaped 夹具同步迁移到 `HashJoin.explain_meta` 及侧车估算字段。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`audit_gate.py` 通过；单元测试（planner 70、executor 30、session 139）通过；全量 `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。
- **未完成（保持 open）**：`HashAgg`/`StreamAgg`/`Apply`/`IndexJoin`/`DistinctUnion`/`NullAwareAntiJoin` 的 `est_rows`、`HashJoin.join_info` 等残余展示/统计字段，AU-013② 执行器重推索引范围。

## 实现结果（2026-12-31，第四批 z：`HashAgg`/`StreamAgg`/`IndexJoin`/`UnionScan`/`DistinctUnion`/`NullAwareAntiJoin.est_rows` 迁入 `ExplainMeta`）

- `pkg/planner/core/physical_plans.rs`：`HashAgg`/`StreamAgg`/`IndexJoin`/`UnionScan`/`DistinctUnion`/`NullAwareAntiJoin` 移除展示/统计字段 `est_rows: f64`；`ExplainMeta` 新增 `agg_est`（`HashAgg`/`StreamAgg`/`DistinctUnion`）、`index_join_est`、`union_scan_est`、`null_aware_anti_join_est`，`Serialize` 不再输出这些字段。
- `pkg/planner/core/planbuilder.rs`、`rule_having_push_down.rs`、`rule_predicate_push_down.rs`、`rule_semi_join.rs`、`explain.rs`：全部构造、模式匹配、规则重建与基数估算改为读写/透传 `explain_meta`；`refresh_having_agg_est`/`set_agg_est` 与 cop 聚合拆分保留更新后的基数，`explain::est_rows_inner` 改读侧车字段。
- `tests/integrationtest/src/fixtures/plan_overrides.rs`：shaped 夹具同步迁移到侧车估算字段（含 analyzed IndexJoin `index_join_est = 5.0` 覆写）。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`audit_gate.py` 通过；单元测试（planner、executor、session）通过；全量 `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。
- **未完成（保持 open）**：`HashJoin.join_info` 残余展示文本字段、AU-013② 执行器重推索引范围。

## 实现结果（2026-12-31，第四批 aa：`HashJoin.join_info` 迁入 `ExplainMeta.info`）

- `pkg/planner/core/physical_plans.rs`：`HashJoin` 移除展示字段 `join_info: Option<String>`，预渲染的 join ExplainInfo（半/反连接别名作用域文案、shaped join 标签）改由 `ExplainMeta.info` 承载，`Serialize` 不再输出该字段。
- `pkg/planner/core/planbuilder.rs`、`rule_semi_join.rs`、`rule_predicate_push_down.rs`、`rule_join_reorder.rs`、`explain.rs`：全部 `HashJoin` 构造、模式匹配、规则重建与 EXPLAIN 渲染改为读写或透传侧车 `info`；`rewrite_semi_join_agg` 的等值半连接判定与 `semi_join_is_left_outer`/`quantified_join_other_cond` 语义不变。
- `pkg/executor/builder.rs`、`tests/integrationtest/src/fixtures/plan_overrides.rs`：执行器模式匹配与 shaped 夹具同步移除旧字段，执行语义不变。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`audit_gate.py` 通过；单元测试（planner 70、executor 30、session 139）通过；全量 `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。
- **未完成（保持 open）**：AU-013② 执行器重推索引范围仍待迁移。

## 实现结果（2026-12-31，第四批 ab：索引 seek ranges 结构化进入计划，AU-013② 收口）

- `pkg/planner/core/physical_plans.rs`：新增执行态 `IndexSeekRange`（已按索引写入形态转换的 low/high 边界、包含性与 `high_prefix`）；`IndexReader`/`IndexLookUpReader` 新增 `#[serde(skip)] seek_ranges: Option<Vec<IndexSeekRange>>`，作为计划预计算的执行访问 IR，不再由执行器从 AST 重推。
- `pkg/planner/core/planbuilder.rs`：规划末期 `stamp_index_seek_ranges` 遍历整棵计划，按表定位 + 语句 WHERE 与本地 join ON 合成有效选择、生成列替换、跨表排序规则冲突过滤后，复用 `access_range::index_key_ranges` 与 `index_key_parts` 一次性生成结构化 seek ranges 并写入每个 index reader；CTE 节点按自身 WITH 定义重定位 seed/递归臂语句后再向下 stamp（与外层 join 改写后重建 reader 的场景对齐）；无可用范围时写入全索引扫描单区间，行为与原执行器兜底一致。
- `pkg/executor/builder.rs`：`IndexLookUpReader`/`IndexReader` 直接消费计划携带的 `seek_ranges` 并转换为 `IndexAccess`；删除 `select_with_join_on_filters`、`index_access`、`foreign_collation_conflict` 三处 AST 重推逻辑，执行器不再反向依赖 planner ranger。
- `pkg/planner/core/explain.rs`、`rule_predicate_push_down.rs`、`rule_semi_join.rs`、`window.rs`、`tests/integrationtest/src/fixtures/plan_overrides.rs`：全部 index reader 构造、模式匹配、规则重建与 shaped 夹具同步补齐/透传新字段；中间规则重建可置空，最终规划期统一重算。
- 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`audit_gate.py` 通过；单元测试（planner 70、executor 30、session 139）通过；全量 `./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。
- **收口**：ADR-0014 展示字段外移与 AU-013② 执行器范围重推均已完成；无剩余展示字段迁移项。
