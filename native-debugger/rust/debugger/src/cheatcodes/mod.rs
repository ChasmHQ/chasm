//! Foundry cheatcode engine, ported from `src/chasm_debugger/cheatcodes/`.
//!
//! A cheatcode is a call to the magic address `0x7109709E...`; `console.log` is the same
//! idea against `0x000000000000000000636F6e736F6c652e6c6f67`. The REVM engine yields both
//! as host calls and the session dispatches them here.
//!
//! Module map (Python -> Rust):
//!
//!   registry.py    the spec table and `apply_cheat`        -> `registry`
//!   cheats.py      block env, account state, prank, random -> `cheats`
//!   env.py         the `vm.env*` family                    -> `env`
//!   convert.py     pure transforms and CREATE addresses    -> `convert`
//!   wallet.py      key derivation, compact signing        -> `wallet`
//!   assertions.py  the `vm.assert*` family                -> `assertions`
//!   args.py        prompt argument parsing/encoding       -> `args`
//!
//! `abi` is an internal strict decoder (`eth_abi`'s exception classes and messages);
//! the shared type model and encoder stay in `crate::abi`.

mod abi;
pub mod args;
pub mod bip39;
pub mod assertions;
pub mod cheats;
pub mod convert;
pub mod env;
pub mod host;
pub mod registry;
pub mod util;
pub mod wallet;

pub use crate::console_log::decode_console_log;
pub use crate::session::evm::{CONSOLE_ADDRESS, VM_ADDRESS};

pub use args::{ArgValue, CheatArg, encode_cheat_call, format_cheat_result, is_cheat_literal, parse_cheat_arg};
pub use host::{CheatHost, EngineCheats, EngineHost, MemoryHost, sync_prank};
pub use registry::{
    CheatContext, CheatError, CheatSpec, CheatState, FmtValue, ListingRow, Prank, all_specs, apply_cheat, cheat_name, fmt_value, listing, registry_size, selector, spec_by_name,
    specs_by_name,
};
