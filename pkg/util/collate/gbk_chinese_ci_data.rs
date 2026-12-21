//! `gbk_chinese_ci` sort-key table — TiDB `gbk_chinese_ci_data.go`.
//!
//! Full `[0xFFFF + 1]uint16` table stored compactly in
//! `gbk_chinese_ci_data.bin` (`include_bytes!`).

use std::sync::OnceLock;

const DATA: &[u8] = include_bytes!("gbk_chinese_ci_data.bin");
const TABLE_LEN: usize = 0x1_0000;

fn table() -> &'static [u16] {
    static TABLE: OnceLock<Vec<u16>> = OnceLock::new();
    TABLE.get_or_init(|| {
        DATA.as_chunks::<2>()
            .0
            .iter()
            .take(TABLE_LEN)
            .map(|chunk| u16::from_le_bytes(*chunk))
            .collect()
    })
}

/// `gbkChineseCISortKeyTable[r]`.
pub fn sort_key_value(r: char) -> u16 {
    let cp = r as u32;
    if cp > 0xFFFF {
        return 0x3F;
    }
    table()[cp as usize]
}
