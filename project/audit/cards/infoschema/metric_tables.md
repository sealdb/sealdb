# 审计卡：pkg/infoschema metric tables 与 tables.rs

- **包/层级**：T2 · `sealdb-infoschema`（`pkg/infoschema` 共 5 文件 9,053 行；待审 `metric_tables.rs` 4,465 行、`tables.rs` 2,926 行）
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读 + E2 扫描）
- **抽样依据**：Wave 3 队列；`tables.rs:2867` golden 输出注释
- **关联账本**：AU-023

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/infoschema/metric_table_def.go`（`MetricTableMap`）；`pkg/infoschema/tables.go`（虚拟 I_S 表 `virtualTable` 定义 + `tableRows`） | `pkg/infoschema/metric_tables.rs`（4,465 行常量表）；`pkg/infoschema/tables.rs`（2,926 行） |
| 关键函数 | `MetricTableMap`、`tables[tableName].retrieve` | `METRIC_TABLE_DEFS`（:5）、`virtual_rows`（:8）、`tables`（:670）、`columns`（:839）、`statistics`（:1142）、`partitions`（:1624）、`variables_info`（:1905）、`data_and_index_length`（:1790） |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| `METRIC_TABLE_DEFS` | Go 常量 map（表名 → PromQL/labels/quantile/comment） | Rust `&[(&str,&str,&str,f64,&str)]` 常量数组（4,465 行），逐项照抄 TiDB v8.5.8 `metric_table_def.go` | **S0** | 纯静态数据移植，无逻辑差异；文件头注明来源 |
| I_S 虚拟表集合 | 约 80+ 张 `INFORMATION_SCHEMA`/`PERFORMANCE_SCHEMA` 表 + `TIDB_*`/`CLUSTER_*` | `virtual_rows` match 分发；文件头 :2 “Completeness wave: cluster/TiKV/processlist I_S, SESSION_VARIABLES from live session” | S2 | 完整表集合需核对 `is_performance_schema_table` 与 match 分支 |
| `CLUSTER_*` 表 | 从各 TiDB/TiKV 节点 RPC 聚合真实数据 | 全部返回空行集（`:46-62` 注释“the tables themselves yield no rows here”，权限在 planner 检查） | **S2**（近似假实现）/ D6,D9 | `CLUSTER_CONFIG`/`CLUSTER_INFO`/`CLUSTER_HARDWARE`/`CLUSTER_LOAD` 永远空 |
| `TIDB_INDEX_USAGE` | 真实索引使用计数 | 每个索引返回全 0（注释“The engine keeps no usage store, so every index ... reports zeros”） | S2 / D9 | 永远空统计 |
| `COLUMN_STATISTICS` | 直方图 JSON per indexed column | 空表（注释“the engine keeps no histogram store, so expose the layout with no rows”） | S2 / D9 | 与 `domain.rs` 单 blob 统计持久化呼应 |
| `mysql.stats_fm_sketch` | FM sketch 每直方图一行 | 注释 `tables.rs:2867` “Only partitioned tables persist them in the golden output, so plain tables contribute nothing”；sketch 恒为 `Bytes(vec![])`（:2880 附近） | **S3 倾向** / D8 | 行为按“金样输出”而非真实 FM sketch 构建，行为受 golden 驱动 |
| `data_and_index_length` | `StatsTableRowCache.GetDataAndIndexLength` | 复刻：定长列 `row_count * storage_length`，变长列取 `tot_col_size`/`part_tot_col_size`，索引按 key part 长度求和，GLOBAL 索引表级计费 | S1 | 注释精确对标上游函数 |
| `PROCESSLIST` | 从全局 `info` 表读取 | 读取执行线程发布到线程局部的当前会话行（`infoschema.rs:58`），非集群全局 | S2 / D9 | 多会话并发时仅能看到当前线程发布行 |

### 2.1 关键信号核实（E1）

- `metric_tables.rs:5` 单常量 `METRIC_TABLE_DEFS`，无任何函数/分支。
- `tables.rs:8-100`：`cluster_config`/`cluster_hardware`/`cluster_load`/`cluster_info` 直接 `empty(&[...])`；`column_statistics` 空；`tidb_index_usage` 全 0。
- `tables.rs:2866-2884`：`stats_fm_sketch` 注释以 golden 输出为行为依据，sketch 列固定空字节。
- `variables_info`（:1905）等仍为静态表清单。

## 3. 性能设计评述（非语言本身）

- `virtual_rows` 每次查询重新构造全部虚拟行（无物化/缓存）；`tables`/`columns`/`statistics`/`partitions` 遍历全量 infoschema，属 TiDB 同类实现方式（按需构造）。
- `metric_tables.rs` 为编译期静态数组，运行时零开销；占用二进制只读数据约 4,465 行文本。
- `data_and_index_length` 逐列/逐索引/逐分区线性计算，与 TiDB 同阶。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| `CLUSTER_*` 虚拟表恒返回空（无集群/节点数据源） | `tables.rs:46-62` | S2 / D6,D9 | P2 | E1（AU-023） |
| `TIDB_INDEX_USAGE` 全零、`COLUMN_STATISTICS` 空表 | `tables.rs:24-36` | S2 / D9 | P2 | E1（AU-023） |
| `stats_fm_sketch` 依据 golden 输出决定行集且 sketch 恒空 | `tables.rs:2866-2884` | S3 / D8 | P2 | E1（AU-023） |
| `PROCESSLIST` 取自执行线程局部发布，非全局会话表 | `tables.rs:40,388`；`infoschema.rs:58` | S2 / D9 | P2 | E1 |
| `metric_tables.rs` 4,465 行常量表为 TiDB `MetricTableMap` 忠实移植 | `metric_tables.rs:5` | S0 / D1 | — | E1 |

## 5. 结论

- **模块结论**：`simplified`（`metric_tables.rs` 单独评为 `faithful`）
- **置信度**：高
- **未覆盖分支 / 下一步**：把 `virtual_rows` match 分支与 TiDB `pkg/infoschema/tables.go` 表清单逐项对照，统计缺失表数量。
