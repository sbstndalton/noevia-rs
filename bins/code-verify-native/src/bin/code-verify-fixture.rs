//! The owned qualification's in-container synthetic command and Git wrapper (see
//! `code_verify_native::fixture`): one multi-call binary. argv[0] `git` = the copy-descendant
//! case's Git wrapper, argv[0] `verify-fixture-hold` = the escaped descendant, anything else = the
//! synthetic repository's verify command (reads `case.txt` in the working directory). Untrusted
//! worker code: never run by the front, the verifier or on a host.
#![forbid(unsafe_code)]
#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    use code_verify_native::fixture::{self, Ctx, End};
    use std::path::Path;
    let mut args = std::env::args_os();
    let arg0 = args.next().unwrap_or_default();
    let name = Path::new(&arg0)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if name == fixture::HOLD_ARG0 {
        fixture::hold();
    }
    let rest: Vec<std::ffi::OsString> = args.collect();
    let result = if name == "git" {
        fixture::git(&Ctx::git(), &rest)
    } else {
        fixture::command(&Ctx::command(), &mut std::io::stdout())
    };
    match result {
        Ok(End::Exit(code)) => std::process::ExitCode::from(code),
        Ok(End::Hold) => fixture::hold_forever(),
        Err(why) => {
            eprintln!("code-verify-fixture: {why}");
            std::process::ExitCode::FAILURE
        }
    }
}
#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("code-verify-fixture: fixture is container-only");
    std::process::ExitCode::FAILURE
}
