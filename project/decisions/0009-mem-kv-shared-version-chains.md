# ADR-0009: 内存 KV 共享版本链 + 读时过滤快照

- 状态：accepted
- 日期：2026-12-29
- 决策者：SealDB 审计修复
- 关联：rewrite-audit AU-033 / Phase 4 性能基准；D5、D7、D11

## 背景

`MemStorage` 作为默认存储（`--store memory`）承担本地开发、集成测试与内存基准。
审计 AU-033（E1+E5）发现：每次 `begin` / `begin_pessimistic` / stale-read / `refresh_snapshot`
都在全局 `Mutex<Store>` 内执行 `store.data.clone()`，把整个
`BTreeMap<Vec<u8>, Vec<VersionedValue>>` 深拷贝进事务。

Phase 4 实测（20k 行表）：主键点查 13.0 ms（TiDB 0.39 ms，33×）、8 线程并发点查
87 QPS（TiDB 12,169 QPS，140×）；`sample` 中约 79% 采样落在事务开始/结束时
的快照克隆与释放（`clone_subtree` / malloc / free）。

## 决策

1. **版本链全局共享**：`data: RwLock<BTreeMap<Vec<u8>, Vec<VersionedValue>>>`
   作为独立字段保留在 `MemStorage`，所有事务通过 `Arc` 共享同一份已提交版本链，
   事务不再持有私有快照副本。
2. **读时过滤快照**：`MemTransaction` 持有 `read_ts` 与 `SnapshotMode`
   （`ReadTs` / `StaleMillis` / `StaleTs`），在 `get` / `scan` / `scan_first` /
   `scan_snapshot` 与 txn 内加锁读取时对 `VersionedValue` 链过滤，语义与原
   begin 时克隆再裁剪逐条等价。
3. **锁顺序固定**：`commit` 按 `store`（时间戳与行锁）→ `data`（版本链写锁）
   顺序加锁；只读路径只取 `data` 读锁，不持有 `store`，避免死锁并提升并发读扩展。
4. `refresh_snapshot` 仅推进 `read_ts` 并恢复 `SnapshotMode::ReadTs`，不再克隆整库。
5. 保持现有行锁、死锁检测、SAVEPOINT、写冲突检测与 stale-read 语义不变。

## 后果

### 正面

- 点查/插入/索引查询的每事务固定成本从 O(数据总量) 降为 O(1) + O(版本链长度)。
- 并发只读事务共享 `RwLock` 读锁，不再被全局 `Mutex` 串行化。
- 复测：点查 13.01 ms → 1.13 ms，插入 14.14 ms → 1.13 ms，8 线程并发 87 → 1,325 QPS。
- 255 套集成测试（memory）与 `sealdb-kv` 单测全绿。

### 负面 / 代价

- 版本链无限增长（与原实现一致，未引入 GC）；读时多一次谓词过滤，成本随版本数增长。
- 扫表仍持有 `data` 读锁直到结果物化完成，长扫描会阻塞并发写提交（写锁等待）。
- 剩余瓶颈转移到 `Domain::global_override` 全局互斥（sysvar 解析路径）与每语句解析/规划开销，
  需在后续优化中继续消除。

## 备选方案

- 持久化不可变 BTree/Arc 节点（结构性共享）：改动面大，暂不需要。
- 全局 `Mutex<DataMap>` + epoch 复制：仍存在全量复制，不解决根本问题。
- 只对只读事务延迟快照：写事务仍需克隆或版本过滤，复杂度更高。

## 验证方式

- 单元：`pkg/kv/mem.rs` 新增 `test_shared_version_chain_snapshot_isolation`、
  `test_refresh_snapshot_sees_new_commit`、`test_stale_read_after_delete_and_recreate`；
  `cargo test -p sealdb-kv` 11/11 通过。
- 回归：`./tests/integrationtest/run-tests.sh -s memory` → `PASS: memory=255 tikv=0 skipped=0`。
- 基准：`project/reports/rewrite-audit/phase-4/sealdb_after_au033.json` 与
  `sealdb_point_sample_after_au033.txt`。

## 参考

- `project/audit/ledger.md` AU-033
- `project/reports/rewrite-audit/phase-4/benchmark-report.md` §8
