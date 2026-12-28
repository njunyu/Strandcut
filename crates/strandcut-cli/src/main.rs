//! Thin binary shim; all logic lives in the library so it is
//! covered by in-process tests (see docs/quality.md coverage spec).

fn main() -> std::process::ExitCode {
    strandcut_cli::main_entry()
}
