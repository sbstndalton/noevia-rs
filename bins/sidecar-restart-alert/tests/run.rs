//! The run over a fake host (no bash, no processes): each rule of the script by hand, the remote half included.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use sidecar_restart_alert::{program, Env, Host, Probe};

/// One container: name, id, started, restart count, image, exit code, status.
type Row = (&'static str, &'static str, &'static str, &'static str, &'static str, &'static str, &'static str);

#[derive(Default)]
struct Fake {
    names: Option<Vec<u8>>,
    inspect: BTreeMap<Vec<u8>, Vec<u8>>,
    logs: Vec<u8>,
    refuse: Option<&'static str>,
    probes: BTreeMap<&'static str, (&'static str, &'static str)>,
    sent: Vec<(String, String, String)>,
    calls: Vec<String>,
    out: Vec<u8>,
    err: Vec<u8>,
}

impl Fake {
    fn up(containers: &[Row]) -> Fake {
        let mut f = Fake { names: Some(Vec::new()), ..Fake::default() };
        f.set(containers);
        f
    }

    fn set(&mut self, containers: &[Row]) {
        let mut names = Vec::new();
        self.inspect.clear();
        for (n, id, st, c, img, ex, status) in containers {
            names.extend_from_slice(format!("{n}\n").as_bytes());
            self.inspect.insert(n.as_bytes().to_vec(), format!("/{n}\t{id}\t{st}\t{c}\t{img}\t{ex}\t{status}\n").into_bytes());
        }
        self.names = Some(names);
    }

    fn err_text(&self) -> String {
        String::from_utf8_lossy(&self.err).into_owned()
    }
}

impl Host for Fake {
    fn docker_names(&mut self) -> Option<Vec<u8>> {
        self.calls.push("ps".into());
        self.names.clone()
    }
    fn docker_inspect(&mut self, name: &[u8]) -> Option<Vec<u8>> {
        self.calls.push(format!("inspect {}", String::from_utf8_lossy(name)));
        self.inspect.get(name).cloned()
    }
    fn docker_logs(&mut self, name: &[u8]) -> Vec<u8> {
        self.calls.push(format!("logs {}", String::from_utf8_lossy(name)));
        self.logs.clone()
    }
    fn notify(&mut self, level: &[u8], subject: &[u8], description: &[u8]) -> bool {
        let s = String::from_utf8_lossy(subject).into_owned();
        if self.refuse.is_some_and(|r| s.contains(r)) {
            return false;
        }
        self.sent.push((String::from_utf8_lossy(level).into_owned(), s, String::from_utf8_lossy(description).into_owned()));
        true
    }
    fn probe(&mut self, _env: &Env, svc: &[u8]) -> Probe {
        let svc = std::str::from_utf8(svc).unwrap();
        let (state, detail) = self.probes.get(svc).copied().unwrap_or(("unconfigured", "no URL"));
        Probe { state, detail: detail.as_bytes().to_vec() }
    }
    fn out(&mut self, bytes: &[u8]) {
        self.out.extend_from_slice(bytes);
    }
    fn err(&mut self, bytes: &[u8]) {
        self.err.extend_from_slice(bytes);
    }
}

struct Dir {
    dir: tempfile::TempDir,
}

impl Dir {
    fn new() -> Dir {
        Dir { dir: tempfile::tempdir().unwrap() }
    }
    fn state(&self) -> PathBuf {
        self.dir.path().join("s/state.tsv")
    }
    fn args(&self, extra: &[&str]) -> Vec<Vec<u8>> {
        let mut a = vec![b"--state".to_vec(), self.state().to_string_lossy().into_owned().into_bytes()];
        a.extend(extra.iter().map(|e| e.as_bytes().to_vec()));
        a
    }
    fn read(&self, suffix: &str) -> Option<String> {
        let mut p = self.state().into_os_string();
        p.push(suffix);
        std::fs::read_to_string(Path::new(&p)).ok()
    }
    fn write(&self, suffix: &str, text: &str) {
        let mut p = self.state().into_os_string();
        p.push(suffix);
        std::fs::create_dir_all(self.state().parent().unwrap()).unwrap();
        std::fs::write(Path::new(&p), text).unwrap();
    }
}

const WEB: Row =
    ("cowork-web-1", "aaa111222333444555", "T1", "0", "img:1", "0", "running");

#[test]
fn first_run_records_prefixed_containers_sorted_and_is_silent() {
    let d = Dir::new();
    let mut f = Fake::up(&[("cowork-z-1", "z", "T", "0", "i", "0", "running"), WEB, ("other", "o", "T", "0", "i", "0", "running")]);
    assert_eq!(program(&d.args(&[]), &Env::default(), &mut f), 0);
    assert!(f.sent.is_empty());
    assert_eq!(
        d.read("").unwrap(),
        "cowork-web-1\taaa111222333444555\tT1\t0\timg:1\t0\trunning\ncowork-z-1\tz\tT\t0\ti\t0\trunning\n"
    );
    assert_eq!(f.calls, ["ps", "inspect cowork-z-1", "inspect cowork-web-1"]);
}

#[test]
fn restart_levels_replacement_and_logs() {
    let d = Dir::new();
    let mut f = Fake::up(&[WEB]);
    program(&d.args(&[]), &Env::default(), &mut f);
    f.set(&[("cowork-web-1", "bbb999888777666555", "T2", "0", "img:2", "0", "running")]);
    f.logs = format!("{}\nsecond\n", "x".repeat(205)).into_bytes();
    assert_eq!(program(&d.args(&[]), &Env::default(), &mut f), 0);
    let (level, subject, desc) = f.sent[0].clone();
    assert_eq!((level.as_str(), subject.as_str()), ("warning", "cowork-web-1 restarted"));
    assert_eq!(
        desc,
        format!(
            "StartedAt T1 -> T2; container replaced aaa111222333 -> bbb999888777; image img:1 -> img:2; RestartCount 0 -> 0; exit code 0; status running; last log lines: {} | second",
            "x".repeat(200)
        )
    );
    // A RestartCount rise is an alert; so is a non-zero exit code.
    f.set(&[("cowork-web-1", "bbb999888777666555", "T3", "2", "img:2", "0", "running")]);
    program(&d.args(&[]), &Env::default(), &mut f);
    assert_eq!(f.sent[1].0, "alert");
    f.set(&[("cowork-web-1", "bbb999888777666555", "T4", "2", "img:2", "1", "running")]);
    program(&d.args(&[]), &Env::default(), &mut f);
    assert_eq!(f.sent[2].0, "alert");
}

#[test]
fn notify_failure_keeps_the_old_line_so_the_next_run_retries() {
    let d = Dir::new();
    let mut f = Fake::up(&[WEB]);
    program(&d.args(&[]), &Env::default(), &mut f);
    let before = d.read("").unwrap();
    f.set(&[("cowork-web-1", "aaa111222333444555", "T9", "0", "img:1", "0", "running")]);
    f.refuse = Some("restarted");
    assert_eq!(program(&d.args(&[]), &Env::default(), &mut f), 0);
    assert_eq!(d.read("").unwrap(), before);
    assert!(f.err_text().contains("notify failed for cowork-web-1; will retry next run"));
    f.refuse = None;
    program(&d.args(&[]), &Env::default(), &mut f);
    assert_eq!(f.sent.len(), 1);
    assert!(d.read("").unwrap().contains("\tT9\t"));
}

#[test]
fn one_shot_rule_uses_bash_integers() {
    let d = Dir::new();
    let vs = ("cowork-code-verify-1", "v", "T1", "3", "img", "0", "exited");
    let mut f = Fake::up(&[vs]);
    program(&d.args(&[]), &Env::default(), &mut f);
    // 3 -> 11 is 8 restarts: within "010" (octal 8), not within "7".
    f.set(&[("cowork-code-verify-1", "v", "T2", "11", "img", "0", "exited")]);
    program(&d.args(&["--oneshot-max", "010", "--dry-run"]), &Env::default(), &mut f);
    assert!(f.out.is_empty(), "{}", String::from_utf8_lossy(&f.out));
    program(&d.args(&["--oneshot-max", "7", "--dry-run"]), &Env::default(), &mut f);
    assert!(String::from_utf8_lossy(&f.out).starts_with("[dry-run] notify -e Noevia -i alert -s cowork-code-verify-1 restarted\n"));
    // An invalid octal limit makes the test false: the restart alerts.
    f.out.clear();
    program(&d.args(&["--oneshot-max", "08", "--dry-run"]), &Env::default(), &mut f);
    assert!(!f.out.is_empty());
    // The environment list replaces the default name; empty means none.
    f.out.clear();
    let none = Env::from_pairs([("NOEVIA_ONESHOT_SERVICES", "")]);
    program(&d.args(&["--dry-run"]), &none, &mut f);
    assert!(!f.out.is_empty());
    f.out.clear();
    let other = Env::from_pairs([("NOEVIA_ONESHOT_SERVICES", "web,verify")]);
    program(&d.args(&["--dry-run"]), &other, &mut f);
    assert!(f.out.is_empty());
    assert!(f.sent.is_empty(), "dry-run never notifies");
}

#[test]
fn stopped_gone_and_strict_new() {
    let d = Dir::new();
    let mut f = Fake::up(&[WEB, ("cowork-qa-1", "q", "T", "0", "i", "0", "running")]);
    program(&d.args(&[]), &Env::default(), &mut f);
    f.set(&[("cowork-web-1", "aaa111222333444555", "T1", "0", "img:1", "137", "exited"), ("cowork-new-1", "n", "T", "0", "i", "0", "running")]);
    f.refuse = Some("appeared");
    program(&d.args(&["--strict"]), &Env::default(), &mut f);
    let subjects: Vec<&str> = f.sent.iter().map(|s| s.1.as_str()).collect();
    assert_eq!(subjects, ["cowork-web-1 stopped", "cowork-qa-1 gone"]);
    assert!(f.sent[1].2.starts_with("Container cowork-qa-1 (q, image i, started T) no longer exists."));
    // The refused "appeared" notice is not recorded, so it is retried.
    assert!(!d.read("").unwrap().contains("cowork-new-1"));
    assert!(f.err_text().contains("notify failed for cowork-new-1\n"));
    f.refuse = None;
    program(&d.args(&["--strict"]), &Env::default(), &mut f);
    assert_eq!(f.sent.last().unwrap().1, "cowork-new-1 appeared");
    // Non-strict: an info line on stderr only.
    f.set(&[WEB, ("cowork-new-2", "m", "T", "0", "i", "0", "running")]);
    let n = f.sent.len();
    program(&d.args(&["--ack"]), &Env::default(), &mut f);
    f.set(&[WEB, ("cowork-new-2", "m", "T", "0", "i", "0", "running"), ("cowork-new-3", "k", "T", "0", "i", "0", "running")]);
    program(&d.args(&[]), &Env::default(), &mut f);
    assert_eq!(f.sent.len(), n);
    assert!(f.err_text().contains("info: new container cowork-new-3 (i, started T)\n"));
}

#[test]
fn docker_failures() {
    let d = Dir::new();
    let mut f = Fake::up(&[WEB]);
    program(&d.args(&[]), &Env::default(), &mut f);
    let before = d.read("").unwrap();
    f.names = None;
    assert_eq!(program(&d.args(&[]), &Env::default(), &mut f), 2);
    assert_eq!(f.err_text(), "docker ps failed\n");
    f.set(&[WEB]);
    f.inspect.clear();
    f.err.clear();
    assert_eq!(program(&d.args(&[]), &Env::default(), &mut f), 2);
    assert_eq!(f.err_text(), "docker inspect cowork-web-1 failed\n");
    assert_eq!(d.read("").unwrap(), before);
}

fn remote_env(threshold: Option<&str>) -> Env {
    let mut e = Env::from_pairs([("NOEVIA_REMOTE_SERVICES", "decision,laya"), ("NOEVIA_REMOTE_DECISION_MACHINE", "box-1")]);
    if let Some(t) = threshold {
        e.set("NOEVIA_REMOTE_FAIL_THRESHOLD", t);
    }
    e
}

#[test]
fn remote_first_run_is_a_baseline_then_threshold_alerts_once_and_recovery_notices() {
    let d = Dir::new();
    let mut f = Fake::up(&[WEB]);
    f.probes.insert("decision", ("unreachable", "no answer within 3s"));
    f.probes.insert("sensitivity", ("healthy", "HTTP 200"));
    let env = remote_env(Some("1"));
    // No .remote file yet: already down counts as known (alerted=1), nothing sent.
    program(&d.args(&[]), &env, &mut f);
    assert!(f.sent.is_empty());
    assert_eq!(d.read(".remote").unwrap(), "decision\tunreachable\t1\t1\nsensitivity\thealthy\t0\t0\n");
    // Recovery sends one notice.
    f.probes.insert("decision", ("healthy", "HTTP 204"));
    program(&d.args(&[]), &env, &mut f);
    assert_eq!(
        f.sent,
        [(
            "normal".to_string(),
            "decision recovered on box-1".to_string(),
            "Remote service decision on machine box-1 answers its health check again (HTTP 204).".to_string()
        )]
    );
    // Down again: threshold 2 (default) -> the second failure alerts, the third is silent.
    let env = remote_env(None);
    f.probes.insert("decision", ("unhealthy", "HTTP 503"));
    program(&d.args(&[]), &env, &mut f);
    assert_eq!(f.sent.len(), 1);
    program(&d.args(&[]), &env, &mut f);
    assert_eq!(f.sent.len(), 2);
    assert_eq!(f.sent[1].1, "decision down on box-1");
    assert_eq!(f.sent[1].2, "Remote service decision on machine box-1 is unhealthy (HTTP 503) after 2 consecutive checks.");
    program(&d.args(&[]), &env, &mut f);
    assert_eq!(f.sent.len(), 2);
    assert!(d.read(".remote").unwrap().starts_with("decision\tunhealthy\t3\t1\n"));
}

#[test]
fn remote_legacy_lines_carry_over_and_refused_recovery_stays_alerted() {
    let d = Dir::new();
    d.write("", "");
    d.write(".remote", "kev\tunhealthy\t07\t1\nlaya\thealthy\t0\t0\n");
    let mut f = Fake::up(&[]);
    f.probes.insert("decision", ("unhealthy", "HTTP 500"));
    program(&d.args(&[]), &remote_env(None), &mut f);
    // "07" read as bash does (octal 7) + 1; already alerted: silent.
    assert!(f.sent.is_empty());
    assert!(d.read(".remote").unwrap().starts_with("decision\tunhealthy\t8\t1\n"));
    f.probes.insert("decision", ("healthy", "HTTP 200"));
    f.refuse = Some("recovered");
    program(&d.args(&[]), &remote_env(None), &mut f);
    assert!(d.read(".remote").unwrap().starts_with("decision\thealthy\t8\t1\n"));
    // The retry succeeds and resets the line.
    f.refuse = None;
    program(&d.args(&[]), &remote_env(None), &mut f);
    assert_eq!(f.sent.len(), 1);
    assert!(d.read(".remote").unwrap().starts_with("decision\thealthy\t0\t0\n"));
    // Dry-run: the alert is printed, not sent, and the .remote file does not move.
    f.probes.insert("decision", ("unreachable", "x"));
    let before = d.read(".remote").unwrap();
    program(&d.args(&["--dry-run"]), &remote_env(Some("1")), &mut f);
    assert_eq!(d.read(".remote").unwrap(), before);
    assert_eq!(f.sent.len(), 1, "dry-run prints the alert instead");
    assert!(String::from_utf8_lossy(&f.out).contains("-i alert -s decision down on box-1\n"));
}

#[test]
fn remote_is_inert_unless_configured_and_runs_after_a_docker_failure() {
    let d = Dir::new();
    let mut f = Fake::up(&[WEB]);
    program(&d.args(&[]), &Env::default(), &mut f);
    assert!(d.read(".remote").is_none());
    f.names = None;
    f.probes.insert("decision", ("healthy", "HTTP 200"));
    assert_eq!(program(&d.args(&[]), &remote_env(None), &mut f), 2);
    assert_eq!(d.read(".remote").unwrap(), "decision\thealthy\t0\t0\nsensitivity\tunconfigured\t0\t0\n");
}
