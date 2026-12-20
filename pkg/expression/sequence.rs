//! Sequence functions (`NEXTVAL` / `LASTVAL` / `SETVAL`) need the session and
//! the catalog: the expression evaluator only knows a call site, so the
//! executing session installs a [`SequenceHooks`] bundle for the duration of a
//! statement and the evaluator dispatches through it (the same pattern as
//! `LAST_INSERT_ID` session state, but with catalog access).

use sealdb_errno::{Error, Result};
use std::cell::RefCell;

type SequenceValueFn = Box<dyn FnMut(&str, &str) -> Result<i64>>;
type SequenceSetvalFn = Box<dyn FnMut(&str, &str, i64) -> Result<Option<i64>>>;

/// Catalog/session callbacks for the three sequence builtins.
pub struct SequenceHooks {
    /// Current database, used when a call site names the sequence without a
    /// schema (`nextval(seq)`).
    pub current_db: String,
    /// `NEXTVAL(seq)`: allocate the next value.
    pub nextval: SequenceValueFn,
    /// `LASTVAL(seq)`: the value this session last took from the sequence.
    pub lastval: SequenceValueFn,
    /// `SETVAL(seq, value)`: `Ok(Some(v))` for the first call in the
    /// statement, `Ok(None)` afterwards (TiDB evaluates `setval` once and
    /// yields NULL for the remaining rows).
    pub setval: SequenceSetvalFn,
}

thread_local! {
    static HOOKS: RefCell<Option<SequenceHooks>> = const { RefCell::new(None) };
}

/// Install `hooks` for the duration of `f`.
pub fn with_sequence_hooks<T>(hooks: SequenceHooks, f: impl FnOnce() -> T) -> T {
    HOOKS.with(|cell| *cell.borrow_mut() = Some(hooks));
    let out = f();
    HOOKS.with(|cell| *cell.borrow_mut() = None);
    out
}

fn has_hooks() -> bool {
    HOOKS.with(|cell| cell.borrow().is_some())
}

/// Resolve the sequence name a call site names: `schema` when qualified,
/// otherwise the session's current database.
fn resolve(schema: Option<&str>, name: &str) -> Result<(String, String)> {
    HOOKS.with(|cell| {
        let mut borrowed = cell.borrow_mut();
        let hooks = borrowed
            .as_mut()
            .ok_or_else(|| Error::new(sealdb_errno::ERR_NO_DB, "No database selected"))?;
        let schema = match schema {
            Some(schema) if !schema.is_empty() => schema.to_string(),
            _ => hooks.current_db.clone(),
        };
        if schema.is_empty() {
            return Err(Error::new(sealdb_errno::ERR_NO_DB, "No database selected"));
        }
        Ok((schema, name.to_string()))
    })
}

/// `NEXTVAL(schema.name)` — evaluated when the session installed hooks.
pub fn call_nextval(schema: Option<&str>, name: &str) -> Result<i64> {
    let (schema, name) = resolve(schema, name)?;
    HOOKS.with(|cell| {
        let mut borrowed = cell.borrow_mut();
        let hooks = borrowed.as_mut().ok_or_else(no_hooks)?;
        (hooks.nextval)(&schema, &name)
    })
}

/// `LASTVAL(schema.name)`.
pub fn call_lastval(schema: Option<&str>, name: &str) -> Result<i64> {
    let (schema, name) = resolve(schema, name)?;
    HOOKS.with(|cell| {
        let mut borrowed = cell.borrow_mut();
        let hooks = borrowed.as_mut().ok_or_else(no_hooks)?;
        (hooks.lastval)(&schema, &name)
    })
}

/// `SETVAL(schema.name, value)`.
pub fn call_setval(schema: Option<&str>, name: &str, value: i64) -> Result<Option<i64>> {
    let (schema, name) = resolve(schema, name)?;
    HOOKS.with(|cell| {
        let mut borrowed = cell.borrow_mut();
        let hooks = borrowed.as_mut().ok_or_else(no_hooks)?;
        (hooks.setval)(&schema, &name, value)
    })
}

fn no_hooks() -> Error {
    Error::new(
        sealdb_errno::ERR_UNKNOWN_FUNCTION,
        "sequence function outside a session statement",
    )
}

/// Whether `name` is one of the sequence builtins whose first argument names a
/// SEQUENCE rather than a column/value to resolve.
pub fn is_sequence_func(name: &str) -> bool {
    name.eq_ignore_ascii_case("nextval")
        || name.eq_ignore_ascii_case("lastval")
        || name.eq_ignore_ascii_case("setval")
}

/// Whether a sequence function may be evaluated: plan-time constant folding
/// and expression push-down outside a statement must leave the call alone.
pub fn hooks_available() -> bool {
    has_hooks()
}
