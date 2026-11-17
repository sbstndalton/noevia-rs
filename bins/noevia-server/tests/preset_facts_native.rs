//! NOEVIA_RUST_PRESET_MACHINE_FACTS: native preset facts equal core's recorded
//! `/internal/preset-read/facts` answers (tools/record-preset-facts.cjs, synthetic preset files).
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]
use js_json::wtf16;
use noevia_server::preset_read_routes::native_facts;
use server_stats::Kind;

#[test]
fn preset_read_facts_match_recorded_node_answers() {
    let cases = wtf16::parse(include_str!("fixtures/preset-facts-node.json")).unwrap();
    let js_json::JValue::Arr(cases) = cases else {
        panic!("fixture is an array")
    };
    assert!(cases.len() >= 15);
    for case in &cases {
        let name = case.get("name").as_str().unwrap();
        let model = case.get("model").as_str().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("models.ini");
        let (kind, path) = match case.get("setup").as_str().unwrap() {
            "file" => {
                let text = case.get("text").as_str().unwrap_or("");
                let text = if name == "oversized" {
                    format!("[m]\n#{}\n", "x".repeat(1024 * 1024 + 10))
                } else {
                    text.to_owned()
                };
                std::fs::write(&file, text).unwrap();
                (Kind::LlamaCpp, Some(file))
            }
            "directory" => {
                std::fs::create_dir(&file).unwrap();
                (Kind::LlamaCpp, Some(file))
            }
            "symlink" => {
                let target = dir.path().join("t.ini");
                std::fs::write(&target, "[m]\nc=1\n").unwrap();
                std::os::unix::fs::symlink(&target, &file).unwrap();
                (Kind::LlamaCpp, Some(file))
            }
            "absent" => (Kind::LlamaCpp, Some(file)),
            "unconfigured" => (Kind::LlamaCpp, None),
            "unavailable" => (Kind::Lemonade, Some(file)),
            other => panic!("setup {other}"),
        };
        let got = native_facts(kind, path.as_deref(), model);
        let want = case.get("answer").get("body");
        assert_eq!(
            js_json::stringify(&got),
            js_json::stringify(want),
            "case {name}"
        );
    }
}
