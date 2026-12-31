# 审计卡：pkg/privilege/privilege.rs

- **包/层级**：T2 · `sealdb-privilege`（`pkg/privilege` 共 2 文件 3,264 行；`privilege.rs` 3,252 行）
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读 + E2 扫描，Phase 2 / Wave 4）
- **抽样依据**：Wave 4 队列；3,252 行；未登记 manifest；文件头完备性注释
- **关联账本**：AU-027

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/privilege/privilege.go`（`MySQLPrivilege`、`Handle`、`RequestVerification`）+ `pkg/privilege/privileges/*` + `pkg/parser/mysql` + 系统表 `mysql.user/db/tables_priv/columns_priv/global_grants/role_edges/default_roles` | `pkg/privilege/privilege.rs`（3,252 行）+ `lib.rs` |
| 关键类型 | `MySQLPrivilege`（按 user/db/table 索引的缓存）、`UserPrivilege`、`DBPrivilege`、`GlobalPrivilege`、`Manager` | `Manager { skip_grant_table, inner: Mutex<Store> }`（:314）；`Store` 含 `grants/roles/role_graph/dynamic/users/default_roles/attributes/require/password_options/password_history/pending_user_privs/pending_role_edges` |
| 关键函数 | `RequestVerification`、`RequestDBPrivilege`、`ShowGrants`、`CreateUser`、`AlterUser`、`Grant`、`Revoke`、`SetRole`、`CheckPrivilege` | `grant`（:380）、`revoke`（:444）、`resolve_login`（:527）、`create_user`（:574）、`alter_user`（:653）、`drop_user`（:781）、`create_role`（:1072）、`grant_role`（:1167）、`resolve_active_roles`（:1236）、`request_verification*`（:1263-1411）、`show_grants`（:1441）、`encode`（:1884）、`decode`（:2012）、线程局部 `set_thread_user`（:3230） |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| 存储与持久化 | 系统表 `mysql.user` / `mysql.db` / `mysql.tables_priv` / `mysql.columns_priv` / `mysql.global_grants` / `mysql.role_edges` / `mysql.default_roles`，经 SQL 事务写入 TiKV | **按账号 KV 键增量 + 单键 `mprivilege` 仅用于旧快照迁移**（ADR-0024）：`Manager::encode_entries`/`decode_entries` 按账号 `mpriv:a:<user><host>` 与全局 `mpriv:g` 读写，`pending_persist_changes`/`commit_persist_changes` 与持久化基线比较后只写变更/删除键；`Domain::persist_privileges` 在 `privilege_persist` 锁内事务提交并推进基线；旧键 `PRIVILEGE_STORAGE_KEY` 仍可读取并在 `load_privileges` 同事务迁移删除 | **S1 / D5,D10**（已部分修复：仍无 SQL 事务内可见性/回滚；`mysql.*` 授权表是虚拟行投影） | `mysql.*` 授权表行由内存 `Store` 物化（`table_priv_rows`/`column_priv_rows`/`global_grant_rows`/`privilege_rows`/`user_rows` 等） |
| 权限检查上下文 | `sessionctx.Context` 显式传入 `RequestVerification(ctx, ...)` | **线程局部** `CURRENT_USER`/`ACTIVE_ROLES`/`NO_AUTO_CREATE_USER`（:3212-3251），由 `Session` 每语句发布；executor 直接读线程局部 | S2 / D2,D7 | 并行执行器/跨线程场景无法可靠继承（同 AU-019） |
| 权限模型覆盖 | 全局/库/表/列/动态权限、角色继承与默认角色、`SET ROLE`、`GRANT OPTION`、`REQUIRE`、`PASSWORD EXPIRE`、账号锁定、口令历史、资源组等 | 列权限、动态权限（`GlobalGrantRow`、`has_dynamic_priv` :2159）、`GRANT OPTION`、角色图 `role_graph`、默认角色、口令历史/策略（`PasswordPolicy` :73、`validate_password_policy` :2753）、`REQUIRE`、属性 JSON（`UserAttributes`）、`SHOW GRANTS` 文本（:1441）、`mysql.user` 同步钩子（`pending_user_privs`）均实现 | S1 | 覆盖面较广；文件头 :4 自述 “Completeness wave: dynamic privileges, column grants, LDAP, auth plugins”，但代码已含动态/列权限（注释可能滞后，需核对 LDAP/auth 插件实际实现） |
| 认证插件 | 完整插件框架（native/caching_sha2/sm3/auth_socket/tidb_auth_token/LDAP simple/sasl） | `KNOWN_AUTH_PLUGINS`（:2720-2727）仅做**名称白名单校验**（未知返回 1524）；`encode_password_for_plugin`（:2802）按插件名选择编码；LDAP 无后端连接/认证逻辑 | **S2** / D8,D9 | 接受 `authentication_ldap_*` 等插件名但无 LDAP 校验/认证执行路径（需确认 server 登录是否真校验） |
| 密码编码 | 各插件标准哈希/加盐 | `encode_native_password`、`hex_upper`、`spaced_json`/`json_string` 保留；摘要改用标准 crate（ADR-0025）：`sha1_digest` 委托 `sha1::Sha1`，`pkg/expression` 的 SHA-1 与 `pkg/meta/model/key_hash.rs` 的 MD5 同步去手写 | S1（已修复摘要原语） | 已用 MySQL 已知密码向量验证字节兼容；格式化辅助与 `constant_time_eq` 仍本地实现 |
| `mysql.*` 虚拟表行 | 真实表 | 由内存 `Store` 物化 `*_rows()` 结构 | S1 | 读路径对齐 `SHOW GRANTS`/`mysql.user` 查询 |
| 身份/主机解析 | `resolveLogin` 按 host 模式匹配 | `resolve_login`（:527）+ `host_pattern_matches`（:2698，通配符 `%`/`_` 匹配） | S1 | 常规实现 |

### 2.1 关键信号核实（E1）

- `privilege.rs:1-5` 文件头自述职责与 completeness wave。
- `privilege.rs:314-380`：`Manager` 及构造，root 预置全局 ALL。
- `privilege.rs:1884-2158`：`encode`/`decode` 全量快照（`PersistSnapshot` 结构），持久化键见 `PRIVILEGE_STORAGE_KEY` :20。
- `privilege.rs:2720-2735`：`KNOWN_AUTH_PLUGINS` 白名单校验，仅检查名称存在。
- `privilege.rs:3212-3251`：线程局部用户/角色。

## 3. 性能设计评述（非语言本身）

- **全量 blob 持久化**：每次 `GRANT`/`REVOKE`/`CREATE USER` 等触发 `Domain::persist_privileges` 全量序列化写单个 KV（与元数据/stats 同类模式），用户/`GRANT` 数量增大后 O(N) 写放大。
- **检查路径加锁**：`Manager.inner: Mutex<Store>`；每条语句权限检查 `request_verification*` 需持锁查表，写操作与检查互斥。TiDB 读路径通常无锁（不可变快照/原子指针切换）。
- **动态权限/角色解析**：`has_column_priv`（:2647）、`has_priv`（:2627）遍历授权项与角色链；角色层级深时重复计算（未见缓存）。
- 线程局部读取有轻微开销，非主要瓶颈。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| 权限状态原以单 KV blob（`mprivilege`）全量持久化；**已修复（2027-01-01，ADR-0024）**：改为按账号键增量提交 + 持久化基线，旧键启动时迁移；仍无 SQL 事务内可见性/回滚 | `privilege.rs`、`domain.rs` `persist_privileges`/`load_privileges` | S1 / D5,D10 | P2 | E1（AU-027 partial） |
| 权限检查依赖线程局部用户/角色，而非显式 Context | `privilege.rs:3212-3251`；`session.rs` 每语句发布 | S2 / D2,D7 | P2 | E1 |
| 认证插件仅名称白名单 + 密码编码，无 LDAP/auth_socket/token 等后端认证实现 | `privilege.rs:2720-2735,2802` | S2 / D8,D9 | P2 | E1 |
| `Manager.inner` 读写单锁保护，检查与变更互斥 | `privilege.rs:316,1263-1411` | S2 / D7 | P3 | E1 |
| 手写密码学（`sha1_digest`/native password 编码）；**已修复（2027-01-01，ADR-0025）**：`sha1_digest` 改用 `sha1` crate，并同步替换 `expression` 的 SHA-1 与 `meta::key_hash` 的 MD5 手写实现，补已知向量单测 | `privilege.rs`、`expression/evaluator.rs`、`meta/model/key_hash.rs` | S1 / D11 | P3 | E1 |

## 5. 结论

- **模块结论**：`simplified`
- **置信度**：中高（持久化、线程局部、插件白名单已 E1；3,252 行中 `show_grants`/密码策略细节未逐行对照）
- **未覆盖分支 / 下一步**：
  1. 核对 server 登录路径是否真正执行密码/插件校验（还是只做 `resolve_login`）。
  2. 抽取 `SHOW GRANTS`、列权限、动态权限、角色继承用例与 TiDB 差分。
  3. 评估大账号数下权限检查锁竞争（Phase 4）。
