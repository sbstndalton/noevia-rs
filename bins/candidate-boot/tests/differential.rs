//! Differential against noevia deploy/tools/candidate-boot.sh (verbatim copy in tests/oracle/, noevia ad9329a6):
//! hand-written and generated scenarios are run by bash through the script and by the `candidate-boot` binary, each
//! side with its own stub state and temp directory and the same PATH stub for docker. Both sides must agree on the
//! exit status, stdout, stderr (the script's own lines; other programs' texts are a named difference), every docker
//! call with its arguments in order, and an empty temp directory afterwards (the key directory is removed). The
//! container name's pid, the throwaway tokens and the key directory path are normalised after checking their form.
//! Needs bash >= 4; without it the test says so and skips, except with CI or CANDIDATE_BOOT_ORACLE_REQUIRED=1 set,
//! where it fails. CANDIDATE_BOOT_CASES sets the number of generated scenarios (default 200).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

const ORACLE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/oracle/candidate-boot.sh"
);
const BIN: &str = env!("CARGO_BIN_EXE_candidate-boot");

fn have_bash() -> bool {
    let ok = Command::new("bash")
        .arg("-c")
        .arg("[ ${BASH_VERSINFO[0]} -ge 4 ]")
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        assert!(
            std::env::var_os("CI").is_none()
                && std::env::var_os("CANDIDATE_BOOT_ORACLE_REQUIRED").is_none(),
            "the differential needs bash >= 4 on PATH"
        );
        eprintln!("skip - the differential needs bash >= 4 on PATH");
    }
    ok
}

fn is_root() -> bool {
    Command::new("id")
        .arg("-u")
        .output()
        .is_ok_and(|o| o.stdout.trim_ascii() == b"0")
}

// ── a deterministic generator (no dependency) ───────────────────────────────────────────────────

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
    fn pick<'a>(&mut self, v: &[&'a str]) -> &'a str {
        v[self.below(v.len())]
    }
}

// ── the docker stub ─────────────────────────────────────────────────────────────────────────────

/// docker: logs every call with its arguments to $STUB_LOG, then answers from the fixture directory $STUB_FIX:
/// `<kind>.status` is the exit status of every call of that kind (run.N.status for the N-th run), `inspect`
/// holds one answer per call (`true`, `false`, or `fail` = exit 1 with no output; the last line repeats),
/// `exec.N` / `logs.N` are the N-th call's stdout (the highest N repeats), `logs.N.err` its stderr, and
/// `exec.N.status` its status. Per-side call counters live in $STUB_STATE.
const DOCKER_STUB: &str = r#"#!/bin/bash
{ printf 'docker'; printf ' [%s]' "$@"; echo; } >> "$STUB_LOG"
F="$STUB_FIX"
count() { local n=0; [ -f "$STUB_STATE/$1" ] && n=$(cat "$STUB_STATE/$1"); n=$((n + 1)); echo "$n" > "$STUB_STATE/$1"; echo "$n"; }
seqfile() { local base="$1" n="$2"; while [ "$n" -gt 1 ] && [ ! -f "$F/$base.$n" ]; do n=$((n - 1)); done; echo "$F/$base.$n"; }
case "$1" in
  run)
    n=$(count run)
    [ -f "$F/run.$n.err" ] && cat "$F/run.$n.err" >&2
    [ -f "$F/run.$n.status" ] && exit "$(cat "$F/run.$n.status")"
    echo "0123456789abcdef"; exit 0 ;;
  network)
    if [ "$2" = create ]; then [ -f "$F/netcreate.err" ] && cat "$F/netcreate.err" >&2; [ -f "$F/netcreate.status" ] && exit "$(cat "$F/netcreate.status")"; fi
    echo "net"; exit 0 ;;
  inspect)
    n=$(count inspect)
    a=$(sed -n "${n}p" "$F/inspect"); [ -n "$a" ] || a=$(tail -n 1 "$F/inspect")
    echo "inspect noise" >&2
    case "$a" in fail) exit 1 ;; *) printf '%s\n' "$a" ;; esac ;;
  exec)
    n=$(count exec); f=$(seqfile exec "$n")
    echo "exec noise" >&2
    [ -f "$f" ] && cat "$f"
    [ -f "$f.status" ] && exit "$(cat "$f.status")"; exit 0 ;;
  logs)
    n=$(count logs); f=$(seqfile logs "$n")
    [ -f "$f" ] && cat "$f"
    [ -f "$f.err" ] && cat "$f.err" >&2
    exit 0 ;;
  rm) [ -f "$F/rm.status" ] && exit "$(cat "$F/rm.status")"; echo "removed"; exit 0 ;;
esac
exit 0
"#;

fn write_exec(p: &Path, text: &str) {
    std::fs::write(p, text).unwrap();
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

// ── a scenario ──────────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Default)]
struct Case {
    args: Vec<String>,
    env: Vec<(String, String)>,
    /// Fixture files: name -> contents.
    files: Vec<(String, Vec<u8>)>,
}

impl Case {
    fn new(args: &[&str]) -> Self {
        Case {
            args: args.iter().map(|s| s.to_string()).collect(),
            ..Case::default()
        }
    }
    fn env(mut self, k: &str, v: &str) -> Self {
        self.env.push((k.into(), v.into()));
        self
    }
    fn file(mut self, name: &str, body: &[u8]) -> Self {
        self.files.push((name.into(), body.to_vec()));
        self
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Seen {
    status: Option<i32>,
    stdout: String,
    stderr: String,
    calls: String,
    tmp_left: Vec<String>,
}

fn replace_hex_after(text: &str, key: &str, len: usize, with: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find(key) {
        let (head, tail) = rest.split_at(i + key.len());
        out.push_str(head);
        let hex: String = tail.chars().take_while(|c| c.is_ascii_hexdigit()).collect();
        assert_eq!(
            hex.len(),
            len,
            "token after {key} is not {len} hex characters: {tail:.80}"
        );
        assert!(
            hex.chars().all(|c| !c.is_ascii_uppercase()),
            "token is not lowercase"
        );
        out.push_str(with);
        rest = &tail[hex.len()..];
    }
    out.push_str(rest);
    out
}

/// `-<sha>-<digits>` -> `-<sha>-PID`.
fn replace_pid(text: &str, sha: &str) -> String {
    if sha.is_empty() {
        return text.to_string();
    }
    let key = format!("cowork-candidate-{sha}-");
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find(&key) {
        let (head, tail) = rest.split_at(i + key.len());
        out.push_str(head);
        let digits = tail.chars().take_while(char::is_ascii_digit).count();
        assert!(digits > 0, "container name without a pid: {tail:.60}");
        out.push_str("PID");
        rest = &tail[digits..];
    }
    out.push_str(rest);
    out
}

fn replace_keydir(text: &str, tmp: &Path) -> String {
    let key = format!("{}/tmp.", tmp.display());
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find(&key) {
        out.push_str(&rest[..i]);
        let tail = &rest[i + key.len()..];
        let n = tail.chars().take_while(char::is_ascii_alphanumeric).count();
        assert_eq!(n, 10, "key dir name is not tmp.XXXXXXXXXX: {tail:.40}");
        out.push_str("KEYDIR");
        rest = &tail[n..];
    }
    out.push_str(rest);
    out
}

fn run_side(case: &Case, root: &Path, side: &str, fix: &Path, stub_dir: &Path) -> Seen {
    let dir = root.join(side);
    let state = dir.join("state");
    let tmp = dir.join("tmp");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&tmp).unwrap();
    let log = dir.join("calls.log");
    std::fs::write(&log, b"").unwrap();
    let mut cmd = if side == "bash" {
        let mut c = Command::new("bash");
        c.arg(ORACLE);
        c
    } else {
        Command::new(BIN)
    };
    let path = format!(
        "{}:{}",
        stub_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    cmd.args(&case.args)
        .env_clear()
        .env("PATH", path)
        .env("LC_ALL", "C")
        .env("TMPDIR", &tmp);
    cmd.env("STUB_FIX", fix)
        .env("STUB_LOG", &log)
        .env("STUB_STATE", &state);
    for (k, v) in &case.env {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    let sha = case.args.first().cloned().unwrap_or_default();
    let norm = |s: &str| {
        let s = replace_pid(s, &sha);
        let s = replace_hex_after(&s, "DIARY_AUTH_TOKEN=", 48, "TOKEN");
        let s = replace_hex_after(&s, "UI_AUTH_TOKEN=", 48, "TOKEN");
        replace_keydir(&s, &tmp)
    };
    let mut tmp_left: Vec<String> = std::fs::read_dir(&tmp)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    tmp_left.sort();
    Seen {
        status: out.status.code(),
        stdout: norm(&String::from_utf8_lossy(&out.stdout)),
        stderr: norm(&String::from_utf8_lossy(&out.stderr)),
        calls: norm(&std::fs::read_to_string(&log).unwrap()),
        tmp_left,
    }
}

/// The script's own stderr lines; other programs' texts (install, mktemp, bash's arithmetic error) are a named
/// difference, so a run that ends in one of them is compared by status and calls only.
fn own_stderr(s: &str) -> bool {
    s.lines().all(|l| {
        (l.starts_with("candidate-boot: ")
            && !l.contains("value too great")
            && !l.contains("unbound variable")
            && !l.starts_with("candidate-boot: install:")
            && !l.starts_with("candidate-boot: mktemp:"))
            || l.starts_with("error: ")
            || l.starts_with("usage: ")
            || l.starts_with("stub: ")
    })
}

fn check(case: &Case, label: &str) {
    let root = tempfile::tempdir().unwrap();
    let fix = root.path().join("fix");
    let stub_dir = root.path().join("bin");
    std::fs::create_dir_all(&fix).unwrap();
    std::fs::create_dir_all(&stub_dir).unwrap();
    write_exec(&stub_dir.join("docker"), DOCKER_STUB);
    if !case.files.iter().any(|(n, _)| n == "inspect") {
        std::fs::write(fix.join("inspect"), b"true\n").unwrap();
    }
    for (name, body) in &case.files {
        std::fs::write(fix.join(name), body).unwrap();
    }
    let mut bash = run_side(case, root.path(), "bash", &fix, &stub_dir);
    // bash's own warning for a NUL byte in `$(...)` (the crate drops the byte silently, as bash does).
    bash.stderr = bash
        .stderr
        .lines()
        .filter(|l| !l.contains("ignored null byte"))
        .map(|l| format!("{l}\n"))
        .collect();
    let rust = run_side(case, root.path(), "rust", &fix, &stub_dir);
    let ctx = format!("{label}: {case:?}");
    assert_eq!(
        rust.status, bash.status,
        "status, {ctx}\nbash stderr: {}\nrust stderr: {}",
        bash.stderr, rust.stderr
    );
    assert_eq!(rust.stdout, bash.stdout, "stdout, {ctx}");
    assert_eq!(rust.calls, bash.calls, "docker calls, {ctx}");
    assert_eq!(rust.tmp_left, bash.tmp_left, "temp dir left, {ctx}");
    assert!(
        rust.tmp_left.is_empty(),
        "the key directory was not removed, {ctx}"
    );
    if own_stderr(&bash.stderr) {
        assert_eq!(rust.stderr, bash.stderr, "stderr, {ctx}");
    } else {
        assert!(
            !rust.stderr.is_empty(),
            "bash wrote a foreign stderr line and the crate none, {ctx}: {}",
            bash.stderr
        );
    }
}

const SHA: &str = "0123abc";
const READY: &[u8] = br#"{"ready":true,"version":"0123abc"}"#;

fn off(c: Case) -> Case {
    c.env("CANDIDATE_EGRESS", "off")
        .env("CANDIDATE_WAIT_SECONDS", "0")
}

#[test]
fn usage_and_option_rules() {
    if !have_bash() {
        return;
    }
    let cases = [
        Case::new(&[]),
        Case::new(&[""]),
        Case::new(&["012345"]),
        Case::new(&["0123ABC"]),
        Case::new(&["0123abcg"]),
        Case::new(&["a".repeat(41).as_str()]),
        Case::new(&["f".repeat(40).as_str()]),
        Case::new(&[SHA]),
        Case::new(&[SHA]).env("CANDIDATE_FRONT", "node"),
        Case::new(&[SHA]).env("CANDIDATE_FRONT", "Rust"),
        Case::new(&[SHA]).env("CANDIDATE_FRONT", ""),
        Case::new(&[SHA]).env("CANDIDATE_WAIT_SECONDS", "1.5"),
        Case::new(&[SHA]).env("CANDIDATE_WAIT_SECONDS", "-1"),
        Case::new(&[SHA]).env("CANDIDATE_WAIT_SECONDS", " 3"),
        Case::new(&[SHA]).env("CANDIDATE_EGRESS", "OFF"),
        Case::new(&[SHA]).env("CANDIDATE_EGRESS", ""),
        Case::new(&[SHA]).env("CANDIDATE_EGRESS_IMAGE", ""),
        Case::new(&[SHA])
            .env("CANDIDATE_FRONT", "x")
            .env("CANDIDATE_WAIT_SECONDS", "x"),
        Case::new(&[SHA]).env("CANDIDATE_WAIT_SECONDS", "x"),
    ];
    for (i, c) in cases.iter().enumerate() {
        check(c, &format!("usage {i}"));
    }
}

#[test]
fn boots_without_egress() {
    if !have_bash() {
        return;
    }
    let cases = [
        off(Case::new(&[SHA])).file("exec.1", READY),
        off(Case::new(&[SHA, ""])).file("exec.1", READY),
        off(Case::new(&[SHA, "registry.local/web:qa", "extra"])).file("exec.1", READY),
        off(Case::new(&[SHA])).file("exec.1", b"{\"ready\":true,\"version\":\"0123abc\"}\n\n\n"),
        off(Case::new(&[SHA])).file("exec.1", b"{\"ready\":true,\"version\":\"0123abd\"}"),
        off(Case::new(&[SHA])).file("exec.1", b"{\"ready\":false,\"version\":\"0123abc\"}"),
        off(Case::new(&[SHA])).file("exec.1", b"line1 \"version\":\"0123abc\"\n\"ready\":true\n"),
        off(Case::new(&[SHA])).file("exec.1", b"\"ready\":t\0rue \"version\":\"0123abc\""),
        off(Case::new(&[SHA]))
            .file("exec.1", READY)
            .file("exec.1.status", b"1"),
        off(Case::new(&[SHA])).file("exec.1", b""),
        off(Case::new(&[SHA])).file("inspect", b"false\n"),
        off(Case::new(&[SHA])).file("inspect", b"fail\n"),
        off(Case::new(&[SHA])).file("inspect", b"TRUE\n"),
        off(Case::new(&[SHA])).file("exec.1", READY).file(
            "logs.1",
            b"Error one\nfine\nEROFS: x\nfatal\nok\nlast error",
        ),
        off(Case::new(&[SHA]))
            .file("exec.1", READY)
            .file("logs.1", b"out\n")
            .file("logs.1.err", b"ERROR on stderr\n"),
        off(Case::new(&[SHA]))
            .file("exec.1", b"nope")
            .file("logs.1", b"error\n\n\nerror\n"),
        off(Case::new(&[SHA]))
            .file("run.1.status", b"125")
            .file("run.1.err", b"stub: no such image\n"),
        off(Case::new(&[SHA])).file("run.1.status", b"1"),
        off(Case::new(&[SHA]))
            .file("exec.1", READY)
            .file("rm.status", b"1"),
        off(Case::new(&[SHA]))
            .env("CANDIDATE_WAIT_SECONDS", "00")
            .file("exec.1", b"x"),
        off(Case::new(&[SHA]))
            .env("CANDIDATE_WAIT_SECONDS", "08")
            .file("exec.1", READY),
        off(Case::new(&[SHA])).env("CANDIDATE_WAIT_SECONDS", "09"),
        off(Case::new(&[SHA]))
            .env("CANDIDATE_WAIT_SECONDS", "019")
            .file("inspect", b"false\n"),
    ];
    for (i, c) in cases.iter().enumerate() {
        check(c, &format!("no egress {i}"));
    }
}

#[test]
fn boots_beside_egress() {
    if !have_bash() {
        return;
    }
    let eg = |c: Case| {
        c.env("CANDIDATE_EGRESS_IMAGE", "noevia-egress:qa")
            .env("CANDIDATE_WAIT_SECONDS", "0")
    };
    let ok_logs = br#"{"event":"egress.control_ready","ok":true}"#;
    let cases = [
        eg(Case::new(&[SHA]))
            .file("exec.1", READY)
            .file("logs.1", ok_logs),
        eg(Case::new(&[SHA]))
            .file("exec.1", READY)
            .file("logs.1", b"")
            .file("logs.1.err", ok_logs),
        eg(Case::new(&[SHA]))
            .file("exec.1", READY)
            .file("logs.1", b"no ready line"),
        eg(Case::new(&[SHA])).file("exec.1", b"not yet"),
        eg(Case::new(&[SHA]))
            .env("CANDIDATE_EGRESS", "off")
            .file("exec.1", READY)
            .file("logs.1", ok_logs),
        eg(Case::new(&[SHA]))
            .file("netcreate.status", b"1")
            .file("netcreate.err", b"stub: network exists\n"),
        eg(Case::new(&[SHA])).file("run.1.status", b"125"),
        eg(Case::new(&[SHA]))
            .file("run.2.status", b"126")
            .file("run.2.err", b"stub: web failed\n"),
        eg(Case::new(&[SHA]))
            .env("CANDIDATE_WAIT_SECONDS", "08")
            .file("exec.1", READY),
    ];
    for (i, c) in cases.iter().enumerate() {
        let label = if is_root() {
            format!("egress {i}")
        } else {
            format!("egress {i} (not root: install fails on both)")
        };
        check(c, &label);
    }
}

/// Real waits: two seconds between probes on both sides.
#[test]
fn waits_and_retries() {
    if !have_bash() {
        return;
    }
    let cases = [
        // ready on the second probe
        Case::new(&[SHA])
            .env("CANDIDATE_EGRESS", "off")
            .env("CANDIDATE_WAIT_SECONDS", "4")
            .file("exec.1", b"")
            .file("exec.2", READY),
        // never ready: probes at 0 and 2 s, then the deadline
        Case::new(&[SHA])
            .env("CANDIDATE_EGRESS", "off")
            .env("CANDIDATE_WAIT_SECONDS", "2")
            .file("exec.1", b"starting"),
        // the container stops after the first probe
        Case::new(&[SHA])
            .env("CANDIDATE_EGRESS", "off")
            .env("CANDIDATE_WAIT_SECONDS", "4")
            .file("inspect", b"true\nfalse\n")
            .file("exec.1", b"x"),
    ];
    for (i, c) in cases.iter().enumerate() {
        check(c, &format!("wait {i}"));
    }
    if is_root() {
        // the egress Ready line shows up on the second look
        let c = Case::new(&[SHA])
            .env("CANDIDATE_EGRESS_IMAGE", "noevia-egress:qa")
            .env("CANDIDATE_WAIT_SECONDS", "4")
            .file("exec.1", READY)
            .file("logs.1", b"")
            .file("logs.2", br#"{"event":"egress.control_ready"}"#);
        check(&c, "wait egress");
    }
}

#[test]
fn generated_scenarios() {
    if !have_bash() {
        return;
    }
    let n: usize = std::env::var("CANDIDATE_BOOT_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(200);
    let mut rng = Rng(0x5eed_c0de_2026_1115);
    let nines = "9".repeat(40);
    let shas: [&str; 5] = [
        "0123abc",
        "deadbeefcafe",
        "0000000",
        nines.as_str(),
        "abcdef01",
    ];
    let bodies: [&[u8]; 8] = [
        b"",
        b"{\"ready\":true}",
        b"{\"ready\":false,\"version\":\"SHA\"}",
        b"{\"ready\":true,\"version\":\"SHA\"}",
        b"{\"ready\":true,\"version\":\"SHA\"}\n",
        b"\"version\":\"SHA\"\n\"ready\":true",
        b"{\"ready\":true,\"version\":\"SHAx\"}",
        b"{\"ready\":true,\"version\":\"SHA\0\"}",
    ];
    let logs: [&[u8]; 7] = [
        b"",
        b"error\n",
        b"Fatal: one\nERROR two\nfine",
        b"{\"event\":\"egress.control_ready\"}\nerror\n",
        b"erofs\nErOfS\n\n",
        b"terror\nfat al\n",
        b"{\"event\":\"egress.control_ready\"}",
    ];
    for i in 0..n {
        let sha = rng.pick(&shas);
        let mut c = Case::new(&[sha]);
        if rng.chance(30) {
            c.args
                .push(rng.pick(&["", "img:qa", "cowork-web:other"]).to_string());
        }
        let egress = rng.chance(35);
        if egress {
            c = c.env(
                "CANDIDATE_EGRESS_IMAGE",
                rng.pick(&["noevia-egress:qa", "e:1"]),
            );
        } else {
            c = c.env("CANDIDATE_EGRESS", "off");
        }
        c = c.env(
            "CANDIDATE_WAIT_SECONDS",
            rng.pick(&["0", "0", "0", "00", "000", "08"]),
        );
        if rng.chance(20) {
            c = c.file(
                "inspect",
                rng.pick(&["false\n", "fail\n", "true\n", "true \n"])
                    .as_bytes(),
            );
        }
        let body = bodies[rng.below(bodies.len())];
        let body: Vec<u8> = String::from_utf8_lossy(body)
            .replace("SHA", sha)
            .into_bytes();
        c = c.file("exec.1", &body);
        if rng.chance(15) {
            c = c.file("exec.1.status", rng.pick(&["0", "1", "137"]).as_bytes());
        }
        c = c.file("logs.1", logs[rng.below(logs.len())]);
        if rng.chance(25) {
            c = c.file("logs.1.err", logs[rng.below(logs.len())]);
        }
        if rng.chance(10) {
            let which = if egress { rng.pick(&["1", "2"]) } else { "1" };
            c = c.file(
                &format!("run.{which}.status"),
                rng.pick(&["1", "125", "127"]).as_bytes(),
            );
        }
        if egress && rng.chance(8) {
            c = c.file("netcreate.status", b"1");
        }
        if rng.chance(10) {
            c = c.file("rm.status", b"1");
        }
        check(&c, &format!("generated {i}"));
    }
}

/// The verbatim copy is the script this crate was written against.
#[test]
fn oracle_is_the_pinned_copy() {
    let text = std::fs::read(ORACLE).unwrap();
    assert!(
        text.starts_with(b"#!/usr/bin/env bash\n# Synthetic candidate boot of a web image (#1416)")
    );
    assert_eq!(text.iter().filter(|b| **b == b'\n').count(), 143);
}
