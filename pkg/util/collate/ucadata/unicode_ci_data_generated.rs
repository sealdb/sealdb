//! DUCET 4.0.0 primary weight table for `utf8mb4_unicode_ci`.
//!
//! Mirrors TiDB `pkg/util/collate/ucadata/unicode_ci_data_generated.go`:
//! `MapTable4 [65536]uint64` followed by `LongRuneMap map[rune][2]uint64`.
//! Stored compactly in `unicode_ci_data.bin` (`include_bytes!`) instead of a
//! source literal.

use std::collections::HashMap;
use std::sync::OnceLock;

/// `MapTable4` entries (little-endian `u64`), then `LongRuneMap` entries
/// `(u32 rune, u64 first, u64 second)`.
const DATA: &[u8] = include_bytes!("unicode_ci_data.bin");
const TABLE_LEN: usize = 0x1_0000;

struct Tables {
    weights: Vec<u64>,
    long: HashMap<u32, [u64; 2]>,
}

fn tables() -> &'static Tables {
    static TABLES: OnceLock<Tables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut weights = Vec::with_capacity(TABLE_LEN);
        for chunk in DATA[..TABLE_LEN * 8].as_chunks::<8>().0 {
            weights.push(u64::from_le_bytes(*chunk));
        }
        let mut offset = TABLE_LEN * 8;
        let count = u32::from_le_bytes(DATA[offset..offset + 4].try_into().expect("count"));
        offset += 4;
        let mut long = HashMap::with_capacity(count as usize);
        for _ in 0..count {
            let rune = u32::from_le_bytes(DATA[offset..offset + 4].try_into().expect("rune"));
            let first =
                u64::from_le_bytes(DATA[offset + 4..offset + 12].try_into().expect("first"));
            let second =
                u64::from_le_bytes(DATA[offset + 12..offset + 20].try_into().expect("second"));
            long.insert(rune, [first, second]);
            offset += 20;
        }
        Tables { weights, long }
    })
}

/// Packed weight of a BMP rune (TiDB `DUCET0400Table.MapTable4`).
pub fn weight(r: char) -> u64 {
    let cp = r as u32;
    if cp > 0xFFFF {
        return 0xFFFD;
    }
    tables().weights[cp as usize]
}

/// `(first, second)` weights of a `longRune` (`0xFFFD`) mapping.
pub fn long_rune_weight(r: char) -> Option<[u64; 2]> {
    tables().long.get(&(r as u32)).copied()
}
