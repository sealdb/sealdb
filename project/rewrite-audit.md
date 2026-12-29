# 重写效果审计规范与计划（Rewrite Audit）

> 目的：独立于金样测试（Gate A/B），从源码层评估 SealDB 对 TiDB v8.5.8 计算层重写的
> **实现保真度、算法/设计级性能差异、简化与模拟程度、生产成熟度**。  
> 与 [parity-discipline.md](./parity-discipline.md)、[testing.md](./testing.md) 的关系：
> - `parity-discipline` / `manifest` / 金样回答“**行为是否对齐**”；
> - 本审计回答“**实现是否忠实、代价是什么、哪些是模拟**”。
> 两者独立记录，互不替代；金样 `green` 不作为本审计的证据等级替代项。

---

## 1. 双账本模型

| 账本 | 度量对象 | 现有入口 | 结论形态 |
|---|---|---|---|
| 行为对齐账本 | 对外结果 / errno / EXPLAIN 输出 | `project/regression/manifest.json`（255 suites） | 通过率、套件状态 |
| 实现保真账本 | 目录结构、算法、数据结构、执行模型、代码健康 | 本审计（`project/audit/` + `project/reports/rewrite-audit/`） | S0–S4 账本 + 维度评分 |

> 核心警示：EXPLAIN 等输出若由“特判 / 静态 fixture”生成，Gate B 通过并不能证明规划器或
> 执行器实现正确，必须在账本中标为 **S3** 并计入 S3 面积。

---

## 2. 审计基线、对象与分层

- **上游基线**：TiDB **v8.5.8**（本地参考树 `/Users/wslu/work/github/db/pingcap/tidb`）。
- **被测对象**：SealDB 当前工作树 HEAD。
- **范围分层**：

| 层级 | 包 |
|---|---|
| **T1 核心引擎** | `planner`（core/cascades/property/util）、`executor`、`expression`、`types`、`session`、`sessiontxn`、`store`（含 `copr`/`driver`）、`distsql`、`table`、`tablecodec`、`kv` |
| **T2 支撑层** | `ddl`、`statistics`、`infoschema`、`meta`、`domain`、`util/chunk`、`util/ranger`、`util/codec`、`sessionctx`、`bindinfo` |
| **T3 外围与接口** | `parser`、`server`、`privilege`、`config`、`cmd`、`infoschema/metric_tables` |

非计算层（`br/`、`dumpling/`、`lightning/`、`tiflash/`、`tispark/`）保持 `n/a`，仅在范围
覆盖度维度记录。

---

## 3. 审计维度（D1–D12）

### A. 结构与方案一致性

| ID | 维度 | 关键问题 | 主要证据 |
|---|---|---|---|
| **D1** | 包/文件/符号映射 | 同名 `.rs` 是否承载同名职责？目录层级、关键结构体/函数是否可对应？存在多少“壳文件”（文件在、逻辑在别处）？ | `parity_check.py`、符号对照、文件行数分布 |
| **D2** | 模块边界与依赖方向 | 是否遵守 `Protocol → Session → Parser → Planner → Executor → DistSQL/KV`；是否存在反向依赖、绕过层级的直连？ | `Cargo.toml`、import 关系、调用链 |
| **D3** | 算法与框架移植方式 | 是框架级移植（rule framework、cascades、ranger、chunk、cost model）还是规则分支堆叠、单体函数？ | 源码对读、函数规模、规则注册/调用顺序 |

### B. 算法与设计层面的性能差异（不比较语言本身）

| ID | 维度 | 关键问题 | 主要证据 |
|---|---|---|---|
| **D4** | 优化器与统计设计 | 规则集合与顺序、CBO/Cascades 启用情况、代价模型 v1/v2、基数估计（pseudo/直方图/CMSketch/TopN）、join reorder（DP/启发式）、index merge、access path 选择 | 源码对读 + `EXPLAIN`/`EXPLAIN FORMAT='verbose'` 差分 |
| **D5** | 执行模型与算子算法 | chunk/批式 vs 逐行、聚合/排序是否落盘或可溢出、join 算法与 build/probe 选择、是否存在全量物化/嵌套循环退化、投影/表达式求值是否向量化 | 源码对读 + profile + 大表压测 |
| **D6** | 分布式与下推深度 | Selection/Agg/TopN/Limit/Projection 等实际下推范围、DAG 形态、Region 路由与并发 scan、PointGet/BatchPointGet 快路径、cop 缓存、2PC/TSO/lock resolve、MPP 状态 | `pkg/executor/cop_client.rs`、`store/copr`、抓包/日志/DAG 对比 |
| **D7** | 资源、并发与稳定性设计 | 并行度控制、内存上限与背压、超时/取消、阻塞调用、panic/`unwrap` 密度、错误恢复与重试 | 静态扫描 + 并发/故障注入 |

### C. 简化与捷径账本

| ID | 维度 | 关键问题 | 主要证据 |
|---|---|---|---|
| **D8** | 简化与模拟（S0–S4） | 哪些是一比一？哪些是合理简化？哪些是 DB 名/SQL 文本门控、静态输出、硬编码、合成内部函数、绕过架构？ | `audit_scan.py` 风险信号 + 精读 + 账本 `AU-xxx` |
| **D9** | 语义深度与边界 | errno/SQLSTATE/消息、warnings、SQL Mode、collation/charset、NULL/转换/溢出/时区/精度、严格模式 | 源码对读 + 定向负例 + 差分 oracle |

### D. 生产成熟度与工程性

| ID | 维度 | 关键问题 | 主要证据 |
|---|---|---|---|
| **D10** | 事务/DDL/可观测性 | 隔离与锁、DDL 在线队列 vs 立即生效、schema 版本同步、EXPLAIN ANALYZE 是否来自真实执行、metrics/slow log/tracing | 源码对读 + 真实集群验证 |
| **D11** | 测试有效性与代码健康 | 测试是否验证通用实现而非 fixture 路径；单测/属性/fuzz 覆盖；文件/函数规模、重复代码、env 开关、未登记模块、依赖偏差 | 扫描器 + 覆盖率/变异测试 + 抽查 |
| **D12** | 范围覆盖与演进性 | 对 TiDB 计算层能力的缺失/延后项及影响；是否保留扩展点（新规则、新代价模型、新算子） | 能力矩阵 + 接口审查 |

---

## 4. 简化分级（Simplification Ledger）

每个差异必须归一为一档，不允许“笼统说简化了”：

| 级别 | 名称 | 定义 | 处理 |
|---|---|---|---|
| **S0** | 等价移植 | 同算法、同分支、同错误语义；仅变量/命名风格差异 | 通过 |
| **S1** | 语言/生态适配 | Rust 惯用法、`mod.rs`、crate 拆分、sqlparser-rs 桥、错误库替换 | 允许，登记偏差 |
| **S2** | 有损简化 | 子集语义、省略分支、不同算法但行为对齐；需写明缺失能力/性能代价 | 登记风险，进入补全或书面接受 |
| **S3** | 金样驱动/行为模拟 | DB 名/SQL 文本/注释门控、静态 EXPLAIN 行、硬编码结果、为对齐而存在的内部合成改写 | 必须登记，优先“去模拟化” |
| **S4** | 绕过架构 | 跳过 planner/执行器/DistSQL 直连、单机兜底替代分布式路径、假执行 | 视为缺陷，进入修复路线图 |

**度量口径**：S3 面积 = 涉及的**文件数 / 函数数 / 代码行数**，并区分“仅测试辅助”与
“可达生产路径”。

---

## 5. 判定规范

### 5.1 证据等级

| 等级 | 含义 |
|---|---|
| **E0** | 注释/提交说明/文档自述 |
| **E1** | 静态精读，附 TiDB 与 SealDB 文件:行号 |
| **E2** | 自动扫描/度量（可复现命令） |
| **E3** | 单元测试/性质测试 |
| **E4** | 双引擎差分运行（同一 SQL/数据，对比结果、errno、计划、DAG） |
| **E5** | 性能基准 / profile（同环境同数据） |

结论至少需要 **E1 + 可复现证据**；性能结论至少 **E4/E5**。

### 5.2 严重度

| 级别 | 定义 |
|---|---|
| **P0** | 核心路径语义错误，或用 S3/S4 模拟替代通用实现（尤其会产生错误 EXPLAIN/错误计划结论） |
| **P1** | 显著有损简化（S2）、性能悬崖、稳定性/并发风险 |
| **P2** | 轻微行为或性能差异 |
| **P3** | 可维护性、命名、整理项 |

### 5.3 模块结论与评分

模块（包或文件）结论四档：

- `faithful`：核心路径 S0/S1，无未登记 S3/S4。
- `simplified`：存在 S2，但已登记原因、影响与退出条件。
- `simulated`：核心路径依赖 S3/S4，需要替换。
- `missing-deferred`：未实现/延后，且已明示。

每个维度按 0–4 锚点评分，最终输出**双轴结论**：

| 分值 | 锚点 |
|---|---|
| 4 | 忠实移植（S0/S1），无实质缺口 |
| 3 | 轻微简化/偏差（S2 局部且已登记） |
| 2 | 实质简化/算法不同/明显缺口（S2 广泛） |
| 1 | 模拟/绕过/大面积残缺（S3/S4） |
| 0 | 缺失或未开始 |

- **轴一：行为对齐度**（以 `project/regression/manifest.json` 与差分测试为证）
- **轴二：实现保真度 / 工程质量**（本审计产出）

---

## 6. 审计产物格式

### 6.1 审计工作区

```text
project/audit/
├── README.md                 # 工作区约定与工作流
├── CARD_TEMPLATE.md          # 单文件/模块“双向对照卡”模板
├── ledger.md                 # 发现账本（AU-xxx）
└── cards/                    # 按包存放对照卡（Phase 2 起填写）
project/reports/rewrite-audit/
└── phase-0/
    ├── summary.md            # 自动扫描摘要（脚本生成）
    └── baseline.json         # 机器可读基线（脚本生成）
```

### 6.2 事实条目（Ledger）

| 字段 | 说明 |
|---|---|
| `ID` | `AU-001` 递增 |
| 包/文件 | SealDB 文件:行；TiDB 对照文件:行 |
| 分类 | D1–D12；S0–S4；严重度 P0–P3 |
| 证据 | 等级 + 可复现命令/数据 |
| 影响 | 行为、性能、维护性、分布式的具体影响 |
| 修复建议 | 方案 + 预估工作量 + 是否需 ADR |
| 状态 | `open` / `accepted` / `fixed` / `wontfix` |

### 6.3 审计卡（Template）

见 [audit/CARD_TEMPLATE.md](./audit/CARD_TEMPLATE.md)，必含：TiDB 入口与调用链、SealDB
对应文件与入口、结构与算法对照、简化分级、性能评述、结论与置信度、关联 `AU-xxx`。

---

## 7. 执行计划

| 阶段 | 内容 | 产物 | 门槛 |
|---|---|---|---|
| **Phase 0** | 规范冻结；审计工作区与模板；`project/scripts/audit_scan.py` 自动扫描；首份基线报告 | 本文档、`audit/` 模板、`reports/rewrite-audit/phase-0/*` | 扫描器可重复运行、基线可读 |
| **Phase 1** | 全量指标与风险信号 → 热力表与 Top 风险清单；校准误报 | 基线扩展 + 优先文件清单 | 每个 T1 包有风险排名 |
| **Phase 2** | T1 精读三波：① planner/expression/explain/cost/ranger ② executor/types/tablecodec/util ③ session/ddl/txn/store/copr/distributed | 每波 8–12 张对照卡 + 账本条目 | 大文件/热点 100% 覆盖 |
| **Phase 3** | T2/T3 精读：statistics/infoschema/meta/domain/ddl；parser bridge；server/protocol；privilege | 对照卡 + 缺口清单 | T2/T3 结论齐备 |
| **Phase 4** | 性能设计对比与基准：统一 SQL 语料、TPC-H、sysbench 点查/范围/并发；同环境对比耗时/内存/计划，profile 热点 | 基准报告 + D4/D5/D6/D7 证据 | 命令可复现、环境记录完整 |
| **Phase 5** | 汇总双轴评分、S3 面积与去模拟化优先级、修复路线图 | `reports/rewrite-audit/rewrite-audit-report.md` | 验收标准全勾 |

### 抽样与优先级规则

1. 自动扫描覆盖 **100%** `.rs` 文件。
2. 精读 100% 以下文件：所有 > 1000 行的文件；所有 T1 核心入口文件；所有命中 S3/S4
   启发式的文件；所有 `rust_only` 且 > 500 行的文件。
3. 其余文件按 `(包维度, 文件大小, 风险信号分)` 加权抽样 ≥ 20%。
4. 每个 T1 包至少 1 张包级结论卡；关键路径不能只抽文件不抽调用链。

### 最终报告结构

1. 执行摘要（双轴结论 + 三句话回答“移植/简化/模拟”）。
2. 维度评分表（D1–D12）与评分依据。
3. 结构与文件映射分析（含“壳文件”、rust_only、大文件/大函数分布）。
4. 性能设计差异（D4–D7，附基准与 profile 证据）。
5. 简化账本汇总：S0–S4 数量与面积、P0/P1 清单、S3 去模拟化路线。
6. 范围缺口与延后项。
7. 修复优先级路线图与建议下一战役。

---

## 8. 工作规则

1. **只读审计**：审计阶段不改业务代码；修复另开任务/提交，保证证据可回放。
2. **证据可追溯**：结论写 `file:line` 与复现命令；禁止仅凭注释或“应该等价”。
3. **自动扫描是启发式**：脚本命中必须经 E1 精读确认后才能定性，避免把调试开关误判为 S3。
4. **不修改金样**：审计不得改 `tests/integrationtest/r/*.result` 或 `t` 语料。
5. **发现即记账**：新发现先写 `ledger.md` 再展开修复；P0/P1 需在阶段末汇总。
6. **区分测试辅助与生产路径**：仅测试环境可达的桥接可降级为 S1/S2，但必须在账本注明
   可达性；生产可达的 S3 一律 P0/P1。
7. **结论可被复核**：每张卡片保留随机种子/抽样范围，抽查由第二人（或独立 subagent）复核。

---

## 9. 验收标准

- [x] T1 每个包有包级结论卡，所有 >1000 行文件有对照卡。
- [x] 所有自动扫描命中的 S3/S4 启发式均已人工确认或排除，并在账本登记。
- [x] 每条 P0/P1 都有 TiDB/SealDB 双行号证据与可复现验证方式。
- [x] 已给出 D1–D12 评分与“行为对齐 / 实现保真”双轴结论。
- [x] 性能结论包含同环境 TiDB vs SealDB 对比数据与 profile 证据。
- [x] 最终报告明确：S0/S1/S2/S3/S4 分布、S3 面积、去模拟化优先级、修复路线图。

> 验收结论（2026-12-29）：6 项全部满足，详见 `reports/rewrite-audit/rewrite-audit-report.md` §7。第 5 项性能证据基于统一语料 + profile（同机对比）；TPC-H 真实数据基准与非大文件逐行覆盖为报告 §6.2 已明示的范围限制（剩余 84 文件已加权抽样 27 个/9,447 行，62.7% 行覆盖，见 `audit/gaps.md` §4）。
