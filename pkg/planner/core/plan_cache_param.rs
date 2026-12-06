//! Prepared-statement plan-cache key helpers (TiDB `plan_cache_param.go`, MVB).
//!
//! Full ParamMarker AST rewrite / typed-param rebuild is deferred. MVB keeps the
//! prepared SQL template (with `?`) as the Domain plan-cache key so EXECUTE
//! with different USING literals shares one entry.

/// TiDB `FieldType` of a bound parameter (`parseParamTypes`). A cached plan is
/// only reused when the incoming parameter types are compatible
/// (`checkTypesCompatibility4PC`), so `@p = '1'` and `@p = 1`, or a 20-digit
/// and a 55-digit decimal, do not share a `Batch_Point_Get`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamTypeSig {
    Null,
    /// `BIGINT` / `BIGINT UNSIGNED` (`Int` carries the unsigned flag: TiDB
    /// treats them as different parameter types).
    Int {
        unsigned: bool,
    },
    /// `DECIMAL(flen, frac)`; compatibility needs the cached `flen`/`frac` to
    /// be at least the incoming ones.
    Decimal {
        flen: i32,
        frac: i32,
    },
    /// `FLOAT` / `DOUBLE`.
    Real,
    /// `VARCHAR` / `VARSTRING` / `BLOB`: the length and the exact type do not
    /// matter, only that both parameters are strings.
    Str,
    /// `DATE` / `DATETIME` / `TIMESTAMP`.
    Time,
    /// `TIME`.
    Duration,
    Json,
    Other,
}

impl ParamTypeSig {
    /// TiDB `checkTypesCompatibility4PC`: `self` is the cached entry's
    /// parameter type, `other` the incoming one.
    pub fn compatible_with(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Int { unsigned: cached }, Self::Int { unsigned: incoming }) => {
                cached == incoming
            }
            (
                Self::Decimal { flen, frac },
                Self::Decimal {
                    flen: new_flen,
                    frac: new_frac,
                },
            ) => flen >= new_flen && frac >= new_frac,
            _ => self == other,
        }
    }

    /// Whether every cached type accepts the incoming parameter list.
    pub fn all_compatible(cached: &[Self], incoming: &[Self]) -> bool {
        cached.len() == incoming.len()
            && cached
                .iter()
                .zip(incoming)
                .all(|(cached, incoming)| cached.compatible_with(incoming))
    }
}

/// Normalize prepared SQL for use as a plan-cache key.
///
/// Collapses runs of whitespace and trims; leaves `?` markers intact so
/// `PREPARE … FROM '… WHERE id = ?'` maps all EXECUTE bindings to one key.
pub fn normalize_prep_cache_key(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut prev_space = true;
    for ch in sql.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
            continue;
        }
        out.push(ch);
        prev_space = false;
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_prep_cache_key_keeps_placeholders() {
        assert_eq!(
            normalize_prep_cache_key("  SELECT  name FROM t WHERE id = ?  "),
            "SELECT name FROM t WHERE id = ?"
        );
        assert_eq!(
            normalize_prep_cache_key("SELECT name FROM t WHERE id = ?"),
            normalize_prep_cache_key("SELECT  name  FROM  t  WHERE  id  =  ?")
        );
    }
}
