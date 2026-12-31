# ADR-0020: 元数据增量持久化（AU-020 部分）

- 状态：**accepted**
- 日期：2026-12-31
- 关联：AU-020；`project/reports/rewrite-audit/rewrite-audit-report.md` §5.3/§5.4 第 4 步；ADR-0016/0019

## 背景

`pkg/meta/meta.rs` 的 `Mutator` 在内存中保存整个 meta 键值表。`Domain::persist_meta`
此前每次持久化都遍历 `encoded_pairs()` 把全部 meta 键值写入 KV 事务，即使一次 DDL
只修改了少数几个键（db/table hash 字段、版本号、`DDLJobs` 等）。审计域卡将“元数据
每次全量重写”列为 D5/D7 的性能/写放大问题（AU-020）。

## 决策

1. **在 `Mutator` 内记录持久化基线并计算差量**：
   - 新增私有 `persisted: BTreeMap<Vec<u8>, Vec<u8>>`，在 `load_encoded` 载入后设置为
     `kv` 快照；`Mutator::clone`/`SchemaSnap` 同时保留基线，事务回滚恢复一致。
   - 新增 `Mutator::pending_changes()`：返回 `(removed_keys, changed_puts)`；`puts` 只包含
     与基线不同的键值（按值比较），`removed` 来自现有删除集合，二者排序/确定性输出。
   - 新增 `Mutator::commit_changes(removed, puts)`：仅在 KV 事务 `commit()` 成功后调用，
     更新基线并清除已持久化的删除标记；若事务失败/未提交，旧基线保留，下一次
     `persist_meta` 会重试同一批变更。
2. **`Domain::persist_meta` 只写差量键**：
   - 在跨进程 meta 文件锁内取 `pending_changes()`，事务内只对 `removed` 执行
     `delete`、对 `puts` 执行 `set`，提交成功后调用 `commit_changes`。
   - 保留 `encoded_pairs`/`take_removed` 公共方法兼容已有调用/测试；`persist_meta`
     不再使用全量 `encoded_pairs`。
3. **范围边界**：本次只消除“单次持久化全量写回 meta”的写放大；跨进程
   `temp_dir()/sealdb-meta.lock` 文件锁、DDL 同步单写者、`persist_stats` 按表增量键、
   schema lease 与集群态内存化不在本次改动范围内。

## 后果

### 正面

- 单次 DDL/元数据更新只向存储提交变化的键值；DDL 历史记录、schema 版本、表/库字段
  等局部变更不再触发全部 meta 键重写。
- 基线仅在事务提交成功后推进，持久化失败可安全重试，不丢失未提交差量。
- 新增 `pkg/meta` 单测锁定差量计算、提交清空与删除差量行为。

### 负面 / 代价

- `Mutator` 在内存中多保留一份基线 `BTreeMap`（加载/克隆时复制），内存占用约增加一份
  元数据键值索引；`pending_changes` 每次比较全部内存键描述，未改动键仍做 O(键数) 比较
  （无额外 KV 写入/序列化）。
- meta 仍为单文件锁保护的整表内存模型；真正的多节点并发 meta 事务仍 open。

## 备选方案

| 方案 | 结论 |
|---|---|
| 保持全量 `encoded_pairs()` 写回 | 实现最简单但写放大/延迟高；不采用 |
| 在每次 `put/remove_key` 时维护 dirty 集合 | 可避免全键比较，但合并/覆盖/回滚场景更容易漏维护；先用值与基线比较保证正确性 |
| 按 DB/Table 独立 KV 事务 | 改动大且会破坏现有单 meta 事务原子性；后续异步 DDL/多 schema state 再评估 |

## 验证方式

- `cargo test -p sealdb-meta --lib`：新增 `test_pending_changes_only_include_deltas`。
- `cargo test -p sealdb-domain --lib`（含 job 历史重启恢复/失败作业/并发读写）。
- `cargo test --workspace --exclude sealdb-integrationtest`；
  `./tests/integrationtest/run-tests.sh -s memory` 255/255。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、
  `python3 project/scripts/audit_gate.py`。

## 参考

- `pkg/meta/meta.rs`、`pkg/domain/domain.rs`
- `project/audit/cards/domain/domain.md`、`project/audit/cards/meta/meta.md`、`project/audit/ledger.md` AU-020
- ADR-0016、ADR-0019
