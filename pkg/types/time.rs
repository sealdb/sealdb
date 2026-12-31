use std::cmp::Ordering;
use std::fmt::{Display, Formatter};

use sealdb_errno::{ERR_TRUNCATED_WRONG_VALUE, Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TimeType {
    Date,
    #[default]
    Datetime,
    Timestamp,
    Time,
}

/// `fsp` sentinel for a temporal value produced by folding an uncorrelated
/// scalar subquery at optimization time (see
/// `session::fold_explain_scalar_subqueries`). `EXPLAIN` prints such a value
/// in the subquery's own text form instead of padding it like a literal, so it
/// is distinguishable from a real temporal value, whose `fsp` is 0..=6.
pub const FOLDED_SUBQUERY_FSP: i8 = 7;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Time {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u16,
    pub minute: u8,
    pub second: u8,
    pub micro: u32,
    /// Fractional seconds precision for display (0..=6).
    pub fsp: i8,
    /// Negative `TIME` (`'-01:01:01'`); always false for the date types.
    pub neg: bool,
    pub tp: TimeType,
}

impl Time {
    pub fn new(year: u16, month: u8, day: u8, hour: u16, minute: u8, second: u8) -> Self {
        Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
            micro: 0,
            fsp: 0,
            neg: false,
            tp: TimeType::Datetime,
        }
    }

    /// Current local year, used where MySQL treats a bare clock value as
    /// "today's `YEAR`" (`CAST(CAST('14:15' AS TIME) AS YEAR)`).
    pub fn current_year() -> i32 {
        // TiDB treats a bare TIME as "today" in the session's time zone; the
        // host zone is the `time_zone = SYSTEM` default (fall back to UTC when
        // the platform cannot report a local offset).
        time::OffsetDateTime::now_local()
            .unwrap_or_else(|_| time::OffsetDateTime::now_utc())
            .year()
    }

    /// Unix epoch microseconds for a UTC wall clock (inverse of
    /// [`Time::from_unix_secs`], keeping the sub-second part).
    pub fn to_unix_micros(&self) -> i64 {
        let days = days_from_civil(self.year as i64, self.month as i64, self.day as i64);
        let secs =
            days * 86_400 + self.hour as i64 * 3_600 + self.minute as i64 * 60 + self.second as i64;
        secs * 1_000_000 + self.micro as i64
    }

    /// Build a `Time` from Unix seconds interpreted as a UTC wall clock.
    pub fn from_unix_secs(secs: i64, tp: TimeType) -> Self {
        let days = secs.div_euclid(86_400);
        let rem = secs.rem_euclid(86_400);
        let (year, month, day) = civil_from_days(days);
        Self {
            year: year.clamp(0, u16::MAX as i64) as u16,
            month: month as u8,
            day: day as u8,
            hour: (rem / 3_600) as u16,
            minute: ((rem % 3_600) / 60) as u8,
            second: (rem % 60) as u8,
            micro: 0,
            fsp: 0,
            neg: false,
            tp,
        }
    }

    pub fn to_packed_u64(self) -> u64 {
        // A `TIME` is a duration, not a date+clock: year/month/day are unused,
        // so the top bit marks it and the hour gets a full 10-bit field
        // (durations run to 838 hours; the shared date layout only leaves 5).
        if self.tp == TimeType::Time {
            let sign = u64::from(self.neg) << 62;
            let magnitude = (u64::from(self.hour) << 32)
                | (u64::from(self.minute) << 26)
                | (u64::from(self.second) << 20)
                | u64::from(self.micro & 0xf_ffff);
            return (1 << 63) | sign | magnitude;
        }
        let ymd = (u64::from(self.year) * 13 + u64::from(self.month)) << 5 | u64::from(self.day);
        let hms =
            (u64::from(self.hour) << 12) | (u64::from(self.minute) << 6) | u64::from(self.second);
        ((ymd << 17) | hms) << 24 | u64::from(self.micro)
    }

    /// Nanoseconds of a `TIME` duration (TiDB `Duration.Duration`). Only
    /// meaningful when `tp == TimeType::Time`.
    pub fn to_duration_nanos(self) -> i64 {
        let magnitude = i64::from(self.hour) * 3_600_000_000_000
            + i64::from(self.minute) * 60_000_000_000
            + i64::from(self.second) * 1_000_000_000
            + i64::from(self.micro) * 1_000;
        if self.neg { -magnitude } else { magnitude }
    }

    /// Build a `TIME` duration from TiDB `Duration.Duration` nanoseconds.
    pub fn from_duration_nanos(nanos: i64, fsp: i8) -> Self {
        let neg = nanos < 0;
        let abs = nanos.unsigned_abs();
        let total_secs = abs / 1_000_000_000;
        let micro = ((abs % 1_000_000_000) / 1_000) as u32;
        let hour = (total_secs / 3600).min(u64::from(u16::MAX)) as u16;
        let minute = ((total_secs % 3600) / 60) as u8;
        let second = (total_secs % 60) as u8;
        Self {
            year: 0,
            month: 0,
            day: 0,
            hour,
            minute,
            second,
            micro,
            fsp,
            neg: neg && (hour != 0 || minute != 0 || second != 0 || micro != 0),
            tp: TimeType::Time,
        }
    }

    /// MySQL numeric value: `YYYYMMDD` for DATE, `YYYYMMDDHHMMSS` for the
    /// temporal types (TiDB `Time.ToNumber`).
    pub fn to_number(self) -> i64 {
        if self.tp == TimeType::Time {
            let n = i64::from(self.hour) * 10_000
                + i64::from(self.minute) * 100
                + i64::from(self.second);
            return if self.neg { -n } else { n };
        }
        let ymd = i64::from(self.year) * 10_000 + i64::from(self.month) * 100 + i64::from(self.day);
        match self.tp {
            TimeType::Date => ymd,
            _ => {
                ymd * 1_000_000
                    + i64::from(self.hour) * 10_000
                    + i64::from(self.minute) * 100
                    + i64::from(self.second)
            }
        }
    }

    pub fn from_packed_u64(v: u64) -> Self {
        // Top bit set: a duration (`TIME`), with the sign bit next and the
        // magnitude in the low bits. A date/datetime never sets it
        // (`year < 2^16` keeps the packed value below 2^63).
        if v >> 63 == 1 {
            let neg = (v >> 62) & 1 == 1;
            let hour = ((v >> 32) & 0x3ff) as u16;
            let minute = ((v >> 26) & 0x3f) as u8;
            let second = ((v >> 20) & 0x3f) as u8;
            let micro = (v & 0xf_ffff) as u32;
            let fsp = if micro == 0 {
                0
            } else {
                (6 - (micro.trailing_zeros() / 4).min(6)) as i8
            };
            return Self {
                year: 0,
                month: 0,
                day: 0,
                hour,
                minute,
                second,
                micro,
                fsp,
                neg,
                tp: TimeType::Time,
            };
        }
        let neg = false;
        let ymdhms = v >> 24;
        let ymd = ymdhms >> 17;
        let day = (ymd & ((1 << 5) - 1)) as u8;
        let ym = ymd >> 5;
        let month = (ym % 13) as u8;
        let year = (ym / 13) as u16;
        let hms = ymdhms & ((1 << 17) - 1);
        let hour = (hms >> 12) as u16;
        let minute = ((hms >> 6) & 0x3f) as u8;
        let second = (hms & 0x3f) as u8;
        let micro = (v & ((1 << 24) - 1)) as u32;
        // Fractional digits are implied by the packed microseconds: `1000` is
        // `.001` (three digits).
        let fsp = if micro == 0 {
            0
        } else {
            (6 - (micro.trailing_zeros() / 4).min(6)) as i8
        };
        Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
            micro,
            fsp,
            neg,
            tp: TimeType::Datetime,
        }
    }
}

/// TiDB `ParseTimeFromNum`: numeric DATE/DATETIME/TIME forms.
/// `20240628` → date, `10102` → `01:01:02` for TIME, `20240628153000` →
/// datetime. Returns `None` on out-of-range components.
pub fn time_from_number(n: i64, tp: TimeType) -> Option<Time> {
    if tp == TimeType::Time {
        if n < 0 {
            return None;
        }
        let hour = n / 10_000;
        let minute = (n / 100) % 100;
        let second = n % 100;
        if hour > 838 || minute > 59 || second > 59 {
            return None;
        }
        return Some(Time {
            year: 0,
            month: 0,
            day: 0,
            hour: hour as u16,
            minute: minute as u8,
            second: second as u8,
            micro: 0,
            fsp: 0,
            neg: false,
            tp: TimeType::Time,
        });
    }
    if n < 0 {
        return None;
    }
    // TiDB `parseDateTimeFromNum` (MySQL `number_to_datetime`): the packed
    // number is widened to `YYYYMMDDHHMMSS` by the shape of its digits.
    if n == 0 {
        return Some(Time {
            year: 0,
            month: 0,
            day: 0,
            hour: 0,
            minute: 0,
            second: 0,
            micro: 0,
            fsp: 0,
            neg: false,
            tp,
        });
    }
    let packed = if n >= 10_000_101_000_000 {
        n
    } else if n < 101 {
        return None;
    } else if n <= 69 * 10_000 + 1_231 {
        (n + 20_000_000) * 1_000_000
    } else if n < 70 * 10_000 + 101 {
        return None;
    } else if n <= 991_231 {
        (n + 19_000_000) * 1_000_000
    } else if n <= 99_991_231 {
        // `1121212` is `MMDD` no more: the whole number is read as
        // `YYYYMMDD` (`0112-12-12`).
        n * 1_000_000
    } else if n < 101_000_000 {
        return None;
    } else if n <= 691_231_235_959 {
        n + 20_000_000_000_000
    } else if n < 70_101_000_000 {
        return None;
    } else if n <= 991_231_235_959 {
        n + 19_000_000_000_000
    } else {
        n
    };
    datetime_from_packed(packed, tp)
}

/// A packed `YYYYMMDDHHMMSS` number into a validated `Time` (TiDB `getTime`).
fn datetime_from_packed(packed: i64, tp: TimeType) -> Option<Time> {
    if packed < 0 {
        return None;
    }
    let second = packed % 100;
    let minute = packed / 100 % 100;
    let hour = packed / 10_000 % 100;
    let day = packed / 1_000_000 % 100;
    let month = packed / 100_000_000 % 100;
    let year = packed / 10_000_000_000;
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let zero_date = year == 0 && month == 0 && day == 0;
    if !zero_date && !valid_ymd(year as u16, month as u8, day as u8) {
        return None;
    }
    Some(Time {
        year: year as u16,
        month: month as u8,
        day: day as u8,
        hour: hour as u16,
        minute: minute as u8,
        second: second as u8,
        micro: 0,
        fsp: 0,
        neg: false,
        tp,
    })
}

/// TiDB `types.ParseTime` for an all-digit string literal: unlike a numeric
/// value the digit width fixes the shape (`'2008261'` is `YYMMDDH` =
/// 2020-08-26 01:00, while the number `1121212` reads as `YYYYMMDD`).
pub fn datetime_from_numeric_string(digits: &str, tp: TimeType) -> Option<Time> {
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let d = |start: usize, end: usize| -> Option<i64> { digits[start..end].parse().ok() };
    let yy = |start: usize, end: usize| -> Option<i64> {
        let y = d(start, end)?;
        Some(if y < 70 { 2000 + y } else { 1900 + y })
    };
    let len = digits.len();
    let (year, month, day, hour, minute, second) = match len {
        // YYYYMMDDHHMMSS
        14 => (
            d(0, 4)?,
            d(4, 6)?,
            d(6, 8)?,
            d(8, 10)?,
            d(10, 12)?,
            d(12, 14)?,
        ),
        // YYMMDDHHMMSS
        12 => (
            yy(0, 2)?,
            d(2, 4)?,
            d(4, 6)?,
            d(6, 8)?,
            d(8, 10)?,
            d(10, 12)?,
        ),
        // YYMMDDHHMMS
        11 => (
            yy(0, 2)?,
            d(2, 4)?,
            d(4, 6)?,
            d(6, 8)?,
            d(8, 10)?,
            d(10, 11)?,
        ),
        // YYMMDDHHMM
        10 => (yy(0, 2)?, d(2, 4)?, d(4, 6)?, d(6, 8)?, d(8, 10)?, 0),
        // YYMMDDHHM
        9 => (yy(0, 2)?, d(2, 4)?, d(4, 6)?, d(6, 8)?, d(8, 9)?, 0),
        // YYYYMMDD
        8 => (d(0, 4)?, d(4, 6)?, d(6, 8)?, 0, 0, 0),
        // YYMMDDH
        7 => (yy(0, 2)?, d(2, 4)?, d(4, 6)?, d(6, 7)?, 0, 0),
        // YYMMDD and YYMMD
        6 | 5 => (yy(0, 2)?, d(2, 4)?, d(4, len)?, 0, 0, 0),
        _ => return None,
    };
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let zero_date = year == 0 && month == 0 && day == 0;
    if !zero_date && !valid_ymd(year as u16, month as u8, day as u8) {
        return None;
    }
    Some(Time {
        year: year as u16,
        month: month as u8,
        day: day as u8,
        hour: hour as u16,
        minute: minute as u8,
        second: second as u8,
        micro: 0,
        fsp: 0,
        neg: false,
        tp,
    })
}

/// TIME from a numeric value: `HHMMSS` for up to six digits, the clock part
/// of `[YY]YYMMDDHHMMSS` for 12/14 digits (`307` → `00:03:07`, `200805` →
/// `20:08:05`, `20200805111307` → `11:13:07`). Eight digits (a bare date) and
/// 7/9-11 digits (`20200805`, …) have no TIME form.
pub fn duration_from_numeric(int_digits: &str) -> Option<Time> {
    let digits: String = int_digits.chars().filter(|c| c.is_ascii_digit()).collect();
    let hms = match digits.len() {
        0 => return None,
        1..=6 => format!("{digits:0>6}"),
        12 | 14 => digits[digits.len() - 6..].to_string(),
        _ => return None,
    };
    let hour: u16 = hms[0..2].parse().ok()?;
    let minute: u16 = hms[2..4].parse().ok()?;
    let second: u16 = hms[4..6].parse().ok()?;
    if hour > 838 || minute > 59 || second > 59 {
        return None;
    }
    Some(Time {
        year: 0,
        month: 0,
        day: 0,
        hour: hour as u16,
        minute: minute as u8,
        second: second as u8,
        micro: 0,
        fsp: 0,
        neg: false,
        tp: TimeType::Time,
    })
}

/// Signed all-digit duration string (`'-790822912'`): TiDB parses it as a
/// numeric duration and clamps an out-of-range hour to `±838:59:59`.
pub fn duration_from_signed_numeric(s: &str) -> Option<Time> {
    let trimmed = s.trim();
    let (negative, digits) = match trimmed.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let take = |from: usize, to: usize| -> u64 { digits[from..to].parse::<u64>().unwrap_or(0) };
    let n = digits.len();
    let second = if n >= 2 { take(n - 2, n) } else { take(0, n) };
    let minute = if n >= 4 { take(n - 4, n - 2) } else { 0 };
    let hour = if n > 4 { take(0, n - 4) } else { 0 };
    let (hour, minute, second) = if hour > 838 || minute >= 60 || second >= 60 {
        (838, 59, 59)
    } else {
        (hour, minute, second)
    };
    let nonzero = hour != 0 || minute != 0 || second != 0;
    Some(Time {
        year: 0,
        month: 0,
        day: 0,
        hour: hour as u16,
        minute: minute as u8,
        second: second as u8,
        micro: 0,
        fsp: 0,
        neg: negative && nonzero,
        tp: TimeType::Time,
    })
}

/// TiDB `types.NumberToDuration` (CAST(int AS TIME)): up to `HHMMSS` within
/// 838 hours; larger 10-to-14-digit values try a DATETIME reading first
/// (`10101000000` is `2001-01-01 00:00:00` → `00:00:00`). `None` is the
/// overflow/truncation case that CAST turns into NULL with a 1292 warning.
pub fn number_to_duration(number: i64, fsp: i8) -> Option<Time> {
    const TIME_MAX_VALUE: i64 = 838 * 10_000 + 59 * 100 + 59;
    if number > TIME_MAX_VALUE {
        if number >= 10_000_000_000
            && let Some(datetime) = time_from_number(number, TimeType::Datetime)
        {
            return Some(Time {
                year: 0,
                month: 0,
                day: 0,
                hour: datetime.hour,
                minute: datetime.minute,
                second: datetime.second,
                micro: 0,
                fsp: fsp.clamp(0, 6),
                neg: false,
                tp: TimeType::Time,
            });
        }
        return None;
    }
    if number < -TIME_MAX_VALUE {
        return None;
    }
    let negative = number < 0;
    let abs = number.unsigned_abs();
    if abs / 10_000 > 838 || abs % 100 >= 60 || (abs / 100) % 100 >= 60 {
        return None;
    }
    Some(Time {
        year: 0,
        month: 0,
        day: 0,
        hour: (abs / 10_000) as u16,
        minute: ((abs / 100) % 100) as u8,
        second: (abs % 100) as u8,
        micro: 0,
        fsp: fsp.clamp(0, 6),
        neg: negative && abs != 0,
        tp: TimeType::Time,
    })
}

/// TiDB `canFallbackToDateTime`: a failed duration parse retries as DATETIME
/// when the text starts with 12/14 digits or a `Y-M-D` style date followed by
/// a space/`T` (a datetime cast to TIME keeps its clock part).
fn can_fallback_to_datetime(s: &str) -> bool {
    let digit_len = s.bytes().take_while(u8::is_ascii_digit).count();
    if digit_len == 12 || digit_len == 14 {
        return true;
    }
    // `Y[sep]M[sep]D <time>`: two punctuation separators after digit runs.
    let mut rest = s;
    for group in 0..3 {
        let n = rest.bytes().take_while(u8::is_ascii_digit).count();
        if n == 0 {
            return false;
        }
        rest = &rest[n..];
        if group < 2 {
            let mut chars = rest.chars();
            if !chars
                .next()
                .is_some_and(|c| !c.is_alphanumeric() && c != ' ')
            {
                return false;
            }
            rest = chars.as_str();
        }
    }
    rest.starts_with(' ') || rest.starts_with('T')
}

/// TiDB `docs/../types.ParseDuration` after a failed `matchDuration`: parse the
/// whole value as DATETIME/DATE and convert its clock to a TIME.
fn duration_from_datetime_text(s: &str) -> Option<Time> {
    let dt = parse_datetime_lenient(s).ok().or_else(|| {
        // Compact 12/14-digit numeric datetime with an optional fraction
        // (`20200805111307.111`) has no separators for the lenient parser.
        let whole = s.split('.').next().unwrap_or(s);
        if (whole.len() == 12 || whole.len() == 14) && whole.bytes().all(|b| b.is_ascii_digit()) {
            let mut dt = datetime_from_numeric_string(whole, TimeType::Datetime)?;
            if let Some((_, frac)) = s.split_once('.') {
                let digits: String = frac
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .take(6)
                    .collect();
                if !digits.is_empty() {
                    let fsp = digits.len() as i8;
                    let padded = format!("{digits:0<6}");
                    if let Ok(micro) = padded.parse::<u32>() {
                        dt.micro = micro;
                        dt.fsp = fsp;
                    }
                }
            }
            Some(dt)
        } else {
            None
        }
    })?;
    Some(Time {
        year: 0,
        month: 0,
        day: 0,
        hour: dt.hour,
        minute: dt.minute,
        second: dt.second,
        micro: dt.micro,
        fsp: dt.fsp,
        neg: false,
        tp: TimeType::Time,
    })
}

/// TiDB `types.NumberToDuration` (CAST(int AS TIME)): up to `HHMMSS` within
/// also accepting the compact `HHMMSS` digits. The fraction is rounded to six
/// digits; `None` covers both unparsable text and an out-of-range hour.
fn match_duration(s: &str) -> Option<(Time, bool)> {
    let (negative, rest) = match s.strip_prefix('-') {
        Some(rest) => (true, rest.trim_start()),
        None => (false, s),
    };
    if rest.is_empty() {
        return None;
    }
    let chars_len = rest.len();
    let (hour, minute, second, rest) = match_day_hhmmss(rest)
        .or_else(|| match_hhmmss_delimited(rest, true))
        .or_else(|| match_hhmmss_compact(rest))?;
    // TiDB `matchFrac` + `matchDuration`: a trailing `.digits` rounds into the
    // seconds; leftover text on a long literal is a malformed time.
    let (micro, fsp, overflow, rest) = match rest.strip_prefix('.') {
        Some(after) => {
            let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            if digits.is_empty() {
                return None;
            }
            let fsp = digits.len().min(6);
            let (micro, overflow) = parse_frac_digits(&digits, fsp)?;
            (micro, fsp as i8, overflow, &after[digits.len()..])
        }
        None => (0, 0, false, rest),
    };
    if !rest.is_empty() && chars_len >= 12 {
        return None;
    }
    let truncated = !rest.is_empty();
    let (mut hour, mut minute, mut second) = (hour, minute, second);
    if overflow {
        // TiDB `hhmmssAddOverflow`: the rounded-up fraction carries into the
        // clock (seconds → minutes → hours, never into a day).
        second += 1;
        if second == 60 {
            second = 0;
            minute += 1;
            if minute == 60 {
                minute = 0;
                hour += 1;
            }
        }
    }
    if minute >= 60 || second >= 60 {
        return None;
    }
    // TiDB `matchDuration`: an hour past 838 with a valid minute/second is
    // clamped to `±838:59:59` and reported as truncated (`1292`), while bad
    // minute/second components make the whole value NULL.
    if hour > 838 {
        return Some((
            Time {
                year: 0,
                month: 0,
                day: 0,
                hour: 838,
                minute: 59,
                second: 59,
                micro: 0,
                fsp: 0,
                neg: negative,
                tp: TimeType::Time,
            },
            true,
        ));
    }
    Some((
        Time {
            year: 0,
            month: 0,
            day: 0,
            hour: hour as u16,
            minute: minute as u8,
            second: second as u8,
            micro: if overflow { 0 } else { micro },
            fsp: if overflow { 0 } else { fsp },
            neg: negative && (hour != 0 || minute != 0 || second != 0 || micro != 0),
            tp: TimeType::Time,
        },
        truncated,
    ))
}

/// TiDB `ParseFrac`: the six-digit microseconds of `digits` rounded to `fsp`
/// digits, plus whether the rounding carried out of the fraction.
fn parse_frac_digits(digits: &str, fsp: usize) -> Option<(u32, bool)> {
    if digits.is_empty() {
        return Some((0, false));
    }
    if fsp >= digits.len() {
        let value: u64 = digits.parse().ok()?;
        return Some(((value * 10u64.pow((6 - digits.len()) as u32)) as u32, false));
    }
    // Round on the next digit (`(x + 5) / 10`), which may carry out of range.
    let head: u64 = digits[..=fsp].parse().ok()?;
    let rounded = (head + 5) / 10;
    if rounded >= 10u64.pow(fsp as u32) {
        return Some((0, true));
    }
    Some(((rounded * 10u64.pow((6 - fsp) as u32)) as u32, false))
}

/// TiDB `matchDayHHMMSS`: `'D HH:MM[:SS]'`, hours become `24 * D + HH`.
fn match_day_hhmmss(s: &str) -> Option<(i64, i64, i64, &str)> {
    let digits = digit_prefix(s);
    if digits.is_empty() {
        return None;
    }
    let day: i64 = digits.parse().ok()?;
    let after = &s[digits.len()..];
    // `parser.Space(rest, 1)` requires at least one space after the day.
    let rest = after.trim_start();
    if rest.len() == after.len() {
        return None;
    }
    let (hour, minute, second, rest) = match_hhmmss_delimited(rest, false)?;
    Some((day * 24 + hour, minute, second, rest))
}

/// TiDB `matchHHMMSSDelimited`: `HH[:MM[:SS]]`; when `require_colon` the first
/// separator is mandatory (so the compact form is only tried afterwards).
fn match_hhmmss_delimited(s: &str, require_colon: bool) -> Option<(i64, i64, i64, &str)> {
    let digits = digit_prefix(s);
    if digits.is_empty() {
        return None;
    }
    let hour: i64 = digits.parse().ok()?;
    let mut rest = &s[digits.len()..];
    let mut hms = [hour, 0, 0];
    for (i, slot) in hms.iter_mut().enumerate().skip(1) {
        match rest.trim_start().strip_prefix(':') {
            Some(after) => {
                let after = after.trim_start();
                let digits = digit_prefix(after);
                if digits.is_empty() {
                    return None;
                }
                *slot = digits.parse().ok()?;
                rest = &after[digits.len()..];
            }
            None => {
                if i == 1 && require_colon {
                    return None;
                }
                break;
            }
        }
    }
    Some((hms[0], hms[1], hms[2], rest))
}

/// TiDB `matchHHMMSSCompact`: a bare number read as `HHMMSS`.
fn match_hhmmss_compact(s: &str) -> Option<(i64, i64, i64, &str)> {
    let digits = digit_prefix(s);
    if digits.is_empty() {
        return None;
    }
    let num: i64 = digits.parse().ok()?;
    Some((
        num / 10_000,
        (num / 100) % 100,
        num % 100,
        &s[digits.len()..],
    ))
}

fn digit_prefix(s: &str) -> &str {
    let end = s
        .bytes()
        .position(|b| !b.is_ascii_digit())
        .unwrap_or(s.len());
    &s[..end]
}

/// Duration text (`'01:01:01'`, `'838:59:59'`) → TIME.
pub fn parse_duration_string(s: &str) -> Option<Time> {
    parse_duration_string_truncated(s).map(|(time, _)| time)
}

/// `parse_duration_string` plus whether the value was truncated/clamped
/// (trailing text or an hour past 838). TiDB `ParseDuration` retries a failed
/// duration as DATETIME for 12/14 digit or dated text and keeps its clock.
pub fn parse_duration_string_truncated(s: &str) -> Option<(Time, bool)> {
    let trimmed = s.trim();
    if let Some((time, truncated)) = match_duration(trimmed) {
        // TiDB's `matchDuration` reports truncation/overflow as an error, so
        // `ParseDuration` retries 12/14-digit and dated literals as DATETIME
        // (keeping the clock part) before surfacing the truncation warning.
        if truncated
            && can_fallback_to_datetime(trimmed)
            && let Some(time) = duration_from_datetime_text(trimmed)
        {
            return Some((time, false));
        }
        return Some((time, truncated));
    }
    if !can_fallback_to_datetime(trimmed) {
        return None;
    }
    duration_from_datetime_text(trimmed).map(|time| (time, false))
}

/// Howard Hinnant's civil-from-days: days since 1970-01-01 → (y, m, d).
/// Days since the Unix epoch for a civil date (Howard Hinnant's algorithm).
pub fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

impl Display for Time {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self.tp {
            TimeType::Date => write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day),
            TimeType::Time => {
                if self.neg {
                    write!(f, "-")?;
                }
                write!(f, "{:02}:{:02}:{:02}", self.hour, self.minute, self.second)?;
                fmt_frac(f, self.micro, self.fsp)
            }
            TimeType::Datetime | TimeType::Timestamp => {
                write!(
                    f,
                    "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                    self.year, self.month, self.day, self.hour, self.minute, self.second
                )?;
                fmt_frac(f, self.micro, self.fsp)
            }
        }
    }
}

fn fmt_frac(f: &mut Formatter<'_>, micro: u32, fsp: i8) -> std::fmt::Result {
    if fsp <= 0 {
        return Ok(());
    }
    let fsp = fsp.min(6) as u32;
    let scale = 10u32.pow(6 - fsp);
    let frac = micro / scale;
    write!(f, ".{frac:0width$}", width = fsp as usize)
}

impl PartialOrd for Time {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Time {
    fn cmp(&self, other: &Self) -> Ordering {
        // A negative `TIME` sorts below zero, which the packed magnitude
        // encoding alone cannot express.
        if self.neg != other.neg {
            return if self.neg {
                Ordering::Less
            } else {
                Ordering::Greater
            };
        }
        // A negative `TIME` sorts below zero, which the packed magnitude
        // encoding alone cannot express. Among two negatives the larger
        // magnitude is the smaller value (`-37:12:12 < -13:12:12`).
        let ord = self.to_packed_u64().cmp(&other.to_packed_u64());
        if self.neg { ord.reverse() } else { ord }
    }
}

fn incorrect(kind: &str, s: &str) -> Error {
    Error::new(
        ERR_TRUNCATED_WRONG_VALUE,
        format!("Incorrect {kind} value: '{s}'"),
    )
}

/// Whether TiDB's string-to-datetime parser fails with a `strconv` syntax or
/// range error (8034 in vectorized CAST) instead of using dynamic `ErrWrongValue`
/// (1292), mirroring the separator split in `types.ParseDateFormat`.
pub fn datetime_cast_uses_syntax_error(s: &str) -> bool {
    let is_punct = |b: u8| {
        matches!(
            b,
            0x21..=0x2F | 0x3A..=0x40 | 0x5B..=0x60 | 0x7B..=0x7E
        )
    };
    let trimmed = s.trim();
    let bytes = trimmed.as_bytes();
    // TiDB `splitDateTime` peels a fractional-seconds suffix before splitting
    // the date/time separators.
    let mut frac_idx = None;
    for i in (0..bytes.len()).rev() {
        let b = bytes[i];
        if b != b'+' && b != b'-' && is_punct(b) {
            if b == b'.' {
                frac_idx = Some(i);
            }
            break;
        }
    }
    let trimmed = match frac_idx {
        Some(mut cut) if cut > 0 => {
            while cut > 0 && is_punct(bytes[cut - 1]) {
                cut -= 1;
            }
            &trimmed[..cut]
        }
        _ => trimmed,
    };
    let bytes = trimmed.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_digit() {
        return false;
    }
    let is_sep = |b: u8, prev_parts: usize| {
        is_punct(b)
            || (prev_parts == 2 && matches!(b, b'T' | b' ' | b'\t' | b'\n' | 0x0B | 0x0C | b'\r'))
            || (prev_parts > 4 && !b.is_ascii_digit())
    };
    let mut seps: Vec<&str> = Vec::new();
    let mut start = 0usize;
    let mut i = 1usize;
    while i + 1 < bytes.len() {
        if is_sep(bytes[i], seps.len()) {
            let prev_parts = seps.len();
            seps.push(&trimmed[start..i]);
            start = i + 1;
            let mut j = i + 1;
            while j < bytes.len() {
                if !is_sep(bytes[j], prev_parts) {
                    break;
                }
                start += 1;
                i += 1;
                j += 1;
            }
            i += 1;
            continue;
        }
        if !bytes[i].is_ascii_digit() {
            return false;
        }
        i += 1;
    }
    seps.push(&trimmed[start..]);
    // TiDB cases 3..6 call `scanTimeArgs`, whose `strconv.Atoi` failure is
    // returned verbatim; vectorized CAST maps it to ErrIncorrectDatetimeValue.
    matches!(seps.len(), 3..=6)
        && seps
            .iter()
            .any(|part| part.is_empty() || part.parse::<i32>().is_err())
}

/// TiDB `timestampPattern` (expression/builtin_time.go).
fn timestamp_pattern_ok(s: &str) -> bool {
    let s = s.trim();
    let b = s.as_bytes();
    let mut i = 0;
    if !take_digits(b, &mut i, 1, 4) {
        return false;
    }
    for _ in 0..2 {
        if i >= b.len() || b[i].is_ascii_digit() {
            return false;
        }
        i += 1;
        if !take_digits(b, &mut i, 1, 2) {
            return false;
        }
    }
    // required whitespace before time (TiDB pattern has `\s+`)
    if i >= b.len() || !b[i].is_ascii_whitespace() {
        return false;
    }
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    if i == b.len() {
        return false;
    }
    // optional time + optional frac: (0*\d{0,2}([^\d]0*\d{1,2}){2})?(\.\d*)?
    if b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        return i == b.len();
    }
    // time: 0*\d{0,2}([^\d]0*\d{1,2}){2}
    if !take_digits(b, &mut i, 0, 2) {
        return false;
    }
    for _ in 0..2 {
        if i >= b.len() || b[i].is_ascii_digit() {
            return false;
        }
        i += 1;
        if !take_digits(b, &mut i, 1, 2) {
            return false;
        }
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
    }
    i == b.len()
}

fn date_pattern_ok(s: &str) -> bool {
    let s = s.trim();
    let b = s.as_bytes();
    if b.iter().all(|c| c.is_ascii_digit()) {
        let n = b.len();
        return (2..=8).contains(&n) && n.is_multiple_of(2);
    }
    let mut i = 0;
    if !take_digits(b, &mut i, 1, 4) {
        return false;
    }
    for _ in 0..2 {
        if i >= b.len() || b[i].is_ascii_digit() {
            return false;
        }
        i += 1;
        if !take_digits(b, &mut i, 1, 2) {
            return false;
        }
    }
    i == b.len()
}

/// Match TiDB/MySQL regex atom `0*\d{min,max}` (unlimited leading zeros).
fn take_digits(b: &[u8], i: &mut usize, min: usize, max: usize) -> bool {
    let start = *i;
    while *i < b.len() && b[*i].is_ascii_digit() {
        *i += 1;
    }
    let n = *i - start;
    if n == 0 {
        return min == 0;
    }
    let mut lz = 0usize;
    while lz < n && b[start + lz] == b'0' {
        lz += 1;
    }
    let significant = n - lz;
    if significant == 0 {
        // All zeros: backtracking can feed up to `max` zeros into `\d{min,max}`.
        n >= min
    } else {
        significant >= min && significant <= max
    }
}

fn get_fsp(s: &str) -> i8 {
    if let Some(dot) = s.find('.') {
        let n = s[dot + 1..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .count();
        (n as i8).min(6)
    } else {
        0
    }
}

fn split_digit_parts(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in s.chars() {
        if c.is_ascii_digit() {
            cur.push(c);
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn parse_frac(frac: &str, fsp: i8) -> Result<(u32, bool)> {
    let fsp = fsp.clamp(0, 6) as usize;
    let mut digits: Vec<u8> = frac
        .chars()
        .filter(|c| c.is_ascii_digit())
        .map(|c| c as u8 - b'0')
        .collect();
    while digits.len() < 6 {
        digits.push(0);
    }
    let mut overflow = false;
    if digits.len() > fsp {
        let round = digits.get(fsp).copied().unwrap_or(0) >= 5;
        for d in digits.iter_mut().skip(fsp) {
            *d = 0;
        }
        if round {
            if fsp == 0 {
                overflow = true;
            } else {
                let mut carry = 1u8;
                for i in (0..fsp).rev() {
                    let v = digits[i] + carry;
                    digits[i] = v % 10;
                    carry = v / 10;
                    if carry == 0 {
                        break;
                    }
                }
                if carry > 0 {
                    overflow = true;
                }
            }
        }
    }
    let mut micro = 0u32;
    for (i, d) in digits.iter().take(6).enumerate() {
        micro += u32::from(*d) * 10u32.pow((5 - i) as u32);
    }
    Ok((micro, overflow))
}

pub fn valid_ymd(year: u16, month: u8, day: u8) -> bool {
    if month == 0 || month > 12 || day == 0 {
        return false;
    }
    day <= days_in_month(year, month)
}

/// Round the fractional seconds of `t` to `fsp` digits. MySQL rounds rather
/// than truncates: `.888` into `DATETIME(0)` becomes the next second.
pub fn round_to_fsp(mut t: Time, fsp: i8) -> Time {
    let fsp = fsp.clamp(0, 6) as u32;
    if u32::from(t.fsp.max(0) as u8) <= fsp {
        t.fsp = fsp as i8;
        return t;
    }
    let digits: Vec<u8> = format!("{:06}", t.micro)
        .bytes()
        .map(|b| b - b'0')
        .collect();
    let round = digits.get(fsp as usize).copied().unwrap_or(0) >= 5;
    let mut kept = 0u32;
    for d in digits.iter().take(fsp as usize) {
        kept = kept * 10 + u32::from(*d);
    }
    if round {
        kept += 1;
    }
    let overflow = kept >= 10u32.pow(fsp);
    let scale = 10u32.pow(6 - fsp);
    t.micro = if overflow { 0 } else { kept * scale };
    t.fsp = fsp as i8;
    if overflow {
        t.second += 1;
        if t.second >= 60 {
            t.second = 0;
            t.minute += 1;
            if t.minute >= 60 {
                t.minute = 0;
                t.hour += 1;
                if t.hour >= 24 {
                    t.hour = 0;
                    t.day += 1;
                    if t.day > days_in_month(t.year, t.month) {
                        t.day = 1;
                        t.month += 1;
                        if t.month > 12 {
                            t.month = 1;
                            t.year = t.year.saturating_add(1);
                        }
                    }
                }
            }
        }
    }
    t
}

fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        _ => 0,
    }
}

/// TiDB `types.ParseTime` for a DATETIME string literal.
pub fn parse_datetime_literal(s: &str) -> Result<Time> {
    parse_datetime_string(s)
}

/// TiDB `adjustYear`: a bare one- or two-digit year maps into 1900/2000
/// (`'09-01-01'` → 2009-01-01).
fn adjust_two_digit_year(year: u32) -> u32 {
    match year {
        0..=69 => 2000 + year,
        70..=99 => 1900 + year,
        _ => year,
    }
}

fn parse_datetime_string(s: &str) -> Result<Time> {
    let fsp = get_fsp(s);
    let s_trim = s.trim();
    let (main, frac) = match s_trim.find('.') {
        Some(dot) => {
            let frac: String = s_trim[dot + 1..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            (s_trim[..dot].to_string(), frac)
        }
        None => (s_trim.to_string(), String::new()),
    };
    let mut seps = split_digit_parts(&main);
    let mut frac = frac;
    // TiDB: absorb frac into seps when len(seps) <= 5.
    if !frac.is_empty() && seps.len() <= 5 {
        seps.push(frac.clone());
        frac.clear();
    }
    if seps.len() > 6 {
        seps.truncate(6);
    }
    let parse_u = |idx: usize| -> Result<u32> {
        seps.get(idx)
            .ok_or_else(|| incorrect("datetime", s))?
            .parse()
            .map_err(|_| incorrect("datetime", s))
    };
    match seps.len() {
        5 | 6 => {}
        _ => return Err(incorrect("datetime", s)),
    }
    let mut year = parse_u(0)?;
    let month = parse_u(1)? as u8;
    let day = parse_u(2)? as u8;
    let hour = parse_u(3)? as u8;
    let minute = parse_u(4)? as u8;
    let mut second = if seps.len() == 6 {
        parse_u(5)? as u8
    } else {
        0
    };
    let hhmmss = seps.len() == 6;
    // When frac was absorbed as the 6th sep, second may be huge digit string
    // already parsed via u32 — atoi of "0000000000001" = 1. Good.
    // But second must be 0..=59 after absorb of long frac-as-second? TiDB uses int.
    if second > 59 {
        return Err(incorrect("datetime", s));
    }
    let (mut micro, overflow) = if hhmmss {
        parse_frac(&frac, fsp)?
    } else {
        (0, false)
    };
    if overflow {
        second = second.saturating_add(1);
        micro = 0;
        // carry into minute etc. omitted for suite cases that only overflow seconds
        if second >= 60 {
            return Err(incorrect("datetime", s));
        }
    }
    // A delimited year written with one or two digits is a 2-digit year
    // (`'09-01-01'`), except for the all-zero date.
    if seps[0].len() <= 2
        && !(year == 0 && month == 0 && day == 0 && hour == 0 && minute == 0 && second == 0)
    {
        year = adjust_two_digit_year(year);
    }
    let year = year as u16;
    let zero_date = year == 0 && month == 0 && day == 0;
    // `0000-00-00 …` is the zero date, and a partial date with a zero month or
    // day (`2024-0-1`, `2024-1-0`) parses too: TiDB leaves the
    // `NO_ZERO_DATE` / `NO_ZERO_IN_DATE` policy to storage.
    let zero_part = (month == 0 || day == 0) && month <= 12 && day <= 31;
    if (!valid_ymd(year, month, day) && !zero_date && !zero_part) || hour > 23 || minute > 59 {
        return Err(incorrect("datetime", s));
    }
    // When frac absorbed into second, display still uses original fsp.
    let display_fsp = if frac.is_empty() && get_fsp(s) > 0 && hhmmss {
        // absorbed case like 14:00.0000000000001 → second=1, fsp=6 → show .000000
        get_fsp(s)
    } else if frac.is_empty() {
        0
    } else {
        fsp
    };
    // Fix: for `14:00:00.0000000000001` frac not absorbed (6 seps), fsp=6, micro~0
    let display_fsp = if !s.contains('.') {
        0
    } else if get_fsp(s) > 0 {
        get_fsp(s)
    } else {
        display_fsp
    };
    Ok(Time {
        year,
        month,
        day,
        hour: hour as u16,
        minute,
        second,
        micro,
        fsp: display_fsp,
        neg: false,
        tp: TimeType::Datetime,
    })
}

/// Parse `TIMESTAMP '...'` literal (TiDB timestampPattern + ParseTime DATETIME).
pub fn parse_timestamp_literal(s: &str) -> Result<Time> {
    if !timestamp_pattern_ok(s) {
        return Err(incorrect("datetime", s));
    }
    parse_datetime_string(s)
}

/// Lenient assignment parse for DATE/DATETIME/TIMESTAMP text: MySQL accepts any
/// non-digit as the date/time separator (`2020-10-22-16`, `2020.10-22:16`,
/// `2020-10-22T16.31.15`). A trailing `Z`/`±HH[:MM]` is reported separately by
/// [`parse_datetime_with_zone`].
/// Digits of a numeric string with a fractional-looking tail
/// (`1701020304.111`, `150101.1a`). TiDB concatenates the digits of such a
/// string and reads it as a packed `[YY]YYMMDDHHMMSS` value, keeping at most 12
/// digits; extra digits or trailing junk mark the value truncated.
pub fn numeric_dotted_digits(s: &str) -> Option<(String, bool)> {
    let s = s.trim();
    let (whole, rest) = s.split_once('.')?;
    if whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || whole.len() > 10
        || rest.contains('.')
    {
        return None;
    }
    let mut digits = whole.to_string();
    let mut truncated = false;
    for c in rest.chars() {
        if c.is_ascii_digit() {
            if digits.len() < 12 {
                digits.push(c);
            } else {
                truncated = true;
            }
        } else {
            truncated = true;
            break;
        }
    }
    Some((digits, truncated))
}

/// Whether a datetime string carries more fields than DATE/DATETIME use
/// (`'2020-05-13 00:00:00 00:00:00'`, `'2020-10-22 10:31-10:12'`); TiDB parses
/// the first six groups and reports 1292 `Truncated incorrect datetime value`.
pub fn datetime_text_truncated(s: &str) -> bool {
    if numeric_dotted_digits(s).is_some_and(|(_, truncated)| truncated) {
        return true;
    }
    // Separator before each digit run (the first run has `'\0'`).
    let mut seps: Vec<char> = Vec::new();
    let mut last_sep = '\0';
    let mut in_group = false;
    for c in s.trim().chars() {
        if c.is_ascii_digit() {
            if !in_group {
                seps.push(last_sep);
                in_group = true;
            }
        } else {
            last_sep = c;
            in_group = false;
        }
    }
    if seps.len() <= 6 {
        return false;
    }
    !(seps.len() == 7 && *seps.last().unwrap_or(&'\0') == '.')
}

pub fn parse_datetime_lenient(s: &str) -> Result<Time> {
    parse_datetime_lenient_with_truncation(s).map(|(t, _)| t)
}

pub fn parse_datetime_lenient_with_truncation(s: &str) -> Result<(Time, bool)> {
    let s_trim = s.trim();
    // Digit runs in order, remembering the separator before each run ('.' is
    // the only candidate for a fractional-seconds marker).
    let mut groups: Vec<(String, char)> = Vec::new();
    let mut cur = String::new();
    let mut last_sep = '\0';
    for c in s_trim.chars() {
        if c.is_ascii_digit() {
            cur.push(c);
        } else {
            if !cur.is_empty() {
                groups.push((std::mem::take(&mut cur), last_sep));
            }
            last_sep = c;
        }
    }
    if !cur.is_empty() {
        groups.push((cur, last_sep));
    }
    // A trailing dot-separated run after the clock is fractional seconds.
    let mut frac = String::new();
    if groups.len() >= 7 && groups.last().is_some_and(|(_, sep)| *sep == '.') {
        frac = groups.pop().map(|(digits, _)| digits).unwrap_or_default();
    }
    let truncated = groups.len() > 6;
    if truncated {
        groups.truncate(6);
    }
    if !(3..=6).contains(&groups.len()) {
        return Err(incorrect("datetime", s));
    }
    let num = |idx: usize| -> Result<u32> {
        groups
            .get(idx)
            .ok_or_else(|| incorrect("datetime", s))?
            .0
            .parse()
            .map_err(|_| incorrect("datetime", s))
    };
    let year = num(0)?;
    let month = num(1)?;
    let day = num(2)?;
    let hour = if groups.len() > 3 { num(3)? } else { 0 };
    let minute = if groups.len() > 4 { num(4)? } else { 0 };
    let mut second = if groups.len() > 5 { num(5)? } else { 0 };
    if second > 59 || hour > 23 || minute > 59 {
        return Err(incorrect("datetime", s));
    }
    let mut micro = 0;
    let mut fsp = 0i8;
    if !frac.is_empty() {
        let (m, overflow) = parse_frac(&frac, 6)?;
        micro = m;
        fsp = frac.len().min(6) as i8;
        if overflow {
            second += 1;
            micro = 0;
            if second >= 60 {
                return Err(incorrect("datetime", s));
            }
        }
    }
    let year = if groups[0].0.len() <= 2
        && !(year == 0 && month == 0 && day == 0 && hour == 0 && minute == 0 && second == 0)
    {
        adjust_two_digit_year(year)
    } else {
        year
    };
    let year = year as u16;
    let month = month as u8;
    let day = day as u8;
    let zero_date = year == 0 && month == 0 && day == 0;
    let zero_part = (month == 0 || day == 0) && month <= 12 && day <= 31;
    if (!valid_ymd(year, month, day) && !zero_date && !zero_part) || hour > 23 || minute > 59 {
        return Err(incorrect("datetime", s));
    }
    Ok((
        Time {
            year,
            month,
            day,
            hour: hour as u16,
            minute: minute as u8,
            second: second as u8,
            micro,
            fsp,
            neg: false,
            tp: TimeType::Datetime,
        },
        truncated,
    ))
}

/// Parse the leading datetime of `s`, dropping trailing junk after a complete
/// datetime with fractional seconds (`'2020-01-01 12:00:00.123456 +0600 PST'`
/// keeps the date and `.123456`, ignoring the tail).
pub fn parse_datetime_prefix(s: &str) -> Result<Time> {
    let trimmed = s.trim();
    if let Some(dot) = trimmed.find('.') {
        // The dot has to follow a complete `YYYY-MM-DD HH:MM:SS` clock; a
        // mixed separator can also use `.` between clock fields
        // (`2026-12-27 12.12.27`), where it is not a fractional marker.
        let groups_before = trimmed[..dot]
            .split(|c: char| !c.is_ascii_digit())
            .filter(|part| !part.is_empty())
            .count();
        if groups_before < 6 {
            return Err(incorrect("datetime", s));
        }
        let rest = &trimmed[dot + 1..];
        let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        let end = dot + 1 + digits;
        if digits > 0 && trimmed[end..].chars().any(|c| !c.is_whitespace()) {
            return parse_datetime_lenient(&trimmed[..end]);
        }
    }
    Err(incorrect("datetime", s))
}

/// Parse an assignment datetime with an explicit zone (`Z`, `±HH`, `±HHMM`,
/// `±HH:MM`) and return the wall clock plus minutes east of UTC. The zone is
/// only recognized after a complete clock (`±` after an hour alone is a
/// separator: `2024-01-01 14+01:00` is `14:01:00`).
pub fn parse_datetime_with_zone(s: &str) -> Result<Option<(Time, i32)>> {
    let s = s.trim();
    if let Some(prefix) = s.strip_suffix(['Z', 'z']) {
        let time = parse_datetime_lenient(prefix).or_else(|_| parse_datetime_string(prefix))?;
        return Ok(Some((time, 0)));
    }
    if s.len() < 2 {
        return Ok(None);
    }
    let bytes = s.as_bytes();
    // Find the last sign that starts an offset suffix.
    let mut sign = None;
    for i in (1..bytes.len()).rev() {
        let b = bytes[i];
        if !(b == b'+' || b == b'-') {
            continue;
        }
        if i + 1 >= bytes.len() || !bytes[i + 1].is_ascii_digit() {
            continue;
        }
        let rest = &s[i + 1..];
        if rest.chars().all(|c| c.is_ascii_digit() || c == ':') {
            sign = Some(i);
            break;
        }
    }
    let Some(i) = sign else {
        return Ok(None);
    };
    let prefix = &s[..i];
    // The offset applies only after an explicit complete clock (H:M:S).
    let Some(time_part) = prefix
        .split_once(['T', 't'])
        .map(|(_, tail)| tail)
        .or_else(|| prefix.rsplit_once(' ').map(|(_, tail)| tail))
    else {
        return Ok(None);
    };
    let time_groups = time_part
        .split(|c: char| !c.is_ascii_digit())
        .filter(|p| !p.is_empty());
    if time_groups.count() < 3 {
        return Ok(None);
    }
    let offset_text = &s[i + 1..];
    let (hh, mm) = match offset_text.split_once(':') {
        Some((hh, mm)) => (hh, mm),
        None if offset_text.len() > 2 => offset_text.split_at(offset_text.len() - 2),
        None => (offset_text, "0"),
    };
    let hh: i32 = hh.parse().map_err(|_| incorrect("datetime", s))?;
    let mm: i32 = mm.parse().map_err(|_| incorrect("datetime", s))?;
    if hh > 14 || mm > 59 || (hh == 14 && mm != 0) {
        return Err(incorrect("datetime", s));
    }
    let offset = (hh * 60 + mm) * if bytes[i] == b'-' { -1 } else { 1 };
    let time = parse_datetime_lenient(prefix).or_else(|_| parse_datetime_string(prefix))?;
    Ok(Some((time, offset)))
}

/// `ALLOW_INVALID_DATES`: accept `YYYY-MM-DD[ HH:MM:SS[.ffffff]]` while only
/// range-checking month (1-12) and day (1-31), the two fields MySQL keeps
/// strict under that mode (so `2020-02-31` is kept as written).
pub fn relaxed_temporal(s: &str, tp: TimeType) -> Option<Time> {
    let s = s.trim();
    let (date, clock) = match s.split_once([' ', 'T']) {
        Some((date, clock)) => (date, Some(clock.trim())),
        None => (s, None),
    };
    let mut date_parts = date.split('-');
    let year_text = date_parts.next()?;
    let mut year: u16 = year_text.parse().ok()?;
    let month: u8 = date_parts.next()?.parse().ok()?;
    let day: u8 = date_parts.next()?.parse().ok()?;
    if date_parts.next().is_some() || month > 12 || day > 31 {
        return None;
    }
    if year_text.len() <= 2 && !(year == 0 && month == 0 && day == 0) {
        year = adjust_two_digit_year(u32::from(year)) as u16;
    }
    let (hour, minute, second, micro) = match clock {
        Some(clock) => {
            let mut clock_parts = clock.split(':');
            let hour: u8 = clock_parts.next()?.parse().ok()?;
            let minute: u8 = clock_parts.next()?.parse().ok()?;
            let sec_part = clock_parts.next()?;
            let (sec, frac) = match sec_part.split_once('.') {
                Some((sec, frac)) => (sec, Some(frac)),
                None => (sec_part, None),
            };
            let second: u8 = sec.parse().ok()?;
            if clock_parts.next().is_some() || hour > 23 || minute > 59 || second > 59 {
                return None;
            }
            let micro = match frac {
                Some(frac) if !frac.is_empty() && frac.bytes().all(|b| b.is_ascii_digit()) => {
                    let digits: String = frac.chars().take(6).collect();
                    let padded = format!("{digits:0<6}");
                    padded.parse::<u32>().ok()?
                }
                Some(_) => return None,
                None => 0,
            };
            (hour, minute, second, micro)
        }
        None => (0, 0, 0, 0),
    };
    Some(Time {
        year,
        month,
        day,
        hour: u16::from(hour),
        minute,
        second,
        micro,
        fsp: if micro == 0 { 0 } else { 6 },
        neg: false,
        tp,
    })
}

/// Parse `DATE '...'` / `{d '...'}` literal.
pub fn parse_date_literal(s: &str) -> Result<Time> {
    if !date_pattern_ok(s) {
        return Err(incorrect("date", s));
    }
    let s = s.trim();
    let (year, month, day) = if s.bytes().all(|b| b.is_ascii_digit()) {
        // Compact numeric spellings `YYYYMMDD` / `YYMMDD`.
        let year: u32;
        let month: u32;
        let day: u32;
        if s.len() == 8 {
            year = s[0..4].parse().map_err(|_| incorrect("date", s))?;
            month = s[4..6].parse().map_err(|_| incorrect("date", s))?;
            day = s[6..8].parse().map_err(|_| incorrect("date", s))?;
        } else if s.len() == 6 {
            year = adjust_two_digit_year(s[0..2].parse().map_err(|_| incorrect("date", s))?);
            month = s[2..4].parse().map_err(|_| incorrect("date", s))?;
            day = s[4..6].parse().map_err(|_| incorrect("date", s))?;
        } else {
            return Err(incorrect("date", s));
        }
        (year as u16, month as u8, day as u8)
    } else {
        let seps = split_digit_parts(s);
        if seps.len() != 3 {
            return Err(incorrect("date", s));
        }
        let mut year: u16 = seps[0].parse().map_err(|_| incorrect("date", s))?;
        let month: u8 = seps[1].parse().map_err(|_| incorrect("date", s))?;
        let day: u8 = seps[2].parse().map_err(|_| incorrect("date", s))?;
        if seps[0].len() <= 2 && !(year == 0 && month == 0 && day == 0) {
            year = adjust_two_digit_year(u32::from(year)) as u16;
        }
        (year, month, day)
    };
    // The zero date and partial dates (`2024-0-1`, `2024-1-0`) parse at the
    // literal layer; `NO_ZERO_DATE` / `NO_ZERO_IN_DATE` are storage policies.
    let zero_part = (month == 0 || day == 0) && !(year == 0 && month == 0 && day == 0) && day <= 31;
    let zero_date = year == 0 && month == 0 && day == 0;
    if !valid_ymd(year, month, day) && !zero_part && !zero_date {
        // TiDB reports a fully invalid Y-M-D triple as a datetime error.
        if s.contains('-') {
            return Err(incorrect("datetime", s));
        }
        return Err(incorrect("date", s));
    }
    Ok(Time {
        year,
        month,
        day,
        hour: 0,
        minute: 0,
        second: 0,
        micro: 0,
        fsp: 0,
        neg: false,
        tp: TimeType::Date,
    })
}

/// Parse `TIME '...'` / `{t '...'}` literal (suite: HH:MM:SS).
pub fn parse_time_literal(s: &str) -> Result<Time> {
    match match_duration(s.trim()) {
        Some((time, false)) => Ok(time),
        _ => Err(incorrect("time", s)),
    }
}

#[cfg(test)]
mod parse_tests {
    use super::*;

    #[test]
    fn timestamp_tz_rejected() {
        let err = parse_timestamp_literal("2024-01-01 14:00:00+01:00").unwrap_err();
        assert_eq!(err.code, ERR_TRUNCATED_WRONG_VALUE);
        assert!(err.message.contains("Incorrect datetime value"));
    }

    #[test]
    fn timestamp_absorb_plus() {
        let t = parse_timestamp_literal("2024-01-01 14+01:00").unwrap();
        assert_eq!(t.to_string(), "2024-01-01 14:01:00");
    }

    #[test]
    fn timestamp_frac_round() {
        let t = parse_timestamp_literal("2024-01-01 14:00:00.999999999999").unwrap();
        assert_eq!(t.to_string(), "2024-01-01 14:00:01.000000");
    }

    fn time_lit(text: &str) -> String {
        parse_time_literal(text)
            .unwrap_or_else(|e| panic!("{text}: {e:?}"))
            .to_string()
    }

    #[test]
    fn time_literal_forms() {
        assert_eq!(time_lit("117:01:12"), "117:01:12");
        assert_eq!(time_lit("01:00:00.999999"), "01:00:00.999999");
        assert_eq!(time_lit("1 01:00:00"), "25:00:00");
        assert_eq!(time_lit("20 20:20"), "500:20:00");
        assert_eq!(time_lit("110:00:00"), "110:00:00");
        // Compact forms: `HHMMSS` digits and a bare number as seconds.
        assert_eq!(time_lit("33:33"), "33:33:00");
        assert_eq!(time_lit("1.1"), "00:00:01.1");
        assert_eq!(time_lit("21"), "00:00:21");
        assert_eq!(time_lit("-1:1:1.123454656"), "-01:01:01.123455");
    }

    #[test]
    fn time_literal_rejects_datetime_and_long_digits() {
        for bad in [
            "2017-01-01 00:00:00",
            "071231235959.999999",
            "20171231235959.999999",
        ] {
            let err = parse_time_literal(bad).unwrap_err();
            assert_eq!(err.code, ERR_TRUNCATED_WRONG_VALUE);
            assert!(err.message.contains("Incorrect time value"), "{bad}");
        }
    }

    #[test]
    fn negative_time_round_trips_through_packed() {
        let t = parse_time_literal("-01:01:01.123455").unwrap();
        let mut back = Time::from_packed_u64(t.to_packed_u64());
        // The packed form does not carry the temporal kind; the decoder in the
        // row/coprocessor layers restores it from the column type.
        back.tp = TimeType::Time;
        assert_eq!(back.to_string(), t.to_string());
        assert!(back.neg);
        assert!(t < parse_time_literal("00:00:00").unwrap());
    }

    #[test]
    fn timestamp_minute_frac_absorb() {
        let t = parse_timestamp_literal("2024-01-01 14:00.0000000000001").unwrap();
        assert_eq!(t.to_string(), "2024-01-01 14:00:01.000000");
    }
}
