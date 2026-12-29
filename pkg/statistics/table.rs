/// TiDB `statistics.Table` / `HistColl` fields for SealDB.
/// Histograms + TopN feed selectivity; CMSketch / correlation deferred.
use std::cmp::Ordering;

use sealdb_types::Datum;
use sealdb_types::time::TimeType;

/// One equi-depth histogram bucket (TiDB `Bucket`).
#[derive(Clone, Debug, Default)]
pub struct HistogramBucket {
    pub lower: String,
    pub upper: String,
    /// Cumulative row count through this bucket.
    pub count: u64,
    pub repeats: u64,
    pub ndv: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Histogram {
    /// Column NDV from the statistics JSON (`Histogram.NDV`). v1 histograms
    /// carry no per-bucket NDV, so point estimates fall back to `rows / NDV`.
    pub ndv: u64,
    pub buckets: Vec<HistogramBucket>,
}

impl Histogram {
    /// Build an equi-depth histogram from sorted non-null value strings.
    pub fn from_sorted(values: &[String], max_buckets: usize) -> Self {
        if values.is_empty() || max_buckets == 0 {
            return Self::default();
        }
        let n = values.len();
        // TiDB `buildBuckets`: the bucket threshold is the integer quotient
        // `total / numBuckets`, and a bucket closes once it holds more than
        // that many rows. With fewer rows than buckets (or a remainder) the
        // `>` comparison makes the first `numBuckets - 1` buckets slightly
        // larger while still yielding no more than `numBuckets` buckets.
        let target = n / max_buckets.max(1);
        let mut buckets = Vec::new();
        let mut start = 0usize;
        let mut i = 0usize;
        while i < n {
            i += 1;
            if i - start <= target {
                continue;
            }
            let slice = &values[start..i];
            let mut distinct = 0u64;
            let mut prev: Option<&str> = None;
            let mut repeats = 1u64;
            let mut max_repeats = 1u64;
            for v in slice {
                if prev == Some(v.as_str()) {
                    repeats += 1;
                    max_repeats = max_repeats.max(repeats);
                } else {
                    distinct += 1;
                    repeats = 1;
                    prev = Some(v.as_str());
                }
            }
            buckets.push(HistogramBucket {
                lower: slice.first().cloned().unwrap_or_default(),
                upper: slice.last().cloned().unwrap_or_default(),
                count: i as u64,
                repeats: max_repeats,
                ndv: distinct,
            });
            start = i;
        }
        if start < n {
            let slice = &values[start..n];
            let mut distinct = 0u64;
            let mut prev: Option<&str> = None;
            let mut repeats = 1u64;
            let mut max_repeats = 1u64;
            for v in slice {
                if prev == Some(v.as_str()) {
                    repeats += 1;
                    max_repeats = max_repeats.max(repeats);
                } else {
                    distinct += 1;
                    repeats = 1;
                    prev = Some(v.as_str());
                }
            }
            buckets.push(HistogramBucket {
                lower: slice.first().cloned().unwrap_or_default(),
                upper: slice.last().cloned().unwrap_or_default(),
                count: n as u64,
                repeats: max_repeats,
                ndv: distinct,
            });
        }
        let mut ndv = 0u64;
        for (i, v) in values.iter().enumerate() {
            if i == 0 || values[i - 1] != *v {
                ndv += 1;
            }
        }
        Self { ndv, buckets }
    }

    /// Fraction of rows with value in `[lower, upper]` (inclusive string compare).
    pub fn range_fraction(&self, lower: Option<&str>, upper: Option<&str>) -> f64 {
        if self.buckets.is_empty() {
            return 1.0;
        }
        let total = self.buckets.last().map(|b| b.count).unwrap_or(0) as f64;
        if total == 0.0 {
            return 0.0;
        }
        let mut prev = 0u64;
        let mut matched = 0u64;
        for bucket in &self.buckets {
            let bucket_rows = bucket.count.saturating_sub(prev);
            let overlaps = lower_ok(lower, &bucket.upper) && upper_ok(upper, &bucket.lower);
            if overlaps {
                matched += bucket_rows;
            }
            prev = bucket.count;
        }
        (matched as f64 / total).clamp(0.0, 1.0)
    }
}

fn lower_ok(lower: Option<&str>, bucket_upper: &str) -> bool {
    match lower {
        None => true,
        Some(l) => l.as_bytes() <= bucket_upper.as_bytes(),
    }
}

fn upper_ok(upper: Option<&str>, bucket_lower: &str) -> bool {
    match upper {
        None => true,
        Some(u) => u.as_bytes() >= bucket_lower.as_bytes(),
    }
}

/// Top-N frequent values (TiDB `TopN`).
#[derive(Clone, Debug, Default)]
pub struct TopN {
    pub items: Vec<(String, u64)>,
}

/// One index histogram bucket (TiDB `Bucket` whose bounds are the raw
/// `codec.EncodeKey` bytes stored in TiDB's stats JSON).
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct IndexBucket {
    pub lower: Vec<u8>,
    pub upper: Vec<u8>,
    pub count: u64,
    pub repeats: u64,
    pub ndv: u64,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct IndexHistogram {
    pub ndv: u64,
    pub buckets: Vec<IndexBucket>,
}

impl IndexHistogram {
    /// TiDB `Histogram.NotNullCount`.
    pub fn not_null_count(&self) -> f64 {
        self.buckets.last().map(|b| b.count as f64).unwrap_or(0.0)
    }

    /// TiDB `BuildHistAndTopN` over encoded index keys: an equi-depth histogram
    /// of `keys` (sorted, one entry per non-null row). Bucket bounds are raw
    /// `codec.EncodeKey` bytes so the interpolation runs in the same space as
    /// TiDB's index histograms.
    pub fn from_sorted_keys(keys: &[Vec<u8>], ndv: u64, max_buckets: usize) -> Self {
        if keys.is_empty() || max_buckets == 0 {
            return Self {
                ndv,
                buckets: Vec::new(),
            };
        }
        let n = keys.len();
        let target = n / max_buckets.max(1);
        let mut buckets = Vec::new();
        let mut start = 0usize;
        let mut i = 0usize;
        while i < n {
            i += 1;
            if i - start <= target {
                continue;
            }
            let slice = &keys[start..i];
            let mut distinct = 0u64;
            let mut prev: Option<&[u8]> = None;
            let mut repeats = 1u64;
            let mut max_repeats = 1u64;
            for key in slice {
                if prev == Some(key.as_slice()) {
                    repeats += 1;
                    max_repeats = max_repeats.max(repeats);
                } else {
                    distinct += 1;
                    repeats = 1;
                    prev = Some(key.as_slice());
                }
            }
            buckets.push(IndexBucket {
                lower: slice.first().cloned().unwrap_or_default(),
                upper: slice.last().cloned().unwrap_or_default(),
                count: i as u64,
                repeats: max_repeats,
                ndv: distinct,
            });
            start = i;
        }
        if start < n {
            let slice = &keys[start..n];
            let mut distinct = 0u64;
            let mut prev: Option<&[u8]> = None;
            let mut repeats = 1u64;
            let mut max_repeats = 1u64;
            for key in slice {
                if prev == Some(key.as_slice()) {
                    repeats += 1;
                    max_repeats = max_repeats.max(repeats);
                } else {
                    distinct += 1;
                    repeats = 1;
                    prev = Some(key.as_slice());
                }
            }
            buckets.push(IndexBucket {
                lower: slice.first().cloned().unwrap_or_default(),
                upper: slice.last().cloned().unwrap_or_default(),
                count: n as u64,
                repeats: max_repeats,
                ndv: distinct,
            });
        }
        Self { ndv, buckets }
    }
}

/// TiDB `statistics.Index`.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct IndexStats {
    pub ndv: u64,
    pub null_count: u64,
    #[serde(default)]
    pub histogram: Option<IndexHistogram>,
    /// TiDB `TopN` entries as `(encoded key, count)`.
    #[serde(default)]
    pub topn: Vec<(Vec<u8>, u64)>,
    /// TiDB `CMSketch`: the point-frequency sketch of a version-1 index.
    #[serde(default)]
    pub cm_sketch: Option<crate::cmsketch::CmSketch>,
    /// TiDB `Statistics.StatsVer`. `LOAD STATS` JSON without the field but with
    /// a histogram NDV was collected by v4.0 or earlier, i.e. version 1, whose
    /// histogram still contains the TopN rows (`TotalRowCount` excludes them
    /// from the sum so the same rows are not counted twice).
    #[serde(default)]
    pub stats_ver: u64,
    /// The index existed when the table was last ANALYZE'd, but SealDB keeps
    /// plain-key estimates on the key column's histogram instead of collecting
    /// index statistics (TiDB's version 2 `AnalyzeIndex` would have filled
    /// them). The entry only records that the index is not *missing* from the
    /// statistics: EXPLAIN must not mark its scans `stats:partial[idx:missing]`,
    /// and it must stay invisible to `mysql.stats_histograms`.
    #[serde(default)]
    pub placeholder: bool,
}

impl IndexStats {
    /// TiDB `Index.TotalRowCount`: version 2 histograms hold TopN rows out, so
    /// they are added back; version 1 histograms already cover them.
    pub fn total_row_count(&self) -> f64 {
        let hist = self
            .histogram
            .as_ref()
            .map(|h| h.not_null_count())
            .unwrap_or(0.0)
            + self.null_count as f64;
        if self.stats_ver >= 2 {
            hist + self.topn.iter().map(|(_, c)| *c as f64).sum::<f64>()
        } else {
            hist
        }
    }
}

impl TopN {
    pub fn from_counts(counts: &[(String, u64)], max_items: usize) -> Self {
        let mut items = counts.to_vec();
        items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        items.truncate(max_items);
        Self { items }
    }

    pub fn lookup(&self, value: &str) -> Option<u64> {
        self.items.iter().find(|(v, _)| v == value).map(|(_, c)| *c)
    }
}

#[derive(Clone, Debug, Default)]
pub struct ColumnStats {
    pub ndv: u64,
    pub null_count: u64,
    pub histogram: Option<Histogram>,
    pub topn: Option<TopN>,
    /// TiDB `stats_histograms.tot_col_size`: total bytes of the column's
    /// variable-length values. `information_schema.tables.DATA_LENGTH` uses it
    /// for `VarStorageLen` columns; fixed-length columns use `StorageLength`.
    pub tot_col_size: u64,
    /// `tot_col_size` per partition physical id (TiDB keys `tot_col_size` by
    /// physical table id). Empty for a non-partitioned table.
    pub part_tot_col_size: Vec<(i64, u64)>,
    /// Exact per-value counts, kept for small columns so equality / IN-list /
    /// range selectivity is exact (TiDB leans on CMSketch here). `None` when
    /// the column is too wide to retain.
    pub value_counts: Option<Vec<(String, u64)>>,
    /// Column collation is case-insensitive (`*_ci`): values are folded to the
    /// collation sort key before counting, so `'a'` and `'A'` share a bucket.
    pub ci: bool,
    /// TiDB `Histogram.Correlation`: Pearson correlation between the row order
    /// and the value order (`calcCorrelation`). Partition-level statistics keep
    /// it; a partitioned table's *global* statistics always report `0`.
    pub correlation: f64,
    /// TiDB `CMSketch` of the column. Stats version 1 sizes a point equality
    /// from the sketch (`QueryValue`), not from the histogram's bucket
    /// `repeats`, so the encoded-key lookup has to keep the grid.
    pub cm_sketch: Option<crate::cmsketch::CmSketch>,
    /// TiDB `Statistics.StatsVer`. Version 2 keeps TopN rows out of the
    /// histogram bucket counts, so range estimates add the TopN rows back.
    pub stats_ver: u64,
}

impl ColumnStats {
    /// Statistics key for `value`: `datum_key`, folded under the column's
    /// collation for `*_ci` string columns.
    pub fn value_key(&self, value: &Datum) -> String {
        let raw = datum_key(value);
        if self.ci && matches!(value, Datum::Bytes(_)) {
            sealdb_types::ci_fold_str(&raw)
        } else {
            raw
        }
    }

    /// Exact rows equal to `value` (integer, string and temporal keys alike —
    /// the store keeps per-value counts keyed by `datum_key`).
    pub fn exact_point_count(&self, value: &Datum) -> Option<u64> {
        let raw = self.value_counts.as_ref()?;
        let key = self.value_key(value);
        let mut total: u64 = raw.iter().filter(|(k, _)| *k == key).map(|(_, c)| *c).sum();
        // DATE columns store `YYYY-MM-DD` keys; a string/DATETIME literal that
        // coerced to midnight Datetime (`YYYY-MM-DD 00:00:00.000000`) must still
        // hit those points (`IN ('2000-01-01', …)` on a DATE list partition).
        if total == 0
            && let Datum::Time(t) = value
            && !matches!(t.tp, TimeType::Date)
            && t.hour == 0
            && t.minute == 0
            && t.second == 0
            && t.micro == 0
        {
            let date_key = format!("{:04}-{:02}-{:02}", t.year, t.month, t.day);
            total = raw
                .iter()
                .filter(|(k, _)| *k == date_key)
                .map(|(_, c)| *c)
                .sum();
        }
        Some(total)
    }

    /// Exact rows whose value lies inside `[lower, upper]` with the given
    /// inclusivity. Integer keys compare numerically; datetime keys compare
    /// lexicographically (their canonical form sorts chronologically).
    pub fn exact_range_count(
        &self,
        lower: Option<(&Datum, bool)>,
        upper: Option<(&Datum, bool)>,
    ) -> Option<u64> {
        let raw = self.value_counts.as_ref()?;
        let lo = lower.map(|(d, inc)| (self.value_key(d), inc));
        let hi = upper.map(|(d, inc)| (self.value_key(d), inc));
        let order = key_order(raw, lo.as_ref(), hi.as_ref());
        let mut total = 0u64;
        for (key, count) in raw {
            if let Some((lo_key, inc)) = lo.as_ref() {
                let ord = compare_keys(order, key, lo_key);
                if ord == Ordering::Less || (ord == Ordering::Equal && !*inc) {
                    continue;
                }
            }
            if let Some((hi_key, inc)) = hi.as_ref() {
                let ord = compare_keys(order, key, hi_key);
                if ord == Ordering::Greater || (ord == Ordering::Equal && !*inc) {
                    continue;
                }
            }
            total += *count;
        }
        Some(total)
    }

    /// Exact rows for a set of point values.
    pub fn exact_points_count(&self, values: &[Datum]) -> Option<u64> {
        self.value_counts.as_ref()?;
        let mut total = 0u64;
        for value in values {
            total += self.exact_point_count(value)?;
        }
        Some(total)
    }

    /// Rows the TopN records inside `[lower, upper]`.
    ///
    /// TiDB `TopN.BetweenCount`: with version-2 statistics the TopN rows are
    /// held out of the histogram, so a range estimate is exactly the frequent
    /// values it covers.
    pub fn topn_range_row_count(
        &self,
        lower: Option<(&Datum, bool)>,
        upper: Option<(&Datum, bool)>,
    ) -> f64 {
        let Some(topn) = &self.topn else {
            return 0.0;
        };
        let lo = lower.map(|(d, inc)| (self.value_key(d), inc));
        let hi = upper.map(|(d, inc)| (self.value_key(d), inc));
        let order = key_order(&topn.items, lo.as_ref(), hi.as_ref());
        topn.items
            .iter()
            .filter(|(key, _)| {
                lo.as_ref().is_none_or(|(lo_key, inc)| {
                    let ord = compare_keys(order, key, lo_key);
                    ord == Ordering::Greater || (ord == Ordering::Equal && *inc)
                }) && hi.as_ref().is_none_or(|(hi_key, inc)| {
                    let ord = compare_keys(order, key, hi_key);
                    ord == Ordering::Less || (ord == Ordering::Equal && *inc)
                })
            })
            .map(|(_, count)| *count as f64)
            .sum()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum KeyOrder {
    Int,
    Text,
}

fn key_order(
    raw: &[(String, u64)],
    lower: Option<&(String, bool)>,
    upper: Option<&(String, bool)>,
) -> KeyOrder {
    // Unsigned `bigint` bounds go above `i64::MAX`; parse as `i128` so their
    // decimal keys stay in numeric order instead of falling back to lexicographic.
    let numeric = raw.iter().all(|(k, _)| k.parse::<i128>().is_ok())
        && lower.is_none_or(|(k, _)| k.parse::<i128>().is_ok())
        && upper.is_none_or(|(k, _)| k.parse::<i128>().is_ok());
    if numeric {
        return KeyOrder::Int;
    }
    // Temporal keys and arbitrary strings both sort by their canonical text.
    KeyOrder::Text
}

fn compare_keys(order: KeyOrder, left: &str, right: &str) -> Ordering {
    match order {
        KeyOrder::Int => left
            .parse::<i128>()
            .map(|l| (l, right.parse::<i128>()))
            .ok()
            .and_then(|(l, r)| r.ok().map(|r| l.cmp(&r)))
            .unwrap_or_else(|| left.as_bytes().cmp(right.as_bytes())),
        KeyOrder::Text => left.as_bytes().cmp(right.as_bytes()),
    }
}

#[derive(Clone, Debug, Default)]
pub struct Table {
    pub count: u64,
    /// Rows changed since last ANALYZE (TiDB `ModifyCount`).
    pub modify_count: u64,
    pub columns: Vec<(String, ColumnStats)>,
    /// Index histograms (TiDB `statistics.Index`), keyed by index name.
    /// `LOAD STATS` fills these from the JSON `indices` map; ANALYZE keeps them
    /// empty because the planner falls back to the leading column's histogram.
    pub indices: Vec<(String, IndexStats)>,
    /// Per-partition row counts keyed by physical table id (TiDB
    /// `mysql.stats_meta` keyed by physical ID). Empty for a non-partitioned
    /// table, whose rows live under the table id in `count`.
    pub part_counts: Vec<(i64, u64)>,
    /// Per-partition histograms, keyed by physical table id (TiDB
    /// `GetPartitionStats`): `SHOW STATS_HISTOGRAMS` reports a row for each
    /// partition. Empty for a non-partitioned table.
    pub partitions: Vec<PartitionStats>,
    pub version: u64,
    /// Unix seconds of the last `ANALYZE` / `LOAD STATS`, used by
    /// `SHOW STATS_HISTOGRAMS.Update_time` (TiDB derives it from the TSO in
    /// `LastUpdateVersion`; SealDB versions are counters, so the wall clock is
    /// recorded explicitly). 0 means unknown.
    pub updated_at: i64,
}

/// One partition's column and index statistics (TiDB's partition-level
/// `statistics.Table` stored under a physical table id).
#[derive(Clone, Debug, Default)]
pub struct PartitionStats {
    /// Physical table id / partition id (`partition_definition.id`).
    pub id: i64,
    pub columns: Vec<(String, ColumnStats)>,
    pub indices: Vec<(String, IndexStats)>,
}

impl PartitionStats {
    pub fn column(&self, name: &str) -> Option<&ColumnStats> {
        self.columns
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, s)| s)
    }
}

impl Table {
    pub const PSEUDO_ROW_COUNT: u64 = 10_000;
    /// TiDB `analyzeOptionDefaultV2`: 256 buckets and TopN 100. Both values
    /// feed range estimation (`lessRowCount`) and the `mysql.stats_*` tables.
    pub const DEFAULT_HIST_BUCKETS: usize = 256;
    pub const DEFAULT_TOPN: usize = 100;
    /// Exact per-value counts are retained up to this many distinct values.
    pub const MAX_VALUE_COUNTS: usize = 10_000;
    /// TiDB `AutoAnalyzeMinCnt` default is 1000; SealDB keeps no floor so
    /// MemStorage tests can exercise auto-analyze on small tables.
    pub const AUTO_ANALYZE_MIN_CNT: u64 = 0;

    /// TiDB `IsEligibleForAnalysis` + modify/count > ratio.
    /// Requires a prior ANALYZE (`version > 0`) so cold tables stay on pseudo-stats
    /// until the first explicit analyze (matches common test setup).
    pub fn needs_auto_analyze(&self, ratio: f64) -> bool {
        if ratio <= 0.0 || self.version == 0 {
            return false;
        }
        let _ = Self::AUTO_ANALYZE_MIN_CNT;
        let base = self.count.max(1) as f64;
        (self.modify_count as f64) / base > ratio
    }

    pub fn column(&self, name: &str) -> Option<&ColumnStats> {
        self.columns
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, s)| s)
    }

    pub fn eq_row_count(&self, column: &str) -> u64 {
        match self.column(column) {
            Some(col) if col.ndv > 0 => self.count.div_ceil(col.ndv),
            _ => self.count,
        }
    }

    /// Equality estimate preferring TopN when the constant is a frequent value.
    pub fn eq_row_count_value(&self, column: &str, value: &Datum) -> u64 {
        if let Some(col) = self.column(column)
            && let Some(topn) = &col.topn
            && let Some(cnt) = topn.lookup(&col.value_key(value))
        {
            return cnt;
        }
        self.eq_row_count(column)
    }

    /// Range estimate via histogram; falls back to half the table.
    pub fn range_row_count(
        &self,
        column: &str,
        lower: Option<&Datum>,
        upper: Option<&Datum>,
    ) -> u64 {
        let Some(col) = self.column(column) else {
            return self.count / 2;
        };
        let Some(hist) = &col.histogram else {
            return self.count / 2;
        };
        let lo = lower.map(|d| col.value_key(d));
        let hi = upper.map(|d| col.value_key(d));
        let frac = hist.range_fraction(lo.as_deref(), hi.as_deref());
        ((self.count as f64) * frac).round() as u64
    }
}

pub fn datum_key(value: &Datum) -> String {
    match value {
        Datum::Null => "NULL".into(),
        Datum::I64(v) => v.to_string(),
        Datum::U64(v) => v.to_string(),
        Datum::F64(v) => v.to_string(),
        // BIT compares (and therefore estimates) numerically: TiDB keeps the
        // histogram bound as a BIT datum whose `ToInt` is the big-endian
        // value, so `a > 0` on `bit(1)` counts the same rows as `a = 1`.
        Datum::Bit(bytes) => bytes
            .iter()
            .fold(0u64, |acc, byte| (acc << 8) | u64::from(*byte))
            .to_string(),
        Datum::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
        Datum::Decimal(d) => d.to_string(),
        Datum::Time(t) => {
            let mut out = match t.tp {
                TimeType::Date => format!("{:04}-{:02}-{:02}", t.year, t.month, t.day),
                TimeType::Time => format!("{:02}:{:02}:{:02}", t.hour, t.minute, t.second),
                _ => format!(
                    "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                    t.year, t.month, t.day, t.hour, t.minute, t.second
                ),
            };
            if t.micro != 0 {
                let frac = format!("{:06}", t.micro);
                out.push('.');
                out.push_str(frac.trim_end_matches('0'));
            }
            out
        }
        other => format!("{other:?}"),
    }
}

#[cfg(test)]
mod histogram_tests {
    use super::*;

    #[test]
    fn test_histogram_equi_depth() {
        let values: Vec<String> = (0..16).map(|i| format!("{i:02}")).collect();
        let hist = Histogram::from_sorted(&values, 4);
        assert_eq!(hist.buckets.len(), 4);
        assert_eq!(hist.buckets.last().unwrap().count, 16);
        let frac = hist.range_fraction(Some("00"), Some("03"));
        assert!(frac > 0.0 && frac <= 1.0);
    }

    #[test]
    fn test_topn_lookup() {
        let topn = TopN::from_counts(&[("a".into(), 5), ("b".into(), 2), ("c".into(), 9)], 2);
        assert_eq!(topn.items.len(), 2);
        assert_eq!(topn.lookup("c"), Some(9));
        assert_eq!(topn.lookup("a"), Some(5));
        assert_eq!(topn.lookup("b"), None);
    }
}
