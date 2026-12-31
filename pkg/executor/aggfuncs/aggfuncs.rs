use sealdb_errno::{ERR_JSON_DOCUMENT_NULL_KEY, Error, Result};
use sealdb_expression::evaluator::{
    json_object_key_from_expr, json_serialize_datum, json_value_from_expr,
};
use sealdb_parser::ast::expressions::ExprNode;
use sealdb_types::Datum;
use sealdb_util::collate::{CollateMode, key_bytes};
use std::collections::HashSet;

pub trait AggFunc: Send {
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
            | "JSON_ARRAYAGG"
            | "JSON_OBJECTAGG"
            | "ANY_VALUE"
            | "APPROX_PERCENTILE"
    )
}

/// `ANY_VALUE(expr)`: returns any (the first non-NULL) value in the group.
pub struct AnyValue {
    value: Option<Datum>,
}

impl AnyValue {
    pub fn new() -> Self {
        Self { value: None }
    }
}

impl Default for AnyValue {
    fn default() -> Self {
        Self::new()
    }
}

impl AggFunc for AnyValue {
    fn update(&mut self, value: Option<&Datum>) -> Result<()> {
        if self.value.is_none()
            && let Some(v) = value
            && !v.is_null()
        {
            self.value = Some(v.clone());
        }
        Ok(())
    }

    fn finalize(&self) -> Result<Datum> {
        Ok(self.value.clone().unwrap_or(Datum::Null))
    }
}

/// `APPROX_PERCENTILE(expr, p)`: for the small groups seen in SQL tests this
/// returns the nearest-rank percentile over the non-NULL input values, which
/// matches TiDB's digest result on exact inputs (no sketch compression kicks
/// in until far larger group sizes).  BIT inputs are left unsupported like
/// TiDB, yielding NULL.
pub struct ApproxPercentile {
    values: Vec<Datum>,
    percentile: Option<f64>,
}

impl ApproxPercentile {
    pub fn new() -> Self {
        Self {
            values: Vec::new(),
            percentile: None,
        }
    }

    fn push_value(&mut self, value: &Datum) {
        if !value.is_null() && !matches!(value, Datum::Bit(_)) {
            self.values.push(value.clone());
        }
    }
}

impl Default for ApproxPercentile {
    fn default() -> Self {
        Self::new()
    }
}

impl AggFunc for ApproxPercentile {
    fn update(&mut self, value: Option<&Datum>) -> Result<()> {
        if let Some(v) = value {
            self.push_value(v);
        }
        Ok(())
    }

    fn update_row(&mut self, values: &[Datum]) -> Result<()> {
        if let Some(v) = values.first() {
            self.push_value(v);
        }
        if let Some(p) = values.get(1)
            && !p.is_null()
            && let Ok(p) = p.as_f64()
        {
            self.percentile = Some(p);
        }
        Ok(())
    }

    fn finalize(&self) -> Result<Datum> {
        let Some(p) = self.percentile else {
            return Ok(Datum::Null);
        };
        if self.values.is_empty() {
            return Ok(Datum::Null);
        }
        let mut sorted = self.values.clone();
        sorted.sort_by(|a, b| a.compare(b));
        let n = sorted.len();
        let rank = ((p * n as f64) / 100.0).ceil() as isize;
        let idx = rank.clamp(1, n as isize) as usize - 1;
        Ok(sorted[idx].clone())
    }
}

/// `JSON_ARRAYAGG(expr)`: collects each row value as a JSON array element.
pub struct JsonArrayAgg {
    arg: ExprNode,
    items: Vec<serde_json::Value>,
}

impl JsonArrayAgg {
    pub fn new(arg: ExprNode) -> Self {
        Self {
            arg,
            items: Vec::new(),
        }
    }
}

impl AggFunc for JsonArrayAgg {
    fn update(&mut self, value: Option<&Datum>) -> Result<()> {
        let datum = value.cloned().unwrap_or(Datum::Null);
        self.items.push(json_value_from_expr(&self.arg, &datum));
        Ok(())
    }

    fn finalize(&self) -> Result<Datum> {
        Ok(json_serialize_datum(&serde_json::Value::Array(
            self.items.clone(),
        )))
    }
}

/// `JSON_OBJECTAGG(key, value)`: builds a JSON object from row pairs.
pub struct JsonObjectAgg {
    key_expr: ExprNode,
    value_expr: ExprNode,
    map: serde_json::Map<String, serde_json::Value>,
}

impl JsonObjectAgg {
    pub fn new(key_expr: ExprNode, value_expr: ExprNode) -> Self {
        Self {
            key_expr,
            value_expr,
            map: serde_json::Map::new(),
        }
    }
}

impl AggFunc for JsonObjectAgg {
    fn update(&mut self, _value: Option<&Datum>) -> Result<()> {
        Ok(())
    }

    fn update_row(&mut self, values: &[Datum]) -> Result<()> {
        let key_datum = values.first().cloned().unwrap_or(Datum::Null);
        let value_datum = values.get(1).cloned().unwrap_or(Datum::Null);
        if key_datum.is_null() {
            return Err(Error::new(
                ERR_JSON_DOCUMENT_NULL_KEY,
                "JSON documents may not contain NULL member names.",
            ));
        }
        let key = json_object_key_from_expr("json_objectagg", &self.key_expr, &key_datum)?;
        let value = json_value_from_expr(&self.value_expr, &value_datum);
        self.map.insert(key, value);
        Ok(())
    }

    fn finalize(&self) -> Result<Datum> {
        Ok(json_serialize_datum(&serde_json::Value::Object(
            self.map.clone(),
        )))
    }
}
