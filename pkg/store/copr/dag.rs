//! Minimal tipb DAG request/response for Coprocessor pushdown (C6-C).
//!
//! Field tags match pingcap/tipb so bytes are wire-compatible with TiKV.

use prost::Message;
use sealdb_errno::{ERR_UNKNOWN_ERROR, Error, Result};
use sealdb_types::field_type::{FieldType as ColumnFieldType, TYPE_NEW_DATE};
use sealdb_types::{
    Datum, EnumValue, TYPE_BIT, TYPE_DATE, TYPE_DATETIME, TYPE_DURATION, TYPE_ENUM, TYPE_SET,
    TYPE_STRING, TYPE_TIMESTAMP, TYPE_YEAR, Time, TimeType,
};
use sealdb_util::codec::{decode_one, encode_value};

/// TiDB / TiKV Coprocessor request type for a tipb DAG.
pub const REQ_TYPE_DAG: i64 = 103;

/// tipb.EncodeType
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(i32)]
pub enum EncodeType {
    TypeDefault = 0,
    TypeChunk = 1,
    TypeCHBlock = 2,
}

/// tipb.ExecType (subset used by SealDB).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(i32)]
pub enum ExecType {
    TableScan = 0,
    IndexScan = 1,
    Selection = 2,
    Aggregation = 3,
    TopN = 4,
    Limit = 5,
    StreamAgg = 6,
    // Join = 7 in tipb; Projection is 11.
    Projection = 11,
}

/// tipb.ColumnInfo
#[derive(Clone, PartialEq, Message)]
pub struct ColumnInfo {
    #[prost(int64, tag = "1")]
    pub column_id: i64,
    #[prost(int32, tag = "2")]
    pub tp: i32,
    #[prost(int32, tag = "3")]
    pub collation: i32,
    #[prost(int32, tag = "4")]
    pub columnlen: i32,
    #[prost(int32, tag = "5")]
    pub decimal: i32,
    #[prost(int32, tag = "6")]
    pub flag: i32,
    #[prost(string, repeated, tag = "7")]
    pub elems: Vec<String>,
    #[prost(bool, tag = "21")]
    pub pk_handle: bool,
}

/// tipb.TableScan
#[derive(Clone, PartialEq, Message)]
pub struct TableScan {
    #[prost(int64, tag = "1")]
    pub table_id: i64,
    #[prost(message, repeated, tag = "2")]
    pub columns: Vec<ColumnInfo>,
    #[prost(bool, tag = "3")]
    pub desc: bool,
}

/// tipb.IndexScan
#[derive(Clone, PartialEq, Message)]
pub struct IndexScan {
    #[prost(int64, tag = "1")]
    pub table_id: i64,
    #[prost(int64, tag = "2")]
    pub index_id: i64,
    #[prost(message, repeated, tag = "3")]
    pub columns: Vec<ColumnInfo>,
    #[prost(bool, tag = "4")]
    pub desc: bool,
}

/// tipb.Selection (empty conditions = pass-through).
#[derive(Clone, PartialEq, Message)]
pub struct Selection {
    #[prost(message, repeated, tag = "1")]
    pub conditions: Vec<Expr>,
}

/// tipb.FieldType (subset used in pushdown expressions).
#[derive(Clone, PartialEq, Message)]
pub struct FieldType {
    #[prost(int32, tag = "1")]
    pub tp: i32,
    #[prost(uint32, tag = "2")]
    pub flag: u32,
    #[prost(int32, tag = "3")]
    pub flen: i32,
    #[prost(int32, tag = "4")]
    pub decimal: i32,
    #[prost(int32, tag = "5")]
    pub collate: i32,
    #[prost(string, tag = "6")]
    pub charset: String,
    #[prost(string, repeated, tag = "7")]
    pub elems: Vec<String>,
}

/// tipb.Expr.
#[derive(Clone, PartialEq, Message)]
pub struct Expr {
    #[prost(int32, tag = "1")]
    pub tp: i32,
    #[prost(bytes = "vec", tag = "2")]
    pub val: Vec<u8>,
    #[prost(message, repeated, tag = "3")]
    pub children: Vec<Expr>,
    #[prost(int32, tag = "4")]
    pub sig: i32,
    #[prost(message, optional, tag = "5")]
    pub field_type: Option<FieldType>,
}

/// tipb.Limit
#[derive(Clone, PartialEq, Message)]
pub struct Limit {
    #[prost(uint64, tag = "1")]
    pub limit: u64,
}

/// tipb.Executor
#[derive(Clone, PartialEq, Message)]
pub struct Executor {
    #[prost(int32, tag = "1")]
    pub tp: i32,
    #[prost(message, optional, tag = "2")]
    pub tbl_scan: Option<TableScan>,
    #[prost(message, optional, tag = "3")]
    pub idx_scan: Option<IndexScan>,
    #[prost(message, optional, tag = "4")]
    pub selection: Option<Selection>,
    #[prost(message, optional, tag = "7")]
    pub limit: Option<Limit>,
}

/// tipb.DAGRequest
#[derive(Clone, PartialEq, Message)]
pub struct DagRequest {
    #[prost(uint64, tag = "1")]
    pub start_ts_fallback: u64,
    #[prost(message, repeated, tag = "2")]
    pub executors: Vec<Executor>,
    #[prost(uint32, repeated, tag = "5")]
    pub output_offsets: Vec<u32>,
    #[prost(int32, tag = "8")]
    pub encode_type: i32,
}

/// tipb.Error (subset)
#[derive(Clone, PartialEq, Message)]
pub struct TipbError {
    #[prost(int32, tag = "1")]
    pub code: i32,
    #[prost(string, tag = "2")]
    pub msg: String,
}

/// tipb.RowMeta
#[derive(Clone, PartialEq, Message)]
pub struct RowMeta {
    #[prost(int64, tag = "1")]
    pub handle: i64,
    #[prost(int64, tag = "2")]
    pub length: i64,
}

/// tipb.Chunk
#[derive(Clone, PartialEq, Message)]
pub struct Chunk {
    #[prost(bytes = "vec", tag = "3")]
    pub rows_data: Vec<u8>,
    #[prost(message, repeated, tag = "4")]
    pub rows_meta: Vec<RowMeta>,
}

/// tipb.SelectResponse (subset)
#[derive(Clone, PartialEq, Message)]
pub struct SelectResponse {
    #[prost(message, optional, tag = "1")]
    pub error: Option<TipbError>,
    #[prost(message, repeated, tag = "3")]
    pub chunks: Vec<Chunk>,
    #[prost(int32, tag = "9")]
    pub encode_type: i32,
}

/// Build a TableScan (+ optional Selection/Limit) DAG payload for Coprocessor `data`.
pub fn encode_table_scan_dag(
    start_ts: u64,
    table_id: i64,
    columns: &[ColumnInfo],
    output_offsets: &[i64],
    selection: Option<Selection>,
    limit: Option<u64>,
) -> Vec<u8> {
    let mut executors = vec![Executor {
        tp: ExecType::TableScan as i32,
        tbl_scan: Some(TableScan {
            table_id,
            columns: columns.to_vec(),
            desc: false,
        }),
        ..Executor::default()
    }];
    if let Some(sel) = selection {
        executors.push(Executor {
            tp: ExecType::Selection as i32,
            selection: Some(sel),
            ..Executor::default()
        });
    }
    if let Some(n) = limit {
        executors.push(Executor {
            tp: ExecType::Limit as i32,
            limit: Some(Limit { limit: n }),
            ..Executor::default()
        });
    }
    let dag = DagRequest {
        start_ts_fallback: start_ts,
        executors,
        output_offsets: output_offsets.iter().map(|o| *o as u32).collect(),
        encode_type: EncodeType::TypeDefault as i32,
    };
    dag.encode_to_vec()
}

/// Decode tipb.SelectResponse; surfaces tipb error as sealdb Error.
pub fn decode_select_response(data: &[u8]) -> Result<SelectResponse> {
    let resp = SelectResponse::decode(data)
        .map_err(|e| Error::new(ERR_UNKNOWN_ERROR, format!("tipb SelectResponse: {e}")))?;
    if let Some(err) = &resp.error
        && (err.code != 0 || !err.msg.is_empty())
    {
        return Err(Error::new(
            if err.code != 0 {
                err.code
            } else {
                ERR_UNKNOWN_ERROR
            },
            format!("coprocessor: {}", err.msg),
        ));
    }
    Ok(resp)
}

/// Encode one TypeDefault row (column-major EncodeValue stream).
pub fn encode_default_row(values: &[Datum]) -> Vec<u8> {
    let mut buf = Vec::new();
    for v in values {
        encode_value(&mut buf, v);
    }
    buf
}

/// Decode TypeDefault `rows_data` into rows of `col_count` columns each.
pub fn decode_default_rows(rows_data: &[u8], col_count: usize) -> Result<Vec<Vec<Datum>>> {
    if col_count == 0 {
        return Ok(Vec::new());
    }
    let mut rest = rows_data;
    let mut rows = Vec::new();
    while !rest.is_empty() {
        let mut row = Vec::with_capacity(col_count);
        for _ in 0..col_count {
            let (next, d) = decode_one(rest)?;
            row.push(d);
            rest = next;
        }
        rows.push(row);
    }
    Ok(rows)
}

/// Coerce a wire-decoded datum into the column's logical datum kind.
///
/// TypeDefault/TypeChunk encode temporal columns as packed `uint64` values
/// (TiDB `EncodeValue` writes `uintFlag` + `EncodeUint(ToPackedUint())`), while
/// the executor expects `Datum::Time` so comparisons and display use the
/// column's temporal type. YEAR likewise travels as an integer. ENUM/SET and
/// BIT travel as unsigned integers; TIME as a signed nanosecond duration.
fn coerce_datum(ft: &ColumnFieldType, datum: Datum) -> Datum {
    let tp = ft.tp;
    match (tp, datum) {
        (TYPE_DATE | TYPE_NEW_DATE | TYPE_DATETIME | TYPE_TIMESTAMP, Datum::U64(v)) => {
            let mut t = Time::from_packed_u64(v);
            t.tp = match tp {
                TYPE_DATE | TYPE_NEW_DATE => TimeType::Date,
                TYPE_TIMESTAMP => TimeType::Timestamp,
                _ => TimeType::Datetime,
            };
            Datum::Time(t)
        }
        (TYPE_DURATION, Datum::I64(nanos)) => Datum::Time(Time::from_duration_nanos(
            nanos,
            ft.decimal.clamp(0, 6) as i8,
        )),
        (TYPE_DURATION, Datum::U64(nanos)) => Datum::Time(Time::from_duration_nanos(
            nanos as i64,
            ft.decimal.clamp(0, 6) as i8,
        )),
        (TYPE_DURATION, Datum::Time(mut t)) => {
            t.tp = TimeType::Time;
            t.fsp = ft.decimal.clamp(0, 6) as i8;
            Datum::Time(t)
        }
        (TYPE_YEAR, Datum::U64(v)) => Datum::Year(v as i64),
        (TYPE_YEAR, Datum::I64(v)) => Datum::Year(v),
        (TYPE_ENUM | TYPE_SET, Datum::U64(number)) => Datum::Enum(EnumValue {
            label: ft.enum_set_label(number),
            number,
        }),
        (TYPE_ENUM | TYPE_SET, Datum::I64(number)) => Datum::Enum(EnumValue {
            label: ft.enum_set_label(number as u64),
            number: number as u64,
        }),
        (TYPE_ENUM | TYPE_SET, Datum::Bytes(label)) => enum_from_label(ft, label),
        (TYPE_BIT, Datum::U64(v)) => Datum::Bit(bit_bytes(v, ft.flen)),
        (TYPE_BIT, Datum::I64(v)) => Datum::Bit(bit_bytes(v as u64, ft.flen)),
        (TYPE_STRING, Datum::Bytes(mut bytes)) if ft.charset != "binary" => {
            while bytes.last() == Some(&b' ') {
                bytes.pop();
            }
            Datum::Bytes(bytes)
        }
        (_, other) => other,
    }
}

fn bit_bytes(value: u64, flen: i32) -> Vec<u8> {
    let n = flen.max(1) as u32;
    let mask = if n >= 64 { u64::MAX } else { (1u64 << n) - 1 };
    let width = ((n as usize).div_ceil(8)).clamp(1, 8);
    let be = (value & mask).to_be_bytes();
    be[8 - width..].to_vec()
}

fn enum_from_label(ft: &ColumnFieldType, label: Vec<u8>) -> Datum {
    let elems = ft.elems.as_deref().unwrap_or(&[]);
    let text = String::from_utf8_lossy(&label);
    if ft.tp == TYPE_ENUM {
        let number = elems
            .iter()
            .position(|e| e == &text)
            .or_else(|| elems.iter().position(|e| e.eq_ignore_ascii_case(&text)))
            .map(|i| i as u64 + 1)
            .unwrap_or(0);
        Datum::Enum(EnumValue {
            label: ft.enum_set_label(number),
            number,
        })
    } else {
        let mut number = 0u64;
        for part in text.split(',').filter(|p| !p.is_empty()) {
            if let Some(i) = elems
                .iter()
                .position(|e| e == part)
                .or_else(|| elems.iter().position(|e| e.eq_ignore_ascii_case(part)))
            {
                number |= 1u64 << i;
            }
        }
        Datum::Enum(EnumValue {
            label: ft.enum_set_label(number),
            number,
        })
    }
}

fn map_decoded_row(columns: &[ColumnFieldType], mut row: Vec<Datum>) -> Vec<Datum> {
    for (i, datum) in row.iter_mut().enumerate() {
        let owned = std::mem::replace(datum, Datum::Null);
        *datum = match columns.get(i) {
            Some(ft) => coerce_datum(ft, owned),
            None => owned,
        };
    }
    row
}

fn decode_chunk_rows(
    resp: &SelectResponse,
    columns: &[ColumnFieldType],
    require_handles: bool,
) -> Result<Vec<(i64, Vec<Datum>)>> {
    let col_tps: Vec<u8> = columns.iter().map(|c| c.tp).collect();
    if resp.encode_type == EncodeType::TypeCHBlock as i32 {
        return Err(Error::new(
            ERR_UNKNOWN_ERROR,
            "unsupported tipb encode_type TypeCHBlock",
        ));
    }
    let chunk_encoded = resp.encode_type == EncodeType::TypeChunk as i32;
    let mut out = Vec::new();
    for chunk in &resp.chunks {
        let rows = if chunk_encoded {
            sealdb_util::chunk::decode_chunk(&col_tps, &chunk.rows_data)?
        } else {
            decode_default_rows(&chunk.rows_data, columns.len())?
        };
        if rows.len() != chunk.rows_meta.len() {
            if require_handles {
                return Err(Error::new(
                    ERR_UNKNOWN_ERROR,
                    format!(
                        "tipb SelectResponse row metadata count {} does not match decoded rows {}",
                        chunk.rows_meta.len(),
                        rows.len()
                    ),
                ));
            }
            out.extend(
                rows.into_iter()
                    .map(|row| (0, map_decoded_row(columns, row))),
            );
            continue;
        }
        for (row, meta) in rows.into_iter().zip(chunk.rows_meta.iter()) {
            out.push((meta.handle, map_decoded_row(columns, row)));
        }
    }
    Ok(out)
}

/// Decode SelectResponse rows using full column field types (ENUM/SET labels,
/// CHAR trimming, TIME fsp, etc.).
pub fn decode_select_rows_typed(
    resp: &SelectResponse,
    columns: &[ColumnFieldType],
) -> Result<Vec<Vec<Datum>>> {
    Ok(decode_chunk_rows(resp, columns, false)?
        .into_iter()
        .map(|(_, row)| row)
        .collect())
}

/// Decode SelectResponse rows together with TiKV's per-row handles.
///
/// Remote TableReader scans need the real row handle for `_tidb_rowid` and
/// UPDATE/DELETE key rewriting; deriving it from the row ordinal would address
/// the wrong row whenever the scan does not start at handle 1 or skips rows.
pub fn decode_select_rows_with_handles(
    resp: &SelectResponse,
    columns: &[ColumnFieldType],
) -> Result<Vec<(i64, Vec<Datum>)>> {
    decode_chunk_rows(resp, columns, true)
}

/// Decode SelectResponse rows. `col_tps` is MySQL type codes (one per column).
///
/// Dispatches on `encode_type`: TypeDefault uses EncodeValue stream; TypeChunk
/// uses columnar tipb chunk codec. TypeCHBlock is unsupported.
pub fn decode_select_rows(resp: &SelectResponse, col_tps: &[u8]) -> Result<Vec<Vec<Datum>>> {
    let cols: Vec<ColumnFieldType> = col_tps
        .iter()
        .map(|tp| ColumnFieldType {
            tp: *tp,
            ..Default::default()
        })
        .collect();
    decode_select_rows_typed(resp, &cols)
}

/// Build a SelectResponse carrying TypeDefault-encoded rows (tests / local sim).
pub fn encode_select_response(rows: &[Vec<Datum>]) -> SelectResponse {
    let mut rows_data = Vec::new();
    let mut rows_meta = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let encoded = encode_default_row(row);
        rows_meta.push(RowMeta {
            handle: (i as i64) + 1,
            length: encoded.len() as i64,
        });
        rows_data.extend_from_slice(&encoded);
    }
    SelectResponse {
        error: None,
        chunks: vec![Chunk {
            rows_data,
            rows_meta,
        }],
        encode_type: EncodeType::TypeDefault as i32,
    }
}

/// Build a SelectResponse with TypeChunk columnar encoding.
pub fn encode_select_response_chunk(col_tps: &[u8], rows: &[Vec<Datum>]) -> Result<SelectResponse> {
    let rows_data = sealdb_util::chunk::encode_chunk(col_tps, rows)?;
    Ok(SelectResponse {
        error: None,
        chunks: vec![Chunk {
            rows_data,
            rows_meta: Vec::new(),
        }],
        encode_type: EncodeType::TypeChunk as i32,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_encode_table_scan_dag_roundtrip() {
        let cols = [ColumnInfo {
            column_id: 1,
            tp: 8,
            pk_handle: true,
            ..Default::default()
        }];
        let bytes = encode_table_scan_dag(42, 100, &cols, &[0], None, Some(10));
        let dag = DagRequest::decode(bytes.as_slice()).unwrap();
        assert_eq!(dag.start_ts_fallback, 42);
        assert_eq!(dag.executors.len(), 2); // TableScan + Limit
        assert_eq!(dag.executors[0].tp, ExecType::TableScan as i32);
        assert_eq!(dag.executors[0].tbl_scan.as_ref().unwrap().table_id, 100);
        assert!(dag.executors[0].tbl_scan.as_ref().unwrap().columns[0].pk_handle);
        assert_eq!(dag.executors[1].tp, ExecType::Limit as i32);
        assert_eq!(dag.executors[1].limit.as_ref().unwrap().limit, 10);
        assert_eq!(dag.output_offsets, vec![0]);
        assert_eq!(dag.encode_type, EncodeType::TypeDefault as i32);
    }

    #[test]
    fn test_decode_empty_select_response() {
        let resp = decode_select_response(&SelectResponse::default().encode_to_vec()).unwrap();
        assert!(resp.chunks.is_empty());
    }

    #[test]
    fn test_decode_select_response_error() {
        let raw = SelectResponse {
            error: Some(TipbError {
                code: 1105,
                msg: "boom".into(),
            }),
            chunks: vec![],
            encode_type: 0,
        }
        .encode_to_vec();
        let err = decode_select_response(&raw).unwrap_err();
        assert_eq!(err.code, 1105);
    }

    #[test]
    fn test_default_chunk_roundtrip() {
        let rows = vec![
            vec![Datum::I64(1), Datum::Bytes(b"a".to_vec())],
            vec![Datum::I64(2), Datum::Null],
        ];
        let resp = encode_select_response(&rows);
        let tps = [sealdb_types::TYPE_LONG_LONG, sealdb_types::TYPE_VAR_STRING];
        let decoded = decode_select_rows(&resp, &tps).unwrap();
        assert_eq!(decoded, rows);
        let wire = resp.encode_to_vec();
        let parsed = decode_select_response(&wire).unwrap();
        assert_eq!(decode_select_rows(&parsed, &tps).unwrap(), rows);
    }

    #[test]
    fn test_decode_select_rows_with_handles() {
        let rows = vec![
            vec![Datum::I64(10), Datum::Bytes(b"a".to_vec())],
            vec![Datum::I64(20), Datum::Null],
        ];
        let mut resp = encode_select_response(&rows);
        resp.chunks[0].rows_meta[0].handle = 100;
        resp.chunks[0].rows_meta[1].handle = 250;
        let tps = [
            sealdb_types::FieldType {
                tp: sealdb_types::TYPE_LONG_LONG,
                ..Default::default()
            },
            sealdb_types::FieldType {
                tp: sealdb_types::TYPE_VAR_STRING,
                ..Default::default()
            },
        ];
        let decoded = decode_select_rows_with_handles(&resp, &tps).unwrap();
        assert_eq!(
            decoded,
            vec![(100, rows[0].clone()), (250, rows[1].clone())]
        );
        resp.chunks[0].rows_meta.truncate(1);
        let err = decode_select_rows_with_handles(&resp, &tps).unwrap_err();
        assert!(err.to_string().contains("row metadata count"), "{err}");
    }

    #[test]
    fn test_default_date_and_year_coercion() {
        let mut date = Time::new(1991, 9, 6, 0, 0, 0);
        date.tp = TimeType::Date;
        let packed = date.to_packed_u64();
        let rows = vec![vec![Datum::U64(packed), Datum::U64(2024), Datum::I64(-5)]];
        let resp = encode_select_response(&rows);
        let tps = [TYPE_DATE, TYPE_YEAR, sealdb_types::TYPE_LONG_LONG];
        let decoded = decode_select_rows(&resp, &tps).unwrap();
        assert_eq!(decoded[0][0], Datum::Time(date));
        assert_eq!(decoded[0][1], Datum::Year(2024));
        assert_eq!(decoded[0][2], Datum::I64(-5));
    }

    #[test]
    fn test_default_decimal_roundtrip() {
        let rows = vec![vec![
            Datum::Decimal(sealdb_types::MyDecimal::parse("-12345.67").unwrap()),
            Datum::Decimal(sealdb_types::MyDecimal::parse("0.00").unwrap()),
        ]];
        let resp = encode_select_response(&rows);
        let tps = [
            sealdb_types::TYPE_NEW_DECIMAL,
            sealdb_types::TYPE_NEW_DECIMAL,
        ];
        let decoded = decode_select_rows(&resp, &tps).unwrap();
        assert_eq!(
            decoded[0][0],
            Datum::Decimal(sealdb_types::MyDecimal::parse("-12345.67").unwrap())
        );
        assert_eq!(
            decoded[0][1],
            Datum::Decimal(sealdb_types::MyDecimal::parse("0.00").unwrap())
        );
    }

    #[test]
    fn test_typed_enum_set_bit_char_coercion() {
        use sealdb_types::FieldType as Ft;
        let enum_ft = Ft {
            tp: TYPE_ENUM,
            elems: Some(vec!["a".into(), "b".into()]),
            ..Default::default()
        };
        let set_ft = Ft {
            tp: TYPE_SET,
            elems: Some(vec!["x".into(), "y".into(), "z".into()]),
            ..Default::default()
        };
        let bit_ft = Ft {
            tp: TYPE_BIT,
            flen: 10,
            ..Default::default()
        };
        let char_ft = Ft {
            tp: TYPE_STRING,
            flen: 8,
            charset: "utf8mb4".into(),
            ..Default::default()
        };
        let rows = vec![vec![
            Datum::U64(2),
            Datum::U64(5),
            Datum::U64(0b10_0000_0001),
            Datum::Bytes(b"ab   ".to_vec()),
        ]];
        let resp = encode_select_response(&rows);
        let cols = [enum_ft, set_ft, bit_ft, char_ft];
        let decoded = decode_select_rows_typed(&resp, &cols).unwrap();
        assert_eq!(
            decoded[0][0],
            Datum::Enum(EnumValue {
                label: b"b".to_vec(),
                number: 2
            })
        );
        assert_eq!(
            decoded[0][1],
            Datum::Enum(EnumValue {
                label: b"x,z".to_vec(),
                number: 5
            })
        );
        assert_eq!(decoded[0][2], Datum::Bit(vec![0x02, 0x01]));
        assert_eq!(decoded[0][3], Datum::Bytes(b"ab".to_vec()));
    }

    #[test]
    fn test_typed_enum_from_label_bytes() {
        use sealdb_types::FieldType as Ft;
        let enum_ft = Ft {
            tp: TYPE_ENUM,
            elems: Some(vec!["a".into(), "b".into()]),
            ..Default::default()
        };
        let set_ft = Ft {
            tp: TYPE_SET,
            elems: Some(vec!["x".into(), "y".into(), "z".into()]),
            ..Default::default()
        };
        let rows = vec![vec![
            Datum::Bytes(b"b".to_vec()),
            Datum::Bytes(b"y,z".to_vec()),
        ]];
        let resp = encode_select_response(&rows);
        let decoded = decode_select_rows_typed(&resp, &[enum_ft, set_ft]).unwrap();
        assert_eq!(
            decoded[0][0],
            Datum::Enum(EnumValue {
                label: b"b".to_vec(),
                number: 2
            })
        );
        assert_eq!(
            decoded[0][1],
            Datum::Enum(EnumValue {
                label: b"y,z".to_vec(),
                number: 6
            })
        );
    }

    #[test]
    fn test_typechunk_select_roundtrip() {
        let tps = [
            sealdb_types::TYPE_LONG_LONG,
            sealdb_types::TYPE_VAR_STRING,
            sealdb_types::TYPE_DOUBLE,
        ];
        let rows = vec![
            vec![Datum::I64(7), Datum::Bytes(b"x".to_vec()), Datum::F64(3.25)],
            vec![Datum::Null, Datum::Bytes(b"yz".to_vec()), Datum::Null],
        ];
        let resp = encode_select_response_chunk(&tps, &rows).unwrap();
        assert_eq!(resp.encode_type, EncodeType::TypeChunk as i32);
        let decoded = decode_select_rows(&resp, &tps).unwrap();
        assert_eq!(decoded[0][0], Datum::I64(7));
        assert_eq!(decoded[0][1], Datum::Bytes(b"x".to_vec()));
        assert_eq!(decoded[1][0], Datum::Null);
        assert_eq!(decoded[1][1], Datum::Bytes(b"yz".to_vec()));
    }
}
