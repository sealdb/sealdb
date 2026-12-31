//! TiKV Coprocessor unary RPC (`/tikvpb.Tikv/Coprocessor`) and BatchCoprocessor
//! stream (`/tikvpb.Tikv/BatchCoprocessor`) for tipb DAG tasks.

use super::KeyRange;
use super::batch_coprocessor::BatchCopTask;
use super::dag::{REQ_TYPE_DAG, SelectResponse, decode_select_response};
use super::pd::{PdRegion, pd_get_region, pd_store_address};
use super::task::CopTask;
use prost::Message;
use sealdb_errno::{ERR_UNKNOWN_ERROR, Error, Result};
use std::collections::HashMap;
use tonic::transport::Channel;
use tonic::{Request, Status};

/// Subset of `kvrpcpb.Context` (region routing).
#[derive(Clone, PartialEq, Message)]
struct KvContext {
    #[prost(uint64, tag = "1")]
    region_id: u64,
    #[prost(message, optional, tag = "2")]
    region_epoch: Option<RegionEpoch>,
    #[prost(message, optional, tag = "3")]
    peer: Option<Peer>,
}

#[derive(Clone, PartialEq, Message)]
struct RegionEpoch {
    #[prost(uint64, tag = "1")]
    conf_ver: u64,
    #[prost(uint64, tag = "2")]
    version: u64,
}

#[derive(Clone, PartialEq, Message)]
struct Peer {
    #[prost(uint64, tag = "1")]
    id: u64,
    #[prost(uint64, tag = "2")]
    store_id: u64,
}

/// `coprocessor.KeyRange`
#[derive(Clone, PartialEq, Message)]
struct CopKeyRange {
    #[prost(bytes = "vec", tag = "1")]
    start: Vec<u8>,
    #[prost(bytes = "vec", tag = "2")]
    end: Vec<u8>,
}

/// `coprocessor.Request`
#[derive(Clone, PartialEq, Message)]
struct CopRequest {
    #[prost(message, optional, tag = "1")]
    context: Option<KvContext>,
    #[prost(int64, tag = "2")]
    tp: i64,
    #[prost(bytes = "vec", tag = "3")]
    data: Vec<u8>,
    #[prost(message, repeated, tag = "4")]
    ranges: Vec<CopKeyRange>,
    #[prost(uint64, tag = "7")]
    start_ts: u64,
}

/// Minimal `errorpb.Error` (message is tag 1).
#[derive(Clone, PartialEq, Message)]
struct RegionError {
    #[prost(string, tag = "1")]
    message: String,
}

/// `coprocessor.Response` (data + errors only).
#[derive(Clone, PartialEq, Message)]
struct CopResponse {
    #[prost(bytes = "vec", tag = "1")]
    data: Vec<u8>,
    #[prost(message, optional, tag = "2")]
    region_error: Option<RegionError>,
    #[prost(string, tag = "4")]
    other_error: String,
}

/// `coprocessor.RegionInfo`
#[derive(Clone, PartialEq, Message)]
struct RegionInfo {
    #[prost(uint64, tag = "1")]
    region_id: u64,
    #[prost(message, optional, tag = "2")]
    region_epoch: Option<RegionEpoch>,
    #[prost(message, repeated, tag = "3")]
    ranges: Vec<CopKeyRange>,
}

/// `coprocessor.BatchRequest` (subset used by BatchCop / TiFlash).
#[derive(Clone, PartialEq, Message)]
struct BatchRequest {
    #[prost(message, optional, tag = "1")]
    context: Option<KvContext>,
    #[prost(int64, tag = "2")]
    tp: i64,
    #[prost(bytes = "vec", tag = "3")]
    data: Vec<u8>,
    #[prost(message, repeated, tag = "4")]
    regions: Vec<RegionInfo>,
    #[prost(uint64, tag = "5")]
    start_ts: u64,
}

/// `coprocessor.BatchResponse` (data + errors only).
#[derive(Clone, PartialEq, Message)]
struct BatchResponse {
    #[prost(bytes = "vec", tag = "1")]
    data: Vec<u8>,
    #[prost(string, tag = "2")]
    other_error: String,
}

/// Blocking wrapper around [`execute_cop_task`] for sync callers (executor).
pub fn execute_cop_task_blocking(
    pd_endpoints: &[String],
    task: &CopTask,
) -> Result<SelectResponse> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| Error::new(ERR_UNKNOWN_ERROR, format!("tokio runtime: {e}")))?;
    rt.block_on(execute_cop_task(pd_endpoints, task))
}

/// Send one CopTask's tipb DAG to the Region leader via TiKV Coprocessor RPC.
///
/// Multi-range tasks are issued one unary call per range (MVB). Responses are
/// concatenated by decoding each SelectResponse and merging chunks.
pub async fn execute_cop_task(pd_endpoints: &[String], task: &CopTask) -> Result<SelectResponse> {
    if task.ranges.is_empty() {
        return Ok(SelectResponse::default());
    }
    let mut merged = SelectResponse::default();
    for range in &task.ranges {
        let part = execute_cop_range(pd_endpoints, task, range).await?;
        if let Some(err) = part.error {
            return Err(Error::new(
                if err.code != 0 {
                    err.code
                } else {
                    ERR_UNKNOWN_ERROR
                },
                format!("coprocessor: {}", err.msg),
            ));
        }
        if !part.chunks.is_empty() {
            if merged.chunks.is_empty() {
                merged.encode_type = part.encode_type;
            } else if merged.encode_type != part.encode_type {
                return Err(Error::new(
                    ERR_UNKNOWN_ERROR,
                    "coprocessor ranges returned mixed encode_type values",
                ));
            }
            merged.chunks.extend(part.chunks);
        }
    }
    Ok(merged)
}

/// Execute a store-batched Cop task against its pre-assigned address (BatchCop MVB).
pub async fn execute_batch_cop_task(task: &BatchCopTask) -> Result<SelectResponse> {
    if task.ranges.is_empty() {
        return Ok(SelectResponse::default());
    }
    let mut merged = SelectResponse::default();
    for range in &task.ranges {
        let part = execute_cop_on_store(task, range).await?;
        if let Some(err) = part.error {
            return Err(Error::new(
                if err.code != 0 {
                    err.code
                } else {
                    ERR_UNKNOWN_ERROR
                },
                format!("coprocessor: {}", err.msg),
            ));
        }
        merged.chunks.extend(part.chunks);
    }
    Ok(merged)
}

/// Build one `BatchRequest` for tasks that share a store (and DAG payload).
pub fn build_store_batch_request(tasks: &[BatchCopTask]) -> Result<Vec<u8>> {
    if tasks.is_empty() {
        return Err(Error::new(
            ERR_UNKNOWN_ERROR,
            "build_store_batch_request: empty tasks",
        ));
    }
    let first = &tasks[0];
    let mut regions = Vec::with_capacity(tasks.len());
    for t in tasks {
        if t.store_id != first.store_id {
            return Err(Error::new(
                ERR_UNKNOWN_ERROR,
                "build_store_batch_request: mixed store_id",
            ));
        }
        regions.push(RegionInfo {
            region_id: t.region_id,
            region_epoch: Some(RegionEpoch {
                conf_ver: t.region_epoch_conf_ver,
                version: t.region_epoch_version,
            }),
            ranges: t
                .ranges
                .iter()
                .map(|r| CopKeyRange {
                    start: r.start.clone(),
                    end: r.end.clone(),
                })
                .collect(),
        });
    }
    let peer = if first.peer_id != 0 || first.store_id != 0 {
        Some(Peer {
            id: first.peer_id,
            store_id: first.store_id,
        })
    } else {
        None
    };
    let req = BatchRequest {
        context: Some(KvContext {
            region_id: first.region_id,
            region_epoch: Some(RegionEpoch {
                conf_ver: first.region_epoch_conf_ver,
                version: first.region_epoch_version,
            }),
            peer,
        }),
        tp: if first.tp != 0 {
            first.tp
        } else {
            REQ_TYPE_DAG
        },
        data: first.data.clone(),
        regions,
        start_ts: first.start_ts,
    };
    let mut buf = Vec::new();
    req.encode(&mut buf)
        .map_err(|e| Error::new(ERR_UNKNOWN_ERROR, format!("batch request encode: {e}")))?;
    Ok(buf)
}

/// Open `/tikvpb.Tikv/BatchCoprocessor` against `store_addr` and merge responses.
pub async fn execute_batch_coprocessor_stream(
    store_addr: &str,
    tasks: &[BatchCopTask],
) -> Result<SelectResponse> {
    if tasks.is_empty() {
        return Ok(SelectResponse::default());
    }
    let endpoint = normalize_tikv_http(store_addr);
    let channel = Channel::from_shared(endpoint.clone())
        .map_err(|e| Error::new(ERR_UNKNOWN_ERROR, format!("tikv endpoint {endpoint}: {e}")))?
        .connect()
        .await
        .map_err(|e| Error::new(ERR_UNKNOWN_ERROR, format!("tikv connect {endpoint}: {e}")))?;

    let first = &tasks[0];
    let regions: Vec<RegionInfo> = tasks
        .iter()
        .map(|t| RegionInfo {
            region_id: t.region_id,
            region_epoch: Some(RegionEpoch {
                conf_ver: t.region_epoch_conf_ver,
                version: t.region_epoch_version,
            }),
            ranges: t
                .ranges
                .iter()
                .map(|r| CopKeyRange {
                    start: r.start.clone(),
                    end: r.end.clone(),
                })
                .collect(),
        })
        .collect();
    let peer = if first.peer_id != 0 || first.store_id != 0 {
        Some(Peer {
            id: first.peer_id,
            store_id: first.store_id,
        })
    } else {
        None
    };
    let req = BatchRequest {
        context: Some(KvContext {
            region_id: first.region_id,
            region_epoch: Some(RegionEpoch {
                conf_ver: first.region_epoch_conf_ver,
                version: first.region_epoch_version,
            }),
            peer,
        }),
        tp: if first.tp != 0 {
            first.tp
        } else {
            REQ_TYPE_DAG
        },
        data: first.data.clone(),
        regions,
        start_ts: first.start_ts,
    };

    let mut client = TikvCopClient::new(channel);
    let mut stream = client
        .batch_coprocessor(Request::new(req))
        .await
        .map_err(map_status)?
        .into_inner();

    let mut merged = SelectResponse::default();
    while let Some(resp) = stream.message().await.map_err(map_status)? {
        if !resp.other_error.is_empty() {
            return Err(Error::new(
                ERR_UNKNOWN_ERROR,
                format!("batch coprocessor: {}", resp.other_error),
            ));
        }
        if resp.data.is_empty() {
            continue;
        }
        let part = decode_select_response(&resp.data)?;
        if let Some(err) = part.error {
            return Err(Error::new(
                if err.code != 0 {
                    err.code
                } else {
                    ERR_UNKNOWN_ERROR
                },
                format!("batch coprocessor: {}", err.msg),
            ));
        }
        merged.chunks.extend(part.chunks);
    }
    Ok(merged)
}

/// Group tasks by `store_id` and run BatchCoprocessor stream per store.
pub async fn execute_batch_cop_tasks_stream(tasks: &[BatchCopTask]) -> Result<SelectResponse> {
    if tasks.is_empty() {
        return Ok(SelectResponse::default());
    }
    let mut by_store: HashMap<u64, Vec<BatchCopTask>> = HashMap::new();
    for t in tasks {
        by_store.entry(t.store_id).or_default().push(t.clone());
    }
    let mut merged = SelectResponse::default();
    let mut store_ids: Vec<u64> = by_store.keys().copied().collect();
    store_ids.sort_unstable();
    for store_id in store_ids {
        let group = by_store.remove(&store_id).unwrap_or_default();
        let addr = group
            .first()
            .map(|t| t.store_addr.clone())
            .unwrap_or_default();
        let part = execute_batch_coprocessor_stream(&addr, &group).await?;
        merged.chunks.extend(part.chunks);
    }
    Ok(merged)
}

const MAX_COP_RANGE_ATTEMPTS: usize = 3;

async fn execute_cop_range(
    pd_endpoints: &[String],
    task: &CopTask,
    range: &KeyRange,
) -> Result<SelectResponse> {
    let mut last_error = None;
    for attempt in 1..=MAX_COP_RANGE_ATTEMPTS {
        match execute_cop_range_attempt(pd_endpoints, task, range).await {
            Ok(resp) => return Ok(resp),
            Err(err) if attempt < MAX_COP_RANGE_ATTEMPTS => {
                // Cop reads are idempotent snapshots: re-resolve the Region
                // leader and retry on region/transport failures.
                last_error = Some(err);
            }
            Err(err) => return Err(err),
        }
    }
    Err(last_error.unwrap_or_else(|| {
        Error::new(
            ERR_UNKNOWN_ERROR,
            format!("coprocessor range failed after {MAX_COP_RANGE_ATTEMPTS} attempts"),
        )
    }))
}

async fn execute_cop_range_attempt(
    pd_endpoints: &[String],
    task: &CopTask,
    range: &KeyRange,
) -> Result<SelectResponse> {
    let pd = pd_endpoints.to_vec();
    let start = range.start.clone();
    let (region, address) = tokio::task::spawn_blocking(move || {
        let region = pd_get_region(&pd, &start)?;
        let store_id = region
            .leader
            .as_ref()
            .map(|p| p.store_id)
            .filter(|id| *id != 0)
            .ok_or_else(|| Error::new(ERR_UNKNOWN_ERROR, "pd region missing leader store_id"))?;
        let address = pd_store_address(&pd, store_id)?;
        Ok::<_, Error>((region, address))
    })
    .await
    .map_err(|e| Error::new(ERR_UNKNOWN_ERROR, format!("pd locate join: {e}")))??;
    let endpoint = normalize_tikv_http(&address);
    let channel = Channel::from_shared(endpoint.clone())
        .map_err(|e| Error::new(ERR_UNKNOWN_ERROR, format!("tikv endpoint {endpoint}: {e}")))?
        .connect()
        .await
        .map_err(|e| Error::new(ERR_UNKNOWN_ERROR, format!("tikv connect {endpoint}: {e}")))?;

    let req = build_cop_request(&region, task, range);
    let mut client = TikvCopClient::new(channel);
    let resp = client
        .coprocessor(Request::new(req))
        .await
        .map_err(map_status)?
        .into_inner();
    if let Some(region_err) = &resp.region_error {
        return Err(Error::new(
            ERR_UNKNOWN_ERROR,
            format!("coprocessor region error: {}", region_err.message),
        ));
    }
    if !resp.other_error.is_empty() {
        return Err(Error::new(
            ERR_UNKNOWN_ERROR,
            format!("coprocessor: {}", resp.other_error),
        ));
    }
    if resp.data.is_empty() {
        return Ok(SelectResponse::default());
    }
    decode_select_response(&resp.data)
}

fn build_cop_request(region: &PdRegion, task: &CopTask, range: &KeyRange) -> CopRequest {
    let epoch = region.epoch.as_ref().map(|e| RegionEpoch {
        conf_ver: e.conf_ver,
        version: e.version,
    });
    let peer = region.leader.as_ref().map(|p| Peer {
        id: p.id,
        store_id: p.store_id,
    });
    CopRequest {
        context: Some(KvContext {
            region_id: region.id,
            region_epoch: epoch,
            peer,
        }),
        tp: if task.tp != 0 { task.tp } else { REQ_TYPE_DAG },
        data: task.data.clone(),
        ranges: vec![CopKeyRange {
            start: range.start.clone(),
            end: range.end.clone(),
        }],
        start_ts: task.start_ts,
    }
}

async fn execute_cop_on_store(task: &BatchCopTask, range: &KeyRange) -> Result<SelectResponse> {
    let endpoint = normalize_tikv_http(&task.store_addr);
    let channel = Channel::from_shared(endpoint.clone())
        .map_err(|e| Error::new(ERR_UNKNOWN_ERROR, format!("tikv endpoint {endpoint}: {e}")))?
        .connect()
        .await
        .map_err(|e| Error::new(ERR_UNKNOWN_ERROR, format!("tikv connect {endpoint}: {e}")))?;

    let peer = if task.peer_id != 0 || task.store_id != 0 {
        Some(Peer {
            id: task.peer_id,
            store_id: task.store_id,
        })
    } else {
        None
    };
    let req = CopRequest {
        context: Some(KvContext {
            region_id: task.region_id,
            region_epoch: Some(RegionEpoch {
                conf_ver: task.region_epoch_conf_ver,
                version: task.region_epoch_version,
            }),
            peer,
        }),
        tp: if task.tp != 0 { task.tp } else { REQ_TYPE_DAG },
        data: task.data.clone(),
        ranges: vec![CopKeyRange {
            start: range.start.clone(),
            end: range.end.clone(),
        }],
        start_ts: task.start_ts,
    };
    let mut client = TikvCopClient::new(channel);
    let resp = client
        .coprocessor(Request::new(req))
        .await
        .map_err(map_status)?
        .into_inner();
    if let Some(region_err) = &resp.region_error {
        return Err(Error::new(
            ERR_UNKNOWN_ERROR,
            format!("coprocessor region error: {}", region_err.message),
        ));
    }
    if !resp.other_error.is_empty() {
        return Err(Error::new(
            ERR_UNKNOWN_ERROR,
            format!("coprocessor: {}", resp.other_error),
        ));
    }
    if resp.data.is_empty() {
        return Ok(SelectResponse::default());
    }
    decode_select_response(&resp.data)
}

fn normalize_tikv_http(address: &str) -> String {
    let a = address.trim();
    if a.starts_with("http://") || a.starts_with("https://") {
        a.to_string()
    } else {
        format!("http://{a}")
    }
}

fn map_status(status: Status) -> Error {
    Error::new(ERR_UNKNOWN_ERROR, format!("tikv coprocessor rpc: {status}"))
}

#[derive(Debug, Clone)]
struct TikvCopClient {
    inner: tonic::client::Grpc<Channel>,
}

impl TikvCopClient {
    fn new(channel: Channel) -> Self {
        Self {
            inner: tonic::client::Grpc::new(channel),
        }
    }

    #[allow(clippy::result_large_err)]
    async fn coprocessor(
        &mut self,
        request: Request<CopRequest>,
    ) -> std::result::Result<tonic::Response<CopResponse>, Status> {
        self.inner
            .ready()
            .await
            .map_err(|e| Status::unknown(format!("Service was not ready: {e}")))?;
        let codec = tonic::codec::ProstCodec::default();
        let path = http::uri::PathAndQuery::from_static("/tikvpb.Tikv/Coprocessor");
        self.inner.unary(request, path, codec).await
    }

    #[allow(clippy::result_large_err)]
    async fn batch_coprocessor(
        &mut self,
        request: Request<BatchRequest>,
    ) -> std::result::Result<tonic::Response<tonic::Streaming<BatchResponse>>, Status> {
        self.inner
            .ready()
            .await
            .map_err(|e| Status::unknown(format!("Service was not ready: {e}")))?;
        let codec = tonic::codec::ProstCodec::default();
        let path = http::uri::PathAndQuery::from_static("/tikvpb.Tikv/BatchCoprocessor");
        self.inner.server_streaming(request, path, codec).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::copr::KeyRange;
    use crate::copr::dag::{
        ColumnInfo, Expr as TipbExpr, FieldType as TipbFieldType, Selection, decode_select_rows,
        decode_select_rows_typed, encode_table_scan_dag,
    };
    use crate::copr::task::CopTask;
    use crate::driver::TikvStorage;
    use sealdb_kv::Storage;
    use sealdb_tablecodec::{
        encode_int_handle, encode_row, encode_row_key_with_handle, gen_table_record_prefix,
        next_prefix,
    };
    use sealdb_types::Datum;
    use sealdb_types::field_type::{
        FieldType as ColumnFt, TYPE_BIT, TYPE_DURATION, TYPE_ENUM, TYPE_SET, TYPE_STRING,
    };

    #[test]
    fn test_execute_cop_task_if_available() {
        let pd = vec!["127.0.0.1:2379".to_string()];
        let storage = match TikvStorage::connect(&pd) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("skip live cop rpc: {err}");
                return;
            }
        };
        let table_id = 9_000_000
            + (std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
                % 1_000_000) as i64;
        let keys = [
            encode_row_key_with_handle(table_id, 1).as_bytes().to_vec(),
            encode_row_key_with_handle(table_id, 2).as_bytes().to_vec(),
        ];
        let decimal = |s: &str| {
            Datum::Decimal(sealdb_types::MyDecimal::parse(s).expect("valid decimal literal"))
        };
        let values = [
            encode_row(
                &[1, 2, 3],
                &[
                    Datum::I64(42),
                    decimal("12.34"),
                    Datum::Bytes(b"abc".to_vec()),
                ],
            ),
            encode_row(
                &[1, 2, 3],
                &[
                    Datum::I64(43),
                    decimal("-0.50"),
                    Datum::Bytes(b"abd".to_vec()),
                ],
            ),
        ];
        let mut txn = storage.begin().expect("begin write txn");
        for (k, v) in keys.iter().zip(values.iter()) {
            txn.set(k, v).expect("set row");
        }
        txn.commit().expect("commit rows");
        let start_ts = storage.current_timestamp().expect("fresh TSO");
        let prefix = gen_table_record_prefix(table_id);
        let mut start = prefix.as_bytes().to_vec();
        start.extend_from_slice(&encode_int_handle(i64::MIN));
        let end = next_prefix(prefix.as_bytes());
        let cols = [
            ColumnInfo {
                column_id: 1,
                tp: 8,
                ..Default::default()
            },
            ColumnInfo {
                column_id: 2,
                tp: i32::from(sealdb_types::TYPE_NEW_DECIMAL),
                columnlen: 10,
                decimal: 2,
                ..Default::default()
            },
            ColumnInfo {
                column_id: 3,
                tp: i32::from(sealdb_types::TYPE_VARCHAR),
                collation: 63,
                columnlen: 3,
                ..Default::default()
            },
        ];
        let scan = |selection: Option<Selection>, limit: Option<u64>| {
            let data =
                encode_table_scan_dag(start_ts, table_id, &cols, &[0, 1, 2], selection, limit);
            let task = CopTask::dag(
                vec![KeyRange::new(start.clone(), end.clone())],
                data,
                start_ts,
            );
            execute_cop_task_blocking(&pd, &task).and_then(|resp| {
                decode_select_rows(
                    &resp,
                    &[
                        8,
                        sealdb_types::TYPE_NEW_DECIMAL,
                        sealdb_types::TYPE_VARCHAR,
                    ],
                )
            })
        };
        let all = scan(None, None);
        let limited = scan(None, Some(1));
        let int_type = || TipbFieldType {
            tp: 8,
            flag: 0,
            flen: 20,
            decimal: 0,
            collate: 63,
            charset: String::new(),
            elems: Vec::new(),
        };
        let mut col_val = Vec::new();
        sealdb_util::codec::encode_int(&mut col_val, 0);
        let mut const_val = Vec::new();
        sealdb_util::codec::encode_int(&mut const_val, 42);
        let predicate = TipbExpr {
            tp: 10000,
            val: Vec::new(),
            children: vec![
                TipbExpr {
                    tp: 201,
                    val: col_val,
                    children: Vec::new(),
                    sig: 0,
                    field_type: Some(int_type()),
                },
                TipbExpr {
                    tp: 1,
                    val: const_val,
                    children: Vec::new(),
                    sig: 0,
                    field_type: Some(int_type()),
                },
            ],
            sig: 120,
            field_type: Some(TipbFieldType {
                flen: 1,
                ..int_type()
            }),
        };
        let filtered = scan(
            Some(Selection {
                conditions: vec![predicate],
            }),
            None,
        );
        let str_type = || TipbFieldType {
            tp: i32::from(sealdb_types::TYPE_VARCHAR),
            flag: 0,
            flen: 3,
            decimal: 0,
            collate: 63,
            charset: "binary".into(),
            elems: Vec::new(),
        };
        let mut str_col_val = Vec::new();
        sealdb_util::codec::encode_int(&mut str_col_val, 2);
        let str_predicate = TipbExpr {
            tp: 10000,
            val: Vec::new(),
            children: vec![
                TipbExpr {
                    tp: 201,
                    val: str_col_val,
                    children: Vec::new(),
                    sig: 0,
                    field_type: Some(str_type()),
                },
                TipbExpr {
                    tp: 5,
                    val: b"abd".to_vec(),
                    children: Vec::new(),
                    sig: 0,
                    field_type: Some(str_type()),
                },
            ],
            sig: 133,
            field_type: Some(TipbFieldType {
                flen: 1,
                ..int_type()
            }),
        };
        let str_filtered = scan(
            Some(Selection {
                conditions: vec![str_predicate],
            }),
            None,
        );
        let mut cleanup = storage.begin().expect("begin cleanup txn");
        for k in &keys {
            cleanup.delete(k).expect("delete row");
        }
        cleanup.commit().expect("commit cleanup");
        assert_eq!(
            all.expect("live full TableScan"),
            vec![
                vec![
                    Datum::I64(42),
                    decimal("12.34"),
                    Datum::Bytes(b"abc".to_vec()),
                ],
                vec![
                    Datum::I64(43),
                    decimal("-0.50"),
                    Datum::Bytes(b"abd".to_vec()),
                ],
            ]
        );
        assert_eq!(
            limited.expect("live limited TableScan"),
            vec![vec![
                Datum::I64(42),
                decimal("12.34"),
                Datum::Bytes(b"abc".to_vec()),
            ]]
        );
        assert_eq!(
            filtered.expect("live selection TableScan"),
            vec![vec![
                Datum::I64(43),
                decimal("-0.50"),
                Datum::Bytes(b"abd".to_vec()),
            ]]
        );
        assert_eq!(
            str_filtered.expect("live binary string selection TableScan"),
            vec![vec![
                Datum::I64(43),
                decimal("-0.50"),
                Datum::Bytes(b"abd".to_vec()),
            ]]
        );
    }

    #[test]
    fn test_live_table_scan_rich_types_if_available() {
        let pd = vec!["127.0.0.1:2379".to_string()];
        let storage = match TikvStorage::connect(&pd) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("skip live rich-type scan: {err}");
                return;
            }
        };
        let table_id = 9_100_000
            + (std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
                % 1_000_000) as i64;
        let key = encode_row_key_with_handle(table_id, 1);
        let mut time = sealdb_types::Time::from_duration_nanos(3_723_456_000_000, 3);
        time.tp = sealdb_types::TimeType::Time;
        let row = encode_row(
            &[1, 2, 3, 4, 5],
            &[
                Datum::Enum(sealdb_types::EnumValue {
                    label: b"b".to_vec(),
                    number: 2,
                }),
                Datum::Enum(sealdb_types::EnumValue {
                    label: b"y,z".to_vec(),
                    number: 6,
                }),
                Datum::Bytes(b"ab   ".to_vec()),
                Datum::Bit(vec![0x02, 0x01]),
                Datum::Time(time),
            ],
        );
        let mut txn = storage.begin().expect("begin write txn");
        txn.set(key.as_bytes(), &row).expect("set row");
        txn.commit().expect("commit row");
        let start_ts = storage.current_timestamp().expect("fresh TSO");
        let prefix = gen_table_record_prefix(table_id);
        let mut start = prefix.as_bytes().to_vec();
        start.extend_from_slice(&encode_int_handle(i64::MIN));
        let end = next_prefix(prefix.as_bytes());
        let cols = [
            ColumnInfo {
                column_id: 1,
                tp: i32::from(TYPE_ENUM),
                columnlen: 1,
                flag: 0,
                elems: vec!["a".into(), "b".into()],
                ..Default::default()
            },
            ColumnInfo {
                column_id: 2,
                tp: i32::from(TYPE_SET),
                columnlen: 5,
                flag: 0,
                elems: vec!["x".into(), "y".into(), "z".into()],
                ..Default::default()
            },
            ColumnInfo {
                column_id: 3,
                tp: i32::from(TYPE_STRING),
                collation: 46,
                columnlen: 8,
                flag: 0,
                ..Default::default()
            },
            ColumnInfo {
                column_id: 4,
                tp: i32::from(TYPE_BIT),
                columnlen: 10,
                flag: 0,
                ..Default::default()
            },
            ColumnInfo {
                column_id: 5,
                tp: i32::from(TYPE_DURATION),
                columnlen: 10,
                decimal: 3,
                flag: 0,
                ..Default::default()
            },
        ];
        let ft = |tp: u8, elems: Option<Vec<String>>| ColumnFt {
            tp,
            elems,
            charset: "utf8mb4".into(),
            collate: "utf8mb4_bin".into(),
            ..Default::default()
        };
        let field_types = [
            ft(TYPE_ENUM, Some(vec!["a".into(), "b".into()])),
            ft(TYPE_SET, Some(vec!["x".into(), "y".into(), "z".into()])),
            ColumnFt {
                flen: 8,
                ..ft(TYPE_STRING, None)
            },
            ColumnFt {
                flen: 10,
                ..ft(TYPE_BIT, None)
            },
            ColumnFt {
                flen: 10,
                decimal: 3,
                ..ft(TYPE_DURATION, None)
            },
        ];
        let data = encode_table_scan_dag(start_ts, table_id, &cols, &[0, 1, 2, 3, 4], None, None);
        let task = CopTask::dag(vec![KeyRange::new(start, end)], data, start_ts);
        let resp = execute_cop_task_blocking(&pd, &task);
        let mut cleanup = storage.begin().expect("begin cleanup txn");
        cleanup.delete(key.as_bytes()).expect("delete row");
        cleanup.commit().expect("commit cleanup");
        let decoded = resp
            .and_then(|r| decode_select_rows_typed(&r, &field_types))
            .expect("live rich-type scan");
        eprintln!("decoded rich types: {decoded:?}");
        assert_eq!(decoded.len(), 1);
        assert_eq!(
            decoded[0][0],
            Datum::Enum(sealdb_types::EnumValue {
                label: b"b".to_vec(),
                number: 2,
            })
        );
        assert_eq!(
            decoded[0][1],
            Datum::Enum(sealdb_types::EnumValue {
                label: b"y,z".to_vec(),
                number: 6,
            })
        );
        assert_eq!(decoded[0][2], Datum::Bytes(b"ab".to_vec()));
        assert_eq!(decoded[0][3], Datum::Bit(vec![0x02, 0x01]));
        assert_eq!(decoded[0][4], Datum::Time(time));
    }
    #[test]
    fn test_live_table_scan_datetime_selection_if_available() {
        let pd = vec!["127.0.0.1:2379".to_string()];
        let storage = match TikvStorage::connect(&pd) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("skip live datetime scan: {err}");
                return;
            }
        };
        let table_id = 9_200_000
            + (std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
                % 1_000_000) as i64;
        let keys = [
            encode_row_key_with_handle(table_id, 1).as_bytes().to_vec(),
            encode_row_key_with_handle(table_id, 2).as_bytes().to_vec(),
        ];
        let t1 = sealdb_types::Time::new(2020, 1, 1, 10, 0, 0);
        let t2 = sealdb_types::Time::new(2020, 2, 1, 10, 0, 0);
        let values = [
            encode_row(&[1, 2], &[Datum::I64(1), Datum::Time(t1)]),
            encode_row(&[1, 2], &[Datum::I64(2), Datum::Time(t2)]),
        ];
        let mut txn = storage.begin().expect("begin write txn");
        for (k, v) in keys.iter().zip(values.iter()) {
            txn.set(k, v).expect("set row");
        }
        txn.commit().expect("commit rows");
        let start_ts = storage.current_timestamp().expect("fresh TSO");
        let prefix = gen_table_record_prefix(table_id);
        let mut start = prefix.as_bytes().to_vec();
        start.extend_from_slice(&encode_int_handle(i64::MIN));
        let end = next_prefix(prefix.as_bytes());
        let cols = [
            ColumnInfo {
                column_id: 1,
                tp: 8,
                ..Default::default()
            },
            ColumnInfo {
                column_id: 2,
                tp: i32::from(sealdb_types::TYPE_DATETIME),
                columnlen: 19,
                ..Default::default()
            },
        ];
        let int_type = || TipbFieldType {
            tp: 8,
            flag: 0,
            flen: 20,
            decimal: 0,
            collate: 63,
            charset: String::new(),
            elems: Vec::new(),
        };
        let dt_type = || TipbFieldType {
            tp: i32::from(sealdb_types::TYPE_DATETIME),
            flag: 0,
            flen: 19,
            decimal: 0,
            collate: 63,
            charset: String::new(),
            elems: Vec::new(),
        };
        let mut col_val = Vec::new();
        sealdb_util::codec::encode_int(&mut col_val, 1);
        let mut const_val = Vec::new();
        let bound = sealdb_types::Time::new(2020, 1, 15, 12, 30, 0);
        sealdb_util::codec::encode_uint(&mut const_val, bound.to_packed_u64());
        let predicate = TipbExpr {
            tp: 10000,
            val: Vec::new(),
            children: vec![
                TipbExpr {
                    tp: 201,
                    val: col_val,
                    children: Vec::new(),
                    sig: 0,
                    field_type: Some(dt_type()),
                },
                TipbExpr {
                    tp: 107,
                    val: const_val,
                    children: Vec::new(),
                    sig: 0,
                    field_type: Some(dt_type()),
                },
            ],
            sig: 114,
            field_type: Some(TipbFieldType {
                flen: 1,
                ..int_type()
            }),
        };
        let data = encode_table_scan_dag(
            start_ts,
            table_id,
            &cols,
            &[0, 1],
            Some(Selection {
                conditions: vec![predicate],
            }),
            None,
        );
        let task = CopTask::dag(vec![KeyRange::new(start, end)], data, start_ts);
        let resp = execute_cop_task_blocking(&pd, &task);
        let mut cleanup = storage.begin().expect("begin cleanup txn");
        for k in &keys {
            cleanup.delete(k).expect("delete row");
        }
        cleanup.commit().expect("commit cleanup");
        let decoded = resp
            .and_then(|r| decode_select_rows(&r, &[8, sealdb_types::TYPE_DATETIME]))
            .expect("live datetime selection scan");
        assert_eq!(decoded, vec![vec![Datum::I64(1), Datum::Time(t1)]]);
    }
    #[test]
    fn test_live_table_scan_unsigned_selection_if_available() {
        let pd = vec!["127.0.0.1:2379".to_string()];
        let storage = match TikvStorage::connect(&pd) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("skip live unsigned scan: {err}");
                return;
            }
        };
        let table_id = 9_300_000
            + (std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
                % 1_000_000) as i64;
        let keys = [
            encode_row_key_with_handle(table_id, 1).as_bytes().to_vec(),
            encode_row_key_with_handle(table_id, 2).as_bytes().to_vec(),
        ];
        let values = [
            encode_row(&[1], &[Datum::U64(1)]),
            encode_row(&[1], &[Datum::U64(u64::MAX - 1)]),
        ];
        let mut txn = storage.begin().expect("begin write txn");
        for (k, v) in keys.iter().zip(values.iter()) {
            txn.set(k, v).expect("set row");
        }
        txn.commit().expect("commit rows");
        let start_ts = storage.current_timestamp().expect("fresh TSO");
        let prefix = gen_table_record_prefix(table_id);
        let mut start = prefix.as_bytes().to_vec();
        start.extend_from_slice(&encode_int_handle(i64::MIN));
        let end = next_prefix(prefix.as_bytes());
        let cols = [ColumnInfo {
            column_id: 1,
            tp: 8,
            flag: 32,
            ..Default::default()
        }];
        let uint_type = |unsigned: bool| TipbFieldType {
            tp: 8,
            flag: if unsigned { 32 } else { 0 },
            flen: 20,
            decimal: 0,
            collate: 63,
            charset: String::new(),
            elems: Vec::new(),
        };
        let mut col_val = Vec::new();
        sealdb_util::codec::encode_int(&mut col_val, 0);
        let mut const_val = Vec::new();
        sealdb_util::codec::encode_uint(&mut const_val, u64::MAX - 2);
        let predicate = TipbExpr {
            tp: 10000,
            val: Vec::new(),
            children: vec![
                TipbExpr {
                    tp: 201,
                    val: col_val,
                    children: Vec::new(),
                    sig: 0,
                    field_type: Some(uint_type(true)),
                },
                TipbExpr {
                    tp: 2,
                    val: const_val,
                    children: Vec::new(),
                    sig: 0,
                    field_type: Some(uint_type(true)),
                },
            ],
            sig: 120,
            field_type: Some(TipbFieldType {
                flen: 1,
                ..uint_type(false)
            }),
        };
        let data = encode_table_scan_dag(
            start_ts,
            table_id,
            &cols,
            &[0],
            Some(Selection {
                conditions: vec![predicate],
            }),
            None,
        );
        let task = CopTask::dag(vec![KeyRange::new(start, end)], data, start_ts);
        let resp = execute_cop_task_blocking(&pd, &task);
        let mut cleanup = storage.begin().expect("begin cleanup txn");
        for k in &keys {
            cleanup.delete(k).expect("delete row");
        }
        cleanup.commit().expect("commit cleanup");
        let ft = ColumnFt {
            tp: 8,
            flag: 32,
            flen: 20,
            ..Default::default()
        };
        let decoded = resp
            .and_then(|r| decode_select_rows_typed(&r, std::slice::from_ref(&ft)))
            .expect("live unsigned selection scan");
        assert_eq!(decoded, vec![vec![Datum::U64(u64::MAX - 1)]]);
    }
    #[test]
    fn test_live_table_scan_duration_selection_if_available() {
        let pd = vec!["127.0.0.1:2379".to_string()];
        let storage = match TikvStorage::connect(&pd) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("skip live duration scan: {err}");
                return;
            }
        };
        let table_id = 9_400_000
            + (std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
                % 1_000_000) as i64;
        let keys = [
            encode_row_key_with_handle(table_id, 1).as_bytes().to_vec(),
            encode_row_key_with_handle(table_id, 2).as_bytes().to_vec(),
        ];
        let mut t1 = sealdb_types::Time::new(0, 0, 0, 1, 0, 0);
        t1.tp = sealdb_types::TimeType::Time;
        let mut t2 = sealdb_types::Time::new(0, 0, 0, 3, 0, 0);
        t2.tp = sealdb_types::TimeType::Time;
        let values = [
            encode_row(&[1, 2], &[Datum::I64(1), Datum::Time(t1)]),
            encode_row(&[1, 2], &[Datum::I64(2), Datum::Time(t2)]),
        ];
        let mut txn = storage.begin().expect("begin write txn");
        for (k, v) in keys.iter().zip(values.iter()) {
            txn.set(k, v).expect("set row");
        }
        txn.commit().expect("commit rows");
        let start_ts = storage.current_timestamp().expect("fresh TSO");
        let prefix = gen_table_record_prefix(table_id);
        let mut start = prefix.as_bytes().to_vec();
        start.extend_from_slice(&encode_int_handle(i64::MIN));
        let end = next_prefix(prefix.as_bytes());
        let cols = [
            ColumnInfo {
                column_id: 1,
                tp: 8,
                ..Default::default()
            },
            ColumnInfo {
                column_id: 2,
                tp: i32::from(sealdb_types::TYPE_DURATION),
                columnlen: 10,
                ..Default::default()
            },
        ];
        let dur_type = || TipbFieldType {
            tp: i32::from(sealdb_types::TYPE_DURATION),
            flag: 0,
            flen: 10,
            decimal: 0,
            collate: 63,
            charset: String::new(),
            elems: Vec::new(),
        };
        let bool_type = || TipbFieldType {
            tp: 8,
            flag: 0,
            flen: 1,
            decimal: 0,
            collate: 63,
            charset: String::new(),
            elems: Vec::new(),
        };
        let mut col_val = Vec::new();
        sealdb_util::codec::encode_int(&mut col_val, 1);
        let mut const_val = Vec::new();
        let mut bound = sealdb_types::Time::new(0, 0, 0, 2, 0, 0);
        bound.tp = sealdb_types::TimeType::Time;
        sealdb_util::codec::encode_int(&mut const_val, bound.to_duration_nanos());
        let predicate = TipbExpr {
            tp: 10000,
            val: Vec::new(),
            children: vec![
                TipbExpr {
                    tp: 201,
                    val: col_val,
                    children: Vec::new(),
                    sig: 0,
                    field_type: Some(dur_type()),
                },
                TipbExpr {
                    tp: 103,
                    val: const_val,
                    children: Vec::new(),
                    sig: 0,
                    field_type: Some(dur_type()),
                },
            ],
            sig: 115,
            field_type: Some(bool_type()),
        };
        let data = encode_table_scan_dag(
            start_ts,
            table_id,
            &cols,
            &[0, 1],
            Some(Selection {
                conditions: vec![predicate],
            }),
            None,
        );
        let task = CopTask::dag(vec![KeyRange::new(start, end)], data, start_ts);
        let resp = execute_cop_task_blocking(&pd, &task);
        let mut cleanup = storage.begin().expect("begin cleanup txn");
        for k in &keys {
            cleanup.delete(k).expect("delete row");
        }
        cleanup.commit().expect("commit cleanup");
        let ft = [
            ColumnFt {
                tp: 8,
                ..Default::default()
            },
            ColumnFt {
                tp: TYPE_DURATION,
                flen: 10,
                ..Default::default()
            },
        ];
        let decoded = resp
            .and_then(|r| decode_select_rows_typed(&r, &ft))
            .expect("live duration selection scan");
        assert_eq!(decoded, vec![vec![Datum::I64(1), Datum::Time(t1)]]);
    }
    #[test]
    fn test_live_table_scan_timestamp_selection_if_available() {
        let pd = vec!["127.0.0.1:2379".to_string()];
        let storage = match TikvStorage::connect(&pd) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("skip live timestamp scan: {err}");
                return;
            }
        };
        let table_id = 9_500_000
            + (std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
                % 1_000_000) as i64;
        let keys = [
            encode_row_key_with_handle(table_id, 1).as_bytes().to_vec(),
            encode_row_key_with_handle(table_id, 2).as_bytes().to_vec(),
        ];
        let mut t1 = sealdb_types::Time::new(2020, 1, 15, 4, 0, 0);
        t1.tp = sealdb_types::TimeType::Timestamp;
        let mut t2 = sealdb_types::Time::new(2020, 1, 15, 6, 0, 0);
        t2.tp = sealdb_types::TimeType::Timestamp;
        let values = [
            encode_row(&[1, 2], &[Datum::I64(1), Datum::Time(t1)]),
            encode_row(&[1, 2], &[Datum::I64(2), Datum::Time(t2)]),
        ];
        let mut txn = storage.begin().expect("begin write txn");
        for (k, v) in keys.iter().zip(values.iter()) {
            txn.set(k, v).expect("set row");
        }
        txn.commit().expect("commit rows");
        let start_ts = storage.current_timestamp().expect("fresh TSO");
        let prefix = gen_table_record_prefix(table_id);
        let mut start = prefix.as_bytes().to_vec();
        start.extend_from_slice(&encode_int_handle(i64::MIN));
        let end = next_prefix(prefix.as_bytes());
        let cols = [
            ColumnInfo {
                column_id: 1,
                tp: 8,
                ..Default::default()
            },
            ColumnInfo {
                column_id: 2,
                tp: i32::from(sealdb_types::TYPE_TIMESTAMP),
                columnlen: 19,
                ..Default::default()
            },
        ];
        let ts_type = || TipbFieldType {
            tp: i32::from(sealdb_types::TYPE_TIMESTAMP),
            flag: 0,
            flen: 19,
            decimal: 0,
            collate: 63,
            charset: String::new(),
            elems: Vec::new(),
        };
        let bool_type = || TipbFieldType {
            tp: 8,
            flag: 0,
            flen: 1,
            decimal: 0,
            collate: 63,
            charset: String::new(),
            elems: Vec::new(),
        };
        let mut col_val = Vec::new();
        sealdb_util::codec::encode_int(&mut col_val, 1);
        let mut const_val = Vec::new();
        let mut bound = sealdb_types::Time::new(2020, 1, 15, 5, 0, 0);
        bound.tp = sealdb_types::TimeType::Timestamp;
        sealdb_util::codec::encode_uint(&mut const_val, bound.to_packed_u64());
        let predicate = TipbExpr {
            tp: 10000,
            val: Vec::new(),
            children: vec![
                TipbExpr {
                    tp: 201,
                    val: col_val,
                    children: Vec::new(),
                    sig: 0,
                    field_type: Some(ts_type()),
                },
                TipbExpr {
                    tp: 107,
                    val: const_val,
                    children: Vec::new(),
                    sig: 0,
                    field_type: Some(ts_type()),
                },
            ],
            sig: 114,
            field_type: Some(bool_type()),
        };
        let data = encode_table_scan_dag(
            start_ts,
            table_id,
            &cols,
            &[0, 1],
            Some(Selection {
                conditions: vec![predicate],
            }),
            None,
        );
        let task = CopTask::dag(vec![KeyRange::new(start, end)], data, start_ts);
        let resp = execute_cop_task_blocking(&pd, &task);
        let mut cleanup = storage.begin().expect("begin cleanup txn");
        for k in &keys {
            cleanup.delete(k).expect("delete row");
        }
        cleanup.commit().expect("commit cleanup");
        let ft = [
            ColumnFt {
                tp: 8,
                ..Default::default()
            },
            ColumnFt {
                tp: sealdb_types::TYPE_TIMESTAMP,
                flen: 19,
                ..Default::default()
            },
        ];
        let decoded = resp
            .and_then(|r| decode_select_rows_typed(&r, &ft))
            .expect("live timestamp selection scan");
        assert_eq!(decoded, vec![vec![Datum::I64(1), Datum::Time(t1)]]);
    }

    #[test]
    fn test_live_table_scan_utf8mb4_bin_selection_if_available() {
        let pd = vec!["127.0.0.1:2379".to_string()];
        let storage = match TikvStorage::connect(&pd) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("skip live utf8mb4_bin scan: {err}");
                return;
            }
        };
        let table_id = 9_600_000
            + (std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
                % 1_000_000) as i64;
        let keys: Vec<Vec<u8>> = (1..=4)
            .map(|h| encode_row_key_with_handle(table_id, h).as_bytes().to_vec())
            .collect();
        let samples = [b"abc".as_slice(), b"abc ", b"ABC", b"abd"];
        let values: Vec<Vec<u8>> = samples
            .iter()
            .enumerate()
            .map(|(i, s)| {
                encode_row(
                    &[1, 2],
                    &[Datum::I64(i as i64 + 1), Datum::Bytes(s.to_vec())],
                )
            })
            .collect();
        let mut txn = storage.begin().expect("begin write txn");
        for (k, v) in keys.iter().zip(values.iter()) {
            txn.set(k, v).expect("set row");
        }
        txn.commit().expect("commit rows");
        let start_ts = storage.current_timestamp().expect("fresh TSO");
        let prefix = gen_table_record_prefix(table_id);
        let mut start = prefix.as_bytes().to_vec();
        start.extend_from_slice(&encode_int_handle(i64::MIN));
        let end = next_prefix(prefix.as_bytes());
        let cols = [
            ColumnInfo {
                column_id: 1,
                tp: 8,
                ..Default::default()
            },
            ColumnInfo {
                column_id: 2,
                tp: i32::from(sealdb_types::TYPE_VARCHAR),
                collation: 46,
                columnlen: 10,
                ..Default::default()
            },
        ];
        let varchar_type = || TipbFieldType {
            tp: i32::from(sealdb_types::TYPE_VARCHAR),
            flag: 0,
            flen: 10,
            decimal: 0,
            collate: 46,
            charset: "utf8mb4".into(),
            elems: Vec::new(),
        };
        let bool_type = || TipbFieldType {
            tp: 8,
            flag: 0,
            flen: 1,
            decimal: 0,
            collate: 63,
            charset: String::new(),
            elems: Vec::new(),
        };
        let mut col_val = Vec::new();
        sealdb_util::codec::encode_int(&mut col_val, 1);
        let string_cmp = |sig: i32, bound: &[u8]| TipbExpr {
            tp: 10000,
            val: Vec::new(),
            children: vec![
                TipbExpr {
                    tp: 201,
                    val: col_val.clone(),
                    children: Vec::new(),
                    sig: 0,
                    field_type: Some(varchar_type()),
                },
                TipbExpr {
                    tp: 5,
                    val: bound.to_vec(),
                    children: Vec::new(),
                    sig: 0,
                    field_type: Some(TipbFieldType {
                        flen: bound.len() as i32,
                        ..varchar_type()
                    }),
                },
            ],
            sig,
            field_type: Some(bool_type()),
        };
        // Relaxed superset for `s = 'abc'` under PAD SPACE: s >= 'abc' AND
        // s <= 'abc\x7f' keeps both `'abc'` and `'abc '` in the pushed result.
        let predicate = TipbExpr {
            tp: 10000,
            val: Vec::new(),
            children: vec![string_cmp(133, b"abc"), string_cmp(113, b"abc\x7f")],
            sig: 3101,
            field_type: Some(bool_type()),
        };
        let data = encode_table_scan_dag(
            start_ts,
            table_id,
            &cols,
            &[0, 1],
            Some(Selection {
                conditions: vec![predicate],
            }),
            None,
        );
        let task = CopTask::dag(vec![KeyRange::new(start, end)], data, start_ts);
        let resp = execute_cop_task_blocking(&pd, &task);
        let mut cleanup = storage.begin().expect("begin cleanup txn");
        for k in &keys {
            cleanup.delete(k).expect("delete row");
        }
        cleanup.commit().expect("commit cleanup");
        let ft = [
            ColumnFt {
                tp: 8,
                ..Default::default()
            },
            ColumnFt {
                tp: sealdb_types::TYPE_VARCHAR,
                flen: 10,
                charset: "utf8mb4".into(),
                collate: "utf8mb4_bin".into(),
                ..Default::default()
            },
        ];
        let decoded = resp
            .and_then(|r| decode_select_rows_typed(&r, &ft))
            .expect("live utf8mb4_bin selection scan");
        assert_eq!(
            decoded,
            vec![
                vec![Datum::I64(1), Datum::Bytes(b"abc".to_vec())],
                vec![Datum::I64(2), Datum::Bytes(b"abc ".to_vec())],
            ]
        );
    }
}
