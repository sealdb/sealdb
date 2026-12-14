use super::aggfuncs::remember_distinct;
use sealdb_errno::Result;
use sealdb_types::Datum;
use sealdb_types::mydecimal::MyDecimal;
use std::collections::HashSet;

/// Fractional digits kept while accumulating. TiDB evaluates the statistical
/// aggregates with `MyDecimal` arithmetic and only converts the final variance
/// (or its square root) back to `DOUBLE`, so a group of `7.2` and `8.2` reports
/// exactly `0.25` instead of the `0.24999999999999978` plain `f64` Welford
/// produces.
const WORK_SCALE: usize = 30;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum VarianceKind {
    /// `var_pop`/`variance`: divide the squared deviation by the row count.
    Pop,
    /// `var_samp`: divide by `count - 1`.
    Samp,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Report {
    Variance,
    Stddev,
}

/// Welford's online algorithm over decimal values:
///
/// ```text
/// delta = x - mean
/// mean += delta / count
/// m2   += delta * (x - mean)
/// ```
pub struct VarianceAgg {
    kind: VarianceKind,
    report: Report,
    distinct: bool,
    count: u64,
    mean: MyDecimal,
    m2: MyDecimal,
    seen: HashSet<String>,
}

impl VarianceAgg {
    pub fn new(kind: VarianceKind, report: Report) -> Self {
        Self {
            kind,
            report,
            distinct: false,
            count: 0,
            mean: MyDecimal::from_i64(0),
            m2: MyDecimal::from_i64(0),
            seen: HashSet::new(),
        }
    }

    pub fn distinct(mut self) -> Self {
        self.distinct = true;
        self
    }

    fn accumulate(&mut self, x: MyDecimal) {
        self.count += 1;
        let count = MyDecimal::from_i64(self.count as i64);
        let delta = x.checked_add(&self.mean, true);
        if let Some(step) = delta.checked_div(&count, WORK_SCALE) {
            self.mean = self.mean.checked_add(&step, false);
        }
        let after = x.checked_add(&self.mean, true);
        self.m2 = self.m2.checked_add(&delta.checked_mul(&after), false);
    }
}

impl super::aggfuncs::AggFunc for VarianceAgg {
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
        self.accumulate(decimal_of(v)?);
        Ok(())
    }

    fn finalize(&self) -> Result<Datum> {
        // `var_pop` over an empty/all-NULL group is NULL; a single row has zero
        // variance (`var_samp` mirrors TiDB and returns 0 instead of NULL).
        if self.count == 0 {
            return Ok(Datum::Null);
        }
        let divisor = match self.kind {
            VarianceKind::Pop => self.count as i64,
            VarianceKind::Samp => {
                if self.count <= 1 {
                    return Ok(Datum::F64(0.0));
                }
                (self.count - 1) as i64
            }
        };
        let variance = self
            .m2
            .checked_div(&MyDecimal::from_i64(divisor), WORK_SCALE)
            .ok_or_else(|| sealdb_errno::Error::new(sealdb_errno::ERR_DIVISION_BY_ZERO, ""))?;
        let value = variance.to_f64()?;
        Ok(Datum::F64(match self.report {
            Report::Variance => value,
            Report::Stddev => value.abs().sqrt(),
        }))
    }
}

/// Decimal representation of an aggregate input. Integer and decimal values
/// carry over exactly; floats go through their shortest round-trip rendering,
/// which is what TiDB uses when widening a `DOUBLE` to `DECIMAL`.
fn decimal_of(v: &Datum) -> Result<MyDecimal> {
    match v {
        Datum::Decimal(d) => Ok(d.clone()),
        Datum::I64(i) => Ok(MyDecimal::from_i64(*i)),
        Datum::U64(u) => MyDecimal::parse(&u.to_string()),
        Datum::Year(y) => Ok(MyDecimal::from_i64(*y)),
        Datum::Enum(e) => Ok(MyDecimal::from_i64(e.number as i64)),
        Datum::Bit(b) => {
            let mut value: u64 = 0;
            for byte in b {
                value = (value << 8) | u64::from(*byte);
            }
            Ok(MyDecimal::from_i64(value as i64))
        }
        Datum::F64(f) => MyDecimal::parse(&sealdb_types::datum::shortest_f64(*f)),
        other => MyDecimal::parse(&sealdb_types::datum::shortest_f64(other.as_f64()?)),
    }
}
