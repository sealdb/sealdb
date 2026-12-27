# TiKV client spike

Purpose: validate the Rust `tikv-client` 0.4.x surface before committing the
`pkg/store/driver` adapter design.

## Run

```bash
export PD_ENDPOINTS=127.0.0.1:2379
cargo run --manifest-path tools/spikes/tikv-client/Cargo.toml
```

The spike uses a per-run unique key prefix (`spike:<nanos>:*`) so a failed run
cannot leave a lock that blocks the next one.

A pinned local cluster can be started with
`./project/scripts/run_local_pd_tikv.sh`.

## Checklist

- [x] `TransactionClient::new` connects to PD
- [x] `current_timestamp` returns a monotonic PD timestamp
- [x] optimistic `begin` / `put` / `get` / `commit`
- [x] `Snapshot` read at a commit timestamp
- [x] pessimistic `begin_pessimistic` / `get_for_update` / `put` / `commit`
- [x] lock conflict maps to `PessimisticLockError(ResolveLockError)`
- [x] optimistic write conflict maps to `MultipleKeyErrors([KeyError(WriteConflict)])`
- [x] `RawClient::coprocessor` probed: plugin-only RPC, **no tipb DAG**; DAG uses
      `kvproto + tonic` in `pkg/store/copr`
- [x] TLS and API v2 / keyspace configuration surface constructible (no TLS /
      API v2 cluster to connect to locally)

Record pass/fail and gaps in `project/decisions/0004-tikv-client-strategy.md`.
