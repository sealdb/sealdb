use super::common::{ROW_FLAG_LARGE, encode_int, encode_uint};
use super::row::to_bytes;
use crate::codec::encode_float;
use sealdb_types::{Datum, TimeType};

/// Encode one table row in CodecVer 128 (TiDB `rowcodec.Encoder.Encode`).
/// Column ids are split into sorted not-null / null runs. Checksum is omitted.
pub fn encode(col_ids: &[i64], values: &[Datum]) -> Vec<u8> {
    let n = col_ids.len().min(values.len());
    let mut not_null: Vec<usize> = (0..n).filter(|&i| !values[i].is_null()).collect();
    let mut nulls: Vec<usize> = (0..n).filter(|&i| values[i].is_null()).collect();
    not_null.sort_by_key(|&i| col_ids[i]);
    nulls.sort_by_key(|&i| col_ids[i]);
    let mut large = col_ids[..n].iter().any(|id| *id > 255);
    let mut data = Vec::new();
    let mut offsets = Vec::with_capacity(not_null.len());
    for &i in &not_null {
        encode_value(&mut data, &values[i]);
        if data.len() > u16::MAX as usize {
            large = true;
        }
        offsets.push(data.len() as u32);
    }
    let flags = if large { ROW_FLAG_LARGE } else { 0 };
    let not_null_ids: Vec<u32> = not_null.iter().map(|&i| col_ids[i] as u32).collect();
    let null_ids: Vec<u32> = nulls.iter().map(|&i| col_ids[i] as u32).collect();
    to_bytes(flags, &not_null_ids, &null_ids, &offsets, &data)
}

/// Append one datum with no type tag. Integers are compact LE; floats are
/// memcomparable; decimals are UTF-8 string bytes (MyDecimal bin later).
fn encode_value(buf: &mut Vec<u8>, value: &Datum) {
    match value {
        Datum::Null => {}
        Datum::I64(v) => encode_int(buf, *v),
        Datum::Bool(v) => encode_int(buf, i64::from(*v)),
        Datum::Year(v) => encode_int(buf, *v),
        Datum::U64(v) => encode_uint(buf, *v),
        Datum::F64(v) => encode_float(buf, *v),
        Datum::Bytes(b) => buf.extend_from_slice(b),
        // TiDB rowcodec stores BIT as the compact unsigned integer value of
        // its big-endian bytes (`KindBinaryLiteral` -> `encodeUint`).
        Datum::Bit(b) => encode_uint(buf, bit_as_u64(b)),
        Datum::Decimal(d) => buf.extend_from_slice(d.to_string().as_bytes()),
        // TIME is a signed nanosecond duration in rowcodec; DATE/DATETIME/
        // TIMESTAMP use the packed unsigned layout.
        Datum::Time(t) if t.tp == TimeType::Time => encode_int(buf, t.to_duration_nanos()),
        Datum::Time(t) => encode_uint(buf, t.to_packed_u64()),
        // ENUM keeps its member index, SET its bitmask (TiDB rowcodec stores
        // both as an unsigned integer). The label is rebuilt from the column's
        // `elems` on decode: storing text cannot tell the invalid index 0 apart
        // from an empty string member (`ENUM('a','','b')`).
        Datum::Enum(e) => encode_uint(buf, e.number),
    }
}

/// Big-endian bytes -> unsigned integer, like TiDB `BinaryLiteral.ToInt`.
fn bit_as_u64(bytes: &[u8]) -> u64 {
    let start = bytes.iter().position(|&b| b != 0).unwrap_or(bytes.len());
    let trimmed = &bytes[start..];
    if trimmed.len() > 8 {
        return u64::MAX;
    }
    trimmed
        .iter()
        .fold(0u64, |acc, b| (acc << 8) | u64::from(*b))
}
