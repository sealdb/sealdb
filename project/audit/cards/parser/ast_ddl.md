# 审计卡：pkg/parser/ast/ddl.rs 与 parser AST 耦合

- **包/层级**：T1 · `sealdb-parser`
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读 + E2 扫描，Phase 2 / Wave 4）
- **抽样依据**：Wave 4 队列；2,006 行；未登记 manifest
- **关联账本**：AU-004, AU-026

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/parser/ast/ddl.go`（`TableName`、`ColumnDef`、`IndexDef`、`AlterTableSpec`、`PartitionOption` 等）+ `pkg/parser/model` | `pkg/parser/ast/ddl.rs`（2,006 行，30 个 `pub struct/enum`，20 个 `restore` 方法）+ `dml.rs`/`expressions.rs`/`misc.rs`/`ast.rs` |
| 关键类型 | `TableName`、`ColumnDef`、`GeneratedColumn`、`CreateTableStmt`、`AlterTableSpec`（~60 变体）、`PartitionOption`、`CreateIndexStmt` | 同名结构；`AlterTableSpec`（:1125-1938）同样涵盖大量 ALTER 变体 |
| 序列化/恢复 | `Restore` 输出规范化 SQL | `RestoreCtx` + `restore()` 输出规范化 SQL（view 恢复用） |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| AST 职责边界 | AST 仅表达语法/语义结构；优化器提示（index hint 等）存于 `TableOptimizerHint`/`TableName.IndexHints`/`SelectStmt.TableHints`，**由 planner 消费** | `TableName`（:6-37）混入大量**规划器执行期状态字段**：`index_lookup_pushdown`（:26，`/*+ INDEX_LOOKUP_PUSHDOWN */` 已做出的路径选择）、`no_index_lookup_pushdown`（:29）、`lateral`（:31）、`tablesample_regions`（:34）、`from_merged_view`（:36，视图内联标记）、`as_of_ts`（:22） | **S2 / D2** | AST 被 planner 回写状态，解析产物不再纯粹；同一 AST 重规划/缓存复用时需重置这些字段 |
| 投影原文 | TiDB 的节点文本在 `Field.Text()` 由原始表达式语法生成 | `SelectField::orig_text: Option<String>`（`dml.rs:114`）由 parser 桥捕获并回填；`SelectStmt`/DML 语句带 `raw`/hint 原文（`dml.rs:803,924,1033` 等） | S2 / D1 | 为复现 TiDB 列名展示而在 AST 携带原文字符串 |
| `AlterTableSpec` 变体 | ~60 个 spec 变体 | 30 个 `pub struct/enum`，`AlterTableSpec` 单枚举约 800 行（:1125-1938）覆盖 ADD/DROP/MODIFY/CHANGE/COLUMN/INDEX/CONSTRAINT/PARTITION/OPTION/TTL/AFFINITY 等 | S1 | 结构体定义与 TiDB 对齐度较高 |
| `restore()` | TiDB `Restore` 完整 | 仅 20 个 `restore` 实现对 30 个类型（部分无恢复实现，如部分 DDL 类型） | S2 / D9 | `SHOW CREATE`/view/绑定规范化可能依赖恢复；覆盖率不足需核实 |
| 字段注释 | — | 多处注释记录为对齐测试而携带的状态（如 `TableName` 字段注释解释 `from_merged_view` 等） | S2 / D1 | 与 AU-004/AU-013 哨兵族同源 |

### 2.1 关键信号核实（E1）

- `ddl.rs:6-37`：`TableName` 字段清单，含 `index_lookup_pushdown`（:26）、`no_index_lookup_pushdown`（:29）、`lateral`（:31）、`tablesample_regions`（:34）、`from_merged_view`（:36）。
- `ddl.rs:11-19`：`use_indexes`/`use_index_hint`/`ignore_indexes`/`ignore_index_hint`。
- `dml.rs:114`：`pub orig_text: Option<String>`（`SelectField`）；`dml.rs:135` CTE materialize hint。
- 统计：`ddl.rs` 30 个 pub 类型定义、20 个 `restore` 方法（未覆盖全部类型）。

## 3. 性能设计评述（非语言本身）

- AST 为纯数据结构（`Clone`+字段），无算法热点。
- `orig_text: Option<String>` 与 DML 原文 `String` 使每个 SELECT 字段/语句额外克隆原始 SQL 文本，增加解析阶段分配与内存占用（配合 AU-025 的投影文本捕获）。
- 无实测数据；Phase 4 可量化解析内存。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| AST 节点混入规划器/执行器状态字段（`index_lookup_pushdown`、`no_index_lookup_pushdown`、`from_merged_view`、`lateral`、`tablesample_regions` 等） | `ast/ddl.rs:22-36` | S2 / D2 | P2 | E1（AU-026） |
| `SelectField::orig_text` 与 DML 原文 `String` 使 AST 携带 SQL 文本用于展示 | `ast/dml.rs:114,803,924,1033` | S2 / D1 | P2 | E1 |
| `restore()` 仅覆盖 20/30 类型 | `ast/ddl.rs` 全部 | S2 / D9 | P3 | E1+E2 |

## 5. 结论

- **模块结论**：`simplified`
- **置信度**：高（结构与关键字段 E1）
- **未覆盖分支 / 下一步**：核对 `AlterTableSpec` 与 TiDB `AlterTableSpec` 变体清单差异；检查缺少 `restore()` 的类型是否影响 `SHOW CREATE VIEW`/绑定 SQL 输出。

## 6. 修复记录（2026-12-31，AU-004 / AU-021 部分，ADR-0021）

- 新增 `ColumnDefault { text, is_expr }`（对齐 TiDB `ColumnInfo.DefaultIsExpr`），`ColumnDef.default` 与 `AlterTableSpec::ChangeColumn/ModifyColumn/AlterColumnDefault.default` 改用该结构；`restore()` 按 `is_expr` 自动输出括号。列默认值不再通过 `__sealdb_default_expr__` 文本哨兵传语义。
