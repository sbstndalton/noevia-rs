#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::expect_used
)]
//! Port 11: the native document workers (`document_workers.rs`) replay the recorded core oracle,
//! `fixtures/document-workers-node.v1.json`: core `document-workers.cjs` `resolve` / `assigned` /
//! `configured` over SYNTHETIC `inference:machines` rows and environments, with core's reference registry
//! as `urlFor` (recorded on the N5 builder by the recorder, from noevia-core origin/main df93c62).
use noevia_server::document_workers::{native, read, Kind, Unavailable, Workers, SWITCH};
use serde_json::Value;

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/document-workers-node.v1.json")).unwrap()
}

fn text(v: &Value) -> Option<String> {
    v.as_str().map(str::to_string)
}

#[test]
fn recorded_resolve_assigned_and_configured_match_core() {
    let fixture = fixture();
    let cases = fixture["cases"].as_array().unwrap();
    assert!(cases.len() >= 12, "the recording has its cases");
    for case in cases {
        let name = case["name"].as_str().unwrap();
        if case["expected"]["ocr"]["throws"].is_string() {
            continue; // the unreadable store: see store_unreadable_fails_closed
        }
        let workers = Workers::from_raw(case["machines"].as_str());
        let env = |key: &str| text(&case["env"][key]);
        for name_of_kind in ["ocr", "documents"] {
            let kind = Kind::parse(name_of_kind).unwrap();
            let e = &case["expected"][name_of_kind];
            let at = format!("{name} / {name_of_kind}");
            assert_eq!(text(&e["urlFor"]), workers.assigned(kind), "{at}: urlFor");
            assert_eq!(
                text(&e["assigned"]),
                workers.assigned(kind),
                "{at}: assigned"
            );
            let resolved = workers.resolve_with(kind, env);
            assert_eq!(
                text(&e["resolve"]["url"]),
                resolved.url,
                "{at}: resolve url"
            );
            assert_eq!(
                e["resolve"]["machine"].as_bool(),
                Some(resolved.machine),
                "{at}: resolve machine"
            );
            assert_eq!(
                e["configured"].as_bool(),
                Some(resolved.configured()),
                "{at}: configured"
            );
        }
    }
}

#[test]
fn store_unreadable_fails_closed() {
    let fixture = fixture();
    let case = fixture["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "store-unreadable-throws")
        .expect("the recorded unreadable case");
    assert_eq!(case["expected"]["ocr"]["throws"], "machinesUnavailable");
    assert_eq!(
        case["expected"]["documents"]["throws"],
        "machinesUnavailable"
    );
    // A cowork.db that is not a readable file (a directory here) is core's unreadable store: Err, never the
    // environment.
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(server_store::DB_FILE)).unwrap();
    assert_eq!(read(Some(dir.path())).err(), Some(Unavailable));
}

#[test]
fn no_store_or_no_database_yet_is_nothing_assigned() {
    let dir = tempfile::tempdir().unwrap();
    let workers = read(Some(dir.path())).expect("no cowork.db yet reads as no assignments");
    assert_eq!(workers.assigned(Kind::Ocr), None);
    assert_eq!(workers.assigned(Kind::Documents), None);
    let none = read(None).expect("no data dir reads as no assignments");
    assert_eq!(none.resolve_with(Kind::Documents, |_| None).url, None);
}

#[test]
fn kinds_are_the_two_document_workers_only() {
    assert_eq!(Kind::parse("ocr"), Some(Kind::Ocr));
    assert_eq!(Kind::parse("documents"), Some(Kind::Documents));
    assert_eq!(Kind::parse("sensitivity"), None);
    assert_eq!(Kind::Ocr.env(), "OCR_BASE_URL");
    assert_eq!(Kind::Documents.env(), "DOCLING_BASE_URL");
}

#[test]
fn the_switch_is_off_unless_set_to_one() {
    assert_eq!(SWITCH, "NOEVIA_RUST_DOC_WORKERS");
    if std::env::var(SWITCH).as_deref() != Ok("1") {
        assert!(native(None).is_none(), "unset: core answers, as today");
    }
}
