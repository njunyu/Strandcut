//! Thin binary shim; all logic lives in the library so it is
//! covered by in-process tests (see docs/quality.md coverage spec).

// Test-only exemption: unix-only unit tests leave imports/helpers/variables
// unused on Windows. Non-test builds still run with -D warnings.
#![cfg_attr(test, allow(dead_code, unused_imports, unused_variables, unused_mut))]

fn main() -> std::process::ExitCode {
    strandcut_cli::main_entry()
}
