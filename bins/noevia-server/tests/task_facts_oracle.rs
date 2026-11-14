//! src/task_facts.rs against core's own answers: tests/fixtures/task-facts-node.v1.json, to be recorded by
//! tests/task-facts-oracle.cjs from noevia-core's rust-task-facts.cjs over its read-only feature adapter
//! (features.cjs) with both executors the front's. Every recorded case is decided again here from the
//! same inputs and must reduce to core's answer.
//!
//! Until the fixture is recorded the test passes with a note; `TASK_FACTS_ORACLE_REQUIRED=1` (CI, the
//! build script) makes a missing fixture a failure.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use noevia_server::task_facts::{self, core_decision, decide, Decision, Inputs, Settings};
use serde_json::Value;
use server_projects::task_journals::Surface;

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/task-facts-node.v1.json"
);

fn fixture() -> Option<Value> {
    match std::fs::read_to_string(FIXTURE) {
        Ok(text) => Some(serde_json::from_str(&text).unwrap()),
        Err(_) if std::env::var("TASK_FACTS_ORACLE_REQUIRED").as_deref() == Ok("1") => {
            panic!("{FIXTURE} is missing: record it with tests/task-facts-oracle.cjs")
        }
        Err(_) => None,
    }
}

/// features.cjs's typed read: text 'true' / 'false', anything else no row.
fn typed(stored: &Value) -> Option<bool> {
    match stored.as_str() {
        Some("true") => Some(true),
        Some("false") => Some(false),
        _ => None,
    }
}

#[test]
fn every_recorded_answer_is_the_fronts() {
    let Some(f) = fixture() else {
        eprintln!("task-facts oracle: {FIXTURE} not recorded yet; skipped");
        return;
    };
    let cases = f["cases"].as_array().unwrap();
    assert!(cases.len() >= 700, "the grid shrank: {}", cases.len());
    let mut seen = std::collections::BTreeMap::<&str, usize>::new();
    for case in cases {
        let surface = match case["surface"].as_str().unwrap() {
            "code" => Surface::Code,
            "browser" => Surface::Browser,
            other => panic!("surface {other}"),
        };
        let admin = case["admin"].as_bool().unwrap();
        let env = server_features::parse_env(case["env"].as_str()).unwrap();
        let engine = case["engine"].as_str().map(str::to_owned);
        let settings = Settings::from_lookup(&|k: &str| {
            (k == noevia_server::browser_routes::ENGINE)
                .then(|| engine.clone())
                .flatten()
        });
        let stored = if case["broken"].as_bool().unwrap() {
            Err(())
        } else {
            Ok(typed(&case["stored"]))
        };
        let front = decide(Inputs {
            surface,
            admin,
            env,
            stored,
            browser_engine: settings.browser_engine,
        });
        let status = u16::try_from(case["status"].as_u64().unwrap()).unwrap();
        let body = case["body"].to_string();
        let core = core_decision(status, body.as_bytes(), admin);
        assert_eq!(core.as_ref(), Some(&front), "{case}");
        *seen
            .entry(match front {
                Decision::Off => "off",
                Decision::Member => "member",
                Decision::Front => "front",
                Decision::Unavailable => "unavailable",
            })
            .or_default() += 1;
    }
    // The grid reaches every answer.
    assert_eq!(seen.len(), 4, "{seen:?}");
    let _ = task_facts::SWITCH;
}

#[test]
fn the_fixture_names_the_core_files_it_came_from() {
    let Some(f) = fixture() else { return };
    for name in [
        "features.cjs",
        "rust-task-facts.cjs",
        "rust-browser-executor.cjs",
        "trusted-front.cjs",
    ] {
        let sha = f["sources"][name].as_str().unwrap_or("");
        assert_eq!(sha.len(), 64, "{name}");
    }
}
