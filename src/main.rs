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
    /// Offline: read one explicit raw Macro report (max 256 KiB) and print only
    /// validated schema/status/bundle. Not chain verification or a full report converter.
    #[arg(long, value_name = "FILE")]
    convert_macro_report: Option<PathBuf>,
}

impl Cli {
    fn report_conversion_allowed(&self, explicit_path: bool) -> bool {
        !explicit_path
            && self.debugger_python.is_none()
            && !self.debugger_legacy_python
            && self.debugger_example.is_none()
            && !self.debugger_native
            && {
                #[cfg(debug_assertions)]
                { self.control_token_file.is_none() }
                #[cfg(not(debug_assertions))]
                { true }
            }
    }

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
    use super::{desktop, Cli};
    use clap::{CommandFactory, Parser};
    use serde_json::json;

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

    #[test]
    fn offline_report_flag_rejects_workspace_and_debugger_modes() {
        let matches = Cli::command().try_get_matches_from([
            "desktop", "--convert-macro-report", "synthetic.json"
        ]).unwrap();
        assert_eq!(matches.value_source("path"), Some(clap::parser::ValueSource::DefaultValue));
        let cli = Cli::try_parse_from(["desktop", "--convert-macro-report", "synthetic.json"]).unwrap();
        assert!(cli.report_conversion_allowed(false));
        assert!(Cli::try_parse_from(["desktop", "--convert-macro-report"]).is_err());
        assert!(!cli.report_conversion_allowed(true));
        let mixed = Cli::try_parse_from([
            "desktop", "--convert-macro-report", "synthetic.json", "--debugger-native"
        ]).unwrap();
        assert!(!mixed.report_conversion_allowed(false));
        let mixed = Cli::try_parse_from([
            "desktop", "--convert-macro-report", "synthetic.json", "--debugger-example", "example.json"
        ]).unwrap();
        assert!(!mixed.report_conversion_allowed(false));
        #[cfg(debug_assertions)]
        {
            let mixed = Cli::try_parse_from([
                "desktop", "--convert-macro-report", "synthetic.json", "--control-token-file", "token.txt"
            ]).unwrap();
            assert!(!mixed.report_conversion_allowed(false));
        }
    }

    #[test]
    fn offline_report_bytes_are_bounded_and_select_public_fields() {
        let raw = json!({
            "status": "failed", "bundle": {"rolled_back": {"block": 7}},
            "evidence": {"schema": "chasm.macro-evidence.v1"},
            "extra": "synthetic-unselected"
        }).to_string();
        let output = desktop::convert_macro_report_bytes(raw.as_bytes()).unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&output).unwrap(), json!({
            "schema": "chasm.macro-report-projection.v1", "status": "unknown",
            "bundle": {"schema": "chasm.macro-bundle.v2", "outcome": "revert_unconfirmed"}
        }));
        assert!(!output.contains("synthetic-unselected"));
        let mut padded = raw.into_bytes();
        padded.resize(256 * 1024, b' ');
        assert!(desktop::convert_macro_report_bytes(&padded).is_ok());
        padded.push(b' ');
        assert_eq!(desktop::convert_macro_report_bytes(&padded), Err("Raw Macro report exceeds the 256 KiB limit."));
        assert!(desktop::convert_macro_report_bytes(b"not JSON").is_err());
    }

    #[test]
    fn offline_report_rejects_synthetic_symlink_when_supported() {
        #[cfg(any(unix, windows))]
        {
            let directory = tempfile::tempdir().unwrap();
            let target = directory.path().join("synthetic-report.json");
            std::fs::write(&target, br#"{"status":"unknown","bundle":"mining_unconfirmed"}"#).unwrap();
            let link = directory.path().join("synthetic-link.json");
            #[cfg(unix)]
            let created = std::os::unix::fs::symlink(&target, &link);
            #[cfg(windows)]
            let created = std::os::windows::fs::symlink_file(&target, &link);
            if created.is_ok() {
                assert_eq!(desktop::convert_macro_report_file(&link), Err("Raw Macro report file could not be opened."));
            }
        }
    }
}

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    #[cfg(windows)]
    if let Some(status) = desktop::foundry_launcher::launcher_entry(&args) {
        std::process::exit(status);
    }
    if args.first().is_some_and(|arg| arg == "cli") {
        std::process::exit(run_terminal_debugger(&args[1..]));
    }
    let matches = Cli::command().get_matches();
    let explicit_path = matches.value_source("path") == Some(clap::parser::ValueSource::CommandLine);
    let args = Cli::from_arg_matches(&matches).unwrap_or_else(|error| error.exit());
    if let Some(file) = args.convert_macro_report.as_deref() {
        if !args.report_conversion_allowed(explicit_path) {
            eprintln!("Macro report conversion cannot be combined with a workspace path or debugger/control options.");
            std::process::exit(2);
        }
        let output = match desktop::convert_macro_report_file(file) {
            Ok(output) => output,
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        };
        use std::io::Write;
        if std::io::stdout().lock().write_all(format!("{output}\n").as_bytes()).is_err() {
            eprintln!("Could not write the selected Macro report fields to stdout.");
            std::process::exit(1);
        }
        return;
    }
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
