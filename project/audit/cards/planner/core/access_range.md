# 审计卡：pkg/planner/core/access_range.rs

- **包/层级**：T1 · `sealdb-planner`（core）
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读，Phase 2 / Wave 1）
- **抽样依据**：文件大小（2,141 行，manifest=partial）、风险信号（1 处 `SEALDB_RANGE_DEBUG`、2 个 ≥300 行函数）
- **关联账本**：AU-009

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/util/ranger/{ranger.go, detacher.go, points.go, checker.go}`（独立包，数千行） | `pkg/planner/core/access_range.rs`（2,141 行，内嵌于 planner core）；`pkg/util/` 下**无** `ranger` 包（仅 `chunk/codec/collate/rowcodec`） |
| 行数（非测试） | `ranger` 包数千行 + `planner/core` 中的 detach 逻辑 | 2,141 行 |
| 关键类型 | `ranger.Ranges`、`DetachRange`、`builder`、`pointRange`、`checker` | `IndexAccessRange` :44、`KeyPart` :58、`KeyRangeAccess` :319、`pseudo::Bounds` / `pseudo::KeyRange` |
| 关键函数 | `DetachCondAndBuildRangeForIndex`、`BuildTableRange`、`BuildColumnRange`、`appendPoints2Ranges`、`BuildIndexRange` | `index_key_parts` :70、`index_key_datum` :144、`coerce_key_datum` :183、`index_key_ranges` :329、`dnf_key_ranges`、`index_access_range` :1183、`ranger_bounds` :1900、`bounds_fit_column` |
| 调用链 | `planner/core 优化器 → ranger.DetachCondAndBuildRangeForIndex → 索引范围 + 残留条件` | `planbuilder → access_range::index_access_range → 索引 key range + consumed/bound 合取项` |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| 包结构 | 独立 `util/ranger` 包，被 planner/statistics 复用 | 单文件内嵌于 `planner/core`，与 `sealdb_statistics::pseudo` 协作 | S2 / D1 | 包边界未按 TiDB 保留；复用性与独立测试性下降 |
| 数据结构 | `ranges []*Range`（低/高 Datum + 包含标志） | `IndexAccessRange { range, consumed, bound, ranges: Vec<Bounds>, key_ranges: Vec<KeyRange> }` | S1 | 结构可对应 |
| 主流程 | detacher 从 cop Selection 抽取索引前缀比较 → 合并/排序/去重 → `Ranges`；支持全列前缀、IN/OR、`IS NULL`、`regardNullAsPoint`、column index range | `index_key_ranges`：`conjunction_key_ranges` 提取前缀 → DNF 点范围 (`dnf_key_ranges`) 与 base 取最优前缀宽度 → `index_access_range` 生成 `range:` 文本与估算 | S2 | 覆盖前缀/IN/DNF 点范围/`IS NULL`/unsigned clamp/前缀索引/表达式索引；**未见** TiDB 的 column-index（单列/表级 range，无索引访问路径）与 `BuildTableRange` 的完整语义；文件头自述“the `util/ranger` subset” |
| 错误分支 | 无法构建则保留 Selection | `Option` 返回 `None` 回退；`bounds_fit_column` 对类型不适配的绑定返回 false（保留在 cop Selection） | S1/S2 | 语义注释详实（如 `varchar_col = 1` 不转 key range） |
| 边界语义 | unsigned clamp、prefix 列、hex/bit 字面量、非法 UTF-8 字符集转换 | 均显式处理：`ranger_bounds` :1900 unsigned clamp，`bounds_fit_column` 处理 BIT/hex/Bytes/字符集 | S1 | 细节对得上 TiDB ranger 行为 |
| 算法复杂度 | O(k log k)（排序 + 合并范围） | 同阶（`pseudo` 范围合并）；DNF 分支对每个 conjunct 尝试 → 最坏 O(conjuncts × arms) | S1/S2 | 规模远小于 TiDB 的 `ranger` 包 |

### 2.1 关键信号核实（E1）

- `SEALDB_RANGE_DEBUG` :1212：仅 `eprintln!` 调试打印，不改变结果（P3，同 AU-007）。
- 注释多处直接引用 TiDB 函数/行为（`handleUnsignedCol`、`extractIndexPointRangesForCNF`、`AppendRanges2PointRanges`），说明是按 TiDB 行为逐案移植的**子集**，而非通用 ranger 框架。

## 3. 性能设计评述（非语言本身）

- **算法/数据结构**：范围构造以 `Vec<Bounds>`/`Vec<KeyRange>` 表示，与 TiDB 的 `[]*Range` 同构；`pseudo` 模块合并/裁剪范围。缺少 TiDB ranger 的通用区间合并工具与 column range 构建，但不影响索引前缀访问路径。
- **执行模型**：范围只在规划期构建一次，执行期由 executor 直接 seek；无额外规划热点（除非多 conjunct DNF 场景，复杂度可控）。
- **资源与退化风险**：覆盖面缺口（column index / 表级 range）会导致非索引列谓词无法得到选择性估计，进而影响基数估计与后续计划质量（关联 D4，待 Phase 4 `EXPLAIN`/统计验证）。
- **实测证据**：无（Phase 4 待做）。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| ranger 为内嵌子集而非 TiDB `util/ranger` 包级移植；无独立 `pkg/util/ranger` | `pkg/planner/core/access_range.rs`（文件头 + `index_access_range` :1183） | S2 / D1 | P2 | E1 |
| 缺失 column-index / 表级范围构建路径（`BuildTableRange`/`BuildColumnRange` 对应） | `access_range.rs` 仅见 `index_access_range` / `index_key_ranges` | S2 / D4 | P2 | E1 |
| `SEALDB_RANGE_DEBUG` 调试打印位于范围构建热路径 | `access_range.rs:1212` | S1 / D11,D7 | P3 | E1 |

## 5. 结论

- **模块结论**：`simplified`
- **置信度**：中（已确认包级结构、覆盖能力边界、unsigned/类型适配语义；未逐条核对 TiDB `ranger.go` 的全部边界用例）
- **未覆盖分支 / 下一步**：
  1. 与 TiDB `ranger.go` / `points.go` 逐条对照：IN 列表去重/排序、`IS NULL` 与 `regardNullAsPoint`、DNF 多 arm 合并、collation key 编码差异。
  2. Phase 4 验证缺失 column range 对基数估计（`pseudo`）与 access path 选择的影响。

## 6. 修复记录（2026-12-30，AU-007）

- 已删除范围构建热路径的 `SEALDB_RANGE_DEBUG` 调试打印；不再读取环境变量。
- AU-009 的 ranger 内嵌子集/缺少 column range 仍 open。
