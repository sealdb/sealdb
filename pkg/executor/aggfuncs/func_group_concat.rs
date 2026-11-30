use super::aggfuncs::{AggFunc, distinct_key};
use sealdb_errno::Result;
use sealdb_types::Datum;
use sealdb_util::collate::{CollateMode, compare_bytes};
use std::cmp::Ordering;
use std::collections::HashSet;

/// Default `group_concat_max_len` (TiDB / MySQL 1024 bytes).
pub const DEFAULT_GROUP_CONCAT_MAX_LEN: usize = 1024;

thread_local! {
    /// `group_concat_max_len` for the statement, including a `SET_VAR` hint.
    static GROUP_CONCAT_MAX_LEN: std::cell::Cell<usize> =
        const { std::cell::Cell::new(DEFAULT_GROUP_CONCAT_MAX_LEN) };
}

pub fn group_concat_max_len() -> usize {
    GROUP_CONCAT_MAX_LEN.with(|c| c.get())
}

/// Set the statement-scoped `group_concat_max_len`; `None` restores the
/// default (used when a `SET_VAR` hint goes out of scope).
pub fn set_group_concat_max_len(value: Option<usize>) {
    GROUP_CONCAT_MAX_LEN.with(|c| c.set(value.unwrap_or(DEFAULT_GROUP_CONCAT_MAX_LEN)));
}

/// `GROUP_CONCAT(expr[, expr…] [ORDER BY …] [SEPARATOR str])`.
///
/// Arguments are evaluated to `var_string`-compatible values by the aggregate
/// executor; the `ORDER BY` keys (if any) follow the arguments in `update_row`.
pub struct GroupConcat {
    separator: String,
    distinct: bool,
    /// Number of leading values that are aggregate arguments, i.e. the values
    /// that get concatenated; the rest are `ORDER BY` keys.
    arg_count: usize,
    rows: Vec<(Vec<Datum>, Vec<u8>)>,
    seen: HashSet<Vec<u8>>,
    collations: Vec<CollateMode>,
}

impl GroupConcat {
    pub fn new(distinct: bool) -> Self {
        Self {
            separator: ",".to_string(),
            distinct,
            arg_count: 1,
            rows: Vec::new(),
            seen: HashSet::new(),
            collations: Vec::new(),
        }
    }

    pub fn with_shape(mut self, separator: Option<String>, arg_count: usize) -> Self {
        if let Some(separator) = separator {
            self.separator = separator;
        }
        self.arg_count = arg_count.max(1);
        self
    }

    fn compare_keys(&self, left: &[Datum], right: &[Datum]) -> Ordering {
        for (i, (l, r)) in left.iter().zip(right.iter()).enumerate() {
            let idx = self.arg_count + i;
            let mode = self.collations.get(idx).copied().unwrap_or_default();
            let ord = match (l, r) {
                (Datum::Bytes(a), Datum::Bytes(b)) => {
                    let ord = compare_bytes(mode, a, b);
                    // TiDB's sort falls back to the raw bytes when the collation
                    // weights tie (`'Abc'` sorts before `'abc'`).
                    if ord == Ordering::Equal {
                        a.cmp(b)
                    } else {
                        ord
                    }
                }
                (Datum::Enum(a), Datum::Enum(b)) => {
                    let ord = compare_bytes(mode, &a.label, &b.label);
                    if ord == Ordering::Equal {
                        a.label.cmp(&b.label)
                    } else {
                        ord
                    }
                }
                _ => l.compare(r),
            };
            if ord != Ordering::Equal {
                return ord;
            }
        }
        Ordering::Equal
    }

    fn value_of(&self, values: &[Datum]) -> Option<Vec<u8>> {
        let value = values.first()?;
        if value.is_null() {
            return None;
        }
        Some(value.as_bytes())
    }
}

impl AggFunc for GroupConcat {
    fn update(&mut self, value: Option<&Datum>) -> Result<()> {
        let Some(v) = value else {
            return Ok(());
        };
        if v.is_null() {
            return Ok(());
        }
        if self.distinct {
            let Some(key) = distinct_key(std::slice::from_ref(v), &self.collations) else {
                return Ok(());
            };
            if !self.seen.insert(key) {
                return Ok(());
            }
        }
        self.rows.push((Vec::new(), v.as_bytes()));
        Ok(())
    }

    fn set_collations(&mut self, collations: &[CollateMode]) {
        self.collations = collations.to_vec();
    }

    fn update_row(&mut self, values: &[Datum]) -> Result<()> {
        if values.iter().take(self.arg_count).any(Datum::is_null) {
            return Ok(());
        }
        let Some(value) = self.value_of(values) else {
            return Ok(());
        };
        if self.distinct
            && let Some(key) = distinct_key(&values[..self.arg_count], &self.collations)
            && !self.seen.insert(key)
        {
            return Ok(());
        }
        let keys = values[self.arg_count.min(values.len())..].to_vec();
        self.rows.push((keys, value));
        Ok(())
    }

    fn finalize(&self) -> Result<Datum> {
        if self.rows.is_empty() {
            return Ok(Datum::Null);
        }
        let mut rows = self.rows.clone();
        // `ORDER BY` inside `GROUP_CONCAT` sorts the collected values under the
        // collation of the sort key; without a key TiDB keeps input order.
        if rows.iter().any(|(keys, _)| !keys.is_empty()) {
            rows.sort_by(|a, b| self.compare_keys(&a.0, &b.0));
        }
        let mut out = Vec::new();
        for (i, (_, value)) in rows.iter().enumerate() {
            if i > 0 {
                out.extend_from_slice(self.separator.as_bytes());
            }
            out.extend_from_slice(value);
        }
        // TiDB truncates the concatenation to `group_concat_max_len` bytes and
        // keeps the leading part (no warning in the text protocol).
        let max_len = group_concat_max_len();
        if out.len() > max_len {
            out.truncate(max_len);
        }
        Ok(Datum::Bytes(out))
    }
}
