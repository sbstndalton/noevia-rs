//! `release-checks <check> <args…>`: the check scripts' command lines, outputs and exit codes.
//!
//!   release-checks services-rs-pins <assembled-tree> <lock> [<base-lock>]    = check-services-rs-pins.sh
//!   release-checks egress-ref [--rs-ref|--noevia] <EGRESS_RS_VERSION> <cand>  = check-egress-ref.sh
//!                  (the repository is CHECK_EGRESS_REPO, else the current checkout's top level)
//!   release-checks egress-profile [--project-root DIR] < rendered.json        = check-egress-native-profile.py
//!                  (DIR defaults to the current checkout's top level)
//!   release-checks mains-pins <services-dir> <rs-ref> <rs-sha256>              = check-mains-assemble.sh's
//!                  Services Dockerfile pin rewrite (in place) and its ::notice:: line
//!
//! Exit codes are each script's own (a missing required argument is bash's 1); 2 is also a usage error of this
//! binary or an unreadable lock (the scripts' sed under `set -e`), with a `release-checks: ` line on stderr.
//! egress-ref without CHECK_EGRESS_REPO and outside a checkout exits 1 here (the script: git's 128).
#![forbid(unsafe_code)]

use release_checks::{egress_profile, egress_ref, mains, services_pins};
use std::io::Read;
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
        return usage(err, "usage: release-checks <services-rs-pins|egress-ref|egress-profile|mains-pins> <args...>");
    };
    match cmd.as_str() {
        "services-rs-pins" => services_rs_pins(rest, out, err),
        "egress-ref" => egress_ref_cmd(rest, out, err),
        "egress-profile" => egress_profile_cmd(rest, out, err),
        "mains-pins" => mains_pins_cmd(rest, out, err),
        other => usage(err, &format!("unknown check {other}")),
    }
}

fn services_rs_pins(args: &[String], out: &mut impl Write, err: &mut impl Write) -> u8 {
    let (Some(tree), Some(lock)) = (
        args.first().filter(|a| !a.is_empty()),
        args.get(1).filter(|a| !a.is_empty()),
    ) else {
        // The script's `${1:?}` / `${2:?}`: bash exits 1.
        let _ = usage(
            err,
            "usage: release-checks services-rs-pins <assembled-tree> <lock> [<base-lock>]",
        );
        return 1;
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

fn egress_ref_cmd(args: &[String], out: &mut impl Write, err: &mut impl Write) -> u8 {
    let answer = match egress_ref::parse_args(args) {
        Err(a) => a,
        Ok((mode, built, cand)) => {
            let repo = match std::env::var_os("CHECK_EGRESS_REPO").filter(|r| !r.is_empty()) {
                Some(r) => Some(std::path::PathBuf::from(r)),
                None => toplevel(),
            };
            let Some(repo) = repo else {
                let _ = writeln!(
                    err,
                    "check-egress-ref: not inside a git checkout (set CHECK_EGRESS_REPO)"
                );
                return 1;
            };
            egress_ref::check(&egress_ref::ProcessGit { repo }, mode, built, cand)
        }
    };
    if !answer.stdout.is_empty() {
        let _ = writeln!(out, "{}", answer.stdout);
    }
    if !answer.stderr.is_empty() {
        let _ = writeln!(err, "{}", answer.stderr);
    }
    answer.code
}

/// `git rev-parse --show-toplevel` of the working directory.
fn toplevel() -> Option<std::path::PathBuf> {
    let o = std::process::Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8(o.stdout).ok()?;
    let line = text.trim_end_matches('\n');
    (o.status.success() && !line.is_empty()).then(|| std::path::PathBuf::from(line))
}

fn egress_profile_cmd(args: &[String], out: &mut impl Write, err: &mut impl Write) -> u8 {
    // argparse: --project-root DIR or --project-root=DIR (the last one wins); anything else is a usage error (2).
    let mut root: Option<std::path::PathBuf> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if let Some(v) = a.strip_prefix("--project-root=") {
            root = Some(v.into());
        } else if a == "--project-root" {
            let Some(v) = it.next() else {
                return usage(err, "egress-profile: --project-root expects one argument");
            };
            root = Some(v.into());
        } else {
            return usage(err, &format!("egress-profile: unrecognized arguments: {a}"));
        }
    }
    let Some(root) = root.or_else(toplevel) else {
        return usage(
            err,
            "egress-profile: not inside a git checkout (pass --project-root)",
        );
    };
    let Ok(cwd) = std::env::current_dir() else {
        return usage(err, "egress-profile: no working directory");
    };
    let mut input = Vec::new();
    if std::io::stdin().read_to_end(&mut input).is_err() {
        return usage(err, "egress-profile: cannot read stdin");
    }
    let (code, line) = egress_profile::run(&input, &root, &cwd);
    if code == 0 {
        let _ = writeln!(out, "{line}");
    } else {
        let _ = writeln!(err, "{line}");
    }
    code
}

fn mains_pins_cmd(args: &[String], out: &mut impl Write, err: &mut impl Write) -> u8 {
    let (Some(dir), Some(rs), Some(sum)) = (args.first(), args.get(1), args.get(2)) else {
        return usage(
            err,
            "usage: release-checks mains-pins <services-dir> <rs-ref> <rs-sha256>",
        );
    };
    if !release_checks::text::is_lower_hex(rs.as_bytes(), 40, 40)
        || !release_checks::text::is_lower_hex(sum.as_bytes(), 64, 64)
    {
        return usage(
            err,
            "mains-pins: the rs ref must be 40 hex and its sha256 64 hex",
        );
    }
    match mains::rewrite_tree(Path::new(dir), rs, sum) {
        Ok(lagging) => {
            if let Some(line) = mains::notice(&lagging, rs) {
                let _ = writeln!(out, "{line}");
            }
            0
        }
        Err(e) => usage(err, &format!("mains-pins: {e}")),
    }
}
