//! The Coding-job part of a release idle gate (#1391): noevia deploy/tools/release-idle-jobs.cjs
//! over the native job store (server-projects `task_store` + `task_store_strict`) instead of the
//! image's core jobs.cjs. It reads the state root and every account directory under `users/` with
//! the strict list, so a job directory that cannot be read exactly is BUSY, never "no jobs"; only an
//! absent jobs directory counts as empty.
//!
//! Prints one line and exits, as the script does:
//!
//! | exit | line |
//! |---|---|
//! | 0 | `jobs_gate=idle accounts=<n>` |
//! | 2 | `jobs_gate=busy active=<n>` (an active Coding job) |
//! | 2 | `jobs_gate=busy reason=<why>` (unknown job state: unreadable, symlink, corrupt, cap) |
//! | 3 | `jobs_gate=error reason=<why>` (the gate itself cannot run) |
//!
//! Never prints account ids, paths or job contents, and never touches job state: it only lists
//! (the strictness probe uses a temporary directory of its own).
//!
//! Options as the script reads them (`-` arguments dropped, the first occurrence of a name taken,
//! its value the next argument, anything else ignored): `--state-root DIR` (default
//! `$UI_DATA_DIR`), `--cap N` (directories under `users/`, default 4096, ECMAScript `Number()`
//! read, a whole number of at least 1). `--jobs-module FILE` is read and ignored: the job store is
//! this binary's own.
//!
//! **Differences from the script, on purpose:**
//! 1. `jobs_gate=error reason=no-job-store` is never printed: there is no module to load. The
//!    strictness probe still runs (`job-store-not-strict` if this build's store ever stopped
//!    refusing unknown state), and its directory is removed on that path too (the script exited
//!    inside its `try` and left it behind).
//! 2. An account directory whose name is not UTF-8 is read under its real name. The script joined
//!    Node's decoded name (U+FFFD for the bad bytes), a path that does not exist, so that account's
//!    jobs read as "no jobs directory": idle whatever was running there.
//! 3. A journal the native reader holds unreadable where jobs.cjs folded it (a row that is not an
//!    object, a journal over the reader's size cap, a value it cannot hold: a number past the
//!    `f64` range, a character of U+10F800..U+10FFFF) is `busy reason=job-state-unknown`; the
//!    script could count it, or fail with `job-read-failed`. Every such difference refuses.
//!
//! Paths are joined as Node's `path.join` does (lexically normalised), so a state root with `..`
//! reads the same directories as the script.

use server_projects::task_store::{Options, Store};
use server_projects::task_store_strict::{self as strict, StrictFault};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The script's default `--cap`.
pub const DEFAULT_ACCOUNT_CAP: &str = "4096";

/// What one run prints and its exit status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// The one `jobs_gate=` line, without its newline (`None` when the gate died before one).
    pub stdout: Option<String>,
    /// A diagnostic, only when the gate died before a line (the script's uncaught exception).
    pub stderr: Option<String>,
    pub code: i32,
}

impl Outcome {
    fn line(line: String, code: i32) -> Self {
        Outcome {
            stdout: Some(line),
            stderr: None,
            code,
        }
    }
}

fn busy(reason: &str) -> Outcome {
    Outcome::line(format!("jobs_gate=busy reason={reason}"), 2)
}

fn error(reason: &str) -> Outcome {
    Outcome::line(format!("jobs_gate=error reason={reason}"), 3)
}

/// What a run reads besides its arguments.
#[derive(Debug, Clone)]
pub struct Env {
    /// `process.env.UI_DATA_DIR`.
    pub ui_data_dir: Option<String>,
    /// `os.tmpdir()`, where the strictness probe makes its directory.
    pub tmp_dir: PathBuf,
}

impl Env {
    /// The process's own environment.
    pub fn from_process() -> Self {
        Env {
            ui_data_dir: std::env::var_os("UI_DATA_DIR").map(|v| v.to_string_lossy().into_owned()),
            tmp_dir: PathBuf::from(os_tmpdir(&|name| {
                std::env::var_os(name).map(|v| v.to_string_lossy().into_owned())
            })),
        }
    }
}

/// Node's `os.tmpdir()` on POSIX: `TMPDIR`, else `TMP`, else `TEMP` (the first that is set and not
/// empty), else `/tmp`, with one trailing `/` dropped (not from `/` itself).
pub fn os_tmpdir(var: &dyn Fn(&str) -> Option<String>) -> String {
    let mut path = ["TMPDIR", "TMP", "TEMP"]
        .iter()
        .find_map(|name| var(name).filter(|v| !v.is_empty()))
        .unwrap_or_else(|| "/tmp".to_string());
    if path.len() > 1 && path.ends_with('/') {
        path.pop();
    }
    path
}

/// The script's `opt(name, fallback)` over its arguments with every `-` dropped.
fn opt<'a>(args: &'a [&'a str], name: &str) -> Option<&'a str> {
    let i = args.iter().position(|a| *a == name)?;
    args.get(i + 1).copied()
}

/// One run of the gate.
pub fn gate(args: &[String], env: &Env) -> Outcome {
    let args: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .filter(|a| *a != "-")
        .collect();
    let state_root = opt(&args, "--state-root")
        .map(str::to_string)
        .unwrap_or_else(|| env.ui_data_dir.clone().unwrap_or_default());
    let cap = string_to_number(opt(&args, "--cap").unwrap_or(DEFAULT_ACCOUNT_CAP));

    if state_root.is_empty() {
        return error("no-state-root");
    }
    // `!Number.isInteger(cap) || cap < 1`.
    let whole = cap.is_finite() && cap.trunc() == cap;
    if !whole || cap < 1.0 {
        return error("bad-cap");
    }
    match prove_strict(&env.tmp_dir) {
        Ok(true) => {}
        Ok(false) => return error("job-store-not-strict"),
        Err(e) => {
            return Outcome {
                stdout: None,
                stderr: Some(format!(
                    "release-idle-jobs: the strictness probe failed: {e}"
                )),
                code: 1,
            }
        }
    }

    // The account directories: the state root (legacy single-user data) and users/<id>. Anything
    // under users/ that is not a plain directory, or a users/ that cannot be read, is unknown state.
    let root = normalize(&state_root);
    let mut dirs: Vec<PathBuf> = vec![PathBuf::from(&root)];
    match fs::symlink_metadata(&state_root) {
        Err(_) => return busy("state-root-unreadable"),
        Ok(meta) if !meta.file_type().is_dir() => return busy("state-root-not-a-directory"),
        Ok(_) => {}
    }
    let users = PathBuf::from(join(&root, "users"));
    let users_meta = match fs::symlink_metadata(&users) {
        Ok(meta) => Some(meta),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(_) => return busy("users-unreadable"),
    };
    if let Some(meta) = users_meta {
        if !meta.file_type().is_dir() {
            return busy("users-not-a-directory");
        }
        let Ok(entries) = read_sorted(&users) else {
            return busy("users-unreadable");
        };
        if entries.len() as f64 > cap {
            return busy("too-many-accounts");
        }
        for (name, is_dir) in entries {
            if !is_dir {
                return busy("account-not-a-directory");
            }
            dirs.push(users.join(name));
        }
    }

    let mut active = 0usize;
    for dir in &dirs {
        let store = Store::new(dir, Options::default());
        match strict::list_strict(&store, Some("code"), strict::DEFAULT_CAP) {
            Ok(jobs) => active += jobs.iter().filter(|j| !strict::ended(j)).count(),
            Err(StrictFault::Unknown(_)) => return busy("job-state-unknown"),
            Err(StrictFault::Failed(_)) => return busy("job-read-failed"),
        }
    }
    if active > 0 {
        return Outcome::line(format!("jobs_gate=busy active={active}"), 2);
    }
    Outcome::line(format!("jobs_gate=idle accounts={}", dirs.len() - 1), 0)
}

/// `readdirSync(dir, { withFileTypes: true })` in libuv's (byte) order: each name and whether the
/// entry itself is a directory.
fn read_sorted(dir: &Path) -> io::Result<Vec<(std::ffi::OsString, bool)>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        out.push((entry.file_name(), entry.file_type()?.is_dir()));
    }
    out.sort_by(|a, b| a.0.as_encoded_bytes().cmp(b.0.as_encoded_bytes()));
    Ok(out)
}

/// The script's strictness probe: the job store must refuse a journal name that is a directory
/// (JOBS_UNKNOWN), or a store that reads unknown state as empty would pass the gate. `Ok(false)`:
/// the store did not refuse. The probe directory is removed whatever happens.
pub fn prove_strict(tmp_dir: &Path) -> io::Result<bool> {
    let probe = make_temp_dir(tmp_dir, "noevia-idle-probe-")?;
    let result = probe_once(&probe);
    let _ = fs::remove_dir_all(&probe);
    result
}

fn probe_once(probe: &Path) -> io::Result<bool> {
    fs::create_dir_all(
        probe
            .join("jobs")
            .join("00000000-0000-4000-8000-000000000000.jsonl"),
    )?;
    let store = Store::new(probe, Options::default());
    Ok(matches!(
        strict::list_strict(&store, None, strict::DEFAULT_CAP),
        Err(StrictFault::Unknown(_))
    ))
}

/// `fs.mkdtempSync(path.join(dir, prefix))`: a new directory, mode 0700, with six random characters
/// after the prefix.
fn make_temp_dir(dir: &Path, prefix: &str) -> io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64)
        ^ (u64::from(std::process::id()) << 32);
    for _ in 0..64 {
        let mut name = String::from(prefix);
        for _ in 0..6 {
            // xorshift64*: names only need to differ, not to be secret.
            seed ^= seed >> 12;
            seed ^= seed << 25;
            seed ^= seed >> 27;
            let n = seed.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 58;
            name.push(char::from(
                *CHARS.get(n as usize % CHARS.len()).unwrap_or(&b'x'),
            ));
        }
        let path = dir.join(name);
        match fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no free probe directory name",
    ))
}

/// Node's `path.join(a, b)` for two non-empty parts.
pub fn join(a: &str, b: &str) -> String {
    normalize(&format!("{a}/{b}"))
}

/// Node's `path.posix.normalize`: separators collapsed, `.` dropped, `..` resolved lexically (kept
/// at the front of a relative path, dropped at the root of an absolute one), a trailing separator
/// kept, `.` for an empty result.
pub fn normalize(path: &str) -> String {
    if path.is_empty() {
        return ".".into();
    }
    let absolute = path.starts_with('/');
    let trailing = path.ends_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|last| *last != "..") {
                    parts.pop();
                } else if !absolute {
                    parts.push("..");
                }
            }
            s => parts.push(s),
        }
    }
    let mut out = parts.join("/");
    if out.is_empty() {
        return match (absolute, trailing) {
            (true, _) => "/".into(),
            (false, true) => "./".into(),
            (false, false) => ".".into(),
        };
    }
    if trailing {
        out.push('/');
    }
    if absolute {
        format!("/{out}")
    } else {
        out
    }
}

/// ECMAScript WhiteSpace and LineTerminator, what `Number()` strips.
fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\u{9}' | '\u{a}' | '\u{b}' | '\u{c}' | '\u{d}' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// `Number(s)` for a string: ECMAScript StringToNumber (whitespace trimmed, empty is 0, signed
/// `Infinity`, `0x`/`0o`/`0b` literals of any length correctly rounded, any other text that is not
/// a decimal literal NaN). After code-harness js.rs `string_to_number`.
pub fn string_to_number(s: &str) -> f64 {
    let t = s.trim_matches(is_js_space);
    if t.is_empty() {
        return 0.0;
    }
    if !t.is_ascii() {
        return f64::NAN;
    }
    let t = t.as_bytes();
    if let (Some(b'0'), Some(p)) = (t.first(), t.get(1)) {
        let radix = match p {
            b'x' | b'X' => Some(16),
            b'o' | b'O' => Some(8),
            b'b' | b'B' => Some(2),
            _ => None,
        };
        if let Some(radix) = radix {
            return radix_value(t.get(2..).unwrap_or(&[]), radix);
        }
    }
    let (neg, body) = match t.first() {
        Some(b'+') => (false, t.get(1..).unwrap_or(&[])),
        Some(b'-') => (true, t.get(1..).unwrap_or(&[])),
        _ => (false, t),
    };
    if body == b"Infinity" {
        return if neg {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    if !decimal_literal(body) {
        return f64::NAN;
    }
    let text = std::str::from_utf8(body).unwrap_or("x");
    match text.parse::<f64>() {
        Ok(n) if neg => -n,
        Ok(n) => n,
        Err(_) => f64::NAN,
    }
}

/// StrUnsignedDecimalLiteral without `Infinity`: digits with an optional fraction (either side may
/// be empty, not both) and an optional exponent.
fn decimal_literal(b: &[u8]) -> bool {
    let digits = |s: &[u8], mut i: usize| {
        let start = i;
        while s.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        (i, i - start)
    };
    let (mut i, int) = digits(b, 0);
    let mut frac = 0;
    if b.get(i) == Some(&b'.') {
        let (j, n) = digits(b, i + 1);
        i = j;
        frac = n;
    }
    if int == 0 && frac == 0 {
        return false;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        let (j, n) = digits(b, i);
        if n == 0 {
            return false;
        }
        i = j;
    }
    i == b.len()
}

/// The value of a `0x`/`0o`/`0b` literal's digits, rounded to nearest, ties to even.
fn radix_value(digits: &[u8], radix: u32) -> f64 {
    if digits.is_empty() {
        return f64::NAN;
    }
    let width = match radix {
        16 => 4,
        8 => 3,
        _ => 1,
    };
    let mut bits: Vec<bool> = Vec::with_capacity(digits.len() * width);
    for &d in digits {
        let Some(v) = char::from(d).to_digit(radix) else {
            return f64::NAN;
        };
        for k in (0..width).rev() {
            bits.push((v >> k) & 1 == 1);
        }
    }
    let first = bits.iter().position(|&b| b).unwrap_or(bits.len());
    let bits = bits.get(first..).unwrap_or(&[]);
    if bits.len() <= 64 {
        let n = bits.iter().fold(0u64, |n, &b| (n << 1) | u64::from(b));
        return n as f64;
    }
    // The top 64 bits, with every lower set bit folded into the last one (a sticky bit below the
    // rounding position), round to the same double as the whole number.
    let (top, rest) = bits.split_at(64);
    let mut n = top.iter().fold(0u64, |n, &b| (n << 1) | u64::from(b));
    if rest.iter().any(|&b| b) {
        n |= 1;
    }
    let shift = i32::try_from(rest.len()).unwrap_or(i32::MAX);
    (n as f64) * 2f64.powi(shift)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_is_node_path_normalize() {
        for (input, want) in [
            ("", "."),
            ("/", "/"),
            ("//", "/"),
            ("a", "a"),
            ("a/", "a/"),
            ("a//b", "a/b"),
            ("./a", "a"),
            ("a/..", "."),
            ("a/../", "./"),
            ("../a", "../a"),
            ("a/../../b", "../b"),
            ("/..", "/"),
            ("/../a/./b/", "/a/b/"),
            ("/x/y/../z", "/x/z"),
            ("../..", "../.."),
        ] {
            assert_eq!(normalize(input), want, "{input:?}");
        }
        assert_eq!(join("/data/", "users"), "/data/users");
        assert_eq!(join("a/b/..", "users"), "a/users");
        assert_eq!(join(".", "users"), "users");
    }

    #[test]
    fn tmpdir_is_node_os_tmpdir() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| (*v).to_string())
            }
        };
        assert_eq!(os_tmpdir(&env(&[])), "/tmp");
        assert_eq!(os_tmpdir(&env(&[("TMPDIR", "/x/")])), "/x");
        assert_eq!(os_tmpdir(&env(&[("TMPDIR", "/")])), "/");
        assert_eq!(os_tmpdir(&env(&[("TMPDIR", ""), ("TMP", "/t")])), "/t");
        assert_eq!(os_tmpdir(&env(&[("TEMP", "/e//")])), "/e/");
    }

    #[test]
    fn number_is_ecmascript_string_to_number() {
        for (input, want) in [
            ("4096", 4096.0),
            (" 12\n", 12.0),
            ("", 0.0),
            ("0x10", 16.0),
            ("0b11", 3.0),
            ("0o17", 15.0),
            ("1e3", 1000.0),
            ("12.0", 12.0),
            ("+5", 5.0),
            ("-1", -1.0),
            (".5", 0.5),
            ("5.", 5.0),
        ] {
            assert_eq!(string_to_number(input), want, "{input:?}");
        }
        for input in [
            "abc",
            "1_000",
            "0x",
            "--1",
            "1e",
            ".",
            "١٢",
            "-0x5",
            "Infinityx",
        ] {
            assert!(string_to_number(input).is_nan(), "{input:?}");
        }
        assert_eq!(string_to_number("-Infinity"), f64::NEG_INFINITY);
    }
}
