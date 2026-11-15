//! `remote-services [--list|--probe]`: native port of noevia deploy/tools/remote-services.sh run as a program (not
//! wired). Reads `NOEVIA_REMOTE_ENV_FILE` first, as the script's main block does. Extra commands answer the
//! script's functions that `deploy/preflight/up.sh` and `deploy/tools/sidecar-restart-alert.sh` source:
//!   --probe-one SERVICE      `remote_probe`: `state|detail`
//!   --machine SERVICE        `remote_machine`
//!   --local-service ROLE     `remote_local_service` (nothing for an unknown name)
//!   --legacy-name ROLE       `remote_legacy_name` (nothing for an unknown name)
//! Exit 0 (the report is advisory), 64 on a usage error.

use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::process::ExitCode;

use remote_services::{legacy_name, load_env, local_service, machine, probe, report, services, Env, Network};

const USAGE: &str =
    "usage: remote-services [--list|--probe|--probe-one SERVICE|--machine SERVICE|--local-service ROLE|--legacy-name ROLE]";

fn line(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(bytes);
    out.push(b'\n');
}

fn warn(w: Vec<u8>) {
    let mut e = w;
    e.push(b'\n');
    let _ = std::io::stderr().write_all(&e);
}

fn main() -> ExitCode {
    let mut env = Env::from_process();
    load_env(&mut env);
    let args: Vec<Vec<u8>> = std::env::args_os().skip(1).map(|a| a.as_bytes().to_vec()).collect();
    let first = args.first().map(Vec::as_slice);
    let second = args.get(1).map(Vec::as_slice);
    let mut out = Vec::new();
    match (first, second) {
        (None | Some(b"--probe"), _) => out = report(&env, &Network, &mut warn),
        (Some(b"--list"), _) => {
            let (roles, warnings) = services(&env);
            warnings.into_iter().for_each(warn);
            roles.iter().for_each(|r| line(&mut out, r.as_bytes()));
        }
        (Some(b"--probe-one"), Some(svc)) => line(&mut out, &probe(&env, svc, &Network, &mut warn).line()),
        (Some(b"--machine"), Some(svc)) => line(&mut out, &machine(&env, svc)),
        (Some(b"--local-service"), Some(role)) => {
            if let Some(s) = local_service(role) {
                line(&mut out, s.as_bytes());
            }
        }
        (Some(b"--legacy-name"), Some(role)) => {
            if let Some(s) = legacy_name(role) {
                line(&mut out, s.as_bytes());
            }
        }
        _ => {
            warn(USAGE.as_bytes().to_vec());
            return ExitCode::from(64);
        }
    }
    let mut stdout = std::io::stdout().lock();
    if stdout.write_all(&out).and_then(|()| stdout.flush()).is_err() {
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}
