use super::aggfuncs::{AggFunc, remember_distinct};
use sealdb_errno::Result;
use sealdb_expression::{note_warning, utc_to_session_local};
use sealdb_types::Datum;
use sealdb_types::mydecimal::{MAX_DECIMAL_SCALE, MyDecimal};
use std::collections::HashSet;

pub struct Avg {
    /// Exact `DECIMAL` running total. Integers feed it too, so the sum keeps
    /// every digit (`avg` over `bigint`s past 2^53 must not collapse to `f64`).
    sum: MyDecimal,
    /// `DOUBLE` accumulator, used once an inexact input shows up.
    sum_float: f64,
    float_input: bool,
    count: i64,
    distinct: bool,
    seen: HashSet<String>,
    /// Display scale of the exact inputs seen so far. TiDB types `avg(int)` as
    /// `decimal(…, 4)` and `avg(decimal(x, s))` as `decimal(…, s + 4)`.
    frac: Option<i32>,
    /// Argument scale from type inference, when it differs from the runtime
    /// datums. `nullif(<decimal>, <double>)` types as `MaxDecimalScale`, so
    /// `avg`'s result prints `MaxDecimalScale + 4` digits.
    static_arg_scale: Option<i32>,
}

impl Default for Avg {
    fn default() -> Self {
        Self {
            sum: MyDecimal::from_i64(0),
            sum_float: 0.0,
            float_input: false,
            count: 0,
            distinct: false,
            seen: HashSet::new(),
            frac: None,
            static_arg_scale: None,
        }
    }
}

impl Avg {
    /// Set the argument scale TiDB infers statically (`Some(30)` for
    /// `nullif(<decimal>, <double>)`).
    pub fn with_arg_scale(mut self, scale: Option<i32>) -> Self {
        self.static_arg_scale = scale;
        self
    }

    pub fn distinct() -> Self {
        Self {
            distinct: true,
            ..Self::default()
        }
    }

    fn add_float(&mut self, value: f64) {
        if !self.float_input {
            self.float_input = true;
            self.sum_float = self.sum.to_f64().unwrap_or(f64::NAN);
        }
        self.sum_float += value;
    }

    fn add_decimal(&mut self, value: MyDecimal) {
        if self.float_input {
            self.sum_float += value.to_f64().unwrap_or(f64::NAN);
        } else {
            self.sum = self.sum.checked_add(&value, false);
        }
    }
}

impl AggFunc for Avg {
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
        match v {
            // TiDB casts ENUM to DOUBLE before AVG, so the result is a double
            // (`avg(enum('c','b','a'))` over 1,2,3 → 2.3333333333333335).
            Datum::F64(_) | Datum::Enum(_) => self.add_float(v.as_f64()?),
            Datum::I64(n) => self.add_decimal(MyDecimal::from_i64(*n)),
            Datum::U64(n) => {
                let text = n.to_string();
                self.add_decimal(MyDecimal::parse(&text)?);
            }
            Datum::Year(n) => self.add_decimal(MyDecimal::from_i64(i128::from(*n) as i64)),
            Datum::Decimal(d) => {
                let frac = d.result_frac();
                self.frac = Some(self.frac.map_or(frac, |f| f.max(frac)));
                self.add_decimal(d.clone());
            }
            Datum::Time(t) => {
                let local = if t.tp == sealdb_types::TimeType::Timestamp {
                    utc_to_session_local(*t)?
                } else {
                    *t
                };
                let mut text = local.to_number().to_string();
                let fsp = local.fsp.clamp(0, 6) as usize;
                if fsp > 0 && local.micro != 0 {
                    let frac = format!("{:06}", local.micro);
                    text.push('.');
                    text.push_str(&frac[..fsp]);
                }
                let d = MyDecimal::parse(&text)?;
                let frac = d.result_frac();
                self.frac = Some(self.frac.map_or(frac, |f| f.max(frac)));
                self.add_decimal(d);
            }
            other => self.add_float(other.as_f64()?),
        }
        self.count += 1;
        Ok(())
    }

    fn finalize(&self) -> Result<Datum> {
        if self.count == 0 {
            return Ok(Datum::Null);
        }
        if self.float_input {
            return Ok(Datum::F64(self.sum_float / self.count as f64));
        }
        // `avg(int)` → decimal(14, 4); decimal input keeps its scale + 4.
        let count = MyDecimal::from_i64(self.count);
        let avg = match self.sum.checked_div(&count, 4) {
            Some(avg) => avg,
            None => return Ok(Datum::Null),
        };
        // TiDB sizes the result from the argument's *type*, not the runtime
        // value: a scale past `MaxDecimalScale` pads the printed digits and
        // raises the truncation warning (`TestIssue61735AggregateTruncatedDecimal`).
        if let Some(arg_scale) = self.static_arg_scale {
            let scale = arg_scale + 4;
            if scale as usize > MAX_DECIMAL_SCALE {
                note_warning(1265, "Data truncated for column '%s' at row %d");
            }
            return Ok(Datum::Decimal(avg.with_display_scale(scale)));
        }
        Ok(Datum::Decimal(avg))
    }
}
