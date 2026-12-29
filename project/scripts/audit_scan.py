#!/usr/bin/env python3
"""Phase-0 rewrite-audit scanner: metrics and risk signals for SealDB vs TiDB.

This scanner is deliberately heuristic: it produces candidate lists for the
manual audit (E1 read) described in ``project/rewrite-audit.md``. It does not
change code and does not decide fidelity verdicts on its own.

Usage:
  python3 project/scripts/audit_scan.py \
    --rust-root . \
    --tidb-root /Users/wslu/work/github/db/pingcap/tidb \
    --json project/reports/rewrite-audit/phase-0/baseline.json \
    --md project/reports/rewrite-audit/phase-0/summary.md
"""

from __future__ import annotations

import argparse
import bisect
import json
import re
from collections import Counter, defaultdict
from datetime import datetime, timezone
from pathlib import Path

IGNORED_DIRS = {"target", ".git"}
THRESHOLD_FUNC = 300
THRESHOLD_FUNC_HUGE = 1000
THRESHOLD_FILE = 1000

FN_RE = re.compile(r"\bfn\s+([A-Za-z_][A-Za-z0-9_]*)")
UNWRAP_RE = re.compile(r"\.unwrap\(\)|\.expect\(")
TODO_RE = re.compile(r"\b(?:todo|unimplemented)!\s*\(")
PANIC_RE = re.compile(r"\bpanic!\s*\(")
UNSAFE_RE = re.compile(r"\bunsafe\b")
# Only real reads of the environment count as env flags; `SEALDB_*_FN` string
# constants (parser rewrite markers) are not environment variables.
ENV_RE = re.compile(r'(?:env::var_os|env::var|env_flag)\(\s*"(SEALDB_[A-Z0-9_]+)"')
SYNTH_RE = re.compile(r"__SEALDB_[A-Za-z0-9_]+|__sealdb_[A-Za-z0-9_]+")
DB_GATE_RE = re.compile(r'current_db_name\(\)\s*(==|!=)\s*"([^"]+)"')
DB_LOCAL_GATE_RE = re.compile(r'\bdb\s*(==|!=)\s*"([^"]+)"')
DB_EQ_IGNORE_RE = re.compile(
    r'current_db_name\(\)\s*\.\s*eq_ignore_ascii_case\(\s*"([^"]+)"\s*\)'
)
DB_REF_RE = re.compile(r"current_db_name\(")
TEST_ATTR_RE = re.compile(r"#\[(?:tokio::)?test(?:\([^]]*\))?\]")
IGNORE_ATTR_RE = re.compile(r"#\[ignore(?:\([^]]*\))?\]")
EXPLAIN_ROW_RE = re.compile(r"ExplainRow\s*\{")
INCLUDE_STR_RE = re.compile(r'include_str!\s*\(\s*"([^"]+)"\s*\)')
SCHEMA_CONST_RE = re.compile(
    r'const\s+([A-Z0-9_]*DB[A-Z0-9_]*)\s*:\s*&str\s*=\s*"([^"]+)"'
)
CONTAINS_LIT_RE = re.compile(r'\.contains\("')


def iter_rs_files(rust_root: Path):
    for top in ("pkg", "cmd"):
        base = rust_root / top
        if not base.exists():
            continue
        for path in sorted(base.rglob("*.rs")):
            if any(part in IGNORED_DIRS for part in path.parts):
                continue
            yield path.relative_to(rust_root).as_posix(), path


def package_of(rel: str) -> str:
    parts = rel.split("/")
    if len(parts) >= 2 and parts[0] in ("pkg", "cmd"):
        return f"{parts[0]}/{parts[1]}"
    return parts[0]


def mask_rust(text: str) -> str:
    """Blank comments and string/char literal bodies, preserving newlines.

    Used for brace matching and keyword scans so braces/symbols in comments and
    literals do not distort function-length heuristics.
    """
    out = list(text)
    n = len(text)

    def blank(a: int, b: int) -> None:
        for k in range(a, min(b, n)):
            if out[k] != "\n":
                out[k] = " "

    def raw_string_end(i: int) -> int | None:
        if i > 0 and (text[i - 1].isalnum() or text[i - 1] in "_'"):
            return None
        if text.startswith(("br", "rb"), i):
            prefix_end = i + 2
        elif text[i] == "r":
            prefix_end = i + 1
        else:
            return None
        j = prefix_end
        hashes = 0
        while j < n and text[j] == "#":
            hashes += 1
            j += 1
        if j >= n or text[j] != '"':
            return None
        close = '"' + "#" * hashes
        end = text.find(close, j + 1)
        if end == -1:
            return n
        return end + len(close)

    def char_end(i: int) -> int | None:
        if i + 1 >= n:
            return None
        j = i + 2
        if text[i + 1] == "\\":
            j = i + 3
            while j < n and j < i + 18:
                if text[j] == "\\":
                    j += 2
                    continue
                if text[j] == "'":
                    return j + 1
                if text[j] == "\n":
                    return None
                j += 1
            return None
        if i + 2 < n and text[i + 2] == "'":
            return i + 3
        return None

    i = 0
    while i < n:
        ch = text[i]
        if ch == "/" and i + 1 < n and text[i + 1] == "/":
            j = text.find("\n", i)
            if j == -1:
                j = n
            blank(i, j)
            i = j
            continue
        if ch == "/" and i + 1 < n and text[i + 1] == "*":
            depth = 1
            j = i + 2
            while j < n and depth:
                if text.startswith("/*", j):
                    depth += 1
                    j += 2
                elif text.startswith("*/", j):
                    depth -= 1
                    j += 2
                else:
                    j += 1
            blank(i, j)
            i = j
            continue
        if ch in "rb":
            raw_end = raw_string_end(i)
            if raw_end is not None:
                blank(i, raw_end)
                i = raw_end
                continue
        if ch == '"':
            j = i + 1
            while j < n:
                if text[j] == "\\":
                    j += 2
                elif text[j] == '"':
                    j += 1
                    break
                else:
                    j += 1
            blank(i, j)
            i = j
            continue
        if ch == "'":
            c_end = char_end(i)
            if c_end is not None:
                blank(i, c_end)
                i = c_end
                continue
        i += 1
    return "".join(out)


def line_starts(text: str) -> list[int]:
    starts = [0]
    for m in re.finditer("\n", text):
        starts.append(m.end())
    return starts


TEST_SPLIT_RE = re.compile(r"#\[cfg\(test\)\]")


def split_prod_test(rel: str, raw: str) -> tuple[str, str]:
    """Approximate production/test split.

    `*_test.rs` files are entirely test code. Inline tests start at the first
    `#[cfg(test)]` followed within three lines by a `mod` item, matching the
    project convention of a trailing `#[cfg(test)] mod tests { ... }` block.
    """
    if rel.endswith("_test.rs"):
        return "", raw
    lines = raw.splitlines(keepends=True)
    offset = 0
    for i, line in enumerate(lines):
        if TEST_SPLIT_RE.search(line):
            look = "".join(lines[i : i + 4])
            if re.search(r"\bmod\s+[A-Za-z_]", look):
                return raw[:offset], raw[offset:]
        offset += len(line)
    return raw, ""


def collect_db_gates(rel: str, raw: str):
    """Find literal database-name gates in production code."""
    found = []
    for regex, kind in (
        (DB_GATE_RE, "current_db"),
        (DB_LOCAL_GATE_RE, "db_alias"),
        (DB_EQ_IGNORE_RE, "eq_ignore_ascii_case"),
    ):
        for m in regex.finditer(raw):
            line = raw.count("\n", 0, m.start()) + 1
            if kind == "eq_ignore_ascii_case":
                found.append(
                    {"file": rel, "line": line, "op": "==", "db": m.group(1), "kind": kind}
                )
            else:
                found.append(
                    {
                        "file": rel,
                        "line": line,
                        "op": m.group(1),
                        "db": m.group(2),
                        "kind": kind,
                    }
                )
    found.sort(key=lambda g: g["line"])
    return found


def scan_functions(rel: str, text: str, masked: str):
    starts = line_starts(text)
    total = 0
    over = []
    over_300 = 0
    over_1000 = 0
    for m in FN_RE.finditer(masked):
        name = m.group(1)
        brace = masked.find("{", m.end())
        semi = masked.find(";", m.end())
        if brace == -1 or (semi != -1 and semi < brace):
            continue
        depth = 0
        j = brace
        end = -1
        while j < len(masked):
            c = masked[j]
            if c == "{":
                depth += 1
            elif c == "}":
                depth -= 1
                if depth == 0:
                    end = j
                    break
            j += 1
        if end == -1:
            continue
        total += 1
        start_line = bisect.bisect_right(starts, m.start())
        end_line = bisect.bisect_right(starts, end)
        length = end_line - start_line + 1
        if length >= THRESHOLD_FUNC:
            over_300 += 1
            entry = {
                "file": rel,
                "name": name,
                "start_line": start_line,
                "end_line": end_line,
                "lines": length,
            }
            over.append(entry)
            if length >= THRESHOLD_FUNC_HUGE:
                over_1000 += 1
    return {
        "total": total,
        "over_300": over_300,
        "over_1000": over_1000,
        "functions_over_300": over,
    }


def scan_rust(rust_root: Path):
    files = []
    packages = defaultdict(
        lambda: {
            "files": 0,
            "lines": 0,
            "tests": 0,
            "unwrap_expect": 0,
            "todo": 0,
            "db_gates": 0,
            "db_refs": 0,
            "synthetic": 0,
            "env": 0,
            "unsafe": 0,
        }
    )
    env_counter: Counter[str] = Counter()
    synth_counter: Counter[str] = Counter()
    synth_files: Counter[str] = Counter()
    env_files: Counter[str] = Counter()
    db_gates = []
    explain_files = []
    schema_consts = []
    include_str_files = []
    all_functions_over_300 = []
    total_functions = 0
    total_over_300 = 0
    total_over_1000 = 0
    total_tests = 0
    files_with_tests = 0
    total_unwrap = 0
    total_unwrap_test = 0
    total_todo = 0
    total_panic = 0
    total_unsafe = 0
    total_synth = 0
    total_env = 0
    total_db_refs = 0
    total_db_gates = 0
    total_ignored = 0

    for rel, path in iter_rs_files(rust_root):
        raw = path.read_text(encoding="utf-8", errors="ignore")
        lines = raw.count("\n") + (1 if raw and not raw.endswith("\n") else 0)
        nonempty = sum(1 for ln in raw.splitlines() if ln.strip())
        prod_raw, test_raw = split_prod_test(rel, raw)
        prod_lines = prod_raw.count("\n") + (
            1 if prod_raw and not prod_raw.endswith("\n") else 0
        )
        test_lines = lines - prod_lines
        prod_masked = mask_rust(prod_raw)
        test_masked = mask_rust(test_raw)
        # Production-only metrics: function structure, unwraps and risk signals.
        fn_info = scan_functions(rel, prod_raw, prod_masked)
        total_functions += fn_info["total"]
        total_over_300 += fn_info["over_300"]
        total_over_1000 += fn_info["over_1000"]
        all_functions_over_300.extend(fn_info["functions_over_300"])

        unwrap = len(UNWRAP_RE.findall(prod_masked))
        unwrap_test = len(UNWRAP_RE.findall(test_masked))
        todo = len(TODO_RE.findall(prod_masked))
        panic = len(PANIC_RE.findall(prod_masked))
        unsafe = len(UNSAFE_RE.findall(prod_masked))
        tests = len(TEST_ATTR_RE.findall(raw))
        ignored = len(IGNORE_ATTR_RE.findall(raw))
        db_refs = len(DB_REF_RE.findall(prod_raw))
        gates = collect_db_gates(rel, prod_raw)
        db_gate_count = len(gates)
        for m in SCHEMA_CONST_RE.finditer(prod_raw):
            cname, cdb = m.group(1), m.group(2)
            # `SEALDB_*` constants are parser marker/function names, `DB_PREFIX`
            # is a meta key prefix, and `__sealdb_*` values are internal marker
            # schemas rewritten by the parser; none of these gate test schemas.
            if cname.startswith("SEALDB_") or cname == "DB_PREFIX" or cdb.startswith("__sealdb"):
                continue
            schema_consts.append(
                {
                    "file": rel,
                    "line": prod_raw.count("\n", 0, m.start()) + 1,
                    "name": cname,
                    "db": cdb,
                }
            )
        for m in INCLUDE_STR_RE.finditer(prod_raw):
            inc = m.group(1)
            inc_path = (path.parent / inc)
            include_str_files.append(
                {
                    "file": rel,
                    "line": prod_raw.count("\n", 0, m.start()) + 1,
                    "target": inc,
                    "exists": inc_path.exists(),
                    "lines": (
                        sum(1 for _ in inc_path.open("r", encoding="utf-8", errors="ignore"))
                        if inc_path.exists()
                        else 0
                    ),
                }
            )
        synth = SYNTH_RE.findall(prod_raw)
        env_names = ENV_RE.findall(prod_raw)
        for name in env_names:
            env_counter[name] += 1
        if env_names:
            env_files[rel] = len(env_names)
        for name in synth:
            synth_counter[name] += 1
        if synth:
            synth_files[rel] = len(synth)
        db_gates.extend(gates)

        total_unwrap += unwrap
        total_unwrap_test += unwrap_test
        total_todo += todo
        total_panic += panic
        total_unsafe += unsafe
        total_tests += tests
        total_ignored += ignored
        total_db_refs += db_refs
        total_db_gates += db_gate_count
        total_synth += len(synth)
        total_env += len(env_names)
        if tests:
            files_with_tests += 1

        pkg = package_of(rel)
        ps = packages[pkg]
        ps["files"] += 1
        ps["lines"] += lines
        ps["tests"] += tests
        ps["unwrap_expect"] += unwrap
        ps["todo"] += todo
        ps["db_gates"] += db_gate_count
        ps["db_refs"] += db_refs
        ps["synthetic"] += len(synth)
        ps["env"] += len(env_names)
        ps["unsafe"] += unsafe

        is_explain = Path(rel).name.startswith("explain") and "/planner/core/" in rel
        explain_info = None
        if is_explain:
            explain_info = {
                "file": rel,
                "lines": lines,
                "functions": fn_info["total"],
                "functions_over_300": fn_info["over_300"],
                "sql_text_contains": len(CONTAINS_LIT_RE.findall(prod_raw)),
                "explain_row_literals": len(EXPLAIN_ROW_RE.findall(prod_raw)),
                "db_gates": db_gate_count,
            }
            explain_files.append(explain_info)

        files.append(
            {
                "file": rel,
                "package": pkg,
                "lines": lines,
                "prod_lines": prod_lines,
                "test_lines": test_lines,
                "nonempty_lines": nonempty,
                "is_test_file": rel.endswith("_test.rs"),
                "functions": fn_info["total"],
                "functions_over_300": fn_info["over_300"],
                "tests": tests,
                "ignored_tests": ignored,
                "unwrap_expect": unwrap,
                "test_unwrap_expect": unwrap_test,
                "todo": todo,
                "panic": panic,
                "unsafe": unsafe,
                "db_refs": db_refs,
                "db_gates": db_gate_count,
                "synthetic": len(synth),
                "env": len(env_names),
                "is_explain": is_explain,
                "explain": explain_info,
            }
        )

    files.sort(key=lambda x: x["lines"], reverse=True)
    all_functions_over_300.sort(key=lambda x: x["lines"], reverse=True)
    explain_files.sort(key=lambda x: x["lines"], reverse=True)
    db_gates.sort(key=lambda x: (x["file"], x["line"]))
    schema_consts.sort(key=lambda x: (x["file"], x["line"]))
    include_str_files.sort(key=lambda x: -x["lines"])

    return {
        "files": files,
        "packages": dict(packages),
        "summary": {
            "rust_files": len(files),
            "rust_lines": sum(f["lines"] for f in files),
            "prod_lines": sum(f["prod_lines"] for f in files),
            "test_lines": sum(f["test_lines"] for f in files),
            "rust_nonempty_lines": sum(f["nonempty_lines"] for f in files),
            "functions": total_functions,
            "functions_over_300": total_over_300,
            "functions_over_1000": total_over_1000,
            "tests": total_tests,
            "files_with_tests": files_with_tests,
            "ignored_tests": total_ignored,
            "unwrap_expect": total_unwrap,
            "test_unwrap_expect": total_unwrap_test,
            "todo": total_todo,
            "panic": total_panic,
            "unsafe": total_unsafe,
            "db_refs": total_db_refs,
            "db_gates": total_db_gates,
            "synthetic_occurrences": total_synth,
            "synthetic_symbols": len(synth_counter),
            "env_occurrences": total_env,
            "env_names": len(env_counter),
            "explain_files": len(explain_files),
            "schema_const_gates": len(schema_consts),
            "include_str_files": len(include_str_files),
        },
        "functions_over_300": all_functions_over_300,
        "explain_files": explain_files,
        "db_gates": db_gates,
        "schema_consts": schema_consts,
        "include_str_files": include_str_files,
        "env_counter": dict(env_counter.most_common()),
        "env_files": dict(env_files.most_common(20)),
        "synth_counter": dict(synth_counter.most_common()),
        "synth_files": dict(synth_files.most_common(20)),
    }


def load_manifest(rust_root: Path, manifest_path: Path):
    if not manifest_path.exists():
        return {"present": False}
    try:
        data = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        return {"present": True, "error": str(exc)}
    files = data.get("files", {})
    rust_only = data.get("rust_only", {})
    status_counts = Counter(
        v.get("status", "?") for v in files.values() if isinstance(v, dict)
    )
    rust_only_lines = 0
    missing_rust_only = []
    for rel in rust_only:
        p = rust_root / rel
        if p.exists():
            rust_only_lines += sum(1 for _ in p.open("r", encoding="utf-8", errors="ignore"))
        else:
            missing_rust_only.append(rel)
    return {
        "present": True,
        "baseline": data.get("baseline"),
        "mapped_files": len(files),
        "rust_only": len(rust_only),
        "rust_only_lines": rust_only_lines,
        "missing_rust_only": missing_rust_only,
        "status_counts": dict(status_counts),
    }


def scan_tidb_packages(tidb_root: Path):
    out = {}
    for top in ("pkg", "cmd"):
        base = tidb_root / top
        if not base.exists():
            continue
        for d in sorted(base.iterdir()):
            if not d.is_dir():
                continue
            files = 0
            test_files = 0
            lines = 0
            for p in d.rglob("*.go"):
                if "testdata" in p.parts:
                    continue
                if p.name.endswith("_test.go"):
                    test_files += 1
                    continue
                files += 1
                with p.open("r", encoding="utf-8", errors="ignore") as fh:
                    lines += sum(1 for _ in fh)
            out[f"{top}/{d.name}"] = {
                "files": files,
                "lines": lines,
                "test_files": test_files,
            }
    return out


def write_markdown(data: dict, path: Path) -> None:
    s = data["summary"]
    rust = {
        "files": data["files"],
        "functions_over_300": data["functions_over_300"],
        "explain_files": data["explain_files"],
    }
    lines = []
    lines.append("# Rewrite Audit — Phase 0 自动扫描基线\n")
    lines.append(f"- 生成时间：{data['generated_at']}")
    lines.append(f"- Rust root：`{data['roots']['rust']}`")
    lines.append(f"- TiDB root：`{data['roots'].get('tidb') or '(未提供)'}`")
    lines.append(
        "- 复现命令：`python3 project/scripts/audit_scan.py --rust-root . "
        "--tidb-root <path-to-tidb> --json <json> --md <md>`"
    )
    lines.append(
        "- 说明：本报告为**启发式扫描**，仅用于生成 Phase 1/2 候选清单；"
        "S/P 定性与模块结论必须经 E1 精读（见 `project/rewrite-audit.md`）。\n"
    )

    lines.append("## 1. 总览\n")
    lines.append("| 指标 | 数值 |")
    lines.append("|---|---:|")
    for key, label in [
        ("rust_files", "Rust 文件数"),
        ("rust_lines", "Rust 总行数"),
        ("prod_lines", "生产代码行数（不含尾部测试模块）"),
        ("test_lines", "测试代码行数（近似）"),
        ("rust_nonempty_lines", "Rust 非空行数"),
        ("functions", "生产函数总数（启发式）"),
        ("functions_over_300", "函数 >= 300 行"),
        ("functions_over_1000", "函数 >= 1000 行"),
        ("tests", "测试属性数（#[test]/#[tokio::test]）"),
        ("files_with_tests", "含测试的文件数"),
        ("ignored_tests", "#[ignore] 数"),
        ("unwrap_expect", "生产代码 `unwrap()`/`expect()` 数"),
        ("test_unwrap_expect", "测试代码 `unwrap()`/`expect()` 数"),
        ("todo", "`todo!()`/`unimplemented!()` 数"),
        ("panic", "`panic!()` 数"),
        ("unsafe", "`unsafe` 关键字数"),
        ("db_refs", "`current_db_name()` 引用数"),
        ("db_gates", "DB 名门控数（含别名写法）"),
        ("synthetic_occurrences", "`__SEALDB_*` 内部符号引用数"),
        ("env_occurrences", "`SEALDB_*` 环境变量读取数（仅 env::var 等）"),
    ]:
        lines.append(f"| {label} | {s[key]} |")
    lines.append("")

    pm = data.get("parity_manifest", {})
    lines.append("### 1.1 Parity manifest 摘要\n")
    if pm.get("present"):
        lines.append("| 项 | 值 |")
        lines.append("|---|---:|")
        lines.append(f"| baseline | `{pm.get('baseline')}` |")
        lines.append(f"| mapped files | {pm.get('mapped_files')} |")
        lines.append(f"| rust_only | {pm.get('rust_only')}（{pm.get('rust_only_lines')} 行） |")
        for k in sorted(pm.get("status_counts", {})):
            lines.append(f"| status `{k}` | {pm['status_counts'][k]} |")
        if pm.get("missing_rust_only"):
            lines.append(f"| rust_only 中缺失文件 | {len(pm['missing_rust_only'])} |")
    else:
        lines.append("（未找到 manifest 或解析失败）")
    lines.append("")

    lines.append("## 2. 包级分布（按 Rust 行数降序）\n")
    tidb_pkgs = data.get("tidb_packages") or {}
    lines.append("| 包 | 文件 | 行数 | 测试 | unwrap/expect | DB 门控 | synthetic | TiDB 文件 | TiDB 行数 | 行数比 |")
    lines.append("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|")
    for pkg, ps in sorted(
        data["packages"].items(), key=lambda kv: kv[1]["lines"], reverse=True
    ):
        tp = tidb_pkgs.get(pkg)
        if tp and tp["lines"]:
            ratio = f"{ps['lines'] / tp['lines']:.2f}x"
            tf, tl = str(tp["files"]), str(tp["lines"])
        else:
            ratio, tf, tl = "-", "-", "-"
        lines.append(
            f"| `{pkg}` | {ps['files']} | {ps['lines']} | {ps['tests']} | "
            f"{ps['unwrap_expect']} | {ps['db_gates']} | {ps['synthetic']} | "
            f"{tf} | {tl} | {ratio} |"
        )
    lines.append("")

    if tidb_pkgs:
        only_tidb = sorted(set(tidb_pkgs) - set(data["packages"]))
        if only_tidb:
            lines.append("### 2.1 TiDB 存在但 Rust 侧无同名顶层包\n")
            lines.append("| TiDB 包 | 非测试 .go 文件 | 非测试 Go 行数 | 测试 .go 文件 |")
            lines.append("|---|---:|---:|---:|")
            for pkg in only_tidb:
                tp = tidb_pkgs[pkg]
                lines.append(
                    f"| `{pkg}` | {tp['files']} | {tp['lines']} | {tp['test_files']} |"
                )
            lines.append("")
        lines.append(
            "> 注：TiDB Go 行数包含生成代码（如 `pkg/parser/parser.go`），"
            "且不含 `_test.go`；行数比仅用于发现量级异常，不用于判定简化程度。\n"
        )

    lines.append("## 3. 大文件 Top 20\n")
    lines.append("| 文件 | 行数 | 函数 | >=300 行函数 | unwrap/expect |")
    lines.append("|---|---:|---:|---:|---:|")
    for f in rust["files"][:20]:
        lines.append(
            f"| `{f['file']}` | {f['lines']} | {f['functions']} | "
            f"{f['functions_over_300']} | {f['unwrap_expect']} |"
        )
    lines.append("")

    lines.append("## 4. 大函数 Top 20（启发式括号匹配）\n")
    lines.append("| 函数 | 文件:行 | 行数 |")
    lines.append("|---|---|---:|")
    for fn in data["functions_over_300"][:20]:
        lines.append(
            f"| `{fn['name']}` | `{fn['file']}:{fn['start_line']}-{fn['end_line']}` | "
            f"{fn['lines']} |"
        )
    lines.append("")

    lines.append("## 5. 风险信号（候选线索）\n")
    lines.append("### 5.1 EXPLAIN 固定形状/文本门控\n")
    if rust["explain_files"]:
        lines.append(
            "| 文件 | 行数 | 函数 | `.contains(\"` 门控 | `ExplainRow {` 字面量 | DB 门控 |"
        )
        lines.append("|---|---:|---:|---:|---:|---:|")
        for e in rust["explain_files"]:
            lines.append(
                f"| `{e['file']}` | {e['lines']} | {e['functions']} | "
                f"{e['sql_text_contains']} | {e['explain_row_literals']} | "
                f"{e['db_gates']} |"
            )
    lines.append("")

    lines.append(f"### 5.2 `current_db_name()` 门控（共 {len(data['db_gates'])} 条）\n")
    if data["db_gates"]:
        lines.append("| 文件:行 | 写法 | 操作 | 库名 |")
        lines.append("|---|---|---|---|")
        for g in data["db_gates"][:60]:
            kind = g.get("kind", "current_db")
            lines.append(
                f"| `{g['file']}:{g['line']}` | `{kind}` | `{g['op']}` | `{g['db']}` |"
            )
        if len(data["db_gates"]) > 60:
            lines.append(f"\n（其余 {len(data['db_gates']) - 60} 条见 JSON）")
    lines.append("")

    lines.append("### 5.3 `__SEALDB_*` 内部合成符号\n")
    lines.append("| 符号 | 引用次数 |")
    lines.append("|---|---:|")
    for name, count in list(data["synth_counter"].items())[:20]:
        lines.append(f"| `{name}` | {count} |")
    lines.append("")

    lines.append("### 5.4 `SEALDB_*` 环境变量读取（Top 20）\n")
    lines.append("| 变量 | 引用次数 |")
    lines.append("|---|---:|")
    for name, count in list(data["env_counter"].items())[:20]:
        lines.append(f"| `{name}` | {count} |")
    lines.append("")

    lines.append("### 5.5 库名常量门控（golden schema 守卫，扫描盲区补强）\n")
    lines.append("| 文件:行 | 常量 | 库名 |")
    lines.append("|---|---|---|")
    for c in data["schema_consts"][:40]:
        lines.append(f"| `{c['file']}:{c['line']}` | `{c['name']}` | `{c['db']}` |")
    lines.append("")

    lines.append("### 5.6 `include_str!` 内嵌夹具数据\n")
    lines.append("| 引用文件:行 | 数据文件 | 目标行数 | 目标存在 |")
    lines.append("|---|---|---:|---|")
    for inc in data["include_str_files"][:40]:
        lines.append(
            f"| `{inc['file']}:{inc['line']}` | `{inc['target']}` | "
            f"{inc['lines']} | {'是' if inc['exists'] else '否'} |"
        )
    lines.append("")

    lines.append("### 5.7 生产代码 `unwrap()`/`expect()` 最多的文件（Top 15）\n")
    lines.append("| 文件 | 生产次数 | 测试次数 | 行数 | 密度（每千生产行） |")
    lines.append("|---|---:|---:|---:|---:|")
    top_unwrap = sorted(
        rust["files"], key=lambda f: f["unwrap_expect"], reverse=True
    )[:15]
    for f in top_unwrap:
        density = (
            (f["unwrap_expect"] * 1000 / f["prod_lines"]) if f["prod_lines"] else 0
        )
        lines.append(
            f"| `{f['file']}` | {f['unwrap_expect']} | {f.get('test_unwrap_expect', 0)} | "
            f"{f['lines']} | {density:.1f} |"
        )
    lines.append("")

    lines.append("## 6. 结论与下一步\n")
    lines.append(
        "- 本报告只提供度量与候选；Phase 1 需逐条确认 5.1–5.7 的误报，"
        "并补齐 TiDB→SealDB 符号/调用链候选。"
    )
    lines.append(
        "- 优先精读：T1 中 >1000 行文件、`explain*.rs`、DB 名门控、"
        "超大函数、`session.rs`/`planbuilder.rs`/`evaluator.rs` 等热点。"
    )
    lines.append("- 对照卡模板：`project/audit/CARD_TEMPLATE.md`；账本：`project/audit/ledger.md`。")
    lines.append("")
    path.write_text("\n".join(lines), encoding="utf-8")


def main() -> int:
    ap = argparse.ArgumentParser(description="Rewrite-audit Phase-0 scanner")
    ap.add_argument("--rust-root", default=".")
    ap.add_argument("--tidb-root", default="")
    ap.add_argument("--manifest", default="project/parity/status.json")
    ap.add_argument("--json", dest="json_out", default="")
    ap.add_argument("--md", dest="md_out", default="")
    args = ap.parse_args()

    rust_root = Path(args.rust_root).resolve()
    tidb_root = Path(args.tidb_root).resolve() if args.tidb_root else None
    manifest_path = Path(args.manifest)
    if not manifest_path.is_absolute():
        manifest_path = rust_root / manifest_path

    rust = scan_rust(rust_root)
    data = {
        "generated_at": datetime.now(timezone.utc).isoformat(timespec="seconds"),
        "roots": {
            "rust": str(rust_root),
            "tidb": str(tidb_root) if tidb_root and tidb_root.exists() else None,
        },
        "summary": rust["summary"],
        "parity_manifest": load_manifest(rust_root, manifest_path),
        "packages": rust["packages"],
        "files": rust["files"],
        "top_files": rust["files"][:50],
        "functions_over_300": rust["functions_over_300"],
        "explain_files": rust["explain_files"],
        "db_gates": rust["db_gates"],
        "schema_consts": rust["schema_consts"],
        "include_str_files": rust["include_str_files"],
        "env_counter": rust["env_counter"],
        "env_files": rust["env_files"],
        "synth_counter": rust["synth_counter"],
        "synth_files": rust["synth_files"],
        "tidb_packages": {},
    }
    if tidb_root and tidb_root.exists():
        data["tidb_packages"] = scan_tidb_packages(tidb_root)

    payload = json.dumps(data, ensure_ascii=False, indent=2)
    if args.json_out:
        out = Path(args.json_out)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(payload + "\n", encoding="utf-8")
    if args.md_out:
        out = Path(args.md_out)
        out.parent.mkdir(parents=True, exist_ok=True)
        write_markdown(data, out)
    if not args.json_out and not args.md_out:
        print(payload)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
