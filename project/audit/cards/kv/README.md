# 包级审计结论：pkg/kv

- **包/层级**：T1 · `pkg/kv`（5 文件 / 1,304 行：`kv.rs`、`key.rs`、`txn.rs`、`mem.rs`、`lib.rs`）
- **包级结论**：`simplified`
- **覆盖**：Phase 4 profile 反查精读 `mem.rs`（`begin_txn`/`begin_stale`/`begin_stale_at`/`refresh_snapshot`/`commit`/`MemTransaction`）
- **关键发现**：
  - AU-033（P1）：默认 `MemStorage` 每次事务开始克隆整个 `BTreeMap<Vec<u8>, Vec<VersionedValue>>` 快照（`mem.rs:79-99`），并在全局 `Mutex<Store>` 内执行；事务语义（冲突检测/保存点/stale read）功能可工作，但 E5 实测点查 33× 慢、8 线程并发 87 vs 12,169 QPS，profile ~79% 采样在快照 clone/drop。
  - 模块无 DB 门控、无模拟分支；主要限制为单机内存模型与 O(数据量) 事务开销。
- **修复方向**：以不可变版本树/Arc COW 或按版本号惰性读取替代整库 clone，并拆分读写快照锁。
