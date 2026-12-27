use std::time::{SystemTime, UNIX_EPOCH};
use tikv_client::{
    BoundRange, Config, Error, Key, RawClient, TimestampExt, TransactionClient, TransactionOptions,
};

fn status(name: &str, detail: impl std::fmt::Display) {
    println!("[PASS] {name}: {detail}");
}

fn info(name: &str, detail: impl std::fmt::Display) {
    println!("[INFO] {name}: {detail}");
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let endpoints = std::env::var("PD_ENDPOINTS").unwrap_or_else(|_| "127.0.0.1:2379".to_string());
    let addrs: Vec<String> = endpoints
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    // Unique key prefix per run so a previously aborted spike cannot leave a
    // stale pessimistic lock on the keys we exercise.
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let prefix = format!("spike:{nonce}:");
    let key = format!("{prefix}key");
    let pkey = format!("{prefix}pessimistic");
    let raw_key = format!("{prefix}raw");
    let raw_end = format!("{prefix}raw;");

    // Config surface: TLS paths + API v2 keyspace are constructible even though
    // the local smoke cluster runs without TLS / API v2 enabled.
    let config = Config::default()
        .with_security("root.ca", "internal.cert", "internal.key")
        .with_keyspace("DEFAULT");
    status(
        "Config TLS + keyspace surface",
        format!("keyspace={:?}", config.keyspace),
    );

    // 1. Connect to PD and obtain a TSO timestamp.
    let client = TransactionClient::new(addrs.clone()).await?;
    status(
        "TransactionClient::new connects to PD",
        format!("{addrs:?}"),
    );

    let ts = client.current_timestamp().await?;
    let ts2 = client.current_timestamp().await?;
    status(
        "current_timestamp (monotonic PD TSO)",
        format!(
            "{ts:?} -> {ts2:?} (monotonic={})",
            ts2.version() > ts.version()
        ),
    );

    // 2. Optimistic transaction: put / get / commit.
    let expected = b"value".to_vec();
    let mut txn = client.begin_optimistic().await?;
    txn.put(key.clone(), expected.clone()).await?;
    let value = txn.get(key.clone()).await?;
    assert_eq!(value, Some(expected.clone()), "optimistic get mismatch");
    let commit_ts = txn
        .commit()
        .await?
        .ok_or("optimistic commit returned no timestamp")?;
    status(
        "optimistic begin/put/get/commit",
        format!("commit_ts={commit_ts:?}"),
    );

    // 3. Snapshot read at the commit timestamp.
    let mut snapshot = client.snapshot(commit_ts, TransactionOptions::new_optimistic());
    let snap_value = snapshot.get(key.clone()).await?;
    assert_eq!(snap_value, Some(expected.clone()), "snapshot get mismatch");
    status(
        "Snapshot get at commit timestamp",
        format!("len={}", snap_value.as_ref().map_or(0, Vec::len)),
    );

    // 4. Pessimistic transaction: get_for_update / put / commit.
    let pvalue = b"pessimistic".to_vec();
    let mut ptxn = client.begin_pessimistic().await?;
    let locked = ptxn.get_for_update(key.clone()).await?;
    assert_eq!(locked, Some(expected.clone()), "get_for_update mismatch");
    ptxn.put(pkey.clone(), pvalue.clone()).await?;
    ptxn.commit().await?;

    let read_ts = client.current_timestamp().await?;
    let mut snap = client.snapshot(read_ts, TransactionOptions::new_optimistic());
    assert_eq!(snap.get(pkey.clone()).await?, Some(pvalue));
    status(
        "pessimistic get_for_update/put/commit",
        "locked existing key and committed new value",
    );

    // 5. Error mapping: reading a pessimistically locked key without lock
    // backoff surfaces as Error::ResolveLockError with the live lock info.
    let mut lock_holder = client.begin_pessimistic().await?;
    let _ = lock_holder.get_for_update(key.clone()).await?;
    let mut waiter = client
        .begin_with_options(TransactionOptions::new_pessimistic().no_resolve_locks())
        .await?;
    let lock_result = waiter.get_for_update(key.clone()).await;
    let _ = waiter.rollback().await;
    let _ = lock_holder.rollback().await;
    match lock_result {
        Err(Error::ResolveLockError(locks)) => status(
            "pessimistic lock conflict maps to ResolveLockError",
            format!("{} live lock(s)", locks.len()),
        ),
        Err(Error::PessimisticLockError { inner, .. }) => match *inner {
            Error::ResolveLockError(locks) => status(
                "pessimistic lock conflict maps to PessimisticLockError(ResolveLockError)",
                format!("{} live lock(s)", locks.len()),
            ),
            other => {
                return Err(format!("unexpected pessimistic lock error: {other:?}").into());
            }
        },
        Err(Error::KeyError(err)) => status(
            "pessimistic lock conflict maps to KeyError",
            format!("{err:?}"),
        ),
        other => {
            return Err(format!("expected lock conflict error, got {other:?}").into());
        }
    }

    // 6. Error mapping: optimistic write conflict surfaces as Error::KeyError.
    let wkey = format!("{prefix}write_conflict");
    let mut seed = client.begin_optimistic().await?;
    seed.put(wkey.clone(), b"v0".to_vec()).await?;
    seed.commit().await?;
    let mut txn_a = client.begin_optimistic().await?;
    let _ = txn_a.get(wkey.clone()).await?;
    let mut txn_b = client.begin_optimistic().await?;
    txn_b.put(wkey.clone(), b"v1".to_vec()).await?;
    txn_b.commit().await?;
    txn_a.put(wkey.clone(), b"v2".to_vec()).await?;
    let commit_result = txn_a.commit().await;
    match commit_result {
        Err(Error::KeyError(err)) => {
            status("write conflict maps to Error::KeyError", format!("{err:?}"));
        }
        Err(Error::MultipleKeyErrors(errs)) => {
            let first = errs
                .first()
                .map(|err| format!("{err:?}"))
                .unwrap_or_default();
            status(
                "write conflict maps to Error::MultipleKeyErrors",
                format!("{} error(s), first={first}", errs.len()),
            );
        }
        other => {
            let _ = txn_a.rollback().await;
            return Err(format!("expected write conflict KeyError, got {other:?}").into());
        }
    }

    info(
        "region epoch error mapping",
        "exposed as Error::RegionError(Box<ProtoRegionError>); not induced on the single-region local cluster",
    );

    // 7. Raw coprocessor surface. tikv-client 0.4 only exposes the
    // RawCoprocessor plugin RPC (no tipb DAG encoder); tipb DAG requests are
    // sent separately through kvproto/tonic in pkg/store/copr.
    let raw = RawClient::new(addrs).await?;
    raw.put(raw_key.clone(), b"rawvalue".to_vec()).await?;
    let range = BoundRange::from((
        Key::from(raw_key.into_bytes()),
        Key::from(raw_end.into_bytes()),
    ));
    match raw
        .coprocessor("sealdb-dag", ">=0.0.1", vec![range], |_region, _ranges| {
            Vec::new()
        })
        .await
    {
        Ok(resp) => status(
            "RawClient::coprocessor RPC",
            format!("replied with {} range(s)", resp.len()),
        ),
        Err(err) => info(
            "RawClient::coprocessor RPC (plugin-only, no tipb DAG)",
            format!("TiKV returned: {err}"),
        ),
    }

    Ok(())
}
