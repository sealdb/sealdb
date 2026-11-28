use super::aggfuncs::{AggFunc, distinct_key};
use sealdb_errno::Result;
use sealdb_types::Datum;
use sealdb_util::collate::CollateMode;
use std::collections::HashSet;

#[derive(Default)]
pub struct Count {
    count: i64,
    star: bool,
    distinct: bool,
    seen: HashSet<Vec<u8>>,
    collations: Vec<CollateMode>,
}

impl Count {
    pub fn new(star: bool) -> Self {
        Self {
            count: 0,
            star,
            distinct: false,
            seen: HashSet::new(),
            collations: Vec::new(),
        }
    }

    pub fn distinct() -> Self {
        Self {
            count: 0,
            star: false,
            distinct: true,
            seen: HashSet::new(),
            collations: Vec::new(),
        }
    }
}

impl AggFunc for Count {
    fn update(&mut self, value: Option<&Datum>) -> Result<()> {
        if self.star {
            self.count += 1;
            return Ok(());
        }
        let Some(v) = value else {
            return Ok(());
        };
        if v.is_null() {
            return Ok(());
        }
        if self.distinct {
            if let Some(key) = distinct_key(std::slice::from_ref(v), &self.collations)
                && self.seen.insert(key)
            {
                self.count += 1;
            }
            return Ok(());
        }
        self.count += 1;
        Ok(())
    }

    fn set_collations(&mut self, collations: &[CollateMode]) {
        self.collations = collations.to_vec();
    }

    fn update_row(&mut self, values: &[Datum]) -> Result<()> {
        if self.star {
            self.count += 1;
            return Ok(());
        }
        if !self.distinct {
            if let Some(v) = values.first()
                && !v.is_null()
            {
                self.count += 1;
            }
            return Ok(());
        }
        if let Some(key) = distinct_key(values, &self.collations)
            && self.seen.insert(key)
        {
            self.count += 1;
        }
        Ok(())
    }

    fn finalize(&self) -> Result<Datum> {
        Ok(Datum::I64(self.count))
    }
}
