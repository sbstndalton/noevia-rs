//! Port of noevia deploy/tools/flags.sh (verbatim copy in tests/oracle/, noevia 843fbaab): print the effective
//! NON-SECRET switches of a container (#1193) for release checks. Only allow-listed key names are ever read out of
//! the container's environment, and a key argument off the list is refused before docker is called. Not wired:
//! nothing calls it.
//!
//! The two regex tests of the script are written out as code, each with the semantics of the engine that runs it:
//! - the argument keys go through bash `[[ =~ ]]`: POSIX ERE over the WHOLE string, so `$` is the very end;
//! - the environment keys go through jq's `test()` (Oniguruma, Perl syntax, single-line): `^` is the start and
//!   `$` is the end OR just before one final newline. A container key `COWORK_VERSION\n` is therefore printed
//!   (as `COWORK_VERSION\n=value`, two output lines) although the same key as an argument is refused. Kept for
//!   parity; named in `tests/differential.rs`.
//!
//! Behaviour is the script's where `tests/differential.rs` can see it (bash + jq beside this binary, the same
//! PATH stub for docker, `LC_ALL=C`): options and their order, refusals, the docker call, every output line and
//! exit status.
//!
//! Named differences:
//! - jq is not needed, so "jq is required" cannot happen;
//! - `sort` is byte order here; the script's `sort` follows the caller's locale (equal under `LC_ALL=C`);
//! - jq's own error texts (exit 2 parse error, exit 5 runtime error) are this program's own, the statuses and the
//!   lines printed before the error are the same; jq 1.6 answers a parse error with 4, this program always with
//!   2 (jq 1.7 and later);
//! - serde_json refuses what jq reads: a lone surrogate escape (jq: U+FFFD) and nesting over 128 levels (jq:
//!   10000), reported as jq's parse error (exit 2).

use std::ffi::OsString;
use std::io::Write;
use std::os::unix::ffi::OsStringExt;
use std::process::{Command, Stdio};

use serde_json::Value;

pub const USAGE: &[u8] = b"usage: flags.sh [--keys] <container> [KEY...]\n";
const ME: &[u8] = b"flags.sh: ";

/// `^[A-Za-z0-9][A-Za-z0-9_.-]*$` over the whole container name (bash `[[ =~ ]]`).
pub fn is_container_name(s: &[u8]) -> bool {
    match s.split_first() {
        Some((first, rest)) => {
            first.is_ascii_alphanumeric()
                && rest
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(b))
        }
        None => false,
    }
}

fn in_set(b: &u8) -> bool {
    b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_'
}

/// The script's allow-list, anchored at both ends of the whole string (`$` = the very end):
/// `([A-Z0-9_]+_IMPL|NOEVIA_FEATURE_[A-Z0-9_]+|DECISION_LOAD_ADVISOR|LAYA_LOAD_ADVISOR|MODEL_AUTOCONFIG|
/// GGUF_PARSER|COWORK_CODE_NET_ADDR|COWORK_VERSION|DIARY_VERSION|MODEL_MANAGER_VERSION)`
/// (`LAYA_LOAD_ADVISOR` is the old alias of `DECISION_LOAD_ADVISOR`).
pub fn allowed(key: &[u8]) -> bool {
    const EXACT: [&[u8]; 8] = [
        b"DECISION_LOAD_ADVISOR",
        b"LAYA_LOAD_ADVISOR",
        b"MODEL_AUTOCONFIG",
        b"GGUF_PARSER",
        b"COWORK_CODE_NET_ADDR",
        b"COWORK_VERSION",
        b"DIARY_VERSION",
        b"MODEL_MANAGER_VERSION",
    ];
    if EXACT.contains(&key) {
        return true;
    }
    // `[A-Z0-9_]+_IMPL`: at least one character before `_IMPL`, every character in the set.
    if key.len() > 5 && key.ends_with(b"_IMPL") && key.iter().all(in_set) {
        return true;
    }
    // `NOEVIA_FEATURE_[A-Z0-9_]+`: at least one character after the prefix, every one in the set.
    match key.strip_prefix(b"NOEVIA_FEATURE_") {
        Some(rest) => !rest.is_empty() && rest.iter().all(in_set),
        None => false,
    }
}

/// The same pattern inside jq's `test()`: `$` also matches before one final newline.
pub fn allowed_in_jq(key: &str) -> bool {
    allowed(key.strip_suffix('\n').unwrap_or(key).as_bytes())
}

/// `docker inspect <container>` stdout (stderr dropped); `None` when docker fails or cannot be started.
pub trait Docker {
    fn inspect(&mut self, container: &[u8]) -> Option<Vec<u8>>;
}

/// Docker from PATH.
pub struct CliDocker;

impl Docker for CliDocker {
    fn inspect(&mut self, container: &[u8]) -> Option<Vec<u8>> {
        let out = Command::new("docker")
            .arg("inspect")
            .arg(OsString::from_vec(container.to_vec()))
            .stdin(Stdio::inherit())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        out.status.success().then_some(out.stdout)
    }
}

/// What the run wrote: the exit status and both streams.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Run {
    pub status: u8,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

fn line(parts: &[&[u8]]) -> Vec<u8> {
    let mut v = ME.to_vec();
    for p in parts {
        v.extend_from_slice(p);
    }
    v.push(b'\n');
    v
}

/// What jq's `(.[0].Config.Env // [])[]` does with one input value: the environment entries, or the reason jq
/// stops with exit 5.
fn env_entries(top: &Value) -> Result<Vec<&Value>, &'static str> {
    let first = match top {
        Value::Null => &Value::Null,
        Value::Array(xs) => xs.first().unwrap_or(&Value::Null),
        _ => return Err("cannot index with number"),
    };
    let config = match first {
        Value::Null => &Value::Null,
        Value::Object(m) => m.get("Config").unwrap_or(&Value::Null),
        _ => return Err("cannot index with string"),
    };
    let env = match config {
        Value::Null => &Value::Null,
        Value::Object(m) => m.get("Env").unwrap_or(&Value::Null),
        _ => return Err("cannot index with string"),
    };
    match env {
        // `// []`: null and false fall back to the empty array.
        Value::Null | Value::Bool(false) => Ok(Vec::new()),
        Value::Array(xs) => Ok(xs.iter().collect()),
        Value::Object(m) => Ok(m.values().collect()),
        _ => Err("cannot iterate"),
    }
}

/// The filter's output lines for one input value, in order, up to the entry jq stops at; the second field is true
/// when jq stopped with a runtime error.
fn filter(top: &Value, keys_only: bool, want: &[&[u8]]) -> (Vec<String>, bool) {
    let mut out = Vec::new();
    let Ok(entries) = env_entries(top) else {
        return (out, true);
    };
    for entry in entries {
        // `index("=")` and the slices need a string; anything else ends in an error before an output.
        let Value::String(s) = entry else {
            return (out, true);
        };
        let (k, v) = match s.split_once('=') {
            Some((k, v)) => (k, v),
            None => (s.as_str(), ""),
        };
        if !allowed_in_jq(k) {
            continue;
        }
        if !want.is_empty() && !want.contains(&k.as_bytes()) {
            continue;
        }
        out.push(if keys_only {
            k.to_owned()
        } else {
            format!("{k}={v}")
        });
    }
    (out, false)
}

/// The script run as a program.
pub fn program(args: &[Vec<u8>], docker: &mut dyn Docker) -> Run {
    let usage = || Run {
        status: 2,
        stderr: USAGE.to_vec(),
        ..Run::default()
    };
    let mut rest = args;
    let mut keys_only = false;
    if rest.first().map(Vec::as_slice) == Some(&b"--keys"[..]) {
        keys_only = true;
        rest = rest.get(1..).unwrap_or_default();
    }
    let Some((container, keys)) = rest.split_first() else {
        return usage();
    };
    if container.is_empty() || container.first() == Some(&b'-') {
        return usage();
    }
    if !is_container_name(container) {
        return Run {
            status: 2,
            stderr: line(&[b"bad container name"]),
            ..Run::default()
        };
    }
    for k in keys {
        if !allowed(k) {
            return Run {
                status: 2,
                stderr: line(&[b"refusing key not on the allow-list: ", k]),
                ..Run::default()
            };
        }
    }
    let Some(mut json) = docker.inspect(container) else {
        return Run {
            status: 1,
            stderr: line(&[b"docker inspect failed for ", container]),
            ..Run::default()
        };
    };
    // `json="$(...)"`: NUL bytes are dropped and trailing newlines stripped.
    json.retain(|b| *b != 0);
    while json.last() == Some(&b'\n') {
        json.pop();
    }
    let want: Vec<&[u8]> = keys.iter().map(Vec::as_slice).collect();

    let mut lines: Vec<String> = Vec::new();
    let mut status = 0u8;
    let mut stderr = Vec::new();
    for value in serde_json::Deserializer::from_slice(&json).into_iter::<Value>() {
        match value {
            Ok(top) => {
                let (out, failed) = filter(&top, keys_only, &want);
                lines.extend(out);
                if failed && status == 0 {
                    status = 5;
                    stderr = b"jq: error: cannot read the environment\n".to_vec();
                }
            }
            Err(_) => {
                status = 2;
                stderr = b"jq: error: cannot parse the input\n".to_vec();
                break;
            }
        }
    }
    // Each output is followed by a newline, then `sort` orders the physical lines (byte order here).
    let mut text: Vec<&str> = lines.iter().flat_map(|l| l.split('\n')).collect();
    text.sort_unstable();
    let mut stdout = Vec::new();
    for l in text {
        let _ = stdout.write_all(l.as_bytes());
        stdout.push(b'\n');
    }
    Run {
        status,
        stdout,
        stderr,
    }
}
