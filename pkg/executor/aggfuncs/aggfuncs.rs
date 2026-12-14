use sealdb_errno::Result;
use sealdb_types::Datum;
use sealdb_util::collate::{CollateMode, key_bytes};
use std::collections::HashSet;

pub trait AggFunc {
    fn update(&mut self, value: Option<&Datum>) -> Result<()>;
    /// Collation of every evaluated input, in argument order and then the
    /// `ORDER BY` keys of an ordered aggregate (`GROUP_CONCAT`).
    fn set_collations(&mut self, _collations: &[CollateMode]) {}
    /// Feed one row: the aggregate arguments followed by any `ORDER BY` keys.
    fn update_row(&mut self, values: &[Datum]) -> Result<()> {
        self.update(values.first())
    }
    fn finalize(&self) -> Result<Datum>;
}

pub(crate) fn remember_distinct(seen: &mut HashSet<String>, value: &Datum) -> bool {
    seen.insert(format!("{value:?}"))
}

/// Dedup key for a multi-argument `DISTINCT` aggregate, honouring each
/// argument's collation (`count(distinct v)` treats `'abc'`/`'Abc'` as one
/// value under `utf8mb4_general_ci` while `utf8mb4_bin` keeps them apart).
/// `None` means the row has a NULL argument and is skipped by the aggregate.
pub(crate) fn distinct_key(values: &[Datum], collations: &[CollateMode]) -> Option<Vec<u8>> {
    let mut key = Vec::new();
    for (i, value) in values.iter().enumerate() {
        match value {
            Datum::Null => return None,
            Datum::Bytes(bytes) => {
                let mode = collations.get(i).copied().unwrap_or_default();
                let part = key_bytes(mode, bytes).unwrap_or_else(|| bytes.clone());
                key.push(b's');
                key.extend_from_slice(&(part.len() as u64).to_le_bytes());
                key.extend_from_slice(&part);
            }
            Datum::Enum(enum_value) => {
                let mode = collations.get(i).copied().unwrap_or_default();
                let part =
                    key_bytes(mode, &enum_value.label).unwrap_or_else(|| enum_value.label.clone());
                key.push(b'e');
                key.extend_from_slice(&(part.len() as u64).to_le_bytes());
                key.extend_from_slice(&part);
            }
            other => {
                let text = format!("{other:?}");
                key.push(b'o');
                key.extend_from_slice(&(text.len() as u64).to_le_bytes());
                key.extend_from_slice(text.as_bytes());
            }
        }
    }
    Some(key)
}

pub fn is_agg_name(name: &str) -> bool {
    matches!(
        name.to_ascii_uppercase().as_str(),
        "COUNT"
            | "SUM"
            | "AVG"
            | "MIN"
            | "MAX"
            | "GROUP_CONCAT"
            | "BIT_AND"
            | "BIT_OR"
            | "BIT_XOR"
            | "APPROX_COUNT_DISTINCT"
            | "VAR_POP"
            | "VAR_SAMP"
            | "VARIANCE"
            | "STD"
            | "STDDEV"
            | "STDDEV_POP"
            | "STDDEV_SAMP"
    )
}
