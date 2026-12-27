//! TiDB `util/codec` EncodeValue / DecodeOne (TypeDefault Cop rows).

use super::{
    decode_bytes, decode_float, decode_int, decode_uint, decode_uvarint, decode_varint,
    encode_bytes, encode_float, encode_int, encode_uint,
};
use sealdb_errno::{ERR_INVALID_KEY, Error, Result};
use sealdb_types::{Datum, MyDecimal};

pub const NIL_FLAG: u8 = 0;
pub const BYTES_FLAG: u8 = 1;
pub const COMPACT_BYTES_FLAG: u8 = 2;
pub const INT_FLAG: u8 = 3;
pub const UINT_FLAG: u8 = 4;
pub const FLOAT_FLAG: u8 = 5;
pub const DECIMAL_FLAG: u8 = 6;
pub const DURATION_FLAG: u8 = 7;
pub const VARINT_FLAG: u8 = 8;
pub const UVARINT_FLAG: u8 = 9;

/// Encode one datum the way TiDB `EncodeValue` does for Cop TypeDefault rows.
pub fn encode_value(buf: &mut Vec<u8>, value: &Datum) {
    match value {
        Datum::Null => buf.push(NIL_FLAG),
        Datum::I64(v) => {
            buf.push(INT_FLAG);
            encode_int(buf, *v);
        }
        Datum::Bool(v) => {
            buf.push(INT_FLAG);
            encode_int(buf, i64::from(*v));
        }
        Datum::U64(v) => {
            buf.push(UINT_FLAG);
            encode_uint(buf, *v);
        }
        // YEAR is an unsigned integer on the wire; the padding is display-only.
        Datum::Year(v) => {
            buf.push(UINT_FLAG);
            encode_uint(buf, *v as u64);
        }
        Datum::F64(v) => {
            buf.push(FLOAT_FLAG);
            encode_float(buf, *v);
        }
        Datum::Bytes(b) => {
            buf.push(BYTES_FLAG);
            encode_bytes(buf, b);
        }
        Datum::Bit(b) => {
            buf.push(UINT_FLAG);
            encode_uint(
                buf,
                b.iter().fold(0u64, |acc, x| (acc << 8) | u64::from(*x)),
            );
        }
        Datum::Decimal(d) => {
            // TiDB `EncodeDecimal`: precision/frac header followed by the
            // base-1e9 binary payload (`MyDecimal.WriteBin`).
            let scale = d.frac_digits().max(0) as usize;
            let precision = (d.integer_digits() + scale).max(1);
            let payload = d.encode_bin(precision, scale).unwrap_or_default();
            buf.push(DECIMAL_FLAG);
            buf.push(precision as u8);
            buf.push(scale as u8);
            buf.extend_from_slice(&payload);
        }
        Datum::Time(t) => {
            buf.push(UINT_FLAG);
            encode_uint(buf, t.to_packed_u64());
        }
        // ENUM/SET encode their member index / bitmask like TiDB, so a
        // secondary index keeps the invalid ENUM index 0 apart from an empty
        // string member (`ENUM('a','','b')`: index 2 also has an empty label).
        Datum::Enum(e) => {
            buf.push(UINT_FLAG);
            encode_uint(buf, e.number);
        }
    }
}

/// Decode one EncodeValue datum; returns remaining bytes.
pub fn decode_one(b: &[u8]) -> Result<(&[u8], Datum)> {
    if b.is_empty() {
        return Err(Error::new(ERR_INVALID_KEY, "invalid encoded key"));
    }
    let flag = b[0];
    let rest = &b[1..];
    match flag {
        NIL_FLAG => Ok((rest, Datum::Null)),
        INT_FLAG => {
            let (rest, v) = decode_int(rest)?;
            Ok((rest, Datum::I64(v)))
        }
        UINT_FLAG => {
            let (rest, v) = decode_uint(rest)?;
            Ok((rest, Datum::U64(v)))
        }
        VARINT_FLAG => {
            let (rest, v) = decode_varint(rest)?;
            Ok((rest, Datum::I64(v)))
        }
        UVARINT_FLAG => {
            let (rest, v) = decode_uvarint(rest)?;
            Ok((rest, Datum::U64(v)))
        }
        FLOAT_FLAG => {
            let (rest, v) = decode_float(rest)?;
            Ok((rest, Datum::F64(v)))
        }
        BYTES_FLAG => {
            let (rest, v) = decode_bytes(rest, false)?;
            Ok((rest, Datum::Bytes(v)))
        }
        COMPACT_BYTES_FLAG => {
            let (rest, v) = decode_compact_bytes(rest)?;
            Ok((rest, Datum::Bytes(v)))
        }
        DECIMAL_FLAG => {
            // TiKV's Coprocessor `Datum` writer sends the decimal text directly
            // (`decimalFlag` + "12.34"), while TiDB's `codec.EncodeDecimal`
            // (keys / stats) uses a precision/scale header plus the base-1e9
            // binary payload. Try the header form first; its scale is limited
            // to 30, so ordinary decimal text falls through to the ASCII form.
            if rest.len() >= 2 {
                let precision = rest[0] as usize;
                let scale = rest[1] as usize;
                if precision > 0
                    && precision <= 65
                    && scale <= 30
                    && scale <= precision
                    && let Ok((used, dec)) = MyDecimal::decode_bin(&rest[2..], precision, scale)
                {
                    return Ok((&rest[2 + used..], Datum::Decimal(dec)));
                }
            }
            let end = rest
                .iter()
                .position(|b| !matches!(b, b'0'..=b'9' | b'.' | b'-' | b'+'))
                .unwrap_or(rest.len());
            if end == 0 {
                return Err(Error::new(
                    ERR_INVALID_KEY,
                    "insufficient bytes to decode decimal",
                ));
            }
            let text = std::str::from_utf8(&rest[..end])
                .map_err(|_| Error::new(ERR_INVALID_KEY, "invalid decimal utf8"))?;
            let dec = MyDecimal::parse(text)
                .map_err(|e| Error::new(ERR_INVALID_KEY, format!("decimal decode: {e}")))?;
            Ok((&rest[end..], Datum::Decimal(dec)))
        }
        DURATION_FLAG => {
            let (rest, v) = decode_int(rest)?;
            Ok((rest, Datum::I64(v)))
        }
        other => Err(Error::new(
            ERR_INVALID_KEY,
            format!("invalid encoded key flag {other}"),
        )),
    }
}

fn decode_compact_bytes(b: &[u8]) -> Result<(&[u8], Vec<u8>)> {
    let (rest, n) = decode_varint(b)?;
    if n < 0 || n as usize > rest.len() {
        return Err(Error::new(ERR_INVALID_KEY, "invalid compact bytes length"));
    }
    let n = n as usize;
    Ok((&rest[n..], rest[..n].to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_encode_decode_roundtrip() {
        let values = [
            Datum::Null,
            Datum::I64(-7),
            Datum::U64(42),
            Datum::F64(1.5),
            Datum::Bytes(b"hi".to_vec()),
            Datum::Decimal(MyDecimal::parse("-12345.67").unwrap()),
        ];
        let mut buf = Vec::new();
        for v in &values {
            encode_value(&mut buf, v);
        }
        let mut rest = buf.as_slice();
        for expect in &values {
            let (next, got) = decode_one(rest).unwrap();
            assert_eq!(&got, expect);
            rest = next;
        }
        assert!(rest.is_empty());
    }

    #[test]
    fn test_decode_tikv_decimal_text() {
        let mut buf = vec![DECIMAL_FLAG];
        buf.extend_from_slice(b"-12345.67");
        buf.push(INT_FLAG);
        let (rest, got) = decode_one(&buf).unwrap();
        assert_eq!(got, Datum::Decimal(MyDecimal::parse("-12345.67").unwrap()));
        assert_eq!(rest, &[INT_FLAG]);
    }
}
