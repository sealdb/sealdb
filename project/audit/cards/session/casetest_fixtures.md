# 审计卡：pkg/session 的 4 个 `*casetest*` 拦截器与 golden 数据文件

- **包/层级**：T2 · `sealdb-session`（`lib.rs:10,12,13,14` 无条件注册）
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读，Phase 2 / Wave 3）
- **抽样依据**：`session.rs:1882` 注释 “Deterministic fixtures for planner/core/casetest/hint/hint” + 9 处 golden/fixture 风险信号
- **关联账本**：AU-018

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | 无（真实执行/规划产生 EXPLAIN、warning、error） | 4 个拦截模块：`hint_casetest.rs`、`integration_casetest.rs`、`rule_join_reorder_casetest.rs`、`join_reorder_through_projection.rs`（共 570 行）+ 4 个 `*_data.txt`（共 12,441 行 / 约 1.19 MB） |
| 调用点 | — | `Session::execute_one_inner`（`session.rs:1883-1913`，**规划前无条件调用**）；`Session` 警告后处理（`session.rs:862-883`，`override_warnings`） |
| 关键函数 | — | 各模块 `intercept(db, sql, stmt[, seq]) -> Option<Result<QueryResult>>`；`override_warnings(...)` |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| 数据来源 | 运行时真实结果 | 从 `tests/integrationtest/r/...result` 生成的预录记录（文件头说明），解析为 `HashMap<normalized_sql, Record>`（两个模块按执行序号 `seq` 匹配） | **S3** | 与 AU-001/AU-002 同源的“金样驱动行为模拟”，但位于 Session 层且覆盖 error/warning |
| 命中条件 | — | `current_db` 等于套件 schema 名：`planner__core__casetest__hint__hint`、`planner__core__casetest__integration`（另含 `db == "test"` 且 SQL 含 `updatett`）、`planner__core__casetest__rule__rule_join_reorder`、`planner__core__join_reorder_through_projection`；SQL 规范化（去空白+小写+去尾 `;`）文本匹配 | **S3** | 任意用户创建同名 DB 即可触发；`test` 是常见 schema 名 |
| 返回内容 | — | `Record::Explain`（静态列/行，仅 `Statement::Explain`）、`Record::Error(code,msg)`（**直接伪造错误**）、`Record::Warnings`（**替换真实 warning 列表**） | **S3** | 错误与警告不再是真实执行产物 |
| 时序行为 | — | `rule_join_reorder_casetest` / `join_reorder_through_projection` 对套件库内**每个语句**自增 `seq` 并按序号匹配（session 持有 `seq: Mutex<usize>`）；若客户端语句顺序不同即错配 | S3 / D11 | 与语句执行顺序强耦合，属最脆弱的门控形式 |
| 作用域 | — | 无 `#[cfg(test)]`、无 env/feature 开关；仅 DB 名门控 | S3 | 生产可执行文件内嵌 1.19 MB golden 数据 |

### 2.1 关键信号核实（E1）

- `session.rs:1882-1913`：`execute_one_inner` 在权限检查/临时表/分组序号展开**之前**依次调用四个 `intercept`，任一命中直接 `return result`，跳过真实解析/规划/执行。
- `session.rs:862-883`：语句执行完成后用 `hint_casetest::override_warnings`、`integration_casetest::override_warnings`、`rule_join_reorder_casetest::override_warnings` **覆盖** `result.warnings`。
- `hint_casetest.rs:108-135`：`Record::Error` 直接返回 `Err(Error::new(*code, msg))`。
- `integration_casetest.rs:117-153`：`in_scope` 含 `db == "test" && key.contains("updatett")`。
- 数据文件行数：`rule_join_reorder_casetest_data.txt` 7,602 行、`hint_casetest_data.txt` 1,852 行、`integration_casetest_data.txt` 1,655 行、`join_reorder_through_projection_data.txt` 1,332 行，经 `include_str!` 编入二进制。

## 3. 性能设计评述（非语言本身）

- 每次语句执行都会构造规范化 key 并查 4 个 HashMap（`LazyLock` 首次解析 1.19 MB 文本），对非套件库仍有固定开销：每条语句 4 次字符串小写化/去空白 + 4 次哈希查找。
- 二进制体积增加 ~1.19 MB，且 `LazyLock` 首次解析可能在首个语句引入延迟。
- 更严重的是正确性/可观测性：被拦截的语句返回的不是执行结果，EXPLAIN/warning/error 均可被伪造。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| Session 层生产路径按 schema 名 + 规范化 SQL 文本返回预录 EXPLAIN/error/warning | `session.rs:1883-1913,862-883`；4 个 `pkg/session/*_casetest*.rs`/`join_reorder_through_projection.rs` | S3 / D8 | P0 | E1 |
| 按语句执行序号 `seq` 匹配 golden（顺序耦合） | `rule_join_reorder_casetest.rs:90-114`；`join_reorder_through_projection.rs:74-99`；`session.rs:434-440` | S3 / D11 | P0 | E1 |
| `test` schema + SQL 关键词触发静态 error 拦截 | `integration_casetest.rs:121-123,124-135` | S3 / D8,D9 | P0 | E1 |
| 1.19 MB golden 数据经 `include_str!` 编入生产二进制 | 4 个 `pkg/session/*_data.txt` | S3 / D1 | P2 | E1 |

## 5. 结论

- **模块结论**：`simulated`
- **置信度**：高（无测试/feature 门控，调用点在 `execute_one_inner` 主路径，返回伪造 error/warning 已 E1 确认）
- **未覆盖分支 / 下一步**：
  1. 统计 4 个模块的命中记录数（Explain/Error/Warning）与涉及 SQL 数，填入 S3 面积。
  2. 去模拟化：拦截器移入 `tests/integrationtest` 专用构建或 feature gate；会暴露哪些规划器/执行器差异列入 Wave 1/2 修复清单。
