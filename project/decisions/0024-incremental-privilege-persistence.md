# ADR-0024: 权限状态按账号增量持久化（AU-027 部分）

- 状态：**accepted**
- 日期：2027-01-01
- 关联：AU-027；`project/reports/rewrite-audit/rewrite-audit-report.md` §5.4 第 4 步；ADR-0013/0020

## 背景

`pkg/privilege/privilege.rs` 的 `Manager` 保存全部账号/角色/授权状态，`Domain::persist_privileges`
此前每次 `GRANT`/`REVOKE`/`CREATE USER` 等变更后将整个 `Store` 序列化写入单个 KV 键
`mprivilege`。账号数量增长后每条权限语句都产生 O(账号数) 序列化与写放大，且所有变更
落在同一个 KV 键上。

## 决策

1. **按账号与全局记录拆分 KV 键**：
   - 新增前缀 `mpriv:`（扫描上界 `mpriv;`），每个账号 `(user, host)` 一条
     `mpriv:a:<len-prefixed user><len-prefixed host>` JSON 记录（`PersistAccount`），覆盖
     该账号的 grants/role_graph/dynamic/user/default_roles/attributes/require/password_options；
   - 全局记录 `mpriv:g`（`PersistGlobal`）保存角色集合与 `mysql.password_history`。
2. **基于持久化基线的差量提交**：
   - `Manager` 新增 `persisted: Mutex<HashMap<Vec<u8>, Vec<u8>>>`；
     `encode_entries()` 生成规范排序后的当前记录，`pending_persist_changes()` 与基线比较
     产生写入/删除差量，`commit_persist_changes()` 仅在 KV 事务提交成功后推进基线。
   - `Domain::persist_privileges` 在 `privilege_persist` 互斥锁内把差量放进单个 KV 事务；
     未改动账号的记录不重写。
3. **一次性迁移旧快照**：
   - `load_privileges` 发现旧 `mprivilege` 键时先 `decode`，把 `encode_entries()` 结果与
     删除旧键放在同一事务提交；随后加载 `mpriv:` 前缀键并设置基线。
   - 空存储保持 bootstrap 的 `root` 全局 ALL 账号不变（`decode_entries(empty)` 为空操作）。
4. **范围边界**：本次仅解决持久化写放大与旧键迁移；`mysql.*` 授权表仍为内存投影、无 SQL
   事务内可见性，线程局部用户/角色、认证插件后端、`Manager.inner` 单锁与手写密码学原语
   不在本次范围内。

## 后果

### 正面

- `CREATE USER`/`ALTER USER`/`GRANT` 等只写入受影响的账号键（通常 1–2 个 KV 键），不再
  重写全部账号快照。
- 旧存储可自动升级且删除旧键；新格式兼容为空账号（`None` 与空集合区分）。
- 新增 `privilege_persist_per_account_and_migrate_legacy_blob` 覆盖迁移、增量写与重启恢复。

### 负面 / 代价

- `pending_persist_changes` 每次仍序列化当前全部账号记录以与基线比较（与 ADR-0020 相同的
  O(账号数) 内存比较，但只写变化键）。
- 尚未实现 SQL 事务内权限变更可见性/回滚，也未把权限写入纳入 DDL 作业事务。

## 备选方案

| 方案 | 结论 |
|---|---|
| 保持单键 `mprivilege` 全量写回 | 写放大明显；不采用 |
| 直接把权限实现为真实 `mysql.*` 系统表写入 | 与 TiDB 目标一致但需先实现系统表真实存储与事务语义；本次先完成持久化增量层 |
| 在每个变更方法内维护 dirty 集合 | 需改动数十个 `Store` 变更点，易漏；先以快照差量保证正确性 |

## 验证方式

- `cargo test -p sealdb-domain --lib`：`privilege_persist_per_account_and_migrate_legacy_blob`
  覆盖旧 blob 迁移、单账号增量写（未改动键字节不变）、重新加载恢复。
- `cargo test --workspace --exclude sealdb-integrationtest`；
  `./tests/integrationtest/run-tests.sh -s memory` 255/255。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、
  `python3 project/scripts/audit_gate.py`。

## 参考

- `pkg/privilege/privilege.rs`、`pkg/domain/domain.rs`、`tests/integrationtest/src/lib.rs`
- `project/audit/cards/privilege/privilege.md`、`project/audit/ledger.md` AU-027
- ADR-0013、ADR-0020
