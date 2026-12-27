//! Index access-range construction — the `util/ranger` subset SealDB needs for
//! an index key prefix.
//!
//! TiDB's detacher pulls every comparison on the index prefix out of the cop
//! Selection and hands the merged bounds to `IndexRangeScan`, which keeps only
//! rows inside `range:…`. SealDB seeks with the same bounds at execution time,
//! so the planner exposes the very same key ranges to EXPLAIN, to the
//! cardinality estimate, and to the executor.
use super::physical_plans::IndexScanRange;
use sealdb_meta::{IndexInfo, TableInfo};
use sealdb_parser::ast::expressions::ExprNode;
use sealdb_parser::opcode::Op;
use sealdb_statistics::pseudo;
use sealdb_types::{Datum, EnumValue};

/// A predicate comparing against `CAST(… AS BINARY)`.
///
/// The comparison runs under the binary collation while the index key stores
/// the column collation's sort key, so the seek range can be broader than the
/// predicate (`'ABC'` and `'abc'` share one `utf8mb4_general_ci` key). TiDB's
/// ranger still builds the range but keeps the predicate as a cop Selection;
/// the same predicate also stays in the statement so the executor re-derives
/// the identical seek bounds.
fn binary_collation_conjunct(conjunct: &ExprNode) -> bool {
    fn is_binary_cast(expr: &ExprNode) -> bool {
        matches!(expr, ExprNode::Cast(cast) if sealdb_parser::ast::expressions::is_binary_cast_target(&cast.target))
    }
    match conjunct {
        ExprNode::Binary(bin)
            if matches!(
                bin.op,
                Op::Eq | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge | Op::NullSafeEq
            ) =>
        {
            is_binary_cast(&bin.left) || is_binary_cast(&bin.right)
        }
        ExprNode::InList(list) => {
            is_binary_cast(&list.expr) || list.list.iter().any(is_binary_cast)
        }
        _ => false,
    }
}

pub struct IndexAccessRange {
    /// `range:…` text + estRows for EXPLAIN.
    pub range: IndexScanRange,
    /// Conjuncts fully encoded by the range (they leave the cop Selection).
    pub consumed: Vec<ExprNode>,
    /// Conjuncts that bounded a key part (consumed or residual).
    pub bound: Vec<ExprNode>,
    /// Coerced seek bounds of every range in the set.
    pub ranges: Vec<pseudo::Bounds>,
    /// Composite seek ranges (TiDB `ranger.Range`), one per access path.
    pub key_ranges: Vec<pseudo::KeyRange>,
}

/// One key part of an index key: the column the seek encodes plus its type.
pub struct KeyPart {
    pub column: String,
    pub field_type: sealdb_types::FieldType,
}

/// Key parts of `index`, in seek order.
///
/// A secondary index key carries the row handle after the index columns — the
/// `_tidb_rowid` of a rowid table or the remaining PRIMARY KEY columns of a
/// common handle — so a range on a handle column (`index c2(c2)` with
/// `c1 > 1 and c2 = 1`) still seeks `(c2, c1)`. A unique index stores the
/// handle in the row value instead, so its key stops at the index columns.
pub fn index_key_parts(info: &TableInfo, index: &IndexInfo) -> Option<Vec<KeyPart>> {
    let mut parts: Vec<KeyPart> = Vec::new();
    for part in &index.columns {
        let column = super::expr_index::part_key(info, part);
        let column_info = match super::expr_index::hidden_column(info, part) {
            Some(hidden) => hidden,
            None => info
                .columns
                .iter()
                .find(|c| c.name.o().eq_ignore_ascii_case(&column))?,
        };
        parts.push(KeyPart {
            column,
            field_type: column_info.field_type.clone(),
        });
    }
    if index.unique {
        return Some(parts);
    }
    let covered = |parts: &[KeyPart], column: &str| {
        parts
            .iter()
            .any(|part| part.column.eq_ignore_ascii_case(column))
    };
    if info.common_handle {
        let pk = info.indices.iter().find(|idx| idx.primary)?;
        for part in &pk.columns {
            let name = super::expr_index::part_key(info, part);
            if covered(&parts, &name) {
                continue;
            }
            let column_info = info
                .columns
                .iter()
                .find(|c| c.name.o().eq_ignore_ascii_case(&name))?;
            parts.push(KeyPart {
                column: name,
                field_type: column_info.field_type.clone(),
            });
        }
    } else if info.pk_is_handle {
        // Only an integer PRIMARY KEY has a row handle named after a column.
        // `handle_column()` falls back to the first INT column for legacy
        // tables, which a heap table must not use: its key carries the hidden
        // `_tidb_rowid` (so `KEY(name)` + `id > 1` stays a row filter).
        if let Some(handle) = info.handle_column()
            && !covered(&parts, handle.name.o())
        {
            parts.push(KeyPart {
                column: handle.name.o().to_string(),
                field_type: handle.field_type.clone(),
            });
        }
    } else if !covered(&parts, "_tidb_rowid") {
        parts.push(KeyPart {
            column: "_tidb_rowid".to_string(),
            field_type: sealdb_types::FieldType::new_longlong(),
        });
    }
    Some(parts)
}

/// Number of key parts of `index`, including the appended row handle of a
/// non-unique index (`index_key_parts` order).
pub fn index_key_part_count(info: &TableInfo, index: &IndexInfo) -> Option<usize> {
    index_key_parts(info, index).map(|parts| parts.len())
}

/// Datum an index key stores for a seek bound.
///
/// ENUM/SET keys persist the member index / bitmask, while a WHERE bound keeps
/// the literal it was written with (`a = 'B'`, `a = 2`), so the seek value has
/// to take the stored shape or the encoded key never matches the written one.
/// Everything else passes through untouched.
pub fn index_key_datum(
    field_type: &sealdb_types::FieldType,
    datum: &sealdb_types::Datum,
) -> sealdb_types::Datum {
    if !matches!(
        field_type.tp,
        sealdb_types::field_type::TYPE_ENUM | sealdb_types::field_type::TYPE_SET
    ) || matches!(
        datum,
        sealdb_types::Datum::Null | sealdb_types::Datum::Enum(_)
    ) {
        return datum.clone();
    }
    let number = match datum {
        // A label (or hex/bit literal) is a member name: map it to its index /
        // bitmask. A value that names no member is the invalid index 0.
        sealdb_types::Datum::Bytes(bytes) | sealdb_types::Datum::Bit(bytes) => {
            field_type.enum_set_number(bytes)
        }
        // A number is the member index itself (TiDB compares `enum = 2` by
        // ordinal), so it needs no label round trip.
        other => match other.as_i64() {
            Ok(n) if n > 0 && (n as usize) <= field_type.elems.as_ref().map_or(0, Vec::len) => {
                n as u64
            }
            _ => 0,
        },
    };
    sealdb_types::Datum::Enum(sealdb_types::EnumValue {
        label: field_type.enum_set_label(number),
        number,
    })
}

/// Coerce a seek key datum to the storage type of key part `pos`.
///
/// Ranger converts every literal bound to the index column's type before
/// building the seek key, so `c = 1` on a FLOAT part must encode the same
/// `3.0` the writer stored (`c` in `key mvi(c, (cast(j as unsigned array)))`).
pub fn coerce_key_datum(
    info: &TableInfo,
    index: &IndexInfo,
    pos: usize,
    datum: &sealdb_types::Datum,
) -> Option<sealdb_types::Datum> {
    let parts = index_key_parts(info, index)?;
    let part = parts.get(pos)?;
    coerce_bound(&part.field_type, Some((datum.clone(), true)), true).map(|(value, _)| value)
}

/// A collated index key is stored as the collation sort key, and `ranger`
/// builds the seek bounds on those keys, so EXPLAIN prints the encoded weights
/// (`range:["\x00B")` for `'b'` under `utf8mb4_general_ci`,
/// `range:["\x1c@\x1c>…"]` under `utf8mb4_0900_ai_ci`) rather than the
/// literal string.
///
/// Only the `range:…` text is encoded: the plan's `ranges`/`seek` bounds keep
/// the literal datum the executor compares against the stored key.
/// Cut a `LIKE` prefix literal to an index key part's prefix length.
fn truncate_like_prefix(pos: usize, bytes: &[u8], index: &IndexInfo) -> Vec<u8> {
    let Some(part) = index.columns.get(pos) else {
        return bytes.to_vec();
    };
    if part.length < 0 {
        return bytes.to_vec();
    }
    let text = String::from_utf8_lossy(bytes);
    let prefix: String = text.chars().take(part.length as usize).collect();
    prefix.into_bytes()
}

/// TiDB's end-key bump: increment the last non-0xFF byte and drop the tail.
pub(crate) fn bump_sort_key(key: &[u8]) -> Vec<u8> {
    let mut end = key.to_vec();
    for i in (0..end.len()).rev() {
        if end[i] != 0xFF {
            end[i] += 1;
            end.truncate(i + 1);
            return end;
        }
    }
    end.push(0);
    end
}

fn explain_key_ranges_text(
    info: &TableInfo,
    index: &IndexInfo,
    ranges: &[pseudo::KeyRange],
) -> String {
    let parts = index_key_parts(info, index);
    // TiDB's ranger truncates a literal to the key part's prefix length
    // (`c2 = 'cd'` on `KEY idx1 (c2(1))` prints `range:["c","c"]`), while the
    // stored keys keep the whole value here, so only the printed text is
    // shortened.
    let truncate = |pos: usize, datum: &Datum| -> Option<Datum> {
        let part = index.columns.get(pos)?;
        if part.length < 0 {
            return None;
        }
        let Datum::Bytes(bytes) = datum else {
            return None;
        };
        let text = String::from_utf8_lossy(bytes);
        let prefix: String = text.chars().take(part.length as usize).collect();
        Some(Datum::Bytes(prefix.into_bytes()))
    };
    let encode = |pos: usize, datum: &Datum| -> Option<Datum> {
        let part = parts.as_ref()?.get(pos)?;
        let Datum::Bytes(bytes) = datum else {
            return None;
        };
        let mode = sealdb_util::collate::CollateMode::from_name(&part.field_type.collate);
        let key = sealdb_util::collate::key_bytes(mode, bytes)?;
        Some(Datum::Bytes(key))
    };
    let display = |bound: &[(Datum, bool)]| -> Vec<(Datum, bool)> {
        bound
            .iter()
            .enumerate()
            .map(|(pos, (datum, inclusive))| {
                let datum = truncate(pos, datum).unwrap_or_else(|| datum.clone());
                (encode(pos, &datum).unwrap_or(datum), *inclusive)
            })
            .collect()
    };
    // A `LIKE 'prefix%'` upper bound is built in sort-key space: encode the
    // prefix without trimming trailing spaces, then bump the last byte
    // (TiDB `newBuildFromPatternLike`). A prefix key part cuts the literal
    // first (`CutDatumByPrefixLen`).
    let display_prefix_high = |bound: &[(Datum, bool)]| -> Vec<(Datum, bool)> {
        let mut shown = display(bound);
        if let Some(pos) = bound.len().checked_sub(1) {
            let (raw, _) = &bound[pos];
            if let (Some(part), Datum::Bytes(bytes)) =
                (parts.as_ref().and_then(|parts| parts.get(pos)), raw)
            {
                let text = truncate_like_prefix(pos, bytes, index);
                let mode = sealdb_util::collate::CollateMode::from_name(&part.field_type.collate);
                let key = sealdb_util::collate::key_bytes_no_trim(mode, &text).unwrap_or(text);
                shown[pos].0 = Datum::Bytes(bump_sort_key(&key));
            }
        }
        shown
    };
    let encoded: Vec<pseudo::KeyRange> = ranges
        .iter()
        .map(|range| pseudo::KeyRange {
            low: display(&range.low),
            high: if range.high_prefix {
                display_prefix_high(&range.high)
            } else {
                display(&range.high)
            },
            ..range.clone()
        })
        .collect();
    pseudo::key_ranges_text(&encoded)
}

thread_local! {
    /// TiDB `tidb_regard_null_as_point` (default ON), published per statement.
    static REGARD_NULL_AS_POINT: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

pub fn set_regard_null_as_point(on: bool) {
    REGARD_NULL_AS_POINT.with(|c| c.set(on));
}

fn regard_null_as_point() -> bool {
    REGARD_NULL_AS_POINT.with(|c| c.get())
}

/// Composite seek ranges of `index` decided by `conjuncts` alone (no
/// statistics), or `None` when no range can be built.
pub struct KeyRangeAccess {
    pub ranges: Vec<pseudo::KeyRange>,
    /// Conjuncts the ranges fully encode.
    pub consumed: Vec<ExprNode>,
    /// Conjuncts that bounded a key part (including `LIKE` kept as a cop
    /// re-check under PAD SPACE / prefix indexes). Their selectivity is
    /// already accounted for by the range.
    pub bound: Vec<ExprNode>,
}

pub fn index_key_ranges(
    info: &TableInfo,
    index: &IndexInfo,
    conjuncts: &[ExprNode],
) -> Option<KeyRangeAccess> {
    let base = conjunction_key_ranges(info, index, conjuncts, !regard_null_as_point());
    let base_prefix = base
        .as_ref()
        .map(|access| {
            access
                .ranges
                .iter()
                .map(point_prefix_len)
                .min()
                .unwrap_or(0)
        })
        .unwrap_or(0);
    let prefix_columns: Vec<String> = index_key_parts(info, index)
        .map(|parts| {
            parts
                .into_iter()
                .take(base_prefix)
                .map(|p| p.column)
                .collect()
        })
        .unwrap_or_default();
    // TiDB `extractIndexPointRangesForCNF`: a DNF conjunct whose arms pin key
    // points (`(c1=1 and c2=2) or (c1=3 and c2=4)`) seeks one point range per
    // arm; the DNF covering the most key columns wins over the plain prefix.
    let mut best: Option<(usize, KeyRangeAccess)> = None;
    for (pos, conjunct) in conjuncts.iter().enumerate() {
        if base.as_ref().is_some_and(|access| {
            access
                .consumed
                .iter()
                .any(|used| used.restore_string() == conjunct.restore_string())
        }) {
            continue;
        }
        let Some((width, access)) = dnf_key_ranges(info, index, conjuncts, pos, &prefix_columns)
        else {
            continue;
        };
        if best
            .as_ref()
            .is_none_or(|(best_width, _)| width > *best_width)
        {
            best = Some((width, access));
        }
    }
    match best {
        Some((width, access)) if base.is_none() || width > base_prefix => Some(access),
        _ => base,
    }
}

/// Leading key parts a range pins to one inclusive value.
fn point_prefix_len(range: &pseudo::KeyRange) -> usize {
    range
        .low
        .iter()
        .zip(range.high.iter())
        .take_while(|(low, high)| {
            low.1 && high.1 && low.0.compare(&high.0) == std::cmp::Ordering::Equal
        })
        .count()
}

/// Column a point conjunct (`col = c`, `col IN (…)`, `col IS NULL`) pins.
fn point_conjunct_column(conjunct: &ExprNode) -> Option<String> {
    if let Some(name) = pseudo::is_null_column(conjunct) {
        return Some(name);
    }
    let (name, bounds) = pseudo::conjunct_bound_sets(conjunct)?;
    (!bounds.is_empty()
        && bounds.iter().all(|(low, high)| {
            matches!(
                (low, high),
                (Some((low, true)), Some((high, true)))
                    if low.compare(high) == std::cmp::Ordering::Equal
            )
        }))
    .then_some(name)
}

/// Ranges for `conjuncts[pos]` as a DNF: every arm, together with the point
/// conjuncts outside it, must pin key points. When all arms pin the same
/// width, TiDB `AppendRanges2PointRanges` continues with the remaining
/// conjuncts on the following key parts (`(a,b) in (…) and c > 2` →
/// `(1 1 2,1 1 +inf]`); otherwise the arm points are the ranges. The DNF is
/// consumed only when every arm is fully encoded.
fn dnf_key_ranges(
    info: &TableInfo,
    index: &IndexInfo,
    conjuncts: &[ExprNode],
    pos: usize,
    prefix_columns: &[String],
) -> Option<(usize, KeyRangeAccess)> {
    let dnf = &conjuncts[pos];
    // TiDB expands a row IN (`(b, c) in ((1, 1), (2, 3))`) into its DNF of
    // row equalities before the ranger sees it.
    let arms = dnf.rewrite_row_in_dnf().split_dnf();
    if arms.len() < 2 {
        return None;
    }
    let others: Vec<ExprNode> = conjuncts
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != pos)
        .map(|(_, c)| c.clone())
        .collect();
    // Only simple point conjuncts (`a = 1`, `a IN (…)`, `a IS NULL`) pin a
    // prefix for every arm. A sibling DNF (`(a = 1 or a = 2)`) must not sneak
    // in here: TiDB keeps it as a residual once the winning DNF already pinned
    // those key parts (`… and (a = 1 or a = 2)` above Batch_Point_Get).
    let point_others: Vec<ExprNode> = others
        .iter()
        .filter(|c| {
            c.split_dnf().len() < 2
                && point_conjunct_column(c).is_some_and(|name| {
                    prefix_columns.iter().any(|p| p.eq_ignore_ascii_case(&name))
                })
        })
        .cloned()
        .collect();
    let is_consumed = |access: &KeyRangeAccess, conjunct: &ExprNode| {
        access
            .consumed
            .iter()
            .any(|used| used.restore_string() == conjunct.restore_string())
    };
    let mut widths: Vec<usize> = Vec::new();
    let mut arm_points: Vec<KeyRangeAccess> = Vec::with_capacity(arms.len());
    let mut exact = true;
    for arm in &arms {
        let arm_conjuncts = arm.split_cnf();
        let mut input = point_others.clone();
        input.extend(arm_conjuncts.iter().cloned());
        let access = conjunction_key_ranges(info, index, &input, false)?;
        for range in &access.ranges {
            // A DNF arm pins at least one leading key part to a value; later
            // key parts may carry ordinary interval bounds (`(a = 1 and b < 2)
            // or (a = 3 and b < 4)`).
            let width = point_prefix_len(range);
            if width == 0 {
                return None;
            }
            widths.push(width);
        }
        exact &= arm_conjuncts.iter().all(|c| is_consumed(&access, c));
        arm_points.push(access);
    }
    let width = *widths.iter().max()?;
    let same_width = widths.iter().all(|w| *w == width);
    let arm_accesses: Vec<KeyRangeAccess> = if same_width && exact {
        // Only the key parts after the DNF's width extend the points; a point
        // conjunct on a pinned part (`… and (a = 1 or a = 2)`) stays a filter.
        let pinned: Vec<String> = index_key_parts(info, index)
            .map(|parts| parts.into_iter().take(width).map(|p| p.column).collect())
            .unwrap_or_default();
        let extend_others: Vec<ExprNode> = others
            .iter()
            .filter(|c| {
                if point_others
                    .iter()
                    .any(|p| p.restore_string() == c.restore_string())
                {
                    return true;
                }
                // A filter that only names already-pinned key parts
                // (`(a = 1 or a = 2)` after the DNF pinned `(a, b)`) cannot
                // extend the ranges and must stay a residual.
                let cols = c.referenced_columns();
                if cols.is_empty() {
                    return true;
                }
                !cols
                    .iter()
                    .all(|(_, name)| pinned.iter().any(|p| p.eq_ignore_ascii_case(name)))
            })
            .cloned()
            .collect();
        let mut extended = Vec::with_capacity(arms.len());
        for arm in &arms {
            let mut input = extend_others.clone();
            input.extend(arm.split_cnf());
            extended.push(conjunction_key_ranges(info, index, &input, false)?);
        }
        extended
    } else {
        arm_points
    };
    let mut ranges: Vec<pseudo::KeyRange> = Vec::new();
    for access in &arm_accesses {
        for range in &access.ranges {
            if !ranges.contains(range) {
                ranges.push(range.clone());
            }
        }
    }
    // TiDB `detachDNFCondAndBuildRangeForIndex` unions the arm ranges with
    // `UnionRanges(…, mergeConsecutive=true)`: overlap/adjacency collapses into
    // one interval, and the EXPLAIN text lists them in key order.
    let ranges = merge_overlapping_ranges(ranges);
    let mut consumed: Vec<ExprNode> = others
        .iter()
        .filter(|c| arm_accesses.iter().all(|access| is_consumed(access, c)))
        .cloned()
        .collect();
    if exact {
        consumed.push(dnf.clone());
    }
    Some((
        width,
        KeyRangeAccess {
            ranges,
            consumed,
            bound: Vec::new(),
        },
    ))
}

/// Truncate a string datum to the first `length` characters (bytes for ASCII /
/// binary charsets), mirroring TiDB `CutDatumByPrefixLen`. Returns the
/// truncated value, whether it was cut, and whether it already reached the
/// prefix length exactly.
fn cut_datum_prefix(
    value: &Datum,
    field_type: &sealdb_types::FieldType,
    length: usize,
) -> (Datum, bool, bool) {
    let Datum::Bytes(bytes) = value else {
        return (value.clone(), false, false);
    };
    let byte_counted = field_type.charset.eq_ignore_ascii_case("binary")
        || field_type.charset.eq_ignore_ascii_case("ascii");
    if byte_counted {
        if bytes.len() > length {
            return (Datum::Bytes(bytes[..length].to_vec()), true, false);
        }
        return (value.clone(), false, bytes.len() == length);
    }
    let text = String::from_utf8_lossy(bytes);
    let count = text.chars().count();
    if count > length {
        let truncated: String = text.chars().take(length).collect();
        return (Datum::Bytes(truncated.into_bytes()), true, false);
    }
    (value.clone(), false, count == length)
}

/// Whether a `LIKE` predicate must stay in the cop Selection even when its
/// leading prefix is encoded into the seek range (TiDB `checker.go`'s
/// `likeFuncReserve`). Exact literals and full-length trailing `%` under NO PAD
/// collations are fully covered by the range; prefix indexes, PAD SPACE
/// collations, `_` and interior/last `%` need the residual filter.
pub(crate) fn like_condition_reserved(
    pattern: &pseudo::LikePattern,
    full_key_part: bool,
    field_type: &sealdb_types::FieldType,
) -> bool {
    if !full_key_part {
        return true;
    }
    if sealdb_util_collate_mode(&field_type.collate).is_pad_space() {
        return true;
    }
    if !pattern.has_wildcard {
        return false;
    }
    pattern.first_underscore || !pattern.wildcard_is_last
}

fn sealdb_util_collate_mode(collate: &str) -> sealdb_util::collate::CollateMode {
    sealdb_util::collate::CollateMode::from_name(collate)
}

/// `col != const` / `NOT (col = const)` on a prefix key part.
fn is_ne_conjunct(expr: &ExprNode) -> bool {
    if expr.ne_column_const().is_some() {
        return true;
    }
    match expr {
        ExprNode::Binary(binary) if binary.op == Op::Ne => {
            binary.left.eq_key_const().is_some() || binary.right.eq_key_const().is_some()
        }
        ExprNode::Unary(unary) if unary.op == Op::Not => unary.expr.eq_key_const().is_some(),
        _ => false,
    }
}

/// `col [NOT] IN (…)` spelled as `NOT IN` or `NOT (col IN (…))`.
fn not_in_conjunct(expr: &ExprNode) -> Option<&sealdb_parser::ast::expressions::InListExpr> {
    match expr {
        ExprNode::InList(list) if list.not => Some(list),
        ExprNode::Unary(unary) if unary.op == Op::Not => match unary.expr.as_ref() {
            ExprNode::InList(list) if !list.not => Some(list),
            _ => None,
        },
        _ => None,
    }
}

fn conjunction_key_ranges(
    info: &TableInfo,
    index: &IndexInfo,
    conjuncts: &[ExprNode],
    null_stops: bool,
) -> Option<KeyRangeAccess> {
    let parts = index_key_parts(info, index)?;
    let leading = parts.first()?;
    // TIMESTAMP index keys are stored in UTC, so session-local bounds cannot be
    // pushed as a seek; the executor keeps the full scan + Selection instead.
    if leading.field_type.tp == sealdb_types::TYPE_TIMESTAMP {
        return None;
    }
    // Pinned key prefixes, one per distinct combination of the equality parts
    // seen so far: `a IN (1, 2)` on `(a, b, c)` keeps two prefixes until a
    // later part turns them into ranges.
    let mut prefixes: Vec<Vec<sealdb_types::Datum>> = vec![Vec::new()];
    let mut consumed: Vec<ExprNode> = Vec::new();
    let mut bound: Vec<ExprNode> = Vec::new();
    let mut ranges: Vec<pseudo::KeyRange> = Vec::new();
    for (pos, part) in parts.iter().enumerate() {
        // A prefix key part (`c2(1)`) stores only its leading characters, so a
        // seek on it cannot prove the whole equality: TiDB keeps the conjunct
        // as a cop `Selection` (`IndexRangeScan range:["c","c"]` under a
        // `Selection eq(c2, "cd")`).
        let prefix_part = index
            .columns
            .get(pos)
            .is_some_and(|index_column| !info.index_part_is_full(index_column));
        let prefix_len: Option<usize> = if prefix_part {
            index
                .columns
                .get(pos)
                .and_then(|index_column| usize::try_from(index_column.length).ok())
        } else {
            None
        };
        // The trailing handle of a non-unique index is stored as the raw
        // signed byte encoding even when the INTEGER PRIMARY KEY column is
        // unsigned; seeking it with an unsigned bound (or ordering by it) does
        // not match its encoded order. Stop the key prefix before the handle and
        // keep its predicate as a residual filter.
        if pos == index.columns.len()
            && info.pk_is_handle
            && !info.common_handle
            && part.field_type.is_unsigned()
        {
            break;
        }
        let mut part_high_prefix = false;
        // A prefix part reached through an inequality whose bounds collapse to
        // one truncated prefix value cannot seek later key parts: the original
        // comparison was a range, so TiDB stops at the prefix part and keeps
        // later key parts as residual cop filters. An equality (including a
        // wildcard-free LIKE) still extends the composite key.
        let mut part_had_range = false;
        // Bounds every conjunct imposes on this key part, intersected.
        let mut bounds_set: Vec<pseudo::Bounds> = Vec::new();
        let mut part_conjuncts: Vec<ExprNode> = Vec::new();
        for conjunct in conjuncts {
            if consumed
                .iter()
                .any(|used| used.restore_string() == conjunct.restore_string())
            {
                continue;
            }
            // A `LIKE 'prefix%'` only bounds the key; the pattern still has to
            // filter the rows the range returns, so it is never consumed.
            // Check LIKE before `conjunct_bound_sets` — that helper also
            // models prefix LIKE for selectivity, which would mark it encoded.
            let (name, bounds, encoded) = if let Some(name) = pseudo::is_null_column(conjunct) {
                // Ranger builds no point for `IS NULL` on a NOT NULL column
                // (`isnull(a)` is always false), so the conjunct cannot bound
                // the key and stays a cop filter.
                if part.field_type.flag & sealdb_types::field_type::NOT_NULL_FLAG != 0 {
                    continue;
                }
                // `col IS NULL` pins the key part to the NULL point, which
                // TiDB prints as `NULL` inside the range tuple.
                (
                    name,
                    vec![(
                        Some((sealdb_types::Datum::Null, true)),
                        Some((sealdb_types::Datum::Null, true)),
                    )],
                    true,
                )
            } else if prefix_part && is_ne_conjunct(conjunct) {
                // A prefix key part stores only its leading characters, so
                // `a != 'v'` cannot carve out the truncated key `v` alone:
                // values sharing that prefix may still satisfy the predicate.
                // TiDB keeps the full scan and filters the rows.
                continue;
            } else if prefix_part && let Some(in_list) = not_in_conjunct(conjunct) {
                let column = match in_list.expr.as_ref() {
                    ExprNode::Column(column) => column.name.clone(),
                    other => other.expr_key(),
                };
                if !column.eq_ignore_ascii_case(&part.column) {
                    continue;
                }
                let length = prefix_len.unwrap_or(usize::MAX);
                let mut values: Vec<Datum> = Vec::new();
                let mut unsupported = false;
                for item in &in_list.list {
                    let Some(value) = item.const_datum() else {
                        unsupported = true;
                        break;
                    };
                    if value.is_null() {
                        unsupported = true;
                        break;
                    }
                    // A literal longer than the prefix cannot be excluded: its
                    // truncated key also holds longer values that survive.
                    let (_, cut, _) = cut_datum_prefix(&value, &part.field_type, length);
                    if cut {
                        continue;
                    }
                    if !values.iter().any(|known| known.compare(&value).is_eq()) {
                        values.push(value);
                    }
                }
                if unsupported || values.is_empty() {
                    continue;
                }
                values.sort_by(|left, right| left.compare(right));
                let mut complement: Vec<pseudo::Bounds> = Vec::with_capacity(values.len() + 1);
                complement.push((Some((Datum::Null, false)), Some((values[0].clone(), false))));
                for pair in values.windows(2) {
                    complement.push((
                        Some((pair[0].clone(), false)),
                        Some((pair[1].clone(), false)),
                    ));
                }
                complement.push((Some((values[values.len() - 1].clone(), false)), None));
                if bounds_set.is_empty() {
                    bounds_set = complement;
                } else {
                    pseudo::intersect_sets(&mut bounds_set, &complement);
                    if bounds_set.is_empty() {
                        return None;
                    }
                }
                if !bound
                    .iter()
                    .any(|used| used.restore_string() == conjunct.restore_string())
                {
                    bound.push(conjunct.clone());
                }
                continue;
            } else if let Some(pattern) = pseudo::like_pattern(conjunct) {
                // An empty prefix with a wildcard (`LIKE '%'` / `'%%'`) covers
                // the whole index, so the range carries no key bound.
                if pattern.has_wildcard && pattern.prefix.is_empty() {
                    continue;
                }
                let wildcard = pattern.has_wildcard;
                // Under NO PAD collations an underscore start is exclusive;
                // PAD SPACE trims trailing spaces so the start stays inclusive.
                let low_inclusive = !(pattern.first_underscore
                    && !sealdb_util_collate_mode(&part.field_type.collate).is_pad_space());
                let reserved = like_condition_reserved(&pattern, !prefix_part, &part.field_type);
                let encoded = !reserved;
                if wildcard && pattern.column.eq_ignore_ascii_case(&part.column) {
                    part_high_prefix = true;
                }
                let low = Datum::Bytes(pattern.prefix.clone());
                let high = Datum::Bytes(pattern.prefix);
                (
                    pattern.column,
                    vec![(Some((low, low_inclusive)), Some((high, !wildcard)))],
                    encoded,
                )
            } else if let Some((name, bounds)) = pseudo::conjunct_bound_sets(conjunct) {
                (name, bounds, true)
            } else {
                continue;
            };
            if !name.eq_ignore_ascii_case(&part.column) {
                continue;
            }
            // Ranger converts each bound to the key column's type before
            // building the key (`a < 5429` on a DECIMAL column), and drops
            // the points an unsigned part cannot hold.
            let bounds = ranger_bounds(&part.field_type, bounds);
            if !bounds.iter().all(|(low, high)| {
                matches!(
                    (low, high),
                    (Some((low, true)), Some((high, true)))
                        if low.compare(high) == std::cmp::Ordering::Equal
                )
            }) {
                part_had_range = true;
            }
            // A prefix key part only stores its leading characters, so TiDB
            // truncates every seek bound to the prefix length (`CutDatumByPrefixLen`).
            // Cutting a bound (or a start bound already at the prefix length)
            // makes it inclusive so values sharing that prefix are not missed.
            let bounds: Vec<pseudo::Bounds> = if let Some(length) = prefix_len {
                bounds
                    .into_iter()
                    .map(|(low, high)| {
                        let low = low.map(|(value, inclusive)| {
                            let (value, cut, reaches) =
                                cut_datum_prefix(&value, &part.field_type, length);
                            (value, if cut || reaches { true } else { inclusive })
                        });
                        let high = high.map(|(value, inclusive)| {
                            let (value, cut, _) =
                                cut_datum_prefix(&value, &part.field_type, length);
                            (value, if cut { true } else { inclusive })
                        });
                        (low, high)
                    })
                    .collect()
            } else {
                bounds
            };
            // Ranger converts each bound to the column charset; a binary
            // literal that is not valid UTF-8 must surface the conversion
            // error from the cop Selection instead of being seeked as bytes.
            if !bounds
                .iter()
                .all(|(low, high)| bounds_fit_column(&part.field_type, low, high))
            {
                continue;
            }
            if bounds_set.is_empty() {
                bounds_set = bounds;
            } else {
                pseudo::intersect_sets(&mut bounds_set, &bounds);
                if bounds_set.is_empty() {
                    return None;
                }
            }
            if !bound
                .iter()
                .any(|used| used.restore_string() == conjunct.restore_string())
            {
                bound.push(conjunct.clone());
            }
            if encoded && !binary_collation_conjunct(conjunct) {
                part_conjuncts.push(conjunct.clone());
            }
        }
        if bounds_set.is_empty() {
            break;
        }
        // `PrefixEqualLen`: a part pinned by `col = const` or an `IN` list
        // (`a IN (1, 2) AND b = 3` → `[1 3,1 3], [2 3,2 3]`) extends the key
        // prefix with every point value.
        let all_points = !part_high_prefix
            && bounds_set.iter().all(|(low, high)| {
                matches!(
                    (low, high),
                    (Some((low, true)), Some((high, true)))
                        if low.compare(high) == std::cmp::Ordering::Equal
                )
            });
        // A comparison on an `ENUM` column selects whole members
        // (`a > 'a'` → members `'b'`, `'c'`; `a = ''` → both the invalid member
        // `0` and the trailing `''` member), so the ranger seeks one point range
        // per surviving member instead of an open interval over the stored
        // labels. Numeric bounds (`a > 1`) keep TiDB's interval shape and are
        // coerced to an ordinal datum by `coerce_bound`.
        if let Some(members) = enum_member_points(&part.field_type, &bounds_set) {
            if members.is_empty() {
                // An invalid ENUM label in an equality / IN list still yields
                // the label's point range (TiDB's ranger keeps the point so an
                // IndexMerge arm remains usable); an open comparison with no
                // matching member (`e > 'd'`) has no range at all.
                if !all_points {
                    return None;
                }
            } else if all_points {
                // A point equality on an ENUM key part still extends a
                // composite prefix so later parts (`idx(b, a)`, `b = 'a' AND
                // a = 'a'`) keep seeking on their own bounds.
                let mut expanded: Vec<Vec<sealdb_types::Datum>> =
                    Vec::with_capacity(prefixes.len() * members.len());
                for prefix in &prefixes {
                    for member in &members {
                        let mut next = prefix.clone();
                        next.push(member.clone());
                        expanded.push(next);
                    }
                }
                prefixes = expanded;
                if !prefix_part {
                    consumed.extend(part_conjuncts);
                }
                continue;
            } else {
                for prefix in &prefixes {
                    for member in &members {
                        let mut values: Vec<(sealdb_types::Datum, bool)> =
                            prefix.iter().cloned().map(|value| (value, true)).collect();
                        values.push((member.clone(), true));
                        ranges.push(pseudo::KeyRange {
                            low: values.clone(),
                            high: values,
                            low_open: false,
                            high_open: false,
                            high_prefix: false,
                        });
                    }
                }
                consumed.extend(part_conjuncts);
                break;
            }
        }
        if all_points {
            let values: Vec<sealdb_types::Datum> = bounds_set
                .iter()
                .filter_map(|(low, _)| low.clone().map(|(value, _)| value))
                .collect();
            if prefix_part && part_had_range {
                // The inequality bounds collapsed to one truncated prefix
                // value; later key parts stay Filters (`Selection(Build)`).
                for prefix in &prefixes {
                    for value in &values {
                        let mut values: Vec<(sealdb_types::Datum, bool)> =
                            prefix.iter().cloned().map(|value| (value, true)).collect();
                        values.push((value.clone(), true));
                        ranges.push(pseudo::KeyRange {
                            low: values.clone(),
                            high: values,
                            low_open: false,
                            high_open: false,
                            high_prefix: false,
                        });
                    }
                }
                break;
            }
            let mut expanded: Vec<Vec<sealdb_types::Datum>> =
                Vec::with_capacity(prefixes.len() * values.len());
            for prefix in &prefixes {
                for value in &values {
                    let mut next = prefix.clone();
                    next.push(value.clone());
                    expanded.push(next);
                }
            }
            prefixes = expanded;
            if !prefix_part {
                consumed.extend(part_conjuncts);
            }
            // `tidb_regard_null_as_point = OFF`: an `IS NULL` point ends the
            // key prefix (`[1 NULL,1 NULL]` + residual `c > 1`).
            if null_stops
                && values
                    .iter()
                    .any(|v| matches!(v, sealdb_types::Datum::Null))
            {
                break;
            }
            continue;
        }
        // The range stops at this part: every remaining bound becomes a range
        // on the pinned prefix (`(1 1,1 +inf]` for `c2 = 1 and c1 > 1`).
        for prefix in &prefixes {
            for (low, high) in &bounds_set {
                let mut low_vals: Vec<(sealdb_types::Datum, bool)> =
                    prefix.iter().cloned().map(|value| (value, true)).collect();
                let mut high_vals = low_vals.clone();
                let low_open = match low {
                    Some((value, inclusive)) => {
                        low_vals.push((value.clone(), *inclusive));
                        false
                    }
                    None => true,
                };
                let high_open = match high {
                    Some((value, inclusive)) => {
                        high_vals.push((value.clone(), *inclusive));
                        false
                    }
                    None => true,
                };
                ranges.push(pseudo::KeyRange {
                    low: low_vals,
                    high: high_vals,
                    low_open,
                    high_open,
                    high_prefix: part_high_prefix,
                });
            }
        }
        if !prefix_part {
            consumed.extend(part_conjuncts);
        }
        break;
    }
    if ranges.is_empty() {
        // Every predicate pinned an equality prefix and no part past it is
        // constrained: the range covers the whole pinned prefix (`[1,1]`).
        for prefix in &prefixes {
            if prefix.is_empty() {
                continue;
            }
            let values: Vec<(sealdb_types::Datum, bool)> =
                prefix.iter().cloned().map(|value| (value, true)).collect();
            ranges.push(pseudo::KeyRange {
                low: values.clone(),
                high: values,
                low_open: false,
                high_open: false,
                high_prefix: false,
            });
        }
        if ranges.is_empty() {
            return None;
        }
    }
    // `col IN (2, 2)` repeats a range; a seek over it must not emit the same
    // row twice (TiDB merges equal point ranges). Ranger also returns the
    // ranges in key order.
    ranges.sort_by(compare_key_ranges);
    let mut unique: Vec<pseudo::KeyRange> = Vec::with_capacity(ranges.len());
    for range in ranges {
        if !unique.contains(&range) {
            unique.push(range);
        }
    }
    Some(KeyRangeAccess {
        ranges: unique,
        consumed,
        bound,
    })
}

#[derive(Clone)]
enum RangeToken {
    NegInf,
    Value(Datum),
    PosInf,
}

fn cmp_range_token(a: &RangeToken, b: &RangeToken) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (RangeToken::NegInf, RangeToken::NegInf) | (RangeToken::PosInf, RangeToken::PosInf) => {
            Ordering::Equal
        }
        (RangeToken::NegInf, _) | (_, RangeToken::PosInf) => Ordering::Less,
        (RangeToken::PosInf, _) | (_, RangeToken::NegInf) => Ordering::Greater,
        (RangeToken::Value(a), RangeToken::Value(b)) => a.compare(b),
    }
}

fn cmp_range_tokens(a: &[RangeToken], b: &[RangeToken]) -> std::cmp::Ordering {
    for (x, y) in a.iter().zip(b.iter()) {
        let ord = cmp_range_token(x, y);
        if ord != std::cmp::Ordering::Equal {
            return ord;
        }
    }
    a.len().cmp(&b.len())
}

fn range_low_tokens(range: &pseudo::KeyRange) -> Vec<RangeToken> {
    let mut out: Vec<RangeToken> = range
        .low
        .iter()
        .map(|(value, _)| RangeToken::Value(value.clone()))
        .collect();
    if range.low.is_empty() || range.low_open {
        out.push(RangeToken::NegInf);
    } else if range.low.last().is_some_and(|(_, inc)| !*inc) {
        out.push(RangeToken::PosInf);
    }
    out
}

fn range_high_tokens(range: &pseudo::KeyRange) -> Vec<RangeToken> {
    let mut out: Vec<RangeToken> = range
        .high
        .iter()
        .map(|(value, _)| RangeToken::Value(value.clone()))
        .collect();
    if range.high.is_empty() || range.high_open {
        out.push(RangeToken::PosInf);
    } else if range.high.last().is_some_and(|(_, inc)| *inc) {
        out.push(RangeToken::PosInf);
    }
    out
}

/// Whether any two DNF ranges overlap. A same-index DNF scan seeks every arm
/// independently, so overlapping intervals would emit the same row twice.
pub fn key_ranges_overlap(ranges: &[pseudo::KeyRange]) -> bool {
    for (i, a) in ranges.iter().enumerate() {
        let a_high = range_high_tokens(a);
        let a_low = range_low_tokens(a);
        for b in ranges.iter().skip(i + 1) {
            let b_low = range_low_tokens(b);
            let b_high = range_high_tokens(b);
            let a_before_b = cmp_range_tokens(&a_high, &b_low) == std::cmp::Ordering::Less;
            let b_before_a = cmp_range_tokens(&b_high, &a_low) == std::cmp::Ordering::Less;
            if !a_before_b && !b_before_a {
                return true;
            }
        }
    }
    false
}

/// TiDB ranger `UnionRanges` for DNF arms: sort the interval union and merge
/// overlapping ranges so a range scan does not revisit the same key.
fn merge_overlapping_ranges(mut ranges: Vec<pseudo::KeyRange>) -> Vec<pseudo::KeyRange> {
    ranges.sort_by(|a, b| cmp_range_tokens(&range_low_tokens(a), &range_low_tokens(b)));
    let mut merged: Vec<pseudo::KeyRange> = Vec::with_capacity(ranges.len());
    for range in ranges {
        if let Some(last) = merged.last_mut() {
            let last_high = range_high_tokens(last);
            let next_low = range_low_tokens(&range);
            if cmp_range_tokens(&last_high, &next_low) != std::cmp::Ordering::Less {
                let next_high = range_high_tokens(&range);
                if cmp_range_tokens(&next_high, &last_high) == std::cmp::Ordering::Greater {
                    last.high = range.high;
                    last.high_open = range.high_open;
                }
                continue;
            }
        }
        merged.push(range);
    }
    merged.sort_by(compare_key_ranges);
    merged
}

/// Key order TiDB sorts ranger ranges in (`Range.StartValue`).
fn compare_key_ranges(a: &pseudo::KeyRange, b: &pseudo::KeyRange) -> std::cmp::Ordering {
    for ((left, _), (right, _)) in a.low.iter().zip(b.low.iter()) {
        let ord = match (left, right) {
            // ENUM keys sort by the stored member ordinal, not by label text.
            (Datum::Enum(left), Datum::Enum(right)) => left.number.cmp(&right.number),
            _ => left.compare(right),
        };
        match ord {
            std::cmp::Ordering::Equal => continue,
            other => return other,
        }
    }
    a.low.len().cmp(&b.low.len())
}

/// Statistics snapshot of a table, as TIckDB's DataSource carries it.
pub type TableStats = sealdb_statistics::table::Table;

/// Build the index prefix access range of `index` from `conjuncts`.
pub fn index_access_range(
    info: &TableInfo,
    index: &IndexInfo,
    conjuncts: &[ExprNode],
    table_rows: f64,
    table_stats: Option<&TableStats>,
) -> Option<IndexAccessRange> {
    let leading = index.columns.first()?;
    // A prefix leading part (`c2(1)`) only seeks on the leading characters, so
    // its equality conjunct stays a cop `Selection` to re-check the value.
    let leading_prefix = !info.index_part_is_full(leading);
    // An expression key part is seeked through its generating expression
    // (`tidb_shard(a) = 8` → `range:[8,8]`), not through the hidden column.
    let column = super::expr_index::part_key(info, leading);
    let hidden = super::expr_index::hidden_column(info, leading);
    let column_info = match hidden {
        Some(hidden) => hidden,
        None => info
            .columns
            .iter()
            .find(|c| c.name.o().eq_ignore_ascii_case(&column))?,
    };
    // Statistics are keyed by the column behind the key part: the hidden
    // generated column for an expression part.
    let stats_column = column_info.name.o().to_ascii_lowercase();
    let key_access = index_key_ranges(info, index, conjuncts)?;
    let parts = index_key_parts(info, index)?;
    let key_len = parts.len();
    let key_ranges = key_access.ranges;
    if std::env::var_os("SEALDB_RANGE_DEBUG").is_some() {
        eprintln!(
            "RANGE_DEBUG idx={} cols={} key_len={} unique={} ranges={}",
            index.name.o(),
            index.columns.len(),
            key_len,
            index.unique,
            pseudo::key_ranges_text(&key_ranges)
        );
    }
    // A multi-column point seek (`(a, b) IN ((1, 2), …)`) is an exact lookup of
    // the whole index key, so TiDB sizes it from the composite-key statistics
    // (`GetRowCountByIndexRanges` over the ranger's ranges). The leading-column
    // `ranges` below only carry `a`, which would read an empty CM-sketch cell for
    // a composite index (`sp(uid, pi)` estimates 664 rows, not 0).
    let index_column_count = index.columns.len();
    let composite_points: Option<Vec<Vec<Datum>>> = (index_column_count > 1
        && !key_ranges.is_empty()
        && key_ranges.iter().all(|range| {
            !range.low_open
                && !range.high_open
                && !range.high_prefix
                && range.low.len() == index_column_count
                && range.high.len() == index_column_count
                && range.low.iter().zip(range.high.iter()).all(|(low, high)| {
                    low.1 && high.1 && low.0.compare(&high.0) == std::cmp::Ordering::Equal
                })
        }))
    .then(|| {
        key_ranges
            .iter()
            .map(|range| range.low.iter().map(|(value, _)| value.clone()).collect())
            .collect()
    });
    // The leading-column bounds drive the histogram lookup and the index-merge
    // arms; the composite ranges drive the seek itself.
    let mut ranges: Vec<pseudo::Bounds> = Vec::new();
    let mut consumed = key_access.consumed;
    // Conjuncts that bounded the leading key. A `LIKE 'prefix%'` stays in the
    // cop filter (the range is not exact) but its selectivity is already part
    // of the range estimate, so it must not shrink the filter's row count.
    let mut bound_conjuncts: Vec<ExprNode> = Vec::new();
    for conjunct in conjuncts {
        // Prefer LIKE so prefix patterns stay residual (see index_key_ranges).
        let (name, bounds, encoded) = if let Some(name) = pseudo::is_null_column(conjunct) {
            // A NOT NULL column never holds NULL, so `IS NULL` bounds nothing
            // (see `index_key_ranges`).
            if column_info.field_type.flag & sealdb_types::field_type::NOT_NULL_FLAG != 0 {
                continue;
            }
            (
                name,
                vec![(
                    Some((sealdb_types::Datum::Null, true)),
                    Some((sealdb_types::Datum::Null, true)),
                )],
                true,
            )
        } else if let Some((name, low, high, high_inclusive)) = pseudo::like_prefix_bound(conjunct)
        {
            (
                name,
                vec![(Some((low, true)), Some((high, high_inclusive)))],
                false,
            )
        } else if let Some((name, bounds)) = pseudo::conjunct_bound_sets(conjunct) {
            (name, bounds, true)
        } else {
            continue;
        };
        if !name.eq_ignore_ascii_case(&column) {
            continue;
        }
        // Ranger converts each bound to the index column's type before building
        // the key (`a < 5429` on a DECIMAL column seeks with a decimal key),
        // then drops the points an unsigned part cannot hold.
        let bounds = ranger_bounds(&column_info.field_type, bounds);
        // Ranger converts each bound to the column charset; a binary literal
        // that is not valid UTF-8 must surface the conversion error from the
        // cop Selection instead of being seeked as raw bytes.
        if !bounds
            .iter()
            .all(|(low, high)| bounds_fit_column(&column_info.field_type, low, high))
        {
            return None;
        }
        // A `<>` conjunct splits into two disjoint ranges; an intersection with
        // an existing range set keeps the empty result (TiDB drops the scan).
        if ranges.is_empty() {
            ranges = bounds;
        } else {
            pseudo::intersect_sets(&mut ranges, &bounds);
            if ranges.is_empty() {
                return None;
            }
        }
        bound_conjuncts.push(conjunct.clone());
        if encoded
            && !leading_prefix
            && !binary_collation_conjunct(conjunct)
            && !consumed
                .iter()
                .any(|used| used.restore_string() == conjunct.restore_string())
        {
            consumed.push(conjunct.clone());
        }
    }
    // TiDB's ranger turns `not(isnull(key))` into the `(NULL, +inf]` access
    // range on the key. Intersected with the other bounds it changes nothing
    // (a seek on a non-null key already excludes NULL), but the conjunct is
    // *consumed*: it never stays a cop `Selection` above the index scan.
    if !key_ranges.is_empty() {
        for conjunct in conjuncts {
            if pseudo::not_isnull_column(conjunct)
                .is_some_and(|name| name.eq_ignore_ascii_case(&column))
                && !consumed
                    .iter()
                    .any(|used| used.restore_string() == conjunct.restore_string())
            {
                consumed.push(conjunct.clone());
            }
        }
    }
    // A DNF of point arms pins the leading column once per arm; the histogram
    // lookup sums those points.
    if ranges.is_empty() && key_ranges.len() > 1 {
        ranges = key_ranges
            .iter()
            .filter_map(|range| {
                let low = range.low.first()?.clone();
                let high = range.high.first()?.clone();
                Some((Some(low), Some(high)))
            })
            .collect();
    }
    let rows = pseudo::index_key_ranges_rows(table_rows, &key_ranges, key_len, index.unique);
    // TiDB sizes an exact composite point from the index statistics' full key
    // (`(uid, pi) IN (…)` reads the composite CM-sketch cells); the leading
    // column alone would land in an empty cell and estimate zero rows.
    let composite_rows = match (table_stats, &composite_points) {
        (Some(stats), Some(keys)) if key_len >= index_column_count => {
            let field_types: Vec<_> = parts
                .iter()
                .take(index_column_count)
                .map(|part| part.field_type.clone())
                .collect();
            // Clustered PRIMARY often has no separate index histogram after
            // ANALYZE; unique full-key points are still one row each.
            stats
                .index_prefix_point_rows(index.name.o(), &field_types, keys, index.unique)
                .or_else(|| {
                    index
                        .unique
                        .then_some((keys.len() as f64).min(stats.count as f64).max(0.0))
                })
        }
        (_, Some(keys)) if index.unique && key_len >= index_column_count => Some(keys.len() as f64),
        // Mixed-width unique points (`[1 1,1 1], [1 2 3,1 2 3]`): TiDB still
        // charges one row per point range on a UNIQUE index when the table is
        // small / analyzed, rather than collapsing both onto the leading
        // column histogram (which would read a single `a = 1` cell → 1.00).
        _ if index.unique
            && table_stats.is_some_and(|s| s.version > 0)
            && key_ranges.len() > 1
            && key_ranges.iter().all(|range| range.is_point()) =>
        {
            let n = key_ranges.len() as f64;
            let cap = table_stats
                .map(|s| s.count as f64)
                .filter(|c| *c > 0.0)
                .unwrap_or(table_rows);
            Some(n.min(cap).max(0.0))
        }
        _ => None,
    };
    // TiDB sizes a composite-index range over the full encoded key tuples:
    // version-2 statistics apply per-column exponential backoff and cap the
    // result with the multi-column histogram delta (`getIndexRowCountForStatsV2`).
    let composite_range_rows = if index_column_count > 1
        && !key_ranges.is_empty()
        && key_ranges.iter().all(|range| {
            range.low.len() <= index_column_count && range.high.len() <= index_column_count
        }) {
        table_stats.and_then(|stats| {
            let idx_stats = stats.index(index.name.o())?;
            if idx_stats.stats_ver < 2 {
                return None;
            }
            let key_parts: Vec<sealdb_statistics::range_est::IndexKeyColumn> = parts
                .iter()
                .take(index_column_count)
                .zip(index.columns.iter())
                .map(|(part, col)| sealdb_statistics::range_est::IndexKeyColumn {
                    column: part.column.clone(),
                    field_type: part.field_type.clone(),
                    prefix_len: (col.length >= 0).then_some(col.length as usize),
                })
                .collect();
            if key_parts.len() != index_column_count {
                return None;
            }
            let stat_key_ranges: Vec<sealdb_statistics::range_est::IndexKeyRange> = key_ranges
                .iter()
                .map(|range| sealdb_statistics::range_est::IndexKeyRange {
                    low: range.low.clone(),
                    high: range.high.clone(),
                    low_open: range.low_open,
                    high_open: range.high_open,
                    high_prefix: range.high_prefix,
                })
                .collect();
            stats.index_key_ranges_estimate(
                index.name.o(),
                &key_parts,
                &stat_key_ranges,
                index.unique,
            )
        })
    } else {
        None
    };
    // TiDB sizes the scan from the index statistics (`IndexStats.lessRowCount`
    // on the encoded keys); `stats:pseudo` disappears once the histogram exists.
    let stat_ranges: Vec<sealdb_statistics::range_est::StatsRange> = ranges
        .iter()
        .map(|(low, high)| sealdb_statistics::range_est::StatsRange {
            low: low.clone(),
            high: high.clone(),
        })
        .collect();
    let (rows, pseudo_scan) = match table_stats {
        // An index created after the last ANALYZE has no statistics of its own,
        // so TiDB cannot narrow the range: the arm keeps the table row count and
        // the scan is marked `stats:partial[idx:missing]`.
        Some(stats) if stats.index(index.name.o()).is_none() && stats.count > 0 => {
            (table_rows, false)
        }
        _ => match composite_rows {
            // Unique multi-point / full-key fallbacks can size the scan without
            // a histogram (`col1 IN (…)` on an unanalyzed UNIQUE key → 3.00).
            // Keep `stats:pseudo` until ANALYZE actually produced stats.
            Some(rows) => {
                let has_real = table_stats.is_some_and(|s| s.version > 0 && s.count > 0);
                (rows.max(0.0), !has_real)
            }
            None => match composite_range_rows.or_else(|| {
                table_stats.and_then(|stats| {
                    stats
                        .index_range_estimate(index.name.o(), &column_info.field_type, &stat_ranges)
                        .map(|rows| rows.max(0.0))
                })
            }) {
                Some(rows) => (rows.max(0.0), false),
                // ANALYZE fills column histograms only, so a plain index range falls
                // back to its key column's histogram (TiDB's index stats mirror it).
                None => match table_stats.and_then(|stats| {
                    stats.column_range_estimate_typed(
                        &stats_column,
                        sealdb_statistics::kind_of(&column_info.field_type),
                        &stat_ranges,
                        Some(&column_info.field_type),
                    )
                }) {
                    Some(rows) => (rows, false),
                    None => (rows, true),
                },
            },
        },
    };
    // TiDB `stats:partial[…]`: the index histogram is present but the column
    // statistics of the key column is not, so EXPLAIN marks the scan. A hidden
    // generated column behind an expression key part is reported through the
    // index statistics instead, never as a missing column.
    let partial_columns = table_stats.and_then(|stats| {
        // A missing index entry names the index (`stats:partial[ibb:missing]`).
        if stats.index(index.name.o()).is_none() && stats.count > 0 {
            return Some(index.name.o().to_ascii_lowercase());
        }
        if hidden.is_some() || stats.column(&stats_column).is_some() {
            return None;
        }
        Some(column.to_ascii_lowercase())
    });
    // Residual conjuncts (columns beyond the leading one) keep TiDB's
    // per-column selectivity on top of the range cardinality.
    // Both the encoded conjuncts the ranger consumed (a DNF of point arms is
    // consumed by `index_key_ranges`, not by the leading-column loop) and the
    // `LIKE 'prefix%'` bounds already feed the range estimate.
    let covered_index_column = |column: &str| {
        parts
            .iter()
            .any(|part| part.column.eq_ignore_ascii_case(column))
    };
    let residual: Vec<ExprNode> = conjuncts
        .iter()
        .filter(|conjunct| {
            let refs = conjunct.referenced_columns();
            refs.is_empty() || refs.iter().all(|(_, column)| covered_index_column(column))
        })
        .filter(|conjunct| {
            !consumed
                .iter()
                .chain(bound_conjuncts.iter())
                .chain(key_access.bound.iter())
                .any(|used| used.restore_string() == conjunct.restore_string())
        })
        .cloned()
        .collect();
    let filter_rows = if residual.is_empty() {
        rows
    } else if !pseudo_scan
        && residual.iter().all(|conjunct| {
            pseudo::truthy_column(conjunct).is_some()
                || matches!(
                    conjunct,
                    ExprNode::Func(f) if matches!(
                        f.name.as_str(),
                        "istrue" | "isfalse" | "isnottrue" | "isnotfalse"
                    )
                )
        })
    {
        // Under real stats a bare / IS TRUE residual on a covering index keeps
        // the scan row count (`where c0 and c0 > '123'` → Selection 1.00 above
        // IndexRangeScan 1.00); pseudo tables still scale by the truthy 2/3.
        rows
    } else if !pseudo_scan && let Some(stats) = table_stats.filter(|s| s.count > 0) {
        // Residual above a real-stats range uses column histograms
        // (`c = 3` over a 2-row PRIMARY range → Selection 1.00), not the
        // pseudo 1/1000 equal rate that would print 0.00.
        let residual_expr =
            ExprNode::compose_cnf(residual.clone()).unwrap_or_else(|| residual[0].clone());
        super::planbuilder::stats_filter_selectivity(Some(info), Some(stats), &residual_expr)
            .map(|sel| (rows * sel).clamp(0.0, rows))
            .unwrap_or_else(|| pseudo::filter_rows(&residual, rows))
    } else {
        pseudo::filter_rows(&residual, rows)
    };
    let mut bound = key_access.bound;
    for conjunct in bound_conjuncts {
        if !bound
            .iter()
            .any(|used| used.restore_string() == conjunct.restore_string())
        {
            bound.push(conjunct);
        }
    }
    Some(IndexAccessRange {
        range: IndexScanRange {
            text: explain_key_ranges_text(info, index, &key_ranges),
            rows,
            filter_rows,
            pseudo: pseudo_scan,
            partial: partial_columns,
            keep_order: false,
            keep_order_desc: false,
        },
        consumed,
        bound,
        ranges,
        key_ranges,
    })
}

/// Convert one range bound to the index column's type (TiDB `ranger` keeps a
/// typed key so the encoded bound can be compared with the histogram's keys).
/// `ENUM` member datum for a 1-based ordinal (`a = 2` on `enum('a','b')`).
/// Ordinal `0` is the invalid member (empty label) a numeric conversion of a
/// non-positive value yields; a value above the member count clamps to the
/// last member, matching TiDB's `convertToMysqlEnum` upper-bound path.
fn enum_datum_for_ordinal(field_type: &sealdb_types::FieldType, ordinal: usize) -> Option<Datum> {
    let elems = field_type.elems.as_ref()?;
    if ordinal == 0 {
        return Some(Datum::Enum(EnumValue::new(Vec::new(), 0)));
    }
    let ordinal = ordinal.min(elems.len());
    let label = elems.get(ordinal - 1)?;
    Some(Datum::Enum(EnumValue::new(
        label.as_bytes().to_vec(),
        ordinal as u64,
    )))
}

/// Numeric comparison of an `ENUM` bound with the converted member ordinal.
/// TiDB's `convertPointInPlace` flips inclusivity when converting a bound
/// rounded or clamped it: an out-of-range constant must keep excluding the
/// side it lies beyond (`e > 5` seeks `("",+inf]`, `e > -1` seeks `["",+inf]`).
fn coerce_enum_bound(
    field_type: &sealdb_types::FieldType,
    value: Datum,
    inclusive: bool,
    is_low: bool,
) -> Option<(Datum, bool)> {
    let elems = field_type.elems.as_ref()?;
    let ordinal = match &value {
        Datum::Enum(_) | Datum::Bytes(_) | Datum::Bit(_) => return Some((value, inclusive)),
        Datum::Null => return Some((value, inclusive)),
        Datum::I64(v) => {
            if *v <= 0 {
                0
            } else {
                (*v as usize).min(elems.len())
            }
        }
        Datum::U64(v) => (*v as usize).min(elems.len()),
        Datum::Year(v) => {
            if *v <= 0 {
                0
            } else {
                (*v as usize).min(elems.len())
            }
        }
        Datum::F64(v) => {
            if !v.is_finite() || *v <= 0.0 {
                0
            } else if *v >= elems.len() as f64 {
                elems.len()
            } else {
                v.round() as usize
            }
        }
        Datum::Decimal(d) => {
            let v = d.to_f64().ok()?;
            if !v.is_finite() || v <= 0.0 {
                0
            } else if v >= elems.len() as f64 {
                elems.len()
            } else {
                v.round() as usize
            }
        }
        _ => return Some((value, inclusive)),
    };
    let datum = enum_datum_for_ordinal(field_type, ordinal)?;
    let ordering = match &value {
        Datum::I64(v) => v.cmp(&(ordinal as i64)),
        Datum::U64(v) => v.cmp(&(ordinal as u64)),
        Datum::Year(v) => v.cmp(&(ordinal as i64)),
        Datum::F64(v) => v
            .partial_cmp(&(ordinal as f64))
            .unwrap_or(std::cmp::Ordering::Equal),
        Datum::Decimal(d) => d
            .to_f64()
            .ok()?
            .partial_cmp(&(ordinal as f64))
            .unwrap_or(std::cmp::Ordering::Equal),
        _ => std::cmp::Ordering::Equal,
    };
    let inclusive = if is_low {
        match ordering {
            std::cmp::Ordering::Less => true,
            std::cmp::Ordering::Greater => false,
            std::cmp::Ordering::Equal => inclusive,
        }
    } else {
        match ordering {
            std::cmp::Ordering::Less => false,
            std::cmp::Ordering::Greater => true,
            std::cmp::Ordering::Equal => inclusive,
        }
    };
    Some((datum, inclusive))
}

/// Point values of the `ENUM` members a label bound set selects.
///
/// TiDB's `handleEnumFromBinOp` iterates every member (including the invalid
/// index `0` with the empty label) and keeps a point range for each member
/// whose label satisfies the comparison. Member ordinals decide the range
/// order, so non-monotonic ENUM labels (`enum('c','b','a')`) still yield one
/// point seek per member instead of an interval over labels. Numeric bounds
/// (`e > 2`) keep TiDB's interval shape and are coerced to an ordinal datum
/// by `coerce_bound`.
fn enum_member_points(
    field_type: &sealdb_types::FieldType,
    bounds_set: &[pseudo::Bounds],
) -> Option<Vec<Datum>> {
    if field_type.tp != sealdb_types::field_type::TYPE_ENUM {
        return None;
    }
    let elems = field_type.elems.as_ref()?;
    if !bounds_set
        .iter()
        .any(|(low, high)| bounds_have_label(low, high))
    {
        return None;
    }
    let selected = |member: &Datum| {
        bounds_set.iter().any(|(low, high)| {
            let above = match low {
                Some((value, inclusive)) => match compare_member(member, value) {
                    std::cmp::Ordering::Greater => true,
                    std::cmp::Ordering::Equal => *inclusive,
                    std::cmp::Ordering::Less => false,
                },
                None => true,
            };
            let below = match high {
                Some((value, inclusive)) => match compare_member(member, value) {
                    std::cmp::Ordering::Less => true,
                    std::cmp::Ordering::Equal => *inclusive,
                    std::cmp::Ordering::Greater => false,
                },
                None => true,
            };
            above && below
        })
    };
    let mut points: Vec<Datum> = Vec::new();
    let zero = Datum::Enum(EnumValue::new(Vec::new(), 0));
    if selected(&zero) {
        points.push(zero);
    }
    for (pos, label) in elems.iter().enumerate() {
        let member = Datum::Enum(EnumValue::new(label.as_bytes().to_vec(), pos as u64 + 1));
        if selected(&member) {
            points.push(member);
        }
    }
    Some(points)
}

/// Does either side of a bound come from a string label (`e > 'b'`) rather
/// than an ENUM ordinal (`e > 2`)?
fn bounds_have_label(low: &Option<(Datum, bool)>, high: &Option<(Datum, bool)>) -> bool {
    let is_label = |bound: &Option<(Datum, bool)>| matches!(bound, Some((Datum::Bytes(_), _)));
    is_label(low) || is_label(high)
}

/// Compare an ENUM member with an index bound. An ENUM bound is an ordinal
/// bound (`e > 2`); anything else compares as a string label (`e > 'b'`).
fn compare_member(member: &Datum, bound: &Datum) -> std::cmp::Ordering {
    match (member, bound) {
        (Datum::Enum(a), Datum::Enum(b)) => a.number.cmp(&b.number),
        _ => member.compare(bound),
    }
}

/// Narrow a numeric bound to the integer key that can be stored in an integer
/// column. A fractional lower bound rounds up and a fractional upper bound
/// rounds down; either becomes inclusive because no stored key lies in the
/// fractional gap.
fn coerce_integer_bound(
    numeric: f64,
    inclusive: bool,
    is_low: bool,
) -> Option<(sealdb_types::Datum, bool)> {
    if numeric.is_nan() {
        return None;
    }
    if numeric.is_infinite() {
        return None;
    }
    let rounded = if is_low {
        numeric.ceil()
    } else {
        numeric.floor()
    };
    let inclusive = inclusive || rounded != numeric;
    if rounded >= i64::MIN as f64 && rounded <= i64::MAX as f64 {
        Some((sealdb_types::Datum::I64(rounded as i64), inclusive))
    } else if rounded >= 0.0 && rounded <= u64::MAX as f64 {
        Some((sealdb_types::Datum::U64(rounded as u64), inclusive))
    } else {
        None
    }
}

fn coerce_bound(
    field_type: &sealdb_types::FieldType,
    bound: Option<(sealdb_types::Datum, bool)>,
    is_low: bool,
) -> Option<(sealdb_types::Datum, bool)> {
    let (value, inclusive) = bound?;
    if field_type.tp == sealdb_types::field_type::TYPE_ENUM {
        return coerce_enum_bound(field_type, value, inclusive, is_low);
    }
    let value = match field_type.tp {
        // A `DATE` key part is written as its date text (`2001-06-17`), while
        // a string constant compared with a DATE column is folded to a
        // `DATETIME` (`2001-06-17 00:00:00.000000`) so the comparison keeps
        // the time part. The seek has to use the stored shape: a midnight
        // datetime is the same instant as that date, so drop the zero clock
        // (`range:[2001-06-17,2001-06-17]`). A non-zero time part keeps the
        // datetime bound, which matches no DATE key (TiDB returns no row).
        sealdb_types::field_type::TYPE_DATE => match &value {
            sealdb_types::Datum::Time(t)
                if t.hour == 0 && t.minute == 0 && t.second == 0 && t.micro == 0 =>
            {
                let mut t = *t;
                t.tp = sealdb_types::TimeType::Date;
                t.fsp = 0;
                sealdb_types::Datum::Time(t)
            }
            _ => value,
        },
        // A REAL key part is a float: `e = 3` seeks the encoded `3.0`, so an
        // integer (or decimal) literal has to take the column's type first or
        // the encoded bounds never match the stored keys.
        sealdb_types::TYPE_FLOAT => match &value {
            sealdb_types::Datum::F64(_) => value,
            other => sealdb_types::Datum::F64(f64::from(other.as_f64().ok()? as f32)),
        },
        sealdb_types::TYPE_DOUBLE => match &value {
            sealdb_types::Datum::F64(_) => value,
            other => sealdb_types::Datum::F64(other.as_f64().ok()?),
        },
        sealdb_types::TYPE_DECIMAL | sealdb_types::TYPE_NEW_DECIMAL => match &value {
            // The stored key encodes the column's fixed scale
            // (`DECIMAL(40,10)` stores `3.3000000000`), so a literal with a
            // smaller scale (`3.3`) has to be padded/rounded to that scale or
            // the encoded seek key never matches.
            sealdb_types::Datum::Decimal(d) => {
                let scale = if field_type.decimal < 0 {
                    0
                } else {
                    field_type.decimal
                };
                sealdb_types::Datum::Decimal(d.with_frac(scale))
            }
            sealdb_types::Datum::I64(v) => {
                sealdb_types::Datum::Decimal(sealdb_types::MyDecimal::from_i64(*v))
            }
            sealdb_types::Datum::U64(v) => {
                sealdb_types::Datum::Decimal(sealdb_types::MyDecimal::parse(&v.to_string()).ok()?)
            }
            sealdb_types::Datum::F64(v) => {
                sealdb_types::Datum::Decimal(sealdb_types::MyDecimal::parse(&format!("{v}")).ok()?)
            }
            sealdb_types::Datum::Bytes(b) | sealdb_types::Datum::Bit(b) => {
                sealdb_types::Datum::Decimal(
                    sealdb_types::MyDecimal::parse(std::str::from_utf8(b).ok()?.trim()).ok()?,
                )
            }
            // NULL bound on a NOT NULL column: keep the datum as-is.
            _ => value,
        },
        // Integer key parts: `x'd6'` is the number 214 in a numeric context.
        // A non-integer bound (`a >= 2.1`, `a < '5.5'`) must be narrowed to
        // the integer key that can actually be stored: the lower side rounds
        // up (`>= 2.1` seeks `>= 3`), the upper side rounds down (`< 5.1`
        // seeks `<= 5`), and a fractional bound becomes inclusive.
        sealdb_types::TYPE_TINY
        | sealdb_types::TYPE_SHORT
        | sealdb_types::TYPE_INT24
        | sealdb_types::TYPE_LONG
        | sealdb_types::TYPE_LONG_LONG
        | sealdb_types::TYPE_YEAR => match &value {
            sealdb_types::Datum::Bit(bytes) => sealdb_types::Datum::U64(
                bytes.iter().fold(0u64, |acc, b| (acc << 8) | u64::from(*b)),
            ),
            sealdb_types::Datum::F64(_) | sealdb_types::Datum::Decimal(_) => {
                let numeric = value.as_f64().ok()?;
                return coerce_integer_bound(numeric, inclusive, is_low);
            }
            sealdb_types::Datum::Bytes(bytes)
                if matches!(
                    field_type.eval_type(),
                    sealdb_types::field_type::EvalType::Int
                ) =>
            {
                let text = std::str::from_utf8(bytes).ok()?;
                let numeric = sealdb_types::datum::mysql_numeric_prefix(text);
                return coerce_integer_bound(numeric, inclusive, is_low);
            }
            _ => value,
        },
        _ => value,
    };
    Some((value, inclusive))
}

/// Is this datum a negative number?
fn negative_datum(value: &sealdb_types::Datum) -> bool {
    match value {
        sealdb_types::Datum::I64(v) => *v < 0,
        sealdb_types::Datum::F64(v) => *v < 0.0,
        sealdb_types::Datum::Year(v) => *v < 0,
        sealdb_types::Datum::Decimal(d) => d.to_f64().is_ok_and(|v| v < 0.0),
        _ => false,
    }
}

/// Coerce one conjunct's bounds to the key part and apply TiDB's
/// `handleUnsignedCol` clamp: an unsigned numeric column stores no negative
/// value, so a bound whose upper side is negative matches nothing (the point
/// disappears from `a IN (-1, 0)`) while a negative lower bound clamps to `0`
/// (`a > -1` seeks `[0,+inf]`).
fn ranger_bounds(
    field_type: &sealdb_types::FieldType,
    bounds: Vec<pseudo::Bounds>,
) -> Vec<pseudo::Bounds> {
    let unsigned_numeric = field_type.is_unsigned()
        && matches!(
            field_type.eval_type(),
            sealdb_types::field_type::EvalType::Int
                | sealdb_types::field_type::EvalType::Real
                | sealdb_types::field_type::EvalType::Decimal
        );
    bounds
        .into_iter()
        .filter_map(|(low, high)| {
            // Ranger converts each bound to the key column's type before
            // building the key (`a < 5429` on a DECIMAL column).
            let low = coerce_bound(field_type, low, true);
            let high = coerce_bound(field_type, high, false);
            if !unsigned_numeric {
                return Some((low, high));
            }
            if high
                .as_ref()
                .is_some_and(|(value, _)| negative_datum(value))
            {
                return None;
            }
            let low = match low {
                Some((value, _)) if negative_datum(&value) => {
                    coerce_bound(field_type, Some((sealdb_types::Datum::I64(0), true)), true)
                }
                other => other,
            };
            Some((low, high))
        })
        .collect()
}

/// Can both bounds be converted to `field_type` like TiDB `ranger` does?
fn bounds_fit_column(
    field_type: &sealdb_types::FieldType,
    low: &Option<(sealdb_types::Datum, bool)>,
    high: &Option<(sealdb_types::Datum, bool)>,
) -> bool {
    let fits = |bound: &Option<(sealdb_types::Datum, bool)>| match bound {
        // MySQL never turns `varchar_col = 1` into a key range: the comparison
        // is numeric, so `'01'` also matches, and a string range on `'1'`
        // cannot express that. Keep the predicate in the cop Selection.
        Some((
            sealdb_types::Datum::I64(_)
            | sealdb_types::Datum::U64(_)
            | sealdb_types::Datum::F64(_)
            | sealdb_types::Datum::Decimal(_)
            | sealdb_types::Datum::Year(_),
            _,
        )) if field_type.is_character_type() => false,
        // A hex/bit literal is a binary string: ranger converts it to the key
        // type, and a value wider than a BIT column fails that conversion
        // (`col1 = 0x30` on `bit(1)`), so the predicate stays in the cop
        // Selection instead of becoming a seek key.
        Some((sealdb_types::Datum::Bit(bytes), _))
            if field_type.tp == sealdb_types::field_type::TYPE_BIT =>
        {
            let width = field_type.flen.max(1) as u32;
            let value = bytes
                .iter()
                .fold(0u64, |acc, byte| (acc << 8) | u64::from(*byte));
            width >= 64 || value >> width == 0
        }
        // In a numeric context a hex/bit literal is the number it spells
        // (`x'd6'` on `bigint` seeks 214), so it always converts.
        Some((sealdb_types::Datum::Bit(_), _))
            if matches!(
                field_type.eval_type(),
                sealdb_types::field_type::EvalType::Int
            ) =>
        {
            true
        }
        // Binary values: string literals, and hex/bit literals (which arrive as
        // `Datum::Bit`) — both need a charset conversion to the column.
        Some((sealdb_types::Datum::Bytes(bytes) | sealdb_types::Datum::Bit(bytes), _)) => {
            field_type.charset == "binary" || std::str::from_utf8(bytes).is_ok()
        }
        _ => true,
    };
    fits(low) && fits(high)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sealdb_meta::{ColumnInfo, IndexColumn};
    use sealdb_parser::Parser;
    use sealdb_types::FieldType;

    fn int_column(name: &str, offset: i32) -> ColumnInfo {
        ColumnInfo::new(offset as i64 + 1, offset, name, FieldType::new_longlong())
    }

    fn table_info(
        columns: Vec<ColumnInfo>,
        index_columns: &[&str],
        unique: bool,
    ) -> (TableInfo, IndexInfo) {
        let mut info = TableInfo::new(1, "t", columns);
        let cols: Vec<IndexColumn> = index_columns
            .iter()
            .enumerate()
            .map(|(offset, name)| IndexColumn::new(*name, offset as i32))
            .collect();
        let mut index = IndexInfo::new(1, "idx", "t", cols);
        index.unique = unique;
        info.indices = vec![index.clone()];
        (info, index)
    }

    fn selection(sql: &str) -> Vec<ExprNode> {
        let stmt = Parser::new()
            .parse_one_stmt(&format!("SELECT * FROM t WHERE {sql}"))
            .expect("parse");
        let sealdb_parser::ast::Statement::Select(select) = stmt else {
            panic!("not a select");
        };
        select.selection.expect("selection").split_cnf()
    }

    #[test]
    fn test_less_than_becomes_range() {
        let (info, index) = table_info(vec![int_column("a", 0), int_column("b", 1)], &["a"], false);
        let access =
            index_access_range(&info, &index, &selection("a < 3"), 10_000.0, None).expect("range");
        assert_eq!(access.range.text, "[-inf,3)");
        assert!((access.range.rows - (10_000.0 / 3.0 - 10.0)).abs() < 1e-6);
        assert_eq!(access.consumed.len(), 1);
    }

    #[test]
    fn test_composite_prefix_only_consumes_leading_column() {
        let (info, index) = table_info(
            vec![int_column("a", 0), int_column("b", 1)],
            &["a", "b"],
            false,
        );
        let access =
            index_access_range(&info, &index, &selection("a < 3 and b < 3"), 10_000.0, None)
                .expect("range");
        assert_eq!(access.range.text, "[-inf,3)");
        assert_eq!(access.consumed.len(), 1);
        assert!((access.range.rows - (10_000.0 / 3.0 - 10.0)).abs() < 1e-6);
    }

    #[test]
    fn test_unrelated_column_has_no_range() {
        let (info, index) = table_info(vec![int_column("a", 0), int_column("b", 1)], &["a"], false);
        assert!(index_access_range(&info, &index, &selection("b < 3"), 10_000.0, None).is_none());
    }

    /// Table with an integer clustered PRIMARY KEY, like `explain_easy_stats.t1`.
    fn handle_table(columns: Vec<ColumnInfo>, index_columns: &[&str]) -> (TableInfo, IndexInfo) {
        let mut info = TableInfo::new(1, "t", columns);
        info.pk_is_handle = true;
        let pk_cols: Vec<IndexColumn> = vec![IndexColumn::new("c1", 0)];
        let mut primary = IndexInfo::new(1, "PRIMARY", "t", pk_cols);
        primary.primary = true;
        primary.unique = true;
        let cols: Vec<IndexColumn> = index_columns
            .iter()
            .enumerate()
            .map(|(offset, name)| IndexColumn::new(*name, offset as i32))
            .collect();
        let mut index = IndexInfo::new(2, "c2", "t", cols);
        index.unique = false;
        info.indices = vec![primary, index.clone()];
        (info, index)
    }

    #[test]
    fn test_equality_prefix_pins_the_row_handle() {
        // `c1 > 1 and c2 = 1` on `index c2(c2)`: the index key is `(c2, c1)`,
        // so the equality pins `c2` and the range continues on the handle.
        let (info, index) = handle_table(
            vec![
                int_column("c1", 0),
                int_column("c2", 1),
                int_column("c3", 2),
            ],
            &["c2"],
        );
        let access = index_access_range(
            &info,
            &index,
            &selection("c1 > 1 and c2 = 1"),
            10_000.0,
            None,
        )
        .expect("range");
        assert_eq!(access.range.text, "(1 1,1 +inf]");
        assert_eq!(access.key_ranges.len(), 1);
        // Both predicates are encoded by the seek, so neither stays a filter.
        assert_eq!(access.consumed.len(), 2);
        assert_eq!(
            access
                .ranges
                .iter()
                .map(|(low, high)| pseudo::range_text(low.as_ref(), high.as_ref()))
                .collect::<Vec<_>>(),
            vec!["[1,1]".to_string()],
            "the leading-column bounds still drive the histogram lookup"
        );
    }

    #[test]
    fn test_columns_beyond_the_range_stay_filters() {
        let (info, index) = handle_table(
            vec![
                int_column("c1", 0),
                int_column("c2", 1),
                int_column("c3", 2),
            ],
            &["c2"],
        );
        let access = index_access_range(
            &info,
            &index,
            &selection("c1 > 1 and c2 = 1 and c3 < 1"),
            10_000.0,
            None,
        )
        .expect("range");
        assert_eq!(access.range.text, "(1 1,1 +inf]");
        assert_eq!(access.consumed.len(), 2);
    }

    #[test]
    fn test_duplicate_in_ranges_merge() {
        let (info, index) = table_info(vec![int_column("a", 0), int_column("b", 1)], &["a"], false);
        let access = index_access_range(&info, &index, &selection("a in (1, 1)"), 10_000.0, None)
            .expect("range");
        assert_eq!(access.range.text, "[1,1]");
    }
}
