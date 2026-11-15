//! Port of noevia `deploy/preflight/check.php` (the writable boot-storage, model-loader boundary and
//! native egress profile preflight that `up.sh` pipes the resolved Compose JSON through). Unused: the
//! released `up.sh` still runs the PHP file; this binary is for a later switch-over.
//!
//! Named differences from the PHP file: PHP warnings and notices (printed or not depending on the host's
//! php.ini display_errors) are never printed; `--config-json` and `--expect-env` name plain files (or
//! `-` for stdin), never a PHP stream wrapper such as `php://stdin`.

pub mod check;
pub mod json;
pub mod php;

use std::io::Read;

/// What one run printed and its exit code.
#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub code: i32,
}

const PROTECTED: &[u8] = b"/boot";
const UNREADABLE: &[u8] =
    b"BLOCKED: could not validate Compose JSON. Run on the Docker host with --config-json FILE (or - for stdin).\n";

/// preflightMain with the boot directory at /boot.
pub fn run(args: &[Vec<u8>], stdin: &mut dyn Read) -> Outcome {
    run_with(args, stdin, PROTECTED)
}

/// preflightMain with another protected directory (validateMounts' second parameter; tests).
pub fn run_with(args: &[Vec<u8>], stdin: &mut dyn Read, protected: &[u8]) -> Outcome {
    let mut out = Outcome::default();
    match main_checks(args, stdin, protected, &mut out) {
        Ok(code) => out.code = code,
        Err(check::Thrown) => {
            out.stderr.extend_from_slice(UNREADABLE);
            out.code = 1;
        }
    }
    out
}

fn main_checks(args: &[Vec<u8>], stdin: &mut dyn Read, protected: &[u8], out: &mut Outcome) -> Result<i32, check::Thrown> {
    use check::Thrown;
    let (Some(flag), Some(input)) = (args.first(), args.get(1)) else {
        return Err(Thrown);
    };
    if flag != b"--config-json" {
        return Err(Thrown);
    }
    let expected_file: &[u8] = match (args.len(), args.get(2), args.get(3)) {
        (4, Some(e), Some(file)) if e == b"--expect-env" => file.as_slice(),
        (2, _, _) => &b""[..],
        _ => return Err(Thrown),
    };
    let raw = if input == b"-" {
        let mut buf = Vec::new();
        stdin.read_to_end(&mut buf).map_err(|_| Thrown)?;
        buf
    } else {
        use std::os::unix::ffi::OsStrExt;
        std::fs::read(std::ffi::OsStr::from_bytes(input)).map_err(|_| Thrown)?
    };
    let config = json::decode(&raw).map_err(|_| Thrown)?;
    if config.as_arr().is_none() || php::empty(config.idx("services")) || config.idx("services").and_then(php::Val::as_arr).is_none() {
        return Err(Thrown);
    }
    let mut errors = check::validate_mounts(&config, protected)?;
    errors.extend(check::model_loader_boundary(&config)?);
    errors.extend(check::native_egress_profile(&config));
    if !errors.is_empty() {
        for e in errors {
            out.stderr.extend_from_slice(b"BLOCKED: ");
            out.stderr.extend_from_slice(&e);
            out.stderr.push(b'\n');
        }
        return Ok(1);
    }
    out.stdout.extend_from_slice(b"PASS: resolved writable mounts do not expose the protected boot directory/device.\n");
    if config.idx("services").and_then(|s| s.idx("model-loader")).is_some() {
        out.stdout.extend_from_slice(b"PASS: model-loader is token-gated and unreachable from the Diary sidecar.\n");
    }
    if !expected_file.is_empty() {
        let drift = check::env_key_drift(&config, expected_file, "web");
        for w in &drift {
            out.stderr.extend_from_slice(b"WARN: ");
            out.stderr.extend_from_slice(w);
            out.stderr.push(b'\n');
        }
        if drift.is_empty() {
            out.stdout.extend_from_slice(b"PASS: the web service declares every env key the repository ships.\n");
        }
    }
    Ok(0)
}
