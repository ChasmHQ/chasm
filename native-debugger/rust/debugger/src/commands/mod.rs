//! Command layer: the gdb-compatible verbs, parsing, results, rendering and help.
//!
//! `processor.rs` holds `CommandProcessor` and the capability traits the verbs call;
//! the group modules own their verb tables beside the handlers, as in Python.

pub mod breaking;
pub mod dispatch;
pub mod execution;
pub mod help;
pub mod info;
pub mod live_seams;
pub mod inspecting;
pub mod misc;
pub mod mutation;
pub mod parsing;
pub mod processor;
pub mod render;
pub mod result;
pub mod symbols;
pub mod values;

pub use processor::CommandProcessor;
pub use result::{CmdError, CmdResult, CommandResult};
