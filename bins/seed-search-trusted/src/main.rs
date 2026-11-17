//! `seed-search-trusted <previous-model-manager-image> <llamacpp-config-dir> [--force]`: native port of noevia
//! deploy/tools/seed-search-trusted.sh run as a program (not wired). Exit 0 written or left unchanged, 1 nothing
//! written, 2 usage error.

use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::process::ExitCode;

use seed_search_trusted::{program, CliDocker};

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
