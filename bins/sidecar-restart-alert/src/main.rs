//! `sidecar-restart-alert [--ack] [--dry-run] [--strict] [--prefix P] [--state FILE] [--oneshot NAME]...
//! [--oneshot-max N]`: native port of noevia deploy/tools/sidecar-restart-alert.sh run as a program (not wired).
//! Exit 0 ok, 1 the state file could not be written, 2 docker failure, 64 usage error.

use std::os::unix::ffi::OsStrExt;
use std::process::ExitCode;

use remote_services::Network;
use sidecar_restart_alert::{path_var, program, CliHost, Env};

fn main() -> ExitCode {
    let env = Env::from_process();
    let args: Vec<Vec<u8>> = std::env::args_os().skip(1).map(|a| a.as_bytes().to_vec()).collect();
    let mut host = CliHost::new(&path_var(), Network, false);
    ExitCode::from(program(&args, &env, &mut host))
}
