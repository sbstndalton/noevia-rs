//! Replays `tests/fixtures/embedding-service-state-node.v1.json` through the front's embedding service
//! state (embedding_service_state.rs). The fixture is written by `tests/embedding-service-state-oracle.cjs`
//! from core's REAL `server/embedding-service.cjs` (the checkout in
//! `tests/fixtures/embedding-service-state-oracle.core-ref`) over synthetic managed, unmanaged, stale, serving
//! and intent-pending cases. After every step the status, managed, enabled, protectionKnown, protectedNames and
//! fileOf answers must be core's. Synthetic data only.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]
use noevia_server::embedding_service_state::{
    resolve_model_file, switch_on, Direct, EmbeddingServiceState,
};
use project_retrieval::policy::same_address;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

fn fixture() -> Value {
    let path = std::env::var("NOEVIA_EMBED_SERVICE_STATE_FIXTURE").unwrap_or_else(|_| {
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/embedding-service-state-node.v1.json"
        )
        .into()
    });
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

type Clock = Arc<Mutex<(Option<Value>, f64)>>;

fn view(s: &EmbeddingServiceState) -> Value {
    json!({
        "status": s.status(),
        "managed": s.managed(),
        "enabled": s.enabled(),
        "protectionKnown": s.protection_known(),
        "protectedNames": s.protected_names().into_iter().collect::<Vec<_>>(),
        "fileOf": [s.file_of("qa-nomic"), s.file_of("qa-bge"), s.file_of("nope")],
    })
}

fn direct(reply: &Value, throws: Option<&str>) -> Direct {
    if let Some(m) = throws {
        return Direct::Error(m.to_owned());
    }
    if reply.is_null() {
        return Direct::Reply {
            ok: false,
            status: None,
            body: Value::Null,
        };
    }
    Direct::Reply {
        ok: reply["ok"] == json!(true),
        status: reply["status"].as_u64().map(|s| s as u16),
        body: reply["body"].clone(),
    }
}

#[test]
fn state_matches_the_recorded_module() {
    let fx = fixture();
    let dir = std::env::temp_dir().join(format!("qa-embed-state-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let start = fx["start"].as_str().unwrap();
    let t0 = fx["t0"].as_f64().unwrap();
    let mut steps_run = 0;
    for (name, recs) in fx["scenarios"].as_object().unwrap() {
        let intent = dir.join(format!("{name}-intent.json"));
        let clock: Clock = Arc::new(Mutex::new((None, t0)));
        let c = clock.clone();
        let source = Box::new(move || c.lock().unwrap().clone());
        let uses_intent = name == "intent";
        let state = EmbeddingServiceState::new(
            fx["baseUrl"].as_str(),
            start,
            uses_intent.then(|| intent.clone()),
            source,
        );
        assert_eq!(view(&state), recs[0]["view"], "{name}: initial");
        for (n, rec) in recs.as_array().unwrap().iter().enumerate().skip(1) {
            let step = &rec["step"];
            let at = format!("{name} step {n} {}", step["do"]);
            match step["do"].as_str().unwrap() {
                "snapshot" => {
                    clock.lock().unwrap().0 = Some(step["value"].clone()).filter(|v| !v.is_null())
                }
                "tick" => clock.lock().unwrap().1 += step["ms"].as_f64().unwrap(),
                "intent" => match (step.get("raw"), &step["value"]) {
                    (Some(raw), _) => std::fs::write(&intent, raw.as_str().unwrap()).unwrap(),
                    (None, Value::Null) => drop(std::fs::remove_file(&intent)),
                    (None, v) => std::fs::write(&intent, v.to_string()).unwrap(),
                },
                "serve" => {
                    state.serve_begin(step["models"].as_array().unwrap());
                    {
                        let mut c = clock.lock().unwrap();
                        if let Some(s) = step.get("snapshotInside") {
                            c.0 = Some(s.clone());
                        }
                        c.1 += step
                            .get("tickInside")
                            .and_then(Value::as_f64)
                            .unwrap_or(0.0);
                    }
                    assert_eq!(view(&state), rec["during"], "{at}: inside the PUT");
                    let reply = &step["reply"];
                    let ok = reply["ok"] == json!(true);
                    state.serve_done(ok.then(|| &reply["body"]));
                    assert_eq!(!rec["threw"].is_null(), !ok, "{at}: refused");
                    assert_eq!(clock.lock().unwrap().1, rec["clockAfter"], "{at}: clock");
                }
                "direct" => {
                    let observed = state.direct_begin();
                    if step["bumpGeneration"] == json!(true) {
                        state.serve_begin(&[]);
                        state.serve_done(Some(&json!({"managed": false})));
                    }
                    let reply = &step["reply"];
                    let got = state.direct_done(observed, direct(reply, step["throws"].as_str()));
                    assert_eq!(got.unwrap_or(Value::Null), rec["result"], "{at}: result");
                }
                "observe" => {}
                other => panic!("unknown step {other}"),
            }
            assert_eq!(clock.lock().unwrap().1, rec["now"], "{at}: clock");
            assert_eq!(view(&state), rec["view"], "{at}");
            steps_run += 1;
        }
    }
    assert!(steps_run > 40, "only {steps_run} steps replayed");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn model_file_and_address_matching_follow_core() {
    let fx = fixture();
    for r in fx["resolve"].as_array().unwrap() {
        let got = resolve_model_file(&r["body"], r["model"].as_str().unwrap());
        assert_eq!(
            got.map(Value::from).unwrap_or(Value::Null),
            r["file"],
            "{r}"
        );
    }
    for r in fx["same"].as_array().unwrap() {
        let got = same_address(r["a"].as_str(), r["b"].as_str());
        assert_eq!(json!(got), r["same"], "{r}");
    }
    let state = EmbeddingServiceState::new(
        Some("http://qa-embed:8080/"),
        "s",
        None,
        Box::new(|| (None, 0.0)),
    );
    assert!(state.is_at(Some("http://qa-embed:8080/v1")));
    assert!(!state.is_at(None));
}

#[test]
fn the_switch_is_off_unless_rust() {
    let get = |v: Option<&'static str>| move |_: &str| v.map(str::to_owned);
    assert!(!switch_on(&get(None)));
    assert!(!switch_on(&get(Some(""))));
    assert!(!switch_on(&get(Some("node"))));
    assert!(switch_on(&get(Some("rust"))));
}
