//! The `AssemblyRunner` implementation over `LiveSession`.
//!
//! Python's command processor imports `chasm_debugger.assembly` directly; the Rust
//! command layer reaches it through the `AssemblyRunner` seam instead. The implementation
//! and its ported modules live in [`crate::assembly`] (`parser`, `builtins`, `execute`,
//! `runner`); this module is the path the command layer names, as the seam's own module.

pub use crate::assembly::YulRunner;
