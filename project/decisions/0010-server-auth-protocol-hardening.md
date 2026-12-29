# ADR-0010: 服务端认证与 MySQL 协议加固（AU-031）

- 状态：accepted
- 日期：2026-12-29
- 决策者：SealDB 审计修复
- 关联：rewrite-audit AU-031；D1、D5、D8、D9

## 背景

审计 AU-031（E1）指出服务端协议/安全存在六类缺口：握手完全不校验密码、
challenge 为固定常量；非多语句连接按 `sql.split(';').next()` 截断；二进制预编译
参数仅处理少量类型且直接拼 SQL；二进制结果集列元数据固定；连接无线程/数量上限；
注释声明的状态 HTTP 与 graceful drain 未实现。

## 决策

1. **认证与挑战**：每条连接用 `splitmix64`（混合纳秒时间、PID、连接号）生成
   20 字节随机 scramble；实现 `mysql_native_password`
   `SHA1(password) ^ SHA1(scramble || SHA1(SHA1(password)))` 校验，按
   `mysql.user` 的 `user`/`host` 模式匹配登录账号，无密码账号与 `skip-grant-table`
   保持兼容；错误消息按客户端是否携带 `auth_response` 输出 `using password: YES/NO`，
   非 `mysql_native_password` 客户端通过 AuthSwitchRequest 切回原生插件。
2. **多语句切分**：`pkg/parser/prepare.rs` 提供忽略单/双引号、反引号、`#`、`-- `
   与 `/* */` 的顶层分号切分；未设置 `CLIENT_MULTI_STATEMENTS` 时仅执行首个完整语句，
   设置时经 `Session::execute_all` 顺序执行并正确标记 `SERVER_MORE_RESULTS_EXISTS`。
3. **二进制预编译执行**：补齐 `COM_STMT_EXECUTE` 参数类型解析（整数/浮点/DECIMAL/
   DATE/DATETIME/TIMESTAMP/TIME/BIT/YEAR/字符串等，含 unsigned 标志），在
   `new-params-bound-flag = 0` 时复用缓存的参数类型块；每个 `Datum` 变体按语义渲染
   为 SQL 字面量（二进制走 `X'…'`，文本走转义字符串）；结果集列元数据与行编码按列
   实际类型选择 signed/unsigned long、double 或 var-string，仍复用按未绑定 SQL 的
   Domain 计划缓存键。
4. **连接治理**：`ConnTracker` 以原子计数执行 `max_connections` 上限，超限连接在握手前
   返回 MySQL 1040（`ER_CON_COUNT_ERROR: Too many connections`）；`SHUTDOWN` 触发
   `drain_connections` 等待在途连接结束（带超时）；可选 `--status-addr` 暴露
   `GET /status` JSON（连接数、上限、关机标志、运行秒数）。

## 后果

### 正面

- 错误密码登录被拒绝，动态 scramble 避免固定盐重放；兼容无密码账号与跳过授权表模式。
- 含分号的字符串/标识符/注释不再被误切，多语句结果集与 MySQL/PyMySQL 协议兼容。
- 预编译语句按客户端声明类型解码参数、编码结果，参数数量不匹配返回明确错误。
- 连接数可限制、可观测、可在关闭时排空。

### 负面 / 代价

- 预编译执行仍是“类型化 SQL 字面量绑定 + 未绑定 SQL 计划缓存”，尚未走真正的
  参数化执行计划绑定；`COM_FIELD_LIST` 等外围命令覆盖仍不完整。
- 二进制结果集列类型按首个非空值推断，空结果集回退 `VarString`；复杂列（DECIMAL、
  时间）在二进制结果集中仍按字符串编码。
- scramble 使用非密码学 `splitmix64`，满足避免固定盐的基本要求，但未引入 CSPRNG。
- 状态 HTTP 无鉴权（仅应绑定本机/管理网络）。

## 验证方式

- 单测：`sealdb-parser` 85/85（含 `prepare` 切分/占位符/字面量用例）、
  `sealdb-privilege` 2/2（`native_password_auth_response`/`verify_native_password`）、
  `sealdb-server` 18/18（覆盖密码校验、字符串内分号、二进制参数缓存、连接上限、
  状态 HTTP、SHUTDOWN drain）。
- 实测：PyMySQL 连接验证错误密码拒绝、`SELECT 'a;b' AS s` 不截断、多语句返回多个结果集。
- `cargo fmt --all -- --check` 与 `cargo clippy -p sealdb-parser -p sealdb-privilege
  -p sealdb-server --all-targets -- -D warnings` 通过。

## 参考

- `project/audit/ledger.md` AU-031
- `pkg/server/conn.rs`、`pkg/server/server.rs`、`pkg/parser/prepare.rs`、
  `pkg/privilege/privilege.rs`
