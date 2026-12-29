# 审计卡：pkg/types/datum.rs

- **包/层级**：T1 · `sealdb-types`
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读，Phase 2 / Wave 1）
- **抽样依据**：文件大小（1,712 行）、风险信号（1 个 ≥300 行函数、无 env / 无 DB 门控 / 无合成符号）
- **关联账本**：无（S0/S1）

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/types/datum.go` | `pkg/types/datum.rs` |
| 行数（非测试） | — | 1,712 |
| 关键类型 | `types.Datum`（Kind：Null/Int64/Uint64/Float64/Bytes/String/Decimal/Time/Enum/Set…） | `Datum` 枚举 :7（`Null/I64/Bool/U64/F64/Bytes/Bit/Year/Decimal/Time/Enum(EnumValue)`） |
| 关键函数 | `GetInt64`/`GetFloat64`/`GetString`/`GetValue`、`CompareDatum`、`ConvertTo`、`CastValue` | `as_i64` :247、`as_f64` :276、`as_bytes` :297、`compare` :320、`eval_type` :492、`cast` :506、`display` :1002、`typed_json` :1027；辅助 `shortest_f64` :51、`format_float*`、`canonical_json_text` :1165、`ci_fold_str` :1602 |
| 调用链 | `executor/expression → datum.GetInt64 / CompareDatum / ConvertTo` | `evaluator/executor/planner → Datum::as_* / compare / cast` |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| 数据结构 | 带 `Kind` + 负载值的 `Datum`，另有 `Datum` 级别类型提升 | `Datum` 枚举；`Bool`/`Bit`/`Year`/`Enum` 独立变体以保留展示/比较差异（注释解释 JSON `true/false`、BIT 大端字节、YEAR 四位补零、ENUM label/number） | S1 | Rust 枚举替代 Kind+字段；语义对应 |
| 主流程 | `GetInt64` 逐 Kind 转换，字符串走 `StrToInt`/`StrToFloat`；`CompareDatum` 类型提升 | `as_i64`/`as_f64`/`as_bytes`/`compare` 按变体 match；字符串前缀解析 `parse_i64`/`parse_f64`/`mysql_numeric_prefix`；YEAR 二位年窗口 `AdjustYear`（:338-357） | S0/S1 | 细节按 TiDB 行为实现（含 TIME→`HHMMSS` 数值、DATETIME→`YYYYMMDDHHMMSS`） |
| 错误分支 | 溢出返回 `ErrDataOutOfRange`/`ErrTruncatedWrongValue` | 同 errno：`ERR_DATA_OUT_OF_RANGE`、`ERR_TRUNCATED_WRONG_VALUE`（`as_i64` :252、`as_f64` :291） | S0/S1 | errno 对齐 |
| 边界语义 | 浮点最短表示、MySQL 科学计数法展开、JSON 规范化数字、`ci_fold_str` 等 | 显式复刻 Go `strconv.FormatFloat('g',-1)` 的 tie-to-even（`shortest_f64` 注释 :46-50），并提供 `format_float_exact*`、`canonical_json_text` | S0/S1 | 对齐意识强，注释给出与 TiDB/Go 差异的精确说明 |
| 算法复杂度 | 标量转换/比较 O(1)/O(len) | 同阶 | S0/S1 | — |

### 2.1 关键信号核实（E1）

- 全文件**未发现** `current_db_name()`、`__sealdb` 合成符号、`SEALDB_*` 环境变量、EXPLAIN 字面量。
- `cast`（:506，~500 行单函数）涵盖 BIT/YEAR 特殊语义与各 `EvalType` 转换；属于 500+ 行函数，可维护性事项但无模拟/门控。
- 无静态 fixture 或 SQL 文本匹配。

## 3. 性能设计评述（非语言本身）

- **算法/数据结构**：`Datum` 为枚举值语义，`Bytes(Vec<u8>)` 克隆频繁（`as_bytes` 返回 `Vec<u8>`、`as_i64` 解析字符串无缓存）；TiDB 通过 `[]byte` 零拷贝与 `Datum` 栈值优化。在表达式热路径可能有更多分配（Phase 4 profile）。
- **执行模型**：标量逐值转换，与 TiDB 等价。
- **资源与退化风险**：`compare` 对 `Bool`/`Year` 会 clone `Datum`（:333-341, 344），若在排序键比较热路径大量触发，可造成不必要分配；属局部性能优化项，非设计级缺陷。
- **实测证据**：无（Phase 4 待做）。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| `compare` 中 Bool/Year 分支 clone `Datum`，热路径潜在分配开销 | `datum.rs:333-341,344-357` | S1 / D5,D7 | P3 | E1 |
| `cast` 为 ~500 行单函数 | `datum.rs:506-1001` | S1 / D11 | P3 | E1 |

## 5. 结论

- **模块结论**：`faithful`
- **置信度**：中高（变体语义、errno、浮点/JSON 格式化、YEAR/BIT 特例等核心路径经 E1 精读且注释给出与 TiDB 行为的显式对照；未见任何门控/模拟信号）
- **未覆盖分支 / 下一步**：
  1. 与 TiDB `datum.go`/`convert.go` 全量对照 `cast` 各 `EvalType` 分支（如 Decimal 精度/舍入、Time 非法值处理）。
  2. Phase 4 对表达式热路径做分配 profile（`as_bytes`/`compare` clone）。
