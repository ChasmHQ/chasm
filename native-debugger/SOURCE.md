# Native debugger source

This directory contains the Rust workspace source and lockfile from the standalone
`ChasmHQ/debugger` repository at commit `021df3c2212247b17c93157b6844c5ca33b4abc0`
(branch `rust-debugger-parity`). Local integration fixes to session/restart handling,
transaction outcome reporting and fork/RPC validation have since diverged from that
commit. Corresponding fixes and targeted tests, including structured execution outcomes,
have been applied selectively to the standalone working tree. Consult both diffs and parity
tests before assuming versions match. Neither working tree has been committed by this
synchronization. The static CLI help fixtures
are from the same standalone commit. The Python worker and
offline example assets already bundled in `../debugger/` remain separate and are not
replaced by this snapshot.

Build the two executables offline from this directory with the repository's constrained
Cargo wrapper. Development builds are resolved from `target/<profile>/`; installed
builds require the CLI and worker to be staged in Chasm's own native debugger payload.
The native worker uses the same `chasm-web-debugger/1` JSONL contract as the Python
worker; the desktop selects the native worker by default. Python remains an explicitly
selected compatibility worker and is not a fallback for a missing native payload.
