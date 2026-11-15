//! The builder as core's server composes it (index.cjs): keep list read before admission, the load guard, and
//! a whole build over a scripted engine row.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::sync::{Arc, Mutex};

use chat_brain_run::engine::{EngineRow, Post, Reply};
use chat_brain_run::wired::{LoadRefusal, Wired};
use chat_brain_run::{BoxFut, Builder, Fallback};
use js_json::JValue;

struct Engine {
    content: String,
    bodies: Mutex<Vec<String>>,
}

impl Post for Engine {
    fn row(&self) -> Option<EngineRow> {
        Some(EngineRow {
            base_url: Some("http://127.0.0.1:9/".into()),
            json_schema_param: true,
        })
    }
    fn post(&self, _url: String, body: Vec<u8>) -> BoxFut<Result<Reply, String>> {
        self.bodies.lock().unwrap().push(String::from_utf8(body).unwrap());
        let body = JValue::obj([(
            "choices",
            JValue::Arr(vec![JValue::obj([(
                "message",
                JValue::obj([("content", JValue::Str(self.content.clone()))]),
            )])]),
        )]);
        let bytes = js_json::stringify(&body).unwrap().into_bytes();
        Box::pin(async move { Ok(Reply { status: 200, body: bytes }) })
    }
}

const GOOD: &str = r#"{"brain_schema":1,"summary":"A QA chat.","decisions":[],"facts":[],"open_questions":[],"entities":[]}"#;

fn wired(
    model: &str,
    loaded: Option<&str>,
    keep: Result<Vec<String>, String>,
    guard: Option<LoadRefusal>,
) -> (Builder<Wired<Engine>>, Arc<Engine>, Arc<Mutex<Vec<JValue>>>) {
    let engine = Arc::new(Engine {
        content: GOOD.into(),
        bodies: Mutex::default(),
    });
    let logs: Arc<Mutex<Vec<JValue>>> = Arc::default();
    let (model, loaded, l2) = (model.to_string(), loaded.map(str::to_string), Arc::clone(&logs));
    let deps = Wired {
        post: Arc::clone(&engine),
        enabled: Box::new(|| true),
        model: Box::new(move || model.clone()),
        loaded_model: Box::new(move || loaded.clone()),
        keep_alongside: Box::new(move || -> BoxFut<Result<Vec<String>, String>> {
            let keep = keep.clone();
            Box::pin(async move { keep })
        }),
        load_refusal: guard,
        channel_reasoning: |_| false,
        log: Box::new(move |e: &JValue| l2.lock().unwrap().push(e.clone())),
    };
    (Builder::new(deps), engine, logs)
}

fn history() -> JValue {
    js_json::parse(r#"[{"role":"user","content":"QA question"},{"role":"assistant","content":"QA answer"}]"#).unwrap()
}

fn chat() -> JValue {
    js_json::parse(r#"{"id":"c1","title":"QA"}"#).unwrap()
}

fn guard(refuses: bool) -> Option<LoadRefusal> {
    Some(Arc::new(move |_m: String| -> BoxFut<Result<bool, String>> {
        Box::pin(async move { Ok(refuses) })
    }))
}

#[tokio::test]
async fn the_answer_model_itself_is_admitted_and_the_call_is_constrained() {
    let (b, engine, logs) = wired("answer-model", Some("answer-model"), Ok(vec![]), None);
    let brain = b.build_brain(&chat(), &history()).await.unwrap();
    assert_eq!(brain.summary, "A QA chat.");
    let bodies = engine.bodies.lock().unwrap();
    assert_eq!(bodies.len(), 1);
    assert!(bodies[0].contains(r#""response_format":{"type":"json_schema","json_schema":{"name":"task_packet","strict":true,"schema":{"type":"object","additionalProperties":false"#));
    assert!(bodies[0].contains(r#""model":"answer-model""#));
    assert_eq!(logs.lock().unwrap().last().unwrap().get("event").as_str(), Some("brain.built"));
}

#[tokio::test]
async fn the_keep_list_is_read_first_so_its_failure_is_an_error_even_for_the_answer_model() {
    let (b, engine, _) = wired("answer-model", Some("answer-model"), Err("settings".into()), None);
    assert_eq!(b.build_brain(&chat(), &history()).await.map_err(Fallback::code), Err("error"));
    assert!(engine.bodies.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_second_model_needs_the_keep_list_and_a_fitting_load() {
    let keep = || Ok(vec!["reasoner-model".to_string()]);
    for (keep, guard, want) in [
        (Ok(vec![]), guard(false), Err("budget")),
        (keep(), None, Err("budget")),
        (keep(), guard(true), Err("budget")),
        (keep(), guard(false), Ok(())),
    ] {
        let (b, engine, _) = wired("reasoner-model", Some("answer-model"), keep, guard);
        let got = b.build_brain(&chat(), &history()).await.map(|_| ()).map_err(Fallback::code);
        assert_eq!(got, want);
        assert_eq!(engine.bodies.lock().unwrap().len(), usize::from(want.is_ok()));
    }
}
