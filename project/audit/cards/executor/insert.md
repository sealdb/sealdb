# 审计卡：pkg/executor/insert.rs

- **包/层级**：T1 · `sealdb-executor`
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读，Phase 2 / Wave 2）
- **抽样依据**：文件大小（4,569 行）、2 个 ≥300 行函数、manifest 未登记（无 `SEALDB_*`/`__sealdb`/DB 门控命中）
- **关联账本**：无新增（S0/S1；记 2 条 P3 备注）

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/executor/insert.go` + `insert_common.go` + `replace.go` | `pkg/executor/insert.rs`（4,569 行；含 INSERT/REPLACE、ODKU、类型转换与警告收集） |
| 行数（非测试） | — | 4,569 |
| 关键类型 | `InsertExec`、`InsertValues`、`REPLACE`、`duplicate` 更新 | `InsertExec` :124、thread_local 状态（`AUTO_INCREMENT_INCREMENT/OFFSET`、`CAST_ROW_NO`、`INSERT_SELECT_SOURCE`、`LAST_ID_RECORDED`、`TMP_TABLE_MAX_SIZE`、`DEFER_UNIQUE_CHECK` :43-62） |
| 关键函数 | `Next`、`exec`、`getRow`、`addRecord`、`checkDupKey`、`initInsertColumns` | `open_stmt` :279、`eval_insert_row` :1308、`cast_for_column_impl` :2431、`fill_auto_increment` :2162、`fill_auto_random` :2265、`apply_on_duplicate_assignments` :1077、`validate_on_duplicate` :887 |
| 调用链 | `builder → InsertExec → per row cast/check → addRecord（索引维护 + txn）` | `builder → InsertExec::open_stmt → 逐行 cast/校验/分配自增 → write_index_keys_with_defer → txn 写入` |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| 数据结构 | 批量 `[]types.Datum` 行 + 预先类型转换 | 行 `Vec<Vec<Datum>>`；`pending` 累积写入；thread_local 传递语句级状态（替代 `ExecContext` 字段） | S1 | TLS 传递语句状态属于会话上下文替代手段（与 AU-006 类似模式，但此处为执行器语句级，非模拟） |
| 主流程 | 类型转换 → 生成列 → 自增分配 → 约束检查 → 写 KV + 二级索引 | `open_stmt` 解析目标表/分区/列校验 → `eval_insert_row`（默认值、生成列、cast、strict/警告）→ `fill_auto_increment` / `fill_auto_random` → `write_index_keys_with_defer` | S0/S1 | 步骤与 TiDB 对应 |
| 错误分支 | errno 1264/1265/1366/1406/1062/1452 等 + warning 计数 | 引入同一组 errno（:8-18：`ERR_WARN_DATA_OUT_OF_RANGE`、`ERR_WARN_DATA_TRUNCATED`、`ERR_DUP_ENTRY`、`ERR_WRONG_VALUE_COUNT_ON_ROW`、`ERR_DATA_TOO_LONG` 等） | S0/S1 | 对齐细致 |
| 边界语义 | AUTO_INCREMENT 缓存步长、AUTO_RANDOM、全局临时表分配器、`INSERT IGNORE`、ODKU 校验、`tidb_constraint_check_in_place=0` 延迟唯一检查 | `auto_id_cache_step` :37-43（临时表 1，其余 `AUTO_ID_CACHE` 默认 30,000）；`with_defer_unique_check` :69-80；`with_tmp_table_max_size` :88-99；`AUTO_RANDOM` 分配 :2265 | S0/S1 | 多个 TiDB 特性显式对齐 |
| 唯一约束检查路径 | 写入时通过 txn batch / mem buffer 唯一冲突检测 | `scan_table(&self.txn, info, lock, LockWait::Block, &physical)` 后在内存比较（:170, :530, :651）；索引写入 `write_index_keys_with_defer` | S2（性能） | 见 §3 |

### 2.1 关键信号核实（E1）

- 全文件未发现 `SEALDB_*`、`__sealdb`、DB 名门控、静态 fixture。
- 使用 thread_local 传递语句状态（`AUTO_INCREMENT_*`、`DEFER_UNIQUE_CHECK`、`TMP_TABLE_MAX_SIZE`、`CAST_ROW_NO`、`LAST_ID_RECORDED`），带 `Drop` 恢复守卫（:69-107）——设计谨慎；但与 TiDB 通过 `ExecContext` 显式传参不同，属于会话上下文风格适配（S1）。
- `cast_for_column_impl` :2431（~440 行）、`eval_insert_row` :1308、`check_numeric_range` 等在 `open_stmt` 中以 `scan_table` 全表读已有数据来检测唯一冲突。

## 3. 性能设计评述（非语言本身）

- **算法/数据结构**：TiDB 的 `INSERT` 冲突检查依赖 `table.AddRecord` → 唯一索引的 `batchCheckAndInsert`（基于索引键 point get），按索引键精确定位；SealDB 在 :170/:530/:651 用 `scan_table` 扫描**整个物理表**再在内存比较。单行插入的代价从 O(log N) 退化为 O(N)（大表上为显著性能悬崖），且并发插入下锁行为（`LockWait::Block`）也与 TiDB 不同。
- **执行模型**：`open_stmt` 逐行同步写入，无批量 point get / batch 提交。
- **资源与退化风险**：`scan_table` 每次全表扫描会读取全部行并解码 `Datum`（并发/大表下 CPU+内存+锁放大）。
- **实测证据**：待 Phase 4（sysbench `oltp_insert`/唯一键冲突场景对比耗时与锁等待）。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| 唯一约束冲突检测使用全表 `scan_table` + 内存比较，而非索引键 point 查询/批量唯一检查 | `insert.rs:170,530,651` | S2 / D5,D7 | P1 | E1 |
| 语句级状态通过 thread_local 传递（TiDB 通过 `ExecContext` 字段） | `insert.rs:43-62,69-107` | S1 / D1 | P3 | E1 |
| `cast_for_column_impl` ~440 行单函数 | `insert.rs:2431-2874` | S1 / D11 | P3 | E1 |

## 5. 结论

- **模块结论**：`simplified`（功能/错误语义高度对齐，但唯一检查存在性能设计级别差异）
- **置信度**：中高（无模拟命中的核实、唯一检查全表扫描、语句级状态与 errno 覆盖经 E1 确认；4,569 行中类型转换与 ODKU 长分支未逐条对照 TiDB）
- **未覆盖分支 / 下一步**：
  1. 核对 `eval_insert_row` / `cast_for_column_impl` 与 TiDB `insert_common.go` 的严格模式/警告/默认值/生成列语义差异。
  2. Phase 4 压测唯一键插入（单行/批量）的耗时与大表内存。
