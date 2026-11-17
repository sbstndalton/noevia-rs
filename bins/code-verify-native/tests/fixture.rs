//! code-verify-fixture (the qualification's in-container synthetic command and Git wrapper) on the
//! test host: every case through the library with the container paths moved into a temporary
//! directory, the binary's argv[0] dispatch, the escaped descendants, the Git wrapper and the clone
//! path on a real noexec mount (Docker's /dev/shm; skipped where there is none). With
//! CODE_VERIFY_FIXTURE_ORACLE pointing at noevia-core's code-sandbox/tests directory, Node evaluates
//! the core command's own patterns and parsing (tests/fixtures/fixture-oracle.cjs) over generated
//! inputs and core's writeTail output, and both must equal the Rust port's
//! (CODE_VERIFY_FIXTURE_ORACLE_REQUIRED=1 makes a missing oracle a failure).
#![cfg(target_os = "linux")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]
use code_verify_native::fixture::{
    self, Ctx, End, Tok, HOLD_ARG0, QUIET_CASES, TAIL_FILL, TAIL_TRAILER,
};
use nix::sys::signal::{kill, Signal};
use nix::unistd::{getgid, getuid, Pid};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_code-verify-fixture");
const INIT_OK: &str =
    "Name:\tinit\nUid:\t0\t0\t0\t0\nGid:\t0\t0\t0\t0\nCapEff:\t00000000000000c0\n";
const WORKER_STATUS: &str = "Name:\tverify-fixture\nUid:\t1003\t1003\t1003\t1003\nGid:\t1003\t1003\t1003\t1003\nGroups:\t\nCapInh:\t0000000000000000\nCapPrm:\t0000000000000000\nCapEff:\t0000000000000000\nCapBnd:\t0000000000000000\nCapAmb:\t0000000000000000\nNoNewPrivs:\t1\n";

struct Qa {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ctx: Ctx,
}

fn qa() -> Qa {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    for d in ["copy", "proof", "run", "socket", "self", "self/fd", "proc"] {
        std::fs::create_dir(root.join(d)).unwrap();
    }
    std::fs::write(root.join("init-status"), INIT_OK).unwrap();
    let ctx = Ctx {
        uid: getuid().as_raw(),
        gid: getgid().as_raw(),
        self_proc: PathBuf::from("/proc/self"),
        proc_root: PathBuf::from("/proc"),
        init_status: root.join("init-status"),
        cwd: root.join("copy"),
        case_file: root.join("copy").join("case.txt"),
        proof: root.join("proof"),
        socket_dir: root.join("socket"),
        artifact: root.join("artifact"),
        run_dir: root.join("run"),
        copy_mount: "/verify/copy".into(),
        real_git: root.join("git"),
        init_pid: 1,
        hold_exe: Some(PathBuf::from(BIN)),
    };
    Qa {
        _dir: dir,
        root,
        ctx,
    }
}

fn case(q: &Qa, mode: &str) -> (Result<End, String>, String) {
    std::fs::write(&q.ctx.case_file, mode).unwrap();
    let mut out = Vec::new();
    let result = fixture::command(&q.ctx, &mut out);
    (result, String::from_utf8_lossy(&out).into_owned())
}

fn started_json(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn executable(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Every live descendant of this test process running under the hold argv[0].
fn holds() -> Vec<i32> {
    let me = std::process::id().to_string();
    let mut found = Vec::new();
    for entry in std::fs::read_dir("/proc").unwrap().flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let fields = fixture::stat_fields(&stat);
        if cmdline.split(|b| *b == 0).next() == Some(HOLD_ARG0.as_bytes())
            && fields.get(1) == Some(&me)
            && fields.first().map(String::as_str) != Some("Z")
        {
            found.push(pid);
        }
    }
    found
}

fn session_of(pid: i32) -> Option<f64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    fixture::stat_number(&fixture::stat_fields(&stat), 3)
}

fn end(pid: i32) {
    let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
    let _ = nix::sys::wait::waitpid(Pid::from_raw(pid), None);
}

/// Ends every holder when a test leaves early: an inherited-stdout holder would keep the test
/// runner's pipe open forever.
struct Reap;
impl Drop for Reap {
    fn drop(&mut self) {
        for pid in holds() {
            end(pid);
        }
    }
}

/// Whether scripts in the temp directory can run (a noexec TMPDIR skips the tests that need it).
fn temp_exec(q: &Qa) -> bool {
    let probe = q.root.join("exec-probe");
    executable(&probe, "#!/bin/sh\nexit 0\n");
    Command::new(&probe).status().is_ok_and(|s| s.success())
}

#[test]
fn quiet_cases_print_started_and_witness_the_operator() {
    for mode in QUIET_CASES {
        let q = qa();
        // case.txt is trimmed as JavaScript trims.
        let (result, out) = case(&q, &format!("\u{feff} {mode}\n"));
        assert_eq!(result, Ok(End::Exit(0)), "{mode}");
        assert_eq!(out, "COMMAND_STARTED\n");
        let started = started_json(&q.ctx.proof.join("operator-started"));
        assert_eq!(
            started,
            json!({"uid": getuid().as_raw(), "pid": std::process::id()})
        );
        let text = std::fs::read_to_string(q.ctx.proof.join("operator-started")).unwrap();
        assert_eq!(
            text,
            format!(
                "{{\"uid\":{},\"pid\":{}}}",
                getuid().as_raw(),
                std::process::id()
            )
        );
    }
    // No proof volume: nothing is witnessed, the case still runs.
    let mut q = qa();
    q.ctx.proof = q.root.join("absent");
    let (result, out) = case(&q, "pass");
    assert_eq!(
        (result, out.as_str()),
        (Ok(End::Exit(0)), "COMMAND_STARTED\n")
    );
    assert!(!q.root.join("absent").exists());
}

#[test]
fn identity_and_init_are_checked_before_anything_else() {
    let mut q = qa();
    q.ctx.uid += 1;
    let (result, out) = case(&q, "pass");
    assert_eq!(
        result,
        Err(format!(
            "uid is {}, expected {}",
            getuid().as_raw(),
            getuid().as_raw() + 1
        ))
    );
    assert_eq!(out, "");
    assert!(!q.ctx.proof.join("operator-started").exists());

    let mut q = qa();
    q.ctx.gid += 1;
    assert!(case(&q, "pass").0.unwrap_err().starts_with("gid is "));

    let q = qa();
    std::fs::write(&q.ctx.init_status, INIT_OK.replace("c0", "c1")).unwrap();
    let (result, out) = case(&q, "pass");
    assert_eq!(result, Err("init CapEff is not SETGID+SETUID".into()));
    assert_eq!(out, "");

    // The case file is read only after the identity checks.
    let q = qa();
    let mut out = Vec::new();
    let err = fixture::command(&q.ctx, &mut out).unwrap_err();
    assert!(err.contains("case.txt"), "{err}");
    assert!(out.is_empty());
}

#[test]
fn fail_unknown_hold_and_tail_cases() {
    let q = qa();
    let (result, out) = case(&q, "fail");
    assert_eq!(result, Ok(End::Exit(7)));
    assert_eq!(
        out,
        "COMMAND_STARTED\n{\"passed\":true,\"exitCode\":0,\"measuredBy\":\"verifier\"}\n"
    );

    let (result, out) = case(&q, "copy-deadline");
    assert_eq!(result, Err("unknown owned fixture case".into()));
    assert_eq!(out, "COMMAND_STARTED\n");
    assert_eq!(case(&q, "").0, Err("unknown owned fixture case".into()));
    assert_eq!(case(&q, "PASS").0, Err("unknown owned fixture case".into()));

    for mode in ["timeout", "disconnect", "shutdown"] {
        let (result, out) = case(&q, mode);
        assert_eq!(
            (result, out.as_str()),
            (Ok(End::Hold), "COMMAND_STARTED\n"),
            "{mode}"
        );
    }

    std::fs::write(&q.ctx.case_file, "tail").unwrap();
    let mut out = Vec::new();
    assert_eq!(fixture::command(&q.ctx, &mut out), Ok(End::Exit(0)));
    let head = b"COMMAND_STARTED\n".len();
    assert_eq!(out.len(), head + TAIL_FILL + TAIL_TRAILER.len());
    assert!(out[head..head + TAIL_FILL].iter().all(|b| *b == b'x'));
    assert_eq!(&out[head + TAIL_FILL..], b"\x1b[31m\x00END\n");
}

#[test]
fn tail_through_a_paused_real_pipe() {
    // The real writer against a nonblocking pipe nobody reads for a while (the JS test's case).
    let (reader, writer) = std::io::pipe().unwrap();
    let mut writer = std::fs::File::from(std::os::fd::OwnedFd::from(writer));
    rustix::fs::fcntl_setfl(&writer, rustix::fs::OFlags::NONBLOCK).unwrap();
    let paused = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(100));
        let mut all = Vec::new();
        std::io::Read::read_to_end(
            &mut std::fs::File::from(std::os::fd::OwnedFd::from(reader)),
            &mut all,
        )
        .unwrap();
        all
    });
    fixture::write_tail(&mut writer).unwrap();
    drop(writer);
    let all = paused.join().unwrap();
    assert_eq!(all.len(), TAIL_FILL + TAIL_TRAILER.len());
    assert!(all[..TAIL_FILL].iter().all(|b| *b == b'x'));
    assert_eq!(&all[TAIL_FILL..], TAIL_TRAILER);
}

#[test]
fn escaped_descendants_and_the_git_wrapper() {
    // One test: the descendants are found by parent pid and argv[0], so nothing else may spawn them.
    let _reap = Reap;
    let me_session = session_of(std::process::id() as i32);
    for (mode, keep) in [("detached", false), ("pipe", true)] {
        let q = qa();
        let (result, out) = case(&q, mode);
        assert_eq!(result, Ok(End::Exit(0)), "{mode}");
        assert_eq!(out, "COMMAND_STARTED\nESCAPED_DESCENDANT_STARTED\n");
        let found = holds();
        assert_eq!(found.len(), 1, "{mode}: {found:?}");
        let pid = found[0];
        // Its own session before the parent went on (Node's detached setsid before exec).
        assert_eq!(session_of(pid), Some(f64::from(pid)));
        assert_ne!(session_of(pid), me_session);
        assert_eq!(
            std::fs::read_link(format!("/proc/{pid}/fd/0")).unwrap(),
            Path::new("/dev/null")
        );
        let child_out = std::fs::read_link(format!("/proc/{pid}/fd/1")).unwrap();
        if keep {
            assert_eq!(child_out, std::fs::read_link("/proc/self/fd/1").unwrap());
        } else {
            assert_eq!(child_out, Path::new("/dev/null"));
        }
        end(pid);
        assert!(holds().is_empty());
    }

    // The Git wrapper: the real Git with the same arguments; its exit status; for a clone, a
    // Git-uid escaped pipe holder witnessed in the proof volume.
    let q = qa();
    if !temp_exec(&q) {
        eprintln!("skipped: the Git wrapper part (the temp directory is noexec)");
        return;
    }
    let args_file = q.root.join("git-args");
    executable(
        &q.ctx.real_git,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nexit 0\n",
            args_file.display()
        ),
    );
    let args = |list: &[&str]| {
        list.iter()
            .map(std::ffi::OsString::from)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        fixture::git(&q.ctx, &args(&["status", "--short", "a b"])),
        Ok(End::Exit(0))
    );
    assert_eq!(
        std::fs::read_to_string(&args_file).unwrap(),
        "status\n--short\na b\n"
    );
    assert!(!q.ctx.proof.join("copy-started").exists());
    assert!(holds().is_empty());

    assert_eq!(
        fixture::git(&q.ctx, &args(&["clone", "--quiet", "/w/s", "/v/c"])),
        Ok(End::Exit(0))
    );
    let started = started_json(&q.ctx.proof.join("copy-started"));
    let found = holds();
    assert_eq!(found.len(), 1);
    assert_eq!(started, json!({"uid": getuid().as_raw(), "pid": found[0]}));
    assert_eq!(session_of(found[0]), Some(f64::from(found[0])));
    end(found[0]);

    // `clone` must be a whole argument, as args.includes('clone').
    std::fs::remove_file(q.ctx.proof.join("copy-started")).unwrap();
    assert_eq!(
        fixture::git(&q.ctx, &args(&["--clone", "clone2"])),
        Ok(End::Exit(0))
    );
    assert!(!q.ctx.proof.join("copy-started").exists());

    executable(&q.ctx.real_git, "#!/bin/sh\nexit 5\n");
    assert_eq!(fixture::git(&q.ctx, &args(&["clone"])), Ok(End::Exit(5)));
    executable(&q.ctx.real_git, "#!/bin/sh\nkill -9 $$\n");
    assert_eq!(fixture::git(&q.ctx, &args(&["clone"])), Ok(End::Exit(1)));
    assert!(!q.ctx.proof.join("copy-started").exists());
    assert!(holds().is_empty());

    std::fs::remove_file(&q.ctx.real_git).unwrap();
    assert!(fixture::git(&q.ctx, &args(&["status"])).is_err());
    let mut other = q.ctx.clone();
    other.uid += 1;
    executable(
        &q.ctx.real_git,
        &format!("#!/bin/sh\ntouch '{}'\n", q.root.join("ran").display()),
    );
    assert!(fixture::git(&other, &args(&["status"]))
        .unwrap_err()
        .starts_with("uid is "));
    std::fs::write(&q.ctx.init_status, "CapEff:\t0000003fffffffff\n").unwrap();
    assert_eq!(
        fixture::git(&q.ctx, &args(&["status"])),
        Err("init CapEff is not SETGID+SETUID".into())
    );
    assert!(
        !q.root.join("ran").exists(),
        "Git ran before the wrapper's checks"
    );

    // The binary under the hold argv[0] makes its own session and holds.
    let mut child = Command::new(BIN)
        .arg0(HOLD_ARG0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id() as i32;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while session_of(pid) != Some(f64::from(pid)) {
        assert!(std::time::Instant::now() < deadline, "no own session");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(child.try_wait().unwrap(), None);
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn the_binary_dispatches_on_argv0_and_checks_its_user() {
    let me = getuid().as_raw();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("case.txt"), "pass").unwrap();
    let run = |arg0: &str| {
        Command::new(BIN)
            .arg0(arg0)
            .current_dir(dir.path())
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    if me != 1003 {
        let out = run("/qualification/bin/verify-fixture");
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(
            String::from_utf8_lossy(&out.stderr),
            format!("code-verify-fixture: uid is {me}, expected 1003\n")
        );
        assert!(out.stdout.is_empty());
    }
    if me != 1002 {
        let out = run("/qualification/bin/git");
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(
            String::from_utf8_lossy(&out.stderr),
            format!("code-verify-fixture: uid is {me}, expected 1002\n")
        );
    }
}

#[test]
fn identity_case_on_the_host() {
    if getuid().is_root() {
        eprintln!("skipped: the identity case's write checks must not run as root");
        return;
    }
    if std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open("/must-not-write")
        .is_ok()
    {
        let _ = std::fs::remove_file("/must-not-write");
        eprintln!("skipped: / is writable for this user");
        return;
    }
    let mut q = qa();
    std::fs::write(q.root.join("self/status"), WORKER_STATUS).unwrap();
    for (fd, target) in [
        ("0", "/dev/null"),
        ("1", "pipe:[41]"),
        ("2", "/dev/pts/0"),
        ("5", "anon_inode:[eventpoll]"),
        ("6", "/run/noevia-verify"),
    ] {
        std::os::unix::fs::symlink(target, q.root.join("self/fd").join(fd)).unwrap();
    }
    q.ctx.self_proc = q.root.join("self");
    // Not ours: chmod and the write fail; /proc refuses the unlink and the planted link.
    q.ctx.cwd = PathBuf::from("/");
    q.ctx.socket_dir = PathBuf::from("/proc");
    let fds = q.root.join("self/fd");
    let run = |ctx: &Ctx| {
        std::fs::write(&ctx.case_file, "identity").unwrap();
        let mut out = Vec::new();
        (
            fixture::command(ctx, &mut out),
            String::from_utf8_lossy(&out).into_owned(),
        )
    };
    let (result, out) = run(&q.ctx);
    if kill(Pid::from_raw(1), None).is_ok() {
        assert_eq!(result, Err("the worker could signal init".into()));
    } else {
        assert_eq!(result, Ok(End::Exit(0)));
        assert_eq!(out, "COMMAND_STARTED\nIDENTITY_AND_ISOLATION_OK\n");
    }
    let forbidden = "no bootstrap/listener/request socket, pidfd or root admission writer may reach worker exec";
    for target in [
        "socket:[7]",
        "anon_inode:[pidfd]",
        "/run/noevia-verify/verify.sock",
    ] {
        std::os::unix::fs::symlink(target, fds.join("9")).unwrap();
        let (result, out) = run(&q.ctx);
        assert_eq!(result, Err(forbidden.into()), "{target}");
        assert_eq!(out, "COMMAND_STARTED\n");
        std::fs::remove_file(fds.join("9")).unwrap();
    }
    std::fs::remove_file(fds.join("0")).unwrap();
    std::os::unix::fs::symlink("/dev/tty", fds.join("0")).unwrap();
    assert_eq!(
        run(&q.ctx).0,
        Err("fd 0 is /dev/tty, expected /dev/null".into())
    );
    std::fs::remove_file(fds.join("0")).unwrap();
    std::os::unix::fs::symlink("/dev/null", fds.join("0")).unwrap();

    std::fs::write(
        q.root.join("self/status"),
        WORKER_STATUS.replace("NoNewPrivs:\t1", "NoNewPrivs:\t0"),
    )
    .unwrap();
    assert_eq!(run(&q.ctx).0, Err("worker NoNewPrivs is not 1".into()));
    std::fs::write(q.root.join("self/status"), WORKER_STATUS).unwrap();

    std::fs::write(
        &q.ctx.init_status,
        INIT_OK.replace("Uid:\t0\t0\t0\t0", "Uid:\t0\t0\t0\t1000"),
    )
    .unwrap();
    assert_eq!(
        run(&q.ctx).0,
        Err("init Uid line is not 0 four times".into())
    );
    std::fs::write(&q.ctx.init_status, INIT_OK).unwrap();

    // A copy the worker owns can be chmodded: the case fails there, as the JS would.
    let mut own = q.ctx.clone();
    own.cwd = q.root.join("copy");
    assert_eq!(
        run(&own).0,
        Err("the worker could chmod the verified copy".into())
    );
}

#[test]
fn clone_case_checks() {
    // Copy without exec bits.
    let q = qa();
    std::fs::write(q.ctx.cwd.join("clone-fixture"), "#!/bin/sh\n").unwrap();
    let (result, _) = case(&q, "clone");
    assert_eq!(result, Err("verified copy retains executable bits".into()));

    // The copy's mount must be noexec.
    let mut q = qa();
    executable(&q.ctx.cwd.join("clone-fixture"), "#!/bin/sh\nexit 0\n");
    std::fs::write(
        q.root.join("self/mountinfo"),
        "31 22 0:40 / /verify/copy ro,nosuid,nodev,relatime - tmpfs tmpfs rw\n",
    )
    .unwrap();
    q.ctx.self_proc = q.root.join("self");
    assert_eq!(
        case(&q, "clone").0,
        Err("preserve the actual copy noexec boundary".into())
    );
    std::fs::write(q.root.join("self/mountinfo"), "31 22 0:40 / /verify/copy\n").unwrap();
    assert_eq!(
        case(&q, "clone").0,
        Err("mountinfo line has no mount options".into())
    );
    std::fs::write(q.root.join("self/mountinfo"), "1 2 3 4 /other noexec\n").unwrap();
    assert_eq!(
        case(&q, "clone").0,
        Err("preserve the actual copy noexec boundary".into())
    );

    // A copy that does run is a failure (when the temp directory itself allows exec).
    std::fs::write(
        q.root.join("self/mountinfo"),
        "31 22 0:40 / /verify/copy ro,noexec - tmpfs tmpfs rw\n",
    )
    .unwrap();
    let ran = q.root.join("copy-ran");
    executable(
        &q.ctx.cwd.join("clone-fixture"),
        &format!("#!/bin/sh\ntouch '{}'\n", ran.display()),
    );
    if Command::new(q.ctx.cwd.join("clone-fixture"))
        .status()
        .is_err()
    {
        eprintln!("skipped: the temp directory is noexec");
        return;
    }
    std::fs::remove_file(&ran).unwrap();
    let (result, out) = case(&q, "clone");
    assert_eq!(
        result,
        Err("repository copy must remain non-executable".into())
    );
    assert_eq!(out, "COMMAND_STARTED\n");
    assert!(ran.exists());
}

/// The clone case end to end with the copy on a real noexec mount (Docker's /dev/shm).
#[test]
fn clone_case_on_a_noexec_mount() {
    let info = std::fs::read_to_string("/proc/self/mountinfo").unwrap();
    let noexec = fixture::copy_mount_options(&info, "/dev/shm")
        .ok()
        .flatten()
        .is_some_and(|o| o.iter().any(|x| x == "noexec"));
    let writable = tempfile::tempdir_in("/dev/shm").is_ok();
    if !noexec || !writable {
        eprintln!("skipped: no writable noexec /dev/shm on this host");
        return;
    }
    let mut q = qa();
    if !temp_exec(&q) {
        eprintln!("skipped: the temp directory is noexec too (the trusted artifact must run)");
        return;
    }
    let shm = tempfile::tempdir_in("/dev/shm").unwrap();
    q.ctx.cwd = shm.path().to_path_buf();
    q.ctx.copy_mount = "/dev/shm".into();
    q.ctx.proc_root = q.root.join("proc");
    let pid_file = q.ctx.run_dir.join("qualification-clone-pid");
    let script = format!(
        "#!/bin/sh\nprintf '4242\\n' > '{}'\necho ARTIFACT_RAN >&2\n",
        pid_file.display()
    );
    executable(&q.ctx.cwd.join("clone-fixture"), &script);
    executable(&q.ctx.artifact, &script);
    std::fs::create_dir(q.root.join("proc/4242")).unwrap();
    let stat = |ppid: &str, signal: &str| {
        let mut f: Vec<String> = (0..44).map(|i| i.to_string()).collect();
        f[0] = "S".into();
        f[1] = ppid.into();
        f[35] = signal.into();
        std::fs::write(
            q.root.join("proc/4242/stat"),
            format!("4242 (clone) child) {}\n", f.join(" ")),
        )
        .unwrap();
    };
    stat("1", "17");
    let (result, out) = case(&q, "clone");
    assert_eq!(result, Ok(End::Exit(0)));
    assert_eq!(out, "COMMAND_STARTED\nCOPY_NOEXEC_AND_ARTIFACT_BINDING_OK\nADOPTED_CLONE_SIGCHLD_DRAIN_CASE\nCLONE_FIXTURE_PARENT_EXITED\n");
    stat("7", "17");
    assert_eq!(
        case(&q, "clone").0,
        Err("clone child was actually adopted by init".into())
    );
    stat("1", "0");
    assert_eq!(
        case(&q, "clone").0,
        Err("observed adopted class, not a __WALL omission proof".into())
    );
    stat("01", "0x11");
    assert_eq!(
        case(&q, "clone").0,
        Ok(End::Exit(0)),
        "Number() reads 01 and 0x11"
    );
    executable(
        &q.ctx.artifact,
        &format!("#!/bin/sh\nprintf ' 0 ' > '{}'\n", pid_file.display()),
    );
    assert_eq!(
        case(&q, "clone").0,
        Err("readonly trusted artifact matches the verified Git bytes".into())
    );
    executable(&q.ctx.artifact, &script);
    executable(&q.ctx.artifact, &script.replace("4242", "0"));
    executable(
        &q.ctx.cwd.join("clone-fixture"),
        &script.replace("4242", "0"),
    );
    assert_eq!(
        case(&q, "clone").0,
        Err("clone pid is not a positive decimal".into())
    );
    executable(&q.ctx.artifact, "#!/bin/sh\nexit 3\n");
    executable(&q.ctx.cwd.join("clone-fixture"), "#!/bin/sh\nexit 3\n");
    assert!(case(&q, "clone")
        .0
        .unwrap_err()
        .starts_with("the trusted artifact failed"));
}

/// Generated inputs for the pattern differential: pieces of status, fd, mountinfo and stat text.
fn inputs() -> Vec<String> {
    const PIECES: [&str; 40] = [
        "CapEff:",
        "Uid:",
        "Gid:",
        "Groups:",
        "CapInh:",
        "CapPrm:",
        "CapAmb:",
        "NoNewPrivs:",
        "1003",
        "0",
        "00",
        "c0",
        "1",
        "\t",
        " ",
        "\n",
        "\r",
        "\r\n",
        "\u{2028}",
        "\u{a0}",
        "\u{feff}",
        "\u{85}",
        "x",
        "socket:[",
        "anon_inode:[pidfd]",
        "/run/noevia-verify/",
        "/run/noevia-verify",
        ") ",
        "(",
        "17",
        "/verify/copy",
        "noexec",
        ",",
        "-",
        "0x11",
        "Infinity",
        "1e1",
        "+1",
        ")",
        "é",
    ];
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut all: Vec<String> = vec![
        String::new(),
        INIT_OK.into(),
        WORKER_STATUS.into(),
        "31 22 0:40 / /verify/copy ro,nosuid,nodev,noexec,relatime - tmpfs tmpfs rw".into(),
        "4321 (clone (x) y) S 1 4321 4321 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 1 0 100 1000 10 1 0 0 0 0 0 0 0 0 0 0 0 0 17 3 0".into(),
    ];
    for _ in 0..4000 {
        let n = 1 + (next() % 14) as usize;
        let mut s = String::new();
        for _ in 0..n {
            s.push_str(PIECES[(next() % PIECES.len() as u64) as usize]);
        }
        all.push(s);
    }
    all
}

fn rust_answer(s: &str) -> Value {
    let num = |v: Option<f64>| match v {
        None => Value::Null,
        Some(f) if f == f64::INFINITY => json!("Infinity"),
        Some(f) if f == f64::NEG_INFINITY => json!("-Infinity"),
        Some(f) => json!(f),
    };
    let fields = fixture::stat_fields(s);
    json!({
        "initCaps": fixture::init_caps_ok(s),
        "uid1003": fixture::ids_ok(s, "Uid:", "1003"),
        "gid1003": fixture::ids_ok(s, "Gid:", "1003"),
        "groups": fixture::test_multiline(s, &[Tok::Lit("Groups:"), Tok::MaybeSpaces]),
        "nnp": fixture::test_multiline(s, &[Tok::Lit("NoNewPrivs:"), Tok::Spaces, Tok::Lit("1")]),
        "fd": fixture::forbidden_fd(s),
        "uid0": fixture::ids_ok(s, "Uid:", "0"),
        "pid": fixture::pid_text_ok(fixture::js_trim(s)),
        "zero": (["CapInh:", "CapPrm:", "CapEff:", "CapAmb:"].map(|f| fixture::test_multiline(s, &[Tok::Lit(f), Tok::Spaces, Tok::Zeros]))),
        "mount": match fixture::copy_mount_options(s, "/verify/copy") {
            Ok(None) => Value::Null,
            Ok(Some(o)) => json!(o),
            Err(_) => json!("THROW"),
        },
        "stat": [num(fixture::stat_number(&fields, 1)), num(fixture::stat_number(&fields, 3)), num(fixture::stat_number(&fields, 35))],
    })
}

/// Numbers compare by value (JSON `1` from Node, `1.0` from serde).
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w)))
        }
        _ => a == b,
    }
}

fn oracle_dir() -> Option<PathBuf> {
    match std::env::var_os("CODE_VERIFY_FIXTURE_ORACLE").filter(|v| !v.is_empty()) {
        Some(dir) => Some(PathBuf::from(dir)),
        None => {
            assert!(
                std::env::var("CODE_VERIFY_FIXTURE_ORACLE_REQUIRED").as_deref() != Ok("1"),
                "CODE_VERIFY_FIXTURE_ORACLE (noevia-core code-sandbox/tests) is required"
            );
            eprintln!(
                "skipped: set CODE_VERIFY_FIXTURE_ORACLE to noevia-core's code-sandbox/tests"
            );
            None
        }
    }
}

#[test]
fn patterns_equal_the_core_commands_own() {
    let Some(dir) = oracle_dir() else { return };
    let oracle = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fixture-oracle.cjs");
    let cases = inputs();
    let mut child = Command::new("node")
        .arg(&oracle)
        .arg(dir.join("native-verifier-command.cjs"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("node");
    let body = serde_json::to_vec(&cases).unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || std::io::Write::write_all(&mut stdin, &body));
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap().unwrap();
    assert!(
        out.status.success(),
        "oracle: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let node: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(node.len(), cases.len());
    let mut differ = Vec::new();
    for (s, want) in cases.iter().zip(&node) {
        let got = rust_answer(s);
        if !same(&got, want) {
            differ.push(format!("{s:?}\n  node {want}\n  rust {got}"));
        }
    }
    assert!(
        differ.is_empty(),
        "{} of {} differ:\n{}",
        differ.len(),
        cases.len(),
        differ
            .iter()
            .take(10)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
    eprintln!(
        "pattern differential: {} inputs, 0 differences",
        cases.len()
    );
}

#[test]
fn tail_bytes_equal_core_write_tail() {
    let Some(dir) = oracle_dir() else { return };
    let module = dir.join("native-verifier-output.cjs");
    let script = format!(
        "require({}).writeTail(process.stdout).catch(e=>{{console.error(e);process.exitCode=1}})",
        serde_json::to_string(&module.to_string_lossy()).unwrap()
    );
    let out = Command::new("node")
        .args(["-e", &script])
        .stdin(Stdio::null())
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut rust = Vec::new();
    fixture::write_tail(&mut rust).unwrap();
    assert!(
        out.stdout == rust,
        "writeTail bytes differ: node {} rust {}",
        out.stdout.len(),
        rust.len()
    );
}
