//! Replays `tests/fixtures/load-refusal-node.v1.json` through the front's load decision
//! (src/model_maint/load_refusal.rs). The fixture is written by `tests/load-refusal-oracle.cjs` from
//! core's REAL budget-watch-pending.cjs `pendingRefusal` over generated fence directories, and from
//! `new Date(x).toISOString()`. Every case's files are made again here and the answer must be core's,
//! key order included. The one named difference (a fence dated with a string) must be refused as
//! damaged. Synthetic data only.
//!
//! The fixture is committed; `.github/workflows/load-refusal.yml` records it again from the pinned core
//! (`tests/fixtures/load-refusal-oracle.core-ref`) and compares the bytes.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]
use js_json::JValue;
use noevia_server::model_maint::load_refusal::{iso_of_ms, pending_refusal};

fn fixture() -> JValue {
    let path = std::env::var("NOEVIA_LOAD_REFUSAL_FIXTURE").unwrap_or_else(|_| {
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/load-refusal-node.v1.json"
        )
        .into()
    });
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    js_json::parse(&text).unwrap()
}

fn list(v: &JValue) -> &[JValue] {
    match v {
        JValue::Arr(items) => items,
        other => panic!("not a list: {other:?}"),
    }
}

fn s(v: &JValue) -> &str {
    v.as_str().unwrap()
}

#[test]
fn pending_refusal_answers_as_core() {
    let f = fixture();
    assert_eq!(f.get("version"), &JValue::Num(1.0));
    let cases = list(f.get("cases"));
    assert!(cases.len() >= 600, "{} cases", cases.len());
    let (mut fenced, mut pending, mut free, mut named) = (0, 0, 0, 0);
    for case in cases {
        let name = s(case.get("name"));
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("fences");
        if case.get("absent") != &JValue::Bool(true) {
            std::fs::create_dir(&dir).unwrap();
            for file in list(case.get("files")) {
                let path = dir.join(s(file.get("name")));
                if file.get("kind").as_str() == Some("dir") {
                    std::fs::create_dir(&path).unwrap();
                } else {
                    std::fs::write(&path, s(file.get("text"))).unwrap();
                }
            }
        }
        let given = (case.get("noDir") != &JValue::Bool(true)).then_some(dir.as_path());
        let revision = case.get("revision").as_str();
        let budget = case.get("budget").as_num().unwrap();
        let got = pending_refusal(given, s(case.get("model")), revision, budget);
        let answer = case.get("answer");
        assert!(answer.get("threw").is_nullish(), "{name}: core threw");
        let want = match answer.get("value") {
            JValue::Null => None,
            v => Some(v.get("body").clone()),
        };
        if case.get("atString") == &JValue::Bool(true) {
            // Named difference: core parses the string date; the port reads the fence as damaged.
            named += 1;
            let code = |v: &Option<JValue>| v.as_ref().map(|b| b.get("code").clone());
            if code(&want) == Some(JValue::from("inference_budget_unloaded")) {
                assert_eq!(
                    code(&got),
                    Some(JValue::from("inference_budget_pending")),
                    "{name}"
                );
                continue;
            }
        }
        match &want {
            None => free += 1,
            Some(b) if b.get("code").as_str() == Some("inference_budget_pending") => pending += 1,
            Some(_) => fenced += 1,
        }
        assert_eq!(got, want, "{name}");
    }
    eprintln!("replayed: {fenced} fenced, {pending} pending, {free} free, {named} string dates");
    assert!(
        fenced > 20 && pending > 20 && free > 20,
        "the generator must reach every answer"
    );
}

#[test]
fn dates_answer_as_to_iso_string() {
    let f = fixture();
    for d in list(f.get("dates")) {
        let ms = d.get("ms").as_num().unwrap();
        let want = d.get("iso").as_str();
        assert_eq!(iso_of_ms(ms).as_deref(), want, "{ms}");
    }
}
