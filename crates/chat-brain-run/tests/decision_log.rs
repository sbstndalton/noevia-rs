//! decision-log.cjs `createDecisionLog` record(kind, entry): the line's bytes, the spread's key order, the
//! rotation rule (the file's bytes + the line's bytes against maxBytes, noevia#2887), the file mode and the echo.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use chat_brain_run::decision_log::{line, DecisionLog, FILE, MAX_BYTES};
use js_json::JValue;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};

fn j(text: &str) -> JValue {
    js_json::wtf16::parse(text).unwrap()
}

/// 2026-11-15T03:08:00.000Z.
const NOW: f64 = 1_794_712_080_000.0;

#[test]
fn the_line_is_at_kind_then_the_spread_entry() {
    let at = r#""at":"2026-11-15T03:08:00.000Z""#;
    assert_eq!(
        line("chat-brain", &j(r#"{"event":"brain.built","ms":12}"#), NOW).unwrap(),
        format!("{{{at},\"kind\":\"chat-brain\",\"event\":\"brain.built\",\"ms\":12}}\n")
    );
    // An entry's own `at`/`kind` replace the values in place.
    assert_eq!(
        line("route", &j(r#"{"kind":"qa","x":1,"at":"qa-at"}"#), NOW).unwrap(),
        "{\"at\":\"qa-at\",\"kind\":\"qa\",\"x\":1}\n"
    );
    // Array-index keys come first, ascending (JS property order).
    assert_eq!(
        line("k", &j(r#"{"b":1,"2":"two","0":"zero"}"#), NOW).unwrap(),
        format!("{{\"0\":\"zero\",\"2\":\"two\",{at},\"kind\":\"k\",\"b\":1}}\n")
    );
    // Spreading an array or a string copies its indices; null, numbers and booleans copy nothing.
    assert_eq!(
        line("k", &j(r#"["a",null]"#), NOW).unwrap(),
        format!("{{\"0\":\"a\",\"1\":null,{at},\"kind\":\"k\"}}\n")
    );
    assert_eq!(
        line("k", &JValue::Str("ab".into()), NOW).unwrap(),
        format!("{{\"0\":\"a\",\"1\":\"b\",{at},\"kind\":\"k\"}}\n")
    );
    for v in [JValue::Null, JValue::Undefined, JValue::Num(3.0), JValue::Bool(true)] {
        assert_eq!(line("k", &v, NOW).unwrap(), format!("{{{at},\"kind\":\"k\"}}\n"), "{v:?}");
    }
    // A string's surrogate pair spreads as two lone halves, written as JSON.stringify writes them.
    assert_eq!(
        line("k", &JValue::Str("\u{1f600}".into()), NOW).unwrap(),
        format!("{{\"0\":\"\\ud83d\",\"1\":\"\\ude00\",{at},\"kind\":\"k\"}}\n")
    );
    assert!(line("k", &j(r#"{"m":"qa-\udc00"}"#), NOW).unwrap().contains(r#""m":"qa-\udc00""#));
    // toISOString throws on an invalid time: nothing is written.
    assert!(line("k", &JValue::Null, f64::NAN).is_none());
    assert!(line("k", &JValue::Null, 8.64e15 + 1.0).is_none());
    assert_eq!(
        line("k", &JValue::Null, 0.0).unwrap(),
        "{\"at\":\"1970-01-01T00:00:00.000Z\",\"kind\":\"k\"}\n"
    );
}

#[test]
fn record_appends_rotates_once_over_the_limit_and_echoes() {
    let dir = tempfile::tempdir().unwrap();
    let echoed: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = Arc::clone(&echoed);
    let one = line("k", &j(r#"{"n":1}"#), NOW).unwrap();
    // Room for exactly two lines: the third rotates.
    let log = DecisionLog::with(
        dir.path(),
        "qa-decisions.jsonl",
        (one.len() * 2) as u64,
        Box::new(|| NOW),
        Some(Box::new(move |t: &str| sink.lock().unwrap().push(t.to_string()))),
    );
    let file = log.file().to_path_buf();
    log.record("k", &j(r#"{"n":1}"#));
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    log.record("k", &j(r#"{"n":2}"#));
    assert_eq!(std::fs::read_to_string(&file).unwrap().lines().count(), 2);
    log.record("k", &j(r#"{"n":3}"#));
    let rotated = dir.path().join("qa-decisions.jsonl.1");
    assert_eq!(std::fs::read_to_string(&rotated).unwrap().lines().count(), 2);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), line("k", &j(r#"{"n":3}"#), NOW).unwrap());
    // The next rotation replaces the old `.1`.
    log.record("k", &j(r#"{"n":4}"#));
    log.record("k", &j(r#"{"n":5}"#));
    let old = std::fs::read_to_string(&rotated).unwrap();
    assert!(old.contains(r#""n":3"#) && old.contains(r#""n":4"#) && !old.contains(r#""n":1"#), "{old}");
    assert_eq!(
        echoed.lock().unwrap()[0],
        r#"[system-one] k {"n":1}"#,
        "console.info's two arguments, one space apart"
    );
    assert_eq!(echoed.lock().unwrap().len(), 5);
}

#[test]
fn the_limit_counts_the_line_in_bytes_as_the_file_is_counted() {
    // noevia#2887 (core and port together): `size + Buffer.byteLength(line) > maxBytes`. A line of
    // three-byte characters is longer in bytes than in units; exactly its bytes fit, the next line rotates.
    let dir = tempfile::tempdir().unwrap();
    let entry = j(r#"{"t":"€€€€€€€€€€"}"#);
    let one = line("k", &entry, NOW).unwrap();
    let bytes = one.len() as u64;
    assert!(bytes > js_json::wtf16::len(&one) as u64);
    let file = dir.path().join(FILE);
    let log = DecisionLog::with(dir.path(), FILE, bytes, Box::new(|| NOW), None);
    log.record("k", &entry);
    assert_eq!(std::fs::metadata(&file).unwrap().len(), bytes);
    assert!(!dir.path().join(format!("{FILE}.1")).exists());
    log.record("k", &entry);
    assert_eq!(std::fs::metadata(dir.path().join(format!("{FILE}.1"))).unwrap().len(), bytes);
    assert_eq!(std::fs::metadata(&file).unwrap().len(), bytes);
    // Under the line's bytes but over its units: the rotation of a missing file fails, so the line is skipped
    // (as core's renameSync throw skips the append); before #2887 both wrote it past the bound.
    let small = tempfile::tempdir().unwrap();
    DecisionLog::with(small.path(), FILE, bytes - 1, Box::new(|| NOW), None).record("k", &entry);
    assert!(!small.path().join(FILE).exists());
    assert_eq!(MAX_BYTES, 1_048_576);
}

#[test]
fn a_missing_directory_never_fails_the_caller() {
    let dir = tempfile::tempdir().unwrap();
    let gone = dir.path().join("qa-missing");
    let log = DecisionLog::with(&gone, FILE, MAX_BYTES, Box::new(|| NOW), None);
    log.record("k", &JValue::Null);
    assert!(!gone.exists());
}

#[test]
fn threads_of_one_process_rotate_once_per_crossing() {
    // 8 threads x 25 records with room for 4 lines: every line is in the file or `.1` until a later
    // rotation replaces `.1`, so the two files together always hold the last 4..=8 lines, never fewer.
    let dir = tempfile::tempdir().unwrap();
    let one = line("k", &j(r#"{"n":0}"#), NOW).unwrap();
    let log = Arc::new(DecisionLog::with(
        dir.path(),
        FILE,
        (one.len() * 4) as u64,
        Box::new(|| NOW),
        None,
    ));
    let handles: Vec<_> = (0..8)
        .map(|_| {
            let log = Arc::clone(&log);
            std::thread::spawn(move || {
                for _ in 0..25 {
                    log.record("k", &j(r#"{"n":0}"#));
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    let read = |name: String| std::fs::read_to_string(dir.path().join(name)).unwrap_or_default();
    let current = read(FILE.to_string()).lines().count();
    let rotated = read(format!("{FILE}.1")).lines().count();
    assert!((1..=4).contains(&current), "{current}");
    assert_eq!(rotated, 4, "a rotation always moves a full file");
}
