#!/usr/bin/env python3
"""Fail if production code reintroduces golden-gate patterns (ADR-0008)."""

from __future__ import annotations

import json
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCANNER = Path(__file__).resolve().parent / "audit_scan.py"
GATED_KEYS = ("db_gates", "schema_consts", "include_str_files")


def main() -> int:
    with tempfile.TemporaryDirectory() as tmp:
        out = Path(tmp) / "audit.json"
        subprocess.run(
            [sys.executable, str(SCANNER), "--rust-root", str(ROOT), "--json", str(out)],
            cwd=ROOT,
            check=True,
            stdout=subprocess.DEVNULL,
        )
        data = json.loads(out.read_text(encoding="utf-8"))
    hits = {key: data.get(key, []) for key in GATED_KEYS}
    if any(hits.values()):
        for key, entries in hits.items():
            if entries:
                print(f"ADR-0008 gate failed: {key} has {len(entries)} production hit(s)", file=sys.stderr)
                for entry in entries[:40]:
                    print(f"  {entry}", file=sys.stderr)
        return 1
    print("ADR-0008 audit gate PASS: db_gates=0 schema_const_gates=0 include_str_files=0")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
