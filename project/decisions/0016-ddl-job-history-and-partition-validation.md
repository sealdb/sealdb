# ADR-0016: DDL 作业历史持久化与分区 CHECK/边界表达式收敛（AU-020/AU-021 部分）

- 状态：**accepted**
- 日期：2026-12-31
- 关联：AU-020、AU-021；`project/reports/rewrite-audit/rewrite-audit-report.md` §5.4 第 4 步

## 背景

审计发现两类 DDL 域简化：

1. **DDL job 仅内存**：`Domain::execute_ddl` 同步执行 DDL，`Inner.jobs: Vec<Job>` 只在进程
   内存；重启后 `ADMIN SHOW DDL JOBS` / `information_schema.ddl_jobs` 历史完全丢失，且
   job id 重新从 1 开始。
2. **分区校验绕过/逐行解析**：
   - `evaluate_constant_bounds` 在 `parse_expr` 失败时用 `fold_extract_year` 手工折叠
     `EXTRACT(YEAR FROM '…')`，绕过 parser bridge；
   - `EXCHANGE PARTITION` 行校验对每一行用字符串比较器 `eval_check_expr` 解释 CHECK
     文本（不支持完整表达式语义且每行重复解析）。

## 决策

1. **DDL job 历史持久化到 meta 前缀**：
   - `pkg/meta` 新增 `DDLJobs` hash 键（`Mutator::put_ddl_job`/`list_ddl_jobs`），记录
     JSON 编码的 `Job`，按 job id 升序保存，最多保留 `MAX_DDL_JOB_HISTORY = 100` 条，
     超出时删除最旧记录；随 `persist_meta` 与 schema 变更在同一 meta 事务中提交。
   - `Domain` 启动加载与 `reload_schema_from_storage` 从 meta 恢复 job 历史；新 job id
     取现有最大 id + 1；`SchemaSnap` 同时快照/恢复 job 列表，使显式事务回滚不会残留
     已回滚的 DDL job。
   - 失败（Cancelled）的 DDL job 仍只在内存保留，不写 meta；异步 owner/lease、多 schema
     state、进度/取消/重试仍属后续工作（本轮不宣称在线 DDL）。
2. **移除 `fold_extract_year` 绕过**：`evaluate_constant_bounds` 只走
   `sealdb_parser::sqlparser_bridge::lower::parse_expr` + `sealdb_expression::eval_expr`；
   `EXTRACT(YEAR FROM '…')` 由 parser bridge 现有 `Expr::Extract` lowering 处理，并补
   parser 单测锁定。
3. **CHECK 约束预编译**：`EXCHANGE PARTITION` 校验前把两侧表的 ENFORCED CHECK 表达式
   各解析一次为 `CompiledCheck`，逐行调用 `sealdb_expression::eval_expr_with_row`；
   仅结果为 FALSE 时拒绝，NULL/UNKNOWN 通过（SQL CHECK 语义），求值错误向上传播。

## 后果

### 正面

- 成功 DDL 的历史在进程重启/跨节点 reload 后仍可通过 `ADMIN SHOW DDL JOBS` 观察，
  job id 单调递增；显式事务回滚与 job 历史保持一致。
- 分区常量边界不再依赖 DDL 侧手工文本折叠；CHECK 校验使用完整表达式求值器且
  每张表只解析一次表达式。

### 负面 / 代价

- 每次成功 DDL 在 meta 事务中多写一条 job 记录（受 100 条上限约束，旧记录被裁剪）。
- 同步 DDL、域级单锁与全量 meta 重写仍在；DDL 失败 job 历史不跨重启保留。

## 备选方案

| 方案 | 结论 |
|---|---|
| 完全复刻异步 DDL owner/job 队列与多 schema state | 工程量 XL，超出本轮；先完成最小持久历史与一致回滚 |
| job 历史单独 KV 前缀事务 | 与 schema 元数据非原子，崩溃窗口可能只写其中一方；复用 meta 事务更简单一致 |
| 保留文本 CHECK 解释器 | 语义不完整（字符串/函数/AND OR 优先级）且每行重解析；改为解析一次 + 求值器 |

## 验证方式

- `cargo test -p sealdb-domain --lib ddl_job_history_tests`（重启恢复、job id 递增、
  rollback 恢复 job 列表）。
- `cargo test -p sealdb-parser --lib parse_expr_lowers_extract_without_ddl_fallback`。
- `cargo test -p sealdb-ddl --lib`；集成套件 `ddl/db_partition`、
  `executor/infoschema_reader`、`infoschema/infoschema`；全量 memory 255/255。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、
  `python3 project/scripts/audit_gate.py`。

## 参考

- `pkg/meta/meta.rs`、`pkg/domain/domain.rs`、`pkg/ddl/partition.rs`、
  `pkg/parser/sqlparser_bridge/lower.rs`
- `project/audit/cards/domain/domain.md`、`project/audit/cards/ddl/partition.rs.md`、
  `project/audit/ledger.md` AU-020/AU-021
