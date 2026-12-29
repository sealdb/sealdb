# 审计工作区（Rewrite Audit Workspace）

> 规范见 [../rewrite-audit.md](../rewrite-audit.md)。本目录只存放审计产物，不包含业务代码。

## 目录

```text
project/audit/
├── README.md           # 本文件
├── CARD_TEMPLATE.md    # 单文件/模块对照卡模板
├── ledger.md           # 发现账本（AU-xxx）
└── cards/              # 精读卡片，按 pkg 路径镜像存放（Phase 2 起）
    └── <package>/<file>.md
```

自动扫描产物位于 `project/reports/rewrite-audit/phase-0/`：

```bash
python3 project/scripts/audit_scan.py \
  --rust-root . \
  --tidb-root /Users/wslu/work/github/db/pingcap/tidb \
  --json project/reports/rewrite-audit/phase-0/baseline.json \
  --md project/reports/rewrite-audit/phase-0/summary.md
```

## 工作流

1. 读自动基线 → 取候选清单（大文件、S3/S4 风险命中、rust_only）。
2. 对目标文件填写一张 `cards/...md`（模板见 `CARD_TEMPLATE.md`）。
3. 每个非 S0/S1 发现登记到 `ledger.md`，给 `AU-xxx` 编号与 S 级别、P 级别。
4. 包级结论汇总进卡片目录的 `<package>/README.md`（Phase 2 起）。
5. 只读审计：修复另行开任务，修复后回填账本状态。

## 约定

- 行号引用：`path/file.rs:123` / `path/file.go:456`。
- 证据等级：E0–E5（见规范 §5.1）；S 级别：S0–S4（§4）；严重度：P0–P3（§5.2）。
- 自动扫描命中只作线索，必须 E1 精读确认后才写入账本。
