//! Council p28-3: the chat brain's engine row answered in the front (chat_brain_front.rs
//! `default_engine_from`) against core's `getProvider(DEFAULT_PROVIDER_ID)` + `supportsJsonSchema` +
//! `providerHeaders(row, {})` over index.cjs's environment reads.
//!
//! Hand-worked answers first, then the replay of `tests/fixtures/chat-brain-engine-node.v1.json`, written by
//! `tests/chat-brain-engine-oracle.cjs` from core's REAL providers.cjs and plan-constrained-decoding.cjs:
//!
//!   node bins/noevia-server/tests/chat-brain-engine-oracle.cjs <core> bins/noevia-server/tests/fixtures/chat-brain-engine-node.v1.json
//!
//! Without the fixture the replay is skipped, unless `CHAT_BRAIN_ENGINE_ORACLE_REQUIRED=1`, which fails it.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use js_json::JValue;
use noevia_server::chat_brain_front::{default_engine_from, Engine, NATIVE_FACTS};
use std::collections::HashMap;

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/chat-brain-engine-node.v1.json"
);
const JSON: (&str, &str) = ("Content-Type", "application/json");

fn engine(pairs: &[(&str, &str)]) -> Engine {
    let env: HashMap<String, String> = pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    default_engine_from(|k| env.get(k).cloned()).expect("the default row is always in the view")
}

fn headers(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[test]
fn the_front_names_the_engine_as_its_own_fact() {
    assert_eq!(NATIVE_FACTS, ["engine"]);
}

#[test]
fn an_empty_environment_is_cores_built_in_address_with_no_key_and_no_schema() {
    let e = engine(&[]);
    assert_eq!(e.base_url.as_deref(), Some("http://host.docker.internal:11434"));
    assert!(!e.json_schema_param, "kind 'none': no capabilities, no preset at that address");
    assert_eq!(e.headers, headers(&[JSON]));
}

#[test]
fn the_inference_address_wins_and_an_empty_one_falls_back_to_the_old_name() {
    let e = engine(&[
        ("INFERENCE_BASE_URL", "http://10.0.0.5:8080"),
        ("LEMONADE_BASE_URL", "http://10.0.0.6:8000/api"),
    ]);
    assert_eq!(e.base_url.as_deref(), Some("http://10.0.0.5:8080"));
    // `||`: an empty value is unset.
    let e = engine(&[
        ("INFERENCE_BASE_URL", ""),
        ("LEMONADE_BASE_URL", "http://10.0.0.6:8000/api"),
    ]);
    assert_eq!(e.base_url.as_deref(), Some("http://10.0.0.6:8000/api"));
    // Text is kept as written (core trims nothing here).
    let e = engine(&[("INFERENCE_BASE_URL", " http://10.0.0.7 ")]);
    assert_eq!(e.base_url.as_deref(), Some(" http://10.0.0.7 "));
}

#[test]
fn json_schema_follows_the_engine_kind_exactly() {
    assert!(engine(&[("MODEL_MANAGER_KIND", "llamacpp")]).json_schema_param);
    for kind in ["LlamaCpp", " llamacpp", "lemonade", "none", ""] {
        assert!(!engine(&[("MODEL_MANAGER_KIND", kind)]).json_schema_param, "{kind:?}");
    }
    // No kind but the old address: kind 'lemonade', no capabilities.
    assert!(!engine(&[("LEMONADE_BASE_URL", "http://10.0.0.6:8000/api")]).json_schema_param);
    // The built-in preset's address carries the preset's capabilities, which have no schema field; a declared
    // kind's capabilities replace the preset.
    assert!(!engine(&[("INFERENCE_BASE_URL", "https://api.openai.com/v1")]).json_schema_param);
    assert!(engine(&[
        ("INFERENCE_BASE_URL", "https://api.openai.com/v1"),
        ("MODEL_MANAGER_KIND", "llamacpp"),
    ])
    .json_schema_param);
}

#[test]
fn the_key_is_a_bearer_token_unless_empty_or_local() {
    let bearer = |k: &str| format!("Bearer {k}");
    let e = engine(&[("INFERENCE_API_KEY", "qa-key")]);
    assert_eq!(e.headers, headers(&[JSON, ("Authorization", &bearer("qa-key"))]));
    let e = engine(&[("INFERENCE_API_KEY", ""), ("LEMONADE_API_KEY", "qa-lemon")]);
    assert_eq!(e.headers, headers(&[JSON, ("Authorization", &bearer("qa-lemon"))]));
    let e = engine(&[("INFERENCE_API_KEY", "qa-key"), ("LEMONADE_API_KEY", "qa-lemon")]);
    assert_eq!(e.headers, headers(&[JSON, ("Authorization", &bearer("qa-key"))]));
    assert_eq!(engine(&[("INFERENCE_API_KEY", "local")]).headers, headers(&[JSON]));
    // Only exactly `local`.
    let e = engine(&[("INFERENCE_API_KEY", "LOCAL")]);
    assert_eq!(e.headers, headers(&[JSON, ("Authorization", &bearer("LOCAL"))]));
    let e = engine(&[("INFERENCE_API_KEY", " qa spaced ü ")]);
    assert_eq!(e.headers, headers(&[JSON, ("Authorization", &bearer(" qa spaced ü "))]));
}

#[test]
fn the_default_id_never_changes_the_row() {
    let base = engine(&[("INFERENCE_API_KEY", "qa-key"), ("MODEL_MANAGER_KIND", "llamacpp")]);
    for id in ["", "qa-local", "lemonade"] {
        let e = engine(&[
            ("INFERENCE_API_KEY", "qa-key"),
            ("MODEL_MANAGER_KIND", "llamacpp"),
            ("DEFAULT_PROVIDER_ID", id),
        ]);
        assert_eq!(e, base, "{id:?}");
    }
}

#[test]
fn debug_names_the_headers_and_never_prints_the_key() {
    let e = engine(&[("INFERENCE_API_KEY", "qa-secret-value")]);
    let text = format!("{e:?}");
    assert!(text.contains("Authorization"));
    assert!(!text.contains("qa-secret-value"));
}

fn text(v: &JValue) -> Option<String> {
    v.as_str().map(str::to_string)
}

#[test]
fn engine_rows_match_core() {
    let raw = match std::fs::read_to_string(FIXTURE) {
        Ok(raw) => raw,
        Err(_) if std::env::var("CHAT_BRAIN_ENGINE_ORACLE_REQUIRED").as_deref() == Ok("1") => {
            panic!("{FIXTURE} is missing and CHAT_BRAIN_ENGINE_ORACLE_REQUIRED=1")
        }
        Err(_) => {
            eprintln!("skipped: {FIXTURE} not recorded");
            return;
        }
    };
    // js-json keeps the recorded order (header order is part of the answer).
    let fixture = js_json::parse(raw.trim_end()).unwrap();
    assert_eq!(fixture.get("version"), &JValue::Num(1.0));
    let JValue::Arr(cases) = fixture.get("cases") else {
        panic!("cases")
    };
    assert_eq!(cases.len(), 7 * 3 * 6 * 2 * 7 * 4, "the recorder's axes");
    let mut failures = Vec::new();
    for (i, case) in cases.iter().enumerate() {
        let JValue::Obj(env) = case.get("env") else {
            panic!("case {i}: env")
        };
        let env: HashMap<String, String> = env
            .iter()
            .map(|(k, v)| (k.clone(), text(v).expect("env text")))
            .collect();
        let got = default_engine_from(|k| env.get(k).cloned());
        let want = match case.get("engine") {
            JValue::Null => None,
            e => Some(Engine {
                base_url: text(e.get("baseUrl")),
                json_schema_param: e.get("jsonSchemaParam") == &JValue::Bool(true),
                headers: match e.get("headers") {
                    JValue::Arr(pairs) => pairs
                        .iter()
                        .map(|p| match p {
                            JValue::Arr(kv) if kv.len() == 2 => {
                                (text(&kv[0]).unwrap(), text(&kv[1]).unwrap())
                            }
                            _ => panic!("case {i}: header pair"),
                        })
                        .collect(),
                    _ => panic!("case {i}: headers"),
                },
            }),
        };
        if got != want {
            failures.push(format!("case {i} env {env:?}: got {got:?}, core {want:?}"));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} differ; first: {}",
        failures.len(),
        cases.len(),
        failures.first().map(String::as_str).unwrap_or("")
    );
}
