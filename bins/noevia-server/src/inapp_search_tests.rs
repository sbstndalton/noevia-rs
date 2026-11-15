//! inapp_search.rs's pure half against core's handler, case by case (mcp-internal-tools.cjs
//! `project_search` and mcp-internal.cjs `createHandler`; the first cases are core's own tests in
//! mcp-internal-tools.test.cjs). The whole-handler replay is tests/inapp_search_oracle.rs.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]
use super::*;

fn project() -> JValue {
    js_json::parse(
        r#"{"id":"proj-a","files":[{"name":"notes.md","content":"alpha\nbeta\nalpha\n"},
        {"name":"synced.md","content":"from a folder","source":"Documents/Shared"},
        {"name":"scan.pdf","content":"page text","document":{"pages":2}}]}"#,
    )
    .unwrap()
}

fn args(text: &str) -> JValue {
    js_json::parse(text).unwrap()
}

fn text_of(result: &JValue) -> (String, bool) {
    let JValue::Arr(items) = result.get("content") else {
        panic!("content is an array");
    };
    let text = items[0].get("text").as_str().unwrap().to_string();
    (text, result.get("isError").as_bool() == Some(true))
}

fn hits(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(f, b)| ((*f).to_string(), (*b).to_string()))
        .collect()
}

#[test]
fn search_filters_stale_index_rows_against_the_current_file_list() {
    let p = project();
    let Step::Search(q) = prepare(Some(&p), &args(r#"{"query":"alpha"}"#)) else {
        panic!("searches");
    };
    let out = finish(
        &q,
        &present_files(&p),
        &hits(&[("notes.md", "alpha"), ("detached.md", "should not surface")]),
    )
    .unwrap();
    assert_eq!(text_of(&out), ("[from notes.md] alpha".to_string(), false));
}

#[test]
fn hits_join_with_a_blank_line_in_the_search_order() {
    let p = project();
    let out = finish(
        "alpha",
        &present_files(&p),
        &hits(&[("scan.pdf", "page\ntext"), ("notes.md", "alpha"), ("notes.md", "beta")]),
    )
    .unwrap();
    assert_eq!(
        text_of(&out).0,
        "[from scan.pdf] page\ntext\n\n[from notes.md] alpha\n\n[from notes.md] beta"
    );
}

#[test]
fn nothing_usable_names_the_trimmed_query() {
    let p = project();
    let Step::Search(q) = prepare(Some(&p), &args(r#"{"query":"  \t alpha beta \n"}"#)) else {
        panic!("searches");
    };
    assert_eq!(q, "alpha beta");
    for found in [hits(&[]), hits(&[("gone.md", "x")])] {
        let out = finish(&q, &present_files(&p), &found).unwrap();
        assert_eq!(
            text_of(&out),
            ("Nothing in this project matched \"alpha beta\".".to_string(), false)
        );
    }
}

#[test]
fn no_project_is_refused_before_the_query_is_read() {
    for a in [r#"{"query":"alpha"}"#, "{}", r#"{"query":""}"#] {
        let Step::Answer(out) = prepare(None, &args(a)) else {
            panic!("answers");
        };
        assert_eq!(text_of(&out), (NO_PROJECT.to_string(), true));
    }
}

#[test]
fn falsy_and_blank_queries_are_the_empty_query_error() {
    let p = project();
    // `String(args.query || '').trim()`; arguments that are not a plain object read as `{}`.
    for a in [
        "{}",
        r#"{"query":null}"#,
        r#"{"query":false}"#,
        r#"{"query":0}"#,
        r#"{"query":-0}"#,
        r#"{"query":""}"#,
        r#"{"query":"   "}"#,
        r#"{"query":" ﻿ 　"}"#,
        "[]",
        r#"["alpha"]"#,
        r#""alpha""#,
        "null",
        "7",
    ] {
        let Step::Answer(out) = prepare(Some(&p), &args(a)) else {
            panic!("answers for {a}");
        };
        assert_eq!(text_of(&out), (NO_QUERY.to_string(), true), "{a}");
    }
}

#[test]
fn other_query_values_are_cores() {
    let p = project();
    // String(1), String(true), String({}), String([..]): core's renderings, not copied here.
    for a in [
        r#"{"query":1}"#,
        r#"{"query":1.5e300}"#,
        r#"{"query":true}"#,
        r#"{"query":{}}"#,
        r#"{"query":["a","b"]}"#,
        r#"{"query":[]}"#,
    ] {
        assert_eq!(prepare(Some(&p), &args(a)), Step::Core, "{a}");
    }
}

#[test]
fn reserved_characters_anywhere_in_the_call_are_cores() {
    let p = project();
    let mut call = JValue::Obj(vec![
        ("query".into(), JValue::Str("alpha".into())),
        ("other".into(), JValue::Str("\u{10F800}".into())),
    ]);
    assert_eq!(prepare(Some(&p), &call), Step::Core);
    call = JValue::Obj(vec![("query".into(), JValue::Str("a\u{10FFFF}".into()))]);
    assert_eq!(prepare(Some(&p), &call), Step::Core);
    // Ordinary astral characters are kept and trimmed around.
    let Step::Search(q) = prepare(Some(&p), &args(r#"{"query":" 😀 "}"#)) else {
        panic!("searches");
    };
    assert_eq!(q, "\u{1F600}");
}

#[test]
fn extra_arguments_are_ignored() {
    let p = project();
    assert_eq!(
        prepare(
            Some(&p),
            &args(r#"{"query":"alpha","projectId":"proj-b","userId":"bob"}"#)
        ),
        Step::Search("alpha".into())
    );
}

#[test]
fn clip_cuts_at_the_cap_in_utf16_units() {
    let exact = "a".repeat(CAP);
    assert_eq!(clip(&exact).unwrap(), exact);
    let long = "b".repeat(CAP + 1);
    assert_eq!(
        clip(&long).unwrap(),
        format!("{}\n…[truncated]", "b".repeat(CAP))
    );
    // An astral character counts two units: whole before the cut, refused across it.
    let before = format!("{}\u{1F600}c", "a".repeat(CAP - 2));
    assert_eq!(
        clip(&before).unwrap(),
        format!("{}\u{1F600}\n…[truncated]", "a".repeat(CAP - 2))
    );
    let across = format!("{}\u{1F600}", "a".repeat(CAP - 1));
    assert_eq!(clip(&across), None);
    // Under the cap nothing changes, astral or not.
    assert_eq!(clip("x\u{1F600}y").unwrap(), "x\u{1F600}y");
}

#[test]
fn a_long_answer_is_clipped_and_a_split_pair_is_cores() {
    let p = project();
    let body = "z".repeat(CAP);
    let out = finish("q", &present_files(&p), &hits(&[("notes.md", &body)])).unwrap();
    let (text, failed) = text_of(&out);
    assert!(!failed);
    assert!(text.starts_with("[from notes.md] zzz"));
    assert!(text.ends_with("\n…[truncated]"));
    assert_eq!(units(&text).len(), CAP + units("\n…[truncated]").len());
    // "[from notes.md] " is 16 units: a body putting an astral character across unit 8 000.
    let split = format!("{}\u{1F600}", "z".repeat(CAP - 16 - 1));
    assert_eq!(
        finish("q", &present_files(&p), &hits(&[("notes.md", &split)])),
        None
    );
}

#[test]
fn file_names_that_are_not_strings_match_nothing() {
    let p = args(r#"{"id":"p","files":[{"name":1},{"content":"x"},"loose",{"name":"ok.md"}]}"#);
    assert_eq!(present_files(&p), vec!["ok.md".to_string()]);
    assert_eq!(present_files(&args(r#"{"id":"p"}"#)), Vec::<String>::new());
    let out = finish("q", &present_files(&p), &hits(&[("1", "x"), ("ok.md", "y")])).unwrap();
    assert_eq!(text_of(&out).0, "[from ok.md] y");
}

#[test]
fn results_have_core_text_result_shape() {
    assert_eq!(
        js_json::stringify(&text_result("t".into(), false)).unwrap(),
        r#"{"content":[{"type":"text","text":"t"}]}"#
    );
    assert_eq!(
        js_json::stringify(&text_result("e".into(), true)).unwrap(),
        r#"{"content":[{"type":"text","text":"e"}],"isError":true}"#
    );
}

#[test]
fn off_by_default() {
    // The test process does not set NOEVIA_RUST_INAPP_SEARCH.
    if std::env::var_os("NOEVIA_RUST_INAPP_SEARCH").is_none() {
        assert!(!enabled());
    }
}
