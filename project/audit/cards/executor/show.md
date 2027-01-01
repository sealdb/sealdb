# 审计卡：pkg/executor/show.rs

- **包/层级**：T1 · `sealdb-executor`
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读，Phase 2 / Wave 2）
- **抽样依据**：文件大小（3,224 行）、2 个 ≥300 行函数、2 处 `__sealdb` 合成符号（`__sealdb_temporary`）、manifest 未登记
- **关联账本**：AU-017

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/executor/show.go`（`ShowExec`，`SHOW DATABASES/TABLES/COLUMNS/CREATE TABLE/STATS…` 巨类）+ `infoschema` 表 | `pkg/executor/show.rs`（3,224 行） |
| 行数（非测试） | — | 3,224 |
| 关键类型 | `ShowExec`、`ShowStmt`、`infoschema` 辅助 | `ShowExec` :12（`domain`/`stmt`/`rows`/`txn`）、`ShowStmtKind` |
| 关键函数 | `Next`、`fetchShow…`、`ShowCreateTable`、`showTableStatus` | `open` :109（超长 match）、`next` :1419、`render_create_table` :1627、`count_table_rows` :40、`apply_where_filter` :58、`stats_histogram_row` :2615、`show_like_match` :3009、`render_create_system_view` :1549 |
| 调用链 | `builder → ShowExec → infoschema / stats / meta → result` | `builder → ShowExec::new(domain, stmt, current_db).with_txn → open 计算 rows → next 一次 Chunk` |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| 数据结构 | `ShowExec` 边生成边输出（`Next` 逐批） | `open()` 生成全部 `rows`，`next()` 一次性输出（全量物化，与 executor 整体模式一致） | S2 | — |
| 主流程 | 按 `ShowStmtKind` 分派；`SHOW CREATE TABLE/VIEW`、`SHOW STATS_*`、`SHOW TABLE STATUS`、`SHOW PROCESSLIST` 等 | `open()` 大 match，涵盖 DB/表/列/索引/状态/统计/变量/引擎/权限等；字符串生成函数较多（`render_create_table` 370 行） | S1/S2 | 覆盖面广，但集中在单文件 |
| 错误分支 | errno 透传 | `ERR_BAD_DB`/`ERR_NO_DB`/`ERR_NO_SUCH_TABLE` | S1 | — |
| 边界语义 | `SHOW CREATE TABLE` 精确重建（含分区、索引、注释、默认值、可见性） | `render_create_table` :1627 + `render_partition_clause` :2035 + `format_show_literal_default` :1579 + `default_display` :1515 等精确重建 | S1 | 对齐细节多 |
| 统计/内存值 | `SHOW TABLE STATUS` 的 `Rows` 来自统计或常量近似；`STATS_HISTOGRAMS` 的内存字段按实际统计内存计 | `count_table_rows` :40 **全表扫描**物理表统计行数；`SHOW TABLE STATUS` :920 同样用全表扫描；`stats_histogram_row` :2620-2645 把 `update_time` 固定 `NULL`、`avg_col_size` 固定 `0.0`、hist/cms 内存固定 `0`，注释明说依赖 golden 替换 | S2 / S3 风险 | 见 AU-017 |

### 2.1 关键信号核实（E1）

- 原 `__sealdb_temporary` 显示名映射已随 AU-019 临时表真实 schema 覆盖移除：`NEXT_ROW_ID` 直接检查 `TableInfo.temporary`，`SHOW CREATE VIEW`/`SHOW CREATE SEQUENCE` 经 `permanent_table_by_name` 解析永久表，不再依赖合成 schema 名。
- `stats_histogram_row` :2620-2645：`let hist_mem = 0; let cms_mem = 0;`，`update_time = Datum::Null`，`avg_col_size = 0.0`，注释：“`update_time` comes from the statistics timestamp; SealDB reports NULL (test goldens replace the column)”、“`avg_col_size` needs per-column byte totals; goldens replace it”。→ 这些列输出为固定占位值，且明确以“测试 golden 会替换”为依据。
- `count_table_rows` :40-53：为 `SHOW TABLE STATUS` / `SHOW TABLE STATUS` 行数逐物理分区 `txn.scan(start, end)` 统计长度。对带统计信息的表是 O(N) 代价（TiDB 读 stats 元数据/近似行数）。
- 未发现 DB 名/SQL 文本门控或 EXPLAIN fixture。

## 3. 性能设计评述（非语言本身）

- `SHOW TABLE STATUS` / `SHOW TABLE STATUS` 每张表全表扫描统计行数：库表多或表大时 O(总行数)，TiDB 使用统计/元数据近似，差距明显（D5/D6）。Phase 4 可压测。
- `open()` 全量物化 rows；`SHOW` 类结果集通常小而可接受，但 `SHOW STATS_BUCKETS` 等可能很大。
- 其余为元信息渲染，属 O(对象数)。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| `STATS_HISTOGRAMS` 的 `update_time`/`avg_col_size`/`hist_mem`/`cms_mem` 输出固定占位值，注释依据 golden 替换 | `show.rs:2615-2645` | S2 / D8,D11 | P2 | E1 |
| `SHOW TABLE STATUS` 的 `Rows` 用全表 KV 扫描 (`count_table_rows`) | `show.rs:40-53,920` | S2 / D5 | P2 | E1 |
| `open()` 全量物化结果 rows | `show.rs:109-1418,1419-1430` | S2 / D5 | P3 | E1 |
| 内部 schema 名 `__sealdb_temporary` 映射显示（已随 AU-019 临时表真实 schema 覆盖移除） | `show.rs` | S1 / D1 | P3（已修复） | E1 |

## 5. 结论

- **模块结论**：`simplified`
- **置信度**：中（占位统计列、全表扫描计数、物化模式已 E1 精读；3,224 行中 `SHOW` 各子类语义未逐条对照 TiDB `show.go`）
- **未覆盖分支 / 下一步**：
  1. 对照 TiDB `show.go` 的 `SHOW CREATE TABLE`/分区/视图/权限/变量输出格式差异。
  2. 核对 `SHOW TABLE STATUS` 其他列（`Data_length`/`Index_length`/`Engine`/`Auto_increment`）的取值来源。

## 6. 复核与修复（2026-12-30）

- **已修复（AU-017）**：
  - `SHOW TABLE STATUS` 不再用 `count_table_rows` 全表扫描：改用 `sealdb_infoschema::tables::estimate_row_lengths(&TableInfo, Option<&Table>)` 基于统计元数据输出 `Rows`/`Avg_row_length`/`Data_length`/`Index_length`（视图输出全 0）；`ADMIN SHOW DDL JOBS` 通过 `table_row_count` 优先读取表统计行数，仅未分析表回退物理扫描。
  - `sealdb_statistics::Table` 新增 `updated_at: i64`（在 `AnalyzeExec` / `Session::load_stats_file` 写入 Unix 秒），`PersistTable` 序列化/反序列化并合并；`SHOW STATS_HISTOGRAMS` 的 `Update_time` 输出真实 `Datum::Time`（未记录时保持 `NULL`）。
  - `AnalyzeExec` 的 `stored_value_size` 按 TiDB 语义计费：变长值 `len + varint_len`，定宽类型 8 字节/编码宽度，全局与分区表同时累计 `tot_col_size`/`part_tot_col_size`；`sealdb_statistics::json` 解析 `tot_col_size`；`stats_avg_col_size` 复现 TiDB `cardinality.AvgColSize`（float/时间按 `8 * not_null_ratio`，其余 `round(tot_col_size / count * 100) / 100`，索引行输出 0）。
  - 内存列按 TiDB `statistics/histogram.go` 口径计算：`column_histogram_memory`/`index_histogram_memory` = `EmptyHistogramSize(112) + bucket_capacity * EmptyBucketSize(24) + 编码边界载荷`（空直方图为 0）；`CmSketch::memory_usage = depth * width * 4`；TopN 保留每项 `32 + (32 + key_len)` 计费；`Total_mem_usage = hist + topn + cms`。
- **验证**：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace --exclude sealdb-integrationtest`、统计/分析/EXPLAIN 统计相关集成套件（`executor/show`、`executor/analyze`、`globalindex/analyze`、`statistics/{handle,integration,lock_table_stats}`、`explain_*_stats`）、`./tests/integrationtest/run-tests.sh -s memory`（`PASS: memory=255 tikv=0 skipped=0`）与 `python3 project/scripts/audit_gate.py` 均通过。
- **残余**：`ShowExec` 仍将结果行全量物化到 `rows` 后 `next()` 一次性输出（P3；`SHOW` 小结果集可接受，大结果集流式化随执行器统一 Chunk 改造）。

## 7. 修复记录（2026-12-31，AU-025 阶段 2，ADR-0022）

- `render_create_table` 的 `ANSI_QUOTES` 判定由 `sealdb_parser::ansi_quotes()` 线程局部改为 `sealdb_expression::sql_mode_flag("ANSI_QUOTES")`：当前语句执行包裹在 `with_sql_mode` 内，输出与 SQL mode 一致，不再依赖解析前发布的进程/线程状态。

## 8. 修复记录（2027-01-01，AU-019 内部标记部分：temporary schema）

- `ShowStmtKind::CreateView`/`CreateSequence` 改经 `InfoSchema::permanent_table_by_name` 查找永久表，不受同名会话临时表遮蔽影响。
- `ShowStmtKind::NextRowId` 改读 `TableInfo.temporary`，删除对 `__sealdb_temporary` 合成 schema 名的判断；AU-019 临时表真实 schema 覆盖完成后，`SHOW` 层不再存在合成 schema 特殊分支。
