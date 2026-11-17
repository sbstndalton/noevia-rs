//! The recorded answers of core's in-app `project_search` tool (`fixtures/node-inapp-search.v1.json`,
//! recorded by `record_inapp_search.cjs` through core's own `createHandler` and
//! `createInternalTools`), replayed through `server_projects::inapp_search` `begin`/`finish` with the
//! case's hits as the search's answer.
//!
//! Every call the port answers must give core's JSON-RPC result byte for byte (as `JSON.stringify`
//! writes it) and ask the search the same query; every call it leaves to core must be one the
//! recorder marked `coreOnly` (a TypeError core words, a lone surrogate the front cannot hand on).
//!
//! Each call is recorded with `NOEVIA_INAPP_CLIP_SAFE` unset and with it `1` (`safe`, noevia#2853/#2854) and
//! replayed through `finish_with` in the same mode.
//!
//! The fixture is recorded on the builder (node is not run on the dev host). Until it is committed
//! this test passes without it, unless `INAPP_SEARCH_ORACLE_REQUIRED=1`, which the build script sets.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use js_json::{wtf16, JValue};
use server_projects::inapp_search::{begin, finish_with, Step};

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/node-inapp-search.v1.json"
);

fn fixture() -> Option<JValue> {
    match std::fs::read_to_string(FIXTURE) {
        Ok(text) => Some(wtf16::parse(&text).expect("the fixture is JSON")),
        Err(_) if std::env::var("INAPP_SEARCH_ORACLE_REQUIRED").as_deref() == Ok("1") => {
            panic!("{FIXTURE} is missing: record it with record_inapp_search.cjs")
        }
        Err(_) => {
            eprintln!("node_inapp_search: {FIXTURE} not recorded yet; skipped");
            None
        }
    }
}

fn s(v: &JValue) -> &str {
    v.as_str().expect("a string")
}

#[test]
fn every_recorded_call_is_cores_answer_or_left_to_core() {
    let Some(f) = fixture() else { return };
    assert_eq!(f.get("version"), &JValue::Num(1.0));
    let JValue::Arr(cases) = f.get("cases") else {
        panic!("no cases")
    };
    assert!(cases.len() >= 2 * 45, "{} cases", cases.len());
    let (mut answered, mut searched, mut core, mut safe_calls) = (0, 0, 0, 0);
    for c in cases {
        let note = s(c.get("note"));
        let project = match c.get("project") {
            JValue::Null => None,
            p => Some(p.clone()),
        };
        // The front parses the call's arguments with js_json (mcp_call.rs).
        let arguments = js_json::parse(s(c.get("arguments"))).expect("arguments JSON");
        let hits: Vec<(String, String)> = match c.get("hits") {
            JValue::Arr(items) => items
                .iter()
                .map(|h| match h {
                    JValue::Arr(p) => (s(&p[0]).to_string(), s(&p[1]).to_string()),
                    _ => panic!("{note}: a hit pair"),
                })
                .collect(),
            _ => panic!("{note}: hits"),
        };
        let core_only = c.get("coreOnly") == &JValue::Bool(true);
        let safe = c.get("safe") == &JValue::Bool(true);
        safe_calls += usize::from(safe);
        let note = &format!("{note} (safe {safe})");
        let want = wtf16::stringify(c.get("result")).unwrap();
        let got = match begin(project.as_ref(), &arguments) {
            Step::Answer(result) => {
                assert_eq!(c.get("searched"), &JValue::Null, "{note}: core searched");
                answered += 1;
                Some(result)
            }
            Step::Core => None,
            Step::Search { query } => {
                assert_eq!(s(c.get("searched")), query, "{note}: the query searched");
                searched += 1;
                finish_with(project.as_ref().expect("a project"), &query, &hits, safe)
            }
        };
        match got {
            Some(result) => {
                assert!(!core_only, "{note}: answered a call core words");
                assert_eq!(wtf16::stringify(&result).unwrap(), want, "{note}");
            }
            None => {
                assert!(core_only, "{note}: left to core: {want}");
                core += 1;
            }
        }
    }
    eprintln!("node_inapp_search: {answered} answered without a search, {searched} searched, {core} core's");
    assert!(
        answered >= 10 && searched >= 20 && core >= 4,
        "{answered}/{searched}/{core}"
    );
    assert_eq!(
        2 * safe_calls,
        cases.len(),
        "half the calls are the switch's"
    );
}
