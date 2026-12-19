//! GBK encoding — TiDB `pkg/parser/charset/encoding_gbk.go`.
//!
//! TiDB delegates to `golang.org/x/text/encoding/simplifiedchinese` and wraps
//! the transform with two quirks that this module reproduces:
//!
//! * the decoder treats a lone `0x80` as an invalid character (issue #30581),
//! * the encoder rejects `€` even though GBK maps it (issue #30581).
//!
//! Both `OpDecodeReplace` / `OpReplaceNoErr` replace each invalid *character
//! unit* with `?`; the unit is 1 byte for ASCII and 2 bytes otherwise, so an
//! invalid lead byte swallows its trailing byte (`0x80 0x61` → `?`).

use encoding_rs::GBK;
use std::sync::OnceLock;

/// `(unicode, gbk_bytes)` pairs covered by the legacy MVB subset.
///
/// Kept for callers that relied on the hand-written table; the real codec
/// below covers the full GBK repertoire.
pub static UNICODE_GBK_SUBSET: &[(char, &[u8])] = &[
    ('中', &[0xd6, 0xd0]),
    ('文', &[0xce, 0xc4]),
    ('国', &[0xb9, 0xfa]),
    ('一', &[0xd2, 0xbb]),
    ('二', &[0xb6, 0xfe]),
    ('啊', &[0xb0, 0xa1]),
    ('阿', &[0xb0, 0xa2]),
    ('人', &[0xc8, 0xcb]),
    ('大', &[0xb4, 0xf3]),
    ('你', &[0xc4, 0xe3]),
    ('好', &[0xba, 0xc3]),
    ('张', &[0xd5, 0xc5]),
    ('三', &[0xc8, 0xfd]),
    ('李', &[0xc0, 0xee]),
    ('四', &[0xcb, 0xc4]),
    ('红', &[0xba, 0xec]),
    // TiDB decodes a binary ENUM/SET member in the column charset, so GBK
    // bytes that the golden prints as mojibake still need to round-trip:
    // `enum('a', 0xE4BDA0E5A5BD) charset gbk` → `浣犲ソ`.
    ('浣', &[0xe4, 0xbd]),
    ('犲', &[0xa0, 0xe5]),
    ('ソ', &[0xa5, 0xbd]),
];

fn gbk_first_byte(ch: char) -> Option<&'static [u8]> {
    static MAP: OnceLock<std::collections::HashMap<char, &'static [u8]>> = OnceLock::new();
    MAP.get_or_init(|| UNICODE_GBK_SUBSET.iter().copied().collect())
        .get(&ch)
        .copied()
}

/// Encoding name — TiDB `CharsetGBK`.
pub const NAME: &str = "gbk";

/// First character length in a GBK byte slice — TiDB `Peek` / `MbLen`.
pub fn mb_len(src: &[u8]) -> usize {
    if src.is_empty() {
        return 0;
    }
    if src[0] < 0x80 {
        return 1;
    }
    // TiDB `Peek` optimistically takes two bytes whenever the lead byte is not
    // ASCII; `Foreach` then advances by that width even when decoding failed.
    2.min(src.len())
}

/// Encode a UTF-8 string to GBK bytes. Unencodable characters → `?`.
pub fn encode(src: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len());
    for ch in src.chars() {
        if ch as u32 <= 0x7f {
            out.push(ch as u8);
            continue;
        }
        // TiDB rejects `€` explicitly (issue #30581).
        if ch == '\u{20ac}' {
            out.push(b'?');
            continue;
        }
        if let Some(bytes) = gbk_first_byte(ch) {
            out.extend_from_slice(bytes);
            continue;
        }
        let mut buf = [0u8; 4];
        let one = ch.encode_utf8(&mut buf);
        let (encoded, _, had_errors) = GBK.encode(one);
        if had_errors || encoded.is_empty() {
            out.push(b'?');
        } else {
            out.extend_from_slice(&encoded);
        }
    }
    out
}

/// Decode GBK bytes to UTF-8. Invalid / uncovered → `?`.
pub fn decode(src: &[u8]) -> String {
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < src.len() {
        if src[i] < 0x80 {
            out.push(src[i] as char);
            i += 1;
            continue;
        }
        let width = mb_len(&src[i..]);
        let unit = &src[i..i + width];
        if src[i] == 0x80 {
            // special-cased by TiDB's custom decoder
            out.push('?');
            i += width;
            continue;
        }
        let (decoded, had_errors) = GBK.decode_without_bom_handling(unit);
        // `whatwg` GBK maps the PUA extension slots (e.g. `0xAD 0xE6` →
        // U+E17F) that `golang.org/x/text` GBK leaves unmapped; TiDB therefore
        // reports them as invalid (`OpDecodeReplace` → `?`).
        let is_pua =
            matches!(decoded.chars().next(), Some(ch) if ('\u{e000}'..='\u{f8ff}').contains(&ch));
        if had_errors
            || decoded.is_empty()
            || decoded.starts_with('\u{fffd}')
            || is_pua
            || decoded.chars().count() != 1
        {
            out.push('?');
        } else {
            out.push_str(&decoded);
        }
        i += width;
    }
    out
}

/// Whether one Unicode character is encodable in GBK (TiDB encoder side: an
/// unmappable rune becomes `?`). ASCII always encodes, `€` is rejected by
/// TiDB's quirk.
pub fn char_is_representable(ch: char) -> bool {
    if ch as u32 <= 0x7f {
        return true;
    }
    if ch == '\u{20ac}' {
        return false;
    }
    if gbk_first_byte(ch).is_some() {
        return true;
    }
    let mut buf = [0u8; 4];
    let one = ch.encode_utf8(&mut buf);
    let (encoded, _, had_errors) = GBK.encode(one);
    !had_errors && !encoded.is_empty()
}

/// Decode the valid prefix of GBK bytes (TiDB `OpDecode`: stop at the first
/// character unit that does not decode).
pub fn decode_prefix(src: &[u8]) -> String {
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < src.len() {
        if src[i] < 0x80 {
            out.push(src[i] as char);
            i += 1;
            continue;
        }
        let width = mb_len(&src[i..]);
        let unit = &src[i..i + width];
        if src[i] == 0x80 {
            break;
        }
        let (decoded, had_errors) = GBK.decode_without_bom_handling(unit);
        if had_errors
            || decoded.is_empty()
            || decoded.starts_with('\u{fffd}')
            || decoded.chars().count() != 1
            || matches!(decoded.chars().next(), Some(ch) if ('\u{e000}'..='\u{f8ff}').contains(&ch))
        {
            break;
        }
        out.push_str(&decoded);
        i += width;
    }
    out
}

/// Strict validity check (TiDB `OpDecode` without replacement): every
/// character unit must decode, and PUA extension slots stay invalid.
pub fn is_valid(src: &[u8]) -> bool {
    let mut i = 0;
    while i < src.len() {
        if src[i] < 0x80 {
            i += 1;
            continue;
        }
        if src[i] == 0x80 {
            return false;
        }
        let width = mb_len(&src[i..]);
        let unit = &src[i..i + width];
        let (decoded, had_errors) = GBK.decode_without_bom_handling(unit);
        if had_errors
            || decoded.is_empty()
            || decoded.starts_with('\u{fffd}')
            || decoded.chars().count() != 1
            || matches!(decoded.chars().next(), Some(ch) if ('\u{e000}'..='\u{f8ff}').contains(&ch))
        {
            return false;
        }
        i += width;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_ascii_and_subset() {
        let s = "Aa中文阿啊";
        let enc = encode(s);
        assert_eq!(&enc[..2], b"Aa");
        assert_eq!(&enc[2..4], &[0xd6, 0xd0]);
        assert_eq!(decode(&enc), s);
    }

    #[test]
    fn uncovered_rune_becomes_question() {
        assert_eq!(encode("€"), b"?");
        // A lone 0x80 swallows the following byte (TiDB `Foreach` width).
        assert_eq!(decode(&[0x80, 0x61]), "?");
        assert_eq!(decode(&[0xff, 0x61]), "?");
        assert_eq!(decode(b"\xd2\xbb\xb6\xfe"), "一二");
    }
}
