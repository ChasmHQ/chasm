#![allow(non_snake_case)]
mod compiler;
mod config;
mod build_config;
mod anvil;
mod debugger;
mod desktop;
mod native_payload;

use clap::{CommandFactory, FromArgMatches, Parser};
use std::path::PathBuf;

#[derive(Parser, Debug, Clone)]
#[command(name = "chasm", about = "Chasm desktop workbench for Solidity contracts")]
pub struct Cli {
    #[arg(value_name = "path", default_value = ".")]
    path: PathBuf,
    /// Use the legacy Python worker with this interpreter (never searches PATH).
    #[arg(long)]
    debugger_python: Option<PathBuf>,
    /// Use the legacy Python worker from CHASM_DEBUGGER_PYTHON or its bundled venv.
    #[arg(long, conflicts_with = "debugger_native")]
    debugger_legacy_python: bool,
    /// Trusted local offline capture exposed as the synthetic example.
    #[arg(long)]
    debugger_example: Option<PathBuf>,
    /// Explicitly select the bundled Rust debugger worker (the default).
    #[arg(long, conflicts_with_all = ["debugger_python", "debugger_legacy_python"])]
    debugger_native: bool,
    /// Debug builds only: enable local AI access at startup, pair one Full-tier
    /// client and write the endpoint and token (one per line) to this file. The file is deleted on exit.
    #[cfg(debug_assertions)]
    #[arg(long, value_name = "file")]
    control_token_file: Option<PathBuf>,
}

impl Cli {
    /// Rust is the default. Python is selected only by an explicit compatibility option.
    fn uses_native_debugger(&self) -> bool {
        !self.debugger_legacy_python && self.debugger_python.is_none()
    }

    fn debugger_config(&self, workspace: PathBuf) -> std::io::Result<debugger::Config> {
        let mut config = debugger::Config::new(
            workspace, self.debugger_python.clone(), None, self.debugger_example.clone(),
        );
        if self.uses_native_debugger() {
            config.native_worker = Some(native_payload::worker()?);
        } else {
            config.native_worker = None;
        }
        Ok(config)
    }
}

/// Run the bundled terminal debugger before detaching the GUI's console on Windows.
fn run_terminal_debugger(args: &[std::ffi::OsString]) -> i32 {
    let executable = match native_payload::cli() {
        Ok(path) if path.is_file() => path,
        _ => {
            eprintln!("Native debugger is unavailable. Build or install the bundled native-debugger payload; no download was attempted.");
            return 1;
        }
    };
    match std::process::Command::new(executable).args(args).status() {
        Ok(status) => {
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                status.code().unwrap_or_else(|| status.signal().map_or(1, |signal| 128 + signal))
            }
            #[cfg(not(unix))]
            {
                status.code().unwrap_or(1)
            }
        },
        Err(error) => {
            eprintln!("Could not start the native debugger: {error}");
            1
        }
    }
}

#[cfg(test)]
mod cli_tests {
    use super::Cli;
    use clap::Parser;

    #[test]
    fn native_worker_is_default_and_python_is_explicit() {
        assert!(Cli::try_parse_from(["desktop"]).unwrap().uses_native_debugger());
        assert!(Cli::try_parse_from(["desktop", "--debugger-native"]).unwrap().uses_native_debugger());
        assert!(!Cli::try_parse_from(["desktop", "--debugger-legacy-python"]).unwrap().uses_native_debugger());
        assert!(!Cli::try_parse_from(["desktop", "--debugger-python", "python"]).unwrap().uses_native_debugger());
        assert!(Cli::try_parse_from(["desktop", "--debugger-native", "--debugger-python", "python"]).is_err());
        assert!(Cli::try_parse_from(["desktop", "--debugger-native", "--debugger-legacy-python"]).is_err());
    }

    #[test]
    fn desktop_config_selects_the_expected_worker() {
        let workspace = std::path::PathBuf::from("synthetic-workspace");
        let native = Cli::try_parse_from(["desktop"]).unwrap().debugger_config(workspace.clone()).unwrap();
        assert!(native.native_worker.as_ref().is_some_and(|path| path.file_name().unwrap().to_string_lossy().starts_with("chasm-native-worker")));
        let legacy = Cli::try_parse_from(["desktop", "--debugger-legacy-python"]).unwrap().debugger_config(workspace.clone()).unwrap();
        assert!(legacy.native_worker.is_none());
        let explicit = Cli::try_parse_from(["desktop", "--debugger-python", "legacy-python"]).unwrap().debugger_config(workspace).unwrap();
        assert!(explicit.native_worker.is_none());
        assert_eq!(explicit.python, std::path::PathBuf::from("legacy-python"));
    }
}

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "cli") {
        std::process::exit(run_terminal_debugger(&args[1..]));
    }
    let matches = Cli::command().get_matches();
    let explicit_path = matches.value_source("path") == Some(clap::parser::ValueSource::CommandLine);
    let args = Cli::from_arg_matches(&matches).unwrap_or_else(|error| error.exit());
    #[cfg(windows)]
    unsafe {
        windows_sys::Win32::System::Console::FreeConsole();
    }
    if let Err(error) = desktop::launch(args, explicit_path) {
        desktop::show_startup_error(&format!("{error:#}"));
        eprintln!("Chasm desktop failed: {error:#}");
        std::process::exit(1);
    }
}
