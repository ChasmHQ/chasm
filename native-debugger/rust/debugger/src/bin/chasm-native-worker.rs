//! `chasm-web-debugger/1` over stdio: the native `python -m chasm_debugger.web_service`.
//!
//! stdout carries protocol lines only when using the legacy stdio transport.

fn main() {
    #[cfg(windows)]
    if let Some(option) = std::env::args_os().nth(1) {
        if option != "--pipe" {
            std::process::exit(2);
        }
        let mut args = std::env::args_os();
        let _ = args.next();
        let _ = args.next();
        let Some(name) = args.next() else { std::process::exit(2) };
        let Some(parent_option) = args.next() else { std::process::exit(2) };
        let Some(parent_pid) = args.next().and_then(|pid| pid.to_str().and_then(|pid| pid.parse::<u32>().ok())) else {
            std::process::exit(2);
        };
        if parent_option != "--parent-pid" || parent_pid == 0 || args.next().is_some()
            || !name.to_string_lossy().starts_with(r"\\.\pipe\chasm-debugger-") {
            std::process::exit(2);
        }
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
            std::process::exit(2);
        };
        let runtime = std::sync::Arc::new(runtime);
        let Ok(pipe) = (|| {
            let _entered = runtime.enter();
            tokio::net::windows::named_pipe::ClientOptions::new().open(name)
        })() else { std::process::exit(2) };
        use std::os::windows::io::AsRawHandle;
        let mut server_pid = 0;
        if unsafe { windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut server_pid) } == 0
            || server_pid != parent_pid {
            std::process::exit(3);
        }
        let (input, output) = tokio::io::split(pipe);
        let bridge = chasm_debugger::web::owned_rpc::RpcBridge::new(input, output, runtime);
        let _ = chasm_debugger::web::service::serve_owned(bridge);
        return;
    }
    let stdin = std::io::stdin();
    let mut input = stdin.lock();
    let stdout = std::io::stdout();
    let mut output = stdout.lock();
    let _ = chasm_debugger::web::service::serve(&mut input, &mut output);
}
