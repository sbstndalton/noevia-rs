//! Port of noevia deploy/tools/sidecar-restart-alert.sh (verbatim copy in tests/oracle/, noevia ad9329a6): alert
//! when a container whose name starts with the prefix restarts or is replaced outside a known deploy, and (#1843)
//! when a service on another inference machine stops answering its health check. Not wired: nothing calls it.
//!
//! Behaviour is the script's, byte for byte where the differential can see it (`tests/differential.rs` runs the
//! script with bash beside this crate, same PATH stubs for docker, notify and curl): the line-based TSV state file,
//! bash's `read` field rules (a tab is IFS whitespace: runs collapse, ends are stripped), `$(...)` dropping NUL bytes
//! and trailing newlines, C-locale `sort`, `cut -c1-200`, bash's integer rules for the counters (a leading 0 is
//! octal; an invalid number makes the test false), and the remote half's `<state>.remote` file.
//!
//! Script quirks kept for parity (fix both sides together): noevia#2915 (octal counters and `--oneshot-max`, empty
//! TSV fields shifting columns, a prefix change reporting every old container as gone).
//!
//! Named differences (not reachable through the differential, or not byte-equal on purpose):
//! - the remote probe is `remote_services::probe` (reqwest, no proxy, no redirects) instead of sourcing
//!   remote-services.sh, so the "remote-services.sh not found" warning cannot happen and `REMOTE_SERVICES_SCRIPT`
//!   is not read;
//! - stderr texts that bash itself writes (command not found, `cat:` read errors, arithmetic errors, the null-byte
//!   warning of a command substitution) are not reproduced word for word;
//! - an invalid octal counter in the remote state file (a hand edit such as `08`) aborts the rest of bash's remote
//!   check; here that counter reads as 0;
//! - a state path that is a directory: `mv` moves the temp file into it, here the rename fails (exit 1);
//! - the temp file is `<state>.tmp.<pid>` of this process.

use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use std::ffi::OsString;
use std::io::{Read, Write};

pub use remote_services::{Env, Http, Probe};

/// The default `--prefix`.
pub const PREFIX: &[u8] = b"cowork-";
/// The default `--state`.
pub const STATE: &[u8] = b"/mnt/docker/appdata/cowork/state/sidecar-restart-alert.tsv";
/// The notify binary used when none is on PATH.
pub const NOTIFY_FALLBACK: &[u8] = b"/usr/local/emhttp/webGui/scripts/notify";
/// `docker inspect --format`, one tab-separated line per container.
pub const INSPECT_FORMAT: &[u8] = b"{{.Name}}\t{{.Id}}\t{{.State.StartedAt}}\t{{.RestartCount}}\t{{.Config.Image}}\t{{.State.ExitCode}}\t{{.State.Status}}";

/// `usage`: lines 2-18 of the script with `# ` (or `#`) taken off.
pub const USAGE: &str = "\
Alert when a Noevia container restarts or is replaced outside a known deploy.
Compares Id, State.StartedAt, RestartCount and Config.Image of every container
whose name starts with the prefix against a line-based TSV state file.
  sidecar-restart-alert.sh [--ack] [--dry-run] [--strict] [--prefix P] [--state FILE]
                           [--oneshot NAME]... [--oneshot-max N]
--oneshot NAME: containers whose name contains NAME restart by design after every run (default
\"code-verify\"; env NOEVIA_ONESHOT_SERVICES is a comma list). A restart of one with the same
container and image, exit code 0 and at most N (default 10) restarts since the last run is expected
and silent; a non-zero exit, a replaced container/image or a burst above N still alerts (crash loop).
--ack rewrites state without alerting (run right after an intentional deploy).
Remote services (#1843): with NOEVIA_REMOTE_SERVICES set (decision, sensitivity, embedding, reranker on
another Inference machine) each is health-probed through remote-services.sh (see that file for the
NOEVIA_REMOTE_<ROLE>_HEALTH_URL and optional _AUTH_FILE variables; LAN/Tailscale only, bounded). A service
that fails NOEVIA_REMOTE_FAIL_THRESHOLD (default 2) consecutive runs alerts once; its recovery sends one
notice. State: \"<state file>.remote\". No web admin credential is used or needed. Unset: nothing runs.
Exit status: 0 ok, 2 docker failure, 64 usage error. Notify failures leave the
old state line in place so the next run retries the alert.
";

// ── options ─────────────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    pub ack: bool,
    pub dry_run: bool,
    pub strict: bool,
    pub prefix: Vec<u8>,
    pub state: Vec<u8>,
    /// `oneshot_names`: `NOEVIA_ONESHOT_SERVICES` split at commas (default `code-verify`), then each `--oneshot`.
    pub oneshot: Vec<Vec<u8>>,
    /// `--oneshot-max`: digits only (default `10`); compared with bash's integer rules.
    pub oneshot_max: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Parsed {
    Run(Options),
    /// `-h`/`--help`: the usage on stdout, exit 0.
    Help,
    /// A usage error: this on stderr, exit 64.
    Usage(Vec<u8>),
}

/// `IFS=',' read -r -a`: the first line, split at every comma; a trailing comma ends the last field.
fn comma_fields(v: &[u8]) -> Vec<Vec<u8>> {
    let line = v.split(|b| *b == b'\n').next().unwrap_or_default();
    if line.is_empty() {
        return Vec::new();
    }
    let line = line.strip_suffix(b",").unwrap_or(line);
    line.split(|b| *b == b',').map(<[u8]>::to_vec).collect()
}

/// The script's option loop. `env` is read for `NOEVIA_ONESHOT_SERVICES` (`${V-code-verify}`: set and empty is
/// no name).
pub fn parse_args(args: &[Vec<u8>], env: &Env) -> Parsed {
    let usage_err = |first: Option<Vec<u8>>| {
        let mut e = first.unwrap_or_default();
        e.extend_from_slice(USAGE.as_bytes());
        Parsed::Usage(e)
    };
    let mut o = Options {
        ack: false,
        dry_run: false,
        strict: false,
        prefix: PREFIX.to_vec(),
        state: STATE.to_vec(),
        oneshot: comma_fields(env.get("NOEVIA_ONESHOT_SERVICES").unwrap_or(b"code-verify")),
        oneshot_max: b"10".to_vec(),
    };
    let mut i = 0;
    while let Some(a) = args.get(i) {
        let next = args.get(i + 1);
        match a.as_slice() {
            b"--ack" => o.ack = true,
            b"--dry-run" => o.dry_run = true,
            b"--strict" => o.strict = true,
            b"--prefix" | b"--oneshot" | b"--state" | b"--oneshot-max" => {
                let Some(v) = next else { return usage_err(None) };
                match a.as_slice() {
                    b"--prefix" => o.prefix = v.clone(),
                    b"--oneshot" => o.oneshot.push(v.clone()),
                    b"--state" => o.state = v.clone(),
                    _ => {
                        if v.is_empty() || !v.iter().all(u8::is_ascii_digit) {
                            return usage_err(None);
                        }
                        o.oneshot_max = v.clone();
                    }
                }
                i += 1;
            }
            b"-h" | b"--help" => return Parsed::Help,
            _ => {
                if let Some(v) = a.strip_prefix(b"--prefix=") {
                    o.prefix = v.to_vec();
                } else if let Some(v) = a.strip_prefix(b"--state=") {
                    o.state = v.to_vec();
                } else {
                    let mut e = b"unknown option: ".to_vec();
                    e.extend_from_slice(a);
                    e.push(b'\n');
                    return usage_err(Some(e));
                }
            }
        }
        i += 1;
    }
    Parsed::Run(o)
}

// ── shell text rules ────────────────────────────────────────────────────────────────────────────

/// `$(...)`: NUL bytes dropped, trailing newlines removed.
pub fn subst(raw: &[u8]) -> Vec<u8> {
    let mut v: Vec<u8> = raw.iter().copied().filter(|b| *b != 0).collect();
    while v.last() == Some(&b'\n') {
        v.pop();
    }
    v
}

/// The lines a `while IFS= read -r l; do ...; done <<< "$text"` loop sees (a here-string always ends in a newline,
/// so an empty text is one empty line).
pub fn here_lines(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    text.split(|b| *b == b'\n')
}

/// `${l%%"$tab"*}`: the text before the first tab.
pub fn key(line: &[u8]) -> &[u8] {
    line.split(|b| *b == b'\t').next().unwrap_or_default()
}

/// `IFS=$'\t' read -r v1 .. vn <<< "$line"`: a tab is IFS whitespace, so leading and trailing tabs go and a run of
/// tabs is one separator; the last variable takes the rest of the line (its own tabs kept, trailing tabs stripped).
pub fn read_fields(line: &[u8], n: usize) -> Vec<Vec<u8>> {
    let mut out = Vec::with_capacity(n);
    let mut rest = line;
    for i in 0..n {
        let start = rest.iter().position(|b| *b != b'\t').unwrap_or(rest.len());
        rest = rest.get(start..).unwrap_or_default();
        if i + 1 == n {
            let end = rest.iter().rposition(|b| *b != b'\t').map_or(0, |e| e + 1);
            out.push(rest.get(..end).unwrap_or_default().to_vec());
            break;
        }
        let end = rest.iter().position(|b| *b == b'\t').unwrap_or(rest.len());
        out.push(rest.get(..end).unwrap_or_default().to_vec());
        rest = rest.get(end..).unwrap_or_default();
    }
    out
}

/// The first line of `text` whose key is `name` (`lookup`).
pub fn lookup<'t>(name: &[u8], text: &'t [u8]) -> Option<&'t [u8]> {
    here_lines(text).find(|l| key(l) == name)
}

/// `^[0-9]+$`.
pub fn digits(v: &[u8]) -> bool {
    !v.is_empty() && v.iter().all(u8::is_ascii_digit)
}

/// A digit string as bash's arithmetic reads it: a leading 0 makes it octal (an 8 or 9 is then an error, None);
/// 64-bit, wrapping as bash does.
pub fn bash_int(v: &[u8]) -> Option<i64> {
    if !digits(v) {
        return None;
    }
    let (base, body) = match v {
        [b'0', rest @ ..] if !rest.is_empty() => (8i64, rest),
        _ => (10i64, v),
    };
    let mut n: i64 = 0;
    for b in body {
        let d = i64::from(*b - b'0');
        if d >= base {
            return None;
        }
        n = n.wrapping_mul(base).wrapping_add(d);
    }
    Some(n)
}

/// `${v:0:12}`.
fn first12(v: &[u8]) -> &[u8] {
    v.get(..12).unwrap_or(v)
}

/// `docker logs ... 2>&1 | cut -c1-200 | awk 'NR>1{printf " | "} {printf "%s", $0}'` read through `$(...)`.
pub fn log_tail(raw: &[u8]) -> Vec<u8> {
    let body = raw.strip_suffix(b"\n").unwrap_or(raw);
    let mut out = Vec::new();
    if raw.is_empty() {
        return out;
    }
    for (i, line) in body.split(|b| *b == b'\n').enumerate() {
        if i > 0 {
            out.extend_from_slice(b" | ");
        }
        out.extend_from_slice(line.get(..200).unwrap_or(line));
    }
    subst(&out)
}

/// `dirname`.
pub fn dirname(p: &[u8]) -> Vec<u8> {
    let trimmed = {
        let end = p.iter().rposition(|b| *b != b'/').map_or(0, |e| e + 1);
        p.get(..end).unwrap_or_default()
    };
    if trimmed.is_empty() {
        return if p.is_empty() { b".".to_vec() } else { b"/".to_vec() };
    }
    let Some(slash) = trimmed.iter().rposition(|b| *b == b'/') else { return b".".to_vec() };
    let head = trimmed.get(..slash).unwrap_or_default();
    let end = head.iter().rposition(|b| *b != b'/').map_or(0, |e| e + 1);
    match head.get(..end).unwrap_or_default() {
        [] => b"/".to_vec(),
        h => h.to_vec(),
    }
}

fn path(bytes: &[u8]) -> PathBuf {
    PathBuf::from(OsString::from_vec(bytes.to_vec()))
}

fn cat(v: &[&[u8]]) -> Vec<u8> {
    v.concat()
}

// ── the host ────────────────────────────────────────────────────────────────────────────────────

/// What the script reaches outside itself. Every method is one command (or one probe) of the script.
pub trait Host {
    /// `docker ps -a --format '{{.Names}}'`: its stdout, or None when it did not exit 0.
    fn docker_names(&mut self) -> Option<Vec<u8>>;
    /// `docker inspect --format <INSPECT_FORMAT> NAME`: its stdout, or None when it did not exit 0.
    fn docker_inspect(&mut self, name: &[u8]) -> Option<Vec<u8>>;
    /// `docker logs --tail 3 NAME 2>&1`: stdout and stderr through one pipe (exit status ignored).
    fn docker_logs(&mut self, name: &[u8]) -> Vec<u8>;
    /// `notify -e Noevia -s SUBJECT -d DESCRIPTION -i LEVEL >/dev/null`: true when it exited 0.
    fn notify(&mut self, level: &[u8], subject: &[u8], description: &[u8]) -> bool;
    /// `remote_probe SERVICE` (warnings to stderr through `warn`).
    fn probe(&mut self, env: &Env, svc: &[u8]) -> Probe;
    fn out(&mut self, bytes: &[u8]);
    fn err(&mut self, bytes: &[u8]);
}

/// `command -v NAME` over a PATH value: the first entry holding an executable file of that name.
pub fn which(path_var: &[u8], name: &str) -> Option<PathBuf> {
    for dir in path_var.split(|b| *b == b':') {
        let dir = if dir.is_empty() { Path::new(".").to_path_buf() } else { path(dir) };
        let c = dir.join(name);
        if let Ok(m) = std::fs::metadata(&c) {
            if m.is_file() && m.permissions().mode() & 0o111 != 0 {
                return Some(c);
            }
        }
    }
    None
}

/// The real host: docker and notify as programs, the probe over `http`. Output goes to this process's stdout and
/// stderr, or (`capture`) into `out`/`err`.
pub struct CliHost<H: Http> {
    pub docker: PathBuf,
    pub notify: PathBuf,
    pub http: H,
    pub capture: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl<H: Http> CliHost<H> {
    /// docker from PATH; notify from PATH, else [`NOTIFY_FALLBACK`] (the script's `command -v notify` test).
    pub fn new(path_var: &[u8], http: H, capture: bool) -> CliHost<H> {
        CliHost {
            docker: which(path_var, "docker").unwrap_or_else(|| PathBuf::from("docker")),
            notify: which(path_var, "notify").unwrap_or_else(|| path(NOTIFY_FALLBACK)),
            http,
            capture,
            stdout: Vec::new(),
            stderr: Vec::new(),
        }
    }

    fn capture_stdout(&mut self, cmd: &mut Command) -> Option<Vec<u8>> {
        let out = cmd.stdin(Stdio::inherit()).stdout(Stdio::piped()).stderr(self.child_stderr()).output();
        match out {
            Ok(o) => {
                if self.capture {
                    self.stderr.extend_from_slice(&o.stderr);
                }
                o.status.success().then_some(o.stdout)
            }
            Err(e) => {
                let msg = format!("{}: {e}\n", cmd.get_program().to_string_lossy());
                self.err(msg.as_bytes());
                None
            }
        }
    }

    fn child_stderr(&self) -> Stdio {
        if self.capture {
            Stdio::piped()
        } else {
            Stdio::inherit()
        }
    }
}

fn os(v: &[u8]) -> OsString {
    OsString::from_vec(v.to_vec())
}

impl<H: Http> Host for CliHost<H> {
    fn docker_names(&mut self) -> Option<Vec<u8>> {
        let mut cmd = Command::new(&self.docker);
        cmd.args(["ps", "-a", "--format", "{{.Names}}"]);
        self.capture_stdout(&mut cmd)
    }

    fn docker_inspect(&mut self, name: &[u8]) -> Option<Vec<u8>> {
        let mut cmd = Command::new(&self.docker);
        cmd.arg("inspect").arg("--format").arg(os(INSPECT_FORMAT)).arg(os(name));
        self.capture_stdout(&mut cmd)
    }

    fn docker_logs(&mut self, name: &[u8]) -> Vec<u8> {
        let Ok((mut reader, writer)) = std::io::pipe() else { return Vec::new() };
        let Ok(writer2) = writer.try_clone() else { return Vec::new() };
        let mut cmd = Command::new(&self.docker);
        cmd.args(["logs", "--tail", "3"]).arg(os(name)).stdin(Stdio::inherit()).stdout(writer).stderr(writer2);
        let child = cmd.spawn();
        // The write ends now live only in the child (Command drops its copies with `cmd`).
        drop(cmd);
        let mut buf = Vec::new();
        match child {
            Ok(mut c) => {
                let _ = reader.read_to_end(&mut buf);
                let _ = c.wait();
            }
            Err(e) => buf.extend_from_slice(format!("docker: {e}\n").as_bytes()),
        }
        buf
    }

    fn notify(&mut self, level: &[u8], subject: &[u8], description: &[u8]) -> bool {
        let mut cmd = Command::new(&self.notify);
        cmd.arg("-e").arg("Noevia").arg("-s").arg(os(subject)).arg("-d").arg(os(description)).arg("-i").arg(os(level));
        cmd.stdin(Stdio::inherit()).stdout(Stdio::null()).stderr(self.child_stderr());
        match cmd.output() {
            Ok(o) => {
                if self.capture {
                    self.stderr.extend_from_slice(&o.stderr);
                }
                o.status.success()
            }
            Err(e) => {
                let msg = format!("{}: {e}\n", self.notify.to_string_lossy());
                self.err(msg.as_bytes());
                false
            }
        }
    }

    fn probe(&mut self, env: &Env, svc: &[u8]) -> Probe {
        let mut warnings = Vec::new();
        let p = remote_services::probe(env, svc, &self.http, &mut |w| warnings.push(w));
        for mut w in warnings {
            w.push(b'\n');
            self.err(&w);
        }
        p
    }

    fn out(&mut self, bytes: &[u8]) {
        if self.capture {
            self.stdout.extend_from_slice(bytes);
        } else {
            let mut o = std::io::stdout().lock();
            let _ = o.write_all(bytes).and_then(|()| o.flush());
        }
    }

    fn err(&mut self, bytes: &[u8]) {
        if self.capture {
            self.stderr.extend_from_slice(bytes);
        } else {
            let _ = std::io::stderr().lock().write_all(bytes);
        }
    }
}

// ── the run ─────────────────────────────────────────────────────────────────────────────────────

struct Run<'a> {
    o: &'a Options,
    env: &'a Env,
    host: &'a mut dyn Host,
}

/// `[[ -f FILE ]]` then `$(cat FILE)`: the text, or None when it is not a regular file (an unreadable one is "").
fn read_state(host: &mut dyn Host, file: &[u8]) -> Option<Vec<u8>> {
    let p = path(file);
    if !std::fs::metadata(&p).is_ok_and(|m| m.is_file()) {
        return None;
    }
    match std::fs::read(&p) {
        Ok(data) => Some(subst(&data)),
        Err(e) => {
            host.err(cat(&[b"cat: ", file, b": ", e.to_string().as_bytes(), b"\n"]).as_slice());
            Some(Vec::new())
        }
    }
}

/// `mkdir -p "$(dirname F)" || FAIL; printf '%s' TEXT > F.tmp.$$ && mv -f F.tmp.$$ F`: false when any step failed.
fn write_state(host: &mut dyn Host, file: &[u8], text: &[u8]) -> bool {
    let dir = path(&dirname(file));
    if let Err(e) = std::fs::create_dir_all(&dir) {
        host.err(format!("mkdir: {}: {e}\n", dir.to_string_lossy()).as_bytes());
        return false;
    }
    let mut tmp = file.to_vec();
    tmp.extend_from_slice(format!(".tmp.{}", std::process::id()).as_bytes());
    if let Err(e) = std::fs::write(path(&tmp), text) {
        host.err(format!("{}: {e}\n", String::from_utf8_lossy(&tmp)).as_bytes());
        return false;
    }
    if let Err(e) = std::fs::rename(path(&tmp), path(file)) {
        host.err(format!("mv: {}: {e}\n", String::from_utf8_lossy(file)).as_bytes());
        return false;
    }
    true
}

impl Run<'_> {
    /// `send LEVEL SUBJECT DESCRIPTION`.
    fn send(&mut self, level: &[u8], subject: &[u8], description: &[u8]) -> bool {
        if self.o.dry_run {
            let line = cat(&[b"[dry-run] notify -e Noevia -i ", level, b" -s ", subject, b"\n", description, b"\n\n"]);
            self.host.out(&line);
            return true;
        }
        self.host.notify(level, subject, description)
    }

    fn remote_configured(&self) -> bool {
        self.env.non_empty("NOEVIA_REMOTE_SERVICES").is_some() || self.env.non_empty("NOEVIA_REMOTE_ENV_FILE").is_some()
    }

    /// `remote_check` (#1843): inert unless the remote variables are set.
    fn remote_check(&mut self, first_run_remote: bool) {
        if !self.remote_configured() {
            return;
        }
        let mut env = self.env.clone();
        remote_services::load_env(&mut env);
        if env.non_empty("NOEVIA_REMOTE_SERVICES").is_none() {
            return;
        }
        let threshold = env.get("NOEVIA_REMOTE_FAIL_THRESHOLD").unwrap_or(b"2");
        let threshold = match threshold {
            [b'1'..=b'9', ..] if digits(threshold) => bash_int(threshold).unwrap_or(2),
            _ => 2,
        };
        let mut rstate = self.o.state.clone();
        rstate.extend_from_slice(b".remote");
        let old = read_state(self.host, &rstate).unwrap_or_default();
        let (roles, warnings) = remote_services::services(&env);
        for mut w in warnings {
            w.push(b'\n');
            self.host.err(&w);
        }
        let mut new = Vec::new();
        for svc in roles {
            let svc = svc.as_bytes();
            let res = self.host.probe(&env, svc);
            let (st, detail) = (res.state.as_bytes(), subst(&res.detail));
            let machine = remote_services::machine(&env, svc);
            let legacy = remote_services::legacy_name(svc).map(str::as_bytes);
            let (mut line, mut legacy_line) = (None, None);
            for l in here_lines(&old) {
                if key(l) == svc {
                    line = Some(l);
                }
                if legacy.is_some_and(|g| key(l) == g) {
                    legacy_line = Some(l);
                }
            }
            let line = line.filter(|l| !l.is_empty()).or(legacy_line).filter(|l| !l.is_empty());
            let (mut pfails, mut palerted) = (b"0".to_vec(), false);
            if let Some(line) = line {
                let f = read_fields(line, 4);
                pfails = f.get(2).cloned().unwrap_or_default();
                palerted = f.get(3).is_some_and(|a| a == b"1");
            }
            if !digits(&pfails) {
                pfails = b"0".to_vec();
            }
            let (fails, alerted): (Vec<u8>, bool) = match st {
                b"healthy" | b"unconfigured" => {
                    let mut out = (b"0".to_vec(), false);
                    if palerted && st == b"healthy" {
                        let subject = cat(&[svc, b" recovered on ", &machine]);
                        let desc = cat(&[
                            b"Remote service ",
                            svc,
                            b" on machine ",
                            &machine,
                            b" answers its health check again (",
                            &detail,
                            b").",
                        ]);
                        if !self.send(b"normal", &subject, &desc) {
                            out = (pfails.clone(), true);
                        }
                    }
                    out
                }
                _ => {
                    let n = bash_int(&pfails).unwrap_or(0).wrapping_add(1);
                    let fails = n.to_string().into_bytes();
                    let mut alerted = palerted;
                    let baseline = self.o.ack || first_run_remote;
                    if n >= threshold && !palerted && !baseline {
                        let subject = cat(&[svc, b" down on ", &machine]);
                        let desc = cat(&[
                            b"Remote service ",
                            svc,
                            b" on machine ",
                            &machine,
                            b" is ",
                            st,
                            b" (",
                            &detail,
                            b") after ",
                            &fails,
                            b" consecutive checks.",
                        ]);
                        if self.send(b"alert", &subject, &desc) {
                            alerted = true;
                        }
                    } else if n >= threshold && baseline {
                        // Baseline or acknowledged: already down now, recovery will still be reported.
                        alerted = true;
                    }
                    (fails, alerted)
                }
            };
            new.extend(cat(&[svc, b"\t", st, b"\t", &fails, b"\t", if alerted { b"1" } else { b"0" }, b"\n"]));
        }
        if self.o.dry_run {
            return;
        }
        write_state(self.host, &rstate, &new);
    }

    fn logs(&mut self, name: &[u8]) -> Vec<u8> {
        let raw = self.host.docker_logs(name);
        log_tail(&raw)
    }

    /// The whole script after option parsing: the exit status.
    fn main(&mut self) -> u8 {
        let first_run_remote = {
            let mut r = self.o.state.clone();
            r.extend_from_slice(b".remote");
            self.remote_configured() && !std::fs::metadata(path(&r)).is_ok_and(|m| m.is_file())
        };
        let Some(names) = self.host.docker_names() else {
            self.host.err(b"docker ps failed\n");
            self.remote_check(first_run_remote);
            return 2;
        };
        let names = subst(&names);

        let mut collected = Vec::new();
        for name in here_lines(&names) {
            if name.is_empty() || !name.starts_with(&self.o.prefix) {
                continue;
            }
            let Some(out) = self.host.docker_inspect(name) else {
                self.host.err(&cat(&[b"docker inspect ", name, b" failed\n"]));
                return 2;
            };
            let line = subst(&out);
            collected.extend_from_slice(line.strip_prefix(b"/").unwrap_or(&line));
            collected.push(b'\n');
        }
        // printf '%s' "$current" | sort, read back through $(...).
        let mut lines: Vec<&[u8]> = collected.split(|b| *b == b'\n').collect();
        lines.pop();
        lines.sort_unstable();
        let current = subst(&lines.join(&b'\n'));

        let old_read = read_state(self.host, &self.o.state);
        let first_run = old_read.is_none();
        let old = old_read.unwrap_or_default();

        let mut new_state: Vec<u8> = Vec::new();
        let keep = |s: &mut Vec<u8>, l: &[u8]| {
            s.extend_from_slice(l);
            s.push(b'\n');
        };

        if self.o.ack || first_run {
            if !current.is_empty() {
                keep(&mut new_state, &current);
            }
        } else {
            for cur in here_lines(&current) {
                if cur.is_empty() {
                    continue;
                }
                let f = read_fields(cur, 7);
                let g = |i: usize| f.get(i).map(Vec::as_slice).unwrap_or_default();
                let (name, id, started, count, image, exitcode, status) = (g(0), g(1), g(2), g(3), g(4), g(5), g(6));
                let Some(prev) = lookup(name, &old) else {
                    if self.o.strict {
                        let subject = cat(&[name, b" appeared"]);
                        let desc = cat(&[
                            b"New container ",
                            name,
                            b" (image ",
                            image,
                            b", started ",
                            started,
                            b", status ",
                            status,
                            b").",
                        ]);
                        if !self.send(b"warning", &subject, &desc) {
                            self.host.err(&cat(&[b"notify failed for ", name, b"\n"]));
                            continue;
                        }
                    } else {
                        self.host.err(&cat(&[b"info: new container ", name, b" (", image, b", started ", started, b")\n"]));
                    }
                    keep(&mut new_state, cur);
                    continue;
                };
                let p = read_fields(prev, 7);
                let h = |i: usize| p.get(i).map(Vec::as_slice).unwrap_or_default();
                let (pid, pstarted, pcount, pimage, pstatus) = (h(1), h(2), h(3), h(4), h(6));
                if pid == id && pstarted == started && pcount == count && pimage == image {
                    // Same run: only a running -> not-running transition is news (stop/death).
                    if pstatus == b"running" && status != b"running" {
                        let logs = self.logs(name);
                        let subject = cat(&[name, b" stopped"]);
                        let desc = cat(&[
                            b"Status running -> ",
                            status,
                            b"; exit code ",
                            exitcode,
                            b"; image ",
                            image,
                            b"; started ",
                            started,
                            b"; last log lines: ",
                            &logs,
                        ]);
                        if !self.send(b"alert", &subject, &desc) {
                            self.host.err(&cat(&[b"notify failed for ", name, b"; will retry next run\n"]));
                            keep(&mut new_state, prev);
                            continue;
                        }
                    }
                    keep(&mut new_state, cur);
                    continue;
                }
                let both = digits(count) && digits(pcount);
                let (c, pc, max) = (bash_int(count), bash_int(pcount), bash_int(&self.o.oneshot_max));
                let mut expected = false;
                if pid == id && pimage == image && exitcode == b"0" && both {
                    let within = match (c, pc) {
                        (Some(c), Some(pc)) if c >= pc => max.is_some_and(|m| c.wrapping_sub(pc) <= m),
                        _ => false,
                    };
                    if within {
                        expected = self.o.oneshot.iter().any(|o| !o.is_empty() && contains(name, o));
                    }
                }
                if expected {
                    keep(&mut new_state, cur);
                    continue;
                }
                let grew = both && matches!((c, pc), (Some(c), Some(pc)) if c > pc);
                let level: &[u8] = if grew || exitcode != b"0" { b"alert" } else { b"warning" };
                let logs = self.logs(name);
                let idnote = if pid == id {
                    b"same container".to_vec()
                } else {
                    cat(&[b"container replaced ", first12(pid), b" -> ", first12(id)])
                };
                let details = cat(&[
                    b"StartedAt ",
                    pstarted,
                    b" -> ",
                    started,
                    b"; ",
                    &idnote,
                    b"; image ",
                    pimage,
                    b" -> ",
                    image,
                    b"; RestartCount ",
                    pcount,
                    b" -> ",
                    count,
                    b"; exit code ",
                    exitcode,
                    b"; status ",
                    status,
                    b"; last log lines: ",
                    &logs,
                ]);
                if self.send(level, &cat(&[name, b" restarted"]), &details) {
                    keep(&mut new_state, cur);
                } else {
                    self.host.err(&cat(&[b"notify failed for ", name, b"; will retry next run\n"]));
                    keep(&mut new_state, prev);
                }
            }
            for prev in here_lines(&old) {
                if prev.is_empty() {
                    continue;
                }
                let name = key(prev);
                if lookup(name, &current).is_some() {
                    continue;
                }
                let p = read_fields(prev, 7);
                let h = |i: usize| p.get(i).map(Vec::as_slice).unwrap_or_default();
                let desc = cat(&[
                    b"Container ",
                    name,
                    b" (",
                    first12(h(1)),
                    b", image ",
                    h(4),
                    b", started ",
                    h(2),
                    b") no longer exists.",
                ]);
                if !self.send(b"alert", &cat(&[name, b" gone"]), &desc) {
                    self.host.err(&cat(&[b"notify failed for ", name, b"; will retry next run\n"]));
                    keep(&mut new_state, prev);
                }
            }
        }

        self.remote_check(first_run_remote);
        if self.o.dry_run {
            return 0; // dry-run never moves the baseline
        }
        let state = self.o.state.clone();
        if write_state(self.host, &state, &new_state) {
            0
        } else {
            1
        }
    }
}

/// `[[ "$name" == *"$o"* ]]` with `$o` quoted: a plain substring test.
fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// Runs the script's body with parsed options: the exit status.
pub fn run(o: &Options, env: &Env, host: &mut dyn Host) -> u8 {
    Run { o, env, host }.main()
}

/// The whole program (`args` without the program name): option errors and help included.
pub fn program(args: &[Vec<u8>], env: &Env, host: &mut dyn Host) -> u8 {
    match parse_args(args, env) {
        Parsed::Run(o) => run(&o, env, host),
        Parsed::Help => {
            host.out(USAGE.as_bytes());
            0
        }
        Parsed::Usage(e) => {
            host.err(&e);
            64
        }
    }
}

/// The process environment's PATH as bytes.
pub fn path_var() -> Vec<u8> {
    std::env::var_os("PATH").map(|p| p.as_bytes().to_vec()).unwrap_or_default()
}
