//! unicode_ci (UCA 4.0.0) weight lookup — TiDB `unicode_0400_ci_impl.go`.
//!
//! Uses the full DUCET 4.0.0 `MapTable4` + `LongRuneMap` binary table, with
//! the same `0xFFFD` long-rune indirection as TiDB `GetWeight`.

use super::ucadata::{long_rune_weight, weight};
const LONG_RUNE: u64 = 0xFFFD;

/// Truncate trailing ASCII spaces (pad attribute for unicode_ci).
pub fn preprocess(s: &str) -> &str {
    s.trim_end_matches(' ')
}

/// First/second packed weights for a rune (TiDB `GetWeight`).
pub fn get_weight(r: char) -> (u64, u64) {
    if r as u32 > 0xFFFF {
        return (LONG_RUNE, 0);
    }
    let w = weight(r);
    if w == LONG_RUNE {
        return long_rune_weight(r)
            .map(|[first, second]| (first, second))
            .unwrap_or((LONG_RUNE, 0));
    }
    (w, 0)
}

/// Per-rune equality used by `LIKE` under `unicode_ci`, mirroring TiDB's
/// `unicodePattern.DoMatch`: runes outside the BMP only match themselves, and
/// long-rune weights (e.g. `ß`) never collapse to a plain letter.
pub fn like_eq(a: char, b: char) -> bool {
    if a as u32 > 0xFFFF || b as u32 > 0xFFFF {
        return a == b;
    }
    let wa = weight(a);
    let wb = weight(b);
    if wa != wb {
        return false;
    }
    wa != LONG_RUNE || a == b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latin_letters_share_case_weight() {
        assert_eq!(get_weight('A'), get_weight('a'));
        assert_eq!(get_weight('Ä'), get_weight('ä'));
        assert_eq!(get_weight('A'), get_weight('ä'));
    }

    #[test]
    fn sharp_s_expands_to_two_s_weights() {
        let (w, _) = get_weight('ß');
        assert_eq!(w & 0xFFFF, get_weight('s').0 & 0xFFFF);
        assert_eq!((w >> 16) & 0xFFFF, get_weight('s').0 & 0xFFFF);
    }

    #[test]
    fn cjk_uses_ducet_implicit_weights() {
        assert_eq!(get_weight('测').0, 0xED4BFB40);
        assert_eq!(get_weight('试').0, 0x8BD5FB41);
    }
}
