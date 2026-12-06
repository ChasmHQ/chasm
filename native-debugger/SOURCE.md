# Native debugger source

This directory contains the Rust workspace source and lockfile from the standalone
`ChasmHQ/debugger` repository at commit `021df3c2212247b17c93157b6844c5ca33b4abc0`
(branch `rust-debugger-parity`). Two module comments were corrected locally to reflect
that fork and replay are implemented, and a trailing blank line was removed; executable
logic has not been changed in this snapshot. The Python worker and offline example assets
already bundled in `../debugger/` remain separate and are not replaced by this snapshot.

Build the two executables offline from this directory with the repository's constrained
Cargo wrapper. Development builds are resolved from `target/<profile>/`; installed
builds require the CLI and worker to be staged in Chasm's own native debugger payload.
The native worker uses the same `chasm-web-debugger/1` JSONL contract as the Python
worker; the desktop selects the native worker by default. Python remains an explicitly
selected compatibility worker and is not a fallback for a missing native payload.
