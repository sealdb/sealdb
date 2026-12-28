# Changelog

All notable changes to SealDB are documented in this file.

## v0.1.0 — First Public Preview (2026-12-29)

**SealDB** is a Rust rewrite of the TiDB SQL compute layer that keeps PD and TiKV unchanged. It replaces the Go compute stack with a single Rust workspace covering the MySQL protocol, SQL parsing, planning and optimization, execution, metadata and DDL, privileges, sessions, and distributed transaction orchestration.

This is the first tagged preview of the complete compute path, targeting compatibility with the TiDB v8.5.8 baseline.

### Compatibility baseline

- Compute-layer reference: TiDB v8.5.8
- Storage services: PD v8.5.8, TiKV v8.5.8 (unmodified)
- Toolchain: Rust 1.99.1, Edition 2024
- SQL parser: sqlparser 0.63.x
- TiKV client: tikv-client 0.4.x
- License: Apache-2.0

### Highlights

- **Complete Rust compute layer**: 24 crates under `pkg/` mirroring the TiDB package layout, plus the `sealdb-server` CLI and an integration test harness.
- **TiDB v8.5.8 compatibility target**: results, error codes, warnings, and `EXPLAIN` shapes are compared against authoritative TiDB goldens.
- **Dual storage backends**: in-process `MemStorage` (`--store memory`) and distributed TiKV with PD (`--store tikv --pd <endpoints>`), sharing the same SQL and transaction layer.
- **255 integration suites green**: 246 TiDB v8.5.8-derived suites (96.5%) plus 9 local smoke suites, exercised against both `MemStorage` and a live PD + TiKV cluster with zero skipped suites.
- **TiKV Coprocessor DAG pushdown**: TableScan, Selection, and Limit pushdown with typed remote decoding and collation-aware string predicates.
- **MySQL protocol server and CLI**: `--listen`, `--execute`, `--parse --ast-json`, TLS, prepared statements, and multi-result-set support.

### What's included

#### SQL engine

- Core DDL: `CREATE` / `DROP` / `ALTER` database and table, indexes, views, sequences, partitioned tables (RANGE/LIST/HASH, `RANGE COLUMNS`, partition reorg), temporary tables, generated columns, foreign keys, and multi-valued indexes.
- DML and transactions: `INSERT` / `REPLACE` / `UPDATE` / `DELETE`, multi-table DML, strict-mode and overflow checks, auto-increment, default values, and DDL metadata/job history (`ddl_jobs`).
- Queries: inner/outer/semi/anti joins, hash/merge/index joins, subqueries and derived tables, CTE (including recursive CTE), window functions, `UNION` / `UNION ALL`, `GROUP BY ... WITH ROLLUP`, `DISTINCT`, `ORDER BY`, `LIMIT`, prepared statements, and plan cache.
- MySQL-compatible type system: signed/unsigned integers, `DECIMAL`, `FLOAT` / `DOUBLE`, `BIT`, `DATE` / `TIME` / `DATETIME` / `TIMESTAMP`, strings, `ENUM` / `SET`, binary types, and `JSON`.
- Charset and collation support across the `utf8mb4` family, including `utf8mb4_bin` and `utf8mb4_0900_bin`.
- Session and security: session variables and `SET_VAR` scope, temporary tables, transaction modes, privilege checks (`GRANT` / `REVOKE`), `information_schema`, `SHOW` / `DESC`, and `EXPLAIN` variants.

#### Planner and optimizer

- Rule-based optimizer (RBO) aligned with the TiDB v8.5.8 rule order: predicate pushdown, column pruning, constant propagation, outer-to-inner join rewriting, join reordering (DP/greedy), partition pruning, index merge, index selection, TopN and window derivation, subquery decorrelation, and more.
- Cost models v1/v2 with `ANALYZE`-driven statistics, pseudo statistics, selectivity estimation, histograms, and CMSketch.
- `EXPLAIN` formats: `row`, `brief`, `json`, `dot`, `hint`, `verbose`, `tidb_json`, `binary`, `plan_cache`, `cost_trace`, and `true_card_cost`.
- Optimizer hints, prepared-statement plan cache, and TiDB-compatible session variables.

#### Execution engine

- Volcano-style iterator execution over `Chunk` batches.
- Operators for hash join, merge join, index join, index lookup, point get, batch point get, hash/stream aggregation, sort, TopN, window functions, Apply, Union, Limit, DML, and DDL execution.
- Local evaluation on top of either in-process storage or TiKV transactions.

#### Storage, transactions, and Coprocessor

- TiDB-compatible key encoding: tablecodec, rowcodec, index key layout, and meta keys.
- Optimistic and pessimistic two-phase commit (prewrite/commit/rollback), PD TSO timestamps, snapshot reads, `SELECT ... FOR UPDATE`, and write-conflict reporting.
- TiKV Coprocessor pushdown:
  - `TableScan` with typed remote row decoding (integers, decimals, floats, binary/char strings, `ENUM` / `SET`, `BIT`, `DATE` / `DATETIME` / `TIMESTAMP` / `TIME`, and more).
  - `Selection` predicates with `AND` / `OR` / `NOT`, `IS NULL`, `BETWEEN`, `IN`, and typed comparisons across signed/unsigned integers, `DECIMAL` / `DOUBLE`, binary/char strings, time types, and collation-aware `utf8mb4` comparisons.
  - `Limit` pushdown for simple table scans.
- Unsupported predicate families and collations automatically fall back to local evaluation.

#### Protocol and CLI

- MySQL wire protocol server (`sealdb-server --listen`): handshake, TLS upgrade, `COM_QUERY`, `COM_PING`, `COM_QUIT`, `COM_STMT_PREPARE` / `COM_STMT_EXECUTE` / `COM_STMT_CLOSE`, multi-result sets, and auth-plugin handling.
- `sealdb-server` CLI: `--execute`, `--parse --ast-json`, `--store memory|tikv`, `--pd`, and `--listen`.

#### Verification and tooling

- Go oracle tool (`tools/oracle`) for differential AST/parse/result testing against the TiDB v8.5.8 parser, wired into CI as `oracle-smoke`.
- Parity manifest covering mapped Go entries plus rust-only modules, with strict validation via `project/scripts/parity_check.py --strict`.
- GitHub Actions workflow covering `unzip` of `tests/integrationtest/s.zip`, timezone-pinned (`Asia/Shanghai`) integration goldens, `cargo fmt --check`, `cargo clippy -D warnings`, workspace tests, `SELECT 1` CLI smoke, integration `green+local` gate, and oracle smoke.

### Quality and testing

- 49 workspace test binaries / 498 unit tests passing.
- 255 integration suites: 246 authoritative TiDB v8.5.8 suites and 9 local smoke suites.
- All 255 suites tracked as green on both `MemStorage` and live PD + TiKV with zero skipped suites.
- Live TiKV smoke validation with `SEALDB_USE_COP_RPC=1`.
- GitHub Actions CI green on `main` at the `v0.1.0` tag.

### Known limitations

- This is a pre-1.0 preview; SQL edge cases and TiDB compatibility details may still differ, and APIs may change.
- The Cascades optimizer is scaffolded but not enabled by default (`tidb_enable_cascades_planner=OFF`); planning is driven by the rule-based optimizer plus cost models v1/v2.
- Coprocessor pushdown currently covers `TableScan`, `Selection`, and `Limit`; aggregate pushdown is not yet implemented. Certain collations and JSON remote decoding fall back to local execution.
- Full TiFlash/MPP distributed execution and the broader TiDB ecosystem (distributed DDL/task framework and surrounding tooling) are outside the scope of this preview.
- Single-node compute serving; storage high availability is provided by PD/TiKV.

### Getting started

```bash
rustup toolchain install 1.99.1

# In-memory SQL execution
cargo run -p sealdb-server-bin -- --store memory --execute "SELECT 1"

# Start the MySQL protocol server (in-memory)
cargo run -p sealdb-server-bin -- --store memory --listen 127.0.0.1:4000

# Start the MySQL protocol server against PD + TiKV
cargo run -p sealdb-server-bin -- --store tikv --pd 127.0.0.1:2379 --listen 127.0.0.1:4000
```

Run the test suites:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
./tests/integrationtest/run-tests.sh -s memory
```

### Documentation

- README: project overview and quick start
- `project/` engineering handbook: requirements, architecture, roadmap, progress, testing, conventions, and ADRs

**Full commit history:** `6824115..v0.1.0`
