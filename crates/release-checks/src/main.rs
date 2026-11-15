//! `release-checks <check> <args…>`: the check scripts' command lines, outputs and exit codes.
//!
//!   release-checks services-rs-pins <assembled-tree> <lock> [<base-lock>]    = check-services-rs-pins.sh
//!
//! Exit codes are each script's own; 2 is also a usage error or an unreadable input (the scripts' sed under
//! `set -e`), with a `release-checks: ` line on stderr.
#![forbid(unsafe_code)]

use release_checks::services_pins;
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut out = std::io::stdout().lock();
    let mut err = std::io::stderr().lock();
    let code = run(&args, &mut out, &mut err);
    let _ = out.flush();
    ExitCode::from(code)
}

fn usage(err: &mut impl Write, text: &str) -> u8 {
    let _ = writeln!(err, "release-checks: {text}");
    2
}

fn run(args: &[String], out: &mut impl Write, err: &mut impl Write) -> u8 {
    let Some((cmd, rest)) = args.split_first() else {
        return usage(err, "usage: release-checks <services-rs-pins> <args...>");
    };
    match cmd.as_str() {
        "services-rs-pins" => services_rs_pins(rest, out, err),
        other => usage(err, &format!("unknown check {other}")),
    }
}

fn services_rs_pins(args: &[String], out: &mut impl Write, err: &mut impl Write) -> u8 {
    let (Some(tree), Some(lock)) = (args.first().filter(|a| !a.is_empty()), args.get(1).filter(|a| !a.is_empty())) else {
        return usage(err, "usage: release-checks services-rs-pins <assembled-tree> <lock> [<base-lock>]");
    };
    let base = args.get(2).filter(|a| !a.is_empty()).map(Path::new);
    match services_pins::check(&services_pins::Disk, Path::new(tree), Path::new(lock), base) {
        Ok(services_pins::Outcome::Pass(line)) => {
            let _ = writeln!(out, "{line}");
            0
        }
        Ok(services_pins::Outcome::Refused(text)) => {
            let _ = writeln!(out, "::error::{text}");
            1
        }
        Err(services_pins::Error::Io(p)) => usage(err, &format!("cannot read {}", p.display())),
    }
}
