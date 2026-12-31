# ADR-0017: `ALTER TABLE ALGORITHM` 严格解析契约（AU-021 部分）

- 状态：**accepted**
- 日期：2026-12-31
- 关联：AU-021；`project/reports/rewrite-audit/rewrite-audit-report.md` §5.4 第 4 步

## 背景

SealDB 的 parser bridge 将 `ALTER TABLE … ALGORITHM=…` 降级为
`AlterTableSpec::Algorithm(String)`，此前 `pkg/ddl/alter.rs` 对 `Algorithm`/`Lock`
一律静默忽略。TiDB 的 `ResolveAlterTableSpec`（`pkg/ddl/executor.go`）会在执行前按
`ResolveAlterAlgorithm`（`pkg/ddl/ddl_algorithm.go`）检查每个有效 spec：
- `ADD INDEX` / `ADD CONSTRAINT` 只支持 `INPLACE`；
- 其余操作默认且只支持 `INSTANT`；
- 若请求算法可升级到更优支持算法，则成功并追加 1846 warning；
- 若请求算法无法满足（例如 `ADD INDEX … ALGORITHM=INSTANT`），返回 1846 error。

## 决策

1. 在 `sealdb-ddl` 新增纯函数
   `alter::resolve_alter_algorithm_warnings(&AlterTableStmt) -> Result<Vec<(i32, String)>>`，
   复刻 TiDB 规则：
   - 最后出现的 `ALGORITHM` spec 生效（`DEFAULT` 视为未指定）；
   - `Algorithm`/`Lock` spec 本身忽略（与 TiDB `isIgnorableSpec` 一致）；
   - `AddIndex`、`AddForeignKey`、`AddCheck` 支持 `INPLACE`，其他 spec 支持
     `INSTANT`；
   - 请求 `COPY`/`INPLACE` 落到更优支持算法时返回 1846 warning；
     请求 `INSTANT` 而仅支持 `INPLACE`（或等价无法满足）时返回 1846 error；
   - error/warning 文案与 TiDB 一致：
     `ALGORITHM=<X> is not supported. Reason: Cannot alter table by <X>. Try ALGORITHM=<Y>.`
2. `alter_table` 在任何目标表/数据库解析之前调用该函数，使 1846 优先于 1146/1049，
   与 TiDB `AlterTable` 先执行 `ResolveAlterTableSpec` 的顺序一致。
3. `pkg/errno` 新增 `ERR_ALTER_OPERATION_NOT_SUPPORTED_REASON = 1846`。
4. `session.rs` 在成功语句的警告汇总阶段对 `Statement::AlterTable` 追加该函数返回的
   warning，使 `SHOW WARNINGS` / `@@warning_count` 与 TiDB 对齐；失败路径仍由
   `alter_table` 的 error 阻止执行。
5. `LOCK` 维持 TiDB 语义：解析阶段只接受 `DEFAULT|NONE|SHARED|EXCLUSIVE`，
   DDL 阶段忽略（不新增额外限制）；真正不阻塞的在线 DDL 仍属后续架构工作。
6. parser bridge 为实现 sqlparser 无法直接解析的 `ALTER TABLE` 子句而合成的
   `ALGORITHM=INPLACE` 占位改为 `ALGORITHM=DEFAULT`，避免被误判为用户请求并产生
   虚假的 1846 warning（不改变显式 `ALGORITHM=INPLACE` 的 AST 与语义）。

## 后果

### 正面

- `ALTER TABLE … ALGORITHM=INSTANT` 不再对 `ADD INDEX` 静默成功，而是返回 TiDB 对齐的
  1846；`COPY`/`INPLACE` 升级路径产生可观察的 1846 warning，且不再继续持有“误导性”
  空操作语义。
- 规则集中在一个无副作用的解析函数中，可被 DDL、session 与未来异步 job 预检复用。

### 负面 / 代价

- 仍为同步就地 DDL；`ALGORITHM=INSTANT/INPLACE` 的差异只体现在接受/报错/告警层面，
  不改变执行耗时或锁范围。
- `ALTER TABLE` 无有效 spec（只有 `ALGORITHM`/`LOCK`）时不产生告警，保持 TiDB 行为。

## 备选方案

| 方案 | 结论 |
|---|---|
| 继续忽略 `ALGORITHM/LOCK` | 与 TiDB 语义背离，`ADD INDEX … ALGORITHM=INSTANT` 静默成功 |
| 拒绝所有非 `DEFAULT` 算法 | 会破坏 TiDB 的 warning 兼容路径（`COPY` 升级为 `INSTANT/INPLACE`） |
| 在 parser 层报错 | parser 不持有表结构/操作约束，且无法产生 warning；放 DDL 入口更贴近 TiDB |

## 验证方式

- `cargo test -p sealdb-ddl --lib alter_algorithm_resolution_matches_tidb`
  （error/warning 文案、`ADD INDEX` 与普通 spec 差异、最后 `ALGORITHM` 生效、
  混合语句、`LOCK` 不影响）。
- `cargo test -p sealdb-session --lib test_alter_table_algorithm_resolution_warnings_and_error`
  （1846 错误、warning 汇总、无 warning 路径）。
- 全量 memory 集成/workspace 单测与 `cargo fmt`/`clippy`/`audit_gate.py`。

## 参考

- TiDB `pkg/ddl/executor.go` `ResolveAlterTableSpec`、`isIgnorableSpec`
- TiDB `pkg/ddl/ddl_algorithm.go` `ResolveAlterAlgorithm`、`getProperAlgorithm`
- `pkg/ddl/alter.rs`、`pkg/session/session.rs`、`pkg/errno/errcode.rs`
- `project/audit/cards/ddl/alter.md`、`project/audit/ledger.md` AU-021
