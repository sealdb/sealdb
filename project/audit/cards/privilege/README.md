# 包级审计结论：pkg/privilege

- **审计日期**：2026-12-29（Phase 2 / Wave 4）
- **规模**：2 个 `.rs` 文件、3,264 行（`privilege.rs` 3,252）
- **Cards**：`privilege.md`

## 包级结论：`simplified`

- 权限模型覆盖面较广（全局/库/表/列/动态权限、角色、`GRANT OPTION`、口令策略），但：
  1. 持久化已按账号 KV 键增量提交（ADR-0024，AU-027 部分修复）；仍无 SQL 事务内可见性/回滚（AU-027，S1/S2，P2）；
  2. 权限检查依赖线程局部用户/角色（S2，P2）；
  3. 认证插件仅名称白名单，无 LDAP/auth_socket/token 后端认证（S2，P2）；
  4. `Manager` 单锁保护读写（S2，P3）。
