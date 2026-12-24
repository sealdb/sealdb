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
    json_distinct: bool,
}

impl Count {
    pub fn new(star: bool) -> Self {
        Self {
            count: 0,
            star,
            distinct: false,
            seen: HashSet::new(),
            collations: Vec::new(),
            json_distinct: false,
        }
    }

    pub fn distinct() -> Self {
        Self {
            count: 0,
            star: false,
            distinct: true,
            seen: HashSet::new(),
            collations: Vec::new(),
            json_distinct: false,
        }
    }

    pub fn with_json_distinct(mut self) -> Self {
        self.json_distinct = true;
        self
    }

    fn distinct_row_key(&self, values: &[Datum]) -> Option<Vec<u8>> {
        if !self.json_distinct {
            return distinct_key(values, &self.collations);
        }
        let mut key = Vec::new();
        for value in values {
            match value {
                Datum::Null => return None,
                Datum::Bytes(bytes) => {
                    if let Ok(text) = std::str::from_utf8(bytes)
                        && let Some(number) = sealdb_types::canonical_number_key(text)
                    {
                        key.push(b'n');
                        key.extend_from_slice(&(number.len() as u64).to_le_bytes());
                        key.extend_from_slice(number.as_bytes());
                    } else {
                        key.push(b's');
                        key.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
                        key.extend_from_slice(bytes);
                    }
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
            if let Some(key) = self.distinct_row_key(std::slice::from_ref(v))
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
        if let Some(key) = self.distinct_row_key(values)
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
