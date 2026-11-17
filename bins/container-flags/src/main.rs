//! `container-flags [--keys] <container> [KEY...]`: native port of noevia deploy/tools/flags.sh (not wired).
//! Exit 0 printed, 1 docker or JSON failure, 2 usage or refused key, 5 a value jq could not read.

use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::process::ExitCode;

use container_flags::{program, CliDocker};

fn main() -> ExitCode {
    let args: Vec<Vec<u8>> = std::env::args_os()
        .skip(1)
        .map(|a| a.as_bytes().to_vec())
        .collect();
    let run = program(&args, &mut CliDocker);
    let _ = std::io::stdout().lock().write_all(&run.stdout);
    let _ = std::io::stderr().lock().write_all(&run.stderr);
    ExitCode::from(run.status)
}
