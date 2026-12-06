//! Locals: the static declaration index and stack-slot layout.
//!
//! Ported from `src/chasm_debugger/locals/`. The value decoder needs a live frame's
//! stack and memory, which the session supplies through a memory reader.

pub mod index;
pub mod layout;
pub mod values;

pub use index::{FunctionLocals, KIND_LOCAL, KIND_PARAM, KIND_RETURN, LocalVar, LocalsIndex, declaration_pcs, referenced_names};
pub use layout::{base_type, is_value_type, stack_slots};
