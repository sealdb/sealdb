//! Statement execution-time limit (TiDB `max_execution_time`).
//!
//! `@@max_execution_time` (milliseconds, `0` = unlimited) and the
//! `/*+ MAX_EXECUTION_TIME(ms) */` statement hint make TiDB's `SQLKiller` fire
//! a timer; long-running functions poll the killer and abort. `SLEEP` is the
//! observable one: an interrupted `sleep(n)` returns `1` instead of `0` after
//! roughly `max_execution_time` milliseconds, not `n` seconds.
//!
//! The deadline is thread-local, set per statement by the session before the
//! executor runs and cleared afterwards.

use std::cell::Cell;
use std::time::{Duration, Instant};

thread_local! {
    /// `None` when the statement has no execution-time limit.
    static DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Start the limit for the current statement; `0` disables it.
pub fn set_max_execution_time(ms: u64) {
    let deadline = if ms == 0 {
        None
    } else {
        Some(Instant::now() + Duration::from_millis(ms))
    };
    DEADLINE.with(|slot| slot.set(deadline));
}

/// Clear the limit when the statement finishes.
pub fn clear_max_execution_time() {
    DEADLINE.with(|slot| slot.set(None));
}

/// TiDB `SQLKiller.HandleSignal`: whether the statement's time budget is spent.
pub fn execution_time_expired() -> bool {
    DEADLINE.with(|slot| {
        slot.get()
            .is_some_and(|deadline| Instant::now() >= deadline)
    })
}

/// Time left before the deadline (`None` without a limit).
pub fn remaining_execution_time() -> Option<Duration> {
    DEADLINE.with(|slot| {
        slot.get()
            .map(|deadline| deadline.saturating_duration_since(Instant::now()))
    })
}

/// Sleep up to `secs` seconds, stopping at the statement deadline. Returns
/// whether the sleep was cut short by the execution-time limit.
pub fn sleep_with_execution_limit(secs: f64) -> bool {
    let Some(remaining) = remaining_execution_time() else {
        std::thread::sleep(Duration::from_secs_f64(secs));
        return false;
    };
    let wanted = Duration::from_secs_f64(secs);
    if wanted <= remaining {
        std::thread::sleep(wanted);
        return false;
    }
    // The budget runs out mid-sleep: block until the deadline so the caller
    // observes the timeout at the same moment TiDB's killer fires.
    std::thread::sleep(remaining);
    true
}
