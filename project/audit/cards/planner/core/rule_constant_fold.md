# 审计卡：pkg/planner/core/rule_constant_fold.rs

- **包/层级**：T1 · `sealdb-planner`（core）
- **审计日期**：2026-12-29
- **审计人**：agent（E1 精读，Phase 2 / Wave 1）
- **抽样依据**：文件大小（2,170 行）、风险信号（3 处 `__sealdb` 合成符号、1 处 `SEALDB_*`）
- **关联账本**：AU-008, AU-011

## 1. 上游对照

| 项 | TiDB v8.5.8 | SealDB |
|---|---|---|
| 入口文件 | `pkg/expression/constant_fold.go`（`FoldConstant`）+ `pkg/planner/core/rule_constant_fold.go` 中的 predicate simplification / propagate constant | `pkg/planner/core/rule_constant_fold.rs`（2,170 行，含折叠 + 谓词化简 + 传播） |
| 行数（非测试） | 分散于 `expression` 与 `planner/core` 规则 | 2,170 |
| 关键类型 | `Expression`、`Constant`、`builtinFunc` | `ExprNode`、`Datum`、`SelectStmt` |
| 关键函数 | `FoldConstant`、`PredicateSimplification`、`PropagateConstant` | `fold_constants` :274、`is_constant`、`is_volatile_func`、`is_aggregate_func`、`simplify_predicates`、`fold_constant_select` :1850 / `fold_constant_select_opts` :1862 |
| 调用链 | `planbuilder → 逻辑优化规则 → FoldConstant` | `planbuilder → fold_constant_select_opts → fold_constants / simplify_predicates` |

## 2. 结构与算法对照

| 维度 | TiDB 做法 | SealDB 做法 | 判定 | 说明 |
|---|---|---|---|---|
| 数据结构 | `Constant` 悬空常量节点 + `FoldConstant` 遍历 | 直接在 `ExprNode` 树上 bottom-up 折叠为 `Value` 字面量 | S1 | 行为同构 |
| 主流程 | bottom-up 折叠；volatile/aggregate 不折；常量 true 的 CNF 项丢弃；`PredicateSimplification` + `PropagateConstant` | `is_constant` 判定（volatile/aggregate/subquery 排除）；`fold_filter`；`simplify_predicates(select, is, current_db, propagate, ...)`；常量 true CNF 项过滤（:1996-2007） | S0/S1 | 与 TiDB 规则清单对应（IN/`<>` 交集、空 OR 分支裁剪、PropagateConstant） |
| 错误分支 | 折叠失败保留原表达式；运行时错误保持运行时触发 | 注释明确：仅求值成功才替换（模块头 :11-12）；strict DML 字符串→时间 cast 保持未折叠以在 DML 上下文报 1292（:129-135） | S0/S1 | 语义对齐细致 |
| 合成函数 | TiDB 无 | `__sealdb_assign`/`__sealdb_getvar` 列入 volatile（禁止折叠，防副作用重复）；`__sealdb_interval` 对无数字前缀的特殊处理；`__collate`/`__convert_using`/`__utf8mb4_literal`/`__charset_literal` 不折叠 | S2 | 合成函数（AU-008）在折叠规则中的专门规避分支 |
| 边界语义 | collation/charset introducer 保留 | 由上述 volatile 名单保护 | S0/S1 | — |

### 2.1 关键信号核实（E1）

- `__sealdb_assign`/`__sealdb_getvar`（:61-62）：**正确性保护**——若折叠会重复副作用，必须保留；属必要规避但暴露合成函数设计耦合。
- `__sealdb_interval`（:115-123）：无数字前缀的 INTERVAL 文本不折叠，保证 strict mode 运行时 1292。
- `SEALDB_NO_FOLD_PRUNE` :1993：设置后将 `before=0`，从而常量 true 过滤总被报告为 `pruned=true`（`conjuncts.len() != 0`）——注意该开关的语义实际是**强制认为发生变化**（导致 `compose_cnf` 重建/重跑规则），而非仅禁用裁剪；这是调试对齐留下的行为差异。
- 无 DB 名门控、无静态 EXPLAIN fixture。

## 3. 性能设计评述（非语言本身）

- **算法/数据结构**：bottom-up 折叠 O(|AST|)；`simplify_predicates` 在 CNF 块上做 O(n²) 级配对/求交（TiDB 类似规则也在块内做等价比较），对超大 WHERE（数百 conjuncts）可能有平方开销，属可接受范围。
- **执行模型**：规划期一次性重写，不涉及运行时。
- **资源与退化风险**：`SEALDB_NO_FOLD_PRUNE` 若误开会导致规则反复判定 `changed=true`（潜在重复重写开销/行为差异），但默认关闭。
- **实测证据**：无（Phase 4 待做）。

## 4. 简化与模拟账本

| 发现 | 位置 | 分类 | 严重度 | 证据等级 |
|---|---|---|---|---|
| `__sealdb_assign`/`__sealdb_getvar`/`__sealdb_interval`/`__collate` 等合成函数需在折叠规则中显式规避（合成函数耦合） | `rule_constant_fold.rs:61-62,115-123` 等 | S2 / D1,D8 | P2 | E1 |
| `SEALDB_NO_FOLD_PRUNE` 开关语义使常量 true 过滤恒判定为 `pruned`（等价于禁用后强制重建表达式） | `rule_constant_fold.rs:1993-2007` | S2 / D8,D11 | P3 | E1 |

## 5. 结论

- **模块结论**：`simplified`
- **置信度**：中（折叠判定、volatile 名单、strict cast、env 开关已 E1 精读；`simplify_predicates` 内部 IN/`<>` 求交与传播算法未逐行核对）
- **未覆盖分支 / 下一步**：
  1. 核对 `simplify_predicates` 与 TiDB `PredicateSimplification`/`PropagateConstant` 的覆盖差异（如 `BETWEEN`、`IN` 子查询、`NULL` 语义）。
  2. Phase 4 验证大 WHERE 的规划耗时。

## 6. 修复记录（2026-12-30，AU-011 / AU-007 / AU-008）

- 已删除 `SEALDB_NO_FOLD_PRUNE` 调试开关；常量折叠裁剪恢复统一判定 `before = conjuncts.len()`，不再通过环境变量强制 `pruned=true`。
- **AU-008（已修复）**：`is_volatile_func`/`is_constant` 改由 `sealdb_parser::ast::internal` 注册表查询 `is_fold_barrier`/`is_interval_function`，移除硬编码合成函数名单；有状态/元数据包装（`@v :=`/`@v`、`_utf8mb4`、`_ascii`、`CONVERT USING`、`COLLATE`）保持不折叠（常量 `__sealdb_varcoll` 仍可折叠以维持 EXPLAIN 兼容），`__sealdb_interval` 无数字前缀检查保持不变；新增 `keeps_internal_state_and_metadata_wrappers_unfolded` 单测。
