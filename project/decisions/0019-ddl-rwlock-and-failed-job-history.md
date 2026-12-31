# ADR-0019: DDL 域锁读写拆分与失败作业历史持久化（AU-020 部分）

- 状态：**accepted**
- 日期：2026-12-31
- 关联：AU-020；`project/reports/rewrite-audit/rewrite-audit-report.md` §5.3/§5.4 第 4 步；ADR-0016

## 背景

ADR-0016 把成功的 DDL 作业历史持久化到 meta `DDLJobs` hash，但留下两个明确的并发/
可观测性缺口：

1. `Domain.inner` 仍是单一 `Mutex<Inner>`：`infoschema()`、`ddl_jobs()`、`schema_snap()`、
   `peek_auto_id()`/`peek_auto_random()`、`next_global_auto_id()`、`check_sequence()` 等只读
   路径与 DDL/allocator 写路径互斥串行，多个查询同时读取信息模式也竞争同一把锁。
2. DDL 失败时：`Domain::execute_ddl` 先把 `JobState::Cancelled` 写入内存 `inner.jobs`，
   随后 `result?` 提前返回，不写 `DDLJobs`，因此失败作业跨重启丢失。

## 决策

1. **把 `Domain.inner` 的互斥锁改为读写锁**：
   - 字段类型改为 `RwLock<Inner>`。
   - 只读路径使用共享读锁：`infoschema()`、`schema_snap()`、`ddl_jobs()`、
     `peek_auto_id()`、`peek_auto_random()`、`next_global_auto_id()`、`check_sequence()`。
   - 写入路径使用独占写锁：`execute_ddl()`、`reload_schema_from_storage()`、
     `persist_schema()`、`restore_schema()`、各类 auto-id/handle/auto-random 分配与 rebase、
     `next_sequence_value()`/`set_sequence_value()`。DDL 仍是同步单写者执行。
   - 不改变 `Mutator`/`InfoSchema` 的持久化边界；本次只消除读写之间的不必要互斥。
2. **失败 DDL 作业持久化，保留 TiDB 一致的失败副作用语义**：
   - 失败作业写入内存 `inner.jobs`（`JobState::Cancelled` + `end_time`），并通过
     `Mutator::put_ddl_job` 写入 `DDLJobs`；autocommit（`persist=true`）立即持久化，
     显式事务（`persist=false`）沿用 `defer_persist`，提交时统一持久化、回滚时由
     `SchemaSnap::restore_schema` 一并撤销。
   - **不**在失败时回滚 `inner.meta` 到 DDL 前快照：TiDB 的多对象 DROP（如
     `DROP SEQUENCE seq, missing`）在先访问到的对象上会先执行删除再报告缺失对象错误，
     集成用例 `ddl/sequence` 依赖该语义；恢复整份 meta 快照会回退已删除对象并导致
     后续语句行为偏离。其余 helper 仍由自身先校验后修改。
   - 该决定更新 ADR-0016 中“失败（Cancelled）的 DDL job 仍只在内存保留”的条款；ADR-0016
     其余部分继续有效。
3. **范围边界**：本轮仍不实现异步 owner/job 队列、多 schema state、进度/取消/重试、或
   `inner` 内部分字段的进一步拆分；这些仍是 AU-020/AU-021 的后续 XL 工作。

## 后果

### 正面

- 仅读取信息模式/schema 快照/作业列表/序列检查/自增至高水位的并发请求不再彼此互斥；
  DDL 写者仍阻塞读者，读写语义与之前一致（不会读到半提交 DDL）。
- 失败的 DDL 作业在重启或跨节点 reload 后仍可在作业历史中观察，且与 TiDB 的多对象
  DROP 部分执行语义保持一致。
- 新增并发读写与失败作业持久化单测，锁定锁读写拆分和失败作业持久化行为。

### 负面 / 代价

- 写路径（DDL、auto-id 分配、显式事务提交/回滚）仍由一把独占写锁串行；`persist_meta`
  仍全量重写 meta，异步 owner/状态机等架构缺口未变。
- 失败 DDL 若已部分修改 meta，这些部分修改会随失败作业一同被持久化（与 TiDB 观察到的
  行为一致，但不提供整条语句原子回滚）。

## 备选方案

| 方案 | 结论 |
|---|---|
| 保持 `Mutex<Inner>` 只补失败 job 持久化 | 只读路径仍全部串行；不采用 |
| 将 `Inner` 拆成多把锁/不可变 schema 快照 | 更接近 TiDB 但改动大且需重新审计锁顺序；本轮先以 `RwLock` 最小拆分 |
| 失败时恢复 DDL 前 meta 快照 | 回退 `DROP SEQUENCE a, missing` 已删除对象，破坏 `ddl/sequence` 集成契约；不采用 |

## 验证方式

- `cargo test -p sealdb-domain --lib`：覆盖 `ddl_job_history_tests`（含失败作业重启恢复）
  与 `inner_rwlock_tests`（并发读 + DDL 写完成）。
- `cargo test --workspace --exclude sealdb-integrationtest`；
  `./tests/integrationtest/run-tests.sh -s memory` 255/255。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、
  `python3 project/scripts/audit_gate.py`。

## 参考

- `pkg/domain/domain.rs`、`pkg/meta/meta.rs`、`pkg/ddl/ddl.rs`、`pkg/ddl/sequence.rs`
- `project/audit/cards/domain/domain.md`、`project/audit/ledger.md` AU-020
- ADR-0016、`project/reports/rewrite-audit/rewrite-audit-report.md` §5.3/§5.4
