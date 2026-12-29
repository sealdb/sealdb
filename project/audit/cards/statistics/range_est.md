# 审计卡：pkg/statistics/range_est.rs

- **包/层级**：T2 · `sealdb-statistics`（`pkg/statistics` 共 6 文件 4,786 行）
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读）
- **抽样依据**：Wave 3 队列；`SEALDB_DEBUG_EST` 调试开关 + 优化器基数估计核心
- **关联账本**：AU-022

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/planner/cardinality/`（`selectivity.go`、`row_count.go`、`histogram.go`）+ `pkg/statistics/histogram.go` | `pkg/statistics/range_est.rs`（1,643 行）+ `table.rs`、`cmsketch.rs`、`pseudo.rs`、`json.rs`、`handle.rs` |
| 关键类型 | `Histogram`、`Index`、`Column`、`StatsNode` | `Histogram`、`IndexHistogram`、`IndexKeyColumn`、`IndexKeyRange`、`StatsRange`、`HistValueKind`、`Bound` |
| 关键函数 | `LessRowCount`、`BetweenRowCount`、`EqualRowCount`、`CalcFraction`、`GetIndexRowCount`、`getIndexRowCountForStatsV2`、`convertDatumToScalar` | `less_row_count`（:365/:499）、`between_row_count`（:461/:552）、`equal_row_count`（:409）、`calc_fraction`（:330）、`index_range_estimate`（:909）、`index_key_ranges_estimate`（:1073）、`encode_index_key`（:1425） |
| 完备性声明 | 完整 v1/v2 统计 + 动态统计 + 相关采样 | 文件头 :1 “TiDB `planner/cardinality` range estimation subset (stats version 2)”；`table.rs:2` “CMSketch / correlation deferred” |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| 直方图插值 | 数值/时间/字符串统一走 `convertDatumToScalar` + `CalcFraction` | 复刻 `calc_fraction`（数值/整数/字节公共前缀 base256 插值，`base256` :282）；整数端点用 `Bound::Int(i128)` 保留精度避免 f64 合并 | S1 | 注释明确对标 TiDB `Histogram.LessRowCount`/`EqualRowCount` |
| `LocateBucket` | 二分/线性定位桶，处理 `match_last` | 线性扫描桶（:304-324），逻辑对齐 `match_last` | S1 | 正确性对齐；复杂度 O(B)，TiDB 同为线性扫描 |
| 索引范围估计 | 完整 `GetIndexRowCount`：v2 直方图 + 公共前缀 + NDV 推断，v1 含 CMSketch | `index_range_estimate`/`index_key_ranges_estimate` 实现 v2 索引键编码插值（`encode_range_bound` :1289） | S1/S2 | 范围为 stats v2 子集；v1 CMSketch 点频估计部分实现（`table.rs` 有 `CmSketch` 字段，注释称 defer） |
| 边界编码 | `codec.EncodeKey`（TiDB tablecodec） | `encode_index_key`（:1425）+ 手写 varint/uvarint（:1408/:1413）+ decimal digit 处理（:1576） | S1 | 复刻 TiDB 排序编码格式 |
| Pseudo stats | `pseudo.go` 完整伪统计 | 独立 `pseudo.rs`（1,600+ 行）有对应实现 | S1 | 本卡未展开 |
| 对齐目的 | 产生正确选择率 | 文件头明确“LOAD STATS 直接读 TiDB stats JSON，以复现 TiDB EXPLAIN 的精确 estRows”，注释多处逐位复刻例（如 `1860.39` vs `1860.38`、`10000/3 - 10000/1000`） | S1/S3 边界 | 通过读入 TiDB 统计 JSON 复现其估算以通过 EXPLAIN 金样；这属于**对 TiDB 数据的忠实移植**（S1），不是硬编码结果；但需注意其存在目的是匹配金样 |
| 调试开关 | 无 | `SEALDB_DEBUG_EST` :1255 打印估算调试 | S1 / D11 | P3 |

### 2.1 关键信号核实（E1）

- `SEALDB_DEBUG_EST` 仅 `std::env::var_os(...).is_some()` 打印，无行为分支。
- 当前 stats 版本：`Domain.analyze_version` 默认 2（`domain.rs:309`）；`Table.version` 字段存在（`table.rs:502`），支持 v1 字段读取。
- 线程局部 `ALLOW_ZERO_EST`（:21-35）对应 TiDB fix control #47400。

## 3. 性能设计评述（非语言本身）

- 桶定位与统计范围估计均为线性扫描；在大桶数（数百桶）× 多范围谓词时 O(B×R)，与 TiDB 同阶。
- 索引范围估计对每个范围键逐列重新编码（`encode_range_bound`），未缓存编码结果；属设计差异，量级有限。
- 统计持久化为单 KV blob（`domain.rs:846`），全量序列化/反序列化为主要开销点（见 AU-022）。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| 统计范围估计为 TiDB `planner/cardinality` 的 stats v2 子集；CMSketch/相关性延后 | `range_est.rs:1-10`；`table.rs:2` | S2 / D4,D8 | P2 | E1（AU-022） |
| `SEALDB_DEBUG_EST` 调试环境变量 | `range_est.rs:1255` | S1 / D11 | P3 | E1 |
| 注释以复现 TiDB EXPLAIN `estRows` 数值为目标（读入 TiDB stats JSON） | `range_est.rs:3-10,1529-1601` | S1/S3 边界（注） / D4 | P3 | E1 |

## 5. 结论

- **模块结论**：`faithful`（S1，范围内高度对齐 TiDB 算法；范围本身为 v2 子集属 S2 完整性差异）
- **置信度**：高
- **未覆盖分支 / 下一步**：用同一 stats JSON 对拍 TiDB 与 SealDB 的 `index_key_ranges_estimate`/`column_range_estimate_typed` 输出（Phase 4 差异测试）。

## 6. 修复记录（2026-12-30，ADR-0013 / AU-022）

- `SEALDB_DEBUG_EST` 调试读取与三处 stderr 打印（`range_est.rs`、`explain.rs`、`planbuilder.rs`）已删除；热路径不再读取调试环境变量。
- 统计持久化由单 KV blob 改为每表 KV 键 + dirty/removed 增量队列、单事务提交（`pkg/statistics/handle/mod.rs` + `pkg/domain/domain.rs`），旧 `mstats` 启动时一次性迁移删除；`tidb_analyze_version` 改为按会话线程局部发布，不再由域级 `AtomicU64` 全局覆盖。
- 范围估计数值公式保持不变（对齐 TiDB stats v2 公式）；CMSketch/列相关性等完整 v2 子集仍为延后项，`range_est.rs` 文件头已注明对齐公式边界。
