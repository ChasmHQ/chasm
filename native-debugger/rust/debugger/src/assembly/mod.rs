//! Yul / inline-assembly execution against the paused frame.
//!
//! Ported from `src/chasm_debugger/assembly/`. Unlike `p <expr>`, which compiles Solidity
//! and runs it on a throwaway state snapshot, Yul here runs via the *real* opcode
//! implementations against the *live* computation, so `sstore(3, 1)` writes the slot the
//! running transaction will read.
//!
//!   builtins.rs  the builtin table, and which names are refused and why
//!   parser.rs    lexing and parsing, plus the Yul-vs-Solidity decision at the prompt
//!   execute.rs   running a parsed statement against the live frame
//!   runner.rs    the `AssemblyRunner` seam over `LiveSession`

pub mod builtins;
pub mod execute;
pub mod parser;
pub mod runner;

pub use builtins::{blocked_names, blocked_reason, builtin, builtin_table, is_known, listing, AsmError, Builtin};
pub use execute::{run, OpcodeResult};
pub use parser::{has_builtin_head, lexes, parse, Node};
pub use runner::YulRunner;
