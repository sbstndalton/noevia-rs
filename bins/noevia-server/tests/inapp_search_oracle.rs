//! Replays `tests/fixtures/inapp-search-node.v1.json` through inapp_search.rs's decision
//! (`prepare`, then `finish` over the scripted hits). The fixture is written by
//! `tests/inapp-search-oracle.cjs` from core's REAL in-app server handler (`mcp-internal.cjs`
//! `createHandler` over `mcp-internal-tools.cjs` `project_search`). For every case: whether the search
//! was asked and with what, and the JSON-RPC result, must be core's; the cases the port leaves to core
//! (`Step::Core`, a cut through a surrogate pair) are counted and must be exactly the ones it names.
//! Synthetic data only.
//!
//! Without the fixture the replay is skipped (it is recorded on the builder); with
//! `INAPP_SEARCH_ORACLE_REQUIRED=1` a missing fixture fails.
#![cfg(feature = "rust-storage-reads")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]
use js_json::{wtf16, JValue};
use noevia_server::inapp_search::{finish, prepare, present_files, text_result, Step, NO_RETRIEVAL};

fn fixture() -> Option<JValue> {
    let path = std::env::var("NOEVIA_INAPP_SEARCH_FIXTURE").unwrap_or_else(|_| {
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/inapp-search-node.v1.json"
        )
        .into()
    });
    match std::fs::read_to_string(&path) {
        // JSON.stringify writes a lone surrogate as an escape: wtf16 keeps it.
        Ok(text) => Some(wtf16::parse(&text).expect("fixture parses")),
        Err(e) => {
            assert!(
                std::env::var("INAPP_SEARCH_ORACLE_REQUIRED").as_deref() != Ok("1"),
                "fixture {path} missing: {e}"
            );
            eprintln!("inapp_search_oracle: no fixture at {path} ({e}); skipped");
            None
        }
    }
}

/// Whether a recorded string holds a lone surrogate (kept by wtf16 at U+10F800 and above).
fn lone(v: &JValue) -> bool {
    match v {
        JValue::Str(s) => s.chars().any(|c| u32::from(c) >= wtf16::LONE_BASE),
        JValue::Arr(items) => items.iter().any(lone),
        JValue::Obj(items) => items.iter().any(|(_, v)| lone(v)),
        _ => false,
    }
}

/// The query the port leaves to core: neither falsy nor a string (core's `String(x)`).
fn core_query(arguments: &JValue) -> bool {
    if !arguments.is_object() {
        return false;
    }
    match arguments.get("query") {
        JValue::Undefined | JValue::Null | JValue::Bool(false) | JValue::Str(_) => false,
        JValue::Num(n) => !(*n == 0.0 || n.is_nan()),
        _ => true,
    }
}

#[test]
fn replays_cores_in_app_search_answers() {
    let Some(fixture) = fixture() else { return };
    assert_eq!(fixture.get("version").as_num(), Some(1.0));
    let user = fixture.get("user").as_str().unwrap().to_string();
    let stored = fixture.get("project").clone();
    let sets = fixture.get("hits");
    let JValue::Arr(cases) = fixture.get("cases") else {
        panic!("cases")
    };
    let (mut answered, mut searched, mut left_query, mut left_split) = (0, 0, 0, 0);
    for (i, case) in cases.iter().enumerate() {
        let arguments = js_json::parse(case.get("arguments").as_str().unwrap()).unwrap();
        let project = (case.get("project").as_bool() == Some(true)).then(|| stored.clone());
        // Every recorded call is a tools/call core's handler answers 200.
        assert_eq!(case.get("status").as_num(), Some(200.0), "case {i}");
        let recorded = case.get("result").clone();
        let asked = case.get("asked");
        let set = case.get("hits").as_str().unwrap();
        let hits: Vec<(String, String)> = match sets.get(set) {
            JValue::Arr(h) => h
                .iter()
                .map(|h| {
                    (
                        h.get("file").as_str().unwrap().to_string(),
                        h.get("body").as_str().unwrap().to_string(),
                    )
                })
                .collect(),
            _ => panic!("hits"),
        };
        match prepare(project.as_ref(), &arguments) {
            Step::Core => {
                assert!(core_query(&arguments), "case {i}: left to core without cause");
                left_query += 1;
            }
            Step::Answer(result) => {
                assert!(!core_query(&arguments), "case {i}");
                assert!(matches!(asked, JValue::Null), "case {i}: core searched");
                assert_eq!(result, recorded, "case {i}");
                answered += 1;
            }
            Step::Search(query) => {
                assert!(!core_query(&arguments), "case {i}");
                if case.get("rag").as_bool() == Some(false) {
                    assert!(matches!(asked, JValue::Null), "case {i}: core searched without retrieval");
                    assert_eq!(text_result(NO_RETRIEVAL.into(), false), recorded, "case {i}");
                    answered += 1;
                    continue;
                }
                let project = project.as_ref().unwrap();
                assert_eq!(asked.get("query").as_str(), Some(query.as_str()), "case {i}");
                assert_eq!(asked.get("projectId"), project.get("id"), "case {i}");
                assert_eq!(asked.get("userId").as_str(), Some(user.as_str()), "case {i}");
                searched += 1;
                match finish(&query, &present_files(project), &hits) {
                    Some(result) => {
                        assert_eq!(result, recorded, "case {i}");
                        answered += 1;
                    }
                    None => {
                        assert!(lone(&recorded), "case {i}: left to core, but core's text is whole");
                        left_split += 1;
                    }
                }
            }
        }
    }
    eprintln!(
        "inapp_search_oracle COUNTS: {} cases, {answered} answered as core, {searched} searched, {left_query} left (query), {left_split} left (split pair)",
        cases.len()
    );
    assert_eq!(answered + left_query + left_split, cases.len());
    // By reading the recorder (27 argument shapes x 13 hit sets x retrieval on/off x project/none): every
    // call without a project is the project refusal (702); with one, 6 query shapes are core's (156), 14 are
    // the empty-query refusal (364) and 7 search: 91 with retrieval off, 91 searched, of which the cut
    // through a surrogate pair (one hit set) is core's (7).
    assert_eq!(
        (cases.len(), answered, searched, left_query, left_split),
        (1404, 1241, 91, 156, 7)
    );
}

#[test]
fn the_fixture_names_the_core_sources_it_was_recorded_from() {
    let Some(fixture) = fixture() else { return };
    for file in ["server/mcp-internal.cjs", "server/mcp-internal-tools.cjs"] {
        let sha = fixture.get("sources").get(file).as_str().unwrap_or_default();
        assert_eq!(sha.len(), 64, "{file}");
    }
}
