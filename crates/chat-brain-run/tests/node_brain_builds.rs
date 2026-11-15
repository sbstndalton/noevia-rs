//! Replays `fixtures/node-brain-builds.v1.json` (written by `record_brain_builds.cjs` from noevia-core's own
//! chat-brain.cjs createBrainBuilder): for every recorded chat and history, the reason, the brain, the framed
//! transcript the reasoner is sent and the decision lines (without `ms`) must come out of
//! `chat_brain_run::Builder` exactly; so must `SYSTEM` and `BRAIN_JSON_SCHEMA`. Recorded on the builder; until
//! then this test says so and passes, unless `BRAIN_BUILDS_ORACLE_REQUIRED=1`, when a missing fixture fails.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::sync::{Arc, Mutex};

use chat_brain_run::builder::{brain_json_schema, SYSTEM};
use chat_brain_run::{BoxFut, Builder, BuilderDeps, Completion};
use js_json::JValue;

fn recorded() -> Option<JValue> {
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/node-brain-builds.v1.json");
    match std::fs::read_to_string(&file) {
        Ok(text) => Some(js_json::parse(&text).expect("fixture")),
        Err(_) if std::env::var("BRAIN_BUILDS_ORACLE_REQUIRED").as_deref() == Ok("1") => {
            panic!(
                "{} is missing: record it with record_brain_builds.cjs",
                file.display()
            )
        }
        Err(_) => {
            eprintln!("{} not recorded yet: the replay is skipped", file.display());
            None
        }
    }
}

fn arr(v: &JValue) -> &[JValue] {
    match v {
        JValue::Arr(a) => a,
        other => panic!("not an array: {other:?}"),
    }
}

fn text(v: &JValue) -> &str {
    v.as_str().unwrap()
}

/// The recorder's stub: enabled, 'reasoner-model', admitted, 'answer-model' loaded, 5 s, now() = 1000.
struct Stub {
    output: String,
    calls: Arc<Mutex<Vec<Completion>>>,
    logs: Arc<Mutex<Vec<JValue>>>,
}

impl BuilderDeps for Stub {
    fn enabled(&self) -> bool {
        true
    }
    fn model(&self) -> String {
        "reasoner-model".to_string()
    }
    fn loaded_model(&self) -> Option<String> {
        Some("answer-model".to_string())
    }
    fn deadline_ms(&self) -> f64 {
        5000.0
    }
    fn admit(&self, _: String, _: Option<String>, _: bool) -> BoxFut<Result<Option<String>, String>> {
        Box::pin(async { Ok(None) })
    }
    fn complete(&self, req: Completion) -> BoxFut<Result<String, String>> {
        self.calls.lock().unwrap().push(req);
        let out = self.output.clone();
        Box::pin(async move { Ok(out) })
    }
    fn log(&self, entry: &JValue) {
        self.logs.lock().unwrap().push(entry.clone());
    }
    fn now(&self) -> f64 {
        1000.0
    }
}

fn without_ms(e: &JValue) -> String {
    match e {
        JValue::Obj(o) => js_json::stringify(&JValue::Obj(
            o.iter().filter(|(k, _)| k != "ms").cloned().collect(),
        ))
        .unwrap(),
        other => panic!("not an object: {other:?}"),
    }
}

#[tokio::test]
async fn every_recorded_build_matches_core() {
    let Some(fx) = recorded() else { return };
    assert_eq!(text(fx.get("system")), SYSTEM);
    assert_eq!(
        text(fx.get("schema")),
        js_json::stringify(&brain_json_schema()).unwrap()
    );
    let outputs = arr(fx.get("outputs"));
    let cases = arr(fx.get("cases"));
    assert!(cases.len() > 500, "{} cases", cases.len());
    let mut failures = Vec::new();
    for (i, c) in cases.iter().enumerate() {
        let chat = js_json::parse(text(c.get("chat"))).unwrap();
        let history = js_json::parse(text(c.get("history"))).unwrap();
        let output = text(&outputs[c.get("output").as_num().unwrap() as usize]).to_string();
        let (calls, logs) = (Arc::default(), Arc::default());
        let b = Builder::new(Stub {
            output,
            calls: Arc::clone(&calls),
            logs: Arc::clone(&logs),
        });
        let r = b.build_brain(&chat, &history).await;
        let reason = r.as_ref().err().map(|f| f.code());
        let brain = r.as_ref().ok().map(|b| js_json::stringify(&b.to_json()).unwrap());
        let calls: &Mutex<Vec<Completion>> = &calls;
        let user = calls
            .lock()
            .unwrap()
            .first()
            .map(|c| c.messages[1].content.clone());
        let logs: &Mutex<Vec<JValue>> = &logs;
        let lines: Vec<String> = logs.lock().unwrap().iter().map(without_ms).collect();
        let want_lines: Vec<String> = arr(c.get("logs")).iter().map(|l| text(l).to_string()).collect();
        if reason != c.get("reason").as_str()
            || brain.as_deref() != c.get("brain").as_str()
            || user.as_deref() != c.get("user").as_str()
            || lines != want_lines
        {
            failures.push(format!(
                "case {i}: chat {} history {}\n  reason {reason:?} want {:?}\n  lines {lines:?} want {want_lines:?}\n  user differs: {}",
                text(c.get("chat")),
                text(c.get("history")),
                c.get("reason"),
                user.as_deref() != c.get("user").as_str(),
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} differ:\n{}",
        failures.len(),
        cases.len(),
        failures.iter().take(10).cloned().collect::<Vec<_>>().join("\n")
    );
}
