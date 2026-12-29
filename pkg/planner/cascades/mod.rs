//! TiDB `pkg/planner/cascades` — Cascades optimizer reference scaffold.
//!
//! SealDB's production path is rule-based (`pkg/planner/core`, ADR-0012).
//! This module is compiled only for crate tests or with the
//! `cascades-scaffold` feature, so it never offers a fake production entry
//! point. It mirrors TiDB filenames to track follow-up work on a real
//! cost-based optimizer.

pub mod base;
pub mod enforcer_rules;
pub mod implementation_rules;
pub mod memo;
pub mod optimize;
pub mod rule;
pub mod stringer;
pub mod task;
pub mod transformation_rules;

pub use optimize::{OptimizeResult, optimize};
