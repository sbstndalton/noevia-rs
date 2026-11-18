//! Every case in `fixtures/cases.json` against what core wrote for it (`fixtures/recorded.json`,
//! recorded by `fixtures/record.cjs` at the core commit and source hashes it names). The first six
//! cases are core `server/rust-auto-roles.test.cjs`'s snapshot assertions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use auto_roles_snapshot::{
    body, interval_from, Failure, Inputs, Read, DEFAULT_EVERY_MS, KIND, SNAPSHOT_FILE,
};
use js_json::{wtf16, JValue};

fn fixture(name: &str) -> JValue {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    wtf16::parse(&std::fs::read_to_string(path).expect("fixture")).expect("fixture JSON")
}

fn arr(v: &JValue) -> &[JValue] {
    match v {
        JValue::Arr(items) => items,
        other => panic!("not an array: {other:?}"),
    }
}

fn int(v: &JValue, fallback: i64) -> i64 {
    #[allow(clippy::cast_possible_truncation)]
    v.as_num().map_or(fallback, |n| n as i64)
}

/// `{ value }` (no key: undefined) or `{ throws: code | null }`.
fn read(input: &JValue) -> Read {
    match input.get("throws") {
        JValue::Undefined => Ok(input.get("value").clone()),
        code => Err(Failure {
            code: code.as_str().map(str::to_owned),
        }),
    }
}

#[test]
fn the_recording_is_of_core_main() {
    let recorded = fixture("recorded.json");
    assert_eq!(
        recorded.get("coreSha").as_str(),
        Some("0e995b568fd43427eafc3c91734fdbd1e723b5db")
    );
    assert_eq!(recorded.get("snapshotFile").as_str(), Some(SNAPSHOT_FILE));
    assert_eq!(recorded.get("kind").as_str(), Some(KIND));
}

#[test]
fn every_case_is_byte_equal_to_core() {
    let cases = fixture("cases.json");
    let recorded = fixture("recorded.json");
    let (cases, recorded) = (arr(cases.get("cases")), arr(recorded.get("cases")));
    assert_eq!(cases.len(), recorded.len());
    assert!(cases.len() >= 25);
    for (c, r) in cases.iter().zip(recorded) {
        let name = c.get("name").as_str().unwrap();
        assert_eq!(r.get("name").as_str(), Some(name));
        let inputs = Inputs {
            catalogue: read(c.get("catalogue")),
            remote_roles: read(c.get("remoteRoles")),
            machine_models: read(c.get("machineModels")),
        };
        let got = body(
            &inputs,
            int(c.get("everyMs"), 15_000),
            int(c.get("now"), 1_763_000_000_000),
        );
        match (got, r.get("body").as_str(), r.get("error").as_str()) {
            (Ok(text), Some(want), None) => assert_eq!(text, want, "{name}"),
            (Err(e), None, Some(want)) => assert_eq!(e.name(), want, "{name}"),
            (got, want, error) => panic!("{name}: {got:?}, core wrote {want:?} / threw {error:?}"),
        }
    }
}

#[test]
fn intervals_parse_as_core_parses_them() {
    let cases = fixture("cases.json");
    let recorded = fixture("recorded.json");
    let (values, want) = (arr(cases.get("intervals")), arr(recorded.get("intervals")));
    assert_eq!(values.len(), want.len());
    for (v, w) in values.iter().zip(want) {
        assert_eq!(
            interval_from(v.as_str(), DEFAULT_EVERY_MS),
            int(w, -1),
            "{v:?}"
        );
    }
}
