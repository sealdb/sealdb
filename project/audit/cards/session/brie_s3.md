# 审计卡：pkg/session/brie_s3.rs

- **包/层级**：T3 · `sealdb-session`（BRIE 备份/恢复的 S3 对象 IO）
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读）
- **抽样依据**：Wave 3 队列；风险信号 `SEALDB_S3_*` 环境变量
- **关联账本**：AU-025

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `br/pkg/storage/s3.go`（BRIE 存储抽象，AWS SDK + 重试/分片/凭证链） | `pkg/session/brie_s3.rs`（248 行） |
| 关键函数 | `NewS3Storage`、`ReadFile`、`WriteFile`、`Walk` | `parse_s3_uri`、`sign_headers`、`s3_get_object`（:159）、`s3_put_object`（:182） |
| 配置来源 | `--s3.*` 参数 / 配置文件 / 环境变量 / IAM 角色 | 环境变量 `SEALDB_S3_ENDPOINT`（必需）、`SEALDB_S3_REGION`（默认 `us-east-1`）、`SEALDB_S3_ACCESS_KEY`/`SEALDB_S3_SECRET_KEY`（或 `AWS_ACCESS_KEY_ID`/`AWS_SECRET_ACCESS_KEY`） |
| 请求实现 | AWS SDK v2（SigV4、重试、分片上传、TLS 校验、路径/虚拟主机风格） | `reqwest::blocking` + 手写 SigV4（`sign_headers` :121-157，`host;x-amz-content-sha256;x-amz-date`），仅 path-style，仅 GET 文本/PUT 字节两操作 |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| 凭证链 | 环境变量 → 共享凭证 → IAM/ECS 角色 → STS | 仅 4 个环境变量；任一为空则匿名 GET/PUT（无签名的 PUT 会失败） | S2 | 不支持角色/临时凭证/会话 token |
| 重试/超时 | SDK 指数退避 + 可配置超时 | 单次 blocking 请求，无重试、无超时设置 | S2 | 瞬时 5xx/网络抖动直接失败；无并发/分片 |
| URI/编码 | 完整 S3 语义（key 转义、virtual-host、region 重定向） | `parse_s3_uri` 仅 `s3://bucket/key` 拆分；key 未做 URL 编码 | S2 | 含特殊字符的 key 会生成非法 URL |
| 配置注入 | 启动参数/TOML | 进程级环境变量（`SEALDB_S3_*`） | S1 | 配置方式适配，但无法按会话/备份任务传入 |

### 2.1 关键信号核实（E1）

- `s3_get_object`/`s3_put_object` 均新建 `reqwest::blocking::Client`，未复用连接池，也无 `.timeout(...)`。
- `sign_headers` 硬编码 `Content-Type` 为 `application/json`（:184），与 TiDB 通用对象存储抽象不同。

## 3. 性能设计评述

- 每次 GET/PUT 新建 blocking HTTP 客户端，无连接复用；无并发、无分片、无重试。
- 本文件仅在 BRIE 场景调用，非查询主路径；性能影响限于备份/恢复。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| S3 实现为最小子集（仅 GET 文本/PUT 字节、无重试/分片/凭证链/key 编码） | `brie_s3.rs:46-73,121-205` | S2 / D9 | P3 | E1 |
| S3 端点/凭证走环境变量而非参数配置 | `brie_s3.rs:46-73` | S1 / D3 | P3 | E1 |

## 5. 结论

- **模块结论**：`simplified`
- **置信度**：高
- **未覆盖分支 / 下一步**：核对 BRIE 备份恢复对 S3 的多对象/范围读需求（当前只有单对象 GET/PUT）。
