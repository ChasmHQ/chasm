//! Build the source-level backtrace attached to a pause.
//!
//! Ported from `src/chasm_debugger/session/snapshots.py`; the implementation lives with
//! the frame state it walks.

pub use super::frames::{BacktraceRow, build_backtrace};
