#![allow(clippy::unwrap_used, clippy::panic, clippy::indexing_slicing)]
//! The route's body and answer, against `rag.cjs` `filesContext` as `rust-retrieval.cjs`
//! `askFilesContext` sends and reads it. Expected strings are typed from rag.cjs.

use super::*;

const USER: &str = "0123abcd-0000-4000-8000-0000000000c1";

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(f)
}

fn body(json: &str) -> Body {
    parse(json.as_bytes()).unwrap()
}

#[test]
fn a_full_body_parses_in_order() {
    let b = body(&format!(
        r#"{{"user":"{USER}","projectId":"qa-proj","query":"walrus?","files":[{{"name":"a.md","content":"zebra"}},{{"name":"b.md","content":"x","textRef":"{}","chars":3}}],"external":[false,true],"attached":true,"images":false}}"#,
        "a".repeat(64)
    ));
    assert_eq!(b.user, USER);
    assert_eq!(b.project_id, JValue::Str("qa-proj".into()));
    assert_eq!(b.query, "walrus?");
    assert_eq!(b.files.len(), 2);
    assert!(!b.files[0].external && b.files[1].external);
    assert_eq!(b.files[1].file.get("chars").as_num(), Some(3.0));
    assert!(b.attached && !b.images);
    assert_eq!(b.hits, None);
    let r = b.request();
    assert_eq!(r.readable, vec![0, 1]);
    assert_eq!(r.user, USER);
}

#[test]
fn a_null_user_is_the_shared_index_and_missing_flags_are_false() {
    let b = body(r#"{"user":null,"projectId":"p","query":"","files":[]}"#);
    assert_eq!(b.user, "");
    assert!(!b.attached && !b.images);
    assert!(b.files.is_empty());
}

#[test]
fn malformed_bodies_are_refused_with_the_reason() {
    for (raw, want) in [
        ("not json", "invalid JSON"),
        ("[]", "invalid JSON"),
        (r#"{"user":"","projectId":"p","query":"q","files":[]}"#, "user must be a non-empty string or null"),
        (r#"{"user":7,"projectId":"p","query":"q","files":[]}"#, "user must be a non-empty string or null"),
        (r#"{"user":null,"query":"q","files":[]}"#, "projectId required"),
        (r#"{"user":null,"projectId":"p","query":1,"files":[]}"#, "query must be a string"),
        (r#"{"user":null,"projectId":"p","query":"q","files":{}}"#, "files must be an array"),
        (r#"{"user":null,"projectId":"p","query":"q","files":[{}],"external":[]}"#, "external must be an array as long as files"),
        (r#"{"user":null,"projectId":"p","query":"q","files":[{}],"external":[1]}"#, "external must be a boolean"),
        (r#"{"user":null,"projectId":"p","query":"q","files":[],"attached":"yes"}"#, "attached must be a boolean"),
        (r#"{"user":null,"projectId":"p","query":"q","files":[],"images":1}"#, "images must be a boolean"),
        (r#"{"user":null,"projectId":"p","query":"q","files":[],"hits":{}}"#, "hits must be an array"),
        (r#"{"user":null,"projectId":"p","query":"q","files":[],"versions":[]}"#, "versions must be an object"),
        (r#"{"user":null,"projectId":"p","query":"q","files":[],"versions":{"a.md":1}}"#, "versions must be strings or null"),
        (r#"{"user":null,"projectId":"p","query":"q","files":[],"hits":[{"file":"a","body":"b"}]}"#, "hits must be {file, body, score} each"),
        (r#"{"user":null,"projectId":"p","query":"q","files":[],"hits":[{"file":"a","body":"b","score":"1"}]}"#, "hits must be {file, body, score} each"),
    ] {
        assert_eq!(parse(raw.as_bytes()), Err(want.to_owned()), "{raw}");
    }
}

#[test]
fn versions_parse_as_the_search_route_takes_them() {
    let b = body(
        r#"{"user":null,"projectId":"p","query":"q","files":[],"versions":{"a.md":"v2","b.md":null}}"#,
    );
    assert_eq!(b.versions.len(), 2);
    assert_eq!(b.versions.get("a.md"), Some(&Some("v2".to_owned())));
    assert_eq!(b.versions.get("b.md"), Some(&None));
    assert!(body(r#"{"user":null,"projectId":"p","query":"q","files":[]}"#)
        .versions
        .is_empty());
}

#[test]
fn hits_parse_as_node_sends_them() {
    let b = body(
        r#"{"user":null,"projectId":"p","query":"q","files":[],"hits":[{"file":"big.txt","body":"walrus","score":0.912,"extra":1}]}"#,
    );
    assert_eq!(
        b.hits,
        Some(vec![Hit {
            file: "big.txt".into(),
            body: "walrus".into(),
            score: 0.912
        }])
    );
}

#[test]
fn answers_serialise_with_nodes_key_order() {
    assert_eq!(reply(&Native::Defer("off")), r#"{"defer":"off"}"#);
    assert_eq!(reply(&Native::Answer(Answer::Threw)), r#"{"threw":true}"#);
    assert_eq!(
        reply(&Native::Answer(Answer::Answered {
            block: None,
            reported: None
        })),
        r#"{"text":null}"#
    );
    let placed = JValue::Arr(vec![JValue::obj([
        ("file", JValue::Str("a.md".into())),
        ("body", JValue::Str("zebra".into())),
        ("kind", JValue::Str("file".into())),
    ])]);
    assert_eq!(
        reply(&Native::Answer(Answer::Answered {
            block: Some("T".into()),
            reported: Some((JValue::Arr(vec![]), placed)),
        })),
        r#"{"text":"T","placed":[],"injected":[{"file":"a.md","body":"zebra","kind":"file"}]}"#
    );
}

#[test]
fn compose_with_no_files_is_null_and_reports_nothing() {
    let b = body(r#"{"user":null,"projectId":"p","query":"q","files":[],"hits":[]}"#);
    assert_eq!(reply(&block_on(compose(&b, vec![]))), r#"{"text":null}"#);
}

#[test]
fn compose_places_small_files_whole_and_names_only_the_named_one() {
    let b = body(&format!(
        r#"{{"user":"{USER}","projectId":"p","query":"what is in a.md?","files":[{{"name":"a.md","content":"zebra"}},{{"name":"b.md","content":"walrus"}}],"hits":[]}}"#
    ));
    let out = block_on(compose(&b, vec![]));
    let Native::Answer(Answer::Answered {
        block: Some(text),
        reported: Some((placed, injected)),
    }) = out
    else {
        panic!("{out:?}");
    };
    assert!(
        text.starts_with(
            "Sources attached to this project (2): \"a.md\", \"b.md\". Excerpts of the relevant ones follow; ask to read a file in full if you need more of it."
        ),
        "{text}"
    );
    let JValue::Arr(placed) = placed else { panic!() };
    let JValue::Arr(injected) = injected else { panic!() };
    // #1457: both injected, only the named one reported.
    assert_eq!(injected.len(), 2);
    assert_eq!(placed.len(), 1);
    assert_eq!(placed[0].get("file").as_str(), Some("a.md"));
    assert_eq!(placed[0].get("kind").as_str(), Some("file"));
}

#[test]
fn compose_uses_nodes_hits_for_a_large_file_and_never_searches_itself() {
    let big = "walrus ".repeat(600);
    let b = body(&format!(
        r#"{{"user":"{USER}","projectId":"p","query":"walrus","files":[{{"name":"big.txt","content":"{big}"}}],"hits":[{{"file":"big.txt","body":"walrus walrus","score":0.5}},{{"file":"other.txt","body":"not permitted","score":0.9}}]}}"#
    ));
    let hits = b.hits.clone().unwrap();
    let out = block_on(compose(&b, hits));
    let Native::Answer(Answer::Answered {
        block: Some(text),
        reported: Some((placed, _)),
    }) = out
    else {
        panic!("{out:?}");
    };
    // The permitted hit only, as an excerpt with its score; the head is not added after hits.
    let JValue::Arr(placed) = placed else { panic!() };
    assert_eq!(placed.len(), 1);
    assert_eq!(placed[0].get("kind").as_str(), Some("excerpt"));
    assert_eq!(placed[0].get("score").as_num(), Some(0.5));
    assert!(!text.contains("not permitted"));
}

#[test]
fn compose_without_hits_for_a_large_file_places_its_head() {
    let big = "quokka ".repeat(600);
    let b = body(&format!(
        r#"{{"user":"{USER}","projectId":"p","query":"zebra","files":[{{"name":"big.txt","content":"{big}"}}],"hits":[]}}"#
    ));
    let out = block_on(compose(&b, vec![]));
    let Native::Answer(Answer::Answered {
        reported: Some((_, injected)),
        ..
    }) = out
    else {
        panic!("{out:?}");
    };
    let JValue::Arr(injected) = injected else { panic!() };
    assert_eq!(injected.len(), 1);
    assert_eq!(injected[0].get("kind").as_str(), Some("file"));
    assert!(injected[0].get("body").as_str().unwrap().len() < big.len());
}

#[test]
fn compose_defers_images_and_throws_on_a_nullish_file() {
    let b = body(r#"{"user":null,"projectId":"p","query":"q","files":[{"name":"a.md","content":"x"}],"images":true,"hits":[]}"#);
    assert_eq!(reply(&block_on(compose(&b, vec![]))), r#"{"defer":"images"}"#);
    let b = body(r#"{"user":null,"projectId":"p","query":"q","files":[null],"hits":[]}"#);
    assert_eq!(reply(&block_on(compose(&b, vec![]))), r#"{"threw":true}"#);
}

#[test]
fn the_front_names_the_token() {
    assert!(crate::FEATURES.contains(&FEATURE));
}
