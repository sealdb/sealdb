//! Pseudo (unanalyzed) cardinality estimation — port of TiDB
//! `planner/cardinality/pseudo.go`.
//!
//! TiDB falls back to these rates whenever a column has no histogram: a range
//! condition keeps `1/3` of the rows, two-sided ranges `1/40`, equality
//! `1/1000`, and anything unrecognized `0.8`. Index ranges reuse the column
//! estimate and shrink `1/100` per leading equal-prefix column.
use std::cmp::Ordering;

use sealdb_parser::ast::expressions::{ColumnRange, ExprNode};
use sealdb_parser::opcode::Op;
use sealdb_types::Datum;

pub const PSEUDO_EQUAL_RATE: f64 = 1000.0;
pub const PSEUDO_LESS_RATE: f64 = 3.0;
pub const PSEUDO_BETWEEN_RATE: f64 = 40.0;
/// TiDB `selectionFactor`: selectivity assumed for an unknown predicate.
pub const SELECTION_FACTOR: f64 = 0.8;

/// Inclusive/exclusive bounds of one range, `None` meaning TiDB `MinNotNull`
/// (lower) or `MaxValue` (upper) — the `-inf` / `+inf` sentinels.
pub type Bounds = (Option<(Datum, bool)>, Option<(Datum, bool)>);

/// One range of a composite index key (TiDB `ranger.Range` with vector
/// `LowVal` / `HighVal`).
///
/// A side only carries the key parts the predicate pins: an empty `low` is
/// `-inf`, a `high` shorter than the key is `+inf` from there on. `low_open` /
/// `high_open` mark the sentinel TiDB pads with `MinValue` / `MaxValue` after a
/// pinned prefix (`[1 -inf,1 5)`, `(1 1,1 +inf]`); the flags are also what the
/// executor needs to build the seek key, since a pinned prefix seeks as a
/// prefix scan.
#[derive(Clone, Debug, PartialEq)]
pub struct KeyRange {
    pub low: Vec<(Datum, bool)>,
    pub high: Vec<(Datum, bool)>,
    pub low_open: bool,
    pub high_open: bool,
    /// The last high bound came from a `LIKE 'prefix%'` pattern: its printed
    /// key is TiDB's `KeyWithoutTrimRightSpace(prefix)` with the last non-0xFF
    /// byte incremented (rather than encoding the bumped literal).
    pub high_prefix: bool,
}

impl KeyRange {
    /// A point range over the pinned prefix (`[1,1]` for `a = 1`).
    pub fn point(values: Vec<Datum>) -> Self {
        let bounds: Vec<(Datum, bool)> = values.into_iter().map(|v| (v, true)).collect();
        Self {
            low: bounds.clone(),
            high: bounds,
            low_open: false,
            high_open: false,
            high_prefix: false,
        }
    }

    /// `ranger.Range.IsPoint`: both sides pin the same inclusive values.
    pub fn is_point(&self) -> bool {
        !self.low_open
            && !self.high_open
            && !self.high_prefix
            && self.low.len() == self.high.len()
            && self
                .low
                .iter()
                .zip(&self.high)
                .all(|((a, a_inc), (b, b_inc))| *a_inc && *b_inc && a.compare(b) == Ordering::Equal)
    }

    fn low_exclusive(&self) -> bool {
        !self.low_open && self.low.last().is_some_and(|(_, inc)| !*inc)
    }

    fn high_exclusive(&self) -> bool {
        self.high_prefix || (!self.high_open && self.high.last().is_some_and(|(_, inc)| !*inc))
    }

    /// `ranger.Range.PrefixEqualLen`: leading key parts both sides pin to the
    /// same inclusive value.
    pub fn prefix_equal_len(&self, key_len: usize) -> usize {
        let mut len = 0;
        while len < key_len {
            if self.high_prefix && len + 1 == self.high.len() {
                break;
            }
            let (Some((low, low_inc)), Some((high, high_inc))) =
                (self.low.get(len), self.high.get(len))
            else {
                break;
            };
            if !*low_inc || !*high_inc || low.compare(high) != Ordering::Equal {
                break;
            }
            len += 1;
        }
        len
    }
}

/// TiDB `ranger.Range.String()` for a composite key range: `[1 1,1 5)`,
/// `(1 1,1 +inf]`, `[1 -inf,1 5)`.
pub fn key_range_text(range: &KeyRange) -> String {
    let (low_text, low_bracket) = if range.low.is_empty() {
        ("-inf".to_string(), "[")
    } else {
        let mut text = range
            .low
            .iter()
            .map(|(value, _)| format_datum(value))
            .collect::<Vec<_>>()
            .join(" ");
        if range.low_open {
            text.push_str(" -inf");
        }
        let bracket = if range.low_exclusive() { "(" } else { "[" };
        (text, bracket)
    };
    let (high_text, high_bracket) = if range.high.is_empty() {
        ("+inf".to_string(), "]")
    } else {
        let mut text = range
            .high
            .iter()
            .map(|(value, _)| format_datum(value))
            .collect::<Vec<_>>()
            .join(" ");
        if range.high_open {
            text.push_str(" +inf");
        }
        let bracket = if range.high_exclusive() { ")" } else { "]" };
        (text, bracket)
    };
    format!("{low_bracket}{low_text},{high_text}{high_bracket}")
}

/// `ranger.Range.String()` joined for a composite key range set.
pub fn key_ranges_text(ranges: &[KeyRange]) -> String {
    ranges
        .iter()
        .map(key_range_text)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Sum of TiDB `getPseudoRowCountByIndexRanges` over a composite range set.
///
/// The range only narrows at the first key part beyond the equal prefix; the
/// prefix itself keeps the `1/100` per-column shrink (`1/1000` on the last
/// equality part).
pub fn index_key_ranges_rows(
    table_rows: f64,
    ranges: &[KeyRange],
    key_len: usize,
    unique: bool,
) -> f64 {
    if table_rows == 0.0 {
        return 0.0;
    }
    // TiDB passes `colsLen = -1` for non-unique indexes, so a point range on a
    // non-unique index still narrows by its equal prefix (`1/1000` for the last
    // pinned part plus `1/100` for every part before it).
    let cols_len: isize = if unique { key_len as isize } else { -1 };
    let mut total: f64 = 0.0;
    for range in ranges {
        let mut i = range.prefix_equal_len(key_len) as isize;
        if i == cols_len && !range.low_exclusive() && !range.high_exclusive() {
            total += 1.0;
            continue;
        }
        // The estimate comes from the first part the range does not pin, or
        // from the last part when the range only consists of pinned parts.
        // An open lower bound drops its tail from `low`, so a `-inf` position
        // is estimated from the high side with a `MinNotNull` low bound
        // (`["A" 39 -inf,"A" 39 ts)` keeps estimating `COL3`).
        let mut low_missing = false;
        if i >= range.low.len() as isize {
            if range.low_open && (i as usize) < range.high.len() {
                low_missing = true;
            } else {
                i = range.low.len() as isize - 1;
            }
        }
        let index = i.max(0) as usize;
        let low = if low_missing {
            None
        } else {
            range.low.get(index)
        };
        let high = range.high.get(index);
        let mut count = if range.high_prefix && index + 1 == range.high.len() {
            table_rows / PSEUDO_BETWEEN_RATE
        } else {
            column_range_rows(table_rows, low, high)
        };
        if count > table_rows {
            count = table_rows;
        }
        // One `1/100` per pinned part before the estimated one.
        for _ in 0..i.max(0) {
            count /= 100.0;
        }
        total += count;
    }
    if total > table_rows {
        total = table_rows / PSEUDO_LESS_RATE;
    }
    total
}

/// TiDB `getPseudoRowCountByColumnRanges` for a single column range.
pub fn column_range_rows(
    table_rows: f64,
    low: Option<&(Datum, bool)>,
    high: Option<&(Datum, bool)>,
) -> f64 {
    let mut rows = match (low, high) {
        // `(MinNotNull, MaxValue)` — every non-NULL row.
        (None, None) => table_rows - table_rows / PSEUDO_EQUAL_RATE,
        // `(MinNotNull, v…]` — the NULL rows are already excluded.
        (None, Some(_)) => table_rows / PSEUDO_LESS_RATE - table_rows / PSEUDO_EQUAL_RATE,
        // `[v…, MaxValue)`.
        (Some(_), None) => table_rows / PSEUDO_LESS_RATE,
        (Some((low, _)), Some((high, _))) => {
            if low.compare(high) == Ordering::Equal {
                table_rows / PSEUDO_EQUAL_RATE
            } else {
                table_rows / PSEUDO_BETWEEN_RATE
            }
        }
    };
    if rows < 0.0 {
        rows = 0.0;
    }
    rows.min(table_rows)
}

/// TiDB `getPseudoRowCountByIndexRanges` for one range over the index prefix.
/// `equal_prefix_len` is TiDB `Range.PrefixEqualLen`; a unique index fully
/// pinned by inclusive equalities is exactly one row, and every remaining
/// equal-prefix column divides the column estimate by 100.
pub fn index_range_rows(
    table_rows: f64,
    low: Option<&(Datum, bool)>,
    high: Option<&(Datum, bool)>,
    index_columns_len: usize,
    equal_prefix_len: usize,
    unique: bool,
) -> f64 {
    if table_rows == 0.0 {
        return 0.0;
    }
    let inclusive = !low.is_some_and(|(_, inc)| !*inc) && !high.is_some_and(|(_, inc)| !*inc);
    if unique && inclusive && equal_prefix_len >= index_columns_len {
        return 1.0;
    }
    let mut rows = column_range_rows(table_rows, low, high);
    // A unique index already pins the prefix to one value per equality; TiDB
    // does not add the extra 1/100 shrink for it (`range:[1,1]` on ab(a,b) is 10).
    // TiDB `getPseudoRowCountByIndexRanges` divides once per pinned prefix
    // column *before* the last one (`i = min(PrefixEqualLen, len(LowVal)-1)`),
    // so a point that pins only the leading column (`idx(a, c)` with `a = 1`,
    // `LowVal = [1]`) shrinks nothing and stays at the 1/1000 equal rate: 10.
    if !unique {
        for _ in 0..equal_prefix_len
            .saturating_sub(1)
            .min(index_columns_len.saturating_sub(1))
        {
            rows /= 100.0;
        }
    }
    if rows > table_rows {
        rows = table_rows / PSEUDO_LESS_RATE;
    }
    rows
}

/// Per-column ranges of a predicate list (TiDB `ranger`), where `<>` splits
/// into the two disjoint ranges `(-inf,v)` and `(v,+inf)`.
pub fn column_bound_sets(expr: &ExprNode) -> Vec<(String, Vec<Bounds>)> {
    let mut out: Vec<(String, Vec<Bounds>)> = Vec::new();
    for conjunct in expr.split_cnf() {
        let Some((column, sets)) = conjunct_bound_sets(&conjunct) else {
            continue;
        };
        match out
            .iter_mut()
            .find(|(name, _)| name.eq_ignore_ascii_case(&column))
        {
            Some((_, current)) => intersect_sets(current, &sets),
            None => out.push((column, sets)),
        }
    }
    out
}

/// Ranges a conjunct imposes on one column, including the `NOT IN` inversion.
///
/// Only selectivity estimation may use these: an index prefix (`col(5)`) cannot
/// seek with the inverted point set (TiDB cuts the prefix inside
/// `buildFromNot`), so access-path building keeps the plain predicate and calls
/// [`conjunct_bound_sets`] instead.
fn stats_bound_sets(expr: &ExprNode) -> Option<(String, Vec<Bounds>)> {
    match expr {
        ExprNode::InList(in_list) if in_list.not => not_in_bound_sets(in_list),
        ExprNode::Unary(unary) if unary.op == Op::Not => {
            if let ExprNode::InList(in_list) = unary.expr.as_ref()
                && !in_list.not
            {
                return not_in_bound_sets(in_list);
            }
            conjunct_bound_sets(expr)
        }
        // A same-column DNF (`a BETWEEN 0 AND 2 OR a < 2`) unions its arms into
        // one range set; other OR shapes keep the plain predicate.
        ExprNode::Binary(bin) if bin.op == Op::LogicOr => {
            dnf_range_bound_sets(expr).or_else(|| conjunct_bound_sets(expr))
        }
        _ => conjunct_bound_sets(expr),
    }
}

/// Column of a `col IS NULL` conjunct. TiDB's ranger turns it into a point
/// range with a `NULL` bound, so a composite index can seek
/// `[2 NULL,2 NULL]` instead of only the `col = 2` prefix.
pub fn is_null_column(expr: &ExprNode) -> Option<String> {
    let ExprNode::IsNull(isnull) = expr else {
        return None;
    };
    if isnull.not || !matches!(isnull.expr.as_ref(), ExprNode::Column(_)) {
        return None;
    }
    Some(isnull.expr.expr_key())
}

/// Ranges one conjunct imposes on one column.
pub fn conjunct_bound_sets(expr: &ExprNode) -> Option<(String, Vec<Bounds>)> {
    // `NOT (a >= 1)` is `a < 1`; TiDB's ranger flips the comparison before it
    // builds the range, so the scan still seeks instead of scanning.
    if let ExprNode::Unary(unary) = expr
        && unary.op == Op::Not
    {
        return negated_bound_sets(&unary.expr);
    }
    // DNF of equalities on the same column (`a = 1 OR a = 2`) → one multi-range
    // set. TiDB ranger builds these as `["1","1"], ["2","2"]` on a single index.
    if let Some(sets) = dnf_eq_bound_sets(expr) {
        return Some(sets);
    }
    // `a IN (1, 2)` is a DNF of equalities: TiDB ranger expands it into one
    // point range per value, so two IN lists on the same column intersect.
    if let Some(sets) = in_list_bound_sets(expr) {
        return Some(sets);
    }
    if let Some((column, value)) = expr.eq_key_const() {
        let point = (Some((value.clone(), true)), Some((value, true)));
        return Some((column, vec![point]));
    }
    if let Some((column, value)) = expr.ne_column_const() {
        // Out-of-domain NE against a negative constant (typical for unsigned
        // columns): TiDB keeps the NE in ExplainInfo but estimates it like a
        // one-sided `[0, +inf)` range (`3333.33`), not the two open ranges
        // around -1 and not the null-deducted `(-inf, 0)` less-rate.
        if matches!(&value, Datum::I64(v) if *v < 0)
            || matches!(&value, Datum::F64(v) if *v < 0.0)
            || matches!(&value, Datum::Decimal(d) if d.to_f64().ok().is_some_and(|f| f < 0.0))
        {
            return Some((column, vec![(Some((Datum::I64(0), true)), None)]));
        }
        // `a <> NULL` is UNKNOWN for every row: TiDB keeps the predicate but
        // estimates it as an empty range set (`… and f in (…)` → 0 rows).
        if value.is_null() {
            return Some((column, Vec::new()));
        }
        // TiDB ranger: `a <> v` → `(-inf,v), (v,+inf)`.
        let below = (None, Some((value.clone(), false)));
        let above = (Some((value, false)), None);
        return Some((column, vec![below, above]));
    }
    if let Some((column, low, high, high_inclusive)) = like_prefix_bound(expr) {
        return Some((
            column,
            vec![(Some((low, true)), Some((high, high_inclusive)))],
        ));
    }
    if let Some((column, op, value)) = expr.column_cmp_const() {
        if op == Op::Ne {
            if value.is_null() {
                return Some((column, Vec::new()));
            }
            let below = (None, Some((value.clone(), false)));
            let above = (Some((value, false)), None);
            return Some((column, vec![below, above]));
        }
        return expr
            .column_ranges()
            .into_iter()
            .find(|range| range.column.eq_ignore_ascii_case(&column))
            .map(|range| (column, vec![(range.low, range.high)]));
    }
    if let Some((column, _, _)) = expr.between_column_const() {
        return expr
            .column_ranges()
            .into_iter()
            .find(|range| range.column.eq_ignore_ascii_case(&column))
            .map(|range| (column, vec![(range.low, range.high)]));
    }
    // Expression key parts (`a+1 > 2`, `a+1 BETWEEN 1 AND 4`) seek an
    // expression index exactly like a plain column of the same shape.
    if let Some((column, op, value)) = expr.cmp_key_const() {
        let bounds = match op {
            Op::Lt => vec![(None, Some((value, false)))],
            Op::Le => vec![(None, Some((value, true)))],
            Op::Gt => vec![(Some((value, false)), None)],
            Op::Ge => vec![(Some((value, true)), None)],
            _ => return None,
        };
        return Some((column, bounds));
    }
    if let Some((column, low, high)) = expr.between_key_const() {
        return Some((column, vec![(Some((low, true)), Some((high, true)))]));
    }
    None
}

/// Bounds of `NOT <comparison>` (TiDB ranger negation).
fn negated_bound_sets(expr: &ExprNode) -> Option<(String, Vec<Bounds>)> {
    // TiDB's ranger does not derive a range for the negation of a null-safe
    // equality (`NOT (a <=> v)`); the predicate keeps the default 0.8 factor.
    if matches!(expr, ExprNode::Binary(bin) if bin.op == Op::NullSafeEq) {
        return None;
    }
    // `NOT (col <> v)` is `col = v` (a single point), while `NOT (col = v)`
    // splits into the two exclusive ranges around `v`.
    if let Some((column, value)) = expr.ne_column_const() {
        let point = (Some((value.clone(), true)), Some((value, true)));
        return Some((column, vec![point]));
    }
    if let Some((column, value)) = expr.eq_column_const() {
        let below = (None, Some((value.clone(), false)));
        let above = (Some((value, false)), None);
        return Some((column, vec![below, above]));
    }
    if let Some((column, op, value)) = expr
        .column_cmp_const()
        .or_else(|| expr.cmp_key_const())
    {
        let flipped = match op {
            Op::Lt => Op::Ge,
            Op::Le => Op::Gt,
            Op::Gt => Op::Le,
            Op::Ge => Op::Lt,
            Op::Ne => {
                let point = (Some((value.clone(), true)), Some((value, true)));
                return Some((column, vec![point]));
            }
            Op::Eq => {
                let below = (None, Some((value.clone(), false)));
                let above = (Some((value, false)), None);
                return Some((column, vec![below, above]));
            }
            _ => return None,
        };
        return Some((column, cmp_bounds(flipped, value)?));
    }
    if let Some((column, low, high)) = expr
        .between_column_const()
        .or_else(|| expr.between_key_const())
    {
        // `NOT BETWEEN` keeps everything outside `[low, high]`.
        return Some((
            column,
            vec![(None, Some((low, false))), (Some((high, false)), None)],
        ));
    }
    if let Some((column, value)) = expr.eq_key_const() {
        let below = (None, Some((value.clone(), false)));
        let above = (Some((value, false)), None);
        return Some((column, vec![below, above]));
    }
    None
}

/// One-sided bounds of `expr <op> value` (`<`, `<=`, `>`, `>=`).
fn cmp_bounds(op: Op, value: Datum) -> Option<Vec<Bounds>> {
    Some(match op {
        Op::Lt => vec![(None, Some((value, false)))],
        Op::Le => vec![(None, Some((value, true)))],
        Op::Gt => vec![(Some((value, false)), None)],
        Op::Ge => vec![(Some((value, true)), None)],
        _ => return None,
    })
}

/// Parsed literal `LIKE` pattern: the column and the literal prefix before
/// the first wildcard (`%` or `_`, unescaped). `has_wildcard` distinguishes
/// an exact literal (`LIKE 'aa'`) from a range pattern (`LIKE 'aa%'`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LikePattern {
    pub column: String,
    pub prefix: Vec<u8>,
    pub has_wildcard: bool,
    /// The first wildcard is `_` (a range start must stay exclusive under
    /// NO PAD collations; PAD SPACE keeps it inclusive).
    pub first_underscore: bool,
    /// A wildcard (`%` or `_`) appears anywhere after the first one.
    pub more_wildcards: bool,
    /// The first wildcard is the final byte of the pattern (`prefix%`).
    pub wildcard_is_last: bool,
}

/// Parse the literal prefix of a `col LIKE 'pattern'` conjunct.
pub fn like_pattern(expr: &ExprNode) -> Option<LikePattern> {
    let ExprNode::Like(like) = expr else {
        return None;
    };
    if like.not {
        return None;
    }
    let column = match like.expr.as_ref() {
        ExprNode::Column(column) => column.name.clone(),
        other => other.expr_key(),
    };
    let Datum::Bytes(pattern) = like.pattern.const_datum()? else {
        return None;
    };
    let mut prefix: Vec<u8> = Vec::new();
    let mut has_wildcard = false;
    let mut first_underscore = false;
    let mut more_wildcards = false;
    let mut wildcard_is_last = false;
    let mut index = 0;
    while index < pattern.len() {
        match pattern[index] {
            b'%' | b'_' => {
                has_wildcard = true;
                first_underscore = pattern[index] == b'_';
                more_wildcards = pattern[index + 1..]
                    .iter()
                    .any(|b| *b == b'%' || *b == b'_');
                wildcard_is_last = index + 1 == pattern.len();
                break;
            }
            // MySQL escapes: `\%`, `\_`, `\\`.
            b'\\' if index + 1 < pattern.len() => {
                prefix.push(pattern[index + 1]);
                index += 2;
                continue;
            }
            byte => prefix.push(byte),
        }
        index += 1;
    }
    Some(LikePattern {
        column,
        prefix,
        has_wildcard,
        first_underscore,
        more_wildcards,
        wildcard_is_last,
    })
}

/// `expr LIKE 'prefix%'`: the leading literal bytes of a literal pattern seek
/// `[prefix, prefix_next)`. A pattern without wildcards is an exact point
/// `[pattern, pattern]` (the bounds are returned with `high_inclusive = true`).
/// A prefix shorter than the whole pattern keeps the LIKE as a residual filter
/// (the range alone matches extra rows), so callers must not consume the
/// conjunct.
pub fn like_prefix_bound(expr: &ExprNode) -> Option<(String, Datum, Datum, bool)> {
    let pattern = like_pattern(expr)?;
    let LikePattern {
        column,
        prefix,
        has_wildcard,
        ..
    } = pattern;
    if !has_wildcard {
        // A literal pattern with no wildcards compares as an equality point
        // (`a LIKE 'aa'` seeks `range:["\x00A\x00A","\x00A\x00A"]`). Under a
        // PAD SPACE collation trailing spaces fold away in the encoded key.
        return Some((
            column,
            Datum::Bytes(prefix.clone()),
            Datum::Bytes(prefix),
            true,
        ));
    }
    if prefix.is_empty() {
        return None;
    }
    // Next prefix: bump the last byte that is not already saturated.
    let mut upper = prefix.clone();
    while let Some(last) = upper.pop() {
        if last < 0xff {
            upper.push(last + 1);
            return Some((column, Datum::Bytes(prefix), Datum::Bytes(upper), false));
        }
    }
    None
}

/// `a = 1 OR a = 2 …` over one column: point range per DNF arm.
/// Constant-false arms (`or(eq(a, 1), 0)`) are ignored so the estimate matches
/// the surviving equality (TiDB keeps the `or(…, 0)` text but uses eq NDV).
fn dnf_eq_bound_sets(expr: &ExprNode) -> Option<(String, Vec<Bounds>)> {
    let arms = expr.split_dnf();
    if arms.len() < 2 {
        return None;
    }
    let mut column: Option<String> = None;
    let mut ranges = Vec::with_capacity(arms.len());
    for arm in &arms {
        if let ExprNode::Value(v) = arm {
            if v.datum.is_null() || matches!(v.datum, Datum::I64(0) | Datum::U64(0)) {
                continue;
            }
            return None;
        }
        let (name, value) = arm.eq_key_const()?;
        match &column {
            Some(have) if !have.eq_ignore_ascii_case(&name) => return None,
            _ => column = Some(name),
        }
        ranges.push((Some((value.clone(), true)), Some((value, true))));
    }
    if ranges.is_empty() {
        return None;
    }
    Some((column?, ranges))
}

/// A DNF whose every arm is a conjunction of comparisons on one column
/// (`a BETWEEN 0 AND 2 OR a < 2`). TiDB builds a single range set over that
/// column, so the arms union: the estimate is the merged range's row count,
/// not the independence combination `1 - Π(1 - sᵢ)`, which counts the overlap
/// between the arms twice.
fn dnf_range_bound_sets(expr: &ExprNode) -> Option<(String, Vec<Bounds>)> {
    // Equalities keep their arm order (`or(a = 2, a = 1)`); the estimator does
    // not care, but `dnf_eq_bound_sets` already owns that shape.
    if let Some(sets) = dnf_eq_bound_sets(expr) {
        return Some(sets);
    }
    let arms = expr.split_dnf();
    if arms.len() < 2 {
        return None;
    }
    let mut column: Option<String> = None;
    let mut union: Vec<Bounds> = Vec::new();
    for arm in &arms {
        let conjuncts = arm.split_cnf();
        if conjuncts.is_empty() {
            return None;
        }
        let mut arm_sets: Option<Vec<Bounds>> = None;
        for conjunct in &conjuncts {
            let (name, ranges) = stats_bound_sets(conjunct)?;
            match &column {
                Some(have) if !have.eq_ignore_ascii_case(&name) => return None,
                _ => column = Some(name),
            }
            match &mut arm_sets {
                None => arm_sets = Some(ranges),
                Some(current) => intersect_sets(current, &ranges),
            }
        }
        union_sets(&mut union, &arm_sets?);
    }
    Some((column?, union))
}

/// Union of two range sets over one column: overlapping ranges merge.
fn union_sets(target: &mut Vec<Bounds>, other: &[Bounds]) {
    target.extend(other.iter().cloned());
    target.sort_by(|a, b| match (a.0.as_ref(), b.0.as_ref()) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (Some((left, _)), Some((right, _))) => left.compare(right),
    });
    let mut merged: Vec<Bounds> = Vec::with_capacity(target.len());
    for (low, high) in target.drain(..) {
        match merged.last_mut() {
            Some((_, last_high)) if ranges_touch(last_high, &low) => {
                *last_high = looser_high(last_high.clone(), high);
            }
            _ => merged.push((low, high)),
        }
    }
    *target = merged;
}

/// Whether the range starting at `low` continues the one ending at `high`.
/// Two ranges that meet only in an excluded endpoint stay apart: `(-inf,2)`
/// and `(2,3]` do not become `(-inf,3]`, which would include the value 2.
fn ranges_touch(high: &Option<(Datum, bool)>, low: &Option<(Datum, bool)>) -> bool {
    match (high, low) {
        (None, _) | (_, None) => true,
        (Some((high, high_inc)), Some((low, low_inc))) => match high.compare(low) {
            Ordering::Greater => true,
            Ordering::Less => false,
            Ordering::Equal => *high_inc || *low_inc,
        },
    }
}

fn looser_high(
    current: Option<(Datum, bool)>,
    other: Option<(Datum, bool)>,
) -> Option<(Datum, bool)> {
    match (current, other) {
        (None, _) | (_, None) => None,
        (Some((a, a_inc)), Some((b, b_inc))) => Some(match a.compare(&b) {
            Ordering::Greater => (a, a_inc),
            Ordering::Less => (b, b_inc),
            Ordering::Equal => (a, a_inc || b_inc),
        }),
    }
}

/// `a IN (1, 2, …)` over one bare column with literal values: TiDB's ranger
/// detaches it into one point range per value (`["1","1"], ["2","2"]`), which
/// lets a second IN list on the same column intersect down to a subrange.
/// `NOT IN` and non-literal lists stay opaque expression filters.
fn in_list_bound_sets(expr: &ExprNode) -> Option<(String, Vec<Bounds>)> {
    let ExprNode::InList(in_list) = expr else {
        return None;
    };
    if in_list.not || in_list.list.is_empty() {
        return None;
    }
    // A bare column keeps its declared spelling; a generated-column body or a
    // functional index key (`a+1 IN (1, 2, 3)`) matches the index part through
    // the canonical expression text.
    let column = match in_list.expr.as_ref() {
        ExprNode::Column(column) => column.name.clone(),
        other => other.expr_key(),
    };
    let mut ranges = Vec::with_capacity(in_list.list.len());
    for item in &in_list.list {
        // A signed literal (`-30`) arrives as a unary minus node; TiDB's parser
        // folds it, so the ranger still sees a point.
        let value = item.const_datum()?;
        // TiDB's ranger drops NULL members of an IN list when building point
        // ranges (`col IN (NULL, 1)` → one equal-range), so selectivity is
        // `1/1000` not `2/1000`.
        if value.is_null() {
            continue;
        }
        let point = (Some((value.clone(), true)), Some((value, true)));
        // TiDB's ranger keeps the point set sorted and de-duplicated, so the
        // EXPLAIN range list follows value order, not the written order.
        if !ranges.contains(&point) {
            ranges.push(point);
        }
    }
    if ranges.is_empty() {
        return None;
    }
    ranges.sort_by(|a, b| match (a.0.as_ref(), b.0.as_ref()) {
        (Some((left, _)), Some((right, _))) => left.compare(right),
        (None, None) => std::cmp::Ordering::Equal,
        (None, Some(_)) => std::cmp::Ordering::Less,
        (Some(_), None) => std::cmp::Ordering::Greater,
    });
    Some((column, ranges))
}

/// `a NOT IN (1, 2, …)` over one bare column with literal values: TiDB's
/// ranger inverts the IN point set into `(-inf,v1), (v1,v2), …, (vn,+inf)`.
/// `buildFromNot` starts the first range at a `NULL` low bound, which the
/// pseudo estimator counts like any other two-sided range.
fn not_in_bound_sets(
    in_list: &sealdb_parser::ast::expressions::InListExpr,
) -> Option<(String, Vec<Bounds>)> {
    if in_list.list.is_empty() {
        return None;
    }
    // A bare column keeps its declared spelling; a generated-column body or a
    // functional index key (`a+1 NOT IN (1, 2)`) matches the index part through
    // the canonical expression text.
    let column = match in_list.expr.as_ref() {
        ExprNode::Column(column) => column.name.clone(),
        other => other.expr_key(),
    };
    let mut values: Vec<Datum> = Vec::with_capacity(in_list.list.len());
    for item in &in_list.list {
        let value = item.const_datum()?;
        // TiDB `buildFromNot` gives up on a list containing NULL and keeps the
        // full range; the NOT IN itself is still applied as a filter.
        if value.is_null() {
            return Some((column, vec![(None, None)]));
        }
        if !values.iter().any(|known| known.compare(&value).is_eq()) {
            values.push(value);
        }
    }
    values.sort_by(|a, b| a.compare(b));
    let mut ranges = Vec::with_capacity(values.len() + 1);
    // `buildFromNot` starts the first range at a `NULL` low bound, not at
    // `MinNotNull`: the pseudo estimator then counts the NULL rows inside it.
    let below = (Some((Datum::Null, false)), Some((values[0].clone(), false)));
    ranges.push(below);
    for pair in values.windows(2) {
        ranges.push((
            Some((pair[0].clone(), false)),
            Some((pair[1].clone(), false)),
        ));
    }
    ranges.push((Some((values[values.len() - 1].clone(), false)), None));
    drop_empty_intervals(&mut ranges);
    Some((column, ranges))
}

/// TiDB `validInterval`: an exclusive low `v` and exclusive high `v + 1` encode
/// to the same key for integer columns, so the range holds no value at all and
/// the ranger drops it — `a > 1 AND a < 2` is empty on an INT column, and
/// `a NOT IN (1, 2, 3)` keeps only `(-inf,1)` and `(3,+inf)`.
fn empty_integer_interval(low: &Option<(Datum, bool)>, high: &Option<(Datum, bool)>) -> bool {
    let (Some((low, false)), Some((high, false))) = (low, high) else {
        return false;
    };
    match (low, high) {
        (Datum::I64(low), Datum::I64(high)) => low.checked_add(1) == Some(*high),
        (Datum::U64(low), Datum::U64(high)) => low.checked_add(1) == Some(*high),
        _ => false,
    }
}

fn drop_empty_intervals(ranges: &mut Vec<Bounds>) {
    ranges.retain(|(low, high)| !empty_integer_interval(low, high));
}

/// Intersect two range sets over the same column (empty ranges drop out).
pub fn intersect_sets(target: &mut Vec<Bounds>, other: &[Bounds]) {
    let mut merged = Vec::new();
    for a in target.iter() {
        for b in other.iter() {
            if let Some(range) = intersect_bounds(a, b) {
                merged.push(range);
            }
        }
    }
    // TiDB validates the merged point list interval by interval, so an
    // exclusive integer gap (`a > 1 AND a < 2`) disappears here too.
    drop_empty_intervals(&mut merged);
    *target = merged;
}

/// Intersection of two ranges; `None` when the result is empty.
pub fn intersect_bounds(a: &Bounds, b: &Bounds) -> Option<Bounds> {
    let low = tighter_low(a.0.clone(), b.0.clone());
    let high = tighter_high(a.1.clone(), b.1.clone());
    if let (Some((low_value, low_inc)), Some((high_value, high_inc))) = (&low, &high) {
        match low_value.compare(high_value) {
            Ordering::Greater => return None,
            Ordering::Equal if !(*low_inc && *high_inc) => return None,
            _ => {}
        }
    }
    Some((low, high))
}

/// TiDB `ranger.Range.String()` joined for a range set:
/// `[-inf,2013-11-01 00:00:00), (2013-11-01 00:00:00,+inf]`.
pub fn ranges_text(ranges: &[Bounds]) -> String {
    ranges
        .iter()
        .map(|(low, high)| range_text(low.as_ref(), high.as_ref()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Sum of TiDB `getPseudoRowCountByIndexRanges` over a range set.
pub fn index_ranges_rows(
    table_rows: f64,
    ranges: &[Bounds],
    index_columns_len: usize,
    equal_prefix_len: usize,
    unique: bool,
) -> f64 {
    let mut rows: f64 = 0.0;
    for (low, high) in ranges {
        let mut range_rows = index_range_rows(
            table_rows,
            low.as_ref(),
            high.as_ref(),
            index_columns_len,
            equal_prefix_len,
            unique,
        );
        if low.is_none() && high.is_some() {
            // Both open-ended sides already subtract the NULL share; the split
            // ranges of `<>` must not double count it.
            range_rows = range_rows.max(0.0);
        }
        rows += range_rows;
    }
    rows.min(table_rows)
}

/// TiDB `ranger.Range.String()` for a single-column range: `[-inf,3)`,
/// `[1,1]`, `(3,+inf]`.
pub fn range_text(low: Option<&(Datum, bool)>, high: Option<&(Datum, bool)>) -> String {
    let (low_text, low_bracket) = match low {
        Some((value, inclusive)) => (format_datum(value), if *inclusive { "[" } else { "(" }),
        None => ("-inf".to_string(), "["),
    };
    let (high_text, high_bracket) = match high {
        Some((value, inclusive)) => (format_datum(value), if *inclusive { "]" } else { ")" }),
        None => ("+inf".to_string(), "]"),
    };
    format!("{low_bracket}{low_text},{high_text}{high_bracket}")
}

/// TiDB `formatDatum` for range bounds: integers plain, strings quoted,
/// temporal values in their canonical text form.
pub fn format_datum(value: &Datum) -> String {
    match value {
        Datum::Bytes(bytes) | Datum::Bit(bytes) => quote_go_string(bytes),
        // An `ENUM` key part stores the member label, which TiDB prints quoted.
        Datum::Enum(e) => quote_go_string(&e.label),
        other => other.display(),
    }
}

/// Quote a byte string the way TiDB does when printing range bounds.
///
/// TiDB renders datum bounds with Go's `strconv.Quote`: printable ASCII and
/// printable UTF-8 characters are kept verbatim, common control characters use
/// their short escape (`\t`, `\n`, ...), and any byte that is not part of a
/// valid printable UTF-8 sequence is emitted as a `\xNN` hex escape.
fn quote_go_string(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() + 2);
    out.push('"');
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        match byte {
            b'"' => {
                out.push_str("\\\"");
                index += 1;
            }
            b'\\' => {
                out.push_str("\\\\");
                index += 1;
            }
            b'\x07' => {
                out.push_str("\\a");
                index += 1;
            }
            b'\x08' => {
                out.push_str("\\b");
                index += 1;
            }
            b'\t' => {
                out.push_str("\\t");
                index += 1;
            }
            b'\x0b' => {
                out.push_str("\\v");
                index += 1;
            }
            b'\x0c' => {
                out.push_str("\\f");
                index += 1;
            }
            b'\n' => {
                out.push_str("\\n");
                index += 1;
            }
            b'\r' => {
                out.push_str("\\r");
                index += 1;
            }
            0x20..=0x7e => {
                out.push(byte as char);
                index += 1;
            }
            _ => match leading_utf8_char(&bytes[index..]) {
                Some((ch, len)) if ch.is_control() && (ch as u32) < 0x80 => {
                    // Go's `strconv.Quote` keeps ASCII control bytes in the
                    // `\xNN` form and only switches to `\u` above U+007F.
                    out.push_str(&format!("\\x{:02x}", ch as u32));
                    index += len;
                }
                Some((ch, len)) if ch.is_control() => {
                    out.push_str(&format!("\\u{:04x}", ch as u32));
                    index += len;
                }
                Some((ch, len)) => {
                    out.push(ch);
                    index += len;
                }
                None => {
                    out.push_str(&format!("\\x{byte:02x}"));
                    index += 1;
                }
            },
        }
    }
    out.push('"');
    out
}

/// Decode the first UTF-8 character of `bytes` without scanning past it.
fn leading_utf8_char(bytes: &[u8]) -> Option<(char, usize)> {
    let window = &bytes[..bytes.len().min(4)];
    match std::str::from_utf8(window) {
        Ok(text) => text.chars().next().map(|ch| (ch, ch.len_utf8())),
        Err(err) => {
            let valid = &window[..err.valid_up_to()];
            if valid.is_empty() {
                return None;
            }
            let ch = std::str::from_utf8(valid).ok()?.chars().next()?;
            Some((ch, ch.len_utf8()))
        }
    }
}

/// Bounds of a single `col <op> const` / `BETWEEN` conjunct.
pub fn conjunct_column_range(expr: &ExprNode) -> Option<(String, ColumnRange)> {
    // `col = const` ranger folds to an inclusive point range `[v, v]`. Only a
    // bare column gets column selectivity: `cast(col AS …) = const` is an opaque
    // expression filter (TiDB keeps the 0.8 factor).
    if let Some((column, value)) = expr.eq_column_const() {
        return Some((
            column.clone(),
            ColumnRange {
                column,
                low: Some((value.clone(), true)),
                high: Some((value, true)),
            },
        ));
    }
    if let Some((column, _, _)) = expr.column_cmp_const() {
        return expr
            .column_ranges()
            .into_iter()
            .find(|range| range.column.eq_ignore_ascii_case(&column))
            .map(|range| (column, range));
    }
    if let Some((column, _, _)) = expr.between_column_const() {
        return expr
            .column_ranges()
            .into_iter()
            .find(|range| range.column.eq_ignore_ascii_case(&column))
            .map(|range| (column, range));
    }
    None
}

/// Merge two bounds over the same column (TiDB intersects ranges).
pub fn merge_bounds(target: &mut Bounds, other: &Bounds) {
    target.0 = tighter_low(target.0.take(), other.0.clone());
    target.1 = tighter_high(target.1.take(), other.1.clone());
}

/// A bound pinned to `NULL` (`KindNull` in TiDB's ranger), which sits below
/// the `MinNotNull` sentinel represented by `None`.
fn is_null_bound(bound: &Option<(Datum, bool)>) -> bool {
    matches!(bound, Some((Datum::Null, _)))
}

fn tighter_low(
    current: Option<(Datum, bool)>,
    other: Option<(Datum, bool)>,
) -> Option<(Datum, bool)> {
    // TiDB encodes `NULL` below `MinNotNull`, so a range that starts at NULL is
    // the loosest lower bound and `None` (MinNotNull) narrows it.
    match (is_null_bound(&current), is_null_bound(&other)) {
        (true, false) => return other,
        (false, true) => return current,
        _ => {}
    }
    match (current, other) {
        (None, other) => other,
        (current, None) => current,
        (Some((a, a_inc)), Some((b, b_inc))) => Some(match a.compare(&b) {
            Ordering::Greater => (a, a_inc),
            Ordering::Less => (b, b_inc),
            Ordering::Equal => (a, a_inc && b_inc),
        }),
    }
}

fn tighter_high(
    current: Option<(Datum, bool)>,
    other: Option<(Datum, bool)>,
) -> Option<(Datum, bool)> {
    match (current, other) {
        (None, other) => other,
        (current, None) => current,
        (Some((a, a_inc)), Some((b, b_inc))) => Some(match a.compare(&b) {
            Ordering::Less => (a, a_inc),
            Ordering::Greater => (b, b_inc),
            Ordering::Equal => (a, a_inc && b_inc),
        }),
    }
}

/// TiDB `selectivity` over a CNF list with pseudo stats: each column's merged
/// range set keeps `range_rows / table_rows`, unrecognized predicates `0.8`.
/// Conjuncts that describe the same column intersect (TiDB `MergeDNF`), so
/// `a IN (1,2) AND a IN (1,3)` estimates as the single remaining point range.
pub fn filter_rows(conjuncts: &[ExprNode], table_rows: f64) -> f64 {
    filter_rows_with_domains(conjuncts, table_rows, &[])
}

/// Like [`filter_rows`], but first clamps integer literals/ranges into each
/// column's numeric domain (TiDB ranger does this while building the DNF).
pub fn filter_rows_with_domains(
    conjuncts: &[ExprNode],
    table_rows: f64,
    domains: &[(String, NumericDomain)],
) -> f64 {
    if table_rows <= 0.0 {
        return 0.0;
    }
    let mut per_column: Vec<(String, Vec<Bounds>)> = Vec::new();
    let mut total = 1.0f64;
    for conjunct in conjuncts {
        if isnull_column(conjunct).is_some() {
            // TiDB `IS NULL` is the NULL point range: `tableRows / 1000` rows.
            total *= 1.0 / PSEUDO_EQUAL_RATE;
            continue;
        }
        let Some((column, mut ranges)) = stats_bound_sets(conjunct) else {
            total *= SELECTION_FACTOR;
            continue;
        };
        // A cast around the column (`cast(c, double) = 0`) cannot build a
        // range on the column: TiDB keeps the default selection factor.
        if !conjunct
            .referenced_columns()
            .iter()
            .any(|(_, name)| name.eq_ignore_ascii_case(&column))
        {
            total *= SELECTION_FACTOR;
            continue;
        }
        if let Some(domain) = domain_for(domains, &column) {
            ranges = clamp_ranges_to_domain(ranges, *domain);
        }
        match per_column
            .iter_mut()
            .find(|(name, _)| name.eq_ignore_ascii_case(&column))
        {
            Some((_, current)) => intersect_sets(current, &ranges),
            None => per_column.push((column, ranges)),
        }
    }
    for (_, ranges) in &per_column {
        let rows: f64 = ranges
            .iter()
            .map(|bounds| column_range_rows(table_rows, bounds.0.as_ref(), bounds.1.as_ref()))
            .sum();
        total *= rows.min(table_rows) / table_rows;
    }
    (table_rows * total).clamp(0.0, table_rows)
}

/// TiDB `cardinality.Selectivity` over an unanalyzed table's pushed-down
/// filters, as a selectivity instead of a row count.
///
/// Columns keep `range_rows / table_rows` (a row handle's point range is
/// exactly one row), `not(isnull(col))` is the `(MinNotNull, MaxValue)` range,
/// and a DNF arm combines its terms under the independence assumption
/// (`1 - Π(1 - sᵢ)`). Predicates with no range keep `selectionFactor`.
/// Returns `None` for a DNF arm it cannot model, so callers can fall back.
/// Does `expr` contain an explicit `COLLATE` metadata wrapper? TiDB's ranger
/// cannot build a plain column range for such a comparison.
fn contains_explicit_collation(expr: &ExprNode) -> bool {
    match expr {
        ExprNode::Func(f) if f.name.eq_ignore_ascii_case("__collate") => {
            // A binary collation stays range-compatible; a case-insensitive
            // (or otherwise non-binary) override makes the comparison opaque.
            if !sealdb_parser::ast::expressions::explicit_collation_is_binary(f) {
                return true;
            }
            f.args.first().is_some_and(contains_explicit_collation)
        }
        ExprNode::Func(f) => f.args.iter().any(contains_explicit_collation),
        ExprNode::Binary(b) => {
            contains_explicit_collation(&b.left) || contains_explicit_collation(&b.right)
        }
        ExprNode::Unary(u) => contains_explicit_collation(&u.expr),
        ExprNode::Cast(c) => contains_explicit_collation(&c.expr),
        ExprNode::InList(i) => {
            contains_explicit_collation(&i.expr) || i.list.iter().any(contains_explicit_collation)
        }
        ExprNode::Between(b) => {
            contains_explicit_collation(&b.expr)
                || contains_explicit_collation(&b.low)
                || contains_explicit_collation(&b.high)
        }
        ExprNode::Like(l) => {
            contains_explicit_collation(&l.expr) || contains_explicit_collation(&l.pattern)
        }
        ExprNode::IsNull(i) => contains_explicit_collation(&i.expr),
        _ => false,
    }
}

pub fn selectivity(conjuncts: &[ExprNode], table_rows: f64, handle: Option<&str>) -> Option<f64> {
    selectivity_with_domains(conjuncts, table_rows, handle, &[])
}

/// Like [`selectivity`], but clamps integer ranges into each column's numeric
/// domain first (see [`filter_rows_with_domains`]).
pub fn selectivity_with_domains(
    conjuncts: &[ExprNode],
    table_rows: f64,
    handle: Option<&str>,
    domains: &[(String, NumericDomain)],
) -> Option<f64> {
    if table_rows <= 0.0 {
        return Some(1.0);
    }
    let mut per_column: Vec<(String, Vec<Bounds>)> = Vec::new();
    let mut dnf: Vec<ExprNode> = Vec::new();
    let mut total = 1.0f64;
    for conjunct in conjuncts {
        if isnull_column(conjunct).is_some() {
            // TiDB `IS NULL` is the NULL point range: `tableRows / 1000` rows.
            total *= 1.0 / PSEUDO_EQUAL_RATE;
            continue;
        }
        let (column, bounds) = if let Some(column) = not_isnull_column(conjunct) {
            // `not(isnull(col))` seeks `(MinNotNull, MaxValue)` on the column.
            (column, vec![(None, None)])
        } else if truthy_column(conjunct).is_some() {
            // A bare column in a condition is `col IS TRUE`: TiDB's ranger
            // builds `(-inf, 0) ∪ (0, +inf)`, i.e. `2/3 - nullRate` of the
            // table rather than the generic selection factor.
            total *= 2.0 / PSEUDO_LESS_RATE - 1.0 / PSEUDO_EQUAL_RATE;
            continue;
        } else if contains_explicit_collation(conjunct) {
            // An explicit `COLLATE` in a comparison prevents TiDB's ranger
            // from deriving a column range (the comparison may use a
            // different collation than the column's), so the default
            // selection factor applies.
            if matches!(conjunct, ExprNode::Binary(bin) if bin.op == Op::LogicOr) {
                dnf.push(conjunct.clone());
            } else {
                total *= SELECTION_FACTOR;
            }
            continue;
        } else if let Some((column, mut ranges)) = stats_bound_sets(conjunct) {
            // A key that is not a real column of the predicate — a cast around
            // the column (`cast(c, double) = 0`) reports its expression text —
            // has no pseudo range: TiDB keeps the default selection factor.
            if !conjunct
                .referenced_columns()
                .iter()
                .any(|(_, name)| name.eq_ignore_ascii_case(&column))
            {
                total *= SELECTION_FACTOR;
                continue;
            }
            if let Some(domain) = domain_for(domains, &column) {
                ranges = clamp_ranges_to_domain(ranges, *domain);
            }
            (column, ranges)
        } else if matches!(conjunct, ExprNode::Binary(bin) if bin.op == Op::LogicOr) {
            dnf.push(conjunct.clone());
            continue;
        } else {
            total *= SELECTION_FACTOR;
            continue;
        };
        match per_column
            .iter_mut()
            .find(|(name, _)| name.eq_ignore_ascii_case(&column))
        {
            Some((_, current)) => intersect_sets(current, &bounds),
            None => per_column.push((column, bounds)),
        }
    }
    for (column, ranges) in &per_column {
        let is_handle = handle.is_some_and(|name| name.eq_ignore_ascii_case(column));
        let is_unsigned = domain_for(domains, column).is_some_and(|domain| domain.min == 0);
        let rows: f64 = ranges
            .iter()
            .map(|bounds| {
                if is_handle && !is_unsigned {
                    signed_handle_range_rows(table_rows, bounds.0.as_ref(), bounds.1.as_ref())
                } else if is_handle {
                    handle_range_rows(table_rows, bounds.0.as_ref(), bounds.1.as_ref())
                } else {
                    column_range_rows(table_rows, bounds.0.as_ref(), bounds.1.as_ref())
                }
            })
            .sum();
        total *= rows.min(table_rows) / table_rows;
    }
    for cond in &dnf {
        let items = cond.split_dnf();
        // TiDB leaves a single-arm DNF (or a failed flatten) to the default
        // selection factor.
        if items.len() <= 1 {
            total *= SELECTION_FACTOR;
            continue;
        }
        // A DNF made solely of JSON predicates has no column range to anchor
        // TiDB's DNF independence estimate, so TiDB keeps the default factor.
        let all_json_func_arms = items.iter().all(|item| {
            let arm = item.split_cnf();
            arm.len() == 1
                && matches!(
                    &arm[0],
                    ExprNode::Func(func)
                        if matches!(
                            func.name.to_ascii_lowercase().as_str(),
                            "json_memberof" | "json_contains" | "json_overlaps"
                        )
                )
        });
        if all_json_func_arms {
            total *= SELECTION_FACTOR;
            continue;
        }
        let mut dnf_selectivity = 0.0f64;
        let mut seen_items = std::collections::HashSet::new();
        for item in items {
            if !seen_items.insert(item.restore_string()) {
                continue;
            }
            // Constant false/true arms (`or(eq(a, 1), 0)`): TiDB drops the
            // zero arm from the estimate so the OR matches the eq selectivity.
            if let ExprNode::Value(v) = &item {
                if v.datum.is_null() || matches!(v.datum, Datum::I64(0) | Datum::U64(0)) {
                    continue;
                }
                if matches!(v.datum, Datum::I64(n) if n != 0)
                    || matches!(v.datum, Datum::U64(n) if n != 0)
                {
                    dnf_selectivity = 1.0;
                    break;
                }
            }
            let arm = selectivity_with_domains(&item.split_cnf(), table_rows, handle, domains)?;
            dnf_selectivity = dnf_selectivity + arm - dnf_selectivity * arm;
        }
        total *= dnf_selectivity;
    }
    Some(total)
}

/// Numeric domain of an integer column. TiDB's ranger discards `IN` values
/// outside the column's signed/unsigned range and clamps range bounds into it
/// before estimating rows (`a BETWEEN -… AND …` on `BIGINT UNSIGNED`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NumericDomain {
    pub min: i128,
    pub max: i128,
}

impl NumericDomain {
    pub fn from_field_type(ft: &sealdb_types::FieldType) -> Option<Self> {
        let (min, max) = match ft.tp {
            sealdb_types::TYPE_TINY if ft.is_unsigned() => (0, 255),
            sealdb_types::TYPE_TINY => (-128, 127),
            sealdb_types::TYPE_SHORT if ft.is_unsigned() => (0, 65_535),
            sealdb_types::TYPE_SHORT => (-32_768, 32_767),
            sealdb_types::TYPE_INT24 if ft.is_unsigned() => (0, 16_777_215),
            sealdb_types::TYPE_INT24 => (-8_388_608, 8_388_607),
            sealdb_types::TYPE_LONG if ft.is_unsigned() => (0, 4_294_967_295),
            sealdb_types::TYPE_LONG => (-2_147_483_648, 2_147_483_647),
            sealdb_types::TYPE_LONG_LONG if ft.is_unsigned() => (0, 18_446_744_073_709_551_615),
            sealdb_types::TYPE_LONG_LONG => (-9_223_372_036_854_775_808, 9_223_372_036_854_775_807),
            _ => return None,
        };
        Some(Self { min, max })
    }
}

fn datum_as_i128(datum: &Datum) -> Option<i128> {
    match datum {
        Datum::I64(v) => Some(i128::from(*v)),
        Datum::U64(v) => Some(i128::from(*v)),
        Datum::Year(v) => Some(i128::from(*v)),
        _ => None,
    }
}

fn i128_as_datum(value: i128) -> Datum {
    if value >= i128::from(i64::MIN) && value <= i128::from(i64::MAX) {
        Datum::I64(value as i64)
    } else if value >= 0 && value <= i128::from(u64::MAX) {
        Datum::U64(value as u64)
    } else {
        Datum::I64(value as i64)
    }
}

fn clamp_bounds_to_domain(
    mut low: Option<(Datum, bool)>,
    mut high: Option<(Datum, bool)>,
    domain: NumericDomain,
) -> Option<Bounds> {
    if let (Some((lo, true)), Some((hi, true))) = (&low, &high)
        && lo.compare(hi) == Ordering::Equal
    {
        let value = datum_as_i128(lo)?;
        return (value >= domain.min && value <= domain.max).then_some((low, high));
    }
    if let Some((value, _)) = &low
        && let Some(value) = datum_as_i128(value)
    {
        if value > domain.max {
            return None;
        }
        if value < domain.min {
            low = Some((i128_as_datum(domain.min), true));
        }
    }
    if let Some((value, inclusive)) = &high
        && let Some(value) = datum_as_i128(value)
    {
        if value < domain.min || (value == domain.min && !*inclusive) {
            return None;
        }
        if value > domain.max {
            high = Some((i128_as_datum(domain.max), true));
        }
    }
    if let (Some((lo, lo_inc)), Some((hi, hi_inc))) = (&low, &high) {
        match lo.compare(hi) {
            Ordering::Greater => return None,
            Ordering::Equal if !(*lo_inc && *hi_inc) => return None,
            _ => {}
        }
    }
    Some((low, high))
}

fn domain_for<'a>(
    domains: &'a [(String, NumericDomain)],
    column: &str,
) -> Option<&'a NumericDomain> {
    domains
        .iter()
        .find(|(name, _)| {
            name.eq_ignore_ascii_case(column)
                || name
                    .rsplit('.')
                    .next()
                    .is_some_and(|short| short.eq_ignore_ascii_case(column))
        })
        .map(|(_, domain)| domain)
}

fn clamp_ranges_to_domain(ranges: Vec<Bounds>, domain: NumericDomain) -> Vec<Bounds> {
    ranges
        .into_iter()
        .filter_map(|(low, high)| clamp_bounds_to_domain(low, high, domain))
        .collect()
}

/// Column of a bare `col` conjunct (truthiness test). Derived output columns
/// (`Column#N`) carry no pseudo statistics and keep the default factor.
pub fn truthy_column(expr: &ExprNode) -> Option<String> {
    let ExprNode::Column(column) = expr else {
        return None;
    };
    if column.name.starts_with("Column#") {
        return None;
    }
    Some(column.name.clone())
}

/// Column of a `col IS NULL` conjunct. Kept out of [`conjunct_bound_sets`] so
/// access-path range building does not offer an index range for the NULL
/// point; only the cardinality estimate sees the `tableRows / 1000` row count.
fn isnull_column(expr: &ExprNode) -> Option<String> {
    let ExprNode::IsNull(is_null) = expr else {
        return None;
    };
    if is_null.not {
        return None;
    }
    let ExprNode::Column(column) = is_null.expr.as_ref() else {
        return None;
    };
    Some(column.name.clone())
}

/// Column of a `not(isnull(col))` conjunct (either `UnaryNot(IsNull)` form).
pub fn not_isnull_column(expr: &ExprNode) -> Option<String> {
    let (is_null, negated) = match expr {
        ExprNode::IsNull(is_null) => (is_null, false),
        ExprNode::Unary(unary) if unary.op == Op::Not => {
            let ExprNode::IsNull(is_null) = unary.expr.as_ref() else {
                return None;
            };
            (is_null, true)
        }
        _ => return None,
    };
    if is_null.not == negated {
        return None;
    }
    let ExprNode::Column(column) = is_null.expr.as_ref() else {
        return None;
    };
    Some(column.name.clone())
}

/// TiDB `getPseudoRowCountBySignedIntRanges`: a signed integer handle is
/// unique and bounded ranges are estimated from their numeric width
/// (`a BETWEEN 50 AND 150` on 10000 rows → 100), while a point pins one row.
fn signed_handle_range_rows(
    table_rows: f64,
    low: Option<&(Datum, bool)>,
    high: Option<&(Datum, bool)>,
) -> f64 {
    let rows = match (low, high) {
        (Some((low, _)), Some((high, _))) if low.compare(high) != Ordering::Equal => {
            match (datum_as_i128(low), datum_as_i128(high)) {
                (Some(low), Some(high)) if high > low => (high - low) as f64,
                _ => table_rows / PSEUDO_BETWEEN_RATE,
            }
        }
        _ => handle_range_rows(table_rows, low, high),
    };
    rows.min(table_rows)
}

/// TiDB `getPseudoRowCountBySignedIntRanges`: a row handle is unique, so an
/// equality is exactly one row instead of `table_rows / pseudoEqualRate`.
fn handle_range_rows(
    table_rows: f64,
    low: Option<&(Datum, bool)>,
    high: Option<&(Datum, bool)>,
) -> f64 {
    let rows = match (low, high) {
        (None, None) => table_rows,
        (None, Some(_)) | (Some(_), None) => table_rows / PSEUDO_LESS_RATE,
        (Some((low, _)), Some((high, _))) => {
            if low.compare(high) == Ordering::Equal {
                1.0
            } else {
                table_rows / PSEUDO_BETWEEN_RATE
            }
        }
    };
    rows.min(table_rows)
}

/// TiDB `cardinality.Selectivity` of the residual predicates over a one-row
/// point get on an unanalyzed table.
///
/// TiDB derives the `Selection`'s cardinality from the table's pseudo column
/// statistics, so a range predicate keeps its pseudo range rate of the single
/// row (`gt(c2, 1)` → `1/3`). Equalities are already satisfied by the point
/// get itself (the access path consumed the handle / unique key), so they keep
/// the pinned row count.
pub fn point_get_range_selectivity(conjuncts: &[ExprNode], handle: Option<&str>) -> Option<f64> {
    let table_rows = 10_000.0;
    let mut sel = 1.0;
    let mut consumed = false;
    for conjunct in conjuncts {
        let Some((column, range)) = conjunct_column_range(conjunct) else {
            continue;
        };
        let low = range.low.as_ref();
        let high = range.high.as_ref();
        if let (Some((low, _)), Some((high, _))) = (low, high)
            && low.compare(high) == Ordering::Equal
        {
            continue;
        }
        let rows = if handle.is_some_and(|name| name.eq_ignore_ascii_case(&column)) {
            handle_range_rows(table_rows, low, high)
        } else {
            column_range_rows(table_rows, low, high)
        };
        sel *= rows / table_rows;
        consumed = true;
    }
    consumed.then_some(sel)
}

/// `IS NULL` / `NOT IS NULL` conjuncts carry no `ColumnRange`; the leading
/// index column can still only consume comparisons, so they stay residual.
pub fn is_null_predicate(expr: &ExprNode) -> bool {
    matches!(expr, ExprNode::IsNull(_))
        || matches!(expr, ExprNode::Unary(u) if u.op == Op::Not && matches!(u.expr.as_ref(), ExprNode::IsNull(_)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sealdb_parser::sqlparser_bridge::parse_expr;

    fn int(v: i64) -> Datum {
        Datum::I64(v)
    }

    #[test]
    fn test_less_than_narrows_by_three_and_drops_nulls() {
        // TiDB `a < 3` on 10000 pseudo rows: 10000/3 - 10000/1000.
        let rows = column_range_rows(10_000.0, None, Some(&(int(3), false)));
        assert!((rows - 3_323.333_333_333_333).abs() < 1e-6, "{rows}");
    }

    #[test]
    fn test_point_range_uses_equal_rate() {
        let rows = column_range_rows(10_000.0, Some(&(int(1), true)), Some(&(int(1), true)));
        assert_eq!(rows, 10.0);
    }

    #[test]
    fn test_not_in_list_drops_empty_integer_gaps() {
        // TiDB `f not in (1,2,3)`: ranges `(NULL,1), (3,+inf]`, so the
        // pseudo estimate is the between rate plus the one-sided rate.
        let conds = [parse_expr("f not in (1,2,3)").expect("parsed")];
        let rows = filter_rows(&conds, 10_000.0);
        assert!((rows - 3_583.333_333_333_333).abs() < 1e-6, "{rows}");
    }

    #[test]
    fn test_two_not_in_lists_intersect_to_outer_ranges() {
        // TiDB: `f not in (1,2,3) and f not in (3,4,5)` → `(NULL,1), (5,+inf]`.
        let conds = [
            parse_expr("f not in (1,2,3)").expect("parsed"),
            parse_expr("f not in (3,4,5)").expect("parsed"),
        ];
        let rows = filter_rows(&conds, 10_000.0);
        assert!((rows - 3_583.333_333_333_333).abs() < 1e-6, "{rows}");
    }

    #[test]
    fn test_in_and_not_in_intersect_to_nothing() {
        // TiDB: `f not in (1,2,3) and f in (1,2,3)` → empty range set.
        let conds = [
            parse_expr("f not in (1,2,3)").expect("parsed"),
            parse_expr("f in (1,2,3)").expect("parsed"),
        ];
        let rows = filter_rows(&conds, 10_000.0);
        assert_eq!(rows, 0.0);
    }

    #[test]
    fn test_not_in_list_string_keeps_intermediate_gaps() {
        // Strings have values strictly between `a` and `b`, so the middle
        // range survives: `(NULL,'a'), ('a','b'), ('b',+inf]`.
        let conds = [parse_expr("f not in ('a','b')").expect("parsed")];
        let (_, ranges) = stats_bound_sets(&conds[0]).expect("ranges");
        assert_eq!(
            ranges
                .iter()
                .map(|(low, high)| range_text(low.as_ref(), high.as_ref()))
                .collect::<Vec<_>>(),
            vec![
                "(NULL,\"a\")".to_string(),
                "(\"a\",\"b\")".to_string(),
                "(\"b\",+inf]".to_string()
            ]
        );
    }

    #[test]
    fn test_between_uses_between_rate() {
        let rows = column_range_rows(10_000.0, Some(&(int(1), true)), Some(&(int(3), true)));
        assert_eq!(rows, 250.0);
    }

    #[test]
    fn test_not_isnull_keeps_all_but_pseudo_nulls() {
        // TiDB `select * from t where c is not null` on 10000 pseudo rows: 9990.
        let conds = [parse_expr("c is not null").expect("parsed")];
        let sel = selectivity(&conds, 10_000.0, Some("a")).expect("modeled");
        assert!((sel - 0.999).abs() < 1e-9, "{sel}");
    }

    #[test]
    fn test_or_eq_with_false_arm_is_point_selectivity() {
        let conds = [parse_expr("a = 1 or 0").expect("parsed")];
        let sel = selectivity(&conds, 10_000.0, None).expect("modeled");
        assert!((sel * 10_000.0 - 10.0).abs() < 1e-6, "{}", sel * 10_000.0);
    }

    #[test]
    fn test_dnf_over_handle_and_column_is_independent() {
        // TiDB: `not(isnull(c)) and (a = 1 or b = 1)` with `a` the int handle
        // over 10000 pseudo rows → 0.999 * (1 - (1 - 1/10000)(1 - 1/1000)).
        let conds = [
            parse_expr("c is not null").expect("parsed"),
            parse_expr("a = 1 or b = 1").expect("parsed"),
        ];
        let sel = selectivity(&conds, 10_000.0, Some("a")).expect("modeled");
        // TiDB reports 10.988001 rows for this filter list.
        assert!(
            (sel * 10_000.0 - 10.988_001).abs() < 1e-5,
            "{}",
            sel * 10_000.0
        );
    }

    #[test]
    fn test_index_range_text() {
        assert_eq!(range_text(None, Some(&(int(3), false))), "[-inf,3)");
        assert_eq!(range_text(Some(&(int(3), false)), None), "(3,+inf]");
        assert_eq!(
            range_text(Some(&(int(1), true)), Some(&(int(1), true))),
            "[1,1]"
        );
        assert_eq!(
            range_text(
                Some(&(Datum::Bytes(b"x".to_vec()), true)),
                Some(&(Datum::Bytes(b"x".to_vec()), true))
            ),
            "[\"x\",\"x\"]"
        );
    }

    #[test]
    fn test_index_range_rows_unique_point() {
        assert_eq!(
            index_range_rows(
                10_000.0,
                Some(&(int(7), true)),
                Some(&(int(7), true)),
                1,
                1,
                true
            ),
            1.0
        );
    }

    #[test]
    fn test_index_range_rows_single_column_equality_keeps_equal_rate() {
        // A single-column index has no left-most equal prefix to divide by, so
        // `a = 7` keeps TiDB's 1/1000 pseudo rate.
        assert_eq!(
            index_range_rows(
                10_000.0,
                Some(&(int(7), true)),
                Some(&(int(7), true)),
                1,
                1,
                false
            ),
            10.0
        );
    }

    #[test]
    fn test_index_range_rows_multi_column_prefix_point_keeps_equal_rate() {
        // `a = 7` on `idx(a, c)` builds the ranger range `[1,1]` whose LowVal
        // holds only the pinned leading column, so TiDB's shrink loop runs
        // `min(prefixEqualLen, len(LowVal)-1) = 0` times and the arm stays at
        // the 1/1000 equal rate (TiDB v8.5.8: 10.00, not 0.10).
        assert_eq!(
            index_range_rows(
                10_000.0,
                Some(&(int(7), true)),
                Some(&(int(7), true)),
                2,
                1,
                false
            ),
            10.0
        );
    }

    /// `(c2 = 1, c1 > 1)` on `index c2(c2)` of a handle table: TiDB pads the
    /// high side with `MaxValue`, so the range prints `(1 1,1 +inf]`.
    fn prefix_range() -> KeyRange {
        KeyRange {
            low: vec![(int(1), true), (int(1), false)],
            high: vec![(int(1), true)],
            low_open: false,
            high_open: true,
            high_prefix: false,
        }
    }

    #[test]
    fn test_key_range_text_pads_the_sentinels() {
        assert_eq!(key_range_text(&prefix_range()), "(1 1,1 +inf]");
        assert_eq!(
            key_range_text(&KeyRange {
                low: vec![(int(1), true)],
                high: vec![(int(1), true), (int(5), false)],
                low_open: true,
                high_open: false,
                high_prefix: false,
            }),
            "[1 -inf,1 5)"
        );
        assert_eq!(key_range_text(&KeyRange::point(vec![int(1)])), "[1,1]");
    }

    #[test]
    fn test_key_range_estimate_narrows_past_the_equal_prefix() {
        // 10000 pseudo rows: `c1 > 1` keeps 1/3 of them, then the pinned
        // `c2 = 1` shrinks one more 1/100 (TiDB
        // `getPseudoRowCountByIndexRanges`).
        let rows = index_key_ranges_rows(10_000.0, &[prefix_range()], 2, false);
        assert!((rows - 10_000.0 / 3.0 / 100.0).abs() < 1e-6, "{rows}");
    }

    #[test]
    fn test_key_range_point_on_unique_index_is_one_row() {
        let point = KeyRange::point(vec![int(1), int(2)]);
        assert_eq!(index_key_ranges_rows(10_000.0, &[point], 2, true), 1.0);
    }

    #[test]
    fn test_gt_min_ne_max_notnull_est() {
        // TiDB: `a > INT_MIN AND a != INT_MAX AND a IS NOT NULL` → 3583.33
        // (NE two-range intersected with the open gt bound).
        let conds = [
            parse_expr("a > -9223372036854775808").expect("gt"),
            parse_expr("a != 9223372036854775807").expect("ne"),
            parse_expr("a is not null").expect("nn"),
        ];
        let sel = selectivity(&conds, 10_000.0, None).expect("sel");
        assert!(
            (sel * 10_000.0 - 3_583.333_333_333).abs() < 1e-6,
            "{}",
            sel * 10_000.0
        );
    }
}
