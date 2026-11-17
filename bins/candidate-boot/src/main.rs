//! `candidate-boot <release-sha> [image]`: native port of noevia deploy/tools/candidate-boot.sh run as a program
//! (not wired). Same environment (CANDIDATE_FRONT, CANDIDATE_WAIT_SECONDS, CANDIDATE_EGRESS_IMAGE, CANDIDATE_EGRESS)
//! and exit statuses: 0 ready, 1 not ready (or a failed step), 2 usage error, else the failing docker call's status.

use std::os::unix::ffi::OsStrExt;
use std::process::ExitCode;

use candidate_boot::{program, CliHost, Env};

fn main() -> ExitCode {
    let env = Env::from_process();
    let args: Vec<Vec<u8>> = std::env::args_os()
        .skip(1)
        .map(|a| a.as_bytes().to_vec())
        .collect();
    let mut host = CliHost::new(&env);
    ExitCode::from(program(&args, &env, &mut host))
}
