//! council p31-1: the native turn's saves (src/chat_saves.rs over crates/server-projects chat_meta.rs)
//! against core's projects.cjs. Hand-worked cases, then the replay of the Node oracle's recording
//! (tests/chat-saves-oracle.cjs -> tests/fixtures/chat-saves-node.v1.json; CHAT_SAVES_ORACLE_REQUIRED=1
//! fails when it is missing).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use js_json::{wtf16, JValue};
use noevia_server::chat_saves;
use std::path::{Path, PathBuf};

const USER: &str = "11111111-2222-4333-8444-555555555555";
const PROJECTS: &str = "projects.json";
const FREE: &str = "free-chats.json";

fn workspace(projects: &str, free: Option<&str>) -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("users").join(USER);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(PROJECTS), projects).unwrap();
    if let Some(free) = free {
        std::fs::write(dir.join(FREE), free).unwrap();
    }
    (root, dir)
}

fn active(_: &str) -> bool {
    true
}

fn parsed(dir: &Path, name: &str) -> JValue {
    wtf16::parse(&std::fs::read_to_string(dir.join(name)).unwrap()).unwrap()
}

fn free_title(dir: &Path, i: usize) -> JValue {
    let JValue::Arr(items) = parsed(dir, FREE) else {
        panic!("free-chats.json is a list")
    };
    items[i].get("title").clone()
}

#[test]
fn a_derived_title_is_replaced_and_a_given_name_is_kept() {
    let first = "QA what are the train times tomorrow";
    let free = format!(
        r#"[{{"id":"c1","title":"{first}"}},{{"id":"c2","title":"QA my own name"}},{{"id":"c3"}}]"#
    );
    let (root, dir) = workspace(r#"{"projects":[]}"#, Some(free.as_str()));
    let data = root.path();
    assert!(chat_saves::auto_named(
        data, USER, None, "c1", first, active
    ));
    assert!(!chat_saves::auto_named(
        data, USER, None, "c2", first, active
    ));
    assert!(
        chat_saves::auto_named(data, USER, None, "c3", first, active),
        "no title yet"
    );
    assert!(
        chat_saves::auto_named(data, USER, None, "c9", first, active),
        "no saved meta yet"
    );

    assert!(chat_saves::save_title(
        data,
        USER,
        None,
        "c1",
        "  QA Train times  ",
        first,
        active
    ));
    assert_eq!(free_title(&dir, 0), JValue::Str("QA Train times".into()));
    assert!(!chat_saves::save_title(
        data,
        USER,
        None,
        "c2",
        "QA Train times",
        first,
        active
    ));
    assert_eq!(free_title(&dir, 1), JValue::Str("QA my own name".into()));
    assert!(chat_saves::save_title(
        data, USER, None, "c3", "QA T3", first, active
    ));
    assert_eq!(free_title(&dir, 2), JValue::Str("QA T3".into()));
    // Once generated, the title is no longer derived: a second save does not replace it.
    assert!(!chat_saves::auto_named(
        data, USER, None, "c1", first, active
    ));
    assert!(!chat_saves::save_title(
        data, USER, None, "c1", "QA Again", first, active
    ));
}

#[test]
fn a_project_chat_is_titled_in_its_project() {
    let first = "QA hello";
    let projects = r#"{"projects":[{"id":"proj-qa","name":"QA","chats":[{"id":"c1","title":"QA hello","updatedAt":1}]}]}"#;
    let (root, dir) = workspace(projects, None);
    assert!(chat_saves::save_title(
        root.path(),
        USER,
        Some("proj-qa"),
        "c1",
        "QA Greeting",
        first,
        active
    ));
    let file = parsed(&dir, PROJECTS);
    let JValue::Arr(ps) = file.get("projects") else {
        panic!()
    };
    let JValue::Arr(chats) = ps[0].get("chats") else {
        panic!()
    };
    assert_eq!(chats[0].get("title"), &JValue::Str("QA Greeting".into()));
    assert_eq!(
        chats[0].get("updatedAt"),
        &JValue::Num(1.0),
        "only the title changes"
    );
    // The free list is not the project's.
    assert!(!chat_saves::save_title(
        root.path(),
        USER,
        None,
        "c1",
        "QA Other",
        first,
        active
    ));
}

#[test]
fn what_core_refuses_changes_nothing() {
    let free = r#"[{"id":"c1","title":"QA hi"}]"#;
    let (root, dir) = workspace(r#"{"projects":[]}"#, Some(free));
    let data = root.path();
    let gone = |_: &str| false;
    assert!(
        !chat_saves::save_title(data, USER, None, "c1", "QA T", "QA hi", gone),
        "asUser refuses"
    );
    assert!(!chat_saves::auto_named(
        data, USER, None, "c1", "QA hi", gone
    ));
    assert!(!chat_saves::save_title(
        data, USER, None, "c1", "", "QA hi", active
    ));
    assert!(
        !chat_saves::save_title(data, USER, None, "c1", " \u{3000} ", "QA hi", active),
        "trims to nothing"
    );
    assert!(
        !chat_saves::save_title(data, USER, None, "c1", &"t".repeat(401), "QA hi", active),
        "over text()'s cap"
    );
    assert!(
        !chat_saves::save_title(data, USER, Some(""), "c1", "QA T", "QA hi", active),
        "an empty list id"
    );
    assert!(!chat_saves::tool_used(data, USER, "", active));
    assert!(!chat_saves::tool_used(data, USER, &"n".repeat(201), active));
    assert!(!chat_saves::tool_used(data, USER, "get_current_time", gone));
    assert_eq!(std::fs::read_to_string(dir.join(FREE)).unwrap(), free);
    assert!(!dir.join("usage.json").exists());
}

#[test]
fn a_tool_call_and_a_reply_are_counted_in_usage_json() {
    let (root, dir) = workspace(r#"{"projects":[]}"#, None);
    let data = root.path();
    assert!(chat_saves::tool_used(
        data,
        USER,
        "get_current_time",
        active
    ));
    let reported = JValue::obj([
        ("promptTokens", JValue::Num(10.0)),
        ("completionTokens", JValue::Num(2.0)),
        ("totalTokens", JValue::Num(12.0)),
        ("tokensPerSecond", JValue::Num(4.0)),
    ]);
    assert!(chat_saves::usage(data, USER, "qa-model", &reported, active));
    assert!(
        !chat_saves::usage(data, USER, "qa\u{1}model", &reported, active),
        "modelName"
    );
    let usage = parsed(&dir, "usage.json");
    let text = wtf16::stringify(&usage).unwrap();
    assert!(text.contains("get_current_time"), "{text}");
    assert!(text.contains("qa-model"), "{text}");
}

#[test]
fn the_switch_is_off_unless_set_to_one() {
    let off = chat_saves::Switch::parse(None, Some("1")).unwrap();
    assert!(!off.titles() && !off.usage());
    assert!(chat_saves::Switch::parse(Some("yes"), None).is_err());
}

// ── The Node oracle's recording ─────────────────────────────────────────────

fn fixture() -> Option<JValue> {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/chat-saves-node.v1.json");
    match std::fs::read_to_string(&file) {
        Ok(text) => Some(wtf16::parse(&text).expect("the fixture is JSON")),
        Err(_) if std::env::var("CHAT_SAVES_ORACLE_REQUIRED").as_deref() == Ok("1") => {
            panic!(
                "{} is missing: record it with tests/chat-saves-oracle.cjs",
                file.display()
            )
        }
        Err(_) => None,
    }
}

fn opt_str(v: &JValue) -> Option<&str> {
    v.as_str()
}

#[test]
fn every_recorded_case_saves_and_answers_as_core() {
    let Some(fx) = fixture() else {
        eprintln!("chat-saves-node.v1.json not recorded: replay skipped");
        return;
    };
    assert_eq!(fx.get("titleMax"), &JValue::Num(60.0), "TITLE_MAX moved");
    let JValue::Arr(cases) = fx.get("cases") else {
        panic!("cases")
    };
    assert!(cases.len() > 4000, "{} cases", cases.len());
    let mut saved = 0;
    for c in cases {
        let projects = c.get("projects").as_str().unwrap();
        let free = opt_str(c.get("free"));
        let (root, dir) = workspace(projects, free);
        let list = opt_str(c.get("listId"));
        let chat = c.get("chatId").as_str().unwrap();
        let first = c.get("first").as_str().unwrap();
        let got = match c.get("kind").as_str() {
            Some("save") => chat_saves::save_title(
                root.path(),
                USER,
                list,
                chat,
                c.get("title").as_str().unwrap(),
                first,
                active,
            ),
            Some("autoNamed") => {
                chat_saves::auto_named(root.path(), USER, list, chat, first, active)
            }
            other => panic!("kind {other:?}"),
        };
        assert_eq!(JValue::Bool(got), *c.get("result"), "case {:?}", c.get("n"));
        match c.get("savedProjects") {
            JValue::Null => assert_eq!(
                std::fs::read_to_string(dir.join(PROJECTS)).unwrap(),
                projects,
                "case {:?}: projects.json untouched",
                c.get("n")
            ),
            want => {
                saved += 1;
                assert_eq!(
                    &parsed(&dir, PROJECTS),
                    want,
                    "case {:?}: projects.json",
                    c.get("n")
                );
            }
        }
        match (c.get("savedFree"), free) {
            (JValue::Null, Some(text)) => assert_eq!(
                std::fs::read_to_string(dir.join(FREE)).unwrap(),
                text,
                "case {:?}: free-chats.json untouched",
                c.get("n")
            ),
            (JValue::Null, None) => assert!(
                !dir.join(FREE).exists(),
                "case {:?}: no free-chats.json made",
                c.get("n")
            ),
            (want, _) => {
                saved += 1;
                assert_eq!(
                    &parsed(&dir, FREE),
                    want,
                    "case {:?}: free-chats.json",
                    c.get("n")
                );
            }
        }
    }
    assert!(saved > 500, "{saved} saves recorded");
}
