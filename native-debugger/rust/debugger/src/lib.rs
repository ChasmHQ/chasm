//! Native pieces of the chasm debugger, ported module by module from the Python
//! reference under `src/chasm_debugger/`.
//!
//! The Python frontend stays the oracle: every module here is checked against the
//! behaviour recorded from it, so a port can be compared before the frontend moves.
//! Modules: source maps and line indexes (`mapping`), disassembly (`disasm`).

pub mod abi;
pub mod abi_decode;
pub mod artifact;
pub mod build_cache;
pub mod assembly;
pub mod commands;
pub mod breakpoints;
pub mod cheatcodes;
pub mod clipboard;
pub mod cli;
pub mod code;
pub mod console;
pub mod compile;
pub mod console_log;
pub mod decode;
pub mod disasm;
pub mod doctor;
pub mod driver;
pub mod evaluate;
pub mod fork;
pub mod foundry;
pub mod frames;
pub mod importer;
pub mod locals;
pub mod session;
pub mod mapping;
pub mod mcp;
pub mod rich;
pub mod runner;
pub mod metadata;
pub mod ui;
pub mod web;
