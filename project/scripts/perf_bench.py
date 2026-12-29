#!/usr/bin/env python3
"""Reproducible Phase-4 micro/OLTP benchmark for TiDB vs SealDB.

Usage:
  python3 project/scripts/perf_bench.py --port 4010 --label tidb --out /tmp/tidb.json
  python3 project/scripts/perf_bench.py --port 4001 --label sealdb --out /tmp/sealdb.json

Runs the same workload (schema, data, SQL text, client, host) against a MySQL
protocol endpoint. Requires `pymysql`.
"""

import argparse
import json
import os
import random
import statistics
import subprocess
import threading
import time

import pymysql

DB = "audit_bench"
ROWS = 20000


def connect(port):
    return pymysql.connect(
        host="127.0.0.1",
        port=port,
        user="root",
        password="",
        autocommit=True,
        charset="utf8mb4",
    )


def timed(fn, repeat):
    samples = []
    values = []
    for _ in range(repeat):
        t0 = time.perf_counter()
        v = fn()
        samples.append((time.perf_counter() - t0) * 1000.0)
        values.append(v)
    samples_sorted = sorted(samples)
    return {
        "repeat": repeat,
        "total_ms": round(sum(samples), 3),
        "mean_ms": round(statistics.mean(samples), 4),
        "median_ms": round(statistics.median(samples), 4),
        "p95_ms": round(samples_sorted[min(len(samples) - 1, int(len(samples) * 0.95))], 4),
        "min_ms": round(min(samples), 4),
        "max_ms": round(max(samples), 4),
        "qps": round(repeat / (sum(samples) / 1000.0), 2),
        "sample_value": str(values[0])[:120],
    }


def rss_kb(marker):
    try:
        out = subprocess.check_output(["ps", "-axo", "pid,rss,command"], text=True)
    except Exception:
        return None
    for line in out.splitlines():
        if marker in line and "perf_bench" not in line and "ps -axo" not in line:
            parts = line.strip().split(None, 2)
            try:
                return int(parts[1])
            except Exception:
                return None
    return None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, required=True)
    ap.add_argument("--label", required=True)
    ap.add_argument("--out", default="")
    ap.add_argument("--rows", type=int, default=ROWS)
    ap.add_argument("--rss-marker", default="")
    args = ap.parse_args()

    port, rows = args.port, args.rows
    rnd = random.Random(42)
    result = {
        "label": args.label,
        "port": port,
        "rows": rows,
        "host": os.uname().nodename,
        "python": os.popen("python3 --version").read().strip(),
        "pymysql": pymysql.__version__,
        "rss_marker": args.rss_marker,
    }

    conn = connect(port)
    with conn.cursor() as cur:
        cur.execute(f"DROP DATABASE IF EXISTS {DB}")
        cur.execute(f"CREATE DATABASE {DB}")
        cur.execute(f"USE {DB}")
        try:
            cur.execute("SELECT VERSION()")
            result["server_version"] = cur.fetchone()[0]
        except Exception as e:
            result["server_version"] = "ERROR: " + str(e)
        cur.execute(
            "CREATE TABLE sbtest ("
            "id BIGINT PRIMARY KEY, "
            "k INT NOT NULL, "
            "c VARCHAR(120) NOT NULL)"
        )
        cur.execute("CREATE INDEX idx_k ON sbtest(k)")

        payload = [str(i % 1000) + "x" * 100 for i in range(rows)]
        # bulk insert in batches of 500
        t0 = time.perf_counter()
        for start in range(0, rows, 500):
            vals = []
            for i in range(start, min(start + 500, rows)):
                vals.append(f"({i + 1},{i % 1000},'{payload[i]}')")
            cur.execute("INSERT INTO sbtest (id,k,c) VALUES " + ",".join(vals))
        result["load_s"] = round(time.perf_counter() - t0, 3)
        result["load_rows_per_s"] = round(rows / result["load_s"], 1)

        cur.execute("CREATE TABLE dim (id INT PRIMARY KEY, name VARCHAR(32))")
        dim_vals = ",".join(f"({i},'d{i}')" for i in range(1000))
        cur.execute("INSERT INTO dim VALUES " + dim_vals)

    # clean first batch/setup queries are done; warm up
    with conn.cursor() as cur:
        cur.execute("SELECT COUNT(*) FROM sbtest")
        cur.fetchall()

    rnd_ids = [rnd.randint(1, rows) for _ in range(500)]
    q = {}

    def one(sql, params=None):
        def f():
            with conn.cursor() as cur:
                cur.execute(sql, params)
                r = cur.fetchall()
                return r if r else None
        return f

    q["select_1_roundtrip"] = timed(one("SELECT 1"), 200)
    pt_iter = iter(rnd_ids * 10)
    up_iter = iter(rnd_ids * 10)
    def point_one():
        rid = next(pt_iter)
        with conn.cursor() as cur:
            cur.execute("SELECT * FROM sbtest WHERE id = %s", (rid,))
            return cur.fetchall()
    def update_one():
        rid = next(up_iter)
        with conn.cursor() as cur:
            cur.execute("UPDATE sbtest SET k = k + 1 WHERE id = %s", (rid,))
        return None
    q["point_select_pk"] = timed(point_one, 500)
    q["update_pk"] = timed(update_one, 200)
    q["index_range_count"] = timed(
        one("SELECT COUNT(*), SUM(k) FROM sbtest WHERE k BETWEEN 100 AND 200"), 30
    )
    q["index_eq_lookup"] = timed(
        one("SELECT id,k FROM sbtest WHERE k = 500 ORDER BY id LIMIT 20"), 50
    )
    q["full_scan_agg"] = timed(one("SELECT COUNT(*), SUM(k) FROM sbtest"), 10)
    q["group_by"] = timed(
        one("SELECT k, COUNT(*) FROM sbtest GROUP BY k ORDER BY k"), 10
    )
    q["order_by_limit"] = timed(
        one("SELECT id,k FROM sbtest ORDER BY k LIMIT 10"), 20
    )
    q["hash_join"] = timed(
        one("SELECT COUNT(*) FROM sbtest s JOIN dim d ON s.k = d.id"), 10
    )
    q["in_subquery"] = timed(
        one("SELECT COUNT(*) FROM sbtest WHERE k IN (SELECT id FROM dim)"), 10
    )
    q["insert_autocommit"] = timed(lambda: _insert_one(conn, rnd), 200)

    # concurrency: 8 threads point selects for ~2 seconds
    stop = time.time() + 2.0
    counts = [0] * 8
    errs = [0] * 8

    def worker(idx):
        try:
            c = connect(port)
            c.select_db(DB)
            while time.time() < stop:
                rid = rnd.randint(1, rows)
                with c.cursor() as cur:
                    cur.execute("SELECT k FROM sbtest WHERE id = %s", (rid,))
                    cur.fetchall()
                counts[idx] += 1
            c.close()
        except Exception:
            errs[idx] += 1

    threads = [threading.Thread(target=worker, args=(i,)) for i in range(8)]
    t0 = time.perf_counter()
    for th in threads:
        th.start()
    for th in threads:
        th.join()
    elapsed = time.perf_counter() - t0
    q["concurrent_point_8t"] = {
        "threads": 8,
        "elapsed_s": round(elapsed, 3),
        "queries": sum(counts),
        "errors": sum(errs),
        "qps": round(sum(counts) / elapsed, 1),
    }

    # EXPLAIN shapes
    explains = {}
    with conn.cursor() as cur:
        for name, sql in [
            ("point", f"EXPLAIN SELECT * FROM sbtest WHERE id = 1"),
            ("range", "EXPLAIN SELECT COUNT(*), SUM(k) FROM sbtest WHERE k BETWEEN 100 AND 200"),
            ("full_scan", "EXPLAIN SELECT COUNT(*), SUM(k) FROM sbtest"),
            ("join", "EXPLAIN SELECT COUNT(*) FROM sbtest s JOIN dim d ON s.k = d.id"),
            ("order_by", "EXPLAIN SELECT id,k FROM sbtest ORDER BY k LIMIT 10"),
        ]:
            try:
                cur.execute(sql)
                explains[name] = [list(map(str, row)) for row in cur.fetchall()]
            except Exception as e:
                explains[name] = "ERROR: " + str(e)

    result["queries"] = q
    result["explain"] = explains
    result["rss_kb_end"] = rss_kb(args.rss_marker) if args.rss_marker else None
    result["finished_at"] = time.strftime("%Y-%m-%dT%H:%M:%S%z")

    # cleanup tables/data (keep DB drop best-effort)
    try:
        with conn.cursor() as cur:
            cur.execute("DROP DATABASE IF EXISTS " + DB)
    except Exception:
        pass
    conn.close()

    text = json.dumps(result, indent=2, ensure_ascii=False)
    if args.out:
        os.makedirs(os.path.dirname(args.out), exist_ok=True) if os.path.dirname(args.out) else None
        with open(args.out, "w") as f:
            f.write(text)
    print(text)


def _insert_one(conn, rnd):
    with conn.cursor() as cur:
        rid = rnd.randint(10_000_000, 99_999_999)
        cur.execute(
            "INSERT INTO sbtest (id,k,c) VALUES (%s,%s,%s)",
            (rid, rid % 1000, "x" * 100),
        )
    return None


if __name__ == "__main__":
    main()
