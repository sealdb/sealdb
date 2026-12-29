//! Builtin function name registry (TiDB `pkg/expression/builtin.go` `funcs` map).
//!
//! SealDB evaluates via [`crate::evaluator`]; this module is the 1:1 catalog
//! surface for TDD parity — expand as integrationtest suites demand.

/// Categories mirrored from TiDB's `funcs` registration blocks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FuncCategory {
    Common,
    Math,
    String,
    Control,
    Compare,
    Encryption,
    Json,
    Time,
    Info,
    Miscellaneous,
}

/// One builtin entry. `vectorized` is aspirational until VecEval lands.
#[derive(Clone, Debug)]
pub struct FuncMeta {
    pub name: &'static str,
    pub category: FuncCategory,
    pub min_args: i8,
    pub max_args: i8,
    pub implemented: bool,
    pub vectorized: bool,
}

/// TiDB-shaped catalog. `implemented` tracks SealDB scalar eval support today.
pub fn builtin_list() -> &'static [FuncMeta] {
    FUNCS
}

const FUNCS: &[FuncMeta] = &[
    // common
    meta("COALESCE", FuncCategory::Common, 1, -1, true),
    meta("ISNULL", FuncCategory::Common, 1, 1, true),
    meta("GREATEST", FuncCategory::Common, 2, -1, true),
    meta("LEAST", FuncCategory::Common, 2, -1, true),
    meta("INTERVAL", FuncCategory::Common, 2, -1, false),
    // encryption / miscellaneous
    meta("UUID", FuncCategory::Miscellaneous, 0, 0, true),
    meta("IS_UUID", FuncCategory::Miscellaneous, 1, 1, true),
    meta("UUID_TO_BIN", FuncCategory::Miscellaneous, 1, 2, true),
    meta("BIN_TO_UUID", FuncCategory::Miscellaneous, 1, 2, true),
    meta("AES_ENCRYPT", FuncCategory::Encryption, 2, 3, true),
    meta("AES_DECRYPT", FuncCategory::Encryption, 2, 3, true),
    // control
    meta("IF", FuncCategory::Control, 3, 3, true),
    meta("IFNULL", FuncCategory::Control, 2, 2, true),
    meta("NULLIF", FuncCategory::Control, 2, 2, true),
    meta("CASE", FuncCategory::Control, 2, -1, false),
    // math (subset)
    meta("ABS", FuncCategory::Math, 1, 1, true),
    meta("CEIL", FuncCategory::Math, 1, 1, true),
    meta("CEILING", FuncCategory::Math, 1, 1, true),
    meta("FLOOR", FuncCategory::Math, 1, 1, true),
    meta("ROUND", FuncCategory::Math, 1, 2, true),
    meta("SQRT", FuncCategory::Math, 1, 1, true),
    meta("POW", FuncCategory::Math, 2, 2, true),
    meta("POWER", FuncCategory::Math, 2, 2, true),
    meta("MOD", FuncCategory::Math, 2, 2, true),
    meta("PI", FuncCategory::Math, 0, 0, true),
    meta("RAND", FuncCategory::Math, 0, 1, true),
    meta("SIGN", FuncCategory::Math, 1, 1, true),
    meta("EXP", FuncCategory::Math, 1, 1, true),
    meta("LN", FuncCategory::Math, 1, 1, true),
    meta("LOG", FuncCategory::Math, 1, 2, true),
    meta("LOG2", FuncCategory::Math, 1, 1, true),
    meta("LOG10", FuncCategory::Math, 1, 1, true),
    meta("DEGREES", FuncCategory::Math, 1, 1, true),
    meta("RADIANS", FuncCategory::Math, 1, 1, true),
    meta("SIN", FuncCategory::Math, 1, 1, true),
    meta("COS", FuncCategory::Math, 1, 1, true),
    meta("TAN", FuncCategory::Math, 1, 1, true),
    meta("COT", FuncCategory::Math, 1, 1, true),
    meta("ATAN", FuncCategory::Math, 1, 2, true),
    meta("ASIN", FuncCategory::Math, 1, 1, true),
    meta("ACOS", FuncCategory::Math, 1, 1, true),
    // compare / logic helpers often seen as funcs
    meta("ISTRUE", FuncCategory::Compare, 1, 1, false),
    meta("ISFALSE", FuncCategory::Compare, 1, 1, false),
    // string (subset)
    meta("LOWER", FuncCategory::String, 1, 1, true),
    meta("LCASE", FuncCategory::String, 1, 1, true),
    meta("UPPER", FuncCategory::String, 1, 1, true),
    meta("UCASE", FuncCategory::String, 1, 1, true),
    meta("LENGTH", FuncCategory::String, 1, 1, true),
    meta("CHAR_LENGTH", FuncCategory::String, 1, 1, true),
    meta("CHARACTER_LENGTH", FuncCategory::String, 1, 1, true),
    meta("WEIGHT_STRING", FuncCategory::String, 1, 4, true),
    meta("REVERSE", FuncCategory::String, 1, 1, true),
    meta("TRIM", FuncCategory::String, 1, 1, true),
    meta("LTRIM", FuncCategory::String, 1, 1, true),
    meta("RTRIM", FuncCategory::String, 1, 1, true),
    meta("SUBSTRING", FuncCategory::String, 2, 3, true),
    meta("SUBSTR", FuncCategory::String, 2, 3, true),
    meta("CONCAT", FuncCategory::String, 1, -1, true),
    meta("CONCAT_WS", FuncCategory::String, 2, -1, true),
    meta("REPLACE", FuncCategory::String, 3, 3, true),
    meta("REPEAT", FuncCategory::String, 2, 2, true),
    meta("FORMAT", FuncCategory::String, 2, 3, true),
    meta("LEFT", FuncCategory::String, 2, 2, true),
    meta("RIGHT", FuncCategory::String, 2, 2, true),
    meta("LPAD", FuncCategory::String, 3, 3, true),
    meta("RPAD", FuncCategory::String, 3, 3, true),
    meta("ELT", FuncCategory::String, 2, -1, true),
    meta("STRCMP", FuncCategory::String, 2, 2, true),
    // JSON (TiDB `pkg/expression/builtin.go` `funcs` entries)
    meta("JSON_TYPE", FuncCategory::Json, 1, 1, true),
    meta("JSON_EXTRACT", FuncCategory::Json, 2, -1, true),
    meta("JSON_EXTRACT_SCALAR", FuncCategory::Json, 2, -1, true),
    meta("JSON_UNQUOTE", FuncCategory::Json, 1, 1, true),
    meta("JSON_SET", FuncCategory::Json, 3, -1, true),
    meta("JSON_INSERT", FuncCategory::Json, 3, -1, true),
    meta("JSON_REPLACE", FuncCategory::Json, 3, -1, true),
    meta("JSON_REMOVE", FuncCategory::Json, 2, -1, true),
    meta("JSON_MERGE", FuncCategory::Json, 2, -1, true),
    meta("JSON_MERGE_PATCH", FuncCategory::Json, 2, -1, true),
    meta("JSON_MERGE_PRESERVE", FuncCategory::Json, 2, -1, true),
    meta("JSON_OBJECT", FuncCategory::Json, 0, -1, true),
    meta("JSON_ARRAY", FuncCategory::Json, 0, -1, true),
    meta("JSON_MEMBEROF", FuncCategory::Json, 2, 2, true),
    meta("JSON_MEMBER_OF", FuncCategory::Json, 2, 2, true),
    meta("JSON_CONTAINS", FuncCategory::Json, 2, 3, true),
    meta("JSON_OVERLAPS", FuncCategory::Json, 2, 2, true),
    meta("JSON_CONTAINS_PATH", FuncCategory::Json, 3, -1, true),
    meta("JSON_VALID", FuncCategory::Json, 1, 1, true),
    meta("JSON_ARRAY_APPEND", FuncCategory::Json, 3, -1, true),
    meta("JSON_ARRAY_INSERT", FuncCategory::Json, 3, -1, true),
    meta("JSON_PRETTY", FuncCategory::Json, 1, 1, true),
    meta("JSON_QUOTE", FuncCategory::Json, 1, 1, true),
    meta("JSON_SCHEMA_VALID", FuncCategory::Json, 2, 2, true),
    meta("JSON_SEARCH", FuncCategory::Json, 3, -1, true),
    meta("JSON_STORAGE_FREE", FuncCategory::Json, 1, 1, true),
    meta("JSON_STORAGE_SIZE", FuncCategory::Json, 1, 1, true),
    meta("JSON_DEPTH", FuncCategory::Json, 1, 1, true),
    meta("JSON_KEYS", FuncCategory::Json, 1, 2, true),
    meta("JSON_LENGTH", FuncCategory::Json, 1, 2, true),
    // info
    meta("DATABASE", FuncCategory::Info, 0, 0, true),
    meta("SCHEMA", FuncCategory::Info, 0, 0, true),
    meta("VERSION", FuncCategory::Info, 0, 0, true),
    meta("TIDB_VERSION", FuncCategory::Info, 0, 0, true),
    meta("TIDB_DECODE_BINARY_PLAN", FuncCategory::Info, 1, 1, true),
    meta("TIDB_DECODE_SQL_DIGESTS", FuncCategory::Info, 1, 2, true),
    meta("TIDB_DECODE_PLAN", FuncCategory::Info, 1, 1, true),
    meta("TIDB_ENCODE_SQL_DIGEST", FuncCategory::Info, 1, 1, true),
    meta("VITESS_HASH", FuncCategory::Miscellaneous, 1, 1, true),
];

const fn meta(
    name: &'static str,
    category: FuncCategory,
    min_args: i8,
    max_args: i8,
    implemented: bool,
) -> FuncMeta {
    FuncMeta {
        name,
        category,
        min_args,
        max_args,
        implemented,
        vectorized: false,
    }
}

pub fn lookup(name: &str) -> Option<&'static FuncMeta> {
    let upper = name.to_ascii_uppercase();
    FUNCS.iter().find(|f| f.name == upper)
}

pub fn implemented_names() -> Vec<&'static str> {
    FUNCS
        .iter()
        .filter(|f| f.implemented)
        .map(|f| f.name)
        .collect()
}

/// TiDB `expression.Check`: invoking a native function with a parameter count
/// outside its declared `[min_args, max_args]` fails with 1582
/// (`ErrWrongParamcountToNativeFct`). Returns the accepted bounds on mismatch.
pub fn check_arg_count(name: &str, argc: usize) -> Result<(), (i8, i8)> {
    let Some(meta) = lookup(name) else {
        return Ok(());
    };
    let too_few = argc < meta.min_args as usize;
    let too_many = meta.max_args >= 0 && argc > meta.max_args as usize;
    if too_few || too_many {
        return Err((meta.min_args, meta.max_args));
    }
    // TiDB's JSON function classes additionally enforce argument parity in
    // `getFunction`: `JSON_SET`/`JSON_INSERT`/`JSON_REPLACE` take path/value
    // pairs after the document and `JSON_OBJECT` takes key/value pairs.
    let upper = name.to_ascii_uppercase();
    if matches!(upper.as_str(), "JSON_SET" | "JSON_INSERT" | "JSON_REPLACE")
        && argc.is_multiple_of(2)
    {
        return Err((meta.min_args, meta.max_args));
    }
    if upper == "JSON_OBJECT" && argc % 2 == 1 {
        return Err((meta.min_args, meta.max_args));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_has_core_ported_funcs() {
        for n in ["IF", "IFNULL", "ABS", "COALESCE", "ISNULL"] {
            let m = lookup(n).unwrap_or_else(|| panic!("missing {n}"));
            assert!(m.implemented, "{n}");
        }
        assert!(builtin_list().len() >= 20);
    }
}
