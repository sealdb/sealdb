use crate::field_type::{EvalType, FieldType};
use crate::mydecimal::MyDecimal;
use crate::time::Time;
use sealdb_errno::{ERR_DATA_OUT_OF_RANGE, ERR_TRUNCATED_WRONG_VALUE, Error, Result};

#[derive(Clone, Debug, PartialEq)]
pub enum Datum {
    Null,
    I64(i64),
    /// SQL boolean result (`TRUE`/`FALSE`) or a boolean literal. Kept apart
    /// from `I64` so JSON conversion emits `true`/`false`; numeric/string
    /// operations see it as 1/0.
    Bool(bool),
    U64(u64),
    F64(f64),
    Bytes(Vec<u8>),
    /// `BIT(n)` value: fixed-width big-endian bytes. Distinct from `Bytes` so
    /// numeric comparisons/functions treat it as an unsigned integer while
    /// `SELECT` prints the raw padded bytes (TiDB binary representation).
    Bit(Vec<u8>),
    /// `YEAR` value: TiDB stores the year number but the text protocol prints
    /// it zero-padded to four digits (`0000`, `2001`). Distinct from `I64` so
    /// `SELECT` renders the padded form while numeric comparisons/arithmetic
    /// use the plain integer.
    Year(i64),
    Decimal(MyDecimal),
    Time(Time),
    /// `ENUM`/`SET` value: `(label, number)`. TiDB stores the member index
    /// (enum) / bitmask (set) and keeps the label for display: numeric
    /// comparisons use `number`, string comparisons use `label`.
    Enum(EnumValue),
}

#[derive(Clone, Debug, PartialEq)]
pub struct EnumValue {
    pub label: Vec<u8>,
    pub number: u64,
}

impl EnumValue {
    pub fn new(label: Vec<u8>, number: u64) -> Self {
        Self { label, number }
    }
}

/// Go/TiDB's shortest round-trip rendering of a float64 (`strconv.FormatFloat(v,
/// 'g', -1, 64)` as used by `%v`). Rust's `to_string` also rounds to the
/// shortest form but breaks exact ties away from zero where Ryu/Go breaks them
/// to even, so long float64 expansions can differ in the last digit
/// (`-111.11111450195312` vs `...13`).
pub fn shortest_f64(v: f64) -> String {
    if !v.is_finite() {
        return v.to_string();
    }
    if v == 0.0 {
        return if v.is_sign_negative() {
            "-0".to_string()
        } else {
            "0".to_string()
        };
    }
    for prec in 14..=16usize {
        if let Some(text) = scientific_to_plain(prec, v)
            && text
                .parse::<f64>()
                .map(|parsed| parsed == v)
                .unwrap_or(false)
        {
            return text;
        }
    }
    v.to_string()
}

/// Formats `v` with `prec + 1` significant digits (correctly rounded, ties to
/// even, which `core::fmt` guarantees) and expands the scientific notation.
fn scientific_to_plain(prec: usize, v: f64) -> Option<String> {
    let formatted = format!("{:.*e}", prec, v);
    let (mantissa, exponent) = formatted.split_once('e')?;
    let exponent: i32 = exponent.parse().ok()?;
    let negative = mantissa.starts_with('-');
    let digits: String = mantissa.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    let point = 1 + exponent;
    if point <= 0 {
        out.push_str("0.");
        for _ in 0..(-point) {
            out.push('0');
        }
        out.push_str(&digits);
    } else if (point as usize) >= digits.len() {
        out.push_str(&digits);
        for _ in 0..(point as usize - digits.len()) {
            out.push('0');
        }
    } else {
        out.push_str(&digits[..point as usize]);
        out.push('.');
        out.push_str(&digits[point as usize..]);
    }
    if out.contains('.') {
        while out.ends_with('0') {
            out.pop();
        }
        if out.ends_with('.') {
            out.pop();
        }
    }
    Some(out)
}

/// Expands scientific notation (`3.4028234663852886e38`) into plain decimal
/// text, preserving the digits shown in the mantissa (`MySQL` casts a DOUBLE
/// to DECIMAL from its textual form, not its exact binary value).
fn expand_scientific_notation(text: &str) -> Option<String> {
    let (mantissa, exponent) = text.split_once(['e', 'E'])?;
    let exponent: i32 = exponent.parse().ok()?;
    let negative = mantissa.starts_with('-');
    let digits: String = mantissa.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    let int_len = mantissa
        .trim_start_matches(['+', '-'])
        .split('.')
        .next()
        .map(|s| s.len() as i32)
        .unwrap_or(1);
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    let point = int_len + exponent;
    if point <= 0 {
        out.push_str("0.");
        for _ in 0..(-point) {
            out.push('0');
        }
        out.push_str(&digits);
    } else if (point as usize) >= digits.len() {
        out.push_str(&digits);
        for _ in 0..(point as usize - digits.len()) {
            out.push('0');
        }
    } else {
        out.push_str(&digits[..point as usize]);
        out.push('.');
        out.push_str(&digits[point as usize..]);
    }
    Some(out)
}

/// The leading integer literal of `text` (`"-12abc"` → `"-12"`), or `None`
/// when the numeric prefix carries a fraction or an exponent ("1.5", "1e3").
///
/// An integer comparison must use this instead of [`mysql_numeric_prefix`]:
/// the `f64` round trip turns `9941971237863475` into `9941971237863476`, so
/// `bigint_col = '9941971237863475'` would seek the wrong key.
pub fn mysql_integral_prefix(text: &str) -> Option<&str> {
    let text = text.trim_start();
    let bytes = text.as_bytes();
    let mut end = 0;
    if end < bytes.len() && (bytes[end] == b'+' || bytes[end] == b'-') {
        end += 1;
    }
    let digits_start = end;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end == digits_start {
        return None;
    }
    // A fraction (`1.5`) or an exponent (`1e3`) is not an integer literal.
    if end < bytes.len() && (bytes[end] == b'.' || bytes[end] == b'e' || bytes[end] == b'E') {
        return None;
    }
    Some(&text[..end])
}

/// MySQL's string-to-number conversion: the longest leading numeric prefix.
pub fn mysql_numeric_prefix(text: &str) -> f64 {
    let text = text.trim_start();
    let bytes = text.as_bytes();
    let mut end = 0;
    if end < bytes.len() && (bytes[end] == b'+' || bytes[end] == b'-') {
        end += 1;
    }
    let mut seen_digit = false;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
        seen_digit = true;
    }
    if end < bytes.len() && bytes[end] == b'.' {
        let mut probe = end + 1;
        while probe < bytes.len() && bytes[probe].is_ascii_digit() {
            probe += 1;
        }
        // A trailing dot without digits is not part of the numeric prefix
        // (`"-2.+2"` is -2, like MySQL's leading-integer coercion).
        if probe > end + 1 {
            end = probe;
        }
    }
    if seen_digit && end < bytes.len() && (bytes[end] == b'e' || bytes[end] == b'E') {
        let mut probe = end + 1;
        if probe < bytes.len() && (bytes[probe] == b'+' || bytes[probe] == b'-') {
            probe += 1;
        }
        let mut exponent = false;
        while probe < bytes.len() && bytes[probe].is_ascii_digit() {
            probe += 1;
            exponent = true;
        }
        if exponent {
            end = probe;
        }
    }
    if !seen_digit {
        return 0.0;
    }
    text[..end].parse().unwrap_or(0.0)
}

fn is_numeric_datum(datum: &Datum) -> bool {
    matches!(
        datum,
        Datum::I64(_)
            | Datum::Bool(_)
            | Datum::U64(_)
            | Datum::F64(_)
            | Datum::Year(_)
            | Datum::Decimal(_)
    )
}

impl Datum {
    pub fn is_null(&self) -> bool {
        matches!(self, Datum::Null)
    }

    pub fn as_i64(&self) -> Result<i64> {
        match self {
            Datum::Null => Ok(0),
            Datum::I64(v) => Ok(*v),
            Datum::Bool(v) => Ok(i64::from(*v)),
            Datum::Year(v) => Ok(*v),
            Datum::U64(v) if *v <= i64::MAX as u64 => Ok(*v as i64),
            Datum::U64(_) => Err(Error::new(
                ERR_DATA_OUT_OF_RANGE,
                "BIGINT UNSIGNED overflow",
            )),
            Datum::F64(v) => Ok(*v as i64),
            Datum::Bytes(b) => parse_i64(b),
            Datum::Bit(b) => {
                let v = bit_as_u64(b);
                if v <= i64::MAX as u64 {
                    Ok(v as i64)
                } else {
                    Err(Error::new(ERR_DATA_OUT_OF_RANGE, "BIGINT overflow"))
                }
            }
            Datum::Decimal(d) => d.to_i64(),
            // MySQL numeric value: `HHMMSS` for TIME, `YYYYMMDDHHMMSS` for
            // DATE/DATETIME (`types.Datum.GetInt64` on KindMysqlTime).
            Datum::Time(t) => Ok(t.to_number()),
            Datum::Enum(e) => Ok(e.number as i64),
        }
    }

    pub fn as_f64(&self) -> Result<f64> {
        match self {
            Datum::Null => Ok(0.0),
            Datum::I64(v) => Ok(*v as f64),
            Datum::Bool(v) => Ok(if *v { 1.0 } else { 0.0 }),
            Datum::Year(v) => Ok(*v as f64),
            Datum::U64(v) => Ok(*v as f64),
            Datum::F64(v) => Ok(*v),
            Datum::Bytes(b) => parse_f64(b),
            Datum::Bit(b) => Ok(bit_as_u64(b) as f64),
            Datum::Decimal(d) => d.to_f64(),
            // TiDB `Time.ToNumber()` keeps the fractional seconds, so a
            // temporal → DOUBLE conversion keeps them too (`19:38:25.001` →
            // `193825.001`).
            Datum::Time(t) => time_numeric_text(t)
                .parse::<f64>()
                .map_err(|e| Error::new(ERR_TRUNCATED_WRONG_VALUE, e.to_string())),
            Datum::Enum(e) => Ok(e.number as f64),
        }
    }

    pub fn as_bytes(&self) -> Vec<u8> {
        match self {
            Datum::Null => Vec::new(),
            Datum::I64(v) => v.to_string().into_bytes(),
            Datum::Bool(v) => {
                if *v {
                    b"1".to_vec()
                } else {
                    b"0".to_vec()
                }
            }
            Datum::Year(0) => b"0000".to_vec(),
            Datum::Year(v) => v.to_string().into_bytes(),
            Datum::U64(v) => v.to_string().into_bytes(),
            Datum::F64(v) => format_float(*v).into_bytes(),
            Datum::Bytes(b) => b.clone(),
            Datum::Bit(b) => b.clone(),
            Datum::Decimal(d) => d.to_string().into_bytes(),
            Datum::Time(t) => t.to_string().into_bytes(),
            Datum::Enum(e) => e.label.clone(),
        }
    }

    pub fn compare(&self, other: &Datum) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        if self.is_null() && other.is_null() {
            return Ordering::Equal;
        }
        if self.is_null() {
            return Ordering::Less;
        }
        if other.is_null() {
            return Ordering::Greater;
        }
        // Boolean literals/results compare as 1/0.
        if matches!(self, Datum::Bool(_)) || matches!(other, Datum::Bool(_)) {
            let a = match self {
                Datum::Bool(v) => Datum::I64(i64::from(*v)),
                other => other.clone(),
            };
            let b = match other {
                Datum::Bool(v) => Datum::I64(i64::from(*v)),
                other => other.clone(),
            };
            return a.compare(&b);
        }
        // YEAR compares as its integer value (`y = 2001`, `y + 1`); the
        // four-digit padding is display-only. A two-digit integer compared
        // with a YEAR column takes MySQL's window (`y = 1` matches 2001),
        // matching TiDB `types.AdjustYear`.
        if matches!(self, Datum::Year(_)) || matches!(other, Datum::Year(_)) {
            let adjust = |v: &Datum| -> Datum {
                let n = match v {
                    Datum::I64(v) => Some(*v),
                    Datum::U64(v) => i64::try_from(*v).ok(),
                    Datum::F64(v) => Some(*v as i64),
                    Datum::Decimal(d) => d.to_i64().ok(),
                    _ => None,
                };
                match n {
                    Some(n @ 0..=69) => Datum::I64(n + 2000),
                    Some(n @ 70..=99) => Datum::I64(n + 1900),
                    _ => v.clone(),
                }
            };
            let a = match self {
                Datum::Year(v) => Datum::I64(*v),
                other => adjust(other),
            };
            let b = match other {
                Datum::Year(v) => Datum::I64(*v),
                other => adjust(other),
            };
            return a.compare(&b);
        }
        match (self, other) {
            (Datum::I64(a), Datum::I64(b)) => a.cmp(b),
            (Datum::U64(a), Datum::U64(b)) => a.cmp(b),
            // MySQL compares a signed with an unsigned value as `uint64` (a
            // negative value is always smaller); comparing through `f64` would
            // collapse values above 2^53.
            (Datum::I64(a), Datum::U64(b)) => {
                if *a < 0 {
                    Ordering::Less
                } else {
                    (*a as u64).cmp(b)
                }
            }
            (Datum::U64(a), Datum::I64(b)) => {
                if *b < 0 {
                    Ordering::Greater
                } else {
                    a.cmp(&(*b as u64))
                }
            }
            (Datum::Bytes(a), Datum::Bytes(b)) => a.cmp(b),
            (Datum::Bit(a), Datum::Bit(b)) => a.cmp(b),
            // A binary literal compared with a string keeps its raw bytes
            // (`0x39 = '9'` is true, `x'4D7953514C' = 'MySQL'` is true).
            (Datum::Bit(a), Datum::Bytes(b)) => a.cmp(b),
            (Datum::Bytes(a), Datum::Bit(b)) => a.cmp(b),
            // TiDB `compareBinaryLiteral` converts the BIT value to an integer
            // when comparing with a numeric operand. Keep integer comparisons
            // exact (`bigint unsigned` values above 2^53 must not collapse).
            (Datum::Bit(a), Datum::I64(b)) => {
                if *b < 0 {
                    Ordering::Greater
                } else {
                    bit_as_u128(a).cmp(&(*b as u128))
                }
            }
            (Datum::I64(a), Datum::Bit(b)) => {
                if *a < 0 {
                    Ordering::Less
                } else {
                    (*a as u128).cmp(&bit_as_u128(b))
                }
            }
            (Datum::Bit(a), Datum::U64(b)) => bit_as_u128(a).cmp(&u128::from(*b)),
            (Datum::U64(a), Datum::Bit(b)) => u128::from(*a).cmp(&bit_as_u128(b)),
            (Datum::Bit(a), other) if is_numeric_datum(other) => (bit_as_u128(a) as f64)
                .partial_cmp(&other.as_f64().unwrap_or(0.0))
                .unwrap_or(Ordering::Equal),
            (other, Datum::Bit(a)) if is_numeric_datum(other) => other
                .as_f64()
                .unwrap_or(0.0)
                .partial_cmp(&(bit_as_u128(a) as f64))
                .unwrap_or(Ordering::Equal),
            (Datum::Decimal(a), Datum::Decimal(b)) => a.cmp(b),
            (Datum::I64(a), Datum::Decimal(b)) => MyDecimal::from_i64(*a).cmp(b),
            (Datum::Decimal(a), Datum::I64(b)) => a.cmp(&MyDecimal::from_i64(*b)),
            (Datum::U64(a), Datum::Decimal(b)) => match MyDecimal::parse(&a.to_string()) {
                Ok(d) => d.cmp(b),
                Err(_) => a.cmp(&u64::MAX),
            },
            (Datum::Decimal(a), Datum::U64(b)) => match MyDecimal::parse(&b.to_string()) {
                Ok(d) => a.cmp(&d),
                Err(_) => Ordering::Less,
            },
            (Datum::Time(a), Datum::Time(b)) => a.cmp(b),
            // TiDB compares temporal values with numbers via their MySQL
            // numeric form (`20191111 = DATE '2019-11-11'`).
            (Datum::Time(a), Datum::I64(b)) => a.to_number().cmp(b),
            (Datum::I64(a), Datum::Time(b)) => a.cmp(&b.to_number()),
            (Datum::Time(a), Datum::U64(b)) => (a.to_number() as i128).cmp(&i128::from(*b)),
            (Datum::U64(a), Datum::Time(b)) => i128::from(*a).cmp(&(b.to_number() as i128)),
            (Datum::Time(a), Datum::F64(b)) => (a.to_number() as f64)
                .partial_cmp(b)
                .unwrap_or(Ordering::Equal),
            (Datum::F64(a), Datum::Time(b)) => a
                .partial_cmp(&(b.to_number() as f64))
                .unwrap_or(Ordering::Equal),
            // ENUM/SET: two ENUMs compare by label (TiDB's `MIN`/`MAX` and
            // generic datum comparison are string comparisons); ORDER BY and
            // index scans are responsible for using the member index.
            (Datum::Enum(a), Datum::Enum(b)) => a.label.cmp(&b.label),
            (Datum::Enum(a), Datum::Bytes(b)) => a.label.cmp(b),
            (Datum::Bytes(a), Datum::Enum(b)) => a.cmp(&b.label),
            (Datum::Enum(a), Datum::I64(b)) => i128::from(a.number).cmp(&i128::from(*b)),
            (Datum::I64(a), Datum::Enum(b)) => i128::from(*a).cmp(&i128::from(b.number)),
            (Datum::Enum(a), Datum::U64(b)) => u128::from(a.number).cmp(&u128::from(*b)),
            (Datum::U64(a), Datum::Enum(b)) => u128::from(*a).cmp(&u128::from(b.number)),
            (Datum::Enum(a), Datum::F64(b)) => {
                (a.number as f64).partial_cmp(b).unwrap_or(Ordering::Equal)
            }
            (Datum::F64(a), Datum::Enum(b)) => {
                a.partial_cmp(&(b.number as f64)).unwrap_or(Ordering::Equal)
            }
            (Datum::Enum(a), Datum::Decimal(b)) => (a.number as f64)
                .partial_cmp(&b.to_f64().unwrap_or(0.0))
                .unwrap_or(Ordering::Equal),
            (Datum::Decimal(a), Datum::Enum(b)) => a
                .to_f64()
                .unwrap_or(0.0)
                .partial_cmp(&(b.number as f64))
                .unwrap_or(Ordering::Equal),
            // MySQL compares a string with a number by the string's numeric
            // prefix (`'10ab' > 9`; `'aaa' > 0` is false).
            (Datum::Bytes(b), other) if is_numeric_datum(other) => {
                mysql_numeric_prefix(&String::from_utf8_lossy(b))
                    .partial_cmp(&other.as_f64().unwrap_or(0.0))
                    .unwrap_or(Ordering::Equal)
            }
            (other, Datum::Bytes(b)) if is_numeric_datum(other) => other
                .as_f64()
                .unwrap_or(0.0)
                .partial_cmp(&mysql_numeric_prefix(&String::from_utf8_lossy(b)))
                .unwrap_or(Ordering::Equal),
            _ => match (self.as_f64(), other.as_f64()) {
                (Ok(a), Ok(b)) => a.partial_cmp(&b).unwrap_or(Ordering::Equal),
                _ => self.as_bytes().cmp(&other.as_bytes()),
            },
        }
    }

    pub fn eval_type(&self) -> EvalType {
        match self {
            Datum::Null | Datum::I64(_) | Datum::Bool(_) | Datum::U64(_) | Datum::Year(_) => {
                EvalType::Int
            }
            Datum::F64(_) => EvalType::Real,
            Datum::Bytes(_) => EvalType::String,
            Datum::Bit(_) => EvalType::Int,
            Datum::Decimal(_) => EvalType::Decimal,
            Datum::Time(_) => EvalType::Datetime,
            Datum::Enum(_) => EvalType::String,
        }
    }

    pub fn cast(&self, ft: &FieldType) -> Result<Datum> {
        if self.is_null() {
            return Ok(Datum::Null);
        }
        if ft.tp == crate::field_type::TYPE_BIT {
            return Ok(Datum::Bit(bit_bytes_for(self, ft.flen)));
        }
        // YEAR keeps MySQL's two-digit window (1-69 → 20xx, 70-99 → 19xx).
        if ft.tp == crate::field_type::TYPE_YEAR {
            let (n, string_zero) = match self {
                // TiDB reads a bare TIME's year as the current year
                // (`CAST(CAST('14:15' AS TIME) AS YEAR)`), not 0.
                Datum::Time(t) => (
                    i128::from(if t.tp == crate::time::TimeType::Time && t.year == 0 {
                        crate::time::Time::current_year()
                    } else {
                        i32::from(t.year)
                    }),
                    false,
                ),
                Datum::F64(v) => (i128::from(v.round() as i64), false),
                Datum::Decimal(d) => (i128::from(d.to_f64().unwrap_or(0.0).round() as i64), false),
                Datum::Bytes(b) => {
                    let text = String::from_utf8_lossy(b);
                    let trimmed = text.trim();
                    let v = mysql_numeric_prefix(trimmed);
                    // YEAR('0'/'00'/'000') is 2000; only the four-digit
                    // spelling `'0000'` is the zero year.
                    let zero = v == 0.0 && !trimmed.is_empty() && trimmed != "0000";
                    (i128::from(v.round() as i64), zero)
                }
                other => (i128::from(other.as_i64()?), false),
            };
            let year = if string_zero {
                2000
            } else {
                match n {
                    0 => 0,
                    1..=69 => 2000 + n,
                    70..=99 => 1900 + n,
                    1901..=2155 => n,
                    _ => {
                        return Err(Error::new(
                            ERR_DATA_OUT_OF_RANGE,
                            format!("Invalid YEAR value: '{n}'"),
                        ));
                    }
                }
            };
            return Ok(Datum::Year(year as i64));
        }
        match ft.eval_type() {
            EvalType::Int => {
                if ft.is_unsigned() {
                    match self {
                        Datum::U64(v) => Ok(Datum::U64(*v)),
                        // MySQL/TiDB: CAST(negative AS UNSIGNED) wraps (e.g. -1 → u64::MAX).
                        Datum::I64(v) => Ok(Datum::U64(*v as u64)),
                        // A hex literal (`0xffffffffffffffff`) is a BIT value;
                        // TiDB reads it as the unsigned integer it spells.
                        Datum::Bit(b) => Ok(Datum::U64(bit_as_u64(b))),
                        // TiDB rounds the fraction away from zero (`1.5` → 2)
                        // and clamps a negative decimal to 0 instead of
                        // failing or wrapping.
                        Datum::Decimal(d) => {
                            let rounded = d.with_frac(0).to_string();
                            if rounded.starts_with('-') {
                                return Ok(Datum::U64(0));
                            }
                            Ok(Datum::U64(rounded.parse::<u64>().unwrap_or(u64::MAX)))
                        }
                        Datum::F64(v) => {
                            if !v.is_finite() || *v <= 0.0 {
                                Ok(Datum::U64(0))
                            } else if *v >= u64::MAX as f64 {
                                Ok(Datum::U64(u64::MAX))
                            } else {
                                Ok(Datum::U64(*v as u64))
                            }
                        }
                        Datum::Time(t) => Ok(Datum::U64(time_cast_int(t)? as u64)),
                        other => {
                            let v = other.as_i64()?;
                            if v < 0 {
                                return Err(Error::new(ERR_DATA_OUT_OF_RANGE, "UNSIGNED overflow"));
                            }
                            Ok(Datum::U64(v as u64))
                        }
                    }
                } else {
                    match self {
                        // TiDB `MyDecimal.ToInt` rounds half away from zero
                        // (`CAST(-1.5 AS SIGNED)` is -2) and clamps an
                        // out-of-range magnitude to the bound.
                        Datum::Decimal(d) => {
                            let rounded = d.with_frac(0).to_string();
                            Ok(Datum::I64(rounded.parse::<i64>().unwrap_or_else(|_| {
                                if rounded.starts_with('-') {
                                    i64::MIN
                                } else {
                                    i64::MAX
                                }
                            })))
                        }
                        Datum::Bit(b) => Ok(Datum::I64(bit_as_u64(b) as i64)),
                        // MySQL/TiDB: CAST(UNSIGNED AS SIGNED) reinterprets
                        // the two's-complement bits instead of overflowing.
                        Datum::U64(v) => Ok(Datum::I64(*v as i64)),
                        Datum::Time(t) => Ok(Datum::I64(time_cast_int(t)?)),
                        other => Ok(Datum::I64(other.as_i64()?)),
                    }
                }
            }
            EvalType::Real => {
                let v = self.as_f64()?;
                // FLOAT is float32; DOUBLE stays float64.
                if ft.tp == crate::field_type::TYPE_FLOAT {
                    Ok(Datum::F64((v as f32) as f64))
                } else {
                    Ok(Datum::F64(v))
                }
            }
            EvalType::String => {
                // A temporal value written to a JSON column becomes a JSON
                // string (`DEFAULT (str_to_date('1980-01-01', …))` stores
                // `"1980-01-01"`), not the bare document text.
                if ft.tp == crate::field_type::TYPE_JSON
                    && let Datum::Time(_) = self
                {
                    let text = self.display();
                    if let Ok(bytes) = serde_json::to_vec(&text) {
                        return Ok(Datum::Bytes(bytes));
                    }
                }
                // SealDB stores both TiDB `KindBinaryLiteral` (hex/bit
                // literals) and `KindMysqlBit` (BIT columns) as `Datum::Bit`.
                // TiDB splits them on cast: BinaryLiteral keeps raw bytes,
                // MysqlBit becomes the unsigned decimal (`b'10101'` → `21`),
                // even for `BINARY(n)`. Approximate BinaryLiteral with BLOB /
                // VARBINARY targets (`INSERT … VALUES (x'7a')` → `z`) and keep
                // the decimal form for CHAR/VARCHAR/BINARY so `ALTER … BIT →
                // CHAR` and `BIT → BINARY` stay correct.
                let mut bytes = match self {
                    Datum::Bit(b)
                        if matches!(
                            ft.tp,
                            crate::field_type::TYPE_BLOB
                                | crate::field_type::TYPE_TINY_BLOB
                                | crate::field_type::TYPE_MEDIUM_BLOB
                                | crate::field_type::TYPE_LONG_BLOB
                        ) || (matches!(
                            ft.tp,
                            crate::field_type::TYPE_VAR_STRING
                                | crate::field_type::TYPE_VARCHAR
                                | crate::field_type::TYPE_STRING
                        ) && ft.charset == "binary") =>
                    {
                        b.clone()
                    }
                    Datum::Bit(b) => bit_as_u64(b).to_string().into_bytes(),
                    other => other.as_bytes(),
                };
                // `BINARY(N)` (`TypeString` + binary charset) is fixed-length:
                // MySQL/TiDB zero-pad on write and truncate past N bytes, so
                // `insert 'a'` stores `'a\0'` and `a = 'a'` no longer matches.
                if ft.tp == crate::field_type::TYPE_STRING && ft.charset == "binary" && ft.flen > 0
                {
                    let len = ft.flen as usize;
                    if bytes.len() != len {
                        bytes.resize(len, 0);
                    }
                }
                // CHAR/VARCHAR length counts characters, so a value wider than
                // the declared width is truncated (`char(6) as (concat(a,a))`
                // stores `aaaaaa`). TEXT/BLOB keep their storage limits.
                if matches!(
                    ft.tp,
                    crate::field_type::TYPE_STRING
                        | crate::field_type::TYPE_VARCHAR
                        | crate::field_type::TYPE_VAR_STRING
                ) && ft.charset != "binary"
                    && ft.flen > 0
                {
                    let text = String::from_utf8_lossy(&bytes);
                    if text.chars().count() > ft.flen as usize {
                        bytes = text
                            .chars()
                            .take(ft.flen as usize)
                            .collect::<String>()
                            .into_bytes();
                    }
                }
                // TiDB parses a JSON document into its binary form and renders
                // it back canonically (`{"a":   "\u6d4b"}` → `{"a": "测"}`),
                // with `, `/`: ` separators. Numbers that do not round-trip a
                // double fall back to the shortest f64 form.
                if ft.tp == crate::field_type::TYPE_JSON {
                    bytes = canonical_json_text(&bytes)
                        .unwrap_or_else(|| normalize_json_numbers(&bytes));
                }
                Ok(Datum::Bytes(bytes))
            }
            EvalType::Decimal => {
                // A BIT value converts through its unsigned integer, not the
                // raw big-endian bytes its `display` would expose; a temporal
                // value uses its numeric form (`2020-10-30 08:21:33.455555` →
                // `20201030082133.455555`), like TiDB's `TimeToDecimal`.
                let text = match self {
                    Datum::Bit(bytes) => bytes
                        .iter()
                        .fold(0u64, |acc, b| (acc << 8) | u64::from(*b))
                        .to_string(),
                    Datum::Time(t) => time_numeric_text(t),
                    _ => self.display(),
                };
                // A FLOAT/DOUBLE can print in exponent form (`3.4e38`);
                // DECIMAL has no exponent, so expand it at the target scale.
                let text = if text.contains('e') || text.contains('E') {
                    expand_scientific_notation(&text)
                        .ok_or_else(|| Error::new(ERR_DATA_OUT_OF_RANGE, "decimal overflow"))?
                } else {
                    text
                };
                let d = MyDecimal::parse(&text)?
                    .with_frac(ft.decimal)
                    .clamped(ft.flen, ft.decimal);
                Ok(Datum::Decimal(d))
            }
            EvalType::Datetime => match self {
                Datum::Time(t) => {
                    let mut t = crate::time::round_to_fsp(*t, ft.decimal.clamp(0, 6) as i8);
                    match ft.tp {
                        // CAST(x AS DATE) drops the time part.
                        crate::field_type::TYPE_DATE => {
                            t.hour = 0;
                            t.minute = 0;
                            t.second = 0;
                            t.micro = 0;
                            t.fsp = 0;
                            t.tp = crate::time::TimeType::Date;
                        }
                        // CAST(date AS DATETIME) is the midnight datetime.
                        crate::field_type::TYPE_DATETIME => {
                            t.tp = crate::time::TimeType::Datetime;
                        }
                        crate::field_type::TYPE_TIMESTAMP => {
                            t.tp = crate::time::TimeType::Timestamp;
                        }
                        crate::field_type::TYPE_DURATION => {
                            t.tp = crate::time::TimeType::Time;
                        }
                        _ => {}
                    }
                    Ok(Datum::Time(t))
                }
                Datum::Bytes(b) => {
                    let s = String::from_utf8_lossy(b);
                    let kind = temporal_kind(ft);
                    // TiDB routes an all-digit string through `ParseTimeFromNum`
                    // (`'2008261'` is the YYMMDD number 2020-08-26); a float
                    // form keeps only its integer part (`ParseTimeFromFloatString`,
                    // so `20200826173501.125` is 17:35:01). A TIME target keeps
                    // only the clock of the parsed datetime.
                    let whole = numeric_datetime_whole(s.trim());
                    let tp = if ft.tp == crate::field_type::TYPE_DATE {
                        crate::time::TimeType::Date
                    } else if ft.tp == crate::field_type::TYPE_TIMESTAMP {
                        crate::time::TimeType::Timestamp
                    } else {
                        crate::time::TimeType::Datetime
                    };
                    let numeric = crate::time::numeric_dotted_digits(s.trim())
                        .map(|(digits, _)| digits)
                        .and_then(|digits| {
                            if ft.tp == crate::field_type::TYPE_DURATION {
                                crate::time::duration_from_numeric(&digits)
                            } else {
                                crate::time::datetime_from_numeric_string(&digits, tp)
                            }
                        })
                        .or_else(|| {
                            whole.and_then(|text| {
                                if ft.tp == crate::field_type::TYPE_DURATION {
                                    return crate::time::duration_from_numeric(text);
                                }
                                // A string keeps its digit width (`'2008261'` is
                                // YYMMDDH); a numeric value of the same digits reads
                                // as `YYYYMMDD` (`1121212` → 0112-12-12).
                                crate::time::datetime_from_numeric_string(text, tp)
                            })
                        });
                    let mut t = if let Some(t) = numeric {
                        t
                    } else if ft.tp == crate::field_type::TYPE_DURATION {
                        crate::time::parse_duration_string(&s).ok_or_else(|| {
                            Error::new(
                                ERR_TRUNCATED_WRONG_VALUE,
                                // `CAST(<string> AS TIME)`: TiDB goes through
                                // `ParseDuration`, whose failure is the
                                // *truncated* 1292 flavour.
                                format!("Truncated incorrect time value: '{s}'"),
                            )
                        })?
                    } else {
                        // Mixed date/time separators (`2020-10-22 16.31-15`)
                        // parse by digit runs, but a complete datetime with a
                        // fractional clock followed by a zone/trailing tail
                        // (`2020-01-01 12:00:00.123456 +0600 PST`) must keep
                        // its fraction instead of letting the lenient digit-run
                        // reader swallow the zone as extra fields.
                        crate::time::parse_datetime_prefix(&s)
                            .or_else(|_| crate::time::parse_datetime_lenient(&s))
                            .or_else(|_| crate::time::parse_timestamp_literal(&s))
                            .or_else(|_| {
                                if s.contains(' ') {
                                    crate::time::parse_timestamp_literal(&s)
                                } else {
                                    crate::time::parse_timestamp_literal(&format!("{s} 00:00:00"))
                                }
                            })
                            .or_else(|_| crate::time::parse_datetime_prefix(&s))
                            .map_err(|_| {
                                Error::new(
                                    ERR_TRUNCATED_WRONG_VALUE,
                                    format!("Incorrect {kind} value: '{s}'"),
                                )
                            })?
                    };
                    if ft.tp == crate::field_type::TYPE_TIMESTAMP {
                        t.tp = crate::time::TimeType::Timestamp;
                    } else if ft.tp == crate::field_type::TYPE_DATE {
                        // CAST(… AS DATE) drops the time part.
                        t.hour = 0;
                        t.minute = 0;
                        t.second = 0;
                        t.micro = 0;
                        t.fsp = 0;
                        t.tp = crate::time::TimeType::Date;
                    } else if ft.tp == crate::field_type::TYPE_DURATION {
                        // A numeric datetime string keeps its fractional
                        // seconds when read as TIME (`20070219173709.055870`).
                        if let Some((_, frac)) = s.trim().split_once('.') {
                            let digits: String = frac
                                .chars()
                                .take_while(|c| c.is_ascii_digit())
                                .take(6)
                                .collect();
                            if !digits.is_empty() {
                                let fsp = digits.len() as i8;
                                let padded = format!("{digits:0<6}");
                                if let Ok(micro) = padded.parse::<u32>() {
                                    t.micro = micro;
                                    t.fsp = fsp;
                                }
                            }
                        }
                        t.tp = crate::time::TimeType::Time;
                    } else {
                        t.tp = crate::time::TimeType::Datetime;
                    }
                    Ok(Datum::Time(crate::time::round_to_fsp(
                        t,
                        ft.decimal.clamp(0, 6) as i8,
                    )))
                }
                // TiDB `ParseTimeFromNum`: numeric DATE/DATETIME/TIME literals.
                other => {
                    // TIME keeps the clock part of the number and has no form
                    // for a bare date (`20200805` is an "Incorrect time value").
                    if ft.tp == crate::field_type::TYPE_DURATION {
                        let text = other.display();
                        let t = match other {
                            // TiDB `CAST(int AS TIME)` uses `NumberToDuration`,
                            // which also reads 10-14 digit numbers as DATETIME
                            // clocks (`10101001000` → `00:10:00`).
                            Datum::I64(v) => {
                                crate::time::number_to_duration(*v, ft.decimal.clamp(0, 6) as i8)
                            }
                            Datum::U64(v) => i64::try_from(*v).ok().and_then(|v| {
                                crate::time::number_to_duration(v, ft.decimal.clamp(0, 6) as i8)
                            }),
                            // FLOAT/DECIMAL go through `ParseDuration` on their
                            // text form and are NULL on a parse error.
                            Datum::F64(v) if v.is_finite() => {
                                let rendered =
                                    if *v != 0.0 && v.abs() < 1e15 && (*v as f32) as f64 == *v {
                                        (*v as f32).to_string()
                                    } else {
                                        format!("{v}")
                                    };
                                // TiDB `convertToMysqlDuration`: a numeric value
                                // whose integer part exceeds TIME's max HHMMSS
                                // (but is below a 11-digit DATETIME) is reported as
                                // `Incorrect time value` (ErrWrongValue, 1292).
                                let time_num = *v as i64;
                                if (time_num > 8_385_959 && time_num < 10_000_000_000)
                                    || time_num < -8_385_959
                                {
                                    return Err(Error::new(
                                        ERR_TRUNCATED_WRONG_VALUE,
                                        format!("Incorrect time value: '{rendered}'"),
                                    ));
                                }
                                crate::time::parse_duration_string(&rendered)
                            }
                            Datum::Decimal(d) => {
                                let rendered = d.to_string();
                                let time_num = d.to_i64().unwrap_or(0);
                                if (time_num > 8_385_959 && time_num < 10_000_000_000)
                                    || time_num < -8_385_959
                                {
                                    return Err(Error::new(
                                        ERR_TRUNCATED_WRONG_VALUE,
                                        format!("Incorrect time value: '{rendered}'"),
                                    ));
                                }
                                crate::time::parse_duration_string(&rendered)
                            }
                            _ => crate::time::parse_duration_string(
                                text.split('.').next().unwrap_or("0"),
                            ),
                        }
                        .ok_or_else(|| {
                            Error::new(
                                ERR_TRUNCATED_WRONG_VALUE,
                                format!("Truncated incorrect time value: '{text}'"),
                            )
                        })?;
                        return Ok(Datum::Time(crate::time::round_to_fsp(
                            t,
                            ft.decimal.clamp(0, 6) as i8,
                        )));
                    }
                    // UNSIGNED values beyond `i64` still report the invalid
                    // datetime (1292), not an integer overflow.
                    let raw: i128 = match other {
                        Datum::U64(v) => *v as i128,
                        _ => other.as_i64()? as i128,
                    };
                    let n = i64::try_from(raw).map_err(|_| {
                        Error::new(
                            ERR_TRUNCATED_WRONG_VALUE,
                            format!(
                                "Incorrect {} value: '{}'",
                                temporal_kind(ft),
                                other.display()
                            ),
                        )
                    })?;
                    let tp = if ft.tp == crate::field_type::TYPE_DATE {
                        crate::time::TimeType::Date
                    } else if ft.tp == crate::field_type::TYPE_DURATION {
                        crate::time::TimeType::Time
                    } else if ft.tp == crate::field_type::TYPE_TIMESTAMP {
                        crate::time::TimeType::Timestamp
                    } else {
                        crate::time::TimeType::Datetime
                    };
                    let mut t = crate::time::time_from_number(n, tp).ok_or_else(|| {
                        Error::new(
                            ERR_TRUNCATED_WRONG_VALUE,
                            format!(
                                "Incorrect {} value: '{}'",
                                temporal_kind(ft),
                                other.display()
                            ),
                        )
                    })?;
                    // Keep the fractional seconds of a DECIMAL/DOUBLE source
                    // (`20201030082133.455555` → `.455555`). Date-only numeric
                    // values such as `20170118.999` carry no time component, so
                    // the fractional digits are ignored rather than rounded into
                    // the result.
                    if ft.tp != crate::field_type::TYPE_DATE
                        && n.abs() >= 100_000_000
                        && let Some((_, frac)) = other.display().split_once('.')
                    {
                        let mut digits: String = frac
                            .chars()
                            .filter(|c| c.is_ascii_digit())
                            .take(6)
                            .collect();
                        let fsp = digits.len() as i8;
                        while digits.len() < 6 {
                            digits.push('0');
                        }
                        t.micro = digits.parse().unwrap_or(0);
                        t.fsp = fsp;
                    }
                    Ok(Datum::Time(crate::time::round_to_fsp(
                        t,
                        ft.decimal.clamp(0, 6) as i8,
                    )))
                }
            },
        }
    }

    pub fn display(&self) -> String {
        match self {
            Datum::Null => "NULL".to_string(),
            Datum::I64(v) => v.to_string(),
            Datum::Bool(v) => {
                if *v {
                    "1".to_string()
                } else {
                    "0".to_string()
                }
            }
            // TiDB `DumpTextRow`: only the zero year prints `0000`; every
            // other year keeps its plain integer spelling (`2001`).
            Datum::Year(0) => "0000".to_string(),
            Datum::Year(v) => v.to_string(),
            Datum::U64(v) => v.to_string(),
            Datum::F64(v) => format_float(*v),
            Datum::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
            Datum::Bit(b) => String::from_utf8_lossy(b).into_owned(),
            Datum::Decimal(d) => d.to_string(),
            Datum::Time(t) => t.to_string(),
            Datum::Enum(e) => String::from_utf8_lossy(&e.label).into_owned(),
        }
    }

    pub fn typed_json(&self) -> serde_json::Value {
        match self {
            Datum::Null => serde_json::Value::Null,
            Datum::Bool(v) => serde_json::json!({"type": "bool", "value": v}),
            Datum::I64(v) => serde_json::json!({"type": "int", "value": v}),
            Datum::Year(v) => serde_json::json!({"type": "int", "value": v}),
            Datum::U64(v) => serde_json::json!({"type": "uint", "value": v}),
            Datum::F64(v) => serde_json::json!({"type": "float", "value": v}),
            Datum::Bytes(b) => {
                serde_json::json!({"type": "string", "value": String::from_utf8_lossy(b)})
            }
            Datum::Bit(b) => {
                serde_json::json!({"type": "bit", "value": bit_as_u64(b)})
            }
            Datum::Decimal(d) => serde_json::json!({"type": "decimal", "value": d.to_string()}),
            Datum::Time(t) => serde_json::json!({"type": "time", "value": t.to_string()}),
            Datum::Enum(e) => serde_json::json!({
                "type": "string",
                "value": String::from_utf8_lossy(&e.label)
            }),
        }
    }
}

fn parse_i64(b: &[u8]) -> Result<i64> {
    let s = std::str::from_utf8(b).unwrap_or("").trim();
    s.parse::<i64>()
        .map_err(|_| Error::new(ERR_TRUNCATED_WRONG_VALUE, format!("truncated integer {s}")))
}

/// The target type name TiDB uses in `Incorrect <kind> value` (1292).
fn temporal_kind(ft: &FieldType) -> &'static str {
    if ft.tp == crate::field_type::TYPE_DATE {
        "date"
    } else if ft.tp == crate::field_type::TYPE_DURATION {
        "time"
    } else if ft.tp == crate::field_type::TYPE_TIMESTAMP {
        "timestamp"
    } else {
        "datetime"
    }
}

/// TiDB `ParseTimeFromFloatString`: the integer part of a numeric datetime text
/// (`20200826173501.125` → `20200826173501`); `None` when the text is not an
/// all-digit number with an optional fractional part.
fn numeric_datetime_whole(text: &str) -> Option<&str> {
    let (whole, frac) = match text.split_once('.') {
        Some((whole, frac)) => (whole, Some(frac)),
        None => (text, None),
    };
    if whole.is_empty() || !whole.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    if let Some(frac) = frac
        && !frac.bytes().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    Some(whole)
}

/// Byte length of the longest prefix that reads as a floating-point literal
/// (`[+-]digits[.digits][e[+-]digits]`), or `None` when there is no digit at
/// all — MySQL's `validFloatPrefix`, which stops at the first invalid byte.
fn valid_float_prefix(bytes: &[u8]) -> Option<usize> {
    let mut i = 0;
    if matches!(bytes.first(), Some(b'+' | b'-')) {
        i = 1;
    }
    let mut digits = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
        digits += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return None;
    }
    let mut end = i;
    if matches!(bytes.get(i), Some(b'e' | b'E')) {
        let mut j = i + 1;
        if matches!(bytes.get(j), Some(b'+' | b'-')) {
            j += 1;
        }
        let start = j;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j > start {
            end = j;
        }
    }
    Some(end)
}

fn parse_f64(b: &[u8]) -> Result<f64> {
    // Work on raw bytes: a binary string like `UNHEX(2038330881)` has a valid
    // numeric prefix followed by non-UTF8 bytes that must not hide it.
    let start = b
        .iter()
        .position(|c| !c.is_ascii_whitespace())
        .unwrap_or(b.len());
    // `sum('1ff')` is 1 in MySQL: the numeric text ends where the number ends.
    // A string with no leading digits reads as 0.
    match valid_float_prefix(&b[start..]) {
        Some(end) => {
            let text = std::str::from_utf8(&b[start..start + end]).unwrap_or("");
            Ok(text.parse::<f64>().unwrap_or(0.0))
        }
        None => Ok(0.0),
    }
}

/// TiDB `TimeToDecimal` text form: the packed `YYYYMMDDHHMMSS` number with the
/// stored fractional seconds appended (`2020-10-30 08:21:33.455555` →
/// `20201030082133.455555`).
fn time_numeric_text(t: &crate::time::Time) -> String {
    let base = t.to_number();
    let fsp = t.fsp.clamp(0, 6) as usize;
    if fsp == 0 || t.micro == 0 {
        return base.to_string();
    }
    let frac = format!("{:06}", t.micro);
    format!("{base}.{}", &frac[..fsp])
}

/// Renders a JSON document the way TiDB's binary JSON text form prints it:
/// `{"a": 1, "b": [1, 2]}` — insignificant whitespace dropped, `\uXXXX`
/// escapes decoded, and `, `/`: ` separators. Number tokens keep their literal
/// text unless the stored double cannot round-trip it. Returns `None` when the
/// text is not valid JSON (the caller keeps the raw bytes).
pub fn canonical_json_text(bytes: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(bytes).ok()?;
    serde_json::from_str::<serde_json::Value>(text).ok()?;
    let raw = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(raw.len() + 8);
    let mut i = 0;
    let mut in_string = false;
    while i < raw.len() {
        let b = raw[i];
        if in_string {
            if b == b'\\' {
                i += 1;
                if i >= raw.len() {
                    out.push(b);
                    break;
                }
                let esc = raw[i];
                if esc == b'u'
                    && let Some((ch, used)) = decode_unicode_escape(&raw[i..])
                {
                    push_json_char(ch, &mut out);
                    i += used;
                    continue;
                }
                out.push(b);
                out.push(esc);
                i += 1;
                continue;
            }
            out.push(b);
            i += 1;
            if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => {
                in_string = true;
                out.push(b);
                i += 1;
            }
            b' ' | b'\t' | b'\r' | b'\n' => i += 1,
            b',' => {
                out.extend_from_slice(b", ");
                i += 1;
            }
            b':' => {
                out.extend_from_slice(b": ");
                i += 1;
            }
            b'-' | b'0'..=b'9' => {
                let start = i;
                let mut end = i + 1;
                while end < raw.len()
                    && (raw[end].is_ascii_digit()
                        || matches!(raw[end], b'.' | b'e' | b'E' | b'+' | b'-'))
                {
                    end += 1;
                }
                let token = &text[start..end];
                out.extend_from_slice(json_number_text(token).as_bytes());
                i = end;
            }
            _ => {
                out.push(b);
                i += 1;
            }
        }
    }
    Some(out)
}

/// Decodes `uXXXX` (the `u` is at `raw[0]`), joining surrogate pairs.
fn decode_unicode_escape(raw: &[u8]) -> Option<(char, usize)> {
    let hex = |slice: &[u8]| -> Option<u32> {
        let s = std::str::from_utf8(slice).ok()?;
        u32::from_str_radix(s, 16).ok()
    };
    if raw.len() < 5 {
        return None;
    }
    let first = hex(&raw[1..5])?;
    let mut used = 5;
    let mut code = first;
    if (0xd800..0xdc00).contains(&first) && raw.len() >= 11 && raw[5] == b'\\' && raw[6] == b'u' {
        let second = hex(&raw[7..11])?;
        if (0xdc00..0xe000).contains(&second) {
            code = 0x10000 + ((first - 0xd800) << 10) + (second - 0xdc00);
            used = 11;
        }
    }
    char::from_u32(code).map(|ch| (ch, used))
}

fn push_json_char(ch: char, out: &mut Vec<u8>) {
    if (ch as u32) < 0x20 {
        out.extend_from_slice(format!("\\u{:04x}", ch as u32).as_bytes());
    } else {
        let mut buf = [0u8; 4];
        out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
    }
}

/// Rewrites the decimal numbers of a JSON document to the double form TiDB
/// stores (`types.ParseJSON` → `CreateBinary(float64)`), leaving integers and
/// the numbers that already round-trip unchanged.
fn normalize_json_numbers(bytes: &[u8]) -> Vec<u8> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return bytes.to_vec();
    };
    if serde_json::from_str::<serde_json::Value>(text).is_err() {
        return bytes.to_vec();
    }
    let raw = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(raw.len());
    let mut i = 0;
    let mut in_string = false;
    let mut escaped = false;
    while i < raw.len() {
        let b = raw[i];
        if in_string {
            out.push(b);
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_string = true;
            out.push(b);
            i += 1;
            continue;
        }
        if b.is_ascii_digit() || b == b'-' {
            let start = i;
            let mut end = i + 1;
            while end < raw.len()
                && (raw[end].is_ascii_digit()
                    || matches!(raw[end], b'.' | b'e' | b'E' | b'+' | b'-'))
            {
                end += 1;
            }
            out.extend_from_slice(json_number_text(&text[start..end]).as_bytes());
            i = end;
            continue;
        }
        out.push(b);
        i += 1;
    }
    out
}

/// TiDB `BinaryJSON.marshalFloat64To` for a JSON float64 value: the shortest
/// round-trip digits, switching to scientific notation outside MySQL's
/// `[1e-15, 1e15)` window.
fn format_json_float(v: f64) -> String {
    let abs = v.abs();
    if abs != 0.0 && (abs < 1e-15 || abs >= 1e15) {
        format!("{v:e}")
    } else {
        v.to_string()
    }
}

/// The stored text of one JSON number token.
fn json_number_text(token: &str) -> String {
    // TiDB stores scientific-notation numbers in canonical lowercase form
    // (`1E17` → `1e17`) rather than expanding them to plain digits.
    if token.contains(['e', 'E'])
        && let Some((mantissa, exponent)) = token.to_ascii_lowercase().split_once('e')
    {
        let exponent = exponent.strip_prefix('+').unwrap_or(exponent);
        let exponent = exponent
            .parse::<i32>()
            .map(|e| e.to_string())
            .unwrap_or_else(|_| exponent.to_string());
        let mantissa = if mantissa.contains('.') {
            mantissa.trim_end_matches('0').trim_end_matches('.')
        } else {
            mantissa
        };
        return format!("{mantissa}e{exponent}");
    }
    let plain = !token.contains(['e', 'E']);
    // An integer keeps its literal form only when it fits TiDB's int64/uint64
    // JSON kinds; larger integers are stored as float64 and rendered with the
    // binary JSON float formatter (`184467440737095516160` →
    // `1.844674407370955e20`).
    if plain && !token.contains('.') {
        if token.parse::<i64>().is_ok() || token.parse::<u64>().is_ok() {
            return token.to_string();
        }
        let Ok(v) = token.parse::<f64>() else {
            return token.to_string();
        };
        if !v.is_finite() {
            return token.to_string();
        }
        return format_json_float(v);
    }
    let Ok(v) = token.parse::<f64>() else {
        return token.to_string();
    };
    if !v.is_finite() {
        return token.to_string();
    }
    let shortest = shortest_f64(v);
    // Compare without the redundant zeros (`1.500` keeps its literal text).
    let mut normalized = token.trim_start_matches('+').to_string();
    if let Some((int_part, frac)) = normalized.split_once('.') {
        let frac = frac.trim_end_matches('0');
        normalized = if frac.is_empty() {
            int_part.to_string()
        } else {
            format!("{int_part}.{frac}")
        };
    }
    if normalized == shortest {
        token.to_string()
    } else {
        shortest
    }
}

/// Canonical exact decimal spelling of a numeric token (`2010.000` → `2010`),
/// so cross-type hash and DISTINCT keys compare JSON numbers by value.
pub fn canonical_number_key(token: &str) -> Option<String> {
    let token = token.trim();
    if token.is_empty() {
        return None;
    }
    let (negative, rest) = if let Some(rest) = token.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = token.strip_prefix('+') {
        (false, rest)
    } else {
        (false, token)
    };
    let (mantissa, exp) = match rest.find(['e', 'E']) {
        Some(pos) => {
            let exp = rest[pos + 1..].parse::<i32>().ok()?;
            (&rest[..pos], exp)
        }
        None => (rest, 0),
    };
    if mantissa.is_empty() {
        return None;
    }
    let (int_part, frac_part) = match mantissa.split_once('.') {
        Some((int_part, frac_part)) => (int_part, frac_part),
        None => (mantissa, ""),
    };
    if int_part.is_empty() && frac_part.is_empty()
        || !int_part.bytes().all(|b| b.is_ascii_digit())
        || !frac_part.bytes().all(|b| b.is_ascii_digit())
        || mantissa.bytes().filter(|b| *b == b'.').count() > 1
    {
        return None;
    }
    let mut digits = format!("{int_part}{frac_part}");
    let mut scale = frac_part.len() as i32 - exp;
    let trimmed = digits.trim_start_matches('0').to_string();
    if trimmed.is_empty() {
        return Some("0".to_string());
    }
    digits = trimmed;
    while digits.ends_with('0') {
        digits.pop();
        scale -= 1;
    }
    let body = if scale <= 0 {
        let zeros = usize::try_from(-scale).ok()?;
        format!("{digits}{}", "0".repeat(zeros))
    } else if digits.len() as i32 > scale {
        let split = digits.len() - scale as usize;
        format!("{}.{}", &digits[..split], &digits[split..])
    } else {
        let zeros = scale as usize - digits.len();
        format!("0.{}{digits}", "0".repeat(zeros))
    };
    Some(if negative { format!("-{body}") } else { body })
}

fn bit_as_u64(bytes: &[u8]) -> u64 {
    // TiDB `BinaryLiteral.ToInt`: trim leading zero bytes; more than 8
    // significant bytes truncates to `MaxUint64` (with a 1292 warning).
    let start = bytes.iter().position(|&b| b != 0).unwrap_or(bytes.len());
    let trimmed = &bytes[start..];
    if trimmed.len() > 8 {
        return u64::MAX;
    }
    trimmed
        .iter()
        .fold(0u64, |acc, b| (acc << 8) | u64::from(*b))
}

fn bit_as_u128(bytes: &[u8]) -> u128 {
    bytes
        .iter()
        .fold(0u128, |acc, b| (acc << 8) | u128::from(*b))
}

/// Big-endian bytes of `flen` bits, masked to the declared width.
fn bit_bytes_for(value: &Datum, flen: i32) -> Vec<u8> {
    let n = flen.max(1) as u32;
    let mask = if n >= 64 { u64::MAX } else { (1u64 << n) - 1 };
    let bits = match value {
        Datum::U64(v) => *v,
        Datum::Bool(v) => u64::from(*v),
        Datum::I64(v) => *v as u64,
        Datum::Year(v) => *v as u64,
        Datum::F64(v) => *v as u64,
        Datum::Decimal(d) => d.to_f64().unwrap_or(0.0) as u64,
        // TiDB `convertToMysqlBit`: a string is read as a binary value
        // (`'10'` → 0x3130 = 12592), not as its decimal spelling.
        Datum::Bytes(b) => bit_as_u64(b),
        Datum::Bit(b) => bit_as_u64(b),
        // TiDB `convertToUint` on a temporal value uses `ToNumber()`
        // (`2009-01-01 00:00:00` → 20090101000000).
        Datum::Time(t) => t.to_number() as u64,
        Datum::Enum(e) => e.number,
        Datum::Null => 0,
    };
    let width = ((n as usize).div_ceil(8)).clamp(1, 8);
    let be = (bits & mask).to_be_bytes();
    be[8 - width..].to_vec()
}

/// TiDB `AppendFormatFloat(..., bitSize=32)`: a `FLOAT` column's text form.
/// Below MySQL's e-format window the shortest float32 digits are printed
/// without an exponent; above it the mantissa keeps `defaultMySQLPrec`
/// (5) decimals with trailing zeros trimmed (`-3.33294e38`, `1e20`).
pub fn format_float32(v: f64) -> String {
    let abs = v.abs();
    if abs > f64::MAX || abs.is_nan() {
        return "0".to_string();
    }
    let narrowed = abs as f32;
    let e_format = narrowed >= 1e15 || (narrowed != 0.0 && narrowed < 1e-15);
    if !e_format {
        return format!("{}", v as f32);
    }
    let rendered = format!("{:.5e}", v as f32);
    let (mantissa, exponent) = rendered.split_once('e').unwrap_or((&rendered, ""));
    let mantissa = mantissa.trim_end_matches('0').trim_end_matches('.');
    format!("{mantissa}e{exponent}")
}

/// Text form of a `DOUBLE` result: the shortest float64 digits, no float32
/// narrowing. A FLOAT-typed source prints through `format_float32` instead, so
/// a DOUBLE that happens to land on a float32 value keeps full precision
/// (`max(case b when 'x' then c else 0 end)` → `12.190999984741211`).
pub fn format_float_exact(v: f64) -> String {
    if v.is_infinite() {
        return if v > 0.0 {
            "1.7976931348623157e308".to_string()
        } else {
            "-1.7976931348623157e308".to_string()
        };
    }
    if v.is_nan() {
        return "NaN".to_string();
    }
    let abs = v.abs();
    if abs != 0.0 && (abs >= 1e15 || abs < 1e-4) {
        let s = format!("{v:e}");
        return s.replace("e+", "e").replace("E+", "e").replace('E', "e");
    }
    v.to_string()
}

/// TiDB `AppendFormatFloat(..., prec, bitSize=64)` with an explicit column
/// decimal precision (`DOUBLE(M, D)` union result columns). Values outside
/// MySQL's fixed window use exponent form with `prec` fractional digits and
/// trailing zeros trimmed; the rest print with `prec` fractional digits.
pub fn format_float_exact_prec(v: f64, prec: i32) -> String {
    if v.is_infinite() {
        return if v > 0.0 {
            "1.7976931348623157e308".to_string()
        } else {
            "-1.7976931348623157e308".to_string()
        };
    }
    if v.is_nan() {
        return "NaN".to_string();
    }
    let prec = prec.max(0) as usize;
    let abs = v.abs();
    if abs != 0.0 && (abs >= 1e15 || abs < 1e-15) {
        let rendered = format!("{v:.prec$e}");
        let (mantissa, exponent) = rendered.split_once('e').unwrap_or((&rendered, ""));
        let mantissa = mantissa.trim_end_matches('0').trim_end_matches('.');
        return format!("{mantissa}e{exponent}");
    }
    format!("{v:.prec$}")
}

fn format_float(v: f64) -> String {
    // MySQL has no `inf` literal: an overflowed DOUBLE prints as the largest
    // representable value (`select '1e800' + 1e100` → 1.7976931348623157e308).
    if v.is_infinite() {
        return if v > 0.0 {
            "1.7976931348623157e308".to_string()
        } else {
            "-1.7976931348623157e308".to_string()
        };
    }
    if v.is_nan() {
        return "NaN".to_string();
    }
    // A FLOAT column stores float32: print its shortest float32 form
    // (`281.3699951171875` → `281.37`). Large values keep float64 digits so
    // genuine DOUBLE columns (e.g. `2^64`) are not truncated.
    let abs = v.abs();
    if abs != 0.0 && abs < 1e15 && (v as f32) as f64 == v {
        return (v as f32).to_string();
    }
    if abs != 0.0 && (abs >= 1e15 || abs < 1e-4) {
        let s = format!("{v:e}");
        // Rust may emit `1e+23`; TiDB goldens use `1e23`.
        return s.replace("e+", "e").replace("E+", "e").replace('E', "e");
    }
    // TiDB prints FLOAT/DOUBLE like Go `%v` (`1.0` → `1`); DECIMAL keeps its
    // scale through `Datum::Decimal` instead.
    v.to_string()
}

/// Sort/equality fold for the case-insensitive collations this engine
/// implements (`utf8mb4_general_ci` and friends): ASCII case folding plus the
/// Latin-1/Latin-Extended accents TiDB's UCA table treats as the base letter
/// (`ä` folds to `a`). Matches `model::partition::ci_sort_key`.
pub fn ci_fold_str(text: &str) -> String {
    text.chars()
        .map(|c| {
            let lower = c.to_lowercase().next().unwrap_or(c);
            match lower {
                'à'..='å' | 'ā' | 'ă' | 'ą' => 'a',
                'ç' | 'ć' | 'č' => 'c',
                'è'..='ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
                'ì'..='ï' | 'ī' | 'ĭ' | 'į' => 'i',
                'ñ' | 'ń' | 'ň' => 'n',
                'ò'..='ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => 'o',
                'ù'..='ü' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => 'u',
                'ý' | 'ÿ' => 'y',
                'ś' | 'š' | 'ş' => 's',
                'ź' | 'ż' | 'ž' => 'z',
                'ł' => 'l',
                'đ' | 'ð' => 'd',
                'þ' => 't',
                'æ' => 'e',
                'œ' => 'o',
                other => other,
            }
        })
        .collect()
}

#[cfg(test)]
mod bit_cast_tests {
    use super::*;
    use crate::field_type::{FieldType, TYPE_BLOB, TYPE_STRING};

    #[test]
    fn bit_to_char_is_decimal() {
        let bit = Datum::Bit(vec![0x15]); // b'10101'
        let mut ft = FieldType::new_string();
        ft.tp = TYPE_STRING;
        ft.flen = 20;
        ft.charset = "utf8mb4".into();
        ft.collate = "utf8mb4_bin".into();
        let out = bit.cast(&ft).unwrap();
        assert_eq!(out, Datum::Bytes(b"21".to_vec()), "got {out:?}");
    }

    #[test]
    fn bit_to_blob_keeps_bytes() {
        let bit = Datum::Bit(vec![0x7a]); // x'7a'
        let ft = FieldType {
            tp: TYPE_BLOB,
            charset: "binary".into(),
            collate: "binary".into(),
            ..FieldType::default()
        };
        let out = bit.cast(&ft).unwrap();
        assert_eq!(out, Datum::Bytes(vec![0x7a]), "got {out:?}");
    }

    #[test]
    fn bit_to_binary_is_decimal() {
        let bit = Datum::Bit(vec![0x15]); // b'10101'
        let mut ft = FieldType::new_string();
        ft.tp = TYPE_STRING;
        ft.flen = 10;
        ft.charset = "binary".into();
        ft.collate = "binary".into();
        let out = bit.cast(&ft).unwrap();
        assert_eq!(
            out,
            Datum::Bytes(b"21\0\0\0\0\0\0\0\0".to_vec()),
            "got {out:?}"
        );
    }

    #[test]
    fn bit_to_varbinary_keeps_bytes() {
        // Hex literal into VARBINARY must keep raw bytes (TiDB BinaryLiteral),
        // not the unsigned decimal spelling used for BIT → CHAR/BINARY.
        let bit = Datum::Bit(vec![0x61, 0x78, 0x4f, 0x4b]); // x'61784f4b'
        let mut ft = FieldType::new_string();
        ft.tp = crate::field_type::TYPE_VAR_STRING;
        ft.flen = 23;
        ft.charset = "binary".into();
        ft.collate = "binary".into();
        let out = bit.cast(&ft).unwrap();
        assert_eq!(
            out,
            Datum::Bytes(vec![0x61, 0x78, 0x4f, 0x4b]),
            "got {out:?}"
        );
    }
}

/// CAST(TIME AS SIGNED): TiDB rounds the packed `HHMMSS.ffffff` value to the
/// nearest second (`12:59:59.999999` becomes `13:00:00` → `130000`).
fn time_cast_int(t: &crate::time::Time) -> Result<i64> {
    let mut t = *t;
    if t.micro >= 500_000 {
        t.micro = 0;
        t.second += 1;
        if t.second >= 60 {
            t.second -= 60;
            t.minute += 1;
            if t.minute >= 60 {
                t.minute -= 60;
                t.hour += 1;
            }
        }
    } else {
        t.micro = 0;
    }
    Ok(t.to_number())
}
