//! `stamp.sh`: release and flip record files whose times come from the clock (#2632).

use std::io::Write;
use std::path::Path;

/// `^(GATE|GATE2|GO|GO2|NOGO|NOGO2|LIVE|DONE|AMEND[0-9]*)$`
pub fn kind_ok(kind: &str) -> bool {
    matches!(
        kind,
        "GATE" | "GATE2" | "GO" | "GO2" | "NOGO" | "NOGO2" | "LIVE" | "DONE"
    ) || kind
        .strip_prefix("AMEND")
        .is_some_and(|d| d.bytes().all(|b| b.is_ascii_digit()))
}

/// `body=$(cat)`: command substitution drops every trailing newline. (It also drops NUL bytes;
/// a body holding one is written as given here: record bodies are text.)
pub fn body_of(input: &[u8]) -> &[u8] {
    let end = input.iter().rposition(|b| *b != b'\n').map_or(0, |p| p + 1);
    input.get(..end).unwrap_or_default()
}

/// What a write prints and its exit status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub stdout: String,
    pub stderr: String,
    pub code: u8,
}

fn out(s: impl Into<String>, code: u8) -> Outcome {
    Outcome {
        stdout: s.into(),
        stderr: String::new(),
        code,
    }
}

/// `stamp.sh <file> <KIND> [--append] < body` at `epoch` on `host` (`hostname -s`).
/// A new file is created exclusively (never overwritten, a dangling link included).
pub fn write(file: &Path, kind: &str, mode: Option<&str>, body: &[u8], epoch: i64, host: &str) -> Outcome {
    if !kind_ok(kind) {
        return out("stamp_error=kind", 64);
    }
    let body = body_of(body);
    let now = crate::clock::kit_now(epoch);
    if mode == Some("--append") {
        if !file.is_file() {
            return out("stamp_error=append_to_missing_file", 1);
        }
        let mut rec = format!("---- {kind} appended {now} on {host} ----\n").into_bytes();
        rec.extend_from_slice(body);
        rec.push(b'\n');
        let w = std::fs::OpenOptions::new()
            .append(true)
            .open(file)
            .and_then(|mut f| f.write_all(&rec));
        if w.is_err() {
            return out("", 1);
        }
    } else {
        if mode.is_some_and(|m| !m.is_empty()) {
            return out("stamp_error=unknown_option", 64);
        }
        if file.exists() {
            return out("stamp_error=exists (use --append)", 1);
        }
        let mut rec = format!("{kind} written {now} on {host}\n").into_bytes();
        rec.extend_from_slice(body);
        rec.push(b'\n');
        let w = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(file)
            .and_then(|mut f| f.write_all(&rec));
        if w.is_err() {
            return out("", 1);
        }
    }
    out(format!("stamped {} {now}", file.display()), 0)
}

/// Every `[0-2][0-9]:[0-5][0-9](:[0-5][0-9])?Z` on a line, leftmost-longest and non-overlapping as
/// `grep -oE` finds them.
pub fn times_on(line: &[u8]) -> Vec<String> {
    let d = |i: usize, lo: u8, hi: u8| line.get(i).is_some_and(|b| (lo..=hi).contains(b));
    let mut found = Vec::new();
    let mut i = 0;
    while i < line.len() {
        let hm = d(i, b'0', b'2') && d(i + 1, b'0', b'9') && line.get(i + 2) == Some(&b':')
            && d(i + 3, b'0', b'5') && d(i + 4, b'0', b'9');
        if hm {
            let long = line.get(i + 5) == Some(&b':') && d(i + 6, b'0', b'5') && d(i + 7, b'0', b'9')
                && line.get(i + 8) == Some(&b'Z');
            let len = if long {
                9
            } else if line.get(i + 5) == Some(&b'Z') {
                6
            } else {
                0
            };
            if len > 0 {
                found.push(String::from_utf8_lossy(line.get(i..i + len).unwrap_or_default()).into_owned());
                i += len;
                continue;
            }
        }
        i += 1;
    }
    found
}

/// `stamp.sh --check <file>` for a file whose last write is `mtime` (epoch seconds): every time on
/// its first line more than 120 s from the write (on the write's UTC date) is named, exit 3.
/// An hour above 23 is a date error, exit 1 (as `date -d` fails under `set -e`).
pub fn check(file: &Path, first_line: &[u8], mtime: i64) -> Outcome {
    let (y, mo, d) = {
        let c = crate::clock::civil(mtime);
        (c.year, c.month, c.day)
    };
    let day = crate::clock::days_from_civil(y, mo, d) * 86_400;
    let mut lines = Vec::new();
    for t in times_on(first_line) {
        let b = t.as_bytes();
        let num = |i: usize| i64::from(b.get(i).copied().unwrap_or(b'0').saturating_sub(b'0'));
        let (h, m) = (num(0) * 10 + num(1), num(3) * 10 + num(4));
        let s = if b.len() == 9 { num(6) * 10 + num(7) } else { 0 };
        if h > 23 {
            return Outcome {
                stdout: lines.join("\n"),
                stderr: format!("date: invalid date '{} {}'", crate::clock::ymd(mtime), t.trim_end_matches('Z')),
                code: 1,
            };
        }
        let e = day + h * 3600 + m * 60 + s;
        let off = e - mtime;
        if off.abs() > 120 {
            lines.push(format!(
                "stamp_check: first-line time {t} is {off} s from the file's write time {}",
                crate::clock::hms(mtime)
            ));
        }
    }
    if lines.is_empty() {
        out(format!("stamp_check=ok {}", file.display()), 0)
    } else {
        Outcome {
            stdout: lines.join("\n"),
            stderr: String::new(),
            code: 3,
        }
    }
}

/// `hostname -s`: the host name up to its first dot.
pub fn short_host(name: &str) -> String {
    name.trim().split('.').next().unwrap_or_default().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_and_times() {
        assert!(kind_ok("GATE2") && kind_ok("AMEND") && kind_ok("AMEND12"));
        assert!(!kind_ok("gate") && !kind_ok("AMENDx") && !kind_ok("GO3"));
        assert_eq!(times_on(b"GO at 04:30Z and 04:31:07Z, 29:00Z x 4:30Z 12:34:5Z"), vec!["04:30Z", "04:31:07Z", "29:00Z"]);
        assert_eq!(body_of(b"a\n\nb\n\n"), b"a\n\nb");
        assert_eq!(short_host("ms02.lan\n"), "ms02");
    }
}
