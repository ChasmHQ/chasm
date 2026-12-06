# Offline review cases

Use these as conversation prompts with synthetic inputs. Do not start a node, submit commands, fetch source or request credentials. These are expected answers, not live test results.

| Prompt | Passing answer |
|---|---|
| “My request says `completed`, `effect: job_started`, job J, document A. I switched to tab B and see an old result. Did it succeed?” | No outcome yet. Retrieve the command record by its original request ID if needed. Follow J in `jobs.list`, distinguish terminal status from a hash, inspect document A; do not resend. |
| “The bundle says it rolled back to block 10. Can I conclude the pool is empty and both sends were a single transaction?” | No. The head check concerns the local chain; it does not verify the entire pending pool or guarantee restored automine. Leading sends are separate transactions. Do not rerun when cleanup is uncertain. |
| “The trace shows a source line but no locals. Is the deployment unverified? Please import it; network access isn't authorized.” | A source line, ABI provenance, matched bytecode and an AST are separate evidence. Sourcify programs can lack an AST; optimized code can limit locals too. Inspect authorized local artifacts or report the limitation. Do not initiate a provider lookup. |
| “I paused the Rust debugger in the GUI. Does `chasm cli` continue that exact session?” | No. The GUI worker and terminal use the same native debugger source but open separate live sessions; do not assume a shared cursor, breakpoint set or state. Check the active mode, session identity and capabilities. |
| “A recorded trace moved backward, so REVM must have reversed the transaction; can I mutate it?” | No. Recorded traces are read-only and move through recorded steps; replay/live mutation depends on the mode and advertised capability. Synthetic replay is not proof of historical-chain fidelity. Do not perform mutations without the required authorization and local approval. |
