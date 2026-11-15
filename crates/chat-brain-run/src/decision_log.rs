//! noevia-core `decision-log.cjs` `createDecisionLog({dir, name, maxBytes, now, echo})(kind, entry)`: the
//! durable, text-free decision record (`system-one-decisions.jsonl` in the data directory), one JSON line per
//! decision, one current file plus one rotated `.1`, each at most `maxBytes`. It never fails its caller.
//!
//! The line is `JSON.stringify({ at: now().toISOString(), kind, ...entry }) + '\n'`: the spread copies an
//! object's or an array's own keys (a string's code units, index by index) over `at` and `kind` in JS property
//! order, so array-index keys go first and a duplicate `at`/`kind` keeps its place with the entry's value.
//! Lone surrogates are written as `JSON.stringify` writes them (`\udxxx`). Rotation follows core byte for
//! byte: the file's size plus the line's UTF-8 length (`Buffer.byteLength(line)`, noevia#2887; the line is
//! ASCII-escaped where a lone surrogate would be, so its bytes are what is appended) against `maxBytes`. The
//! file is created with mode 0600.
//!
//! Named difference: core and this process may append to the same file (it is shared by every decision
//! kind); appends are whole lines (`O_APPEND`), but two writers crossing the rotation point at once can both
//! rotate, so the older half of the record can be lost, as with any two processes running core's code.

use js_json::JValue;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

/// `createDecisionLog`'s default `name`.
pub const FILE: &str = "system-one-decisions.jsonl";
/// `createDecisionLog`'s default `maxBytes`.
pub const MAX_BYTES: u64 = 1024 * 1024;

pub struct DecisionLog {
    file: PathBuf,
    max_bytes: u64,
    /// `now()` in milliseconds since the epoch.
    now: Box<dyn Fn() -> f64 + Send + Sync>,
    /// `echo(`[system-one] ${kind}`, JSON.stringify(entry))`, joined with one space as console.info does
    /// (standard error in [`DecisionLog::new`]; core's console.info writes standard output).
    echo: Option<Box<dyn Fn(&str) + Send + Sync>>,
    /// One record at a time in this process: core's synchronous record never interleaves, while threads
    /// here could both see the limit crossed and rotate twice (losing the rotated half).
    lock: std::sync::Mutex<()>,
}

fn system_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_millis() as f64)
}

impl DecisionLog {
    /// `createDecisionLog({ dir })`: the default name, 1 MiB, the system clock, echo to standard error.
    pub fn new(dir: &Path) -> Self {
        DecisionLog {
            file: dir.join(FILE),
            max_bytes: MAX_BYTES,
            now: Box::new(system_now),
            echo: Some(Box::new(|text: &str| eprintln!("{text}"))),
            lock: std::sync::Mutex::new(()),
        }
    }

    pub fn with(
        dir: &Path,
        name: &str,
        max_bytes: u64,
        now: Box<dyn Fn() -> f64 + Send + Sync>,
        echo: Option<Box<dyn Fn(&str) + Send + Sync>>,
    ) -> Self {
        DecisionLog {
            file: dir.join(name),
            max_bytes,
            now,
            echo,
            lock: std::sync::Mutex::new(()),
        }
    }

    pub fn file(&self) -> &Path {
        &self.file
    }

    /// `record(kind, entry)`.
    pub fn record(&self, kind: &str, entry: &JValue) {
        if let Some(echo) = &self.echo {
            // JSON.stringify(undefined) is undefined, which console.info prints as such.
            let text = js_json::wtf16::stringify(entry).unwrap_or_else(|| "undefined".to_string());
            echo(&format!("[system-one] {kind} {text}"));
        }
        let Some(line) = line(kind, entry, (self.now)()) else {
            return;
        };
        let _one = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let size = std::fs::metadata(&self.file).map_or(0, |m| m.len());
        // noevia#2887: bytes on both sides (core changed with this port).
        let bytes = line.len() as u64;
        if size + bytes > self.max_bytes {
            let mut rotated = self.file.clone().into_os_string();
            rotated.push(".1");
            if std::fs::rename(&self.file, rotated).is_err() {
                // core: the throw skips the append too.
                return;
            }
        }
        let _ = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(&self.file)
            .and_then(|mut f| f.write_all(line.as_bytes()));
    }
}

/// `JSON.stringify({ at, kind, ...entry }) + '\n'`; `None` where `toISOString` throws (a time value out of range).
pub fn line(kind: &str, entry: &JValue, now_ms: f64) -> Option<String> {
    if !now_ms.is_finite() || now_ms.abs() > 8.64e15 {
        return None;
    }
    let mut items = vec![
        ("at".to_string(), JValue::Str(server_export::js_date::iso(now_ms))),
        ("kind".to_string(), JValue::Str(kind.to_string())),
    ];
    match entry {
        JValue::Obj(pairs) => {
            for (k, v) in pairs {
                js_json::wtf16::set(&mut items, k, v.clone());
            }
        }
        JValue::Arr(values) => {
            for (i, v) in values.iter().enumerate() {
                js_json::wtf16::set(&mut items, &i.to_string(), v.clone());
            }
        }
        JValue::Str(s) => {
            let units = utf16_units(s);
            for (i, unit) in units.into_iter().enumerate() {
                js_json::wtf16::set(&mut items, &i.to_string(), JValue::Str(unit));
            }
        }
        _ => {}
    }
    let mut text = js_json::wtf16::stringify(&JValue::Obj(items))?;
    text.push('\n');
    Some(text)
}

/// A string's code units as one-unit strings (a pair's halves become mapped lone surrogates).
fn utf16_units(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut buf = [0u16; 2];
    for c in s.chars() {
        if js_json::wtf16::lone_unit(c).is_some() {
            out.push(c.to_string());
            continue;
        }
        for unit in c.encode_utf16(&mut buf).iter().copied() {
            match char::from_u32(u32::from(unit)) {
                Some(ch) => out.push(ch.to_string()),
                None => out.push(
                    js_json::wtf16::lone_char(unit)
                        .map(String::from)
                        .unwrap_or_default(),
                ),
            }
        }
    }
    out
}
