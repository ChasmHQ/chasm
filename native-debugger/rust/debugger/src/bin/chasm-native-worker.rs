//! `chasm-web-debugger/1` over stdio: the native `python -m chasm_debugger.web_service`.
//!
//! stdout carries protocol lines only. Nothing in the native build prints to stdout
//! outside the runners, so no descriptor juggling is needed to keep it clean.

fn main() {
    let stdin = std::io::stdin();
    let mut input = stdin.lock();
    let stdout = std::io::stdout();
    let mut output = stdout.lock();
    let _ = chasm_debugger::web::service::serve(&mut input, &mut output);
}
