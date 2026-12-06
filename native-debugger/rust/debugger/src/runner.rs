//! What each subcommand does once `cli.rs` has parsed it.
//!
//! Ported from the `cmd_*` functions in `src/chasm_debugger/cli.py`. Exit codes and the
//! lines printed are Python's; the subcommands that need the driver and protocol layers
//! name the native binary that serves them.

use std::io::Write;

use crate::cli::{ParsedLine, Parsed, parse};

pub mod tests_driver;

use crate::runner as runner;

/// Run one command line and return the process exit code.
pub fn main(argv: &[String]) -> i32 {
    match parse(argv) {
        Ok(ParsedLine::Help(text)) => {
            // argparse writes through text-mode stdout/stderr: CRLF on Windows.
            crate::rich::write_text(&text);
            0
        }
        Ok(ParsedLine::Run(parsed)) => dispatch(&parsed),
        Err(error) => {
            let _ = std::io::Write::write_all(&mut std::io::stderr(), error.stderr().replace('\n', crate::rich::line_ending()).as_bytes());
            error.exit
        }
    }
}

fn dispatch(parsed: &Parsed) -> i32 {
    match parsed.command.as_str() {
        "doctor" => cmd_doctor(),
        "compile" => cmd_compile(parsed),
        "run" => cmd_run(parsed),
        "replay" | "fork" => cmd_mainnet(parsed),
        "mcp" => cmd_mcp(),
        other => {
            let _ = writeln!(std::io::stderr(), "chasm-native: `{other}` is not available in the native build yet");
            2
        }
    }
}

/// `cmd_compile`: compile a directory or file and report what was found.
///
/// The native build never installs a library (it behaves as `--no-install`); the build
/// cache and the forge-shaped artifacts follow `--no-cache`/`--force` as in Python.
pub fn cmd_compile(parsed: &Parsed) -> i32 {
    use crate::rich::print;
    let argument = parsed.positionals.first().cloned().unwrap_or_default();
    let target = crate::foundry::absolute(std::path::Path::new(&argument));
    if !target.exists() {
        print(&format!("[bold red]no such path:[/bold red] {argument}"));
        return 1;
    }
    let base = if target.is_dir() { target.clone() } else { target.parent().map(std::path::Path::to_path_buf).unwrap_or_else(|| target.clone()) };
    let prepared = crate::foundry::prepare_project(&base);
    let root = prepared.root.clone();
    let source_dirs = (target.is_dir() && base != root).then(|| vec![base.clone()]);
    let target_file = (!target.is_dir()).then_some(target.as_path());
    let solc = parsed.value("solc").map(String::as_str);
    let project = match crate::foundry::compile_foundry_project(&root, target_file, source_dirs.as_deref(), solc, false, cache_mode(parsed), &mut print_notice) {
        Ok(project) => project,
        Err(error) => {
            print(&format!("[bold red]compile failed:[/bold red] {}", error.message));
            return 1;
        }
    };
    print(&format!("[green]solc {}[/green], optimizer off", project.solc_version));
    // Python's dicts keep solc's source order; the id is that order.
    let mut sources: Vec<&crate::artifact::SourceFile> = project.sources.values().collect();
    sources.sort_by_key(|source| source.file_id);
    let mut in_insertion = sources.clone();
    in_insertion.sort_by_key(|source| insertion_rank(&project, &source.key));
    for source in in_insertion {
        print(&format!("  [cyan]{}[/cyan] [dim]id={} lines={}[/dim]", source.key, source.file_id, splitlines(&source.text)));
    }
    for (name, artifact) in artifacts_in_solc_order(&project) {
        let has_map = if artifact.deployed_source_map.is_empty() { "[red]NO[/red]" } else { "yes" };
        let layout = artifact.storage_layout.get("storage").and_then(serde_json::Value::as_array).map(Vec::len).unwrap_or(0);
        print(&format!(
            "  [bold]{name}[/bold] runtime={}B source-map={has_map} state-vars={layout} fns={}",
            artifact.deployed_bytecode.len(),
            artifact.method_identifiers.len()
        ));
    }
    let _ = sources;
    0
}

/// `use_cache=not args.no_cache, force=args.force`.
fn cache_mode(parsed: &Parsed) -> crate::foundry::CacheMode {
    crate::foundry::CacheMode { use_cache: !parsed.flag("no_cache"), force: parsed.flag("force") }
}

/// `on_notice=lambda msg: console.print(f"[dim]{msg}[/dim]", highlight=False)`.
fn print_notice(message: &str) {
    crate::rich::print(&format!("[dim]{message}[/dim]"));
}

/// Python's `len(text.splitlines())`.
fn splitlines(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let mut count = 0;
    let mut chars = text.chars().peekable();
    let mut pending = false;
    while let Some(character) = chars.next() {
        pending = true;
        match character {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                count += 1;
                pending = false;
            }
            '\n' | '\u{0b}' | '\u{0c}' | '\u{1c}' | '\u{1d}' | '\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}' => {
                count += 1;
                pending = false;
            }
            _ => {}
        }
    }
    count + usize::from(pending)
}

/// Where a source sits in Python's dict: the project's own files in walk order, then the
/// library files the import closure added.
fn insertion_rank(project: &crate::artifact::Project, key: &str) -> (usize, String) {
    let is_library = project.remappings.iter().any(|entry| entry.split_once('=').is_some_and(|(_, target)| key.starts_with(target.trim_start_matches("./"))));
    (usize::from(is_library), key.to_string())
}

/// solc emits `contracts` keyed by source and then by name, both sorted.
fn artifacts_in_solc_order(project: &crate::artifact::Project) -> Vec<(String, &crate::artifact::Artifact)> {
    project.artifacts.iter().map(|(name, artifact)| (name.clone(), artifact)).collect()
}

/// Chasm options that, placed after the script, reach the script instead.
const STRAY_OPTIONS: [&str; 12] = ["console", "contracts", "solc", "optimize", "exec", "timeout", "match", "match-contract", "yes", "no-install", "no-cache", "force"];

/// `cmd_run`: a Foundry `.sol` test natively, a `.py` web3 driver through Python.
pub fn cmd_run(parsed: &Parsed) -> i32 {
    use crate::rich::print;
    let script = parsed.positionals.first().cloned().unwrap_or_default();
    let script_args: Vec<String> = parsed.positionals.iter().skip(1).cloned().collect();
    if !std::path::Path::new(&script).is_file() {
        print(&format!("[bold red]no such script:[/bold red] {script}"));
        return 1;
    }
    let stray: Vec<&String> = script_args
        .iter()
        .filter(|arg| arg.starts_with("--") && STRAY_OPTIONS.contains(&arg.trim_start_matches('-').split('=').next().unwrap_or("")))
        .collect();
    if !stray.is_empty() {
        let joined = stray.iter().map(|arg| arg.as_str()).collect::<Vec<_>>().join(" ");
        print(&format!("[yellow]note:[/yellow] {joined} came after the script, so it was passed to the script rather than to chasm. Options go before it:\n  chasm run {joined} {script}"));
    }
    if script.ends_with(".sol") {
        return run_foundry(parsed, &script);
    }
    run_python_driver(parsed)
}

/// `run <script>.py` stays on Python by contract: an unmodified web3 driver needs the
/// interpreter. The native build hands the whole command line to `python -m
/// chasm_debugger` when one is available and passes its exit code through.
fn run_python_driver(parsed: &Parsed) -> i32 {
    let python = std::env::var("CHASM_PYTHON").ok().filter(|value| !value.is_empty()).or_else(|| crate::doctor::which("python").map(|path| path.to_string_lossy().into_owned()));
    let Some(python) = python else {
        crate::rich::print("[bold red]a .py driver needs Python:[/bold red] install the chasm-debugger package, or set CHASM_PYTHON to an interpreter that has it");
        return 1;
    };
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let _ = parsed;
    match std::process::Command::new(python).arg("-m").arg("chasm_debugger").args(&argv).status() {
        Ok(status) => status.code().unwrap_or(1),
        Err(error) => {
            crate::rich::print(&format!("[bold red]could not start Python:[/bold red] {error}"));
            1
        }
    }
}

/// `_run_foundry` + `_debug`: compile, discover, select, break at each test, then the
/// console frontend (or the TUI).
fn run_foundry(parsed: &Parsed, script: &str) -> i32 {
    use crate::rich::print;
    let prepared = crate::foundry::prepare_project(std::path::Path::new(script));
    let kind = if prepared.existing { "foundry project" } else { "standalone test" };
    print(&format!("[dim]{kind} at {}; compiling ...[/dim]", prepared.root.display()));
    let solc = parsed.value("solc").map(String::as_str);
    let target = crate::foundry::absolute(std::path::Path::new(script));
    let project = match crate::foundry::compile_foundry_project(&prepared.root, Some(&target), None, solc, false, cache_mode(parsed), &mut print_notice) {
        Ok(project) => project,
        Err(error) => {
            print(&format!("[bold red]compile failed:[/bold red] {}", error.message));
            return 1;
        }
    };
    let config = crate::foundry::read_foundry_config(&prepared.root);
    let targets = crate::foundry::discover_tests(&project, &config.libs);
    if targets.is_empty() {
        print("[bold red]no test functions found[/bold red] (looked for no-argument test*/invariant* functions)");
        return 1;
    }
    let match_function = parsed.value("match").map(String::as_str);
    let match_contract = parsed.value("match_contract").map(String::as_str);
    let selected = crate::foundry::select_tests(&targets, match_function, match_contract);
    if selected.is_empty() {
        let available = targets.iter().map(|target| format!("{}.{}", target.contract, target.function)).collect::<Vec<_>>().join(", ");
        print(&format!(
            "[bold red]no test matched[/bold red] match={} contract={}. Available: {available}",
            python_repr_option(match_function),
            python_repr_option(match_contract)
        ));
        return 1;
    }
    let names = selected.iter().map(|target| format!("{}.{}", target.contract, target.function)).collect::<Vec<_>>().join(", ");
    print(&format!("[dim]debugging {} test(s): {names}[/dim]", selected.len()));
    let stop_functions: Vec<String> = selected.iter().map(|target| format!("{}.{}", target.contract, target.function)).collect();
    debug(parsed, project, selected, &stop_functions)
}

/// Python's `session.set_eval_hook(make_eval_hook(evaluator))`: breakpoint conditions
/// are evaluated against the paused frame. Without it every condition would hold.
pub fn install_condition_hook(session: &mut crate::session::evm::LiveSession) {
    let project = session.project().clone();
    let evaluator = std::sync::Arc::new(std::sync::Mutex::new(crate::evaluate::evaluator::Evaluator::new(project.clone())));
    session.set_condition_hook(crate::evaluate::host::condition_hook(evaluator, project));
}

pub(crate) fn python_repr_option(value: Option<&str>) -> String {
    match value {
        Some(text) => crate::cheatcodes::util::str_repr(text),
        None => "None".to_string(),
    }
}

/// `_debug`: set the test breakpoints, start the target, advance to the first test body,
/// then hand off to a frontend.
fn debug(parsed: &Parsed, project: crate::artifact::Project, selected: Vec<crate::foundry::TestTarget>, stop_functions: &[String]) -> i32 {
    use crate::session::evm::{LiveSession, SessionEvent};
    use crate::session::policy::StepMode;
    let mut session = LiveSession::new(project.clone(), runner::tests_driver::chain_accounts(), true);
    install_condition_hook(&mut session);
    let mut first_contract = None;
    let mut first_function = None;
    for name in stop_functions {
        if session.break_at_function(name, false, None).is_err() {
            continue;
        }
        if first_contract.is_none() {
            let (contract, function) = name.split_once('.').unwrap_or((name.as_str(), ""));
            first_contract = Some(contract.to_string());
            first_function = Some(function.to_string());
        }
    }
    session.set_cheats(Box::new(crate::commands::live_seams::SessionCheats::default()));
    let mut driver = runner::tests_driver::TestsDriver::new(project, selected);
    session.armed = true;
    if let Err(error) = driver.start(&mut session) {
        crate::rich::print(&format!("[bold red]{}[/bold red]", crate::commands::values::escape_markup(&error)));
        return 1;
    }
    session.set_driver(Box::new(driver));
    let mut first = match session.run(StepMode::Run, 1, None) {
        Ok(event) => Some(event),
        Err(_) => None,
    };
    if first.is_none() {
        crate::rich::print("[bold red]timed out waiting for the script to reach contract code[/bold red]");
        return 1;
    }
    // Advance from the unavoidable first stop (the constructor) to the first test body.
    if let (Some(contract), Some(function)) = (first_contract, first_function) {
        for _ in 0..64 {
            let at_test = session.last_snapshot.as_ref().and_then(|snapshot| snapshot.function.as_ref()).is_some_and(|info| info.name == function && info.contract == contract);
            if at_test || matches!(first, Some(SessionEvent::Finished(_))) {
                break;
            }
            match session.run(StepMode::Run, 1, None) {
                Ok(event) => first = Some(event),
                Err(_) => break,
            }
        }
    }
    let mut commands = crate::commands::processor::CommandProcessor::new(session);
    crate::commands::live_seams::install(&mut commands);
    frontend(parsed, commands, first)
}

/// `_debug`'s tail: the console or the fullscreen app over a ready processor.
fn frontend(parsed: &Parsed, commands: crate::commands::processor::CommandProcessor, first: Option<crate::session::evm::SessionEvent>) -> i32 {
    use crate::session::evm::SessionEvent;
    if parsed.flag("console") {
        let mut frontend = crate::console::ConsoleFrontend::new(commands);
        let stdin = std::io::stdin();
        let mut input = stdin.lock();
        let mut out = RichOut::default();
        let _ = frontend.run(&mut input, &mut out, first, &parsed.list("exec"));
        out.flush_rest();
        return if frontend.commands.session.exit_error.is_none() { 0 } else { 1 };
    }
    let initial = match first {
        Some(SessionEvent::Paused(_)) => crate::ui::app::InitialEvent::Paused,
        Some(SessionEvent::Finished(_)) => crate::ui::app::InitialEvent::Finished,
        None => crate::ui::app::InitialEvent::None,
    };
    let (width, height) = crossterm::terminal::size().unwrap_or((80, 24));
    let executor = crate::ui::live::LiveExecutor::new(commands);
    let mut app = crate::ui::app::App::new(Box::new(executor), initial, parsed.list("exec"), width, height);
    if let Err(error) = crate::ui::terminal::run(&mut app, parsed.flag("no_mouse")) {
        crate::rich::print(&format!("[bold red]terminal error:[/bold red] {}", crate::commands::values::escape_markup(&error.to_string())));
        return 1;
    }
    if app.exit_error().is_none() { 0 } else { 1 }
}

/// The console writes markup-free lines; Python's Rich console wraps them at the console
/// width and writes CRLF on Windows. This adapter applies both to everything the console
/// frontend prints, prompt included.
#[derive(Default)]
struct RichOut {
    pending: String,
}

impl RichOut {
    fn flush_rest(&mut self) {
        if !self.pending.is_empty() {
            let rest = std::mem::take(&mut self.pending);
            crate::rich::write_text(&rest);
        }
        let _ = std::io::stdout().flush();
    }
}

impl std::io::Write for RichOut {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.pending.push_str(&String::from_utf8_lossy(bytes));
        while let Some(at) = self.pending.find('\n') {
            let line: String = self.pending.drain(..=at).collect();
            let wrapped = crate::rich::render_plain(line.trim_end_matches('\n'), crate::rich::console_width());
            crate::rich::write_text(&wrapped);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        // A prompt has no newline; Rich writes it as-is (an input prompt is not wrapped).
        if !self.pending.is_empty() {
            let rest = std::mem::take(&mut self.pending);
            crate::rich::write_text(&rest);
        }
        std::io::stdout().flush()
    }
}

/// `cmd_doctor`: print what was found, and fail if none of it can compile.
pub fn cmd_doctor() -> i32 {
    let lines = crate::doctor::report();
    // Python prints with `print`, whose text-mode stdout ends lines in CRLF on Windows.
    crate::rich::write_text(&format!("{}\n", crate::doctor::render(&lines)));
    if crate::doctor::ok(&lines) { 0 } else { 1 }
}

/// `cmd_mcp`: the MCP server over stdio, the same server `chasm-native-mcp` runs.
fn cmd_mcp() -> i32 {
    let stdin = std::io::stdin();
    let mut input = stdin.lock();
    let stdout = std::io::stdout();
    let mut output = stdout.lock();
    match crate::mcp::serve(&mut input, &mut output) {
        Ok(()) => 0,
        Err(_) => 0,
    }
}

/// argparse's `_quantity`: decimal or `0x` hex, non-negative.
fn cli_quantity(text: &str) -> Option<revm::primitives::U256> {
    let lowered = text.to_lowercase();
    let parsed = match lowered.strip_prefix("0x") {
        Some(digits) => crate::cheatcodes::util::int_base(digits, 16),
        None => crate::cheatcodes::util::int_base(text, 10),
    };
    parsed.ok().filter(|value| value.sign() != num_bigint::Sign::Minus).and_then(|value| {
        let (_, bytes) = value.to_bytes_be();
        (bytes.len() <= 32).then(|| revm::primitives::U256::from_be_slice(&bytes))
    })
}

/// `_fork_transaction`: the fork's driver transaction, refused as Python refuses it.
pub fn fork_transaction(
    to: Option<&str>,
    caller: Option<&str>,
    data: &str,
    value: revm::primitives::U256,
    gas: revm::primitives::U256,
    gas_price: Option<revm::primitives::U256>,
    nonce: Option<revm::primitives::U256>,
) -> Result<crate::web::json::Json, String> {
    use crate::web::json::Json;
    let (Some(to), Some(caller)) = (to.filter(|to| !to.is_empty()), caller.filter(|caller| !caller.is_empty())) else {
        return Err("fork needs a driver transaction: supply --to and --from".to_string());
    };
    let (Some(gas_price), Some(nonce)) = (gas_price, nonce) else {
        return Err("supply --nonce and --gas-price for the fork driver; neither is guessed".to_string());
    };
    for address in [to, caller] {
        let hex_ok = address.strip_prefix("0x").is_some_and(|digits| digits.len() == 40 && digits.bytes().all(|byte| byte.is_ascii_hexdigit()));
        if !address.starts_with("0x") || address.chars().count() != 42 || !hex_ok {
            return Err("driver addresses must be 20-byte 0x-prefixed hex".to_string());
        }
    }
    let data_ok = data.strip_prefix("0x").is_some_and(|digits| crate::cheatcodes::util::fromhex(digits).is_ok());
    if !data_ok {
        return Err("driver data must be 0x-prefixed even-length hex".to_string());
    }
    if gas.is_zero() {
        return Err("driver quantities must be non-negative and gas must be positive".to_string());
    }
    Ok(Json::obj([
        ("to", Json::from(to)),
        ("caller", Json::from(caller)),
        ("data", Json::from(data)),
        ("value", Json::from(format!("{value:#x}"))),
        ("gas_limit", Json::word(gas)),
        ("gas_price", Json::from(format!("{gas_price:#x}"))),
        ("max_priority_fee_per_gas", Json::Null),
        ("access_list", Json::Arr(vec![])),
        ("blob_hashes", Json::Arr(vec![])),
        ("max_fee_per_blob_gas", Json::Null),
        ("nonce", Json::word(nonce)),
        ("chain_id", Json::from(1u64)),
        ("tx_type", Json::from(0u64)),
        ("commit", Json::Bool(true)),
    ]))
}

/// `_mainnet_project`: exact build-info, or an empty project for raw bytecode.
pub fn mainnet_project(contracts: Option<&str>) -> Result<crate::artifact::Project, String> {
    match contracts {
        Some(path) if !path.is_empty() => crate::importer::load_build_info(std::path::Path::new(path)).map_err(|error| error.message),
        _ => Ok(crate::artifact::Project::new(Default::default(), Default::default(), Default::default(), String::new())),
    }
}

fn rpc_from_env(name: Option<&str>) -> Result<String, String> {
    let Some(name) = name.filter(|name| !name.is_empty()) else {
        return Err("supply --rpc-env with the name of an RPC environment variable".to_string());
    };
    match std::env::var(name) {
        Ok(value) if !value.is_empty() => Ok(value),
        _ => Err("the RPC environment variable is not set or is empty".to_string()),
    }
}

/// `_prepare_mainnet`: a plan from a capture or the RPC, its baseline, and the capture.
pub fn prepare_mainnet(
    kind: &str,
    rpc_env: Option<&str>,
    tx_hash: Option<&str>,
    block: Option<u64>,
    offline: Option<&str>,
    capture: Option<&str>,
) -> Result<(crate::fork::ForkPlan, Option<crate::fork::BaselineResult>), String> {
    if capture.is_some_and(|capture| !capture.is_empty()) && kind != "replay" {
        return Err("capture requires a replay baseline".to_string());
    }
    let (mut plan, baseline) = if let Some(offline) = offline.filter(|offline| !offline.is_empty()) {
        if kind != "replay" || rpc_env.is_some_and(|value| !value.is_empty()) || tx_hash.is_some_and(|value| !value.is_empty()) {
            return Err("--offline cannot be combined with a transaction hash or --rpc-env".to_string());
        }
        let mut plan = crate::fork::load_capture(std::path::Path::new(offline))?;
        if plan.target().is_none() {
            return Err("the capture has no replay transaction".to_string());
        }
        let baseline = plan.run_baseline(None, None, false, true).map_err(|error| error.message())?;
        (plan, Some(baseline))
    } else {
        if kind == "replay" && tx_hash.is_none_or(str::is_empty) {
            return Err("replay needs a transaction hash or --offline BUNDLE".to_string());
        }
        if kind == "fork" && block.is_none() {
            return Err("fork needs a block number".to_string());
        }
        let rpc_url = rpc_from_env(rpc_env)?;
        let redact = |message: String| message.replace(&rpc_url, "[RPC endpoint redacted]");
        if kind == "replay" {
            let mut plan = crate::fork::prepare_replay(&rpc_url, tx_hash.unwrap_or_default()).map_err(|error| redact(error.0))?;
            let baseline = plan.run_baseline(None, None, false, true).map_err(|error| redact(error.message()))?;
            (plan, Some(baseline))
        } else {
            let plan = crate::fork::prepare_fork(&rpc_url, block.unwrap_or_default()).map_err(|error| redact(error.0))?;
            (plan, None)
        }
    };
    if let Some(capture) = capture.filter(|capture| !capture.is_empty()) {
        let baseline = baseline.as_ref().expect("replay has a baseline");
        crate::fork::save_capture(std::path::Path::new(capture), &plan, baseline, None, false)?;
    }
    let _ = &mut plan;
    Ok((plan, baseline))
}

/// `cmd_mainnet`: `chasm replay` / `chasm fork`.
fn cmd_mainnet(parsed: &Parsed) -> i32 {
    let command = parsed.command.clone();
    let value = |key: &str| parsed.value(key).map(String::as_str);
    let result = (|| -> Result<i32, String> {
        let mut target = None;
        if command == "fork" {
            let quantity = |key: &str, default: Option<revm::primitives::U256>| -> Result<Option<revm::primitives::U256>, String> {
                match value(key) {
                    None => Ok(default),
                    Some(text) => cli_quantity(text).map(Some).ok_or_else(|| "expected a decimal or hex integer".to_string()),
                }
            };
            target = Some(fork_transaction(
                value("to"),
                value("caller"),
                value("data").unwrap_or("0x"),
                quantity("value", Some(revm::primitives::U256::ZERO))?.unwrap_or_default(),
                quantity("gas", Some(revm::primitives::U256::from(3_000_000u64)))?.unwrap_or_default(),
                quantity("gas_price", None)?,
                quantity("nonce", None)?,
            )?);
        }
        let project = mainnet_project(value("contracts"))?;
        let block = value("block").and_then(cli_quantity).and_then(|value| u64::try_from(value).ok());
        let positional = parsed.positionals.first().map(String::as_str);
        let (plan, baseline) = prepare_mainnet(&command, value("rpc_env"), positional, block, value("offline"), value("capture"))?;
        let baseline_report = baseline.as_ref().map(|baseline| baseline.report.clone());
        let mut session = crate::session::evm::LiveSession::from_fork_plan(project, plan, target, baseline_report.clone())?;
        if let Some(report) = &baseline_report {
            crate::rich::print_plain("Baseline replay report");
            crate::rich::print_pretty(report);
        }
        install_condition_hook(&mut session);
        session.set_cheats(Box::new(crate::commands::live_seams::SessionCheats::default()));
        session.start_fork_target()?;
        let first = session.run(crate::session::policy::StepMode::Stepi, 1, None).ok();
        if first.is_none() {
            crate::rich::print("[bold red]timed out waiting for the script to reach contract code[/bold red]");
            return Ok(1);
        }
        let mut commands = crate::commands::processor::CommandProcessor::new(session);
        crate::commands::live_seams::install(&mut commands);
        commands.restart = Some(Box::new(crate::commands::live_seams::ForkRestart));
        Ok(frontend(parsed, commands, first))
    })();
    match result {
        Ok(code) => code,
        Err(message) => {
            let endpoint = value("rpc_env").and_then(|name| std::env::var(name).ok()).filter(|endpoint| !endpoint.is_empty());
            let message = match endpoint {
                Some(endpoint) => message.replace(&endpoint, "[RPC endpoint redacted]"),
                None => message,
            };
            crate::rich::print_plain(&format!("{command} failed: {message}"));
            1
        }
    }
}
