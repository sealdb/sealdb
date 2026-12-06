use super::aggfuncs::{AggFunc, remember_distinct};
use sealdb_errno::Result;
use sealdb_types::Datum;
use sealdb_types::mydecimal::MyDecimal;
use std::collections::HashSet;

/// `SUM` accumulator, keyed by the argument's datum kind so the result keeps
/// TiDB's exactness:
///
/// * integer arguments add in `i128` (TiDB sums `INT`/`BIGINT` in a wider
///   integer and returns `DECIMAL` once the total leaves the `BIGINT` range);
/// * `DECIMAL` arguments add with `MyDecimal`, so a 46-digit sum keeps every
///   digit (`decimal(55,0)` −9999…9 stays −9999…9 instead of collapsing to a
///   saturating `i64`);
/// * `DOUBLE`/`FLOAT` arguments add in `f64` like TiDB's `float64` accumulator.
enum Acc {
    Empty,
    Int(i128),
    Dec(MyDecimal),
    Float(f64),
}

impl Default for Acc {
    fn default() -> Self {
        Acc::Empty
    }
}

impl Acc {
    fn add_int(&mut self, value: i128) {
        *self = match std::mem::replace(self, Acc::Empty) {
            Acc::Empty => Acc::Int(value),
            Acc::Int(total) => Acc::Int(total + value),
            Acc::Dec(decimal) => Acc::Dec(decimal.checked_add(&decimal_from_i128(value), false)),
            Acc::Float(total) => Acc::Float(total + value as f64),
        };
    }

    fn add_decimal(&mut self, value: MyDecimal) {
        *self = match std::mem::replace(self, Acc::Empty) {
            Acc::Empty => Acc::Dec(value),
            Acc::Dec(total) => Acc::Dec(total.checked_add(&value, false)),
            Acc::Int(total) => Acc::Dec(decimal_from_i128(total).checked_add(&value, false)),
            Acc::Float(total) => Acc::Float(total + value.to_f64().unwrap_or(f64::NAN)),
        };
    }

    fn add_float(&mut self, value: f64) {
        *self = match std::mem::replace(self, Acc::Empty) {
            Acc::Empty => Acc::Float(value),
            Acc::Float(total) => Acc::Float(total + value),
            Acc::Int(total) => Acc::Float(total as f64 + value),
            Acc::Dec(total) => Acc::Float(total.to_f64().unwrap_or(f64::NAN) + value),
        };
    }
}

fn decimal_from_i128(value: i128) -> MyDecimal {
    MyDecimal::parse(&value.to_string()).unwrap_or_else(|_| MyDecimal::from_i64(0))
}

#[derive(Default)]
pub struct Sum {
    acc: Acc,
    seen: bool,
    distinct: bool,
    distinct_seen: HashSet<String>,
}

impl Sum {
    pub fn distinct() -> Self {
        Self {
            distinct: true,
            ..Self::default()
        }
    }
}

impl AggFunc for Sum {
    fn update(&mut self, value: Option<&Datum>) -> Result<()> {
        let Some(v) = value else {
            return Ok(());
        };
        if v.is_null() {
            return Ok(());
        }
        if self.distinct && !remember_distinct(&mut self.distinct_seen, v) {
            return Ok(());
        }
        match v {
            Datum::I64(n) => self.acc.add_int(i128::from(*n)),
            Datum::U64(n) => self.acc.add_int(i128::from(*n)),
            Datum::Year(n) => self.acc.add_int(i128::from(*n)),
            Datum::Decimal(d) => self.acc.add_decimal(d.clone()),
            Datum::F64(f) => self.acc.add_float(*f),
            other => self.acc.add_float(other.as_f64()?),
        }
        self.seen = true;
        Ok(())
    }

    fn finalize(&self) -> Result<Datum> {
        if !self.seen {
            return Ok(Datum::Null);
        }
        match &self.acc {
            Acc::Empty => Ok(Datum::Null),
            Acc::Int(total) => {
                if let Ok(value) = i64::try_from(*total) {
                    Ok(Datum::I64(value))
                } else {
                    // TiDB widens an out-of-range integer total to `DECIMAL`.
                    Ok(Datum::Decimal(decimal_from_i128(*total)))
                }
            }
            Acc::Dec(decimal) => Ok(Datum::Decimal(decimal.clone())),
            Acc::Float(sum) => {
                if sum.fract() == 0.0 && sum.is_finite() {
                    Ok(Datum::I64(*sum as i64))
                } else {
                    Ok(Datum::F64(*sum))
                }
            }
        }
    }
}
