//! The native command-line frontend: `chasm-native <subcommand> ...`.
//!
//! Named so it never collides with the `chasm` desktop application on PATH. Parsing and
//! help are `cli.rs` (gated against Python's argparse); each subcommand runs in
//! `runner.rs`.

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(chasm_debugger::runner::main(&argv));
}
