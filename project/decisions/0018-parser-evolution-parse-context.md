# ADR-0018: 解析器演进路线与显式 ParseContext（AU-025 部分）

- 状态：**accepted**
- 日期：2026-12-31
- 关联：AU-025；`project/reports/rewrite-audit/rewrite-audit-report.md` §5.3（P1-S2）与 §5.4 第 4 步；ADR-0003

## 背景

SealDB 解析器目前以 `sqlparser-rs` + 自建 AST lowering 桥接实现（ADR-0003）：
`pkg/parser/sqlparser_bridge/lower.rs` 约 2.6 万行，包含 88 个生产 `rewrite_*` 前处理
函数、16 个 `SHOW_*_SCHEMA` 伪 schema / `SET NAMES` 占位协议，以及从被剥离语法回传
信息的 2 块 `thread_local!`（16 个静态槽位，其中 12 个 `PENDING_*` 缓冲）。审计要求：

1. 短期把 `thread_local!` 隐式状态收敛为显式上下文，避免并发/嵌套/异常路径串味；
2. 给出长期“结构化前处理/语法扩展/自定义 dialect 或 grammar”的解析器演进路线（ADR）。

## 决策

1. **以显式 `ParseContext` 取代 `lower.rs` 中的线程局部状态**：
   - 新增 `pub struct ParseContext`（位于 `lower.rs` 并由 `sqlparser_bridge` 重导出），
     包含原 16 个静态状态中仍有消费者的 15 个槽位：`allow_array_cast`、表选项
     `shard_row_id_bits`/`pre_split_regions`/`auto_id_cache`/`auto_random_base`、
     `show_open_tables`、`partial_index_predicates`、`group_by_order`、
     `admin_reload`/`admin_op`、`drop_global_temp`、`projection_text_source`、
     `show_next_row_id`、`oracle_dup_derived`/`oracle_dup_counter`；
     无任何消费者的 `PENDING_CREATE_CHECKS` 槽位及 `take_pending_create_checks()` 删除。
   - `lower.rs` 中改写/降级调用链显式传递 `&ParseContext`：`parse_sql_with_context`、
     所有 `rewrite_*`/`lower_*`/`decode_*`/`strip_*`/`index_expr_text` 等函数以及
     `parse_expr`/`parse_do_stmt` 的内部局部上下文均不再读写 `thread_local!`。
   - `ParseContext::reset_pending()` 每次解析开始时清理逐语句槽位，同时保留调用方
     预置的投影文本源；`parse_sql(sql)` 保留兼容签名并在内部创建一次性上下文。
2. **在解析器与会话边界显式传递上下文**：
   - `Parser` 新增 `parse_sql_with_context` / `parse_one_stmt_with_context`；
     `parse_one_stmt_named` 用显式上下文设置 `projection_text_source`。
   - `Session::execute_all` 每次解析创建独立 `ParseContext`，在解析完成后从上下文取出
     `GROUP BY expr ASC|DESC`、`ADMIN RELOAD` 与 `ADMIN` 操作；`ADMIN` 操作暂存于
     会话自身的 `Mutex<Option<AdminOp>>`（会话内所有权，不跨线程共享），供
     `Statement::Do` 执行与 SUPER 权限检查消费；预编译 `EXECUTE` 路径同样使用显式
     上下文回填该槽位。
3. **解析器演进路线（与 ADR-0003 并存，不立即推翻现有桥接）**：
   - **阶段 1（本次已完成）**：消除 `lower.rs` 线程局部状态，显式上下文贯穿改写/降级/
     会话边界，并补并发隔离单测。
   - **阶段 2（后续收敛）**：将 88 个 `rewrite_*` 从重复字符串扫描收敛为共享词法状态机 /
     单遍结构化前处理与标记 token；逐步替换伪 schema、`SET NAMES` 占位与合成函数协议，
     同时保留外部 SQL 兼容契约（`tidb_*` 变量与 TiDB 扩展语法）。
   - **阶段 3（条件触发）**：当结构化前处理仍无法覆盖语法扩展或解析性能成为瓶颈时，
     评估自定义 `sqlparser` dialect/grammar 或替换桥接；须以 Phase 4 基准与集成语料
     回归数据单独立 ADR 决定，不做一次性大爆炸重写。
   - `parser.rs` 中按会话模式发布的少量 `thread_local!`（`HIGH_NOT_PRECEDENCE`、
     `ORACLE`、零日期模式、`ANSI_QUOTES`、客户端字符集等）暂保留为阶段 2 的下一批
     显式上下文迁移项；本轮不宣称 AU-025 全量完成。

## 后果

### 正面

- 并发/嵌套/失败解析不再通过进程级线程局部槽位相互污染；每份 `ParseContext` 可独立
  检查（`peek_admin_op`、`take_admin_op`、`take_admin_reload`、
  `take_group_by_order_seen`、`set_projection_text_source`）。
- 解析附属信息从“线程全局副作用”变为显式参数/返回值传递，调用关系可审查，便于后续
  结构化前处理与测试隔离。
- 新增 parser 单测锁定两个上下文互不可见、同一上下文复用时逐语句槽位重置。

### 负面 / 代价

- 改写/降级函数签名新增 `&ParseContext` 参数，触及 `lower.rs` 大量调用点；后续新增
  状态流必须经上下文显式传递，不能随手加全局槽位。
- 文本改写桥接的 88 个 `rewrite_*`、伪 schema/占位协议与解析常数开销仍在（阶段 2/3）；
  `parser.rs` 会话模式 `thread_local!` 仍待迁移。

## 备选方案

| 方案 | 结论 |
|---|---|
| 继续使用 `thread_local!` + 全局互斥锁串行化 | 阻塞并发解析且无法解决同一线程嵌套解析的状态互相覆盖；不采用 |
| 立即用 goyacc/手写完整 TiDB 文法替换桥接 | XL 工程量与高回归风险，需先以阶段 2/3 的结构化数据评估；本轮不采用 |
| 仅把 `ADMIN`/投影等少量槽位搬出线程局部 | 仍残留表选项/分区谓词/Oracle 重复别名等跨阶段隐式状态；改为一并迁入 `ParseContext` |

## 验证方式

- `cargo test -p sealdb-parser --lib test_parse_context_isolates_pending_state` 与
  `cargo test -p sealdb-parser --lib`（93/93）。
- `cargo test --workspace --exclude sealdb-integrationtest`；
  `./tests/integrationtest/run-tests.sh -s memory` 255/255。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、
  `python3 project/scripts/audit_gate.py`。

## 参考

- `pkg/parser/sqlparser_bridge/lower.rs`、`pkg/parser/parser.rs`、
  `pkg/parser/sqlparser_bridge/mod.rs`、`pkg/session/session.rs`
- `project/audit/ledger.md` AU-025、`project/audit/cards/parser/lower.md`
- `project/reports/rewrite-audit/rewrite-audit-report.md` §5.3/§5.4、ADR-0003
