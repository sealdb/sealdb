use super::aggfuncs::{AggFunc, remember_distinct};
use sealdb_errno::Result;
use sealdb_types::Datum;
use sealdb_util::collate::{CollateMode, compare_bytes};
use std::collections::HashSet;

pub struct Extremum {
    current: Option<Datum>,
    is_max: bool,
    distinct: bool,
    /// Collation of the aggregated argument: `MIN`/`MAX` over an `ENUM`/`SET`
    /// compare the member labels under it (`utf8mb4_general_ci` folds case, so
    /// `'a' < 'B'`; `utf8mb4_bin` keeps the byte order).
    collation: CollateMode,
    seen: HashSet<String>,
}

impl Extremum {
    pub fn max() -> Self {
        Self {
            current: None,
            is_max: true,
            distinct: false,
            collation: CollateMode::default(),
            seen: HashSet::new(),
        }
    }

    pub fn min() -> Self {
        Self {
            current: None,
            is_max: false,
            distinct: false,
            collation: CollateMode::default(),
            seen: HashSet::new(),
        }
    }

    pub fn max_distinct() -> Self {
        Self {
            distinct: true,
            ..Self::max()
        }
    }

    pub fn min_distinct() -> Self {
        Self {
            distinct: true,
            ..Self::min()
        }
    }
}

impl AggFunc for Extremum {
    fn update(&mut self, value: Option<&Datum>) -> Result<()> {
        let Some(v) = value else {
            return Ok(());
        };
        if v.is_null() {
            return Ok(());
        }
        if self.distinct && !remember_distinct(&mut self.seen, v) {
            return Ok(());
        }
        match &self.current {
            None => self.current = Some(v.clone()),
            Some(cur) => {
                let ord = match (v, cur) {
                    // `ENUM`/`SET` keep the member label for display; TiDB
                    // compares those labels under the argument's collation.
                    (Datum::Enum(a), Datum::Enum(b)) => {
                        compare_bytes(self.collation, &a.label, &b.label)
                    }
                    (Datum::Bytes(a), Datum::Bytes(b)) => {
                        compare_bytes(self.collation, a, b)
                    }
                    _ => v.compare(cur),
                };
                if (self.is_max && ord.is_gt()) || (!self.is_max && ord.is_lt()) {
                    self.current = Some(v.clone());
                }
            }
        }
        Ok(())
    }

    fn set_collations(&mut self, collations: &[CollateMode]) {
        if let Some(mode) = collations.first() {
            self.collation = *mode;
        }
    }

    fn finalize(&self) -> Result<Datum> {
        Ok(self.current.clone().unwrap_or(Datum::Null))
    }
}
