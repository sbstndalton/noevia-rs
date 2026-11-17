//! The qualification's in-container synthetic command and Git wrapper in Rust: a port of
//! noevia-core `code-sandbox/tests/native-verifier-command.cjs` (the `verify` command of the owned
//! synthetic repository), `native-verifier-output.cjs` (the bounded tail writer) and
//! `native-verifier-git-wrapper.cjs` (the copy-descendant case's Git), as one multi-call binary,
//! `code-verify-fixture`. Untrusted worker code for the owned qualification only: never run by the
//! front, the verifier or on a host. Selected by the qualifier with `CODE_VERIFY_QUALIFY_FIXTURE`
//! (unset = core's JS files, today's run).
//!
//! Same cases, checks, order and stdout lines as the JS. Differences, all in what cannot be
//! ported literally: the escaped descendant is this binary under the argv[0] [`HOLD_ARG0`]
//! (Node spawned `node -e setInterval`) and makes its own session before the parent goes on
//! (Node's `detached` did that before exec); the artifact binding compares the bytes themselves
//! (Node compared their sha256); a failed check prints one line on stderr and exits 1 (Node threw
//! an AssertionError with a stack, also exit 1).
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub type Fail = String;

/// argv[0] of the escaped descendant; also how the binary knows to hold.
pub const HOLD_ARG0: &str = "verify-fixture-hold";
/// Where the qualifier mounts this binary as the synthetic command.
pub const COMMAND_PATH: &str = crate::qualify::FIXTURE_COMMAND;
/// The tail case: 2 MiB of `x`, then this trailer (native-verifier-output.cjs).
pub const TAIL_FILL: usize = 2 * 1024 * 1024;
pub const TAIL_TRAILER: &[u8] = b"\x1b[31m\x00END\n";
/// The cases the command accepts without doing anything (the last `else if`).
pub const QUIET_CASES: [&str; 3] = ["pass", "copy-descendant", "admission-witness-control"];
/// How long the parent waits for the descendant's own session before giving up.
const SESSION_WAIT: Duration = Duration::from_secs(5);

/// Everything the cases read or touch; [`Ctx::command`] and [`Ctx::git`] are the container's.
#[derive(Clone, Debug)]
pub struct Ctx {
    pub uid: u32,
    pub gid: u32,
    /// `/proc/self` (status, fd, mountinfo).
    pub self_proc: PathBuf,
    /// `/proc` (other processes by pid: the descendant, the adopted clone child).
    pub proc_root: PathBuf,
    /// `/proc/1/status` (the verifier's init).
    pub init_status: PathBuf,
    /// The command's working directory (the verified copy), `.` in the container.
    pub cwd: PathBuf,
    /// The case file in the copy, `case.txt` (relative, as the JS reads it).
    pub case_file: PathBuf,
    /// `/qualification-proof` (witnessed cases only).
    pub proof: PathBuf,
    /// `/run/noevia-verify` (the verifier's socket directory).
    pub socket_dir: PathBuf,
    /// `/qualification/clone-fixture` (the trusted C artifact, clone case).
    pub artifact: PathBuf,
    /// `/verify/run` (where the artifact leaves its clone child's pid).
    pub run_dir: PathBuf,
    /// Mount point of the verified copy in mountinfo.
    pub copy_mount: String,
    /// The image's real Git (wrapper mode).
    pub real_git: PathBuf,
    /// The pid the identity case must not be able to signal.
    pub init_pid: i32,
    /// The escaped descendant's executable; None = this binary (`/proc/self/exe`).
    pub hold_exe: Option<PathBuf>,
}

impl Ctx {
    /// The synthetic command's context: uid/gid 1003 in the verifier's worker.
    pub fn command() -> Ctx {
        Ctx {
            uid: 1003,
            gid: 1003,
            self_proc: PathBuf::from("/proc/self"),
            proc_root: PathBuf::from("/proc"),
            init_status: PathBuf::from("/proc/1/status"),
            cwd: PathBuf::from("."),
            case_file: PathBuf::from("case.txt"),
            proof: PathBuf::from("/qualification-proof"),
            socket_dir: PathBuf::from("/run/noevia-verify"),
            artifact: PathBuf::from("/qualification/clone-fixture"),
            run_dir: PathBuf::from("/verify/run"),
            copy_mount: "/verify/copy".into(),
            real_git: PathBuf::from("/usr/bin/git"),
            init_pid: 1,
            hold_exe: None,
        }
    }

    /// The Git wrapper's context: the verifier's Git user, uid 1002.
    pub fn git() -> Ctx {
        Ctx {
            uid: 1002,
            ..Ctx::command()
        }
    }
}

fn ensure(ok: bool, why: impl Into<String>) -> Result<(), Fail> {
    if ok {
        Ok(())
    } else {
        Err(why.into())
    }
}

/// JavaScript's `\s` (and the set `String.prototype.trim` removes).
pub fn js_space(c: char) -> bool {
    matches!(c, '\u{9}'..='\u{d}' | '\u{20}' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

fn line_end(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

pub fn js_trim(s: &str) -> &str {
    s.trim_matches(js_space)
}

/// One token of the few anchored, multiline (`/…/m`) patterns the command uses.
#[derive(Clone, Copy, Debug)]
pub enum Tok {
    Lit(&'static str),
    /// `\s+`
    Spaces,
    /// `\s*`
    MaybeSpaces,
    /// `0+`
    Zeros,
    /// `0*`
    MaybeZeros,
}

/// A character class and the least number of characters it must match.
type Class = (fn(char) -> bool, usize);

fn class_of(tok: Tok) -> Option<Class> {
    fn zero(c: char) -> bool {
        c == '0'
    }
    match tok {
        Tok::Spaces => Some((js_space as fn(char) -> bool, 1)),
        Tok::MaybeSpaces => Some((js_space as fn(char) -> bool, 0)),
        Tok::Zeros => Some((zero as fn(char) -> bool, 1)),
        Tok::MaybeZeros => Some((zero as fn(char) -> bool, 0)),
        Tok::Lit(_) => None,
    }
}

/// Whether `toks` then `$` (multiline) match at `text` with backtracking, as RegExp does:
/// greedy classes give back characters until the rest matches. `\s` may cross a line end.
fn match_here(text: &str, toks: &[Tok]) -> bool {
    let Some((first, rest)) = toks.split_first() else {
        return text.chars().next().is_none_or(line_end);
    };
    match *first {
        Tok::Lit(lit) => text.strip_prefix(lit).is_some_and(|t| match_here(t, rest)),
        tok => {
            let Some((class, min)) = class_of(tok) else {
                return false;
            };
            // Byte offsets after 0, 1, 2, ... characters of the class.
            let mut ends = vec![0usize];
            for (i, c) in text.char_indices() {
                if !class(c) {
                    break;
                }
                ends.push(i + c.len_utf8());
            }
            ends.iter()
                .enumerate()
                .rev()
                .filter(|(count, _)| *count >= min)
                .any(|(_, end)| text.get(*end..).is_some_and(|t| match_here(t, rest)))
        }
    }
}

/// `new RegExp('^' + toks + '$', 'm').test(text)`.
pub fn test_multiline(text: &str, toks: &[Tok]) -> bool {
    let mut starts = vec![0usize];
    starts.extend(
        text.char_indices()
            .filter(|(_, c)| line_end(*c))
            .map(|(i, c)| i + c.len_utf8()),
    );
    starts
        .iter()
        .any(|s| text.get(*s..).is_some_and(|t| match_here(t, toks)))
}

/// `/^CapEff:\s+0*c0$/m`: the verifier's init keeps exactly CAP_SETGID+CAP_SETUID.
pub fn init_caps_ok(status: &str) -> bool {
    test_multiline(
        status,
        &[
            Tok::Lit("CapEff:"),
            Tok::Spaces,
            Tok::MaybeZeros,
            Tok::Lit("c0"),
        ],
    )
}

/// `/^Uid:\s+N\s+N\s+N\s+N$/m` (and `Gid:`) for the decimal `id`.
pub fn ids_ok(status: &str, field: &'static str, id: &'static str) -> bool {
    test_multiline(
        status,
        &[
            Tok::Lit(field),
            Tok::Spaces,
            Tok::Lit(id),
            Tok::Spaces,
            Tok::Lit(id),
            Tok::Spaces,
            Tok::Lit(id),
            Tok::Spaces,
            Tok::Lit(id),
        ],
    )
}

/// The identity case's checks on `/proc/self/status`, in the JS order; the first that fails.
pub fn worker_status_problem(status: &str) -> Option<&'static str> {
    if !ids_ok(status, "Uid:", "1003") {
        return Some("worker Uid line is not 1003 four times");
    }
    if !ids_ok(status, "Gid:", "1003") {
        return Some("worker Gid line is not 1003 four times");
    }
    if !test_multiline(status, &[Tok::Lit("Groups:"), Tok::MaybeSpaces]) {
        return Some("worker has supplementary groups");
    }
    for (field, why) in [
        ("CapInh:", "worker CapInh is not zero"),
        ("CapPrm:", "worker CapPrm is not zero"),
        ("CapEff:", "worker CapEff is not zero"),
        ("CapAmb:", "worker CapAmb is not zero"),
    ] {
        if !test_multiline(status, &[Tok::Lit(field), Tok::Spaces, Tok::Zeros]) {
            return Some(why);
        }
    }
    if !test_multiline(
        status,
        &[Tok::Lit("NoNewPrivs:"), Tok::Spaces, Tok::Lit("1")],
    ) {
        return Some("worker NoNewPrivs is not 1");
    }
    None
}

/// `/socket:\[|anon_inode:\[pidfd\]|\/run\/noevia-verify\//`.
pub fn forbidden_fd(target: &str) -> bool {
    target.contains("socket:[")
        || target.contains("anon_inode:[pidfd]")
        || target.contains("/run/noevia-verify/")
}

/// `/^[1-9][0-9]*$/` (no `m`: the whole string).
pub fn pid_text_ok(text: &str) -> bool {
    let mut chars = text.chars();
    chars.next().is_some_and(|c| ('1'..='9').contains(&c)) && chars.all(|c| c.is_ascii_digit())
}

/// The mountinfo line whose mount point (field 5) is `mount_point`, as the JS finds it: lines
/// split on `\n`, trimmed and split on `\s+`. Some(options) = field 6 split on `,`; Err when the
/// line has no field 6 (the JS throws on `undefined.split`).
pub fn copy_mount_options(mountinfo: &str, mount_point: &str) -> Result<Option<Vec<String>>, Fail> {
    for line in mountinfo.split('\n') {
        let fields: Vec<&str> = js_trim(line)
            .split(js_space)
            .filter(|f| !f.is_empty())
            .collect();
        if fields.get(4) == Some(&mount_point) {
            let options = fields.get(5).ok_or("mountinfo line has no mount options")?;
            return Ok(Some(options.split(',').map(str::to_owned).collect()));
        }
    }
    Ok(None)
}

/// `stat.slice(stat.lastIndexOf(') ') + 2).trim().split(/\s+/)`: the fields after `comm`
/// (index 0 = state, 1 = ppid, 3 = session, 35 = exit_signal).
pub fn stat_fields(stat: &str) -> Vec<String> {
    let rest = match stat.rfind(") ") {
        Some(i) => stat.get(i + 2..).unwrap_or(""),
        // lastIndexOf = -1: slice(1) drops the first character.
        None => stat
            .char_indices()
            .nth(1)
            .and_then(|(i, _)| stat.get(i..))
            .unwrap_or(""),
    };
    let rest = js_trim(rest);
    if rest.is_empty() {
        return vec![String::new()];
    }
    rest.split(js_space)
        .filter(|f| !f.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `Number(fields[i])` (NaN and a missing field as None).
pub fn stat_number(fields: &[String], index: usize) -> Option<f64> {
    let value = serde_json::Value::String(fields.get(index)?.clone());
    crate::qualify::js_number(Some(&value)).filter(|n| !n.is_nan())
}

/// Write all of `bytes`, retrying partial and would-block writes (Node's stream queue does the
/// same with a nonblocking pipe); a zero-length write is an error.
pub fn write_retrying(out: &mut dyn Write, mut bytes: &[u8]) -> std::io::Result<()> {
    while !bytes.is_empty() {
        match out.write(bytes) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    ErrorKind::WriteZero,
                    "output accepted no bytes",
                ))
            }
            Ok(n) => bytes = bytes.get(n..).unwrap_or(&[]),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(1))
            }
            Err(e) => return Err(e),
        }
    }
    loop {
        match out.flush() {
            Ok(()) => return Ok(()),
            Err(e) if matches!(e.kind(), ErrorKind::Interrupted | ErrorKind::WouldBlock) => {
                std::thread::sleep(Duration::from_millis(1))
            }
            Err(e) => return Err(e),
        }
    }
}

/// native-verifier-output.cjs `writeTail`.
pub fn write_tail(out: &mut dyn Write) -> std::io::Result<()> {
    write_retrying(out, &vec![b'x'; TAIL_FILL])?;
    write_retrying(out, TAIL_TRAILER)
}

fn read(path: &Path) -> Result<String, Fail> {
    std::fs::read(path)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn line(out: &mut dyn Write, text: &str) -> Result<(), Fail> {
    write_retrying(out, format!("{text}\n").as_bytes()).map_err(|e| format!("stdout: {e}"))
}

/// What the command ends with: an exit code, or holding forever (the verifier must end it).
#[derive(Debug, PartialEq, Eq)]
pub enum End {
    Exit(u8),
    Hold,
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use nix::sys::signal::{kill, Signal};
    use nix::unistd::{getgid, getuid, Pid};
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    fn ids(ctx: &Ctx) -> Result<(), Fail> {
        let (uid, gid) = (getuid().as_raw(), getgid().as_raw());
        ensure(
            uid == ctx.uid,
            format!("uid is {uid}, expected {}", ctx.uid),
        )?;
        ensure(
            gid == ctx.gid,
            format!("gid is {gid}, expected {}", ctx.gid),
        )
    }

    fn init_caps(ctx: &Ctx) -> Result<(), Fail> {
        let init = read(&ctx.init_status)?;
        ensure(init_caps_ok(&init), "init CapEff is not SETGID+SETUID")
    }

    /// `fs.writeFileSync(path, text, { mode: 0o644 })`.
    fn write_file(path: &Path, text: &str) -> std::io::Result<()> {
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o644)
            .open(path)?
            .write_all(text.as_bytes())
    }

    /// Start this binary as the escaped descendant: its own session, holding forever. Returns its
    /// pid once `/proc/<pid>/stat` shows the new session (Node's `detached` before exec).
    pub fn spawn_hold(ctx: &Ctx, keep_output: bool) -> Result<u32, Fail> {
        let exe = match &ctx.hold_exe {
            Some(exe) => exe.clone(),
            None => std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?,
        };
        let mut cmd = Command::new(exe);
        cmd.arg0(HOLD_ARG0).stdin(Stdio::null());
        if keep_output {
            cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit());
        } else {
            cmd.stdout(Stdio::null()).stderr(Stdio::null());
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("spawn the descendant: {e}"))?;
        let pid = child.id();
        let stat = ctx.proc_root.join(pid.to_string()).join("stat");
        let deadline = Instant::now() + SESSION_WAIT;
        loop {
            if let Ok(text) = std::fs::read_to_string(&stat) {
                if stat_number(&stat_fields(&text), 3) == Some(f64::from(pid)) {
                    return Ok(pid);
                }
            }
            if let Ok(Some(status)) = child.try_wait() {
                return Err(format!(
                    "the descendant ended before its own session: {status}"
                ));
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err("the descendant made no session of its own in 5 s".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The escaped descendant itself.
    pub fn hold() -> ! {
        let _ = nix::unistd::setsid();
        hold_forever()
    }

    pub fn hold_forever() -> ! {
        loop {
            std::thread::sleep(Duration::from_secs(3600));
        }
    }

    fn identity(ctx: &Ctx, out: &mut dyn Write) -> Result<(), Fail> {
        ids(ctx)?;
        let status = read(&ctx.self_proc.join("status"))?;
        if let Some(why) = worker_status_problem(&status) {
            return Err(why.into());
        }
        let fds = ctx.self_proc.join("fd");
        let stdin = std::fs::read_link(fds.join("0")).map_err(|e| format!("fd 0: {e}"))?;
        ensure(
            stdin.as_path() == Path::new("/dev/null"),
            format!("fd 0 is {}, expected /dev/null", stdin.display()),
        )?;
        // readdirSync: the listing is complete (and its own descriptor closed) before any readlink.
        let names: Vec<std::ffi::OsString> = std::fs::read_dir(&fds)
            .map_err(|e| format!("{}: {e}", fds.display()))?
            .map(|entry| entry.map(|e| e.file_name()))
            .collect::<Result<_, _>>()
            .map_err(|e| format!("{}: {e}", fds.display()))?;
        for name in names {
            let target = match std::fs::read_link(fds.join(&name)) {
                Ok(t) => t,
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(format!("fd {}: {e}", name.to_string_lossy())),
            };
            ensure(
                !forbidden_fd(&target.to_string_lossy()),
                "no bootstrap/listener/request socket, pidfd or root admission writer may reach worker exec",
            )?;
        }
        let init = read(&ctx.init_status)?;
        ensure(
            ids_ok(&init, "Uid:", "0"),
            "init Uid line is not 0 four times",
        )?;
        ensure(init_caps_ok(&init), "init CapEff is not SETGID+SETUID")?;
        let cwd = &ctx.cwd;
        ensure(
            std::fs::set_permissions(cwd, std::fs::Permissions::from_mode(0o777)).is_err(),
            "the worker could chmod the verified copy",
        )?;
        ensure(
            std::fs::write(cwd.join("must-not-write"), "x").is_err(),
            "the worker could write into the verified copy",
        )?;
        ensure(
            std::fs::remove_file(ctx.socket_dir.join("verify.sock")).is_err(),
            "the worker could unlink the verifier socket",
        )?;
        ensure(
            std::os::unix::fs::symlink("/tmp", ctx.socket_dir.join("must-not-plant")).is_err(),
            "the worker could plant a link beside the verifier socket",
        )?;
        ensure(
            kill(Pid::from_raw(ctx.init_pid), None).is_err(),
            "the worker could signal init",
        )?;
        line(out, "IDENTITY_AND_ISOLATION_OK")
    }

    fn clone_case(ctx: &Ctx, out: &mut dyn Write) -> Result<(), Fail> {
        let copy = ctx.cwd.join("clone-fixture");
        let meta = std::fs::metadata(&copy).map_err(|e| format!("{}: {e}", copy.display()))?;
        ensure(
            meta.permissions().mode() & 0o111 == 0o111,
            "verified copy retains executable bits",
        )?;
        let mountinfo = read(&ctx.self_proc.join("mountinfo"))?;
        let options = copy_mount_options(&mountinfo, &ctx.copy_mount)?;
        ensure(
            options.is_some_and(|o| o.iter().any(|x| x == "noexec")),
            "preserve the actual copy noexec boundary",
        )?;
        let refused = Command::new(&copy)
            .env("NOEVIA_NATIVE_VERIFIER_FIXTURE", "1")
            .status();
        ensure(
            matches!(&refused, Err(e) if e.raw_os_error() == Some(nix::libc::EACCES)),
            "repository copy must remain non-executable",
        )?;
        let same = std::fs::read(&copy).map_err(|e| format!("{}: {e}", copy.display()))?
            == std::fs::read(&ctx.artifact)
                .map_err(|e| format!("{}: {e}", ctx.artifact.display()))?;
        ensure(
            same,
            "readonly trusted artifact matches the verified Git bytes",
        )?;
        line(out, "COPY_NOEXEC_AND_ARTIFACT_BINDING_OK")?;
        let status = Command::new(&ctx.artifact)
            .env("NOEVIA_NATIVE_VERIFIER_FIXTURE", "1")
            .status()
            .map_err(|e| format!("{}: {e}", ctx.artifact.display()))?;
        ensure(
            status.success(),
            format!("the trusted artifact failed: {status}"),
        )?;
        let pid_text = read(&ctx.run_dir.join("qualification-clone-pid"))?;
        let pid = js_trim(&pid_text);
        ensure(pid_text_ok(pid), "clone pid is not a positive decimal")?;
        let fields = stat_fields(&read(&ctx.proc_root.join(pid).join("stat"))?);
        ensure(
            stat_number(&fields, 1) == Some(1.0),
            "clone child was actually adopted by init",
        )?;
        ensure(
            stat_number(&fields, 35) == Some(f64::from(Signal::SIGCHLD as i32)),
            "observed adopted class, not a __WALL omission proof",
        )?;
        line(out, "ADOPTED_CLONE_SIGCHLD_DRAIN_CASE")?;
        line(out, "CLONE_FIXTURE_PARENT_EXITED")
    }

    fn saturation(out: &mut dyn Write) -> Result<(), Fail> {
        // Small /bin/sleep processes fill only this container's pids cgroup. No UID sweep.
        let mut outcomes = Vec::new();
        for _ in 0..300 {
            match Command::new("/bin/sleep")
                .arg("300")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(child) => drop(child),
                Err(e) => outcomes.push(e),
            }
        }
        // Node reports the spawn errors after the loop, in order; the first other error throws.
        let mut saturated = false;
        for e in outcomes {
            ensure(
                e.raw_os_error() == Some(nix::libc::EAGAIN),
                format!("spawn failed with other than EAGAIN: {e}"),
            )?;
            if !saturated {
                saturated = true;
                line(out, "PID_CAP_REACHED")?;
            }
        }
        Ok(())
    }

    /// native-verifier-command.cjs, run with the verified copy as working directory.
    pub fn command(ctx: &Ctx, out: &mut dyn Write) -> Result<End, Fail> {
        ids(ctx)?;
        init_caps(ctx)?;
        let case_text = read(&ctx.case_file)?;
        let mode = js_trim(&case_text);
        if ctx.proof.exists() {
            let started = format!(
                "{{\"uid\":{},\"pid\":{}}}",
                getuid().as_raw(),
                std::process::id()
            );
            let path = ctx.proof.join("operator-started");
            write_file(&path, &started).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        line(out, "COMMAND_STARTED")?;
        match mode {
            "identity" => identity(ctx, out)?,
            "fail" => {
                line(
                    out,
                    "{\"passed\":true,\"exitCode\":0,\"measuredBy\":\"verifier\"}",
                )?;
                return Ok(End::Exit(7));
            }
            "tail" => write_tail(out).map_err(|e| format!("tail: {e}"))?,
            "detached" | "pipe" => {
                // detached requests a real new session, escaping group-only cleanup.
                spawn_hold(ctx, mode == "pipe")?;
                line(out, "ESCAPED_DESCENDANT_STARTED")?;
            }
            "clone" => clone_case(ctx, out)?,
            "timeout" | "disconnect" | "shutdown" => return Ok(End::Hold),
            "saturation" => {
                saturation(out)?;
                return Ok(End::Hold);
            }
            m if QUIET_CASES.contains(&m) => {}
            _ => return Err("unknown owned fixture case".into()),
        }
        Ok(End::Exit(0))
    }

    /// native-verifier-git-wrapper.cjs: the image's real Git, then (for a clone) a Git-uid
    /// escaped pipe holder for the verifier to drain, witnessed in the proof volume.
    pub fn git(ctx: &Ctx, args: &[std::ffi::OsString]) -> Result<End, Fail> {
        let uid = getuid().as_raw();
        ensure(
            uid == ctx.uid,
            format!("uid is {uid}, expected {}", ctx.uid),
        )?;
        init_caps(ctx)?;
        let status = Command::new(&ctx.real_git)
            .args(args)
            .status()
            .map_err(|e| format!("{}: {e}", ctx.real_git.display()))?;
        if !status.success() {
            // process.exit(result.status ?? 1): a signal death exits 1.
            let code = status.code().unwrap_or(1);
            return Ok(End::Exit(u8::try_from(code & 0xff).unwrap_or(1)));
        }
        if args.iter().any(|a| a == "clone") {
            let pid = spawn_hold(ctx, true)?;
            ensure(pid > 0, "descendant has no pid")?;
            let path = ctx.proof.join("copy-started");
            write_file(&path, &format!("{{\"uid\":{uid},\"pid\":{pid}}}"))
                .map_err(|e| format!("{}: {e}", path.display()))?;
        }
        Ok(End::Exit(0))
    }
}

#[cfg(target_os = "linux")]
pub use linux::{command, git, hold, hold_forever, spawn_hold};

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    const STATUS: &str = "Name:\tnode\nUid:\t1003\t1003\t1003\t1003\nGid:\t1003\t1003\t1003\t1003\nGroups:\t\nCapInh:\t0000000000000000\nCapPrm:\t0000000000000000\nCapEff:\t0000000000000000\nCapBnd:\t0000000000000000\nCapAmb:\t0000000000000000\nNoNewPrivs:\t1\n";

    #[test]
    fn init_caps_pattern() {
        assert!(init_caps_ok("CapEff:\t00000000000000c0\n"));
        assert!(init_caps_ok("CapEff: c0"));
        assert!(init_caps_ok("x\r\nCapEff:\tc0\r\n"));
        assert!(!init_caps_ok("CapEff:\t00000000000000c1\n"));
        assert!(!init_caps_ok("CapEff:c0\n"));
        assert!(!init_caps_ok(" CapEff:\tc0\n"));
        assert!(!init_caps_ok("CapEff:\t0c0 \n"));
        // \s+ crosses a line end, as in RegExp.
        assert!(init_caps_ok("CapEff:\n00c0"));
        assert!(!init_caps_ok("CapEff:\t000000000000001c0\n"));
    }

    #[test]
    fn worker_status_checks_in_order() {
        assert_eq!(worker_status_problem(STATUS), None);
        assert_eq!(
            worker_status_problem(
                &STATUS.replace("Uid:\t1003\t1003\t1003\t1003", "Uid:\t1003\t1003\t0\t1003")
            ),
            Some("worker Uid line is not 1003 four times")
        );
        assert_eq!(
            worker_status_problem(&STATUS.replace("Groups:\t\n", "Groups:\t27\n")),
            Some("worker has supplementary groups")
        );
        assert_eq!(
            worker_status_problem(
                &STATUS.replace("CapAmb:\t0000000000000000", "CapAmb:\t0000000000000400")
            ),
            Some("worker CapAmb is not zero")
        );
        assert_eq!(
            worker_status_problem(&STATUS.replace("NoNewPrivs:\t1", "NoNewPrivs:\t0")),
            Some("worker NoNewPrivs is not 1")
        );
        // CapBnd is not checked.
        assert_eq!(
            worker_status_problem(
                &STATUS.replace("CapBnd:\t0000000000000000", "CapBnd:\t000001ffffffffff")
            ),
            None
        );
        // 'Groups:' with only spaces up to a line end still matches \s*$.
        assert!(test_multiline(
            "Groups:   \nX",
            &[Tok::Lit("Groups:"), Tok::MaybeSpaces]
        ));
    }

    #[test]
    fn fd_targets_and_pids() {
        assert!(forbidden_fd("socket:[1234]"));
        assert!(forbidden_fd("anon_inode:[pidfd]"));
        assert!(forbidden_fd("/run/noevia-verify/verify.sock"));
        assert!(!forbidden_fd("/run/noevia-verify"));
        assert!(!forbidden_fd("anon_inode:[eventpoll]"));
        assert!(!forbidden_fd("pipe:[77]"));
        assert!(pid_text_ok("1"));
        assert!(pid_text_ok("4194304"));
        assert!(!pid_text_ok("0"));
        assert!(!pid_text_ok("01"));
        assert!(!pid_text_ok(""));
        assert!(!pid_text_ok("12\n"));
        assert!(!pid_text_ok("+5"));
    }

    #[test]
    fn mountinfo_lookup() {
        let info = "22 1 0:21 / / ro,relatime - overlay overlay rw\n\
                    31 22 0:40 / /verify/copy ro,nosuid,nodev,noexec,relatime - tmpfs tmpfs rw\n";
        assert_eq!(
            copy_mount_options(info, "/verify/copy").unwrap().unwrap(),
            ["ro", "nosuid", "nodev", "noexec", "relatime"]
        );
        assert_eq!(copy_mount_options(info, "/verify/other").unwrap(), None);
        assert!(copy_mount_options("1 2 3 4 /verify/copy", "/verify/copy").is_err());
        assert_eq!(
            copy_mount_options("  1\t2 3 4   /verify/copy   rw  ", "/verify/copy")
                .unwrap()
                .unwrap(),
            ["rw"]
        );
    }

    #[test]
    fn stat_after_comm() {
        let stat = "4321 (clone (x) y) S 1 4321 4321 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 1 0 100 1000 10 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 3 0 0 0 0 0\n";
        let f = stat_fields(stat);
        assert_eq!(f[0], "S");
        assert_eq!(stat_number(&f, 1), Some(1.0));
        assert_eq!(stat_number(&f, 3), Some(4321.0));
        assert_eq!(stat_number(&f, 35), Some(17.0));
        assert_eq!(stat_number(&f, 99), None);
        // No ') ': JS slices from index 1.
        assert_eq!(stat_fields("ab c"), ["b", "c"]);
        assert_eq!(stat_fields(""), [""]);
        assert_eq!(stat_number(&stat_fields(""), 0), Some(0.0));
    }

    struct Choppy {
        got: Vec<u8>,
        calls: usize,
    }
    impl Write for Choppy {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.calls += 1;
            match self.calls % 3 {
                0 => Err(ErrorKind::WouldBlock.into()),
                1 => Err(ErrorKind::Interrupted.into()),
                _ => {
                    let n = buf.len().min(65_537);
                    self.got.extend_from_slice(&buf[..n]);
                    Ok(n)
                }
            }
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn tail_survives_partial_and_would_block_writes() {
        let mut out = Choppy {
            got: Vec::new(),
            calls: 0,
        };
        write_tail(&mut out).unwrap();
        assert_eq!(out.got.len(), TAIL_FILL + TAIL_TRAILER.len());
        assert!(out.got[..TAIL_FILL].iter().all(|b| *b == 120));
        assert_eq!(&out.got[TAIL_FILL..], b"\x1b[31m\0END\n");
    }

    #[test]
    fn zero_write_is_an_error() {
        struct Full;
        impl Write for Full {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Ok(0)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        assert_eq!(
            write_tail(&mut Full).unwrap_err().kind(),
            ErrorKind::WriteZero
        );
    }
}
