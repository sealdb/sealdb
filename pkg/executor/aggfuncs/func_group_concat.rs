use super::aggfuncs::{AggFunc, distinct_key};
use sealdb_errno::Result;
use sealdb_expression::note_warning;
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
    /// `ORDER BY` direction of each sort key, `true` for descending.
    order_desc: Vec<bool>,
    rows: Vec<(Vec<Datum>, Vec<u8>)>,
    seen: HashSet<Vec<u8>>,
    collations: Vec<CollateMode>,
    /// Argument label TiDB prints in warning 1260 (`db.table.col`).
    label: String,
}

impl GroupConcat {
    pub fn new(distinct: bool) -> Self {
        Self {
            separator: ",".to_string(),
            distinct,
            arg_count: 1,
            order_desc: Vec::new(),
            rows: Vec::new(),
            seen: HashSet::new(),
            collations: Vec::new(),
            label: String::new(),
        }
    }

    pub fn with_label(mut self, label: String) -> Self {
        self.label = label;
        self
    }

    pub fn with_shape(mut self, separator: Option<String>, arg_count: usize) -> Self {
        if let Some(separator) = separator {
            self.separator = separator;
        }
        self.arg_count = arg_count.max(1);
        self
    }

    /// `ORDER BY` directions of the sort keys (`true` = descending).
    pub fn with_order_dirs(mut self, desc: Vec<bool>) -> Self {
        self.order_desc = desc;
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
                // `DESC` reverses this key only (`ORDER BY a DESC, b ASC`).
                return if self.order_desc.get(i).copied().unwrap_or(false) {
                    ord.reverse()
                } else {
                    ord
                };
            }
        }
        Ordering::Equal
    }

    /// `GROUP_CONCAT(a, b)` concatenates every argument with no separator
    /// (`('1','222')` → `1222`); rows are then joined by `separator`.
    fn value_of(&self, values: &[Datum]) -> Option<Vec<u8>> {
        let args = values.get(..self.arg_count.min(values.len()))?;
        if args.is_empty() || args.iter().any(Datum::is_null) {
            return None;
        }
        let mut out = Vec::new();
        for arg in args {
            out.extend_from_slice(&arg.as_bytes());
        }
        Some(out)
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
        //
        // TiDB collects rows into `topNRows`, a `container/heap` keyed by the
        // argument-list `ORDER BY` (a max-heap under the *reversed* order), and
        // only sorts that heap array in `concat`. Its sort is stable, so rows
        // with equal keys come out in heap-array order — not the input order
        // (`GROUP_CONCAT(name ORDER BY <constant>, name)` with two equal names
        // emits them reversed once the heap has sifted them).
        if rows.iter().any(|(keys, _)| !keys.is_empty()) {
            let mut heap: Vec<(Vec<Datum>, Vec<u8>)> = Vec::with_capacity(rows.len());
            for row in rows {
                heap.push(row);
                // `container/heap`'s sift-up: `Less(i, j)` puts `i` after `j`.
                let mut i = heap.len() - 1;
                while i > 0 {
                    let parent = (i - 1) / 2;
                    // TiDB's heap sifts equal keys up too; those swaps decide
                    // the order equal-key rows come back in after sorting.
                    if self.compare_keys(&heap[i].0, &heap[parent].0) == Ordering::Less {
                        break;
                    }
                    heap.swap(i, parent);
                    i = parent;
                }
            }
            heap.sort_by(|a, b| self.compare_keys(&a.0, &b.0));
            rows = heap;
        }
        let mut out = Vec::new();
        for (i, (_, value)) in rows.iter().enumerate() {
            if i > 0 {
                out.extend_from_slice(self.separator.as_bytes());
            }
            out.extend_from_slice(value);
        }
        // TiDB truncates the concatenation to `group_concat_max_len` bytes,
        // keeps the leading part and records warning 1260.
        let max_len = group_concat_max_len();
        if out.len() > max_len {
            out.truncate(max_len);
            let message = format!("Some rows were cut by GROUPCONCAT({})", self.label);
            if sealdb_expression::evaluator::strict_dml() {
                return Err(sealdb_errno::Error::new(1260, message));
            }
            note_warning(1260, message);
        }
        Ok(Datum::Bytes(out))
    }
}
