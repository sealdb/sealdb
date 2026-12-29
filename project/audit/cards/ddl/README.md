# 包级审计结论：pkg/ddl

- **审计日期**：2026-12-29（Phase 2 / Wave 3）
- **规模**：15 个 `.rs` 文件、18,333 行（`alter.rs` 5,278、`create_table.rs` 4,435、`partition.rs` 3,953）
- **Cards**：`alter.md`、`create_table.rs.md`、`partition.rs.md`

## 包级结论：`simplified`

| 维度 | 评级 | 依据 |
|---|---|---|
| 结构一致性（D1/D2/D3） | 中 | 文件/职责与 TiDB `ddl_api`/`partition`/`table` 对应；但 `fold_extract_year`、`DEFAULT_EXPR_MARKER` 等绕过与哨兵混入 |
| 算法性能（D5/D7） | 中低 | 同步就地 DDL、域锁全程持有、行级校验用文本表达式解析、无分批/限速 |
| 简化/模拟（D8/D9） | 中低 | ALGORITHM/LOCK 仅接受不生效、SUBPARTITION 剥离、无多 schema state、生成列变更缺口 |
| 生产成熟度（D10/D11） | 低 | 无持久化 job、无进度/取消/重启恢复、无在线 DDL；调试 env |
| 覆盖/扩展（D12） | 中 | 校验错误码覆盖面大 |

## 优先事项

1. **P1**：DDL 同步执行/域锁/全量元数据重写（AU-020）。
2. **P1**：文件头自述缺口（生成列变更、嵌套子分区、多 schema state）（AU-021）。
3. **P2**：SUBPARTITION 剥离、`fold_extract_year` 兜底、序列默认值哨兵、文本级表达式校验（AU-021/AU-004）。
4. **P3**：`SEALDB_DEBUG_REPART` 等调试开关。
