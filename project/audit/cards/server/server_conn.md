# 审计卡：`pkg/server/conn.rs` + `pkg/server/server.rs`

- **包/层级**：T3 · `pkg/server`
- **审计日期**：2026-12-29
- **审计人**：audit-agent
- **抽样依据**：T3 包级精读（`conn.go` / `server.go` / `packetio.go` 映射）
- **关联账本**：AU-031

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/server/conn.go`（握手/认证/命令分发） | `pkg/server/conn.rs`（非测试 743 行） |
| 行数（非测试） | `pkg/server/server.go`（监听/连接管理/优雅退出） | `pkg/server/server.rs`（非测试 188 行） |
| 关键类型 | `clientConn`、`Server`、`packetIO` | `Conn`、`Server`、`internal/packetio.rs`（非测试 298 行 / 总 339 行） |
| 关键函数 | `handshake`、`dispatch`、`handleStmtExecute`、`Run` | `authenticate`、`dispatch`、`bind_placeholders`、`serve` |
| 调用链 | `Server.Run → accept → clientConn.handshake → dispatch → session.Execute` | `Server::serve → thread::spawn → Conn::handshake → dispatch → Session::execute` |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定（S0–S4） | 说明 |
|---|---|---|---|---|
| 数据结构 | 完整包协议状态机 + 预处理语句对象 | 基础 MySQL 文本协议 + 行内二进制预处理子集 | S2 | 见下 |
| 主流程/控制流 | 握手→认证→`dispatch`（完整命令集） | 支持 `COM_QUERY/PING/QUIT/INIT_DB/STMT_PREPARE/EXECUTE/CLOSE`；`COM_FIELD_LIST` 等返回 `command {other}`（`conn.rs:265`） | S2 | — |
| 错误分支 | 认证失败按插件/密码给出准确诊断 | 认证错误文本恒为 `(using password: NO)` | S2 | `conn.rs:207,216` |
| 边界语义 | 解析器切分多语句；字符串内 `;` 安全 | 多语句未带 `CLIENT_MULTI_STATEMENTS` 时 `sql.split(';').next()` 截断第一条（`conn.rs:360-363`），破坏含 `;` 的字符串字面量 | S2 | D9 |
| 算法复杂度 | 参数按二进制 `Datum` 绑定执行 | `COM_STMT_EXECUTE` 解析参数（`conn.rs:302-334`）后由 `bind_placeholders`（`conn.rs:585`）拼回 SQL 文本（`datum_sql_literal`，`conn.rs:627-640`）；当前二进制解析仅产出 Null/I64/Bytes；`I64/U64/F64` 走 `to_string`，超出这些的未处理 `Datum` 变体走 `format!("{other:?}")` Debug 格式，`Bytes` 仅替换 `'` | S2 | D1/D8；无真参数化计划绑定/游标 |

## 3. 性能设计评述（非语言本身）

- 算法 / 数据结构差异：预处理语句通过 SQL 文本回填再走完整解析/规划缓存路径，额外引入一次文本构造与解析，而非二进制参数直接绑定。
- 执行模型差异：`serve()` 每条连接 `thread::spawn`（`server.rs:145-155`），非阻塞 accept 50ms 轮询（`server.rs:132-140`），无异步 reactor / 连接池。
- 资源与退化风险：无 `max_connections` 限流、无优雅 drain 等待活跃连接、无 `--status` HTTP；高并发连接创建无背压。`write_binary_resultset`（`conn.rs:335`）列元数据固定 `column_def`（`conn.rs:532`），未下发完整类型/长度/符号细节。
- 实测证据：Phase 4 未单独压测 server 层；行为依据 E1 静态证据与 `AU-031`。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| 认证不校验密码：`authenticate` 仅检查 `privs.skip_grant_table() \|\| privs.user_exists(user)`，握手读出的 `auth_response` 未参与校验；固定发包（`conn.rs:207,216`） | `conn.rs:164-177` | S2 / D9 | P1（AU-031） | E1 |
| 非 `mysql_native_password` 插件仅回切该插件，无 `caching_sha2_password`/TLS 通道认证与 LDAP/token 后端 | `conn.rs:130-135` | S2 / D9 | P1（AU-031） | E1 |
| 多语句 `split(';')` 截断破坏字符串字面量 | `conn.rs:360-363` | S2 / D9 | P1（AU-031） | E1 |
| 预处理参数拼 SQL 文本（非参数化计划绑定） | `conn.rs:302-334,585,627-640` | S2 / D1,D8 | P1（AU-031） | E1 |
| 无连接上限/优雅 drain/状态 HTTP | `server.rs:132-155` | S2 / D7,D10 | P1（AU-031） | E1 |

## 5. 结论

- **模块结论**：`simplified`（基础 MySQL 文本协议可用，认证与参数绑定存在实质语义缺口；不依赖 golden mock）。
- **置信度**：高（读取 `conn.rs:87-190,222-460,585-700` 与 `server.rs:1-188`，行数经 `wc -l` 复核）。
- **未覆盖分支 / 下一步**：TLS 握手、压缩协议、`caching_sha2_password` 与连接治理（限流/drain/status HTTP）待补全；优先落地密码校验与解析器级多语句切分。
- **审核记录**：2026-12-29 建卡；2026-12-29 规范化模板。
