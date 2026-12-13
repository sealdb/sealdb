# explain_cte — CTE 消费端谓词下推与自连接形态

- 日期：2026-12-13
- 阶段：R2（`explain_cte` 仍为 `in_progress`）
- 关联：`pkg/planner/core/{planbuilder,explain,rule_predicate_push_down}.rs`

## 问题 / 目标

`explain_cte` 与 TiDB v8.5.8 golden 有 6 类结构性差异；先处理「CTE 消费端谓词下推」
（H1）与「CTE 自连接投影/估算」（H6），二者可独立验证且不牵动其他子系统。

## 观察与证据

H1：`with q(a,b) as (select * from t1) select … from q, q q1 where q.a=1 and q1.a=2`
TiDB 把两个消费端的过滤合并成 `c1 IN (1, 2)` 压入共享 seed，得到
`Batch_Point_Get handle:[1 2]`、`CTE 2.00`；SealDB 只在消费端保留 `Selection`，
seed 仍是 `TableFullScan 10000`。

H6：`cte1 dt1 join cte1 dt2 on dt1.c1 = dt2.c1`（递归 CTE + limit 1）
TiDB 无 `Projection`，join `6400.80`，键印 `t1.c1`；SealDB 多一层 `Projection`、
join `8001.00`、键印 `cte1.c1`。

## 根因 / 结论

- 物化 CTE 的 seed 在 `build_cte_plan` 里先于消费端谓词构建，物理化之后无法再把
  `SELECT … WHERE` 变成点查；所以必须在 seed 的 `SelectStmt` 上先注入谓词。
- 消费端谓词到 seed 列的映射需要 `alias → (seed table, seed column)`，此前只对递归
  CTE 注册（`CTE_SEED_OUTPUTS`）。
- `Selection` over 物化 CTE 的 TiDB 估算统一是 child×0.8（该结果没有列统计）；原先
  `filter_selectivity` 走了 1/1000 pseudo 路径给出 `0.00`。
- `self_join_star_projection` 的 `bare_access` 不认 CTE 侧，故 CTE 自连接保留了
  `Projection`；join 估算也落到 `min*1.25` 分支。

## 行动

- `build_cte_plan`：提前计算并注册物化 CTE 的 output 映射；把当前查询块消费端
  谓词（WHERE + JOIN ON）重绑定到 seed 列，同列等价谓词折叠成 `IN (...)`，
  否则 `OR` 合并后注入 seed 的 `WHERE`。
- `build_with_schema_inner`：FROM 构建期间挂载/恢复 `CTE_CONSUMER_PREDS`。
- `explain`：`rewrite_seed_col_names` 同步走消费端 `Selection` 与 HashJoin 键；
  物化 CTE 上的 `Selection` 用 0.8；CTE 自连接 join key 唯一时 est 取 `min(l, r)`。
- `self_join_star_projection`：同一 CTE 自连接（FROM 顺序一致）省略 dedup Projection。

## 遗留

`explain_cte` 仍差 6 个 hunk：

1. `EXISTS (WITH RECURSIVE …)` 的相关子查询去关联（CTE 版 Apply → CARTESIAN semi join）。
2. `year_total` 大查询：多消费端谓词跨查询块合并进 Union seed（需语句级 CTE 谓词
   登记 + 事后重建 seed），以及 `div(…, 0.000000)` 常量渲染。
3. `all_data`：派生表内消费谓词（无限定列）的合并与 `not(isnull(bench_type))`。
4. `id IN (SELECT id FROM t2)`：CTE IN 子查询去关联（semi join + HashAgg）。
5. UPDATE/INSERT 的派生表 join：`t`/`tt` 别名回绑、null-reject 推导、est 舍入。
6. `DELETE … USING … (SELECT … (WITH temp …))`：错误 1235（derived table in
   UPDATE/DELETE）与行数差异。

Gate A（memory）：203 套件 PASS；planner 单测 61 通过。
