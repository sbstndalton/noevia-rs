//! Differential against noevia deploy/tools/sidecar-restart-alert.sh (verbatim copy in tests/oracle/, noevia
//! ad9329a6): generated multi-run scenarios are run by bash through the script and by this crate, each side with its
//! own state directory and the same PATH stubs for docker and notify (and curl for the remote half; the crate's side
//! answers the same files through an `Http` stub). After every run both sides must agree on exit status, stdout,
//! stderr, every docker/notify call with its arguments, the probe URLs, the state file, the `.remote` state file and
//! the files left in the state directory. Needs bash >= 4; without it the test says so and skips, except with CI or
//! SIDECAR_ALERT_ORACLE_REQUIRED=1 set, where it fails. SIDECAR_ALERT_CASES sets the number of scenarios.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic)]

use std::cell::RefCell;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use sidecar_restart_alert::{program, CliHost, Env, Http};

const ORACLE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/oracle/sidecar-restart-alert.sh");

fn have_bash() -> bool {
    let ok = Command::new("bash").arg("-c").arg("[ ${BASH_VERSINFO[0]} -ge 4 ]").status().is_ok_and(|s| s.success());
    if !ok {
        assert!(
            std::env::var_os("CI").is_none() && std::env::var_os("SIDECAR_ALERT_ORACLE_REQUIRED").is_none(),
            "the differential needs bash >= 4 on PATH"
        );
        eprintln!("skip - the differential needs bash >= 4 on PATH");
    }
    ok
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

// ── stubs ───────────────────────────────────────────────────────────────────────────────────────

fn write_exec(p: &Path, text: &str) {
    std::fs::write(p, text).unwrap();
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// docker: logs every call with its arguments, then answers from the shared fixture directory.
fn docker_stub(fix: &Path, log: &Path) -> String {
    format!(
        r#"#!/bin/bash
FIX='{fix}'; LOG='{log}'
{{ printf 'docker'; printf ' [%s]' "$@"; echo; }} >> "$LOG"
[ -f "$FIX/fail" ] && exit 1
case "$1" in
  ps) cat "$FIX/names" ;;
  inspect) n="${{!#}}"; [ -f "$FIX/ifail/$n" ] && exit 1; [ -f "$FIX/i/$n" ] || exit 1; cat "$FIX/i/$n" ;;
  logs) n="${{!#}}"; [ -f "$FIX/l/$n" ] && cat "$FIX/l/$n"; [ -f "$FIX/e/$n" ] && cat "$FIX/e/$n" >&2; exit 3 ;;
esac
"#,
        fix = fix.display(),
        log = log.display()
    )
}

/// notify: logs every call; refuses (exit 1, one stderr line) when the subject holds the text of `nfail`.
fn notify_stub(fix: &Path, log: &Path) -> String {
    format!(
        r#"#!/bin/bash
FIX='{fix}'; LOG='{log}'
{{ printf 'notify'; printf ' [%s]' "$@"; echo; }} >> "$LOG"
echo "notify says hi"
if [ -f "$FIX/nfail" ]; then
  s=""; prev=""; for a in "$@"; do [ "$prev" = -s ] && s="$a"; prev="$a"; done
  f="$(cat "$FIX/nfail")"
  if [[ "$s" == *"$f"* ]]; then echo "notify: refused" >&2; exit 1; fi
fi
exit 0
"#,
        fix = fix.display(),
        log = log.display()
    )
}

/// curl (the bash side's remote probe, as in bins/remote-services/tests/parity.rs): answers per URL substring from
/// `answers/`, records the timeout and the URL.
fn curl_stub(fix: &Path, log: &Path) -> String {
    format!(
        r#"#!/bin/bash
QA_ANSWERS='{fix}/answers'; QA_LOG='{log}'
url="${{@: -1}}"; prev=""; t=""; hdr=no
for a in "$@"; do [ "$prev" = --connect-timeout ] && t="$a"; [ "$a" = -H ] && hdr=yes; prev="$a"; done
printf 'curl t=%s hdr=%s url=%s\n' "$t" "$hdr" "$url" >> "$QA_LOG"
for f in "$QA_ANSWERS"/*; do
  [ -f "$f" ] || continue
  if [[ "$url" == *"$(basename "$f")"* ]]; then read -r rc code < "$f"; printf '%s' "$code"; exit "$rc"; fi
done
exit 7
"#,
        fix = fix.display(),
        log = log.display()
    )
}

/// The crate side's probe: the same answer files in the same (C-locale glob) order; records what it was asked in
/// the curl stub's log format.
struct Answers {
    dir: PathBuf,
    asked: RefCell<Vec<u8>>,
}

impl Http for Answers {
    fn status(&self, url: &[u8], headers: &[Vec<u8>], timeout: Duration) -> Option<u16> {
        let hdr = if headers.is_empty() { "no" } else { "yes" };
        let mut line = format!("curl t={} hdr={hdr} url=", timeout.as_secs()).into_bytes();
        line.extend_from_slice(url);
        line.push(b'\n');
        self.asked.borrow_mut().extend(line);
        let mut names: Vec<Vec<u8>> = std::fs::read_dir(&self.dir)
            .map(|rd| rd.filter_map(Result::ok).map(|e| e.file_name().into_vec()).collect())
            .unwrap_or_default();
        names.sort();
        for n in names {
            if !url.windows(n.len()).any(|w| w == n.as_slice()) {
                continue;
            }
            let text = std::fs::read_to_string(self.dir.join(OsString::from_vec(n))).unwrap();
            let first = text.lines().next().unwrap_or("");
            let (rc, code) = first.split_once(' ').unwrap_or((first, ""));
            if rc != "0" || code.is_empty() || code == "000" {
                return None;
            }
            return code.parse().ok();
        }
        None
    }
}

// ── one side ────────────────────────────────────────────────────────────────────────────────────

struct Side {
    dir: tempfile::TempDir,
}

#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    exit: u8,
    stdout: String,
    stderr: String,
    calls: String,
    probes: String,
    state: Option<String>,
    remote: Option<String>,
    files: Vec<String>,
}

fn lossy(v: &[u8]) -> String {
    String::from_utf8_lossy(v).into_owned()
}

impl Side {
    fn new(fix: &Path) -> Side {
        let dir = tempfile::tempdir().unwrap();
        for d in ["bin", "cwd"] {
            std::fs::create_dir(dir.path().join(d)).unwrap();
        }
        let s = Side { dir };
        write_exec(&s.p("bin/docker"), &docker_stub(fix, &s.p("calls")));
        write_exec(&s.p("bin/notify"), &notify_stub(fix, &s.p("calls")));
        write_exec(&s.p("bin/curl"), &curl_stub(fix, &s.p("probes")));
        s
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    fn take(&self, rel: &str) -> String {
        let p = self.p(rel);
        let t = std::fs::read(&p).map(|v| lossy(&v)).unwrap_or_default();
        let _ = std::fs::remove_file(&p);
        t
    }

    fn finish(&self, exit: u8, stdout: &[u8], stderr: &[u8], probes: String, state: &Path, sort_err: bool) -> Outcome {
        let read = |p: &Path| std::fs::read(p).ok().map(|v| lossy(&v));
        let mut remote = state.as_os_str().to_os_string();
        remote.push(".remote");
        let mut files: Vec<String> = match state.parent().map(std::fs::read_dir) {
            Some(Ok(rd)) => rd.filter_map(Result::ok).map(|e| e.file_name().to_string_lossy().into_owned()).collect(),
            _ => Vec::new(),
        };
        for f in &mut files {
            if let Some(i) = f.find(".tmp.") {
                f.truncate(i + 5);
                f.push_str("<pid>");
            }
        }
        files.sort();
        let mut stderr = lossy(stderr);
        if sort_err {
            let mut lines: Vec<&str> = stderr.lines().collect();
            lines.sort_unstable();
            stderr = lines.join("\n");
        }
        Outcome {
            exit,
            stdout: lossy(stdout),
            stderr,
            calls: self.take("calls"),
            probes,
            state: read(state),
            remote: read(Path::new(&remote)),
            files,
        }
    }

    fn bash(&self, state: &Path, args: &[Vec<u8>], vars: &[(String, Vec<u8>)], sort_err: bool) -> Outcome {
        let path = format!("{}:{}", self.p("bin").display(), std::env::var("PATH").unwrap_or_default());
        let mut cmd = Command::new("bash");
        cmd.env_clear().env("PATH", path).env("LC_ALL", "C").current_dir(self.p("cwd")).arg(ORACLE);
        for a in args {
            cmd.arg(OsString::from_vec(a.clone()));
        }
        for (k, v) in vars {
            cmd.env(k, OsString::from_vec(v.clone()));
        }
        let out = cmd.output().unwrap();
        let exit = out.status.code().unwrap_or(255) as u8;
        let probes = self.take("probes");
        self.finish(exit, &out.stdout, &out.stderr, probes, state, sort_err)
    }

    fn rust(&self, fix: &Path, state: &Path, args: &[Vec<u8>], vars: &[(String, Vec<u8>)], sort_err: bool) -> Outcome {
        let env = Env::from_pairs(vars.iter().map(|(k, v)| (k.clone(), v.clone())));
        let http = Answers { dir: fix.join("answers"), asked: RefCell::new(Vec::new()) };
        let mut host = CliHost::new(b"", http, true);
        host.docker = self.p("bin/docker");
        host.notify = self.p("bin/notify");
        let exit = program(args, &env, &mut host);
        let probes = lossy(&host.http.asked.borrow());
        self.finish(exit, &host.stdout, &host.stderr, probes, state, sort_err)
    }
}

// ── scenarios ───────────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
struct Container {
    name: &'static str,
    id: &'static str,
    started: &'static str,
    count: String,
    image: &'static str,
    exit: &'static str,
    status: &'static str,
}

const NAMES: [&str; 9] = [
    "cowork-web-1",
    "cowork-qa-1",
    "cowork-code-verify-1",
    "cowork-ocr-1",
    "cowork-qa.2",
    "cowork-",
    "other-thing",
    "xcowork-a",
    "cowork-qa_code-verify",
];
const IDS: [&str; 4] = ["aaa111222333444555", "bbb999888777666555", "ccc", "aaa111222333999999"];
const STARTED: [&str; 4] = ["2026-09-24T01:00:00Z", "2026-09-24T08:10:13Z", "2026-09-24T09:00:00.5Z", "0001-01-01T00:00:00Z"];
const IMAGES: [&str; 4] = ["img:1", "img:2", "reg.local/x:3", "img with space"];
const EXITS: [&str; 4] = ["0", "0", "1", "137"];
const STATUSES: [&str; 5] = ["running", "running", "exited", "restarting", "created"];
const COUNTS: [&str; 9] = ["0", "1", "3", "4", "9", "14", "30", "007", ""];

fn container(r: &mut Rng, name: &'static str) -> Container {
    Container {
        name,
        id: r.pick(&IDS),
        started: r.pick(&STARTED),
        count: r.pick(&COUNTS).to_string(),
        image: r.pick(&IMAGES),
        exit: r.pick(&EXITS),
        status: r.pick(&STATUSES),
    }
}

fn mutate(r: &mut Rng, c: &mut Container) {
    match r.below(9) {
        0 => c.started = r.pick(&STARTED),
        1 => {
            let n: u64 = c.count.parse().unwrap_or(0);
            c.count = (n + r.below(16) as u64).to_string();
            c.started = r.pick(&STARTED);
        }
        2 => c.id = r.pick(&IDS),
        3 => c.image = r.pick(&IMAGES),
        4 => {
            c.status = r.pick(&STATUSES);
            c.exit = r.pick(&EXITS);
        }
        5 => {
            let n: u64 = c.count.parse().unwrap_or(0);
            c.count = (n + 1 + r.below(12) as u64).to_string();
            c.exit = r.pick(&EXITS);
            c.started = r.pick(&STARTED);
        }
        _ => {}
    }
}

/// The inspect answer: usually the script's own format; sometimes the odd shapes bash's read rules decide.
fn inspect_text(r: &mut Rng, c: &Container) -> String {
    let lead = if r.chance(90) { "/" } else { "" };
    let mut s = format!("{lead}{}\t{}\t{}\t{}\t{}\t{}\t{}", c.name, c.id, c.started, c.count, c.image, c.exit, c.status);
    match r.below(20) {
        0 => s.push('\t'),
        1 => s.push_str("\n\n"),
        2 => s.push_str("\textra\tfields"),
        3 => s.push_str("\nsecond line"),
        _ => s.push('\n'),
    }
    s
}

fn logs_text(r: &mut Rng) -> (Option<String>, Option<String>) {
    let mut out = String::new();
    for _ in 0..r.below(6) {
        match r.below(6) {
            0 => out.push_str(&"x".repeat(150 + r.below(120))),
            1 => {}
            2 => out.push_str("  spaced\tline  "),
            _ => out.push_str(&format!("log {}", r.below(1000))),
        }
        out.push('\n');
    }
    if r.chance(15) && out.ends_with('\n') {
        out.pop();
    }
    let out = if out.is_empty() && r.chance(50) { None } else { Some(out) };
    let err = r.chance(25).then(|| format!("err {}\n", r.below(100)));
    (out, err)
}

struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        for d in ["i", "l", "e", "ifail", "answers"] {
            std::fs::create_dir(dir.path().join(d)).unwrap();
        }
        Fixture { dir }
    }
    fn p(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }
    fn reset(&self) {
        for d in ["i", "l", "e", "ifail", "answers"] {
            let _ = std::fs::remove_dir_all(self.p(d));
            std::fs::create_dir(self.p(d)).unwrap();
        }
        for f in ["names", "fail", "nfail"] {
            let _ = std::fs::remove_file(self.p(f));
        }
    }
}

/// The remote half's variables for one scenario (fixed across its runs) and the answers per run.
fn remote_vars(r: &mut Rng, fix: &Fixture, vars: &mut Vec<(String, Vec<u8>)>) {
    let list = r.pick(&[
        "decision",
        "decision,sensitivity,embedding,reranker",
        " Kev , laya,bogus",
        "embed,embedding,rerank",
        "sensitivity,,decision",
        "nothing-known",
    ]);
    let via_file = r.chance(20);
    let mut pairs: Vec<(String, String)> = vec![("NOEVIA_REMOTE_SERVICES".into(), list.to_string())];
    for (i, role) in ["DECISION", "SENSITIVITY", "EMBEDDING", "RERANKER"].iter().enumerate() {
        let legacy = ["KEV", "LAYA", "EMBED", "RERANK"][i];
        let url = format!("http://10.0.0.{}:80{i}/health", i + 1);
        match r.below(5) {
            0 => {}
            1 => pairs.push((format!("NOEVIA_REMOTE_{legacy}_HEALTH_URL"), url)),
            _ => pairs.push((format!("NOEVIA_REMOTE_{role}_HEALTH_URL"), url)),
        }
        if r.chance(40) {
            pairs.push((format!("NOEVIA_REMOTE_{role}_MACHINE"), r.pick(&["gpu-box", "pi 5!", "", "m.1_x"]).to_string()));
        }
    }
    match r.below(6) {
        0 => pairs.push(("NOEVIA_REMOTE_FAIL_THRESHOLD".into(), "1".into())),
        1 => pairs.push(("NOEVIA_REMOTE_FAIL_THRESHOLD".into(), "3".into())),
        2 => pairs.push(("NOEVIA_REMOTE_FAIL_THRESHOLD".into(), "0".into())),
        3 => pairs.push(("NOEVIA_REMOTE_FAIL_THRESHOLD".into(), "x".into())),
        _ => {}
    }
    if r.chance(30) {
        pairs.push(("NOEVIA_REMOTE_PROBE_TIMEOUT".into(), r.pick(&["1", "30", "31", "abc"]).to_string()));
    }
    if via_file {
        let file: String = pairs.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
        std::fs::write(fix.p("remote.env"), file).unwrap();
        vars.push(("NOEVIA_REMOTE_ENV_FILE".into(), fix.p("remote.env").into_os_string().into_vec()));
    } else {
        vars.extend(pairs.into_iter().map(|(k, v)| (k, v.into_bytes())));
    }
}

fn remote_answers(r: &mut Rng, fix: &Fixture) {
    for i in 1..=4 {
        match r.below(6) {
            0 => {}
            1 | 2 => std::fs::write(fix.p(&format!("answers/10.0.0.{i}:")), "0 200").unwrap(),
            3 => std::fs::write(fix.p(&format!("answers/10.0.0.{i}:")), "0 503").unwrap(),
            4 => std::fs::write(fix.p(&format!("answers/10.0.0.{i}:")), "0 401").unwrap(),
            _ => std::fs::write(fix.p(&format!("answers/10.0.0.{i}:")), "28 000").unwrap(),
        }
    }
}

fn initial_state(r: &mut Rng, state: &Path, remote_on: bool) {
    let text = match r.below(6) {
        0 => Some("cowork-web-1\taaa111222333444555\t2026-09-24T01:00:00Z\t0\timg:1\t0\trunning\n".to_string()),
        1 => Some(
            "cowork-qa-1\tccc\t2026-09-24T01:00:00Z\t3\timg:2\t0\trunning\ncowork-qa-1\tbbb\tx\t1\timg:1\t0\texited\n\tleading\ttab\n\ncowork-gone-1\tddd0123456789abcdef\tt\t0\timg:1\t0\trunning\n"
                .to_string(),
        ),
        2 => Some(String::new()),
        _ => None,
    };
    if let Some(t) = text {
        std::fs::create_dir_all(state.parent().unwrap()).unwrap();
        std::fs::write(state, t).unwrap();
    }
    if remote_on && r.chance(50) {
        let mut p = state.as_os_str().to_os_string();
        p.push(".remote");
        std::fs::create_dir_all(state.parent().unwrap()).unwrap();
        let t = r.pick(&[
            "kev\tunhealthy\t5\t1\n",
            "decision\tunreachable\t1\t0\nlaya\tunhealthy\t9\t1\nsensitivity\thealthy\t0\t0\n",
            "embedding\tunhealthy\tx\t1\textra\n",
            "reranker\tunhealthy\t010\t0\n",
            "",
        ]);
        std::fs::write(Path::new(&p), t).unwrap();
    }
}

fn step_args(r: &mut Rng, state: &Path) -> Vec<Vec<u8>> {
    let mut a: Vec<Vec<u8>> = Vec::new();
    if r.chance(50) {
        a.push(b"--state".to_vec());
        a.push(state.as_os_str().to_os_string().into_vec());
    } else {
        let mut s = b"--state=".to_vec();
        s.extend(state.as_os_str().to_os_string().into_vec());
        a.push(s);
    }
    if r.chance(10) {
        a.push(b"--ack".to_vec());
    }
    if r.chance(10) {
        a.push(b"--dry-run".to_vec());
    }
    if r.chance(25) {
        a.push(b"--strict".to_vec());
    }
    if r.chance(15) {
        a.push(b"--oneshot".to_vec());
        a.push(r.pick(&["qa", "web", "", "ocr-1"]).as_bytes().to_vec());
    }
    if r.chance(20) {
        a.push(b"--oneshot-max".to_vec());
        a.push(r.pick(&["0", "3", "010", "20"]).as_bytes().to_vec());
    }
    match r.below(10) {
        0 => a.push(b"--prefix=cowork-qa".to_vec()),
        1 => {
            a.push(b"--prefix".to_vec());
            a.push(Vec::new());
        }
        _ => {}
    }
    a
}

fn compare(case: usize, step: usize, ctx: &str, b: &Outcome, s: &Outcome) {
    assert_eq!(b, s, "case {case} step {step} differs ({ctx})\nbash: {b:#?}\nrust: {s:#?}");
}

#[test]
fn generated_scenarios_match_the_script() {
    if !have_bash() {
        return;
    }
    let n: usize = std::env::var("SIDECAR_ALERT_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(300);
    let mut alerts = 0usize;
    for case in 0..n {
        let mut r = Rng(0x9E37_79B9_7F4A_7C15 ^ (case as u64 + 1).wrapping_mul(0x1000_0001));
        let fix = Fixture::new();
        let (bs, rs) = (Side::new(fix.dir.path()), Side::new(fix.dir.path()));
        let layout = if r.chance(20) { "deep/er/state.tsv" } else { "st/state.tsv" };
        let (bstate, rstate) = (bs.p(layout), rs.p(layout));
        let mut vars: Vec<(String, Vec<u8>)> = Vec::new();
        match r.below(5) {
            0 => vars.push(("NOEVIA_ONESHOT_SERVICES".into(), Vec::new())),
            1 => vars.push(("NOEVIA_ONESHOT_SERVICES".into(), b",verify,web".to_vec())),
            2 => vars.push(("NOEVIA_ONESHOT_SERVICES".into(), b"qa-1\nweb".to_vec())),
            _ => {}
        }
        let remote_on = r.chance(30);
        if remote_on {
            remote_vars(&mut r, &fix, &mut vars);
        }
        let mut seed = r.next();
        for state in [&bstate, &rstate] {
            initial_state(&mut Rng(seed), state, remote_on);
        }
        seed = Rng(seed).next();
        let mut r = Rng(seed);
        let mut live: Vec<Container> = Vec::new();
        for n in NAMES {
            if r.chance(45) {
                live.push(container(&mut r, n));
            }
        }
        for step in 0..3 {
            fix.reset();
            if step > 0 {
                for c in &mut live {
                    mutate(&mut r, c);
                }
                if r.chance(30) && !live.is_empty() {
                    let i = r.below(live.len());
                    live.remove(i);
                }
                if r.chance(30) {
                    let n = r.pick(&NAMES);
                    if !live.iter().any(|c| c.name == n) {
                        live.push(container(&mut r, n));
                    }
                }
            }
            let mut names = String::new();
            for c in &live {
                names.push_str(c.name);
                names.push('\n');
                std::fs::write(fix.p(&format!("i/{}", c.name)), inspect_text(&mut r, c)).unwrap();
                let (out, err) = logs_text(&mut r);
                if let Some(o) = out {
                    std::fs::write(fix.p(&format!("l/{}", c.name)), o).unwrap();
                }
                if let Some(e) = err {
                    std::fs::write(fix.p(&format!("e/{}", c.name)), e).unwrap();
                }
            }
            if r.chance(10) {
                names.push_str("\n\n");
            }
            std::fs::write(fix.p("names"), names).unwrap();
            if r.chance(5) {
                std::fs::write(fix.p("fail"), "").unwrap();
            }
            if r.chance(5) && !live.is_empty() {
                std::fs::write(fix.p(&format!("ifail/{}", live[r.below(live.len())].name)), "").unwrap();
            }
            if r.chance(20) {
                let f = r.pick(&["restarted", "gone", "qa-1", "appeared", "down", "recovered", "stopped"]);
                std::fs::write(fix.p("nfail"), f).unwrap();
            }
            if remote_on {
                remote_answers(&mut r, &fix);
            }
            let aseed = r.next();
            let ba = step_args(&mut Rng(aseed), &bstate);
            let ra = step_args(&mut Rng(aseed), &rstate);
            let b = bs.bash(&bstate, &ba, &vars, remote_on);
            let s = rs.rust(fix.dir.path(), &rstate, &ra, &vars, remote_on);
            // The state paths differ only by the side's directory.
            let norm = |o: Outcome, root: &Path| {
                let root = root.display().to_string();
                Outcome {
                    stdout: o.stdout.replace(&root, "<side>"),
                    stderr: o.stderr.replace(&root, "<side>"),
                    calls: o.calls.replace(&root, "<side>"),
                    ..o
                }
            };
            let b = norm(b, bs.dir.path());
            let s = norm(s, rs.dir.path());
            alerts += b.calls.matches("notify [").count() + b.stdout.matches("[dry-run]").count();
            compare(case, step, &format!("args {:?} vars {:?}", lossy(&ba.concat()), vars), &b, &s);
        }
    }
    // The generator must reach the alerting paths, not only silent runs.
    assert!(n < 50 || alerts > n, "only {alerts} notifications in {n} scenarios");
}
