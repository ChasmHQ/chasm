//! `chasm mcp`, natively: the Model Context Protocol server over stdio.

fn main() {
    let stdin = std::io::stdin();
    let mut input = stdin.lock();
    let stdout = std::io::stdout();
    let mut output = stdout.lock();
    let _ = chasm_debugger::mcp::serve(&mut input, &mut output);
}
