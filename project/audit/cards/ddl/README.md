# 包级审计结论：pkg/ddl

- **审计日期**：2026-12-29（Phase 2 / Wave 3）
- **规模**：15 个 `.rs` 文件、18,333 行（`alter.rs` 5,278、`create_table.rs` 4,435、`partition.rs` 3,953）
- **Cards**：`alter.md`、`create_table.rs.md`、`partition.rs.md`

## 包级结论：`simplified`

| 维度 | 评级 | 依据 |
|---|---|---|
| 结构一致性（D1/D2/D3） | 中 | 文件/职责与 TiDB `ddl_api`/`partition`/`table` 对应；原 `fold_extract_year` 绕过已移除（ADR-0016），`DEFAULT_EXPR_MARKER` 哨兵已改为结构化 `ColumnDefault`（ADR-0021） |
| 算法性能（D5/D7） | 中低 | 同步就地 DDL、域锁全程持有、行级校验改为预编译表达式（ADR-0016）、无分批/限速 |
| 简化/模拟（D8/D9） | 中低 | ALGORITHM/LOCK 仅接受不生效、SUBPARTITION 剥离、无多 schema state、生成列变更缺口 |
| 生产成熟度（D10/D11） | 低 | job 历史已持久化（成功/失败，ADR-0016/0019），无异步队列/进度/取消/重启续跑、无在线 DDL；调试 env |
| 覆盖/扩展（D12） | 中 | 校验错误码覆盖面大 |

## 优先事项

1. **P1**：DDL 同步执行/域锁/全量元数据重写（AU-020）。
2. **P1**：文件头自述缺口（生成列变更、嵌套子分区、多 schema state）（AU-021）。
3. **P2**：SUBPARTITION 剥离（`fold_extract_year` 兜底、文本级 CHECK 校验与序列默认值哨兵已分别于 ADR-0016/ADR-0021 移除）（AU-021/AU-004）。
4. **P3**：`SEALDB_DEBUG_REPART` 等调试开关。


## 修复进展（2026-12-31，ADR-0016）

- AU-021 部分：删除 `partition.rs` 的 `fold_extract_year`；EXCHANGE PARTITION 的 CHECK 校验改为每表编译一次表达式后逐行求值。
- AU-020 部分：DDL job 历史（成功 job）随 meta 持久化并在重启/重载恢复（见 `domain/domain.md` §7）。

## 修复进展（2026-12-31，ADR-0017）

- AU-021 部分：`ALTER TABLE ALGORITHM` 按 TiDB `ResolveAlterTableSpec` 严格解析（支持矩阵、最后 spec 生效、1846 warning/error、session 警告汇总）；`LOCK` 维持 TiDB 忽略语义。见 `alter.md` §7。

## 修复进展（2026-12-31，ADR-0019 / ADR-0020）

- AU-020 部分：`Domain.inner` 拆分为 `RwLock<Inner>`（只读元数据/历史/序列检查并发，DDL/allocator 写入独占）；失败 DDL 作业（`Cancelled`）随 meta `DDLJobs` 持久化（保留 TiDB 多对象 DROP 的部分执行语义，不回滚整份 meta 快照）；`Domain::persist_meta` 改为差量键写入（ADR-0020）。见 `domain/domain.md` §8、`meta/meta.md` §6。

## 修复进展（2026-12-31，ADR-0021）

- AU-004 / AU-021 部分：`ColumnDef.default` 与 ALTER 默认值改为结构化 `ColumnDefault { text, is_expr }`，删除 `DEFAULT_EXPR_MARKER`（`__sealdb_default_expr__`）文本哨兵；建表/改表/加列路径直接消费 `is_expr` 与 `text`，序列默认值识别只匹配真实 `nextval(` 文本。见 `create_table.rs.md` §6、`alter.md` §8。
