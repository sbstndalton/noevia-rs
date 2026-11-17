//! Port of noevia deploy/tools/candidate-boot.sh (verbatim copy in tests/oracle/, noevia ad9329a6), the synthetic
//! candidate boot of a web image (#1416): no network, read-only root, all capabilities dropped, tmpfs for everything
//! writable, throwaway tokens. It proves the image starts and answers `GET /api/ready` with the release sha before
//! anything is switched, optionally beside a disposable native egress listener (#2226). Not wired: nothing calls it.
//!
//! Behaviour is the script's where `tests/differential.rs` can see it (the script with bash beside this crate, the same
//! PATH stub for docker): options and their order, every docker call with its arguments and the order of the
//! clean-up calls, exit statuses (`set -e` hands back the failing command's status), stdout and the script's own
//! stderr lines, `$(...)` dropping NUL bytes and trailing newlines, `grep -Eci` counting lines, and bash's integer
//! rules for the readiness deadline (`CANDIDATE_WAIT_SECONDS=010` is 8 seconds; `08` is an arithmetic error after
//! the containers started: bash reports it, discards that one command and runs on with `deadline` unset, so a
//! candidate that is ready at the first probe (and, with egress, Ready at the first look) still ends `ok`, exit 0,
//! and the first deadline check is `set -u`'s "unbound variable", exit 1 through the trap; noevia#2926, kept for
//! parity: fix both sides together).
//!
//! Named differences (not byte-equal on purpose, or not reachable through the differential):
//! - stderr texts that other programs write (`mktemp`, `install`, bash's own arithmetic and command-not-found
//!   messages) are this program's own lines;
//! - `mktemp -d` and `install -d -m 0750 -o 0 -g 1006` are done in-process (same name pattern and modes);
//! - the throwaway tokens come from /dev/urandom directly (same 48 lowercase hex characters); without a readable
//!   /dev/urandom bash stops before any docker call, while this falls back to a clock-and-pid pattern (the candidate
//!   has no network, so the tokens only need to be throwaway);
//! - the container name carries this process's id, as the script's carries the shell's;
//! - `grep -i` folds ASCII only (GNU grep in a UTF-8 locale also folds e.g. U+017F into `s`), and a NUL byte in the
//!   container log never ends a line here;
//! - an interrupt (Ctrl-C) or a SIGTERM/SIGHUP (timeout, a CI cancel) stops this program without the clean-up calls;
//!   bash's EXIT trap runs them (containers, the internal network and the key directory would be left);
//! - a failed write to stdout is ignored (bash's `echo` would fail the run under `set -e`).

use std::ffi::OsString;
use std::io::{Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

/// The usage line (stderr, exit 2).
pub const USAGE: &[u8] = b"usage: candidate-boot.sh <release-sha> [image]\n";
/// The readiness probe run inside the container (its network is disabled, so the host cannot reach it).
pub const PROBE: &str = concat!(
    "fetch(\"http://127.0.0.1:\"+(process.env.UI_PORT||8021)+\"/api/ready\",{signal:AbortSignal.timeout(4000)})",
    ".then(r=>r.text()).then(t=>console.log(t)).catch(()=>process.exit(1))"
);
/// The log line a candidate writes once its egress control channel is authenticated.
pub const EGRESS_READY: &[u8] = br#""event":"egress.control_ready""#;
/// Default bound on the readiness wait, in seconds.
pub const WAIT_DEFAULT: &[u8] = b"120";
/// Seconds between two probes.
pub const POLL_SECONDS: u64 = 2;
/// The data root on the candidate's tmpfs; `UI_DATA_DIR` is `<root>/ui-data` (the image default sits on the
/// read-only root, so without it the candidate exits at startup with EROFS).
pub const DATA_ROOT: &str = "/candidate-data";
/// Where the egress control key directory is mounted in both containers.
pub const KEY_MOUNT: &str = "/run/noevia-egress-control";
/// The owner and group of the key directory (the installation profile's default).
pub const KEY_UID: u32 = 0;
pub const KEY_GID: u32 = 1006;

// ── environment ─────────────────────────────────────────────────────────────────────────────────

/// The variables the script reads, as bytes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Env(pub Vec<(Vec<u8>, Vec<u8>)>);

impl Env {
    pub fn from_process() -> Self {
        Env(std::env::vars_os()
            .map(|(k, v)| (k.into_vec(), v.into_vec()))
            .collect())
    }
    pub fn from_pairs(pairs: &[(&str, &str)]) -> Self {
        Env(pairs
            .iter()
            .map(|(k, v)| (k.as_bytes().to_vec(), v.as_bytes().to_vec()))
            .collect())
    }
    /// The last value set for `name` (as the shell sees it).
    pub fn get(&self, name: &str) -> Option<&[u8]> {
        self.0
            .iter()
            .rev()
            .find(|(k, _)| k == name.as_bytes())
            .map(|(_, v)| v.as_slice())
    }
    /// `${NAME:-default}`: unset or empty is the default.
    fn or<'a>(&'a self, name: &str, default: &'a [u8]) -> &'a [u8] {
        match self.get(name) {
            Some(v) if !v.is_empty() => v,
            _ => default,
        }
    }
}

// ── options ─────────────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub sha: Vec<u8>,
    pub image: Vec<u8>,
    /// Always `rust` (#1071); kept because every result line names it.
    pub front: Vec<u8>,
    /// `CANDIDATE_WAIT_SECONDS` as written (digits only); its value follows bash's integer rules.
    pub wait: Vec<u8>,
    /// `CANDIDATE_EGRESS_IMAGE`, empty for a boot without egress (`CANDIDATE_EGRESS=off`).
    pub egress_image: Vec<u8>,
}

/// The script's checks before anything runs: `Err(stderr line)` is a usage error, exit 2.
pub fn plan(args: &[Vec<u8>], env: &Env) -> Result<Plan, Vec<u8>> {
    let sha = args.first().cloned().unwrap_or_default();
    if !is_sha(&sha) {
        return Err(USAGE.to_vec());
    }
    let image = match args.get(1) {
        Some(i) if !i.is_empty() => i.clone(),
        _ => [b"cowork-web:".as_slice(), &sha].concat(),
    };
    let front = env.or("CANDIDATE_FRONT", b"rust").to_vec();
    match front.as_slice() {
        b"rust" => {}
        b"node" => {
            return Err(b"candidate-boot: the node front is gone (sbstndalton/noevia#1071); the web supervisor refuses it\n"
                .to_vec())
        }
        _ => return Err(b"candidate-boot: CANDIDATE_FRONT must be rust\n".to_vec()),
    }
    let wait = env.or("CANDIDATE_WAIT_SECONDS", WAIT_DEFAULT).to_vec();
    if wait.is_empty() || !wait.iter().all(u8::is_ascii_digit) {
        return Err(
            b"candidate-boot: CANDIDATE_WAIT_SECONDS must be a whole number of seconds\n".to_vec(),
        );
    }
    let egress_image = env.or("CANDIDATE_EGRESS_IMAGE", b"").to_vec();
    if egress_image.is_empty() && env.or("CANDIDATE_EGRESS", b"") != b"off" {
        return Err(b"candidate-boot: set CANDIDATE_EGRESS_IMAGE to qualify the egress path, or CANDIDATE_EGRESS=off to skip it (#2226)\n".to_vec());
    }
    Ok(Plan {
        sha,
        image,
        front,
        wait,
        egress_image,
    })
}

/// `[[ $sha =~ ^[0-9a-f]{7,40}$ ]]`.
pub fn is_sha(s: &[u8]) -> bool {
    (7..=40).contains(&s.len())
        && s.iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
}

/// The value of a digits-only word in `$(( ))`: a leading 0 makes it octal, and an 8 or 9 then is bash's
/// "value too great for base" error. Overflow wraps, as bash's 64-bit arithmetic does.
pub fn bash_digits(word: &[u8]) -> Result<i64, Vec<u8>> {
    let base: i64 = if word.len() > 1 && word.first() == Some(&b'0') {
        8
    } else {
        10
    };
    let mut v: i64 = 0;
    for b in word {
        let d = i64::from(b.wrapping_sub(b'0'));
        if !(0..base).contains(&d) {
            let mut e = b"candidate-boot: ".to_vec();
            e.extend_from_slice(word);
            e.extend_from_slice(b": value too great for base (error token is \"");
            e.extend_from_slice(word);
            e.extend_from_slice(b"\")\n");
            return Err(e);
        }
        v = v.wrapping_mul(base).wrapping_add(d);
    }
    Ok(v)
}

/// `$(...)`: NUL bytes dropped, trailing newlines taken off.
pub fn substitution(mut out: Vec<u8>) -> Vec<u8> {
    out.retain(|b| *b != 0);
    while out.last() == Some(&b'\n') {
        out.pop();
    }
    out
}

/// `grep -Eci 'error|EROFS|FATAL'`: the number of lines (a last line without a newline counts) that contain one of
/// the words in any ASCII case.
pub fn error_lines(log: &[u8]) -> usize {
    if log.is_empty() {
        return 0;
    }
    let body = log.strip_suffix(b"\n").unwrap_or(log);
    body.split(|b| *b == b'\n')
        .filter(|line| {
            let l = line.to_ascii_lowercase();
            [b"error".as_slice(), b"erofs", b"fatal"]
                .iter()
                .any(|w| contains(&l, w))
        })
        .count()
}

pub fn contains(hay: &[u8], needle: &[u8]) -> bool {
    needle.is_empty() || hay.windows(needle.len()).any(|w| w == needle)
}

// ── the docker arguments ────────────────────────────────────────────────────────────────────────

fn words(list: &[&[u8]]) -> Vec<Vec<u8>> {
    list.iter().map(|w| w.to_vec()).collect()
}

fn kv(k: &str, v: &[u8]) -> Vec<u8> {
    [k.as_bytes(), b"=", v].concat()
}

/// `cowork-candidate-<sha>-<pid>`.
pub fn container_name(sha: &[u8], pid: u32) -> Vec<u8> {
    [
        b"cowork-candidate-".as_slice(),
        sha,
        b"-",
        pid.to_string().as_bytes(),
    ]
    .concat()
}

/// `docker run` of the disposable egress listener.
pub fn egress_run_args(
    egress_name: &[u8],
    net_name: &[u8],
    key_dir: &[u8],
    egress_image: &[u8],
) -> Vec<Vec<u8>> {
    let key_vol = [key_dir, b"/key:", KEY_MOUNT.as_bytes(), b":ro"].concat();
    let key_file = [KEY_MOUNT.as_bytes(), b"/current.key"].concat();
    let mut a = words(&[
        b"run",
        b"-d",
        b"--name",
        egress_name,
        b"--network",
        net_name,
        b"--network-alias",
    ]);
    a.extend(words(&[
        b"egress-rs-code",
        b"--read-only",
        b"--cap-drop",
        b"ALL",
        b"--security-opt",
        b"no-new-privileges",
    ]));
    a.extend(words(&[b"--group-add", b"1006", b"-v", &key_vol]));
    a.extend(words(&[
        b"-e",
        b"CODE_EGRESS_BIND=egress-rs-code",
        b"-e",
        b"CODE_EGRESS_PORT=8040",
    ]));
    a.extend(words(&[
        b"-e",
        &kv("CODE_EGRESS_CONTROL_KEY_FILE", &key_file),
    ]));
    a.extend(words(&[
        b"-e",
        b"CODE_EGRESS_CONTROL_KEY_UID=0",
        b"-e",
        b"CODE_EGRESS_CONTROL_KEY_GID=1006",
    ]));
    a.extend(words(&[egress_image, b"--native-control-v1"]));
    a
}

/// `docker run` of the candidate. `net_name` is None for `--network none`; `key_dir` is set with egress.
pub fn web_run_args(
    name: &[u8],
    image: &[u8],
    front: &[u8],
    net_name: Option<&[u8]>,
    key_dir: Option<&[u8]>,
    diary_token: &[u8],
    ui_token: &[u8],
) -> Vec<Vec<u8>> {
    let data_dir = [DATA_ROOT.as_bytes(), b"/ui-data"].concat();
    let data_tmpfs = [DATA_ROOT.as_bytes(), b":size=256m,mode=0777"].concat();
    let mut a = words(&[
        b"run",
        b"-d",
        b"--name",
        name,
        b"--network",
        net_name.unwrap_or(b"none"),
    ]);
    a.extend(words(&[
        b"--read-only",
        b"--cap-drop",
        b"ALL",
        b"--security-opt",
        b"no-new-privileges",
    ]));
    a.extend(words(&[
        b"--tmpfs",
        b"/tmp:size=64m,mode=1777",
        b"--tmpfs",
        &data_tmpfs,
    ]));
    a.extend(words(&[
        b"-e",
        &kv("UI_DATA_DIR", &data_dir),
        b"-e",
        b"UI_PORT=8021",
        b"-e",
        &kv("NOEVIA_FRONT", front),
    ]));
    a.extend(words(&[
        b"-e",
        b"PUBLIC_ORIGIN=http://127.0.0.1:8021",
        b"-e",
        b"LEGACY_AUTH_COMPAT=false",
    ]));
    a.extend(words(&[
        b"-e",
        &kv("DIARY_AUTH_TOKEN", diary_token),
        b"-e",
        &kv("UI_AUTH_TOKEN", ui_token),
    ]));
    if let Some(dir) = key_dir {
        let key_vol = [dir, b"/key:", KEY_MOUNT.as_bytes()].concat();
        let key_file = [KEY_MOUNT.as_bytes(), b"/current.key"].concat();
        a.extend(words(&[b"--cap-add", b"CHOWN", b"-v", &key_vol]));
        a.extend(words(&[
            b"-e",
            b"CODE_EGRESS_PORT=8040",
            b"-e",
            b"CODE_EGRESS_IMPL=rust",
        ]));
        a.extend(words(&[
            b"-e",
            b"CODE_EGRESS_RUST_HOST=egress-rs-code",
            b"-e",
            &kv("CODE_EGRESS_CONTROL_KEY_FILE", &key_file),
        ]));
        a.extend(words(&[
            b"-e",
            b"CODE_EGRESS_KEY_UID=0",
            b"-e",
            b"CODE_EGRESS_KEY_GID=1006",
        ]));
    }
    a.push(image.to_vec());
    a
}

// ── the host ────────────────────────────────────────────────────────────────────────────────────

/// How a docker call's output is wired, as the script redirects it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wiring {
    /// `>/dev/null 2>&1` (the clean-up calls).
    Quiet,
    /// `>/dev/null`, stderr passes through (the steps `set -e` guards).
    Step,
    /// `$(... 2>/dev/null)`.
    Capture,
    /// `$(... 2>&1)` or `... 2>&1 |`: both streams in one capture, in write order.
    Merged,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Out {
    /// The shell's `$?`: the exit code, 128 + signal, or 127 when docker is not found.
    pub status: i32,
    pub stdout: Vec<u8>,
}

pub trait Host {
    fn docker(&mut self, args: &[Vec<u8>], wiring: Wiring) -> Out;
    /// `date +%s`.
    fn now(&mut self) -> i64;
    fn sleep(&mut self, secs: u64);
    /// 24 random bytes as 48 lowercase hex characters.
    fn token(&mut self) -> Vec<u8>;
    /// `mktemp -d`: Err is the stderr line.
    fn mktemp_dir(&mut self) -> Result<Vec<u8>, Vec<u8>>;
    /// `install -d -m 0750 -o 0 -g 1006 DIR`: Err is the stderr line.
    fn install_key_dir(&mut self, dir: &[u8]) -> Result<(), Vec<u8>>;
    /// `rm -rf -- DIR`.
    fn remove_tree(&mut self, dir: &[u8]);
    /// `$$`.
    fn pid(&self) -> u32;
    fn out(&mut self, bytes: &[u8]);
    fn err(&mut self, bytes: &[u8]);
}

/// The status `set -e` exits with.
fn exit_byte(status: i32) -> u8 {
    (status & 0xff) as u8
}

/// What the EXIT trap removes.
struct Cleanup {
    name: Vec<u8>,
    egress: Option<(Vec<u8>, Vec<u8>)>,
    key_dir: Vec<u8>,
}

impl Cleanup {
    fn run(&self, host: &mut dyn Host) {
        host.docker(&words(&[b"rm", b"-f", &self.name]), Wiring::Quiet);
        if let Some((egress_name, net_name)) = &self.egress {
            host.docker(&words(&[b"rm", b"-f", egress_name]), Wiring::Quiet);
            host.docker(&words(&[b"network", b"rm", net_name]), Wiring::Quiet);
            if !self.key_dir.is_empty() {
                host.remove_tree(&self.key_dir);
            }
        }
    }
}

/// The script run as a program; the return value is its exit status.
pub fn program(args: &[Vec<u8>], env: &Env, host: &mut dyn Host) -> u8 {
    let plan = match plan(args, env) {
        Ok(p) => p,
        Err(line) => {
            host.err(&line);
            return 2;
        }
    };
    let name = container_name(&plan.sha, host.pid());
    let diary_token = host.token();
    let ui_token = host.token();
    let with_egress = !plan.egress_image.is_empty();
    let egress_name = [name.as_slice(), b"-egress"].concat();
    let net_name = [name.as_slice(), b"-net"].concat();
    let mut trap = Cleanup {
        name: name.clone(),
        egress: with_egress.then(|| (egress_name.clone(), net_name.clone())),
        key_dir: Vec::new(),
    };
    let status = boot(
        &plan,
        &name,
        &diary_token,
        &ui_token,
        &egress_name,
        &net_name,
        &mut trap,
        host,
    );
    trap.run(host);
    status
}

/// `[ "$(date +%s)" -ge "$deadline" ]`; Err is `set -u`'s exit 1 on the unset variable.
fn past(deadline: Option<i64>, host: &mut dyn Host) -> Result<bool, u8> {
    match deadline {
        Some(d) => Ok(host.now() >= d),
        None => {
            host.err(b"candidate-boot: deadline: unbound variable\n");
            Err(1)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn boot(
    plan: &Plan,
    name: &[u8],
    diary_token: &[u8],
    ui_token: &[u8],
    egress_name: &[u8],
    net_name: &[u8],
    trap: &mut Cleanup,
    host: &mut dyn Host,
) -> u8 {
    let with_egress = !plan.egress_image.is_empty();
    if with_egress {
        match host.mktemp_dir() {
            Ok(dir) => trap.key_dir = dir,
            Err(line) => {
                host.err(&line);
                return 1;
            }
        }
        let key = [trap.key_dir.as_slice(), b"/key"].concat();
        if let Err(line) = host.install_key_dir(&key) {
            host.err(&line);
            return 1;
        }
        let s = host
            .docker(
                &words(&[b"network", b"create", b"--internal", net_name]),
                Wiring::Step,
            )
            .status;
        if s != 0 {
            return exit_byte(s);
        }
        let s = host
            .docker(
                &egress_run_args(egress_name, net_name, &trap.key_dir, &plan.egress_image),
                Wiring::Step,
            )
            .status;
        if s != 0 {
            return exit_byte(s);
        }
    }
    let key_dir = trap.key_dir.clone();
    let args = web_run_args(
        name,
        &plan.image,
        &plan.front,
        with_egress.then_some(net_name),
        with_egress.then_some(key_dir.as_slice()),
        diary_token,
        ui_token,
    );
    let s = host.docker(&args, Wiring::Step).status;
    if s != 0 {
        return exit_byte(s);
    }

    // `deadline=$(( $(date +%s) + wait_s ))`: an invalid octal word is reported and leaves `deadline` unset.
    let now = host.now();
    let deadline = match bash_digits(&plan.wait) {
        Ok(w) => Some(now.wrapping_add(w)),
        Err(line) => {
            host.err(&line);
            None
        }
    };
    let mut body = Vec::new();
    let mut ready = false;
    let version = [br#""version":""#.as_slice(), &plan.sha, b"\""].concat();
    loop {
        let inspect = host.docker(
            &words(&[b"inspect", b"-f", b"{{.State.Running}}", name]),
            Wiring::Capture,
        );
        let mut running = inspect.stdout;
        if inspect.status != 0 {
            running.extend_from_slice(b"false\n");
        }
        if substitution(running) != b"true" {
            break;
        }
        let probe = host.docker(
            &words(&[b"exec", name, b"node", b"-e", PROBE.as_bytes()]),
            Wiring::Capture,
        );
        body = substitution(probe.stdout);
        if contains(&body, br#""ready":true"#) && contains(&body, &version) {
            ready = true;
            break;
        }
        match past(deadline, host) {
            Ok(true) => break,
            Ok(false) => {}
            Err(status) => return status,
        }
        host.sleep(POLL_SECONDS);
    }

    let mut egress_ready = true;
    if ready && with_egress {
        egress_ready = false;
        loop {
            let logs = substitution(host.docker(&words(&[b"logs", name]), Wiring::Merged).stdout);
            if contains(&logs, EGRESS_READY) {
                egress_ready = true;
                break;
            }
            match past(deadline, host) {
                Ok(true) => break,
                Ok(false) => {}
                Err(status) => return status,
            }
            host.sleep(POLL_SECONDS);
        }
    }

    let errors =
        error_lines(&host.docker(&words(&[b"logs", name]), Wiring::Merged).stdout).to_string();
    let errors = errors.as_bytes();
    if ready {
        let egress_said = if with_egress {
            [b"qualified beside ".as_slice(), &plan.egress_image].concat()
        } else {
            b"NOT qualified".to_vec()
        };
        if egress_ready {
            let line = [
                b"ok: ".as_slice(),
                &plan.image,
                b" ready at ",
                &plan.sha,
                b" (",
                &body,
                b"), error lines: ",
                errors,
                b" (front ",
                &plan.front,
                b", egress ",
                &egress_said,
                b")\n",
            ]
            .concat();
            host.out(&line);
            return 0;
        }
        let line = [
            b"error: ".as_slice(),
            &plan.image,
            b" has no authenticated egress Ready beside ",
            &plan.egress_image,
            b" within ",
            &plan.wait,
            b"s (front ",
            &plan.front,
            b", error lines: ",
            errors,
            b")\n",
        ]
        .concat();
        host.err(&line);
        return 1;
    }
    let answer: &[u8] = if body.is_empty() { b"none" } else { &body };
    let line = [
        b"error: ".as_slice(),
        &plan.image,
        b" not ready at ",
        &plan.sha,
        b" within ",
        &plan.wait,
        b"s (front ",
        &plan.front,
        b", last answer: ",
        answer,
        b", error lines: ",
        errors,
        b")\n",
    ]
    .concat();
    host.err(&line);
    1
}

// ── the real host ───────────────────────────────────────────────────────────────────────────────

/// Docker from PATH, the system clock, /dev/urandom and the real file system.
pub struct CliHost {
    docker: OsString,
    tmpdir: PathBuf,
}

impl CliHost {
    /// `tmpdir` is `$TMPDIR` when set and not empty, else /tmp (as `mktemp -d` picks it).
    pub fn new(env: &Env) -> Self {
        let tmpdir = match env.get("TMPDIR") {
            Some(t) if !t.is_empty() => PathBuf::from(OsString::from_vec(t.to_vec())),
            _ => PathBuf::from("/tmp"),
        };
        CliHost {
            docker: OsString::from("docker"),
            tmpdir,
        }
    }
}

fn shell_status(s: ExitStatus) -> i32 {
    s.code().unwrap_or_else(|| 128 + s.signal().unwrap_or(0))
}

fn random_bytes(n: usize) -> Vec<u8> {
    let mut buf = vec![0u8; n];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .is_err()
    {
        // No /dev/urandom: the clock and the pid still make a token nobody can guess before the run.
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
            ^ u128::from(std::process::id());
        for (i, b) in buf.iter_mut().enumerate() {
            *b = (seed >> ((i % 16) * 8)) as u8;
        }
    }
    buf
}

impl Host for CliHost {
    fn docker(&mut self, args: &[Vec<u8>], wiring: Wiring) -> Out {
        let mut cmd = Command::new(&self.docker);
        cmd.args(args.iter().map(|a| OsString::from_vec(a.clone())))
            .stdin(Stdio::inherit());
        let result = match wiring {
            Wiring::Quiet | Wiring::Step => {
                cmd.stdout(Stdio::null());
                cmd.stderr(if wiring == Wiring::Quiet {
                    Stdio::null()
                } else {
                    Stdio::inherit()
                });
                cmd.status().map(|s| Out {
                    status: shell_status(s),
                    stdout: Vec::new(),
                })
            }
            Wiring::Capture => cmd
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .output()
                .map(|o| Out {
                    status: shell_status(o.status),
                    stdout: o.stdout,
                }),
            Wiring::Merged => (|| -> std::io::Result<Out> {
                let (mut reader, writer) = std::io::pipe()?;
                cmd.stdout(writer.try_clone()?).stderr(writer);
                let mut child = cmd.spawn()?;
                drop(cmd);
                let mut stdout = Vec::new();
                reader.read_to_end(&mut stdout)?;
                Ok(Out {
                    status: shell_status(child.wait()?),
                    stdout,
                })
            })(),
        };
        result.unwrap_or_else(|e: std::io::Error| {
            if wiring == Wiring::Step {
                let _ = writeln!(std::io::stderr(), "candidate-boot: docker: {e}");
            }
            Out {
                status: if e.kind() == std::io::ErrorKind::NotFound {
                    127
                } else {
                    126
                },
                stdout: Vec::new(),
            }
        })
    }

    fn now(&mut self) -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
            .unwrap_or(0)
    }

    fn sleep(&mut self, secs: u64) {
        std::thread::sleep(std::time::Duration::from_secs(secs));
    }

    fn token(&mut self) -> Vec<u8> {
        random_bytes(24)
            .iter()
            .flat_map(|b| format!("{b:02x}").into_bytes())
            .collect()
    }

    fn mktemp_dir(&mut self) -> Result<Vec<u8>, Vec<u8>> {
        const ALNUM: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
        let mut last = None;
        for _ in 0..100 {
            let suffix: Vec<u8> = random_bytes(10)
                .iter()
                .map(|b| {
                    ALNUM
                        .get(usize::from(*b) % ALNUM.len())
                        .copied()
                        .unwrap_or(b'X')
                })
                .collect();
            let mut leaf = b"tmp.".to_vec();
            leaf.extend_from_slice(&suffix);
            let path = self.tmpdir.join(OsString::from_vec(leaf));
            match std::fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Ok(path.into_os_string().into_vec()),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = Some(e),
                Err(e) => {
                    return Err(format!(
                        "candidate-boot: mktemp: failed to create a directory in {}: {e}\n",
                        self.tmpdir.display()
                    )
                    .into_bytes())
                }
            }
        }
        Err(format!(
            "candidate-boot: mktemp: no free name in {}: {}\n",
            self.tmpdir.display(),
            last.map(|e| e.to_string()).unwrap_or_default()
        )
        .into_bytes())
    }

    fn install_key_dir(&mut self, dir: &[u8]) -> Result<(), Vec<u8>> {
        let path = Path::new(std::ffi::OsStr::from_bytes(dir));
        let fail = |what: &str, e: std::io::Error| {
            format!(
                "candidate-boot: install: cannot {what} {}: {e}\n",
                path.display()
            )
            .into_bytes()
        };
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o750)
            .create(path)
            .map_err(|e| fail("create directory", e))?;
        std::os::unix::fs::chown(path, Some(KEY_UID), Some(KEY_GID))
            .map_err(|e| fail("change ownership of", e))?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o750))
            .map_err(|e| fail("change permissions of", e))
    }

    fn remove_tree(&mut self, dir: &[u8]) {
        let _ = std::fs::remove_dir_all(Path::new(std::ffi::OsStr::from_bytes(dir)));
    }

    fn pid(&self) -> u32 {
        std::process::id()
    }

    fn out(&mut self, bytes: &[u8]) {
        let mut o = std::io::stdout().lock();
        let _ = o.write_all(bytes).and_then(|()| o.flush());
    }

    fn err(&mut self, bytes: &[u8]) {
        let _ = std::io::stderr().lock().write_all(bytes);
    }
}
