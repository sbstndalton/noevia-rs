//! Every row of tests/fixtures/keep-alongside.v1.json, recorded from noevia-core's
//! llamacpp-manager.cjs keepAlongside by tools/gen-keep-fixtures.cjs, replayed through
//! [`keep_alongside`]: the same env, installed embedding configuration and reranker settings give
//! the same list.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use embedding_migration::target::DEFAULT_PROFILE;
use embedding_migration::Target;
use framing_reasoner::keep::{keep_alongside, KEEP_SOURCES};
use serde_json::Value;
use std::collections::HashMap;

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/keep-alongside.v1.json")).expect("fixture parses")
}

fn env(v: &Value) -> HashMap<String, String> {
    v.as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
        .collect()
}

fn target(v: &Value) -> Option<Target> {
    (!v.is_null()).then(|| Target {
        base_url: v["baseUrl"].as_str().map(str::to_owned),
        model: v["model"].as_str().unwrap().to_owned(),
        profile: DEFAULT_PROFILE.to_owned(),
    })
}

#[test]
fn sources_match_the_recording() {
    let f = fixture();
    assert_eq!(f["version"], 1);
    assert_eq!(f["sources"].as_object().unwrap().len(), KEEP_SOURCES.len());
    for (name, sha) in KEEP_SOURCES {
        assert_eq!(f["sources"][name], sha, "{name}");
    }
}

#[test]
fn every_recorded_row_replays() {
    let f = fixture();
    let rows = f["rows"].as_array().unwrap();
    assert!(rows.len() >= 40);
    // Every keepAlongside assertion of inference-budget.test.cjs and embedding-config-1636.test.cjs.
    assert_eq!(
        rows.iter()
            .filter(|r| r["name"].as_str().unwrap().starts_with("test_"))
            .count(),
        7
    );
    for row in rows {
        let name = row["name"].as_str().unwrap();
        let env = env(&row["env"]);
        let (active, next) = match &row["embedding"] {
            Value::Null => (None, None),
            e => (target(&e["active"]), target(&e["next"])),
        };
        let embedding = active.as_ref().map(|a| (a, next.as_ref()));
        // The caller's rule: the settings' effective env decides only for the process env.
        let effective = match &row["rerank"] {
            r if !r.is_null() && row["processEnv"] == true => Some(self::env(&r["effectiveEnv"])),
            _ => None,
        };
        let keep = keep_alongside(&env, embedding, effective.as_ref());
        let want: Vec<String> = row["keep"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m.as_str().unwrap().to_owned())
            .collect();
        assert_eq!(keep, want, "{name}");
    }
}
