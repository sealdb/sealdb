# 审计卡：pkg/planner/core/rule_predicate_push_down.rs

- **包/层级**：T1 · `sealdb-planner`（core）
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读，Phase 2 / Wave 1）
- **抽样依据**：文件大小（5,310 行）、风险信号（1 个 ≥300 行函数、1 处 `SEALDB_*`）
- **关联账本**：AU-007, AU-010

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/planner/core/rule_predicate_push_down.go` | `pkg/planner/core/rule_predicate_push_down.rs`（5,310 行） |
| 行数（非测试） | — | 5,310 |
| 关键类型 | `LogicalPlan`、`LogicalSelection`、`PushDown` 接口方法 | `PhysicalPlan`、`JoinType`、`ExprNode` |
| 关键函数 | `PushDown` 遍历算子（Filter → Join/Union/Agg/Projection/Scan），各算子 `PredicatePushDown` | `predicate_push_down` :14、`predicate_push_down_with_aliases` :28、`push_into`（内部长函数）、`eq_column_consts` :71、`eq_key_consts` :85、`cop_pushable`、`references_virtual_column` |
| 调用链 | `logical optimizer → rule_predicate_push_down.PushDown(plan) → 递归各算子` | `planbuilder → predicate_push_down_with_aliases(plan, filter, is, current_db, aliases) → push_into(...)` |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| 数据结构 | 逻辑计划树 + `Selection` 节点 | 直接操作 `PhysicalPlan`（`Selection` / `TableReader` / `IndexLookUp` / Join 等） | S1/S2 | 与整体 RBO/直接物理计划一致 |
| 主流程 | 按算子类型递归下推；Join 依据 outer/inner 语义分侧；保留残余条件 | `push_into` 递归；支持 `mysql.opt_rule_blacklist('predicate_push_down')` 禁用（`blacklist::opt_rule_disabled` :40）与 TiDB 对齐 | S0/S1 | blacklist 行为是忠实移植点 |
| cop 下推判定 | TiKV `infer_pushdown.go` 支持函数表 + `VIRTUAL` 生成列限制 + `CanPushDown` | `cop_pushable`：黑名单（`from_base64`/`to_base64`、二进制字符集 regexp、INET 族、`greatest`/`least`/`interval`/`truncate`/`timestampdiff`、`tidb_shard`、`Case`）+ `references_virtual_column` | S2 | 采用**静态函数名单**而非读 TiKV 能力表；覆盖面是 TiKV 支持集的子集（安全方向：多留 root Selection），但名单硬编码可能与 TiKV 版本脱节 |
| 错误分支 | 不可下推即保留下推失败路径 | `Option`/布尔判定回退 | S1 | — |
| 边界语义 | outer join 内侧过滤保留、NULL 语义、别名解析 | 注释明确：`outer-join inner-side filters stay residual`；别名映射读取正确表列类型（`predicate_push_down_with_aliases`） | S1 | — |
| 算法复杂度 | 计划树遍历 + 每节点条件分区 | 递归遍历 + CNF 拆分 | S1 | — |

### 2.1 关键信号核实（E1）

- `SEALDB_PPD_DEBUG` :1446：仅调试打印（P3）。
- `SEALDB_NO_COPEXT` :2530：**行为型开关**，设置后把 `greatest/least/interval/truncate/timestampdiff` 也视为可下推（跳过黑名单），改变 cop DAG 形态与计划（见 AU-010）。
- `cop_pushable` / `references_virtual_column` 中的函数名单是对 TiKV 推送能力的手工镜像（E1 直接可见，短名单）。

## 3. 性能设计评述（非语言本身）

- **算法/数据结构**：与 TiDB 同类的递归谓词下推；但 `PhysicalPlan` 直接承载，省去逻辑规则阶段的类型推导与多次规则轮转。
- **执行模型**：`cop_pushable` 把可下推条件压到 `TableReader`/`IndexLookUp`/`IndexReader`（对应 cop Selection）；残余留 root `Selection`。下推覆盖面决定 cop DAG 高度与 TiKV 侧过滤量。
- **资源与退化风险**：静态名单可能少推某些 TiDB 可推函数 → 更多行回传 TiDB 层过滤（性能损失但语义正确）；`SEALDB_NO_COPEXT` 反向放宽可能导致 TiKV 不支持的函数被下推（若 TiKV 不支持会报错/行为偏差）——仅在调试时使用，默认关闭。
- **实测证据**：待 Phase 4 对比 `EXPLAIN` DAG 与 Cop 调用数。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| `cop_pushable` 以静态函数名单/字符串匹配近似 TiKV 能力表，非按 TiKV `infer_pushdown` 机制同步 | `rule_predicate_push_down.rs` `cop_pushable`（约 :2500-2555） | S2 / D4,D6 | P2 | E1 |
| 行为型 env 开关 `SEALDB_NO_COPEXT` 放宽 cop 下推黑名单 | `rule_predicate_push_down.rs:2530` | S2 / D8,D6 | P2 | E1 |
| `SEALDB_PPD_DEBUG` 调试打印位于下推路径 | `rule_predicate_push_down.rs:1446` | S1 / D11,D7 | P3 | E1 |

## 5. 结论

- **模块结论**：`simplified`
- **置信度**：中（入口、blacklist、`cop_pushable` 关键逻辑、env 开关已 E1 精读；5,310 行中 join/union/agg 下推分支未逐行核对）
- **未覆盖分支 / 下一步**：
  1. 核对 `push_into` 对 JOIN（inner/left/right/anti-semi）、Union、Agg、Window、Projection 的下推覆盖与 TiDB `rule_predicate_push_down.go` 的逐算子差异。
  2. 列出 `cop_pushable` 与 TiKV `infer_pushdown.go` 支持函数集的精确差集。

## 6. 修复记录（2026-12-30，AU-007 / AU-010）

- 已删除下推路径的 `SEALDB_PPD_DEBUG` 调试打印与 `SEALDB_NO_COPEXT` 行为型 env 旁路；`cop_pushable` 固定按生产黑名单处理 `greatest/least/interval/truncate/timestampdiff`。
- **AU-010 已修复**：新增 `pkg/planner/core/cop_pushdown.rs`，以 TiDB `scalarExprSupportedByTiKV` 的闭集白名单替代原黑名单，并对 `round`/`rand`/`conv` 做签名级检查，透明包装与否定谓词按 TiDB 语义映射；`cop_pushable` 仅对白名单内函数且参数全部可下推时才下推，未知函数默认留在 TiDB 侧；binary charset `regexp` 与 `mysql.expr_pushdown_blacklist` 仍由 `rule_predicate_push_down.rs` / `blacklist.rs` 处理。

### 修复记录（2026-12-30，ADR-0014 第四批 a）

- `InfoSchema` 下推改为读写 `explain_meta.info`（展示文案）与 `skip_rows`（由 `Extracted.skip_rows` 结构化传入，后续重写保留），不再把展示文本放入独立 `pushed` 执行字段。

### 修复记录（2026-12-30，ADR-0014 第四批 c）

- `UnionScan` 下推 arm 改读/重建 `explain_meta`（filter 文本来源为 `explain_meta.info`），保留原有“追加 not-isnull 文本、不拆分已合并列表”的逻辑。

### 修复记录（2026-12-30，ADR-0014 第四批 e）

- `push_into` 中 `Apply`/`MergeJoin` 的匹配、重建与 residual 包装改为 `explain_meta`（`info` 绑定自 `ExplainMeta`，改写 `new_info` 后回填 `explain_meta.info`）。

### 修复记录（2026-12-30，ADR-0014 第四批 f）

- `push_into` 的 `Sort` 下推 arm 从 `explain_meta.info` 取出 `by_info` 重建 `Sort`，并保留既有“过滤条件下推到 Sort 之下”的行为。

### 修复记录（2026-12-31，ADR-0014 第四批 g）

- `push_into` 的 lateral `Apply` 分支改用 `ExplainMeta.apply_form == ApplyForm::CartesianInner` 判定，重建时整体保留 `explain_meta`。

### 修复记录（2026-12-31，ADR-0014 第四批 h）

- 删除 `StarOrderProjection` 专用下推分支，合并后的 `Projection` 下推臂改为透传 `explain_meta`（保留隐藏投影标记）。

### 修复记录（2026-12-31，ADR-0014 第四批 i）

- `TableReader` 的 `stats_pseudo` 改读/写 `explain_meta.stats_pseudo`；重建臂通过嵌套模式绑定或整体透传 `explain_meta`，保留伪统计基数路径。

### 修复记录（2026-12-31，ADR-0014 第四批 j）

- `TableReader` 的 `filter_est` 改读/写 `explain_meta.filtered_est`；重建与缩放路径保留过滤基数估计。

### 修复记录（2026-12-31，ADR-0014 第四批 s）

- reader 模式匹配与重建点改为在 `explain_meta.partition_names` 中读写或透传分区名，不再引用已移除的节点字段。

### 修复记录（2026-12-31，ADR-0014 第四批 t）

- `MergeJoin` 臂改为从 `explain_meta.merge_left_key`/`merge_right_key` 绑定 key 标签并回填到重建侧车，空输入与谓词下推透传保持原语义。

### 修复记录（2026-12-31，ADR-0014 第四批 u）

- reader 下推重建点改为读写/透传 `explain_meta.index_columns`，不再引用已移除的节点字段。

### 修复记录（2026-12-31，ADR-0014 第四批 v）

- `Selection` 谓词下推与 Shuffle 重建臂改为读写/透传 `explain_meta.selection_est`，不再引用已移除的节点字段。

### 修复记录（2026-12-31，ADR-0014 第四批 w）

- `IndexLookUpReader` 下推匹配与重建改为读写/透传 `explain_meta` 的 lookup selection/probe 元数据，不再引用已移除节点字段。

### 修复记录（2026-12-31，ADR-0014 第四批 x）

- `IndexMerge` 下推匹配与重建不再读写独立估算字段，保留 `explain_meta` 侧车（含 index merge 估算/路径元数据）透传。

### 修复记录（2026-12-31，ADR-0014 第四批 y）

- `Projection`/`HashJoin`/`MergeJoin` 下推匹配与重建改为读写/透传 `explain_meta.projection_est`/`join_est`，`HashJoin` 新增侧车字段保持默认值。

### 修复记录（2026-12-31，ADR-0014 第四批 z）

- `UnionScan` 谓词下推重建把 `est_rows` 写入/透传 `explain_meta.union_scan_est`，不再引用已移除的节点字段。

### 修复记录（2026-12-31，ADR-0014 第四批 aa）

- `HashJoin` 下推模式匹配改从 `ExplainMeta.info` 绑定 join 展示文案，重建点写入新侧车 `info`，不再引用已移除的 `join_info` 字段。
