# ADR-0025: 密码/摘要原语改用标准 RustCrypto crate（AU-027 部分）

- 状态：**accepted**
- 日期：2027-01-01
- 关联：AU-027；`project/audit/cards/privilege/privilege.md` P3 手写密码学、`project/audit/ledger.md` AU-027；ADR-0024

## 背景

审计发现三处手写摘要实现分散在多个 crate：

- `pkg/privilege/privilege.rs` 的 `sha1_digest`（`mysql_native_password` 存储哈希与
  `authentication_*` 密码编码）；
- `pkg/expression/evaluator.rs` 的 `sha1_digest`（SQL `SHA()`/`SHA1()`/`PASSWORD()`）；
- `pkg/meta/model/key_hash.rs` 的 `md5`（SQL `MD5()`）。

手写密码学原语属于 D11 代码健康与正确性风险，且多处重复实现。

## 决策

1. 工作区依赖新增 `sha1 = "0.10"` 与 `md-5 = "0.10"`（RustCrypto，复用既有
   `digest 0.10` 依赖树），由对应 crate 声明依赖：
   - `pkg/privilege`、`pkg/expression` 增加 `sha1.workspace = true`；
   - `pkg/meta` 增加 `md-5.workspace = true`。
2. 三处手写实现删除，改为调用 crate 的 `Digest` 实现，保持外部函数签名与调用点不变：
   - `privilege::sha1_digest(&[u8]) -> [u8; 20]` 返回 `Sha1::digest(data).into()`；
   - `evaluator::sha1_digest(&[u8]) -> Vec<u8>` 返回 `sha1::Sha1::digest(data).to_vec()`；
   - `key_hash::md5(&[u8]) -> [u8; 16]` 返回 `Md5::digest(bytes).into()`。
3. 新增 `mysql_native_password` 已知向量断言
   （`"123456"` → `*6BB4837EB74329105EE4568DDA7DC67ED2CA2AD9`）验证替换后字节级兼容。

## 后果

### 正面

- 密码学哈希由标准实现提供，删除约 170 行手写轮函数与填充逻辑，消除两处 SHA-1 重复。
- 锁定 MySQL/TiDB 兼容的已知密码哈希向量，避免后续修改破坏协议。

### 负面 / 代价

- 新增两个小依赖（均在既有 `digest` 生态内，已由 `Cargo.lock` 管理）。
- `privilege` 仍保留 `spaced_json`/`hex_upper` 等格式化辅助与 `constant_time_eq`，`key_hash`
  仍保留简单 CRC-32 实现，均非密码学摘要，不在本次范围。

## 验证方式

- `cargo test -p sealdb-privilege -p sealdb-meta -p sealdb-expression --lib`；
- `cargo test --workspace --exclude sealdb-integrationtest`；
- `./tests/integrationtest/run-tests.sh -s memory` 255/255；
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、
  `python3 project/scripts/audit_gate.py`。

## 参考

- `pkg/privilege/privilege.rs`、`pkg/expression/evaluator.rs`、`pkg/meta/model/key_hash.rs`
- `project/audit/cards/privilege/privilege.md`、`project/audit/ledger.md` AU-027
- ADR-0024
