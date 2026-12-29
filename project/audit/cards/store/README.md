# 包级审计结论：pkg/store

- **包/层级**：T1 · `pkg/store`（17 文件 / 5,307 行，42 个测试；对照 TiDB `pkg/store` 82 文件 / 30,912 行，行数比 0.17×）
- **包级结论**：`simplified`
- **覆盖**：自动扫描 100% 文件；`cop_client`/`table_reader`/`distsql` 调用链经 `cards/executor/cop_client.md`、`cards/executor/distsql.md` 精读。
- **关键发现**：
  - AU-012（D6/P1）：远程 Cop/BatchCop/MPP 默认关闭，由 `SEALDB_USE_COP_RPC`/`SEALDB_USE_BATCH_COP`/`SEALDB_USE_MPP` 才启用；远程路径未完整实现 Region 重试、真实 handle、并发 gather，失败回退本地扫描。
  - AU-020：默认内存/单 blob 持久化链路；`--store tikv` 路径以本地/简化 mock 为主，未见跨机分布式事务/PD Region 路由的完整实现。
- **限制**：无真实 TiKV/PD 集群环境，TikV 路径仅静态确认，列入 Phase 3/4 延后项。
