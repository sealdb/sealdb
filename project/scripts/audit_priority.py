#!/usr/bin/env python3
"""Phase-1 audit priority queue built from the Phase-0 baseline.

Reads ``project/reports/rewrite-audit/phase-0/baseline.json`` (output of
``audit_scan.py``) and the parity manifest, scores every production Rust file
for manual E1 review, and writes:

  project/reports/rewrite-audit/phase-1/priority.json
  project/audit/priority-queue.md

The score is a triage aid only; tags explain why a file is on the queue.
"""

from __future__ import annotations

import argparse
import json
from pathlib import Path

WAVE_BY_PACKAGE = {
    "pkg/planner": "Wave 1",
    "pkg/expression": "Wave 1",
    "pkg/types": "Wave 1",
    "pkg/executor": "Wave 2",
    "pkg/tablecodec": "Wave 2",
    "pkg/util": "Wave 2",
    "pkg/session": "Wave 3",
    "pkg/sessionctx": "Wave 3",
    "pkg/sessiontxn": "Wave 3",
    "pkg/ddl": "Wave 3",
    "pkg/store": "Wave 3",
    "pkg/distsql": "Wave 3",
    "pkg/kv": "Wave 3",
    "pkg/table": "Wave 3",
    "pkg/statistics": "Wave 3",
    "pkg/infoschema": "Wave 3",
    "pkg/meta": "Wave 3",
    "pkg/domain": "Wave 3",
    "pkg/parser": "Wave 4",
    "pkg/server": "Wave 4",
    "pkg/privilege": "Wave 4",
    "pkg/bindinfo": "Wave 4",
    "pkg/config": "Wave 4",
    "pkg/errno": "Wave 4",
    "cmd/tidb-server": "Wave 4",
}


def score_file(entry: dict, manifest: dict) -> tuple[float, list[str]]:
    """Return (score, reasons) for one production file."""
    score = 0.0
    reasons: list[str] = []
    file = entry["file"]
    lines = entry.get("prod_lines", entry["lines"])

    if lines >= 1000:
        score += min(lines / 1000.0 * 2.0, 12.0)
        reasons.append(f"{lines} 生产行")
    over300 = entry.get("functions_over_300", 0)
    if over300:
        score += over300 * 3.0
        reasons.append(f"{over300} 个 >=300 行函数")

    gates = entry.get("db_gates", 0)
    if gates:
        score += gates * 10.0
        reasons.append(f"{gates} 处 DB 名门控")

    if entry.get("is_explain"):
        score += 12.0
        reasons.append("EXPLAIN fixture 模块")
        exp = entry.get("explain") or {}
        sql = exp.get("sql_text_contains", 0)
        if sql:
            score += min(sql * 0.8, 12.0)
            reasons.append(f"{sql} 处 SQL 文本匹配")
        lits = exp.get("explain_row_literals", 0)
        if lits:
            score += min(lits * 0.2, 6.0)
            reasons.append(f"{lits} 处 ExplainRow 字面量")

    synth = entry.get("synthetic", 0)
    if synth:
        score += min(synth * 0.6, 10.0)
        reasons.append(f"{synth} 处 __sealdb 合成符号")

    env = entry.get("env", 0)
    if env:
        score += min(env * 2.0, 8.0)
        reasons.append(f"{env} 处 SEALDB_* 环境变量")

    unwrap = entry.get("unwrap_expect", 0)
    density = (unwrap * 1000.0 / lines) if lines else 0.0
    if density >= 20.0:
        score += min(density / 10.0, 8.0)
        reasons.append(f"unwrap 密度 {density:.1f}/k 行（{unwrap} 次）")

    status = manifest.get("files", {}).get(file)
    if status is None and file in manifest.get("rust_only", {}):
        status = manifest["rust_only"][file]
    if isinstance(status, dict):
        st = status.get("status")
        if st in ("partial", "stub") and lines >= 200:
            score += 3.0
            reasons.append(f"manifest={st}")
    elif lines >= 500:
        score += 2.0
        reasons.append("未登记 manifest")

    return score, reasons


def main() -> int:
    ap = argparse.ArgumentParser(description="Build the audit priority queue")
    ap.add_argument("--baseline", default="project/reports/rewrite-audit/phase-0/baseline.json")
    ap.add_argument("--manifest", default="project/parity/status.json")
    ap.add_argument("--json", dest="json_out", default="project/reports/rewrite-audit/phase-1/priority.json")
    ap.add_argument("--md", dest="md_out", default="project/audit/priority-queue.md")
    ap.add_argument("--top", type=int, default=60)
    args = ap.parse_args()

    baseline = json.loads(Path(args.baseline).read_text(encoding="utf-8"))
    manifest = json.loads(Path(args.manifest).read_text(encoding="utf-8"))

    files = [f for f in baseline["files"] if not f.get("is_test_file")]
    scored = []
    for entry in files:
        score, reasons = score_file(entry, manifest)
        if score < 8.0:
            continue
        wave = WAVE_BY_PACKAGE.get(entry["package"], "Unassigned")
        scored.append(
            {
                "file": entry["file"],
                "package": entry["package"],
                "wave": wave,
                "score": round(score, 1),
                "prod_lines": entry.get("prod_lines", entry["lines"]),
                "reasons": reasons,
            }
        )
    scored.sort(key=lambda r: (-r["score"], -r["prod_lines"], r["file"]))
    for rank, row in enumerate(scored, 1):
        row["rank"] = rank

    summary = {
        "generated_from": args.baseline,
        "candidate_count": len(scored),
        "waves": {},
    }
    for row in scored:
        w = row["wave"]
        summary["waves"].setdefault(w, {"files": 0, "prod_lines": 0, "top": []})
        summary["waves"][w]["files"] += 1
        summary["waves"][w]["prod_lines"] += row["prod_lines"]
    for w, info in summary["waves"].items():
        info["top"] = [r["file"] for r in scored if r["wave"] == w][:10]

    payload = {"summary": summary, "rows": scored}
    out = Path(args.json_out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(payload, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")

    lines = [
        "# Phase-1 审计优先级队列",
        "",
        "> 由 `project/scripts/audit_priority.py` 从 Phase-0 baseline 生成；"
        "分数只用于排序 E1 精读顺序，定级以对照卡为准。",
        "",
        f"- 候选文件：{len(scored)}",
        "",
        "## 1. 波次分布",
        "",
        "| 波次 | 候选文件 | 生产行数 | Top 文件 |",
        "|---|---:|---:|---|",
    ]
    order = {"Wave 1": 0, "Wave 2": 1, "Wave 3": 2, "Wave 4": 3, "Unassigned": 4}
    for w in sorted(summary["waves"], key=lambda x: order.get(x, 9)):
        info = summary["waves"][w]
        top = ", ".join(f"`{f.split('/')[-1]}`" for f in info["top"][:5])
        lines.append(f"| {w} | {info['files']} | {info['prod_lines']} | {top} |")
    lines += [
        "",
        f"## 2. Top {args.top} 文件",
        "",
        "| 排名 | 分数 | 波次 | 文件 | 生产行 | 命中原因 |",
        "|---:|---:|---|---|---:|---|",
    ]
    for row in scored[: args.top]:
        lines.append(
            f"| {row['rank']} | {row['score']} | {row['wave']} | `{row['file']}` | "
            f"{row['prod_lines']} | {'；'.join(row['reasons'])} |"
        )
    lines.append("")
    Path(args.md_out).parent.mkdir(parents=True, exist_ok=True)
    Path(args.md_out).write_text("\n".join(lines), encoding="utf-8")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
