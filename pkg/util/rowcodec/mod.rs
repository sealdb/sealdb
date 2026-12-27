// TiDB `pkg/util/rowcodec`: new row format (CodecVer 128).
// Completeness wave / not this leftover: checksum encode/verify, JSON, vector.

pub mod common;
pub mod decoder;
pub mod encoder;
pub mod row;

pub use common::CODEC_VER;
pub use decoder::decode;
pub use encoder::encode;

#[cfg(test)]
mod tests {
    use super::*;
    use sealdb_types::{Datum, FieldType};

    #[test]
    fn test_encode_decode_int_and_bytes() {
        let cols = [(1, FieldType::new_longlong()), (2, FieldType::new_string())];
        let values = [Datum::I64(-7), Datum::Bytes(b"ab".to_vec())];
        let raw = encode(&[1, 2], &values);
        assert_eq!(raw[0], CODEC_VER);
        assert_eq!(
            decode(&raw, &cols),
            vec![(1, values[0].clone()), (2, values[1].clone())]
        );
    }

    #[test]
    fn test_encode_decode_null_and_float() {
        let cols = [
            (1, FieldType::new_longlong()),
            (2, FieldType::new_double()),
            (3, FieldType::new_string()),
        ];
        let values = [Datum::I64(1), Datum::F64(2.5), Datum::Null];
        let raw = encode(&[1, 2, 3], &values);
        assert_eq!(
            decode(&raw, &cols),
            vec![(1, Datum::I64(1)), (2, Datum::F64(2.5)), (3, Datum::Null)]
        );
    }
    #[test]
    fn test_encode_decode_bit_and_time_rowcodec_layout() {
        use sealdb_types::time::TimeType;
        let mut bit_ft = FieldType::new_string();
        bit_ft.tp = sealdb_types::TYPE_BIT;
        bit_ft.flen = 10;
        let mut time_ft = FieldType::new_string();
        time_ft.tp = sealdb_types::TYPE_DURATION;
        time_ft.decimal = 3;
        let pos = sealdb_types::Time::from_duration_nanos(3_723_456_000_000, 3);
        let neg = sealdb_types::Time::from_duration_nanos(-60_000_000_000, 3);
        let cols = [(1, bit_ft), (2, time_ft.clone()), (3, time_ft)];
        let values = [
            Datum::Bit(vec![0x02, 0x01]),
            Datum::Time(pos),
            Datum::Time(neg),
        ];
        let raw = encode(&[1, 2, 3], &values);
        // TiDB rowcodec stores BIT and TIME as compact little-endian integers.
        assert_eq!(raw[0], CODEC_VER);
        let decoded = decode(&raw, &cols);
        assert_eq!(decoded[0], (1, values[0].clone()));
        assert_eq!(decoded[1], (2, values[1].clone()));
        assert_eq!(decoded[2], (3, values[2].clone()));
        assert_eq!(decoded[1].1.display(), "01:02:03.456");
        assert_eq!(decoded[2].1.display(), "-00:01:00.000");
        assert_eq!(pos.tp, TimeType::Time);
    }
}
