use sealdb_errno::{ERR_TRUNCATED_WRONG_VALUE, Error, Result};
use std::cmp::Ordering;
use std::fmt::{Display, Formatter};

/// `10^0 ..= 10^9` — one decimal group's worth of values.
const POWERS10: [u32; 10] = [
    1,
    10,
    100,
    1_000,
    10_000,
    100_000,
    1_000_000,
    10_000_000,
    100_000_000,
    1_000_000_000,
];

#[derive(Clone, Debug)]
pub struct MyDecimal {
    negative: bool,
    digits: String,
    /// TiDB `MyDecimal.resultFrac`: the scale used to *display* the value.
    /// Arithmetic keeps every digit the operation produced (`digits`), while
    /// printing rounds back to this scale — `54 / 28` computes
    /// `1.928571428` but prints `1.9286` because the declared result scale is
    /// `0 + div_precision_increment`. Comparisons and later arithmetic see the
    /// unrounded digits, which is why `value = 54 / 28` matches no
    /// `DECIMAL(7,4)` row in TiDB (issue 43311).
    result_frac: Option<u8>,
}

impl MyDecimal {
    pub fn from_i64(v: i64) -> Self {
        Self {
            negative: v < 0,
            digits: v.unsigned_abs().to_string(),
            result_frac: None,
        }
    }

    /// TiDB `resultFrac`: the display scale (the literal scale when an
    /// operation never narrowed it).
    pub fn result_frac(&self) -> i32 {
        self.result_frac
            .map(i32::from)
            .unwrap_or_else(|| self.frac_digits())
    }

    fn set_result_frac(mut self, scale: i32) -> Self {
        self.result_frac = Some(scale.clamp(0, MAX_DECIMAL_SCALE as i32) as u8);
        self
    }

    /// Sign and digits without rounding (the comparison text).
    fn raw_text(&self) -> String {
        if self.negative {
            format!("-{}", self.digits)
        } else {
            self.digits.clone()
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        let s = s.trim();
        if s.is_empty() {
            return Err(Error::new(ERR_TRUNCATED_WRONG_VALUE, "empty decimal"));
        }
        let (negative, rest) = if let Some(rest) = s.strip_prefix('-') {
            (true, rest)
        } else {
            (false, s.strip_prefix('+').unwrap_or(s))
        };
        // TiDB's `MyDecimal.FromString` accepts a scientific-notation suffix
        // (`1e2` is 100, `1.5e-3` is 0.0015) and applies the exponent as a
        // decimal shift after parsing the mantissa.
        let (rest, exponent) = match rest.find(['e', 'E']) {
            Some(index) => {
                let (mantissa, exp_text) = rest.split_at(index);
                let exp_text = &exp_text[1..];
                let (exp_negative, exp_digits) = if let Some(rest) = exp_text.strip_prefix('-') {
                    (true, rest)
                } else if let Some(rest) = exp_text.strip_prefix('+') {
                    (false, rest)
                } else {
                    (false, exp_text)
                };
                if exp_digits.is_empty() || !exp_digits.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(Error::new(
                        ERR_TRUNCATED_WRONG_VALUE,
                        format!("invalid decimal {s}"),
                    ));
                }
                let magnitude: i64 = exp_digits.parse().map_err(|_| {
                    Error::new(ERR_TRUNCATED_WRONG_VALUE, format!("invalid decimal {s}"))
                })?;
                (mantissa, if exp_negative { -magnitude } else { magnitude })
            }
            None => (rest, 0),
        };
        if !rest.chars().all(|c| c.is_ascii_digit() || c == '.')
            || rest.chars().filter(|c| *c == '.').count() > 1
            || rest.is_empty()
        {
            return Err(Error::new(
                ERR_TRUNCATED_WRONG_VALUE,
                format!("invalid decimal {s}"),
            ));
        }
        // TiDB drops leading integer zeros when it builds a decimal literal
        // (`000003.000000` prints `3.000000`); the fractional scale is kept.
        let (int_part, frac_part) = match rest.split_once('.') {
            Some((int_part, frac)) => (int_part, Some(frac)),
            None => (rest, None),
        };
        let int_part = int_part.trim_start_matches('0');
        let int_part = if int_part.is_empty() { "0" } else { int_part };
        let digits = if exponent == 0 {
            match frac_part {
                Some(frac) => format!("{int_part}.{frac}"),
                None => int_part.to_string(),
            }
        } else {
            // `scale` is the number of fractional digits after the shift; a
            // negative scale means the value gained trailing integer zeros.
            let frac = frac_part.unwrap_or("");
            let scale = frac.len() as i64 - exponent;
            if scale.unsigned_abs() > MAX_DECIMAL_EXPANSION {
                return Err(Error::new(
                    ERR_TRUNCATED_WRONG_VALUE,
                    format!("decimal exponent out of range in {s}"),
                ));
            }
            // Concatenate the mantissa digits and strip leading zeros; the
            // scale (not the digit count) fixes the decimal point.
            let mut combined: String = format!("{int_part}{frac}");
            let trimmed = combined.trim_start_matches('0');
            combined = if trimmed.is_empty() {
                "0".to_string()
            } else {
                trimmed.to_string()
            };
            if scale <= 0 {
                combined.push_str(&"0".repeat((-scale) as usize));
                combined
            } else {
                let scale = scale as usize;
                if combined.len() <= scale {
                    combined.insert_str(0, &"0".repeat(scale - combined.len() + 1));
                }
                let split = combined.len() - scale;
                format!("{}.{}", &combined[..split], &combined[split..])
            }
        };
        let is_zero = digits.bytes().all(|b| b == b'0' || b == b'.');
        Ok(Self {
            negative: negative && !is_zero,
            digits,
            result_frac: None,
        })
    }

    /// Unary minus on the decimal value (zero stays unsigned zero).
    pub fn is_negative(&self) -> bool {
        self.negative
    }

    pub fn negated(&self) -> Self {
        let mut out = self.clone();
        if out.digits != "0" && out.digits != "0.0" {
            out.negative = !out.negative;
        }
        out
    }

    pub fn to_i64(&self) -> Result<i64> {
        let int_part = self.digits.split('.').next().unwrap_or("0");
        let v: i64 = int_part
            .parse()
            .map_err(|_| Error::new(ERR_TRUNCATED_WRONG_VALUE, "decimal overflow"))?;
        Ok(if self.negative { -v } else { v })
    }

    pub fn to_f64(&self) -> Result<f64> {
        let v: f64 = self
            .digits
            .parse()
            .map_err(|_| Error::new(ERR_TRUNCATED_WRONG_VALUE, "invalid decimal"))?;
        Ok(if self.negative { -v } else { v })
    }

    /// Round/pad fractional digits to `scale` (TiDB `MyDecimal.Round`).
    pub fn with_frac(&self, scale: i32) -> Self {
        if scale < 0 {
            return self.clone();
        }
        let scale = scale as usize;
        let (int_part, mut frac) = match self.digits.split_once('.') {
            Some((i, f)) => (i.to_string(), f.to_string()),
            None => (self.digits.clone(), String::new()),
        };
        if frac.len() < scale {
            frac.push_str(&"0".repeat(scale - frac.len()));
        }
        // Reducing the scale rounds (MySQL `MyDecimal.Round`, half away from
        // zero): `cast(999.99 as decimal(5,1))` is `1000.0`.
        let mut round_up = frac.as_bytes().get(scale).is_some_and(|b| *b >= b'5');
        let mut whole: Vec<u8> = int_part.bytes().chain(frac.bytes().take(scale)).collect();
        if round_up {
            let mut index = whole.len();
            while index > 0 {
                index -= 1;
                if whole[index] == b'9' {
                    whole[index] = b'0';
                } else {
                    whole[index] += 1;
                    round_up = false;
                    break;
                }
            }
            if round_up {
                whole.insert(0, b'1');
            }
        }
        let int_len = whole.len().saturating_sub(scale);
        let mut int_out = String::from_utf8_lossy(&whole[..int_len]).into_owned();
        while int_out.len() > 1 && int_out.starts_with('0') {
            int_out.remove(0);
        }
        if int_out.is_empty() {
            int_out.push('0');
        }
        let digits = if scale == 0 {
            int_out
        } else if int_len == whole.len() {
            // No fractional digits survived (e.g. the value was an integer).
            format!("{int_out}.{}", "0".repeat(scale))
        } else {
            format!("{int_out}.{}", String::from_utf8_lossy(&whole[int_len..]))
        };
        Self {
            negative: self.negative,
            digits,
            result_frac: Some(scale.min(MAX_DECIMAL_SCALE) as u8),
        }
    }

    /// Saturate to `DECIMAL(precision, scale)`: an integer part wider than
    /// `precision - scale` becomes all nines (TiDB `MyDecimal.Round` overflow
    /// path), preserving the sign and the fractional scale.
    pub fn clamped(&self, precision: i32, scale: i32) -> Self {
        if precision <= 0 || scale < 0 {
            return self.clone();
        }
        let int_limit = (precision - scale).max(0) as usize;
        let int_digits = self
            .digits
            .split('.')
            .next()
            .unwrap_or("")
            .trim_start_matches('0')
            .len();
        if int_digits <= int_limit {
            return self.clone();
        }
        let mut text = String::new();
        if self.negative {
            text.push('-');
        }
        text.push_str(&"9".repeat(int_limit));
        if scale > 0 {
            text.push('.');
            text.push_str(&"9".repeat(scale as usize));
        }
        Self::parse(&text)
            .unwrap_or_else(|_| Self::from_i64(0))
            .set_result_frac(scale)
    }

    /// Memcomparable integer encoding of the decimal's integer value.
    pub fn encode_int_cmp(&self) -> Result<i64> {
        self.to_i64()
    }

    /// MySQL `MyDecimal::toBin` body — the payload written after the
    /// `decimalFlag` / precision / scale header. Digits are grouped base
    /// `10^9`, the leading and trailing groups use the minimal number of
    /// bytes, negative values are stored as the ones' complement, and the
    /// first byte has its high bit flipped so memcomparable order matches
    /// numeric order (TiDB `WriteBin`, `mydecimal.go`).
    pub fn encode_bin(&self, precision: usize, scale: usize) -> Result<Vec<u8>> {
        if precision > 65 || scale > 30 || scale > precision {
            return Err(Error::new(ERR_TRUNCATED_WRONG_VALUE, "bad decimal spec"));
        }
        let intg = precision - scale;
        let words_int = intg / 9;
        let dig_int = intg - words_int * 9;
        let words_frac = scale / 9;
        let dig_frac = scale - words_frac * 9;

        let bad = |m: &str| Error::new(ERR_TRUNCATED_WRONG_VALUE, m.to_string());
        let (mut i_str, mut f_str) = match self.digits.split_once('.') {
            Some((i, f)) => (i.to_string(), f.to_string()),
            None => (self.digits.clone(), String::new()),
        };
        i_str = i_str.trim_start_matches('0').to_string();
        if i_str.len() > intg {
            return Err(bad("decimal out of range"));
        }
        // Pad the integer part on the left and the fraction on the right so
        // every group can be read by a fixed offset.
        i_str = format!("{:0>width$}", i_str, width = intg);
        f_str.truncate(scale);
        // TiDB `decimal2bin` zero-pads the fraction, so an integer-valued
        // decimal must yield all-`0` digits, not spaces.
        f_str = format!("{:0<width$}", f_str, width = scale);

        let group = |s: &str| -> Result<u32> {
            s.parse::<u32>()
                .map_err(|_| bad("decimal digit group overflow"))
        };
        let mut words: Vec<u32> = Vec::with_capacity(words_int + words_frac + 2);
        let mut off = 0;
        if dig_int > 0 {
            words.push(group(&i_str[off..off + dig_int])?);
            off += dig_int;
        }
        for _ in 0..words_int {
            words.push(group(&i_str[off..off + 9])?);
            off += 9;
        }
        off = 0;
        for _ in 0..words_frac {
            words.push(group(&f_str[off..off + 9])?);
            off += 9;
        }
        if dig_frac > 0 {
            words.push(group(&f_str[off..off + dig_frac])?);
        }

        // `dig2bytes[n]`: bytes needed to hold an `n`-digit group.
        const DIG2BYTES: [usize; 10] = [0, 1, 1, 2, 2, 3, 3, 4, 4, 4];
        let mut out = Vec::with_capacity(3 + words.len() * 4);
        let mut w = 0usize;
        let push_group = |out: &mut Vec<u8>, value: u32, nbytes: usize| {
            let x = if self.negative { !value } else { value };
            for i in (0..nbytes).rev() {
                out.push(((x >> (8 * i)) & 0xff) as u8);
            }
        };
        if dig_int > 0 {
            let v = words[w] % POWERS10[dig_int];
            push_group(&mut out, v, DIG2BYTES[dig_int]);
            w += 1;
        }
        for _ in 0..words_int {
            push_group(&mut out, words[w], 4);
            w += 1;
        }
        for _ in 0..words_frac {
            push_group(&mut out, words[w], 4);
            w += 1;
        }
        if dig_frac > 0 {
            // The trailing group was parsed from exactly `dig_frac` digits, so
            // it already holds the value TiDB extracts with `word / powers10`.
            push_group(&mut out, words[w], DIG2BYTES[dig_frac]);
        }
        if let Some(first) = out.first_mut() {
            *first ^= 0x80;
        }
        Ok(out)
    }

    /// Inverse of [`MyDecimal::encode_bin`] / TiDB `MyDecimal.FromBin`.
    ///
    /// `bin` starts at the payload after the TiDB `decimalFlag` header
    /// (`precision` and `scale` already read). Returns the number of payload
    /// bytes consumed and the decoded value.
    pub fn decode_bin(bin: &[u8], precision: usize, scale: usize) -> Result<(usize, Self)> {
        if precision == 0 || precision > 65 || scale > 30 || scale > precision {
            return Err(Error::new(ERR_TRUNCATED_WRONG_VALUE, "bad decimal spec"));
        }
        const DIG2BYTES: [usize; 10] = [0, 1, 1, 2, 2, 3, 3, 4, 4, 4];
        let intg = precision - scale;
        let words_int = intg / 9;
        let dig_int = intg - words_int * 9;
        let words_frac = scale / 9;
        let dig_frac = scale - words_frac * 9;
        let bin_size = words_int * 4 + DIG2BYTES[dig_int] + words_frac * 4 + DIG2BYTES[dig_frac];
        if bin.len() < bin_size || bin_size == 0 {
            return Err(Error::new(
                ERR_TRUNCATED_WRONG_VALUE,
                "insufficient bytes to decode decimal",
            ));
        }
        let mut work = bin[..bin_size].to_vec();
        // TiDB flips the high bit of the first byte so the binary form sorts
        // in numeric order; undo it before rebuilding the base-1e9 groups.
        let mask = if work[0] & 0x80 == 0 { u32::MAX } else { 0 };
        work[0] ^= 0x80;
        let negative = mask != 0;
        let mut idx = 0usize;
        let read = |idx: &mut usize, n: usize| -> u32 {
            // TiDB's `readWord` sign-extends fewer-than-4-byte groups into
            // `int32`; the negative-mask XOR relies on those high one bits.
            let mut v = if work[*idx] & 0x80 != 0 { u32::MAX } else { 0 };
            for b in &work[*idx..*idx + n] {
                v = (v << 8) | u32::from(*b);
            }
            *idx += n;
            v
        };
        let bad = |m: &str| Error::new(ERR_TRUNCATED_WRONG_VALUE, m.to_string());
        let mut int_str = String::new();
        if dig_int > 0 {
            let v = read(&mut idx, DIG2BYTES[dig_int]) ^ mask;
            if v >= POWERS10[dig_int] {
                return Err(bad("decimal leading group out of range"));
            }
            int_str.push_str(&format!("{:0>width$}", v, width = dig_int));
        }
        for _ in 0..words_int {
            let v = read(&mut idx, 4) ^ mask;
            if v >= 1_000_000_000 {
                return Err(bad("decimal word out of range"));
            }
            int_str.push_str(&format!("{v:09}"));
        }
        let mut frac_str = String::new();
        for _ in 0..words_frac {
            let v = read(&mut idx, 4) ^ mask;
            if v >= 1_000_000_000 {
                return Err(bad("decimal word out of range"));
            }
            frac_str.push_str(&format!("{v:09}"));
        }
        if dig_frac > 0 {
            let v = read(&mut idx, DIG2BYTES[dig_frac]) ^ mask;
            if v >= POWERS10[dig_frac] {
                return Err(bad("decimal trailing group out of range"));
            }
            frac_str.push_str(&format!("{:0>width$}", v, width = dig_frac));
        }
        let int_trimmed = int_str.trim_start_matches('0');
        let int_trimmed = if int_trimmed.is_empty() {
            "0"
        } else {
            int_trimmed
        };
        let is_zero = int_trimmed == "0" && frac_str.bytes().all(|b| b == b'0');
        let digits = if scale == 0 {
            int_trimmed.to_string()
        } else {
            format!("{int_trimmed}.{frac_str}")
        };
        let value = Self {
            negative: negative && !is_zero,
            digits,
            result_frac: Some(scale as u8),
        };
        Ok((bin_size, value))
    }

    /// Exact decimal `+` / `-` (MySQL `DecimalAdd` / `DecimalSub`): the result
    /// keeps the wider operand scale, so `1.10 + 2` is `3.10`.
    pub fn checked_add(&self, other: &Self, subtract: bool) -> Self {
        let (int1, frac1) = self.int_frac();
        let (int2, frac2) = other.int_frac();
        let scale = frac1.len().max(frac2.len());
        let a = format!("{int1}{frac1:0<scale$}", scale = scale);
        let b = format!("{int2}{frac2:0<scale$}", scale = scale);
        let b_negative = other.negative != subtract;
        let cmp = ucmp(&a, &b);
        let (negative, magnitude) = match (self.negative, b_negative) {
            (false, false) => (false, uadd(&a, &b)),
            (true, true) => (true, uadd(&a, &b)),
            (false, true) => match cmp {
                Ordering::Less => (true, usub(&b, &a)),
                _ => (false, usub(&a, &b)),
            },
            (true, false) => match cmp {
                Ordering::Less => (false, usub(&b, &a)),
                _ => (true, usub(&a, &b)),
            },
        };
        let result = Self::from_unscaled(negative, &magnitude, scale);
        result.set_result_frac(self.result_frac().max(other.result_frac()))
    }

    /// Exact decimal `*` (MySQL `DecimalMul`). The product keeps `s1 + s2`
    /// fractional digits, capped at MySQL's maximum scale of 30 (rounded).
    pub fn checked_mul(&self, other: &Self) -> Self {
        let (int1, frac1) = self.int_frac();
        let (int2, frac2) = other.int_frac();
        let a = format!("{int1}{frac1}");
        let b = format!("{int2}{frac2}");
        let product = umul(&a, &b);
        let scale = frac1.len() + frac2.len();
        let result = Self::from_unscaled(self.negative != other.negative, &product, scale)
            .with_frac((scale.min(MAX_DECIMAL_SCALE)) as i32);
        result.set_result_frac(
            (self.result_frac() + other.result_frac()).min(MAX_DECIMAL_SCALE as i32),
        )
    }

    /// Decimal `/` (MySQL `DecimalDiv`). TiDB computes the quotient with
    /// whole 9-digit words of fraction (`doDivMod` rounds `fracIncr` up to
    /// word boundaries), then rounds the quotient to `resultFrac`
    /// (`digitsFrac(divisor) + frac_incr`) *for display only*. The extra
    /// digits are kept: `54 / 28` is `1.928571428` internally and prints
    /// `1.9286`, so comparing it with a `DECIMAL(7,4)` is never equal.
    pub fn checked_div(&self, other: &Self, frac_incr: usize) -> Option<Self> {
        if other.digits.chars().all(|c| c == '0' || c == '.') {
            return None;
        }
        let (int1, frac1) = self.int_frac();
        let (int2, frac2) = other.int_frac();
        let words = |n: usize| n.div_ceil(9).max(1) * 9;
        let frac1_words = words(frac1.len());
        let frac2_words = words(frac2.len());
        let incr = frac_incr
            .saturating_sub(frac1_words - frac1.len())
            .saturating_sub(frac2_words - frac2.len());
        // TiDB's word buffer holds at most 81 digits of fraction.
        let scale = words(frac1_words + frac2_words + incr).min(81);
        // a / b = (A * 10^(s2 + scale)) / (B * 10^s1), with A/B the literal
        // digit strings. The quotient is truncated, as in `doDivMod`.
        let mut num = format!("{int1}{frac1}");
        num.push_str(&"0".repeat(frac2.len() + scale));
        let mut den = format!("{int2}{frac2}");
        den.push_str(&"0".repeat(frac1.len()));
        let (quotient, _) = udivmod(&num, &den);
        let result = Self::from_unscaled(self.negative != other.negative, &quotient, scale);
        Some(
            result.set_result_frac(
                (self.result_frac() + frac_incr as i32).min(MAX_DECIMAL_SCALE as i32),
            ),
        )
    }

    /// Decimal remainder (MySQL `DecimalMod`): the result keeps the wider
    /// operand scale and the sign of the dividend (`2.4 MOD 1.1` is `0.2`,
    /// `13 MOD 0.01` is `0.00`).
    pub fn checked_rem(&self, other: &Self) -> Option<Self> {
        if other.digits.chars().all(|c| c == '0' || c == '.') {
            return None;
        }
        let (int1, frac1) = self.int_frac();
        let (int2, frac2) = other.int_frac();
        let scale = frac1.len().max(frac2.len());
        let a = format!("{int1}{frac1:0<scale$}");
        let b = format!("{int2}{frac2:0<scale$}");
        let (_, rem) = udivmod(&a, &b);
        let result = Self::from_unscaled(self.negative, &rem, scale);
        Some(result.set_result_frac(scale as i32))
    }

    fn int_frac(&self) -> (String, String) {
        match self.digits.split_once('.') {
            Some((int, frac)) => (int.to_string(), frac.to_string()),
            None => (self.digits.clone(), String::new()),
        }
    }

    /// Build a decimal from an unscaled digit string and its implied scale.
    fn from_unscaled(negative: bool, digits: &str, scale: usize) -> Self {
        let digits = strip_leading_zeros(digits);
        let text = if scale == 0 {
            digits
        } else if digits.len() > scale {
            let split = digits.len() - scale;
            format!("{}.{}", &digits[..split], &digits[split..])
        } else {
            format!("0.{}{}", "0".repeat(scale - digits.len()), digits)
        };
        let mut value = Self::parse(&text).unwrap_or_else(|_| Self::from_i64(0));
        let is_zero = value.digits.bytes().all(|b| b == b'0' || b == b'.');
        value.negative = negative && !is_zero;
        value
    }

    /// Override the display scale without clamping it to [`MAX_DECIMAL_SCALE`].
    ///
    /// TiDB's aggregate result types carry a scale from type inference rather
    /// than from the runtime value: `avg(nullif(<decimal>, <double>))` is
    /// `decimal(52, 34)`, so the value prints 34 fractional digits even though
    /// MySQL `DECIMAL` stops at 30.
    pub fn with_display_scale(mut self, scale: i32) -> Self {
        self.result_frac = Some(u8::try_from(scale.max(0)).unwrap_or(u8::MAX));
        self
    }

    /// Number of fractional digits in the literal (`1.500` → 3).
    pub fn frac_digits(&self) -> i32 {
        self.digits
            .split_once('.')
            .map(|(_, frac)| frac.len() as i32)
            .unwrap_or(0)
    }

    /// Number of digits in the integer part (ignoring leading zeros).
    pub fn integer_digits(&self) -> usize {
        let int_part = self
            .digits
            .split_once('.')
            .map(|(int, _)| int)
            .unwrap_or(&self.digits);
        let trimmed = int_part.trim_start_matches('0');
        if trimmed.is_empty() { 0 } else { trimmed.len() }
    }
}

impl Display for MyDecimal {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        // TiDB `MyDecimal.String` rounds to `resultFrac`: the stored digits may
        // carry more precision than the declared result scale.
        let text = match self.result_frac {
            Some(scale) if scale as i32 != self.frac_digits() => {
                self.with_frac(i32::from(scale)).digits
            }
            _ => self.digits.clone(),
        };
        if self.negative {
            write!(f, "-{text}")
        } else {
            write!(f, "{text}")
        }
    }
}

impl PartialEq for MyDecimal {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for MyDecimal {}

impl PartialOrd for MyDecimal {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for MyDecimal {
    fn cmp(&self, other: &Self) -> Ordering {
        // Compare digit strings: `DECIMAL(65,2)` values past 2^53 (`±92233…`)
        // are distinct but equal as `f64`. Comparisons use the unrounded
        // digits, matching TiDB's decimal word buffer.
        let (self_neg, a) = split_decimal_sign(&self.raw_text());
        let (other_neg, b) = split_decimal_sign(&other.raw_text());
        match (self_neg, other_neg) {
            (false, true) => Ordering::Greater,
            (true, false) => Ordering::Less,
            (false, false) => decimal_abs_cmp(&a, &b),
            (true, true) => decimal_abs_cmp(&a, &b).reverse(),
        }
    }
}

/// `("-12.30")` → `(true, "12.30")`.
fn split_decimal_sign(text: &str) -> (bool, String) {
    match text.strip_prefix('-') {
        Some(rest) => (true, rest.to_string()),
        None => (false, text.trim_start_matches('+').to_string()),
    }
}

/// Magnitude comparison of `"12.30"` forms: integer digit runs first, then the
/// fractions zero-padded to a common width.
fn decimal_abs_cmp(a: &str, b: &str) -> Ordering {
    let (a_int, a_frac) = a.split_once('.').unwrap_or((a, ""));
    let (b_int, b_frac) = b.split_once('.').unwrap_or((b, ""));
    ucmp(a_int, b_int).then_with(|| {
        let width = a_frac.len().max(b_frac.len());
        let a_frac = format!("{a_frac:0<width$}");
        let b_frac = format!("{b_frac:0<width$}");
        a_frac.cmp(&b_frac)
    })
}

/// MySQL's maximum `DECIMAL` scale.
pub const MAX_DECIMAL_SCALE: usize = 30;

/// Largest scientific-notation shift `parse` expands. MySQL's `DECIMAL`
/// carries at most 65 digits, so anything wider is an overflow anyway; the
/// bound keeps a hostile exponent from allocating unbounded strings.
const MAX_DECIMAL_EXPANSION: u64 = 1024;

fn strip_leading_zeros(s: &str) -> String {
    let trimmed = s.trim_start_matches('0');
    if trimmed.is_empty() {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Compare two unsigned integer digit strings (no sign, leading zeros ok).
fn ucmp(a: &str, b: &str) -> Ordering {
    let a = strip_leading_zeros(a);
    let b = strip_leading_zeros(b);
    a.len().cmp(&b.len()).then_with(|| a.cmp(&b))
}

/// Schoolbook addition of two unsigned integer digit strings.
fn uadd(a: &str, b: &str) -> String {
    let a: Vec<u8> = a.bytes().rev().map(|c| c - b'0').collect();
    let b: Vec<u8> = b.bytes().rev().map(|c| c - b'0').collect();
    let mut out = Vec::with_capacity(a.len().max(b.len()) + 1);
    let mut carry = 0u8;
    for i in 0..a.len().max(b.len()) {
        let sum = a.get(i).copied().unwrap_or(0) + b.get(i).copied().unwrap_or(0) + carry;
        out.push(sum % 10);
        carry = sum / 10;
    }
    if carry > 0 {
        out.push(carry);
    }
    let text: String = out.iter().rev().map(|d| (d + b'0') as char).collect();
    strip_leading_zeros(&text)
}

/// `a - b` for unsigned digit strings with `a >= b`.
fn usub(a: &str, b: &str) -> String {
    let a: Vec<u8> = a.bytes().rev().map(|c| c - b'0').collect();
    let b: Vec<u8> = b.bytes().rev().map(|c| c - b'0').collect();
    let mut out = Vec::with_capacity(a.len());
    let mut borrow = 0i8;
    for (i, digit) in a.iter().enumerate() {
        let mut diff = *digit as i8 - borrow - b.get(i).copied().unwrap_or(0) as i8;
        borrow = 0;
        if diff < 0 {
            diff += 10;
            borrow = 1;
        }
        out.push(diff as u8);
    }
    let text: String = out.iter().rev().map(|d| (d + b'0') as char).collect();
    strip_leading_zeros(&text)
}

/// Schoolbook multiplication of two unsigned integer digit strings.
fn umul(a: &str, b: &str) -> String {
    let a: Vec<u32> = a.bytes().map(|c| u32::from(c - b'0')).collect();
    let b: Vec<u32> = b.bytes().map(|c| u32::from(c - b'0')).collect();
    if a.iter().all(|d| *d == 0) || b.iter().all(|d| *d == 0) {
        return "0".to_string();
    }
    let mut out = vec![0u32; a.len() + b.len()];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            let pos = i + j + 1;
            let cur = out[pos] + a[i] * b[j];
            out[pos] = cur % 10;
            out[pos - 1] += cur / 10;
        }
    }
    let text: String = out
        .iter()
        .map(|d| (d + u32::from(b'0')) as u8 as char)
        .collect();
    strip_leading_zeros(&text)
}

/// Long division `(quotient, remainder)` of unsigned digit strings.
fn udivmod(a: &str, b: &str) -> (String, String) {
    let a = strip_leading_zeros(a);
    let b = strip_leading_zeros(b);
    if ucmp(&a, &b) == Ordering::Less {
        return ("0".to_string(), a);
    }
    let mut quotient = String::new();
    let mut remainder = String::from("0");
    for digit in a.chars() {
        remainder.push(digit);
        remainder = strip_leading_zeros(&remainder);
        let mut count = 0u8;
        while ucmp(&remainder, &b) != Ordering::Less {
            remainder = usub(&remainder, &b);
            count += 1;
        }
        quotient.push((b'0' + count) as char);
    }
    (strip_leading_zeros(&quotient), remainder)
}

#[cfg(test)]
mod arith_tests {
    use super::*;

    fn d(text: &str) -> MyDecimal {
        MyDecimal::parse(text).unwrap()
    }

    #[test]
    fn exact_add_sub_keep_scale() {
        assert_eq!(d("1.10").checked_add(&d("2"), false).to_string(), "3.10");
        assert_eq!(d("1").checked_add(&d("2.5"), false).to_string(), "3.5");
        assert_eq!(d("1.5").checked_add(&d("2.5"), true).to_string(), "-1.0");
        assert_eq!(d("2.5").checked_add(&d("1.5"), true).to_string(), "1.0");
        assert_eq!(d("-1.5").checked_add(&d("1.5"), false).to_string(), "0.0");
    }

    #[test]
    fn exact_mul_caps_scale_at_30() {
        assert_eq!(d("1.5").checked_mul(&d("2")).to_string(), "3.0");
        let big = d("2.00000000000000000000000000000001")
            .checked_mul(&d("1.000000000000000000000000000000000000000000002"));
        assert_eq!(big.to_string(), "2.000000000000000000000000000000");
        let p = d("0.5999991229316").checked_mul(&d("0.918755041726043"));
        assert_eq!(p.with_frac(17).to_string(), "0.55125221922461136");
    }

    #[test]
    fn scientific_notation_shifts_scale() {
        assert_eq!(d("1e2").to_string(), "100");
        assert_eq!(d("1.5e2").to_string(), "150");
        assert_eq!(d("1.5e-3").to_string(), "0.0015");
        assert_eq!(d("1.50e1").to_string(), "15.0");
        assert_eq!(d("-2.5e1").to_string(), "-25");
        assert_eq!(d("0.5e1").to_string(), "5");
        assert_eq!(d("0e-3").to_string(), "0.000");
        assert_eq!(d("1E2").to_string(), "100");
    }

    #[test]
    fn bin_codec_roundtrip_matches_tidb_layout() {
        for (text, precision, scale) in [
            ("0.00", 2, 2),
            ("0.12", 2, 2),
            ("-0.12", 2, 2),
            ("100", 3, 0),
            ("-100", 3, 0),
            ("1234567890.1234", 14, 4),
            ("-1234567890.1234", 14, 4),
            ("99999999999999999999999999999999999999.999999999", 47, 9),
        ] {
            let expected = MyDecimal::parse(text).unwrap().with_frac(scale as i32);
            let encoded = expected.encode_bin(precision, scale).unwrap();
            let (used, decoded) = MyDecimal::decode_bin(&encoded, precision, scale).unwrap();
            assert_eq!(used, encoded.len(), "{text}");
            assert_eq!(decoded.to_string(), expected.to_string(), "{text}");
            assert_eq!(decoded.result_frac(), scale as i32, "{text}");
        }
        let encoded = d("-1234567890.1234").encode_bin(14, 4).unwrap();
        assert!(MyDecimal::decode_bin(&encoded, 14, 4).is_ok());
        assert!(MyDecimal::decode_bin(&encoded[..2], 14, 4).is_err());
        assert!(MyDecimal::decode_bin(&encoded, 0, 0).is_err());
    }

    #[test]
    fn exact_div_uses_frac_increment() {
        assert_eq!(
            d("1").checked_div(&d("3"), 4).unwrap().to_string(),
            "0.3333"
        );
        let one = format!("1.{}", "0".repeat(30));
        let three = format!("3.{}", "0".repeat(30));
        assert_eq!(
            d(&one).checked_div(&d(&three), 4).unwrap().to_string(),
            format!("0.{}", "3".repeat(30))
        );
        assert!(d("1").checked_div(&d("0"), 4).is_none());
    }
}
