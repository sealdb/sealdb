//! TableReader DistSQL / Cop scheduling: build tipb CopTasks, execute locally
//! via KV scan, and optionally consume TiKV Coprocessor / BatchCop / MPP rows
//! when `SEALDB_USE_COP_RPC` / `SEALDB_USE_BATCH_COP` / `SEALDB_USE_MPP` is set.

use crate::table_reader::{ScannedRow, decode_scanned_rows};
use sealdb_errno::Result;
use sealdb_kv::{LockWait, RowLock, Transaction};
use sealdb_meta::TableInfo;
use sealdb_parser::ast::ExprNode;
use sealdb_parser::opcode::Op;
use sealdb_store::{
    ColumnInfo, CopTask, Expr as TipbExpr, FieldType as TipbFieldType, KeyRange, MppClient,
    SelectResponse, Selection, build_table_scan_tasks, decode_select_rows_typed, pd_endpoints,
};
use sealdb_tablecodec::{encode_int_handle, gen_table_record_prefix, next_prefix};
use sealdb_types::field_type::TYPE_NEW_DATE;
use sealdb_types::time::{TimeType, parse_datetime_lenient_with_truncation};
use sealdb_types::{
    Datum, MyDecimal, TYPE_BIT, TYPE_BLOB, TYPE_DATE, TYPE_DATETIME, TYPE_DOUBLE, TYPE_DURATION,
    TYPE_ENUM, TYPE_FLOAT, TYPE_INT24, TYPE_LONG, TYPE_LONG_BLOB, TYPE_LONG_LONG, TYPE_MEDIUM_BLOB,
    TYPE_NEW_DECIMAL, TYPE_SET, TYPE_SHORT, TYPE_STRING, TYPE_TIMESTAMP, TYPE_TINY, TYPE_TINY_BLOB,
    TYPE_VAR_STRING, TYPE_VARCHAR, TYPE_YEAR,
};
use sealdb_util::codec::{encode_float, encode_int, encode_uint, encode_value};

const EXPR_INT64: i32 = 1;
const EXPR_UINT64: i32 = 2;
const EXPR_FLOAT64: i32 = 4;
const EXPR_STRING: i32 = 5;
const EXPR_MYSQL_DECIMAL: i32 = 102;
const EXPR_MYSQL_DURATION: i32 = 103;
const EXPR_MYSQL_TIME: i32 = 107;
const EXPR_COLUMN_REF: i32 = 201;
const EXPR_SCALAR_FUNC: i32 = 10000;

const SIG_LT_INT: i32 = 100;
const SIG_LT_REAL: i32 = 101;
const SIG_LT_DECIMAL: i32 = 102;
const SIG_LT_STRING: i32 = 103;
const SIG_LT_TIME: i32 = 104;
const SIG_LT_DURATION: i32 = 105;
const SIG_LE_INT: i32 = 110;
const SIG_LE_REAL: i32 = 111;
const SIG_LE_DECIMAL: i32 = 112;
const SIG_LE_STRING: i32 = 113;
const SIG_LE_TIME: i32 = 114;
const SIG_LE_DURATION: i32 = 115;
const SIG_GT_INT: i32 = 120;
const SIG_GT_REAL: i32 = 121;
const SIG_GT_DECIMAL: i32 = 122;
const SIG_GT_STRING: i32 = 123;
const SIG_GT_TIME: i32 = 124;
const SIG_GT_DURATION: i32 = 125;
const SIG_GE_INT: i32 = 130;
const SIG_GE_REAL: i32 = 131;
const SIG_GE_DECIMAL: i32 = 132;
const SIG_GE_STRING: i32 = 133;
const SIG_GE_TIME: i32 = 134;
const SIG_GE_DURATION: i32 = 135;
const SIG_EQ_INT: i32 = 140;
const SIG_EQ_REAL: i32 = 141;
const SIG_EQ_DECIMAL: i32 = 142;
const SIG_EQ_STRING: i32 = 143;
const SIG_EQ_TIME: i32 = 144;
const SIG_EQ_DURATION: i32 = 145;
const SIG_NE_INT: i32 = 150;
const SIG_NE_REAL: i32 = 151;
const SIG_NE_DECIMAL: i32 = 152;
const SIG_NE_STRING: i32 = 153;
const SIG_NE_TIME: i32 = 154;
const SIG_NE_DURATION: i32 = 155;
const SIG_NULL_EQ_INT: i32 = 160;
const SIG_NULL_EQ_REAL: i32 = 161;
const SIG_NULL_EQ_DECIMAL: i32 = 162;
const SIG_NULL_EQ_STRING: i32 = 163;
const SIG_NULL_EQ_TIME: i32 = 164;
const SIG_NULL_EQ_DURATION: i32 = 165;
const SIG_LOGICAL_AND: i32 = 3101;
const SIG_LOGICAL_OR: i32 = 3102;
const SIG_UNARY_NOT_INT: i32 = 3104;
const SIG_DECIMAL_IS_NULL: i32 = 3111;
const SIG_DURATION_IS_NULL: i32 = 3112;
const SIG_REAL_IS_NULL: i32 = 3113;
const SIG_STRING_IS_NULL: i32 = 3114;
const SIG_TIME_IS_NULL: i32 = 3115;
const SIG_INT_IS_NULL: i32 = 3116;

#[derive(Clone, Copy, PartialEq, Eq)]
enum CmpFamily {
    Int,
    Uint,
    Real,
    Decimal,
    Time,
    Duration,
    /// Raw byte-order comparison (`binary` / `utf8mb4_0900_bin`).
    String,
    /// `utf8mb4_bin` (PAD SPACE): trailing spaces are ignored locally, so
    /// only a relaxed byte-wise superset is pushed and the row is rechecked by
    /// the caller's local filter.
    PaddedString,
}

fn collation_proto_id(name: &str) -> i32 {
    let lower = name.trim().to_ascii_lowercase();
    match lower.as_str() {
        "" | "binary" => 63,
        "utf8mb4_bin" => 46,
        "utf8mb4_general_ci" => 45,
        "utf8mb4_unicode_ci" => 224,
        "utf8mb4_0900_ai_ci" => 255,
        "utf8mb4_0900_bin" => 309,
        "ascii_bin" => 65,
        "latin1_bin" => 47,
        _ => 63,
    }
}

fn tipb_field_type(ft: &sealdb_types::FieldType) -> TipbFieldType {
    TipbFieldType {
        tp: i32::from(ft.tp),
        flag: ft.flag,
        flen: ft.flen,
        decimal: ft.decimal,
        collate: collation_proto_id(&ft.collate),
        charset: ft.charset.clone(),
        elems: ft.elems.clone().unwrap_or_default(),
    }
}

fn bool_field_type() -> TipbFieldType {
    TipbFieldType {
        tp: i32::from(TYPE_LONG_LONG),
        flag: 0,
        flen: 1,
        decimal: 0,
        collate: 63,
        charset: String::new(),
        elems: Vec::new(),
    }
}

fn scalar_expr(sig: i32, children: Vec<TipbExpr>) -> TipbExpr {
    TipbExpr {
        tp: EXPR_SCALAR_FUNC,
        val: Vec::new(),
        children,
        sig,
        field_type: Some(bool_field_type()),
    }
}

fn column_family(col: &sealdb_meta::model::ColumnInfo) -> Option<CmpFamily> {
    let ft = &col.field_type;
    match ft.tp {
        TYPE_TINY | TYPE_SHORT | TYPE_INT24 | TYPE_LONG | TYPE_LONG_LONG => {
            if ft.is_unsigned() {
                Some(CmpFamily::Uint)
            } else {
                Some(CmpFamily::Int)
            }
        }
        TYPE_DOUBLE => Some(CmpFamily::Real),
        TYPE_NEW_DECIMAL => Some(CmpFamily::Decimal),
        TYPE_DATE | TYPE_NEW_DATE | TYPE_DATETIME | TYPE_TIMESTAMP => Some(CmpFamily::Time),
        TYPE_DURATION => Some(CmpFamily::Duration),
        // Byte-order collations: raw `binary` bytes and NO PAD
        // `utf8mb4_0900_bin` compare losslessly. `utf8mb4_bin` is PAD SPACE
        // locally, so it uses a relaxed superset that the root Selection
        // rechecks. Case/accent-folding collations stay local because their
        // weight tables can drift from SealDB's.
        TYPE_STRING | TYPE_VARCHAR | TYPE_VAR_STRING | TYPE_BLOB | TYPE_TINY_BLOB
        | TYPE_MEDIUM_BLOB | TYPE_LONG_BLOB
            if ft.charset == "binary"
                || ft.collate == "binary"
                || (ft.charset == "utf8mb4"
                    && ft.collate.eq_ignore_ascii_case("utf8mb4_0900_bin")) =>
        {
            Some(CmpFamily::String)
        }
        TYPE_STRING | TYPE_VARCHAR | TYPE_VAR_STRING | TYPE_BLOB | TYPE_TINY_BLOB
        | TYPE_MEDIUM_BLOB | TYPE_LONG_BLOB
            if ft.charset == "utf8mb4" && ft.collate.eq_ignore_ascii_case("utf8mb4_bin") =>
        {
            Some(CmpFamily::PaddedString)
        }
        _ => None,
    }
}

fn resolve_column<'a>(
    info: &'a TableInfo,
    expr: &ExprNode,
) -> Option<(usize, &'a sealdb_meta::model::ColumnInfo, CmpFamily)> {
    let ExprNode::Column(col) = expr else {
        return None;
    };
    let (index, meta) = info
        .columns
        .iter()
        .enumerate()
        .find(|(_, c)| c.name.o().eq_ignore_ascii_case(&col.name))?;
    let family = column_family(meta)?;
    Some((index, meta, family))
}

fn encode_column_ref(index: usize, col: &sealdb_meta::model::ColumnInfo) -> TipbExpr {
    let mut val = Vec::with_capacity(8);
    encode_int(&mut val, index as i64);
    TipbExpr {
        tp: EXPR_COLUMN_REF,
        val,
        children: Vec::new(),
        sig: 0,
        field_type: Some(tipb_field_type(&col.field_type)),
    }
}

/// Extract a numeric literal, including a unary minus folded by the parser.
fn literal_datum(expr: &ExprNode) -> Option<Datum> {
    match expr {
        ExprNode::Value(v) => match &v.datum {
            Datum::Null => Some(Datum::Null),
            Datum::I64(_) | Datum::U64(_) | Datum::Bool(_) | Datum::F64(_) | Datum::Decimal(_) => {
                Some(v.datum.clone())
            }
            Datum::Bytes(_) => Some(v.datum.clone()),
            Datum::Time(_) => Some(v.datum.clone()),
            _ => None,
        },
        ExprNode::Unary(u) if u.op == Op::UnaryMinus => match literal_datum(&u.expr)? {
            Datum::I64(v) => v.checked_neg().map(Datum::I64),
            Datum::U64(v) => i64::try_from(v)
                .ok()
                .and_then(|v| v.checked_neg())
                .map(Datum::I64),
            Datum::Bool(v) => Some(Datum::I64(-i64::from(v))),
            Datum::F64(v) => Some(Datum::F64(-v)),
            Datum::Decimal(d) => Some(Datum::Decimal(d.negated())),
            _ => None,
        },
        _ => None,
    }
}

fn encode_constant(datum: &Datum, family: CmpFamily) -> Option<TipbExpr> {
    match family {
        CmpFamily::Int => {
            let v = match datum {
                Datum::I64(v) => *v,
                Datum::Bool(v) => i64::from(*v),
                Datum::U64(v) => i64::try_from(*v).ok()?,
                _ => return None,
            };
            let mut val = Vec::with_capacity(8);
            encode_int(&mut val, v);
            Some(TipbExpr {
                tp: EXPR_INT64,
                val,
                children: Vec::new(),
                sig: 0,
                field_type: Some(TipbFieldType {
                    tp: i32::from(TYPE_LONG_LONG),
                    flag: 0,
                    flen: 20,
                    decimal: 0,
                    collate: 63,
                    charset: String::new(),
                    elems: Vec::new(),
                }),
            })
        }
        CmpFamily::Uint => {
            let v: u64 = match datum {
                Datum::U64(v) => *v,
                Datum::I64(v) if *v >= 0 => *v as u64,
                Datum::Bool(v) => u64::from(*v),
                _ => return None,
            };
            let mut val = Vec::with_capacity(8);
            encode_uint(&mut val, v);
            Some(TipbExpr {
                tp: EXPR_UINT64,
                val,
                children: Vec::new(),
                sig: 0,
                field_type: Some(TipbFieldType {
                    tp: i32::from(TYPE_LONG_LONG),
                    flag: 32,
                    flen: 20,
                    decimal: 0,
                    collate: 63,
                    charset: String::new(),
                    elems: Vec::new(),
                }),
            })
        }
        CmpFamily::Real => {
            let v = match datum {
                Datum::F64(v) => *v,
                Datum::I64(v) => *v as f64,
                Datum::Bool(v) => f64::from(i32::from(*v)),
                Datum::U64(v) => *v as f64,
                _ => return None,
            };
            if v == 0.0 && v.is_sign_negative() {
                return None;
            }
            let mut val = Vec::with_capacity(8);
            encode_float(&mut val, v);
            Some(TipbExpr {
                tp: EXPR_FLOAT64,
                val,
                children: Vec::new(),
                sig: 0,
                field_type: Some(TipbFieldType {
                    tp: i32::from(TYPE_DOUBLE),
                    flag: 0,
                    flen: 22,
                    decimal: -1,
                    collate: 63,
                    charset: String::new(),
                    elems: Vec::new(),
                }),
            })
        }
        CmpFamily::Decimal => {
            let dec = match datum {
                Datum::Decimal(d) => d.clone(),
                Datum::I64(v) => MyDecimal::from_i64(*v),
                Datum::Bool(v) => MyDecimal::from_i64(i64::from(*v)),
                Datum::U64(v) => MyDecimal::parse(&v.to_string()).ok()?,
                _ => return None,
            };
            let scale = dec.frac_digits().max(0);
            let precision = (dec.integer_digits() + scale as usize).max(1);
            let mut val = Vec::new();
            encode_value(&mut val, &Datum::Decimal(dec));
            Some(TipbExpr {
                tp: EXPR_MYSQL_DECIMAL,
                val,
                children: Vec::new(),
                sig: 0,
                field_type: Some(TipbFieldType {
                    tp: i32::from(TYPE_NEW_DECIMAL),
                    flag: 0,
                    flen: precision as i32,
                    decimal: scale,
                    collate: 63,
                    charset: String::new(),
                    elems: Vec::new(),
                }),
            })
        }
        // Temporal and string constants carry the column's FieldType, so they
        // are built separately by `encode_time_literal` / `encode_string_literal`.
        CmpFamily::Time | CmpFamily::Duration | CmpFamily::String | CmpFamily::PaddedString => None,
    }
}

/// Encode raw string bytes with the column's charset/collation. Binary columns
/// keep the raw byte collation; non-binary collations require valid UTF-8 so
/// TiKV's collator can compare against the stored bytes losslessly.
fn string_constant_with(meta: &sealdb_meta::model::ColumnInfo, bytes: &[u8]) -> Option<TipbExpr> {
    let ft = &meta.field_type;
    let binary = ft.charset == "binary" || ft.collate == "binary";
    if !binary && std::str::from_utf8(bytes).is_err() {
        return None;
    }
    Some(TipbExpr {
        tp: EXPR_STRING,
        val: bytes.to_vec(),
        children: Vec::new(),
        sig: 0,
        field_type: Some(TipbFieldType {
            tp: i32::from(TYPE_VAR_STRING),
            flag: 0,
            flen: bytes.len() as i32,
            decimal: 0,
            collate: if binary {
                63
            } else {
                collation_proto_id(&ft.collate)
            },
            charset: if binary {
                "binary".to_string()
            } else {
                ft.charset.clone()
            },
            elems: Vec::new(),
        }),
    })
}

fn encode_string_literal(meta: &sealdb_meta::model::ColumnInfo, datum: &Datum) -> Option<TipbExpr> {
    let Datum::Bytes(bytes) = datum else {
        return None;
    };
    string_constant_with(meta, bytes)
}

fn flip_cmp(op: Op) -> Option<Op> {
    match op {
        Op::Lt => Some(Op::Gt),
        Op::Gt => Some(Op::Lt),
        Op::Le => Some(Op::Ge),
        Op::Ge => Some(Op::Le),
        Op::Eq | Op::Ne | Op::NullSafeEq => Some(op),
        _ => None,
    }
}

fn compare_sig(op: Op, family: CmpFamily) -> Option<i32> {
    let sig = match family {
        CmpFamily::Int | CmpFamily::Uint => match op {
            Op::Lt => SIG_LT_INT,
            Op::Le => SIG_LE_INT,
            Op::Gt => SIG_GT_INT,
            Op::Ge => SIG_GE_INT,
            Op::Eq => SIG_EQ_INT,
            Op::Ne => SIG_NE_INT,
            Op::NullSafeEq => SIG_NULL_EQ_INT,
            _ => return None,
        },
        CmpFamily::Real => match op {
            Op::Lt => SIG_LT_REAL,
            Op::Le => SIG_LE_REAL,
            Op::Gt => SIG_GT_REAL,
            Op::Ge => SIG_GE_REAL,
            Op::Eq => SIG_EQ_REAL,
            Op::Ne => SIG_NE_REAL,
            Op::NullSafeEq => SIG_NULL_EQ_REAL,
            _ => return None,
        },
        CmpFamily::Decimal => match op {
            Op::Lt => SIG_LT_DECIMAL,
            Op::Le => SIG_LE_DECIMAL,
            Op::Gt => SIG_GT_DECIMAL,
            Op::Ge => SIG_GE_DECIMAL,
            Op::Eq => SIG_EQ_DECIMAL,
            Op::Ne => SIG_NE_DECIMAL,
            Op::NullSafeEq => SIG_NULL_EQ_DECIMAL,
            _ => return None,
        },
        CmpFamily::Time => match op {
            Op::Lt => SIG_LT_TIME,
            Op::Le => SIG_LE_TIME,
            Op::Gt => SIG_GT_TIME,
            Op::Ge => SIG_GE_TIME,
            Op::Eq => SIG_EQ_TIME,
            Op::Ne => SIG_NE_TIME,
            Op::NullSafeEq => SIG_NULL_EQ_TIME,
            _ => return None,
        },
        CmpFamily::Duration => match op {
            Op::Lt => SIG_LT_DURATION,
            Op::Le => SIG_LE_DURATION,
            Op::Gt => SIG_GT_DURATION,
            Op::Ge => SIG_GE_DURATION,
            Op::Eq => SIG_EQ_DURATION,
            Op::Ne => SIG_NE_DURATION,
            Op::NullSafeEq => SIG_NULL_EQ_DURATION,
            _ => return None,
        },
        CmpFamily::String | CmpFamily::PaddedString => match op {
            Op::Lt => SIG_LT_STRING,
            Op::Le => SIG_LE_STRING,
            Op::Gt => SIG_GT_STRING,
            Op::Ge => SIG_GE_STRING,
            Op::Eq => SIG_EQ_STRING,
            Op::Ne => SIG_NE_STRING,
            Op::NullSafeEq => SIG_NULL_EQ_STRING,
            _ => return None,
        },
    };
    Some(sig)
}

/// Coerce a DATE/DATETIME/TIMESTAMP literal to a `Time` and encode it as a tipb
/// `MysqlTime` constant. Only unambiguous, whitespace/date-separator text is
/// pushed so TiKV's parse matches the local comparison. TIMESTAMP literals are
/// converted from the session wall clock to UTC (TiKV stores TIMESTAMP in UTC);
/// ambiguous DST wall clocks stay on the local path.
fn encode_time_literal(meta: &sealdb_meta::model::ColumnInfo, datum: &Datum) -> Option<TipbExpr> {
    let ft = &meta.field_type;
    let is_date = matches!(ft.tp, TYPE_DATE | TYPE_NEW_DATE);
    let is_timestamp = ft.tp == TYPE_TIMESTAMP;
    let mut time = match datum {
        Datum::Time(t) if t.tp != TimeType::Time => *t,
        Datum::Bytes(bytes) => {
            let text = std::str::from_utf8(bytes).ok()?;
            let trimmed = text.trim();
            if trimmed.is_empty()
                || !trimmed
                    .bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'-' | b'.' | b':' | b' ' | b'T'))
            {
                return None;
            }
            let (parsed, truncated) = parse_datetime_lenient_with_truncation(trimmed).ok()?;
            if truncated {
                return None;
            }
            let mut t = parsed;
            if is_date {
                if t.hour != 0 || t.minute != 0 || t.second != 0 || t.micro != 0 {
                    return None;
                }
                t.tp = TimeType::Date;
            } else {
                t.tp = TimeType::Datetime;
            }
            t
        }
        _ => return None,
    };
    if is_date && (time.hour != 0 || time.minute != 0 || time.second != 0 || time.micro != 0) {
        return None;
    }
    if is_timestamp && time.tp != TimeType::Timestamp {
        time = sealdb_expression::session_local_to_utc_unambiguous(time)?;
        time.tp = TimeType::Timestamp;
    }
    let fsp = ft.decimal.clamp(0, 6) as u32;
    if time.micro % 10u32.pow(6 - fsp) != 0 {
        return None;
    }
    let mut val = Vec::with_capacity(8);
    encode_uint(&mut val, time.to_packed_u64());
    Some(TipbExpr {
        tp: EXPR_MYSQL_TIME,
        val,
        children: Vec::new(),
        sig: 0,
        field_type: Some(tipb_field_type(ft)),
    })
}

/// Coerce a TIME literal to a `Duration` and encode it as a tipb
/// `MysqlDuration` constant. Planner constant folding already turns a TIME
/// column comparison into a `Datum::Time` (`TimeType::Time`); plain clock
/// strings are accepted for direct callers.
fn encode_duration_literal(
    meta: &sealdb_meta::model::ColumnInfo,
    datum: &Datum,
) -> Option<TipbExpr> {
    let time = match datum {
        Datum::Time(t) if t.tp == TimeType::Time => *t,
        Datum::Bytes(bytes) => {
            let text = std::str::from_utf8(bytes).ok()?;
            sealdb_types::parse_duration_string(text)?
        }
        _ => return None,
    };
    let ft = &meta.field_type;
    let mut val = Vec::with_capacity(8);
    encode_int(&mut val, time.to_duration_nanos());
    Some(TipbExpr {
        tp: EXPR_MYSQL_DURATION,
        val,
        children: Vec::new(),
        sig: 0,
        field_type: Some(tipb_field_type(ft)),
    })
}

fn encode_col_lit_cmp(
    info: &TableInfo,
    col_expr: &ExprNode,
    lit_expr: &ExprNode,
    op: Op,
) -> Option<TipbExpr> {
    let (index, meta, family) = resolve_column(info, col_expr)?;
    if family == CmpFamily::PaddedString {
        // Needs the relaxed superset encoder below so PAD SPACE rows are not
        // dropped before the root Selection rechecks them.
        return None;
    }
    let datum = literal_datum(lit_expr)?;
    let sig = compare_sig(op, family)?;
    let constant = match family {
        CmpFamily::Time => encode_time_literal(meta, &datum)?,
        CmpFamily::Duration => encode_duration_literal(meta, &datum)?,
        CmpFamily::String => encode_string_literal(meta, &datum)?,
        _ => encode_constant(&datum, family)?,
    };
    Some(scalar_expr(
        sig,
        vec![encode_column_ref(index, meta), constant],
    ))
}

fn negate_expr(expr: TipbExpr) -> TipbExpr {
    scalar_expr(SIG_UNARY_NOT_INT, vec![expr])
}

fn encode_push_expr(info: &TableInfo, expr: &ExprNode) -> Option<TipbExpr> {
    match expr {
        ExprNode::Binary(b) => match b.op {
            Op::LogicAnd | Op::LogicOr => {
                let left = encode_push_expr(info, &b.left)?;
                let right = encode_push_expr(info, &b.right)?;
                let sig = if b.op == Op::LogicAnd {
                    SIG_LOGICAL_AND
                } else {
                    SIG_LOGICAL_OR
                };
                Some(scalar_expr(sig, vec![left, right]))
            }
            Op::Eq | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge | Op::NullSafeEq => {
                if let Some(e) = encode_col_lit_cmp(info, &b.left, &b.right, b.op) {
                    return Some(e);
                }
                let flipped = flip_cmp(b.op)?;
                encode_col_lit_cmp(info, &b.right, &b.left, flipped)
            }
            _ => None,
        },
        ExprNode::Unary(u) if matches!(u.op, Op::Not | Op::Not2) => {
            Some(negate_expr(encode_push_expr(info, &u.expr)?))
        }
        ExprNode::IsNull(i) => {
            let (index, meta, family) = resolve_column(info, &i.expr)?;
            let sig = match family {
                CmpFamily::Int | CmpFamily::Uint => SIG_INT_IS_NULL,
                CmpFamily::Real => SIG_REAL_IS_NULL,
                CmpFamily::Decimal => SIG_DECIMAL_IS_NULL,
                CmpFamily::Time => SIG_TIME_IS_NULL,
                CmpFamily::Duration => SIG_DURATION_IS_NULL,
                CmpFamily::String | CmpFamily::PaddedString => SIG_STRING_IS_NULL,
            };
            let inner = scalar_expr(sig, vec![encode_column_ref(index, meta)]);
            Some(if i.not { negate_expr(inner) } else { inner })
        }
        ExprNode::Between(b) => {
            let ge = encode_col_lit_cmp(info, &b.expr, &b.low, Op::Ge)?;
            let le = encode_col_lit_cmp(info, &b.expr, &b.high, Op::Le)?;
            let both = scalar_expr(SIG_LOGICAL_AND, vec![ge, le]);
            Some(if b.not { negate_expr(both) } else { both })
        }
        ExprNode::InList(i) if !i.list.is_empty() => {
            let mut acc: Option<TipbExpr> = None;
            for item in &i.list {
                let eq = encode_col_lit_cmp(info, &i.expr, item, Op::Eq)?;
                acc = Some(match acc {
                    Some(prev) => scalar_expr(SIG_LOGICAL_OR, vec![prev, eq]),
                    None => eq,
                });
            }
            let acc = acc?;
            Some(if i.not { negate_expr(acc) } else { acc })
        }
        _ => None,
    }
}

/// A pushed expression plus whether it equals the local predicate exactly.
struct PushedExpr {
    expr: TipbExpr,
    exact: bool,
}

/// A selection pushed to TiKV together with whether TiKV's filtering is exact.
/// When `exact` is false the predicate is a superset and the caller must keep
/// the local row filter (and must not push a `Limit` alongside it).
pub(crate) struct PushedSelection {
    pub selection: Selection,
    pub exact: bool,
}

fn negate_compare_op(op: Op) -> Option<Op> {
    match op {
        Op::Lt => Some(Op::Ge),
        Op::Le => Some(Op::Gt),
        Op::Gt => Some(Op::Le),
        Op::Ge => Some(Op::Lt),
        Op::Eq => Some(Op::Ne),
        Op::Ne => Some(Op::Eq),
        _ => None,
    }
}

fn string_cmp_constant(
    meta: &sealdb_meta::model::ColumnInfo,
    index: usize,
    op: Op,
    bytes: &[u8],
) -> Option<TipbExpr> {
    let sig = compare_sig(op, CmpFamily::PaddedString)?;
    let col = encode_column_ref(index, meta);
    let constant = string_constant_with(meta, bytes)?;
    Some(scalar_expr(sig, vec![col, constant]))
}

/// Relaxed byte-wise predicate for a PAD SPACE `utf8mb4_bin` comparison.
///
/// Locally `col op lit` compares after stripping trailing ASCII spaces. TiKV's
/// pushed comparator compares raw bytes, so the literal is trimmed and the
/// bound is widened where needed so no locally matching row is dropped; the
/// root `Selection` rechecks the original predicate.
fn encode_padded_string_cmp(
    meta: &sealdb_meta::model::ColumnInfo,
    index: usize,
    datum: &Datum,
    op: Op,
) -> Option<TipbExpr> {
    let Datum::Bytes(raw) = datum else {
        return None;
    };
    let mut lit = raw.clone();
    while lit.last() == Some(&b' ') {
        lit.pop();
    }
    if std::str::from_utf8(&lit).is_err() || lit.iter().any(|b| *b < 0x20) {
        return None;
    }
    let upper = |lit: &[u8]| {
        let mut bound = lit.to_vec();
        bound.push(0x7f);
        bound
    };
    match op {
        Op::Eq | Op::NullSafeEq => {
            let ge = string_cmp_constant(meta, index, Op::Ge, &lit)?;
            let le = string_cmp_constant(meta, index, Op::Le, &upper(&lit))?;
            Some(scalar_expr(SIG_LOGICAL_AND, vec![ge, le]))
        }
        Op::Ne => string_cmp_constant(meta, index, Op::Ne, &lit),
        Op::Lt => string_cmp_constant(meta, index, Op::Lt, &lit),
        Op::Le => string_cmp_constant(meta, index, Op::Le, &upper(&lit)),
        Op::Gt => string_cmp_constant(meta, index, Op::Gt, &lit),
        Op::Ge => string_cmp_constant(meta, index, Op::Ge, &lit),
        _ => None,
    }
}

fn encode_approx_col_lit(
    info: &TableInfo,
    col_expr: &ExprNode,
    lit_expr: &ExprNode,
    op: Op,
    negated: bool,
) -> Option<PushedExpr> {
    let (index, meta, family) = resolve_column(info, col_expr)?;
    let datum = literal_datum(lit_expr)?;
    if family == CmpFamily::PaddedString {
        let effective = if negated { negate_compare_op(op)? } else { op };
        let expr = encode_padded_string_cmp(meta, index, &datum, effective)?;
        return Some(PushedExpr { expr, exact: false });
    }
    let expr = encode_col_lit_cmp(info, col_expr, lit_expr, op)?;
    let expr = if negated { negate_expr(expr) } else { expr };
    Some(PushedExpr { expr, exact: true })
}

/// Superset encoder used when the exact encoder cannot represent a predicate
/// (e.g. a PAD SPACE `utf8mb4_bin` comparison). Boolean structure is inverted
/// with De Morgan's laws when `negated`, so every emitted predicate is implied
/// by the local predicate.
fn encode_approx_expr(info: &TableInfo, expr: &ExprNode, negated: bool) -> Option<PushedExpr> {
    match expr {
        ExprNode::Unary(u) if matches!(u.op, Op::Not | Op::Not2) => {
            encode_approx_expr(info, &u.expr, !negated)
        }
        ExprNode::Binary(b) => match b.op {
            Op::LogicAnd | Op::LogicOr => {
                let left = encode_approx_expr(info, &b.left, negated)?;
                let right = encode_approx_expr(info, &b.right, negated)?;
                let is_and = (b.op == Op::LogicAnd) ^ negated;
                let sig = if is_and {
                    SIG_LOGICAL_AND
                } else {
                    SIG_LOGICAL_OR
                };
                Some(PushedExpr {
                    expr: scalar_expr(sig, vec![left.expr, right.expr]),
                    exact: left.exact && right.exact,
                })
            }
            Op::Eq | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge | Op::NullSafeEq => {
                if let Some(p) = encode_approx_col_lit(info, &b.left, &b.right, b.op, negated) {
                    return Some(p);
                }
                let flipped = flip_cmp(b.op)?;
                encode_approx_col_lit(info, &b.right, &b.left, flipped, negated)
            }
            _ => None,
        },
        ExprNode::IsNull(i) => {
            let (index, meta, family) = resolve_column(info, &i.expr)?;
            let sig = match family {
                CmpFamily::Int | CmpFamily::Uint => SIG_INT_IS_NULL,
                CmpFamily::Real => SIG_REAL_IS_NULL,
                CmpFamily::Decimal => SIG_DECIMAL_IS_NULL,
                CmpFamily::Time => SIG_TIME_IS_NULL,
                CmpFamily::Duration => SIG_DURATION_IS_NULL,
                CmpFamily::String | CmpFamily::PaddedString => SIG_STRING_IS_NULL,
            };
            let inner = scalar_expr(sig, vec![encode_column_ref(index, meta)]);
            let expr = if i.not ^ negated {
                negate_expr(inner)
            } else {
                inner
            };
            Some(PushedExpr { expr, exact: true })
        }
        ExprNode::Between(b) => {
            let negated_between = negated ^ b.not;
            let (low_op, high_op, sig) = if negated_between {
                (Op::Lt, Op::Gt, SIG_LOGICAL_OR)
            } else {
                (Op::Ge, Op::Le, SIG_LOGICAL_AND)
            };
            let low = encode_approx_col_lit(info, &b.expr, &b.low, low_op, false)?;
            let high = encode_approx_col_lit(info, &b.expr, &b.high, high_op, false)?;
            Some(PushedExpr {
                expr: scalar_expr(sig, vec![low.expr, high.expr]),
                exact: low.exact && high.exact,
            })
        }
        ExprNode::InList(i) if !i.list.is_empty() => {
            let negated_in = negated ^ i.not;
            let (op, sig) = if negated_in {
                (Op::Ne, SIG_LOGICAL_AND)
            } else {
                (Op::Eq, SIG_LOGICAL_OR)
            };
            let mut acc: Option<PushedExpr> = None;
            for item in &i.list {
                let item_pushed = encode_approx_col_lit(info, &i.expr, item, op, false)?;
                acc = Some(match acc {
                    None => item_pushed,
                    Some(prev) => PushedExpr {
                        expr: scalar_expr(sig, vec![prev.expr, item_pushed.expr]),
                        exact: prev.exact && item_pushed.exact,
                    },
                });
            }
            acc
        }
        _ => None,
    }
}

/// Encode a pushed selection predicate into a tipb `Selection`, preferring an
/// exact encoding and falling back to a superset encoding for PAD SPACE
/// `utf8mb4_bin` comparisons.
pub(crate) fn encode_pushed_selection(
    info: &TableInfo,
    filter: &ExprNode,
) -> Option<PushedSelection> {
    if let Some(expr) = encode_push_expr(info, filter) {
        return Some(PushedSelection {
            selection: Selection {
                conditions: vec![expr],
            },
            exact: true,
        });
    }
    let pushed = encode_approx_expr(info, filter, false)?;
    Some(PushedSelection {
        selection: Selection {
            conditions: vec![pushed.expr],
        },
        exact: pushed.exact,
    })
}

/// Encode a pushed selection predicate into a tipb `Selection` when every
/// node maps to TiKV scalar functions (exact or relaxed superset).
#[cfg(test)]
fn encode_selection(info: &TableInfo, filter: &ExprNode) -> Option<Selection> {
    encode_pushed_selection(info, filter).map(|pushed| pushed.selection)
}

/// Build Region-split TableScan CopTasks for a physical table id.
pub(crate) fn build_table_cop_tasks(
    info: &TableInfo,
    physical_id: i64,
    start_ts: u64,
    selection: Option<Selection>,
    limit: Option<u64>,
) -> Result<Vec<CopTask>> {
    let prefix = gen_table_record_prefix(physical_id);
    // TiKV's TableScan requires record-key bounds: the bare `_r` prefix is
    // treated as an invalid handle bound and silently yields no rows. Use
    // EncodeInt(MinInt64) (8 zero bytes) as the inclusive lower bound, matching
    // TiDB's `ranger.FullIntRange` -> `TableRangesToKVRanges`.
    let mut start = prefix.as_bytes().to_vec();
    start.extend_from_slice(&encode_int_handle(i64::MIN));
    let end = next_prefix(prefix.as_bytes());
    let handle_id = info.handle_column().map(|c| c.id);
    let columns: Vec<ColumnInfo> = info
        .columns
        .iter()
        .map(|c| ColumnInfo {
            column_id: c.id,
            tp: i32::from(c.field_type.tp),
            collation: collation_proto_id(&c.field_type.collate),
            columnlen: c.field_type.flen,
            decimal: c.field_type.decimal,
            flag: c.field_type.flag as i32,
            elems: c.field_type.elems.clone().unwrap_or_default(),
            pk_handle: info.pk_is_handle && handle_id == Some(c.id),
        })
        .collect();
    let offsets: Vec<i64> = (0..columns.len() as i64).collect();
    build_table_scan_tasks(
        &pd_endpoints(),
        start_ts,
        physical_id,
        &columns,
        &offsets,
        &start,
        &end,
        selection,
        limit,
    )
}

/// Run CopTasks as local KV scans (MemStorage and TiKV txn buffer path).
///
/// `filter` is the coprocessor selection pushed into this scan. TiDB acquires
/// `FOR UPDATE` / `FOR SHARE` locks in `SelectLockExec`, i.e. *above* the
/// Selection, so only rows that pass the filter may be locked — a range scan
/// must not lock rows the query never returns.
#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_cop_tasks_locally(
    txn: &mut dyn Transaction,
    info: &TableInfo,
    physical_id: i64,
    tasks: &[CopTask],
    lock: RowLock,
    wait: LockWait,
    filter: Option<&sealdb_parser::ast::ExprNode>,
) -> Result<Vec<ScannedRow>> {
    if lock != RowLock::None
        && let Some(filter) = filter
    {
        let schema: Vec<String> = info
            .columns
            .iter()
            .map(|c| {
                if c.hidden {
                    format!("\u{1}{}", c.name.o())
                } else {
                    c.name.o().to_string()
                }
            })
            .collect();
        let mut out = Vec::new();
        for task in tasks {
            for range in &task.ranges {
                let pairs = txn.scan(&range.start, &range.end)?;
                let decoded = decode_scanned_rows(pairs.clone(), info, physical_id)?;
                for (idx, row) in decoded.into_iter().enumerate() {
                    if !sealdb_expression::eval_filter(filter, &schema, &row.values)? {
                        continue;
                    }
                    // Lock after the Selection; `SkipLocked` / `Nowait` decide
                    // whether a conflicting row is dropped or errors.
                    if txn.get_locked(&pairs[idx].0, lock, wait)?.is_some() {
                        out.push(row);
                    }
                }
            }
        }
        return Ok(out);
    }
    let mut rows = Vec::new();
    for task in tasks {
        for range in &task.ranges {
            let pairs = txn.scan_locked(&range.start, &range.end, lock, wait)?;
            rows.extend(decode_scanned_rows(pairs, info, physical_id)?);
        }
    }
    Ok(rows)
}

fn env_flag(name: &str) -> bool {
    std::env::var(name)
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// Whether to use TiKV Coprocessor RPC results (TypeDefault decode).
pub(crate) fn cop_rpc_enabled() -> bool {
    env_flag("SEALDB_USE_COP_RPC")
}

/// Whether to prefer TiFlash BatchCoprocessor stream.
pub(crate) fn batch_cop_enabled() -> bool {
    env_flag("SEALDB_USE_BATCH_COP")
}

/// Whether to prefer TiFlash MPP Dispatch + Establish gather.
pub(crate) fn mpp_enabled() -> bool {
    env_flag("SEALDB_USE_MPP")
}

fn flatten_task_ranges(tasks: &[CopTask]) -> Vec<KeyRange> {
    tasks
        .iter()
        .flat_map(|t| t.ranges.iter().cloned())
        .collect()
}

fn first_dag_payload(tasks: &[CopTask]) -> Option<(Vec<u8>, u64)> {
    tasks.first().map(|t| (t.data.clone(), t.start_ts))
}

fn rows_from_select_response(
    resp: SelectResponse,
    info: &TableInfo,
    physical_id: i64,
) -> Option<Vec<ScannedRow>> {
    let col_tps: Vec<sealdb_types::FieldType> =
        info.columns.iter().map(|c| c.field_type.clone()).collect();
    let col_count = col_tps.len();
    let decoded = match decode_select_rows_typed(&resp, &col_tps) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("sealdb tipb decode: {err}; falling back to local scan");
            return None;
        }
    };
    let mut rows = Vec::with_capacity(decoded.len());
    for (i, values) in decoded.into_iter().enumerate() {
        rows.push(ScannedRow {
            handle: (i as i64) + 1,
            physical_id,
            values: pad_row(values, col_count),
        });
    }
    Some(rows)
}

fn try_mpp_or_batch(
    info: &TableInfo,
    physical_id: i64,
    tasks: &[CopTask],
) -> Option<Vec<ScannedRow>> {
    if tasks.is_empty() {
        return Some(Vec::new());
    }
    let pd = pd_endpoints();
    if pd.is_empty() {
        return None;
    }
    let (data, start_ts) = first_dag_payload(tasks)?;
    let ranges = flatten_task_ranges(tasks);
    let client = MppClient::new(pd);
    let resp = if mpp_enabled() {
        match client.execute_mpp_gather_blocking(&ranges, data, start_ts, 1) {
            Ok(r) => r,
            Err(err) => {
                eprintln!("sealdb mpp gather: {err}; falling back");
                return None;
            }
        }
    } else if batch_cop_enabled() {
        match client.dispatch_stream_blocking(&ranges, data, start_ts) {
            Ok(r) => r,
            Err(err) => {
                eprintln!("sealdb batch cop: {err}; falling back");
                return None;
            }
        }
    } else {
        return None;
    };
    rows_from_select_response(resp, info, physical_id)
}

/// Column types whose TypeDefault payload decodes losslessly in SealDB.
///
/// JSON still takes the local KV scan path until SealDB's stored row layout
/// (canonical JSON text) matches TiDB's BinaryJSON rowcodec byte-for-byte.
fn remote_table_scan_type_supported(tp: u8) -> bool {
    matches!(
        tp,
        TYPE_TINY
            | TYPE_SHORT
            | TYPE_INT24
            | TYPE_LONG
            | TYPE_LONG_LONG
            | TYPE_FLOAT
            | TYPE_DOUBLE
            | TYPE_NEW_DECIMAL
            | TYPE_YEAR
            | TYPE_DATE
            | TYPE_NEW_DATE
            | TYPE_DATETIME
            | TYPE_TIMESTAMP
            | TYPE_VARCHAR
            | TYPE_VAR_STRING
            | TYPE_STRING
            | TYPE_ENUM
            | TYPE_SET
            | TYPE_BIT
            | TYPE_DURATION
            | TYPE_BLOB
            | TYPE_TINY_BLOB
            | TYPE_MEDIUM_BLOB
            | TYPE_LONG_BLOB
    )
}

/// Try remote Cop / BatchCop / MPP + tipb TypeDefault decode; `None` → local KV.
pub(crate) fn try_execute_cop_tasks_remote(
    info: &TableInfo,
    physical_id: i64,
    tasks: &[CopTask],
) -> Option<Vec<ScannedRow>> {
    if !info
        .columns
        .iter()
        .all(|c| remote_table_scan_type_supported(c.field_type.tp))
    {
        return None;
    }
    // Prefer MPP / BatchCop when requested; fall through to Cop RPC on failure.
    if (mpp_enabled() || batch_cop_enabled())
        && let Some(rows) = try_mpp_or_batch(info, physical_id, tasks)
    {
        return Some(rows);
    }
    if !cop_rpc_enabled() {
        return None;
    }
    let pd = pd_endpoints();
    if pd.is_empty() {
        return None;
    }
    let col_tps: Vec<sealdb_types::FieldType> =
        info.columns.iter().map(|c| c.field_type.clone()).collect();
    let col_count = col_tps.len();
    let mut rows = Vec::new();
    for task in tasks {
        let resp = match sealdb_store::execute_cop_task_blocking(&pd, task) {
            Ok(r) => r,
            Err(err) => {
                eprintln!("sealdb cop rpc: {err}; falling back to local scan");
                return None;
            }
        };
        let decoded = match decode_select_rows_typed(&resp, &col_tps) {
            Ok(r) => r,
            Err(err) => {
                eprintln!("sealdb tipb decode: {err}; falling back to local scan");
                return None;
            }
        };
        for (i, values) in decoded.into_iter().enumerate() {
            rows.push(ScannedRow {
                handle: (i as i64) + 1,
                physical_id,
                values: pad_row(values, col_count),
            });
        }
    }
    Some(rows)
}

fn pad_row(mut values: Vec<Datum>, col_count: usize) -> Vec<Datum> {
    if values.len() < col_count {
        values.resize(col_count, Datum::Null);
    } else if values.len() > col_count {
        values.truncate(col_count);
    }
    values
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_remote_flags_default_off() {
        // Do not assert absolute env; only that helpers are callable.
        let _ = cop_rpc_enabled();
        let _ = batch_cop_enabled();
        let _ = mpp_enabled();
    }

    fn test_table() -> TableInfo {
        use sealdb_meta::model::{ColumnInfo as MetaColumnInfo, TableInfo as MetaTableInfo};
        MetaTableInfo::new(
            1,
            "t",
            vec![
                MetaColumnInfo::new(1, 0, "id", sealdb_types::FieldType::new_longlong()),
                MetaColumnInfo::new(2, 1, "amount", sealdb_types::FieldType::new_newdecimal()),
                MetaColumnInfo::new(3, 2, "name", sealdb_types::FieldType::new_string()),
                MetaColumnInfo::new(
                    4,
                    3,
                    "dt",
                    sealdb_types::FieldType {
                        tp: TYPE_DATETIME,
                        ..Default::default()
                    },
                ),
            ],
        )
    }

    fn col(name: &str) -> ExprNode {
        ExprNode::Column(sealdb_parser::ast::expressions::ColumnNameExpr {
            schema: None,
            table: None,
            name: name.to_string(),
        })
    }

    fn lit(datum: Datum) -> ExprNode {
        ExprNode::Value(sealdb_parser::ast::expressions::ValueExpr { datum })
    }

    fn binary(op: Op, left: ExprNode, right: ExprNode) -> ExprNode {
        ExprNode::Binary(sealdb_parser::ast::expressions::BinaryOpExpr {
            op,
            left: Box::new(left),
            right: Box::new(right),
            single_cnf_item: false,
        })
    }

    #[test]
    fn test_encode_selection_int_and_decimal() {
        let info = test_table();
        let filter = binary(
            Op::LogicAnd,
            binary(Op::Ge, col("id"), lit(Datum::I64(10))),
            binary(
                Op::Lt,
                col("amount"),
                lit(Datum::Decimal(MyDecimal::parse("12.50").unwrap())),
            ),
        );
        let sel = encode_selection(&info, &filter).expect("pushable predicate");
        assert_eq!(sel.conditions.len(), 1);
        let root = &sel.conditions[0];
        assert_eq!(root.tp, EXPR_SCALAR_FUNC);
        assert_eq!(root.sig, SIG_LOGICAL_AND);
        assert_eq!(root.children.len(), 2);
        assert_eq!(root.children[0].sig, SIG_GE_INT);
        assert_eq!(root.children[0].children[0].tp, EXPR_COLUMN_REF);
        assert_eq!(root.children[0].children[1].tp, EXPR_INT64);
        assert_eq!(root.children[1].sig, SIG_LT_DECIMAL);
        assert_eq!(root.children[1].children[0].tp, EXPR_COLUMN_REF);
        assert_eq!(root.children[1].children[1].tp, EXPR_MYSQL_DECIMAL);
    }

    #[test]
    fn test_encode_selection_utf8mb4_bin_string() {
        let mut info = test_table();
        info.columns[2].field_type.charset = "utf8mb4".into();
        info.columns[2].field_type.collate = "utf8mb4_bin".into();
        let filter = binary(Op::Eq, col("name"), lit(Datum::Bytes(b"a  ".to_vec())));
        let pushed = encode_pushed_selection(&info, &filter).expect("utf8mb4_bin string predicate");
        assert!(!pushed.exact, "PAD SPACE predicate is a relaxed superset");
        let root = &pushed.selection.conditions[0];
        assert_eq!(root.sig, SIG_LOGICAL_AND);
        assert_eq!(root.children[0].sig, SIG_GE_STRING);
        assert_eq!(root.children[0].children[0].tp, EXPR_COLUMN_REF);
        assert_eq!(root.children[0].children[1].tp, EXPR_STRING);
        assert_eq!(root.children[0].children[1].val, b"a".to_vec());
        assert_eq!(root.children[1].sig, SIG_LE_STRING);
        assert_eq!(root.children[1].children[1].val, b"a\x7f".to_vec());
        let ft = root.children[0].children[1].field_type.as_ref().unwrap();
        assert_eq!(ft.collate, 46);
        assert_eq!(ft.charset, "utf8mb4");

        let invalid_utf8 = binary(Op::Eq, col("name"), lit(Datum::Bytes(vec![0xff, 0xfe])));
        assert!(encode_selection(&info, &invalid_utf8).is_none());
        let control = binary(Op::Eq, col("name"), lit(Datum::Bytes(b"a\x01".to_vec())));
        assert!(encode_selection(&info, &control).is_none());
    }

    #[test]
    fn test_encode_selection_padded_string_ops() {
        let mut info = test_table();
        info.columns[2].field_type.charset = "utf8mb4".into();
        info.columns[2].field_type.collate = "utf8mb4_bin".into();
        let lit_abc = || lit(Datum::Bytes(b"abc".to_vec()));

        let not_eq = ExprNode::Unary(sealdb_parser::ast::expressions::UnaryOpExpr {
            op: Op::Not,
            expr: Box::new(binary(Op::Eq, col("name"), lit_abc())),
        });
        let pushed = encode_pushed_selection(&info, &not_eq).expect("negated equality");
        assert!(!pushed.exact);
        assert_eq!(pushed.selection.conditions[0].sig, SIG_NE_STRING);

        let not_between = ExprNode::Between(sealdb_parser::ast::expressions::BetweenExpr {
            expr: Box::new(col("name")),
            not: true,
            low: Box::new(lit(Datum::Bytes(b"abc".to_vec()))),
            high: Box::new(lit(Datum::Bytes(b"abd".to_vec()))),
        });
        let pushed = encode_pushed_selection(&info, &not_between).expect("not between");
        assert!(!pushed.exact);
        let root = &pushed.selection.conditions[0];
        assert_eq!(root.sig, SIG_LOGICAL_OR);
        assert_eq!(root.children[0].sig, SIG_LT_STRING);
        assert_eq!(root.children[1].sig, SIG_GT_STRING);

        let not_in = ExprNode::InList(sealdb_parser::ast::expressions::InListExpr {
            expr: Box::new(col("name")),
            not: true,
            list: vec![
                lit(Datum::Bytes(b"abc".to_vec())),
                lit(Datum::Bytes(b"abd".to_vec())),
            ],
        });
        let pushed = encode_pushed_selection(&info, &not_in).expect("not in");
        assert!(!pushed.exact);
        let root = &pushed.selection.conditions[0];
        assert_eq!(root.sig, SIG_LOGICAL_AND);
        assert_eq!(root.children[0].sig, SIG_NE_STRING);
        assert_eq!(root.children[1].sig, SIG_NE_STRING);

        // NO PAD `utf8mb4_0900_bin` stays exact.
        let mut no_pad = info.clone();
        no_pad.columns[2].field_type.collate = "utf8mb4_0900_bin".into();
        let eq = binary(Op::Eq, col("name"), lit_abc());
        let pushed = encode_pushed_selection(&no_pad, &eq).expect("0900_bin equality");
        assert!(pushed.exact);
        let root = &pushed.selection.conditions[0];
        assert_eq!(root.sig, SIG_EQ_STRING);
        assert_eq!(root.children[1].field_type.as_ref().unwrap().collate, 309);
    }

    #[test]
    fn test_encode_selection_skips_case_insensitive_string() {
        let mut info = test_table();
        info.columns[2].field_type.charset = "utf8mb4".into();
        info.columns[2].field_type.collate = "utf8mb4_general_ci".into();
        let filter = binary(Op::Eq, col("name"), lit(Datum::Bytes(b"a".to_vec())));
        assert!(encode_selection(&info, &filter).is_none());
    }

    #[test]
    fn test_encode_selection_unsigned_int() {
        let mut unsigned_info = test_table();
        unsigned_info.columns[0].field_type.unsigned = true;
        let filter = binary(Op::Gt, col("id"), lit(Datum::U64(u64::MAX - 1)));
        let sel = encode_selection(&unsigned_info, &filter).expect("unsigned predicate");
        let root = &sel.conditions[0];
        assert_eq!(root.sig, SIG_GT_INT);
        assert_eq!(root.children[1].tp, EXPR_UINT64);
        assert_eq!(root.children[1].field_type.as_ref().unwrap().flag, 32);
        let mut expected = Vec::new();
        encode_uint(&mut expected, u64::MAX - 1);
        assert_eq!(root.children[1].val, expected);

        // A negative literal against an unsigned column stays local.
        let negative = binary(Op::Lt, col("id"), lit(Datum::I64(-1)));
        assert!(encode_selection(&unsigned_info, &negative).is_none());
    }

    #[test]
    fn test_encode_selection_datetime() {
        let info = test_table();
        let filter = binary(
            Op::Le,
            col("dt"),
            lit(Datum::Bytes(b"2020-01-15 12:30:00".to_vec())),
        );
        let sel = encode_selection(&info, &filter).expect("datetime predicate");
        let root = &sel.conditions[0];
        assert_eq!(root.sig, SIG_LE_TIME);
        assert_eq!(root.children[0].tp, EXPR_COLUMN_REF);
        assert_eq!(root.children[1].tp, EXPR_MYSQL_TIME);
        let t = sealdb_types::Time::new(2020, 1, 15, 12, 30, 0);
        let mut expected = Vec::new();
        encode_uint(&mut expected, t.to_packed_u64());
        assert_eq!(root.children[1].val, expected);
        assert_eq!(
            root.children[1].field_type.as_ref().unwrap().tp,
            i32::from(TYPE_DATETIME)
        );

        let date_only = binary(Op::Eq, col("dt"), lit(Datum::Bytes(b"2020-01-15".to_vec())));
        assert!(encode_selection(&info, &date_only).is_some());

        let zone = binary(
            Op::Gt,
            col("dt"),
            lit(Datum::Bytes(b"2020-01-15T12:30:00Z".to_vec())),
        );
        assert!(encode_selection(&info, &zone).is_none());
    }

    #[test]
    fn test_encode_selection_timestamp() {
        let mut info = test_table();
        info.columns.push(sealdb_meta::model::ColumnInfo::new(
            5,
            4,
            "ts",
            sealdb_types::FieldType {
                tp: TYPE_TIMESTAMP,
                decimal: 0,
                ..Default::default()
            },
        ));
        let wall = sealdb_types::Time::new(2020, 1, 15, 12, 30, 0);
        sealdb_expression::with_time_zone("+08:00", || {
            let filter = binary(Op::Le, col("ts"), lit(Datum::Time(wall)));
            let sel = encode_selection(&info, &filter).expect("timestamp predicate");
            let root = &sel.conditions[0];
            assert_eq!(root.sig, SIG_LE_TIME);
            assert_eq!(root.children[1].tp, EXPR_MYSQL_TIME);
            let mut expected = Vec::new();
            sealdb_util::codec::encode_uint(&mut expected, {
                let mut utc = sealdb_types::Time::new(2020, 1, 15, 4, 30, 0);
                utc.tp = TimeType::Timestamp;
                utc.to_packed_u64()
            });
            assert_eq!(root.children[1].val, expected);
            assert_eq!(
                root.children[1].field_type.as_ref().unwrap().tp,
                i32::from(TYPE_TIMESTAMP)
            );
        });

        // An explicit-zone literal arrives already converted to UTC.
        let mut utc_lit = sealdb_types::Time::new(2020, 1, 15, 4, 30, 0);
        utc_lit.tp = TimeType::Timestamp;
        sealdb_expression::with_time_zone("Europe/Paris", || {
            let filter = binary(Op::Ge, col("ts"), lit(Datum::Time(utc_lit)));
            let sel = encode_selection(&info, &filter).expect("zoned timestamp predicate");
            let mut expected = Vec::new();
            encode_uint(&mut expected, utc_lit.to_packed_u64());
            assert_eq!(sel.conditions[0].children[1].val, expected);

            // A DST-gap wall clock keeps local evaluation so warnings fire.
            let mut gap = sealdb_types::Time::new(2025, 3, 30, 2, 30, 0);
            gap.tp = TimeType::Datetime;
            let filter = binary(Op::Eq, col("ts"), lit(Datum::Time(gap)));
            assert!(encode_selection(&info, &filter).is_none());
        });
    }

    #[test]
    fn test_encode_selection_time() {
        let mut info = test_table();
        info.columns.push(sealdb_meta::model::ColumnInfo::new(
            5,
            4,
            "tm",
            sealdb_types::FieldType {
                tp: TYPE_DURATION,
                decimal: 3,
                ..Default::default()
            },
        ));
        let mut dur = sealdb_types::Time::new(0, 0, 0, 12, 30, 5);
        dur.tp = TimeType::Time;
        dur.micro = 250_000;
        dur.fsp = 3;
        let filter = binary(Op::Ge, col("tm"), lit(Datum::Time(dur)));
        let sel = encode_selection(&info, &filter).expect("time predicate");
        let root = &sel.conditions[0];
        assert_eq!(root.sig, SIG_GE_DURATION);
        assert_eq!(root.children[0].tp, EXPR_COLUMN_REF);
        assert_eq!(root.children[1].tp, EXPR_MYSQL_DURATION);
        let mut expected = Vec::new();
        encode_int(&mut expected, dur.to_duration_nanos());
        assert_eq!(root.children[1].val, expected);
        assert_eq!(
            root.children[1].field_type.as_ref().unwrap().tp,
            i32::from(TYPE_DURATION)
        );

        // Negative durations round-trip through the signed nanosecond payload.
        let mut neg = sealdb_types::Time::new(0, 0, 0, 1, 2, 3);
        neg.tp = TimeType::Time;
        neg.neg = true;
        let neg_filter = binary(Op::Lt, col("tm"), lit(Datum::Time(neg)));
        let sel = encode_selection(&info, &neg_filter).expect("negative time predicate");
        let mut expected_neg = Vec::new();
        encode_int(&mut expected_neg, -3_723_000_000_000);
        assert_eq!(sel.conditions[0].children[1].val, expected_neg);
        assert_eq!(sel.conditions[0].sig, SIG_LT_DURATION);

        let is_null = ExprNode::IsNull(sealdb_parser::ast::expressions::IsNullExpr {
            expr: Box::new(col("tm")),
            not: true,
        });
        let sel = encode_selection(&info, &is_null).expect("time is not null");
        assert_eq!(sel.conditions[0].sig, SIG_UNARY_NOT_INT);
        assert_eq!(sel.conditions[0].children[0].sig, SIG_DURATION_IS_NULL);
    }

    #[test]
    fn test_encode_selection_folded_datetime_datum() {
        let info = test_table();
        let mut dt = sealdb_types::Time::new(2020, 1, 15, 12, 30, 0);
        dt.tp = TimeType::Datetime;
        let filter = binary(Op::Le, col("dt"), lit(Datum::Time(dt)));
        let sel = encode_selection(&info, &filter).expect("folded datetime predicate");
        assert_eq!(sel.conditions[0].sig, SIG_LE_TIME);
        let mut expected = Vec::new();
        encode_uint(&mut expected, dt.to_packed_u64());
        assert_eq!(sel.conditions[0].children[1].val, expected);
    }

    #[test]
    fn test_encode_selection_binary_string() {
        let mut info = test_table();
        info.columns[2].field_type.charset = "binary".into();
        info.columns[2].field_type.collate = "binary".into();
        let filter = binary(Op::Ge, col("name"), lit(Datum::Bytes(b"ab".to_vec())));
        let sel = encode_selection(&info, &filter).expect("binary string predicate");
        let root = &sel.conditions[0];
        assert_eq!(root.sig, SIG_GE_STRING);
        assert_eq!(root.children[0].tp, EXPR_COLUMN_REF);
        assert_eq!(root.children[1].tp, EXPR_STRING);
        assert_eq!(root.children[1].val, b"ab".to_vec());
        assert_eq!(root.children[1].field_type.as_ref().unwrap().collate, 63);
    }

    #[test]
    fn test_encode_selection_between_not_and_in() {
        let info = test_table();
        let between = ExprNode::Between(sealdb_parser::ast::expressions::BetweenExpr {
            expr: Box::new(col("id")),
            not: true,
            low: Box::new(lit(Datum::I64(1))),
            high: Box::new(lit(Datum::I64(5))),
        });
        let sel = encode_selection(&info, &between).expect("between");
        assert_eq!(sel.conditions[0].sig, SIG_UNARY_NOT_INT);
        assert_eq!(sel.conditions[0].children[0].sig, SIG_LOGICAL_AND);

        let in_list = ExprNode::InList(sealdb_parser::ast::expressions::InListExpr {
            expr: Box::new(col("id")),
            not: false,
            list: vec![lit(Datum::I64(1)), lit(Datum::I64(2))],
        });
        let sel = encode_selection(&info, &in_list).expect("in list");
        assert_eq!(sel.conditions[0].sig, SIG_LOGICAL_OR);
    }

    #[test]
    fn test_flatten_and_payload() {
        let task = CopTask {
            ranges: vec![KeyRange::new(b"a".to_vec(), b"b".to_vec())],
            data: vec![9, 9],
            start_ts: 7,
            tp: 0,
        };
        let ranges = flatten_task_ranges(std::slice::from_ref(&task));
        assert_eq!(ranges.len(), 1);
        let (data, ts) = first_dag_payload(std::slice::from_ref(&task)).unwrap();
        assert_eq!(data, vec![9, 9]);
        assert_eq!(ts, 7);
    }
}
