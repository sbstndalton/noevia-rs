//! Which real engines the OCR tests need are missing here, so a test skips with that exact reason
//! instead of passing vacuously.

use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use nix::sys::signal::{killpg, Signal};
use nix::unistd::Pid;

/// The tools the real-engine OCR/PDF tests run, in the reference's order.
pub const TOOLS: [&str; 5] = ["tesseract", "pdftoppm", "pdfinfo", "pdftotext", "gs"];
/// The OCR language data they need.
pub const LANGUAGES: [&str; 2] = ["eng", "deu"];

/// What `missing_engines` asks of the machine (a seam for tests, as the reference patches
/// `shutil.which` and `subprocess.run`).
pub trait Probe {
    /// Whether `tool` is an executable on the search path.
    fn which(&self, tool: &str) -> bool;
    /// The stdout of `tesseract --list-langs`, or `None` when it cannot be started, fails or
    /// takes longer than 30 s.
    fn list_langs(&self) -> Option<Vec<u8>>;
}

/// The real machine: `PATH` lookup and a 30-second `tesseract --list-langs`.
pub struct SystemProbe;

fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

impl Probe for SystemProbe {
    fn which(&self, tool: &str) -> bool {
        if tool.contains('/') {
            return executable(Path::new(tool));
        }
        std::env::var_os("PATH").is_some_and(|path| {
            std::env::split_paths(&path).any(|dir| {
                let dir = if dir.as_os_str().is_empty() {
                    Path::new(".").to_path_buf()
                } else {
                    dir
                };
                executable(&dir.join(tool))
            })
        })
    }

    fn list_langs(&self) -> Option<Vec<u8>> {
        run_listing("tesseract", &["--list-langs"], Duration::from_secs(30))
    }
}

/// Runs `program args` for its stdout, within `limit` in all.
///
/// The child leads its own process group. Whatever is still in that group when the leader has
/// exited, or when `limit` runs out, is killed, so a descendant that inherited the pipes cannot
/// hold them open. The stdout reader is waited for only until the same deadline and is detached
/// if it outlives it, so this returns within `limit` however the child and its descendants
/// behave.
fn run_listing(program: &str, args: &[&str], limit: Duration) -> Option<Vec<u8>> {
    let deadline = Instant::now() + limit;
    let mut child = Command::new(program)
        .args(args)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let group = Pid::from_raw(i32::try_from(child.id()).ok()?);
    let stdout = child.stdout.take()?;
    let stderr = child.stderr.take()?;
    let (out_tx, out_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = std::io::Read::read_to_end(&mut { stdout }, &mut out);
        let _ = out_tx.send(out);
    });
    // Drain stderr too so a chatty child can never block on a full pipe.
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut { stderr }, &mut std::io::sink());
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = killpg(group, Signal::SIGKILL);
                let _ = child.wait();
                break None;
            }
        }
    };
    // The leader is gone; its descendants in the group go with it (ESRCH when none are left).
    let _ = killpg(group, Signal::SIGKILL);
    let out = out_rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok();
    status.filter(|s| s.success()).and(out)
}

/// Names of the real engines the OCR tests need that are not usable here (empty = all present).
pub fn missing_engines(probe: &dyn Probe) -> Vec<String> {
    let mut missing: Vec<String> = TOOLS
        .iter()
        .filter(|tool| !probe.which(tool))
        .map(|tool| (*tool).to_owned())
        .collect();
    if !missing.iter().any(|m| m == "tesseract") {
        let listed = probe.list_langs().unwrap_or_default();
        let listed = String::from_utf8_lossy(&listed);
        let installed: Vec<&str> = listed.split_whitespace().collect();
        missing.extend(
            LANGUAGES
                .iter()
                .filter(|lang| !installed.contains(lang))
                .map(|lang| format!("tesseract language data '{lang}'")),
        );
    }
    missing
}

/// The skip reason for `missing` ("" when nothing is missing).
pub fn skip_reason_from(missing: &[String]) -> String {
    if missing.is_empty() {
        String::new()
    } else {
        format!(
            "real-engine OCR/PDF tests need what is not installed here: {}",
            missing.join(", ")
        )
    }
}

/// The skip reason on this machine ("" when every engine is present).
pub fn skip_reason(probe: &dyn Probe) -> String {
    skip_reason_from(&missing_engines(probe))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// The pid a `sh` probe wrote for its backgrounded `sleep`, once that file appears.
    fn grandchild_pid(file: &Path, within: Duration) -> Option<i32> {
        let deadline = Instant::now() + within;
        while Instant::now() < deadline {
            if let Some(pid) = std::fs::read_to_string(file)
                .ok()
                .and_then(|s| s.trim().parse().ok())
            {
                return Some(pid);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }

    /// Whether `pid` has exited (or is only a zombie awaiting its reaper) within `within`.
    fn gone_within(pid: i32, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        loop {
            let state = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|s| s.rsplit(") ").next().map(|rest| rest.starts_with('Z')));
            match state {
                None | Some(true) => return true,
                Some(false) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Some(false) => return false,
            }
        }
    }

    #[test]
    fn a_grandchild_holding_the_pipe_cannot_outlive_the_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("grandchild.pid");
        let script = format!("sleep 60 & echo $! > '{}'; wait", pidfile.display());
        let started = Instant::now();
        let out = run_listing("sh", &["-c", &script], Duration::from_secs(1));
        let elapsed = started.elapsed();

        assert_eq!(out, None);
        assert!(
            elapsed < Duration::from_secs(5),
            "returned after {elapsed:?}"
        );
        let pid = grandchild_pid(&pidfile, Duration::from_secs(5)).unwrap();
        assert!(
            gone_within(pid, Duration::from_secs(5)),
            "grandchild {pid} survived"
        );
    }

    #[test]
    fn a_child_that_exits_cleanly_returns_at_once_even_if_a_descendant_keeps_stdout() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("grandchild.pid");
        let script = format!("sleep 60 & echo $! > '{}'; echo ok", pidfile.display());
        let started = Instant::now();
        let out = run_listing("sh", &["-c", &script], Duration::from_secs(30));

        assert_eq!(out.as_deref(), Some(&b"ok\n"[..]));
        assert!(started.elapsed() < Duration::from_secs(10));
        let pid = grandchild_pid(&pidfile, Duration::from_secs(5)).unwrap();
        assert!(
            gone_within(pid, Duration::from_secs(5)),
            "grandchild {pid} survived"
        );
    }
}
