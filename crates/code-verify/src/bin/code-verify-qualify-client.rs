//! `code-verify-qualify-client MODE HEAD`: the Rust measured caller of the native verifier's
//! qualification (core `code-sandbox/tests/native-verifier-client.cjs`). Runs only in the owned
//! client container (`NOEVIA_NATIVE_VERIFIER_QUALIFICATION=1`, Linux); prints the case line on
//! stdout and exits 0, or prints the failure on stderr and exits 1.

use code_verify::qualify::{self, Paths};
use std::process::ExitCode;

fn main() -> ExitCode {
    if std::env::var_os("NOEVIA_NATIVE_VERIFIER_QUALIFICATION").as_deref()
        != Some(std::ffi::OsStr::new("1"))
        || !cfg!(target_os = "linux")
    {
        eprintln!("Error: isolated qualification context required");
        return ExitCode::FAILURE;
    }
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let mode = args.first().map(String::as_str);
    let head = args.get(1).map(String::as_str);
    let mut out = std::io::stdout();
    match qualify::run(
        mode,
        head,
        &Paths::container(),
        Box::new(std::io::stdin()),
        &mut out,
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            eprintln!("{failure}");
            ExitCode::FAILURE
        }
    }
}
