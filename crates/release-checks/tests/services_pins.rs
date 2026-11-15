//! check-services-rs-pins.sh: the script's own test cases (noevia deploy/tools/test-check-services-rs-pins.sh, all
//! eleven) through the library and the binary, then a differential against the script itself
//! (`fixtures/check-services-rs-pins.sh`, verbatim at `fixtures/noevia.ref`) over generated trees and locks: the
//! same stdout and the same exit code for every case. The differential skips with a note without bash.
#![cfg(unix)]

use release_checks::services_pins::{check, Disk, Outcome, SERVICES};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn rep(c: char, n: usize) -> String {
    std::iter::repeat_n(c, n).collect()
}

struct Case {
    dir: tempfile::TempDir,
}

impl Case {
    fn new() -> Option<Case> {
        tempfile::tempdir().ok().map(|dir| Case { dir })
    }
    fn p(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }
    /// Every sidecar Dockerfile with this ARG text after `FROM rust`.
    fn tree_raw(&self, body: &str) {
        let _ = fs::remove_dir_all(self.p("tree"));
        for s in SERVICES {
            let d = self.p(&format!("tree/services/{s}"));
            fs::create_dir_all(&d).ok();
            fs::write(d.join("Dockerfile"), format!("FROM rust\n{body}")).ok();
        }
    }
    fn tree(&self, r: &str, s: &str) {
        self.tree_raw(&format!(
            "ARG NOEVIA_RS_REF={r}\nARG NOEVIA_RS_SHA256={s}\n"
        ));
    }
    fn write(&self, rel: &str, text: &str) {
        fs::write(self.p(rel), text).ok();
    }
}

fn lock_text(rs: &str, rs_sum: &str, services: &str, extra: Option<(&str, &str)>) -> String {
    let mut t =
        format!("NOEVIA_RS_REF={rs}\nNOEVIA_RS_SHA256={rs_sum}\nNOEVIA_SERVICES_REF={services}\n");
    if let Some((r, s)) = extra {
        t.push_str(&format!(
            "NOEVIA_SERVICES_RS_REF={r}\nNOEVIA_SERVICES_RS_SHA256={s}\n"
        ));
    }
    t
}

fn run(c: &Case, base: Option<&str>) -> Outcome {
    let base_p = base.map(|b| c.p(b));
    match check(&Disk, &c.p("tree"), &c.p("l"), base_p.as_deref()) {
        Ok(o) => o,
        Err(e) => Outcome::Refused(format!("io error {e:?}")),
    }
}

fn refused_with(o: &Outcome, needle: &str) -> bool {
    matches!(o, Outcome::Refused(t) if t.contains(needle))
}

#[test]
fn the_scripts_own_cases() {
    let Some(c) = Case::new() else { return };
    let (a, b, cc) = (rep('a', 40), rep('b', 40), rep('c', 40));
    let (sa, sb, sc) = (rep('1', 64), rep('2', 64), rep('3', 64));
    let (s1, s2) = (rep('d', 40), rep('e', 40));
    c.write("base", &lock_text(&b, &sb, &s1, None));

    c.tree(&b, &sb);
    c.write("l", &lock_text(&b, &sb, &s2, None));
    assert_eq!(
        run(&c, None),
        Outcome::Pass(format!(
            "services Dockerfile rs pins match NOEVIA_RS keys ({b})"
        ))
    );
    c.tree(&a, &sa);
    assert!(refused_with(
        &run(&c, None),
        "NOEVIA_RS_REF != release/versions.lock NOEVIA_RS_REF"
    ));
    c.tree(&b, &sc);
    assert!(refused_with(&run(&c, None), "NOEVIA_RS_SHA256 !="));

    c.tree(&a, &sa);
    c.write(
        "l",
        &lock_text(&b, &sb, &s1, Some((a.as_str(), sa.as_str()))),
    );
    assert_eq!(
        run(&c, Some("base")),
        Outcome::Pass(format!(
            "services Dockerfile rs pins match NOEVIA_SERVICES_RS keys ({a})"
        ))
    );
    c.tree(&b, &sb);
    assert!(refused_with(
        &run(&c, Some("base")),
        "NOEVIA_SERVICES_RS_REF"
    ));
    c.tree(&cc, &sc);
    assert!(refused_with(
        &run(&c, Some("base")),
        "NOEVIA_SERVICES_RS_REF"
    ));
    c.tree(&a, &sc);
    assert!(refused_with(&run(&c, Some("base")), "NOEVIA_RS_SHA256"));
    c.tree(&a, &sa);
    assert!(refused_with(
        &run(&c, None),
        "base branch lock is unavailable"
    ));
    c.write(
        "l",
        &lock_text(&b, &sb, &s2, Some((a.as_str(), sa.as_str()))),
    );
    assert!(refused_with(
        &run(&c, Some("base")),
        "NOEVIA_SERVICES_REF moved"
    ));
    c.write(
        "l",
        &lock_text(&b, &sb, &s1, Some((b.as_str(), sb.as_str()))),
    );
    c.tree(&b, &sb);
    assert!(refused_with(
        &run(&c, Some("base")),
        "remove the redundant services rs keys"
    ));
    c.write("l", &format!("NOEVIA_RS_REF={b}\nNOEVIA_RS_SHA256={sb}\nNOEVIA_SERVICES_REF={s1}\nNOEVIA_SERVICES_RS_REF={a}\n"));
    assert!(refused_with(&run(&c, Some("base")), "must both be set"));
}

#[test]
fn shell_quirks_are_kept() {
    let Some(c) = Case::new() else { return };
    let (b, sb, s1) = (rep('b', 40), rep('2', 64), rep('d', 40));
    c.write("l", &lock_text(&b, &sb, &s1, None));
    // A later, empty ARG line vanishes in $(…): the script passes it, so does the port.
    c.tree_raw(&format!(
        "ARG NOEVIA_RS_REF={b}\nARG NOEVIA_RS_REF=\nARG NOEVIA_RS_SHA256={sb}\n"
    ));
    assert!(matches!(run(&c, None), Outcome::Pass(_)));
    // Two non-empty values join with a newline: never equal to the pin.
    c.tree_raw(&format!(
        "ARG NOEVIA_RS_REF={b}\nARG NOEVIA_RS_REF={b}\nARG NOEVIA_RS_SHA256={sb}\n"
    ));
    assert!(refused_with(
        &run(&c, None),
        "model-manager/Dockerfile NOEVIA_RS_REF"
    ));
    // CRLF keeps the CR in the value.
    c.tree_raw(&format!(
        "ARG NOEVIA_RS_REF={b}\r\nARG NOEVIA_RS_SHA256={sb}\r\n"
    ));
    assert!(refused_with(&run(&c, None), "NOEVIA_RS_REF !="));
    // The last lock line wins; a missing Dockerfile is named.
    c.tree(&b, &sb);
    c.write(
        "l",
        &format!("NOEVIA_RS_REF=x\n{}", lock_text(&b, &sb, &s1, None)),
    );
    assert!(matches!(run(&c, None), Outcome::Pass(_)));
    fs::remove_file(c.p("tree/services/docling/Dockerfile")).ok();
    assert_eq!(
        run(&c, None),
        Outcome::Refused("services/docling/Dockerfile missing from the assembled tree".into())
    );
    // A missing lock is an input error, not a refusal.
    assert!(check(&Disk, &c.p("tree"), &c.p("nope"), None).is_err());
}

fn bin(args: &[&Path]) -> Option<Output> {
    Command::new(env!("CARGO_BIN_EXE_release-checks"))
        .arg("services-rs-pins")
        .args(args)
        .output()
        .ok()
}

fn script(args: &[&Path]) -> Option<Output> {
    let s = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/check-services-rs-pins.sh");
    Command::new("bash")
        .arg(s)
        .args(args)
        .env("LC_ALL", "C")
        .output()
        .ok()
}

fn has_bash() -> bool {
    Command::new("bash")
        .arg("-c")
        .arg("true")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

#[test]
fn differential_against_the_script() {
    if !has_bash() {
        eprintln!("note: bash not installed, differential skipped");
        return;
    }
    let Some(c) = Case::new() else { return };
    let (a, b) = (rep('a', 40), rep('b', 40));
    let (sa, sb) = (rep('1', 64), rep('2', 64));
    let (s1, s2) = (rep('d', 40), rep('e', 40));
    let refs: Vec<String> = vec![
        a.clone(),
        b.clone(),
        String::new(),
        rep('A', 40),
        format!("{a}x"),
    ];
    let sums: Vec<String> = vec![sa.clone(), sb.clone(), String::new(), rep('1', 63)];
    let services_keys: Vec<Option<(String, String)>> = vec![
        None,
        Some((a.clone(), sa.clone())),
        Some((b.clone(), sb.clone())),
        Some((a.clone(), String::new())),
        Some((String::new(), sa.clone())),
        Some((rep('A', 40), sa.clone())),
        Some((a.clone(), sb.clone())),
    ];
    let bodies: Vec<String> = vec![
        String::new(),
        format!("ARG NOEVIA_RS_REF={b}\nARG NOEVIA_RS_REF=\n"),
        format!("ARG NOEVIA_RS_REF={a}\r\n"),
        format!(" ARG NOEVIA_RS_REF={a}\n"),
    ];
    let mut n = 0;
    for (ri, r) in refs.iter().enumerate() {
        for s in &sums {
            for sk in &services_keys {
                for (bi, body) in bodies.iter().enumerate() {
                    for services_ref in [&s1, &s2] {
                        for base in [None, Some("base"), Some("missing")] {
                            // Dockerfiles: the pin under test, with an odd body some of the time.
                            if bi == 0 {
                                c.tree(r, s);
                            } else {
                                c.tree_raw(&format!("{body}ARG NOEVIA_RS_SHA256={s}\n"));
                            }
                            if ri == 4 {
                                fs::remove_file(c.p("tree/services/laya/Dockerfile")).ok();
                            }
                            let extra = sk.as_ref().map(|(x, y)| (x.as_str(), y.as_str()));
                            c.write("l", &lock_text(&b, &sb, services_ref, extra));
                            c.write("base", &lock_text(&b, &sb, &s1, None));
                            let tree = c.p("tree");
                            let lock = c.p("l");
                            let base_p = base.map(|x| c.p(x));
                            let mut args: Vec<&Path> = vec![tree.as_path(), lock.as_path()];
                            if let Some(bp) = &base_p {
                                args.push(bp.as_path());
                            }
                            let (Some(want), Some(got)) = (script(&args), bin(&args)) else {
                                return;
                            };
                            assert_eq!(
                                (String::from_utf8_lossy(&got.stdout), got.status.code()),
                                (String::from_utf8_lossy(&want.stdout), want.status.code()),
                                "ref={r:?} sum={s:?} services_keys={sk:?} body={bi} services_ref={services_ref} base={base:?}"
                            );
                            n += 1;
                        }
                    }
                }
            }
        }
    }
    // Unreadable lock: both exit 2 with nothing on stdout.
    let missing = c.p("no-lock");
    let tree = c.p("tree");
    if let (Some(want), Some(got)) = (
        script(&[tree.as_path(), missing.as_path()]),
        bin(&[tree.as_path(), missing.as_path()]),
    ) {
        assert_eq!(
            (got.stdout, got.status.code()),
            (want.stdout, want.status.code())
        );
    }
    eprintln!("differential: {n} cases equal");
    assert!(n > 0);
}
