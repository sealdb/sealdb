# 架构决策记录（ADR）

> 每个 ADR 记录一个**难以逆转**或**影响多模块**的决策。  
> 状态：`proposed` / `accepted` / `superseded` / `rejected`。  
> 新 ADR 编号递增；不要删除旧 ADR，用 `superseded by ADR-xxxx` 标记。

## 模板

```markdown
# ADR-XXXX: 标题

- 状态：proposed
- 日期：YYYY-MM-DD
- 决策者：
- 关联：requirements Cx / roadmap Phase x

## 背景
## 决策
## 后果
### 正面
### 负面 / 代价
## 备选方案
## 验证方式
## 参考
```

## 索引

| ADR | 标题 | 状态 |
|---|---|---|
| [0001](./0001-rust-rewrite-reuse-pd-tikv.md) | Rust 重写计算层并复用 PD/TiKV | accepted |
| [0002](./0002-single-crate-first.md) | Workspace 按顶层包粒度拆分 | accepted |
| [0003](./0003-sqlparser-bridge.md) | sqlparser-rs + AST lowering | accepted |
| [0004](./0004-tikv-client-strategy.md) | TiKV 客户端：tikv-client 优先，kvproto 兜底 | accepted |
| [0005](./0005-oracle-differential-testing.md) | 以参考实现为 Oracle 的差分测试 | accepted |
| [0006](./0006-toolchain-edition-msrv.md) | Rust 1.99.1 / Edition 2024 | accepted |
| [0007](./0007-legacy-code-disposition.md) | 旧 Rust 脚手架归档后删除 | accepted |
| [0008](./0008-no-production-golden-gates.md) | 生产路径禁止金样门控（去模拟化基线） | accepted |
| [0009](./0009-mem-kv-shared-version-chains.md) | 内存 KV 共享版本链 + 读时过滤快照 | accepted |
| [0010](./0010-server-auth-protocol-hardening.md) | 服务端认证与 MySQL 协议加固（AU-031） | accepted |
| [0011](./0011-having-pushdown-structured-estimation.md) | HAVING 下推估算与 EXPLAIN 文本解耦（AU-029） | accepted |
| [0012](./0012-rbo-only-physical-planning.md) | 物理计划选择明确为 RBO-only（Cascades 骨架退出生产入口，AU-003） | accepted |
| [0013](./0013-per-table-stats-persistence.md) | 统计按表持久化 + `tidb_analyze_version` 会话隔离（AU-022） | accepted |
| [0014](./0014-plan-nodes-carry-no-display-fields.md) | 计划层不承载展示字段（AU-004/AU-013/AU-028） | accepted |
| [0015](./0015-distributed-storage-scope.md) | 分布式存储接入范围：单机 KV 默认 + Cop RPC opt-in + BatchCop/MPP 显式拒绝（AU-012） | accepted |
| [0016](./0016-ddl-job-history-and-partition-validation.md) | DDL 作业历史持久化与分区 CHECK/边界表达式收敛（AU-020/AU-021 部分） | accepted |
| [0017](./0017-alter-algorithm-strict-resolution.md) | `ALTER TABLE ALGORITHM` 严格解析契约（AU-021 部分） | accepted |
| [0018](./0018-parser-evolution-parse-context.md) | 解析器演进路线与显式 `ParseContext`（AU-025 部分） | accepted |
| [0019](./0019-ddl-rwlock-and-failed-job-history.md) | DDL 域锁读写拆分与失败作业历史持久化（AU-020 部分） | accepted |
| [0020](./0020-incremental-meta-persistence.md) | 元数据增量持久化（AU-020 部分） | accepted |
| [0021](./0021-structured-column-default-expression.md) | 结构化列默认值表达式与哨兵消除（AU-004/AU-021 部分） | accepted |
| [0022](./0022-explicit-parser-session-modes.md) | 解析会话模式与 `ANSI_QUOTES` 显式上下文（AU-025 阶段 2） | accepted |
| [0023](./0023-generated-column-ast-validation.md) | 生成列表达式校验改为 AST 遍历（AU-021 部分） | accepted |
| [0024](./0024-incremental-privilege-persistence.md) | 权限状态按账号增量持久化（AU-027 部分） | accepted |
| [0025](./0025-standard-crypto-crates.md) | 密码/摘要原语改用标准 RustCrypto crate（AU-027 部分） | accepted |
