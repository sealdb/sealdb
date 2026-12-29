# ADR-0013: 统计按表持久化 + `tidb_analyze_version` 会话隔离（AU-022）

- 状态：accepted
- 日期：2026-12-30
- 决策者：SealDB 审计修复
- 关联：`reports/rewrite-audit/rewrite-audit-report.md` §5.4 第 3 步；`audit/ledger.md` AU-022；`audit/cards/domain/domain.md`；`audit/cards/statistics/README.md`；AU-003/ADR-0012 的未来 CBO 前置条件

## 背景

重写保真审计（AU-022）记录了统计子系统的三个偏离：

1. **单 KV blob 持久化**：`Domain::persist_stats()` 将 `Handle::encode()` 生成的整份快照写入单个 `mstats` 键，`load_stats()` 整块解码。任意一次 `ANALYZE` / `LOAD STATS` / `DROP STATS` / `DROP DATABASE` 都会全量重写所有表；没有增量写、没有 per-table 删除，统计行也没有对应的“表级事务可见性”；被软删除（`DROP STATS`）的统计不会跨重启保留。
2. **会话变量全局化**：`tidb_analyze_version` 在 TiDB 是 session-scoped 变量，但 `SET @@tidb_analyze_version = 1` 被写进 `Domain.analyze_version: AtomicU64`，并发会话的最后写入覆盖所有会话；`AnalyzeExec` 直接读取该全局值。
3. **调试残留**：`range_est.rs` / `explain.rs` / `planbuilder.rs` 热路径读取 `SEALDB_DEBUG_EST` 并向 stderr 打印调试信息（AU-007 同族）；`range_est` 注释以复现 TiDB EXPLAIN `estRows` 为目标，属于测试对齐导向的表述。

审计卡遗留说明：stats v2 完整估计中的 CMSketch / 相关性统计仍为延后子集，`range_est` 的数值公式本身是对齐 TiDB `GetIndexRowCountForStatsV2` 的实现，本轮不改变其数值行为（否则会破坏 255 套回归）。

## 决策

1. **统计表按表分键持久化**：
   - 每张表一条 Storage 键 `mtabstats:<db>\0<table>`（db/table 统一小写），载荷为单表 JSON 快照（`PersistTable`，新增 `dropped` 标记以持久化 `DROP STATS` 后的软删除行）；键前缀常量 `STATS_TABLE_KEY_PREFIX` 与扫描上界 `stats_table_scan_end()` 由 `sealdb-statistics` 导出。
   - 旧版 `mstats` 单 blob 保留为**只读迁移源**：`Domain` 启动加载时若发现旧键，在同一存储事务内把全部表（含软删除行）改写为分表键并删除旧键；此后不再写入 `mstats`。
   - 集成测试 harness `reset_tikv_schemas` 改为扫描并删除 `mtabstats:` 前缀键及旧键。
2. **增量 + 单事务提交**：
   - `Handle` 维护 dirty / removed 集合（`update`、`update_merge`、`add_modify`、`soft_delete` 标记 dirty；`delete`、`delete_database` 标记 removed）。
   - `Handle::drain_changes()` 在持有 inner/dropped/changes 锁时返回本次需要写入或删除的 `(key, Option<payload>)` 队列并清空队列；`Domain::persist_stats()` 在 `stats_persist` 互斥锁下取得队列，并在**同一个 KV 事务**中提交所有 `set`/`delete`，避免并发 drain 重排并把每次持久化的可见性限定在一个事务内。
   - `decode_table_entries()` 从分表键恢复 live/dropped 映射；`snapshot_table_entries()` 用于旧快照迁移。
3. **`tidb_analyze_version` 回归会话作用域**：
   - 删除 `Domain.analyze_version` / `Domain::analyze_version()` / `Domain::set_analyze_version()` 全局原子状态。
   - `sealdb-expression` 新增按线程发布的 `ANALYZE_VERSION`（默认 2，取值仅 1/2），`Session::execute_one_inner` 在语句开始时从本会话 `read_session_sysvar("tidb_analyze_version")` 发布；`AnalyzeExec` 读取该线程局部值。`SET` 分支仅记录会话 override，不写跨会话状态。
4. **清理 `SEALDB_DEBUG_EST`**：删除三处热路径环境变量读取与 stderr 调试输出；`range_est.rs` 文件头改为说明其对齐 TiDB stats v2 范围估计公式（保留 CMSketch/相关性未实现的边界记录在文档，不把数值行为当作金样门控）。
5. **保留的范围边界**：CMSketch / 列相关性统计、统计 v2 完整估计子集仍为后续工作；`LOCK STATS` / extended stats / FM sketch 等元数据本轮未纳入分表持久化（保持内存态），后续若要持久化应沿用同一“小键 + 迁移”策略而不是回退单 blob。

## 后果

### 正面

- `ANALYZE` / `LOAD STATS` / `DROP STATS` / `DROP DATABASE` 的统计持久化从 O(所有表) 全量重写降为 O(变更表)，删除表会真正删除对应 KV 键；单事务提交保证多表变更的原子可见性。
- 软删除统计（`DROP STATS`）与 live 统计都能跨重启恢复；旧部署的 `mstats` 快照自动迁移，无需人工清理。
- 并发会话的 `tidb_analyze_version` 互不影响，`ANALYZE` 行为与 TiDB 的 session 语义一致。
- 规划/估计路径移除 `SEALDB_DEBUG_EST` 环境变量读取与 stderr 输出。

### 负面 / 代价

- 每个涉及统计变更的语句会在 Storage 里巡检/写入多条小键（原为单键大 blob）；键数量等于有统计的表数量，需要在元信息/备份路径按前缀处理（集成 harness 已同步）。
- 迁移逻辑保留旧 `mstats` 解码函数用于向后兼容，属于阶段性兼容代码；待确认无旧存储后可在后续版本删除。
- 统计数据格式仍是 JSON 单表快照，`Handle::encode()/decode()` 保留用于旧快照与测试，不代表生产写路径。

## 备选方案

| 方案 | 结论 |
|---|---|
| 保持单 blob，仅增加按表的“逻辑 dirty”并在 blob 内合并 | 仍全量重写大 blob，不满足分表化/增量目标；拒绝 |
| 直接改成每表多行（stats_meta/buckets/topn 分键） | 与 TiDB 表结构更贴近，但需要重构统计表的编码/解码与 planner 读取路径，超出本轮范围；接受“每表一个快照键”的中间形态 |
| 把 `tidb_analyze_version` 继续放在 Domain，仅在会话结束时同步 | 并发会话仍然互相覆盖；拒绝 |
| 保留 `mstats` 双写以兼容旧版本 | 双写回退到全量 blob 写放大，且旧键可能复活已删除表；改为一次性迁移后只写分表键 |

## 验证方式

- `cargo test -p sealdb-statistics`（新增 `drain_changes_writes_only_dirty_and_removed_tables`、`table_entries_round_trip_live_and_dropped`）、`cargo test -p sealdb-domain`（新增 `stats_persist_per_table_and_migrate_legacy_blob`）。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo clippy -p sealdb-planner --features cascades-scaffold --all-targets -- -D warnings`。
- `cargo test --workspace --exclude sealdb-integrationtest` 全绿。
- `./tests/integrationtest/run-tests.sh -s memory` 全量回归（统计相关 `statistics/handle`、`statistics/integration`、`statistics/lock_table_stats`、`executor/analyze` 先单独复测）。
- `rg -n "SEALDB_DEBUG_EST" pkg --glob '*.rs'` 无生产命中。

## 参考

- `project/audit/ledger.md` AU-022 / AU-007
- `project/audit/cards/domain/domain.md`
- `project/audit/cards/statistics/README.md`
- `pkg/statistics/handle/mod.rs`、`pkg/domain/domain.rs`、`pkg/expression/evaluator.rs`、`pkg/executor/analyze.rs`
