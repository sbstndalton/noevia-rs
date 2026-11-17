//! noevia-core `code-sandbox/tests/native-verifier-client.cjs` (with `native-verifier-assertions.cjs`
//! and `native-verifier-cancel.cjs`) in Rust: the measured caller the native verifier's
//! qualification runs in its owned client container, beside the shared socket.
//!
//! Node's client drives core's own `server/code-verify.cjs` against the native verifier, so a
//! passing qualification proves that pair. This one drives this crate's [`Verify`], the client the
//! native front uses once it runs Code itself, so the same 22 qualification cases prove the Rust
//! pair. The binary `code-verify-qualify-client` is the entry point (`MODE HEAD`, as Node's
//! `client.cjs`); nothing in production calls it. The host side (start the verifier, inject
//! cancels and TERM, read the last stdout line) is core's `qualify-native-verifier.cjs` or its Rust
//! port in `code-verify-native`; it only needs the client's exit status and its last stdout line
//! (`{"case": MODE, ...}`), which are Node's.
//!
//! # Cases
//!
//! * Raw protocol cases (`malformed`, `partial`, `oversized`, `disconnect`, `shutdown`) speak to the
//!   socket directly: the verifier must close without one answer byte.
//! * Every other mode is a measured run through [`Verify::run`], judged by the same acceptance
//!   gates as Node ([`assert_refusal`], [`assert_not_admitted`], [`assert_final_admission`]) and the
//!   verifier's root-owned admission receipt ([`read_receipt`]).
//!
//! # Differences from Node (each one only refuses, or cannot be written in Rust)
//!
//! 1. Node also checks that the report is frozen and that a JSON copy of it is not measured. A
//!    [`crate::Report`] cannot be built outside this crate and nothing deserializes into one, so
//!    both hold by type and are not run.
//! 2. The receipt is read up to 1024 bytes (the `fstat` limit); a file that grew past it after the
//!    `fstat` is refused, Node read it whole.
//! 3. Answer bytes on the raw socket are kept as bytes and decoded once (lossily) for the
//!    diagnostic, Node decoded each chunk; a raw answer over 2 MiB is a failure of the case (Node
//!    crashed the process with an uncaught assertion: exit 1 either way; noevia#2871).
//! 5. The receipt and proof files are read with [`js_json::wtf16::parse`], which refuses a few texts
//!    `JSON.parse` reads (a number past the `f64` range, a character in the range it maps lone
//!    surrogates to, nesting past about 128 levels): a `SyntaxError` here.
//! 4. Failure texts are not Node's assertion texts (the host reads only the exit status and the
//!    last stdout line); the explicit messages of the assertion modules are kept.

use crate::net::errno_name;
use crate::{is_measured, CheckoutError, Options, Outcome, Request, Status, Verify};
use js_json::{wtf16, JValue};
use std::fmt;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// The shared verifier socket inside the client container.
pub const SOCKET: &str = "/run/noevia-verify/verify.sock";
/// The verifier's root-owned admission receipt.
pub const RECEIPT: &str = "/run/noevia-verify/.noevia-native-admission.json";
/// The independent witness mount (present only in the witnessed cases).
pub const PROOF: &str = "/qualification-proof";
/// The owned synthetic repository.
pub const SOURCE: &str = "/workspaces/synthetic";
/// The task the measured cases verify for.
pub const TASK_ID: &str = "owned-qualification";
pub const REVISION: f64 = 3.0;
/// The protocol cases that talk to the socket directly.
pub const RAW_MODES: [&str; 5] = [
    "malformed",
    "partial",
    "oversized",
    "disconnect",
    "shutdown",
];
/// The cases whose witness mount must not show an admitted operator command before the run.
const WITNESSED: [&str; 4] = [
    "copy-deadline",
    "copy-descendant",
    "admission-witness-control",
    "admission-early-control",
];
const REFUSED: [&str; 4] = [
    "bad-head",
    "unconfigured",
    "hostile-config",
    "copy-deadline",
];
const CONNECT_RETRY: Duration = Duration::from_secs(15);
const CONNECT_STEP: Duration = Duration::from_millis(50);
const SOCKET_DEADLINE: Duration = Duration::from_secs(20);
const MAX_RAW_ANSWER: usize = 2 * 1024 * 1024;
const MAX_RECEIPT: u64 = 1024;
/// `assert.ok(result.report.totalBytes >= 2 * 1024 * 1024)` in the `tail` case.
const TAIL_TOTAL: u64 = 2 * 1024 * 1024;
const TAIL_CAP: usize = 1024;

/// The raw cases' request id (`'ab'.repeat(16)`).
pub fn raw_nonce() -> String {
    "ab".repeat(16)
}

/// The measured cases' request id (`'cd'.repeat(16)`).
pub fn measured_nonce() -> String {
    "cd".repeat(16)
}

/// Why a case failed: what Node threw (`name`, `error.code`, `message`).
#[derive(Debug, Clone, PartialEq)]
pub struct Failure {
    /// `AssertionError`, `Error` or `SyntaxError`.
    pub name: &'static str,
    /// `error.code`: `ERR_ASSERTION` for an assertion, the errno name for a system error.
    pub code: Option<String>,
    pub message: String,
}

impl Failure {
    pub fn assertion(message: impl Into<String>) -> Failure {
        Failure {
            name: "AssertionError",
            code: Some("ERR_ASSERTION".into()),
            message: message.into(),
        }
    }

    pub fn error(message: impl Into<String>) -> Failure {
        Failure {
            name: "Error",
            code: None,
            message: message.into(),
        }
    }

    /// A system error as Node names it: `<syscall> <CODE> <path>` with `code` the errno name.
    fn io(e: &io::Error, syscall: &str, path: &Path) -> Failure {
        let code = e.raw_os_error().and_then(errno_name);
        let message = match code {
            Some(c) => format!("{syscall} {c} {}", path.display()),
            None => format!("{syscall} {e} {}", path.display()),
        };
        Failure {
            name: "Error",
            code: code.map(str::to_string),
            message,
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.name, self.code.as_deref()) {
            ("AssertionError", Some(code)) => {
                write!(f, "AssertionError [{code}]: {}", self.message)
            }
            (name, _) => write!(f, "{name}: {}", self.message),
        }
    }
}

fn ensure(condition: bool, message: &str) -> Result<(), Failure> {
    if condition {
        Ok(())
    } else {
        Err(Failure::assertion(message))
    }
}

/// `Object.is(value, n)` for a JSON value and a number.
fn is_num(value: &JValue, n: f64) -> bool {
    value
        .as_num()
        .is_some_and(|v| v == n && v.is_sign_negative() == n.is_sign_negative())
}

/// Where the client finds the verifier and its evidence. [`Paths::container`] is the client
/// container's fixed layout (the only one the binary uses); tests point it at a temporary tree.
#[derive(Debug, Clone)]
pub struct Paths {
    pub socket: PathBuf,
    pub receipt: PathBuf,
    pub proof: PathBuf,
    /// The source path sent to the verifier (a path in the VERIFIER's mount namespace).
    pub source: String,
    /// The receipt's required owner: root (`0, 0`) in the container.
    pub receipt_owner: (u32, u32),
}

impl Paths {
    pub fn container() -> Paths {
        Paths {
            socket: SOCKET.into(),
            receipt: RECEIPT.into(),
            proof: PROOF.into(),
            source: SOURCE.into(),
            receipt_owner: (0, 0),
        }
    }
}

/// `refusals[mode]`: the status and error code a refused case must end with.
pub fn refusal(mode: &str) -> Option<(&'static str, &'static str)> {
    Some(match mode {
        "bad-head" => ("error", "checkout"),
        "unconfigured" => ("unavailable", "not_configured"),
        "hostile-config" => ("error", "hostile_source"),
        "copy-deadline" => ("error", "checkout"),
        _ => return None,
    })
}

/// `assertRefusal(mode, result)` over the outcome's JSON (`{status, report, error}`).
pub fn assert_refusal(mode: &str, result: &JValue) -> Result<(), Failure> {
    let Some((status, code)) = refusal(mode) else {
        return Err(Failure::assertion("unknown refusal case"));
    };
    ensure(
        result.get("status").as_str() == Some(status),
        "unexpected refusal status",
    )?;
    // `result.error?.code`: reading `code` of null/undefined is undefined.
    ensure(
        result.get("error").get("code").as_str() == Some(code),
        "unexpected refusal code",
    )?;
    ensure(
        matches!(result.get("report"), JValue::Null),
        "a refusal is not a passing measured report",
    )
}

/// `assertNotAdmitted(directory)`: the witness mount exists and shows no admitted operator
/// command. Both checks follow symlinks, as `fs.statSync` and `fs.existsSync` do.
pub fn assert_not_admitted(directory: &Path) -> Result<(), Failure> {
    let meta = fs::metadata(directory).map_err(|e| Failure::io(&e, "stat", directory))?;
    ensure(meta.is_dir(), "independent witness mount must exist")?;
    ensure(
        !directory.join("operator-started").exists(),
        "operator command was admitted",
    )
}

/// `assertFinalAdmission(receipt, nonce, count)`.
pub fn assert_final_admission(receipt: &JValue, nonce: &str, count: f64) -> Result<(), Failure> {
    ensure(
        receipt.truthy() && receipt.type_of() == "object",
        "trusted receipt is required",
    )?;
    ensure(
        receipt.get("noevia").as_str() == Some("verify-admission/1"),
        "unexpected receipt kind",
    )?;
    ensure(
        receipt.get("nonce").as_str() == Some(nonce),
        "stale or unrelated admission evidence",
    )?;
    ensure(
        receipt.get("complete").as_bool() == Some(true),
        "unfinished admission evidence",
    )?;
    let spawned = receipt.get("testHelpersSpawned");
    // `=== 0 || === 1`: -0 passes here, and fails the `Object.is` count check below.
    ensure(
        spawned.as_num().is_some_and(|n| n == 0.0 || n == 1.0),
        "unexpected test-helper count",
    )?;
    ensure(is_num(spawned, count), "actual test-helper creation count")
}

/// `admissionReceipt()`: the verifier's receipt, opened without following a symlink and without
/// blocking, accepted only as a single-link regular file of the required owner, mode 0600, at most
/// 1024 bytes, and parsed as `JSON.parse` does.
pub fn read_receipt(paths: &Paths) -> Result<JValue, Failure> {
    let path = paths.receipt.as_path();
    let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits() as i32)
        .open(path)
        .map_err(|e| Failure::io(&e, "open", path))?;
    let meta = file
        .metadata()
        .map_err(|e| Failure::io(&e, "fstat", path))?;
    ensure(meta.is_file(), "receipt is not a regular file")?;
    ensure(meta.nlink() == 1, "receipt has another link")?;
    ensure(meta.uid() == paths.receipt_owner.0, "receipt owner")?;
    ensure(meta.gid() == paths.receipt_owner.1, "receipt group")?;
    ensure(meta.mode() & 0o7777 == 0o600, "receipt mode")?;
    ensure(meta.size() <= MAX_RECEIPT, "receipt size")?;
    let mut bytes = Vec::new();
    (&file)
        .take(MAX_RECEIPT + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| Failure::io(&e, "read", path))?;
    ensure(bytes.len() as u64 <= MAX_RECEIPT, "receipt size")?;
    let text = String::from_utf8_lossy(&bytes);
    wtf16::parse(&text).map_err(|_| Failure {
        name: "SyntaxError",
        code: None,
        message: "receipt is not JSON".into(),
    })
}

/// The receipt for a diagnostic: itself, or `{unavailable: error.code || 'invalid'}`.
pub fn receipt_summary(paths: &Paths) -> JValue {
    match read_receipt(paths) {
        Ok(v) => v,
        Err(f) => JValue::obj([(
            "unavailable",
            JValue::Str(f.code.unwrap_or_else(|| "invalid".into())),
        )]),
    }
}

fn retry_connect(e: &io::Error) -> bool {
    matches!(
        e.raw_os_error().and_then(errno_name),
        Some("ENOENT" | "ECONNREFUSED")
    )
}

/// `connect()`: the socket, retried every 50 ms for 15 s while it is missing or refusing.
pub fn connect(socket: &Path) -> Result<UnixStream, Failure> {
    let end = Instant::now() + CONNECT_RETRY;
    loop {
        match UnixStream::connect(socket) {
            Ok(s) => return Ok(s),
            Err(e) if retry_connect(&e) && Instant::now() < end => thread::sleep(CONNECT_STEP),
            Err(e) => return Err(Failure::io(&e, "connect", socket)),
        }
    }
}

enum Event {
    Closed,
    Failed(Failure),
    Stdin,
}

/// Errors Node's `error` handler ignores (the `close` that follows still counts).
fn ignorable(e: &io::Error) -> bool {
    matches!(
        e.raw_os_error().and_then(errno_name),
        Some("ECONNRESET" | "EPIPE")
    )
}

fn reader(mut stream: UnixStream, bytes: Arc<Mutex<Vec<u8>>>, events: mpsc::Sender<Event>) {
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => {
                let _ = events.send(Event::Closed);
                return;
            }
            Ok(n) => {
                let total = match bytes.lock() {
                    Ok(mut held) => {
                        held.extend_from_slice(chunk.get(..n).unwrap_or_default());
                        held.len()
                    }
                    Err(_) => MAX_RAW_ANSWER + 1,
                };
                if total > MAX_RAW_ANSWER {
                    let _ = events.send(Event::Failed(Failure::assertion("raw answer over 2 MiB")));
                    return;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if ignorable(&e) => {
                let _ = events.send(Event::Closed);
                return;
            }
            Err(e) => {
                let _ = events.send(Event::Failed(Failure {
                    name: "Error",
                    code: e.raw_os_error().and_then(errno_name).map(str::to_string),
                    message: format!("read {e}"),
                }));
                return;
            }
        }
    }
}

fn write_ignoring_reset(mut stream: &UnixStream, bytes: &[u8]) -> Result<(), Failure> {
    match stream.write_all(bytes) {
        Ok(()) => Ok(()),
        Err(e) if ignorable(&e) => Ok(()),
        Err(e) => Err(Failure {
            name: "Error",
            code: e.raw_os_error().and_then(errno_name).map(str::to_string),
            message: format!("write {e}"),
        }),
    }
}

fn wait(events: &mpsc::Receiver<Event>, deadline: Instant) -> Result<Event, Failure> {
    let left = deadline.saturating_duration_since(Instant::now());
    match events.recv_timeout(left) {
        Ok(Event::Failed(f)) => Err(f),
        Ok(e) => Ok(e),
        Err(_) => Err(Failure::error("qualification socket deadline")),
    }
}

/// The raw request line (`JSON.stringify(request) + '\n'`); an absent head is left out, as
/// `JSON.stringify` leaves out `undefined`.
pub fn raw_request(head: Option<&str>, source: &str) -> String {
    let mut items = vec![
        ("noevia".to_string(), JValue::Str("verify".into())),
        ("repo".to_string(), JValue::Str("synthetic".into())),
        ("source".to_string(), JValue::Str(source.into())),
    ];
    if let Some(h) = head {
        items.push(("headSha".to_string(), JValue::Str(h.into())));
    }
    items.push(("nonce".to_string(), JValue::Str(raw_nonce())));
    let mut line = wtf16::stringify(&JValue::Obj(items)).unwrap_or_default();
    line.push('\n');
    line
}

/// `raw()`: one raw protocol case. `stdin` is the host's cancel release (`disconnect` waits for
/// its first byte); `out` gets `SHUTDOWN_REQUEST_SENT` (shutdown) and the final case line.
pub fn raw(
    mode: &str,
    head: Option<&str>,
    paths: &Paths,
    stdin: Box<dyn Read + Send>,
    out: &mut dyn Write,
) -> Result<(), Failure> {
    if !RAW_MODES.contains(&mode) {
        return Err(Failure::error("unknown raw case"));
    }
    // Outside Node's try: a connect failure is not explained with protocol bytes.
    let stream = connect(&paths.socket)?;
    // Node's writes are asynchronous under its 20 s timer; a blocking write gets the same bound.
    let _ = stream.set_write_timeout(Some(SOCKET_DEADLINE));
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let result = raw_exchange(mode, head, paths, &stream, Arc::clone(&bytes), stdin, out);
    let _ = stream.shutdown(std::net::Shutdown::Both);
    let held = bytes.lock().map(|b| b.clone()).unwrap_or_default();
    result.map_err(|mut f| {
        let text = String::from_utf8_lossy(&held);
        let units = wtf16::len(&text);
        let tail = js_tail(&text, units.saturating_sub(4096));
        let received = wtf16::stringify(&JValue::Str(tail)).unwrap_or_default();
        let admission = wtf16::stringify(&receipt_summary(paths)).unwrap_or_default();
        f.message = format!("{}; received={received}; admission={admission}", f.message);
        f
    })
}

/// `s.slice(start)` in UTF-16 units (a pair cut in half keeps the low half's replacement).
fn js_tail(s: &str, start: usize) -> String {
    let mut units = 0usize;
    let mut out = String::new();
    for c in s.chars() {
        let w = c.len_utf16();
        if units >= start {
            out.push(c);
        } else if units + w > start {
            out.push('\u{FFFD}');
        }
        units += w;
    }
    out
}

fn raw_exchange(
    mode: &str,
    head: Option<&str>,
    paths: &Paths,
    stream: &UnixStream,
    bytes: Arc<Mutex<Vec<u8>>>,
    stdin: Box<dyn Read + Send>,
    out: &mut dyn Write,
) -> Result<(), Failure> {
    let (tx, events) = mpsc::channel();
    let read_half = stream
        .try_clone()
        .map_err(|e| Failure::io(&e, "dup", &paths.socket))?;
    {
        let (tx, bytes) = (tx.clone(), Arc::clone(&bytes));
        thread::spawn(move || reader(read_half, bytes, tx));
    }
    let deadline = Instant::now() + SOCKET_DEADLINE;
    let line = raw_request(head, &paths.source);
    match mode {
        "malformed" => write_ignoring_reset(stream, b"{not-json}\n")?,
        "partial" => write_ignoring_reset(stream, line.trim_end_matches('\n').as_bytes())?,
        "oversized" => write_ignoring_reset(stream, "x".repeat(65536).as_bytes())?,
        "disconnect" => {
            write_ignoring_reset(stream, line.as_bytes())?;
            // The host observer releases the cancel only after actual command admission
            // (`waitForCancellation`): a verifier that closes first fails the case.
            spawn_stdin(stdin, tx);
            if !matches!(wait(&events, deadline)?, Event::Stdin) {
                return Err(Failure::error(
                    "verifier closed before observed command cancellation",
                ));
            }
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        _ => {
            write_ignoring_reset(stream, line.as_bytes())?;
            writeln!(out, "SHUTDOWN_REQUEST_SENT")
                .and_then(|()| out.flush())
                .map_err(|e| Failure::error(format!("stdout {e}")))?;
        }
    }
    // `await closed`: a failure or the deadline before the close fails the case.
    while !matches!(wait(&events, deadline)?, Event::Closed) {}
    let empty = bytes.lock().map(|b| b.is_empty()).unwrap_or(false);
    ensure(
        empty,
        "refusal/cancellation cannot return a passing measurement",
    )
}

fn spawn_stdin(mut stdin: Box<dyn Read + Send>, events: mpsc::Sender<Event>) {
    thread::spawn(move || {
        let mut one = [0u8; 256];
        loop {
            match stdin.read(&mut one) {
                Ok(0) => return,
                Ok(_) => {
                    let _ = events.send(Event::Stdin);
                    return;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return,
            }
        }
    });
}

/// `measured()`: one measured case through [`Verify::run`]; the case line on success.
pub fn measured(mode: Option<&str>, head: Option<&str>, paths: &Paths) -> Result<JValue, Failure> {
    let m = mode.unwrap_or("");
    let nonce = measured_nonce();
    if WITNESSED.contains(&m) {
        assert_not_admitted(&paths.proof)?;
    }
    let mut options = Options::new(Some(format!("unix:{}", paths.socket.display())));
    options.timeout = Duration::from_secs(20);
    options.connect_retry = Duration::from_secs(15);
    options.tail_bytes = TAIL_CAP as f64;
    let fixed = nonce.clone();
    options.nonce = Box::new(move || Some(fixed.clone()));
    let verify = Verify::new(options);
    let bad_head = "1".repeat(40);
    let target_head = if m == "bad-head" {
        bad_head.as_str()
    } else {
        head.unwrap_or("")
    };
    let source = paths.source.clone();
    let checkout = move |id: &str, h: &str| -> Result<String, CheckoutError> {
        // Node's asserts inside verifyCheckout throw an AssertionError, which code-verify reports
        // as a checkout failure with its code.
        if id != TASK_ID || h != target_head {
            return Err(CheckoutError {
                code: Some("ERR_ASSERTION".into()),
                message: Some("Expected values to be strictly equal".into()),
            });
        }
        Ok(source.clone())
    };
    let request = Request {
        task_id: TASK_ID,
        repo: if m == "unconfigured" {
            "other"
        } else {
            "synthetic"
        },
        head_sha: target_head,
        revision: REVISION,
        verify_checkout: &checkout,
        cancel: None,
    };
    let outcome = verify.run(&request, &mut |_: &crate::Event<'_>| {});
    let result = outcome.to_json();
    judge(m, head.unwrap_or(""), &nonce, &outcome, &result, paths)?;
    let mut line = Vec::new();
    if let Some(m) = mode {
        line.push(("case".to_string(), JValue::Str(m.into())));
    }
    line.push(("status".to_string(), result.get("status").clone()));
    line.push(("report".to_string(), result.get("report").clone()));
    line.push(("error".to_string(), result.get("error").clone()));
    Ok(JValue::Obj(line))
}

fn result_text(result: &JValue) -> String {
    wtf16::stringify(result).unwrap_or_default()
}

fn read_proof(path: &Path) -> Result<JValue, Failure> {
    let text = fs::read(path).map_err(|e| Failure::io(&e, "open", path))?;
    wtf16::parse(&String::from_utf8_lossy(&text)).map_err(|_| Failure {
        name: "SyntaxError",
        code: None,
        message: "proof is not JSON".into(),
    })
}

/// The acceptance gates of `measured()` after the run, in Node's order.
fn judge(
    mode: &str,
    head: &str,
    nonce: &str,
    outcome: &Outcome,
    result: &JValue,
    paths: &Paths,
) -> Result<(), Failure> {
    if REFUSED.contains(&mode) {
        assert_refusal(mode, result)?;
        assert_final_admission(&read_receipt(paths)?, nonce, 0.0)?;
        if mode == "copy-deadline" {
            assert_not_admitted(&paths.proof)?;
        }
        return Ok(());
    }
    if mode == "saturation" {
        ensure(outcome.status != Status::Passed, "saturation passed")?;
        // `result.report?.passed ?? false` must be false.
        ensure(
            !outcome.report.as_ref().is_some_and(crate::Report::passed),
            "saturation report passed",
        )?;
        return Ok(());
    }
    let Some(report) = outcome.report.as_ref() else {
        return Err(Failure::assertion(result_text(result)));
    };
    let receipt = read_receipt(paths)?;
    assert_final_admission(&receipt, nonce, 1.0)?;
    ensure(
        is_measured(report, TASK_ID, head, REVISION),
        "report is not measured for this task",
    )?;
    for (task, sha, rev) in [
        ("other".to_string(), head.to_string(), REVISION),
        (TASK_ID.to_string(), "2".repeat(40), REVISION),
        (TASK_ID.to_string(), head.to_string(), 4.0),
    ] {
        ensure(
            !is_measured(report, &task, &sha, rev),
            "report measured for another binding",
        )?;
    }
    // `assert.equal(report.exitCode, n)` is `Object.is`: an answered -0 is not 0 (Verify counts it
    // as passed, as Node's `=== 0` does).
    let exit = |code: f64| {
        report
            .exit_code()
            .is_some_and(|v| v == code && v.is_sign_negative() == code.is_sign_negative())
    };
    match mode {
        "admission-early-control" => {
            ensure(outcome.status == Status::Failed, "early control must fail")?;
            ensure(exit(1.0), "early control exit code")?;
            // No JavaScript payload marker was reached.
            assert_not_admitted(&paths.proof)?;
            ensure(
                assert_final_admission(&receipt, nonce, 0.0).is_err(),
                "early control must have spawned a test helper",
            )?;
        }
        "fail" => {
            ensure(outcome.status == Status::Failed, "fail case must fail")?;
            ensure(exit(7.0), "fail case exit code")?;
        }
        "timeout" => {
            ensure(outcome.status == Status::Failed, "timeout case must fail")?;
            ensure(report.timed_out(), "timeout case must time out")?;
        }
        _ => {
            ensure(outcome.status == Status::Passed, &result_text(result))?;
            ensure(exit(0.0), "passing exit code")?;
            ensure(!report.timed_out(), "passing case timed out")?;
            let tail = report.tail();
            let has = |marker: &str| tail.contains(marker);
            if mode == "identity" {
                ensure(has("IDENTITY_AND_ISOLATION_OK"), "identity marker")?;
            }
            if mode == "detached" || mode == "pipe" {
                ensure(has("ESCAPED_DESCENDANT_STARTED"), "descendant marker")?;
            }
            if mode == "copy-descendant" {
                let proof = read_proof(&paths.proof.join("copy-started"))?;
                ensure(is_num(proof.get("uid"), 1002.0), "copy uid")?;
                ensure(
                    proof
                        .get("pid")
                        .as_num()
                        .is_some_and(|p| p.fract() == 0.0 && p.is_finite() && p > 0.0),
                    "copy pid",
                )?;
            }
            if mode == "admission-witness-control" {
                // Real admitted execution must trip the same witness used by copy-deadline.
                match assert_not_admitted(&paths.proof) {
                    Err(f) if f.to_string().contains("operator command was admitted") => {}
                    _ => return Err(Failure::assertion("witness did not see the admission")),
                }
                let proof = read_proof(&paths.proof.join("operator-started"))?;
                ensure(is_num(proof.get("uid"), 1003.0), "operator uid")?;
                ensure(
                    assert_final_admission(&receipt, nonce, 0.0).is_err(),
                    "admitted run must have spawned a test helper",
                )?;
            }
            if mode == "clone" {
                for marker in [
                    "COPY_NOEXEC_AND_ARTIFACT_BINDING_OK",
                    "NON_SIGCHLD_CLONE_READY",
                    "ADOPTED_CLONE_SIGCHLD_DRAIN_CASE",
                    "CLONE_FIXTURE_PARENT_EXITED",
                ] {
                    ensure(has(marker), marker)?;
                }
            }
            if mode == "tail" {
                ensure(report.truncated(), "tail truncated")?;
                ensure(
                    report.total_bytes().is_some_and(|t| t >= TAIL_TOTAL),
                    "tail total bytes",
                )?;
                ensure(tail.len() <= TAIL_CAP, "tail cap")?;
                ensure(!has("\u{1b}"), "tail escape")?;
                ensure(!has("\u{0}"), "tail NUL")?;
            }
        }
    }
    Ok(())
}

/// The whole client: `argv[2]` is the mode, `argv[3]` the head. Writes the case line to `out`.
pub fn run(
    mode: Option<&str>,
    head: Option<&str>,
    paths: &Paths,
    stdin: Box<dyn Read + Send>,
    out: &mut dyn Write,
) -> Result<(), Failure> {
    let line = match mode {
        Some(m) if RAW_MODES.contains(&m) => {
            raw(m, head, paths, stdin, out)?;
            JValue::obj([
                ("case", JValue::Str(m.into())),
                ("noAnswer", JValue::Bool(true)),
            ])
        }
        _ => measured(mode, head, paths)?,
    };
    let text = wtf16::stringify(&line).unwrap_or_default();
    writeln!(out, "{text}")
        .and_then(|()| out.flush())
        .map_err(|e| Failure::error(format!("stdout {e}")))
}
