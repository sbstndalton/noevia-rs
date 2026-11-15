//! check-egress-ref.sh: the script's own test (noevia deploy/tools/test-check-egress-ref.sh, all ten cases) run
//! against BOTH the verbatim script (`fixtures/check-egress-ref.sh`) and the binary over the same synthetic git
//! repository: the same exit code, stdout and stderr (the bash `${1:?}` lines differ in their prefix only, so for
//! a missing argument only the code is compared), plus the test's own expectations. Skips without git or bash.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn tool(name: &str) -> bool {
    Command::new(name)
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

struct Repo {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Repo {
    fn new() -> Option<Repo> {
        let dir = tempfile::tempdir().ok()?;
        let root = dir.path().join("r");
        std::fs::create_dir_all(root.join("deploy/egress-proxy")).ok()?;
        let r = Repo { _dir: dir, root };
        r.git(&["init", "-q"])?;
        Some(r)
    }
    fn git(&self, args: &[&str]) -> Option<String> {
        let o = Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HOME", self.root.parent().unwrap_or(Path::new("/")))
            .output()
            .ok()?;
        o.status
            .success()
            .then(|| String::from_utf8_lossy(&o.stdout).trim_end().to_owned())
    }
    fn commit_file(&self, rel: &str, body: &str, msg: &str) -> Option<String> {
        std::fs::write(self.root.join(rel), body).ok()?;
        self.git(&["add", "-A"])?;
        self.git(&["commit", "-qm", msg])?;
        self.git(&["rev-parse", "HEAD"])
    }
    fn df(&self, r: &str, s: &str, msg: &str) -> Option<String> {
        self.commit_file(
            "deploy/egress-proxy/Dockerfile",
            &format!("FROM rust AS build\nARG NOEVIA_RS_REF={r}\nARG NOEVIA_RS_SHA256={s}\n"),
            msg,
        )
    }
}

fn script(repo: &Path, args: &[&str]) -> Option<Output> {
    let s = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/check-egress-ref.sh");
    Command::new("bash")
        .arg(s)
        .args(args)
        .env("CHECK_EGRESS_REPO", repo)
        .output()
        .ok()
}

fn bin(repo: &Path, args: &[&str]) -> Option<Output> {
    Command::new(env!("CARGO_BIN_EXE_release-checks"))
        .arg("egress-ref")
        .args(args)
        .env("CHECK_EGRESS_REPO", repo)
        .output()
        .ok()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// Both sides on `args`; returns the binary's (code, stdout+stderr) after asserting equality with the script.
fn both(repo: &Path, args: &[&str], compare_streams: bool) -> (i32, String) {
    let (Some(want), Some(got)) = (script(repo, args), bin(repo, args)) else {
        return (-1, String::from("did not run"));
    };
    assert_eq!(
        got.status.code(),
        want.status.code(),
        "{args:?}: {}{}",
        text(&want.stdout),
        text(&want.stderr)
    );
    if compare_streams {
        assert_eq!(text(&got.stdout), text(&want.stdout), "{args:?}");
        assert_eq!(text(&got.stderr), text(&want.stderr), "{args:?}");
    }
    (
        got.status.code().unwrap_or(-1),
        format!("{}{}", text(&got.stdout), text(&got.stderr)),
    )
}

fn rep(c: char, n: usize) -> String {
    std::iter::repeat_n(c, n).collect()
}

#[test]
fn the_scripts_own_cases_on_both_sides() {
    if !tool("git") || !tool("bash") {
        eprintln!("note: git or bash not installed, egress-ref differential skipped");
        return;
    }
    let Some(r) = Repo::new() else { return };
    let (r1, r2, s1, s2) = (rep('1', 40), rep('2', 40), rep('a', 64), rep('b', 64));
    let Some(c1) = r.df(&r1, &s1, "one") else {
        return;
    };
    let Some(c2) = r.commit_file("other", "x\n", "two") else {
        return;
    };
    let Some(c3) = r.df(&r2, &s2, "three") else {
        return;
    };
    let p = r.root.clone();
    let short = |c: &str| c.chars().take(8).collect::<String>();

    let (rc, out) = both(&p, &[c1.as_str(), c2.as_str()], true);
    assert!(
        rc == 0 && out.contains("egress=current mode=noevia"),
        "{out}"
    );
    let (rc, out) = both(&p, &[short(&c1).as_str(), c3.as_str()], true);
    assert!(
        rc == 3 && out.contains("rs 111111111111 -> 222222222222"),
        "{out}"
    );
    let Some(c4) = r.df(&r1, &s2, "four") else {
        return;
    };
    assert_eq!(both(&p, &[c1.as_str(), c4.as_str()], true).0, 3);
    let base = |d: &str| {
        format!("FROM debian@sha256:{d}\nARG NOEVIA_RS_REF={r1}\nARG NOEVIA_RS_SHA256={s1}\n")
    };
    let Some(c6) = r.commit_file("deploy/egress-proxy/Dockerfile", &base(&s1), "six") else {
        return;
    };
    let Some(c7) = r.commit_file("deploy/egress-proxy/Dockerfile", &base(&s2), "seven") else {
        return;
    };
    assert_eq!(both(&p, &[c6.as_str(), c7.as_str()], true).0, 3);
    let (rc, out) = both(&p, &[short(&r1).as_str(), c1.as_str()], true);
    assert!(
        rc == 0 && out.contains("egress=current mode=rs-ref tag=11111111"),
        "{out}"
    );
    let (rc, out) = both(&p, &["3a34a0ed", c3.as_str()], true);
    assert!(
        rc == 3 && out.contains("egress=stale mode=rs-ref tag=3a34a0ed"),
        "{out}"
    );
    let (rc, out) = both(&p, &["--rs-ref", short(&c1).as_str(), c1.as_str()], true);
    assert!(rc == 3 && out.contains("mode=rs-ref"), "{out}");
    let (rc, out) = both(&p, &["local", c1.as_str()], true);
    assert!(rc == 1 && out.contains("7-40 lowercase hex"), "{out}");
    let (rc, out) = both(&p, &[short(&r1).as_str(), "deadbeef"], true);
    assert!(
        rc == 1 && out.contains("no deploy/egress-proxy/Dockerfile at deadbeef"),
        "{out}"
    );
    let Some(c5) = r.commit_file(
        "deploy/egress-proxy/Dockerfile",
        "FROM rust\nARG NOEVIA_RS_REF=${X}\n",
        "five",
    ) else {
        return;
    };
    let (rc, out) = both(&p, &[short(&r1).as_str(), c5.as_str()], true);
    assert!(rc == 1 && out.contains("no single NOEVIA_RS_REF"), "{out}");

    // Beyond the script's test: --noevia, HEAD-relative candidates, a tag that is a commit without the
    // Dockerfile (read as a Rust ref), the noevia tag naming an unreadable Dockerfile, missing arguments.
    assert_eq!(both(&p, &["--noevia", c1.as_str(), c2.as_str()], true).0, 0);
    both(&p, &["--noevia", short(&c1).as_str(), "HEAD~1"], true);
    both(&p, &[c1.as_str(), "HEAD~6"], true);
    let Some(c8) = r.commit_file("deploy/egress-proxy/Dockerfile", &base(&s1), "eight") else {
        return;
    };
    assert_eq!(both(&p, &["--noevia", c5.as_str(), c8.as_str()], true).0, 1);
    assert_eq!(both(&p, &[c1.as_str()], false).0, 1);
    assert_eq!(both(&p, &[], false).0, 1);
    assert_eq!(both(&p, &["--rs-ref"], false).0, 1);
    assert_eq!(both(&p, &["", c8.as_str()], false).0, 1);
}
