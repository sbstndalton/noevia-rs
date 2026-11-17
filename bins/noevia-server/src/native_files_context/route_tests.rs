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
        (
            r#"{"user":"","projectId":"p","query":"q","files":[]}"#,
            "user must be a non-empty string or null",
        ),
        (
            r#"{"user":7,"projectId":"p","query":"q","files":[]}"#,
            "user must be a non-empty string or null",
        ),
        (
            r#"{"user":null,"query":"q","files":[]}"#,
            "projectId required",
        ),
        (
            r#"{"user":null,"projectId":"p","query":1,"files":[]}"#,
            "query must be a string",
        ),
        (
            r#"{"user":null,"projectId":"p","query":"q","files":{}}"#,
            "files must be an array",
        ),
        (
            r#"{"user":null,"projectId":"p","query":"q","files":[{}],"external":[]}"#,
            "external must be an array as long as files",
        ),
        (
            r#"{"user":null,"projectId":"p","query":"q","files":[{}],"external":[1]}"#,
            "external must be a boolean",
        ),
        (
            r#"{"user":null,"projectId":"p","query":"q","files":[],"attached":"yes"}"#,
            "attached must be a boolean",
        ),
        (
            r#"{"user":null,"projectId":"p","query":"q","files":[],"images":1}"#,
            "images must be a boolean",
        ),
        (
            r#"{"user":null,"projectId":"p","query":"q","files":[],"hits":{}}"#,
            "hits must be an array",
        ),
        (
            r#"{"user":null,"projectId":"p","query":"q","files":[],"versions":[]}"#,
            "versions must be an object",
        ),
        (
            r#"{"user":null,"projectId":"p","query":"q","files":[],"versions":{"a.md":1}}"#,
            "versions must be strings or null",
        ),
        (
            r#"{"user":null,"projectId":"p","query":"q","files":[],"hits":[{"file":"a","body":"b"}]}"#,
            "hits must be {file, body, score} each",
        ),
        (
            r#"{"user":null,"projectId":"p","query":"q","files":[],"hits":[{"file":"a","body":"b","score":"1"}]}"#,
            "hits must be {file, body, score} each",
        ),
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
    assert!(
        body(r#"{"user":null,"projectId":"p","query":"q","files":[]}"#)
            .versions
            .is_empty()
    );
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
    let JValue::Arr(placed) = placed else {
        panic!()
    };
    let JValue::Arr(injected) = injected else {
        panic!()
    };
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
    let JValue::Arr(placed) = placed else {
        panic!()
    };
    assert_eq!(placed.len(), 1);
    assert_eq!(placed[0].get("kind").as_str(), Some("excerpt"));
    assert_eq!(placed[0].get("score").as_num(), Some(0.5));
    assert!(!text.contains("not permitted"));
}

#[test]
fn compose_without_hits_for_a_large_file_places_its_head() {
    // Past LARGE_FILE_HEAD (24,000 units), so the head is a cut.
    let big = "quokka ".repeat(4000);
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
    let JValue::Arr(injected) = injected else {
        panic!()
    };
    assert_eq!(injected.len(), 1);
    assert_eq!(injected[0].get("kind").as_str(), Some("file"));
    assert!(injected[0].get("body").as_str().unwrap().len() < big.len());
}

#[test]
fn compose_defers_images_and_throws_on_a_nullish_file() {
    let b = body(
        r#"{"user":null,"projectId":"p","query":"q","files":[{"name":"a.md","content":"x"}],"images":true,"hits":[]}"#,
    );
    assert_eq!(
        reply(&block_on(compose(&b, vec![]))),
        r#"{"defer":"images"}"#
    );
    let b = body(r#"{"user":null,"projectId":"p","query":"q","files":[null],"hits":[]}"#);
    assert_eq!(reply(&block_on(compose(&b, vec![]))), r#"{"threw":true}"#);
}

#[test]
fn the_front_names_the_token() {
    assert!(crate::FEATURES.contains(&FEATURE));
}

// The images half (`withImages`): `searchProjectWithImages` given.

use project_retrieval::search::{ImageHit, ImageRow, WithImages};

fn image(file: &str, score: f64) -> ImageHit {
    ImageHit {
        row: ImageRow {
            file: file.into(),
            meta: format!(r#"{{"source":"{file}","page":2}}"#),
        },
        label: Some(format!("label {file}")),
        hash: Some("img:qa".into()),
        score,
    }
}

fn found(text: Vec<Hit>) -> WithImages {
    WithImages {
        text,
        images: vec![image("qa-a.png", 0.7), image("not-here.png", 0.9)],
        indexed: vec![
            ImageRow {
                file: "qa-a.png".into(),
                meta: r#"{"source":"qa-a.png"}"#.into(),
            },
            ImageRow {
                file: "not-here.png".into(),
                meta: "[]".into(),
            },
        ],
    }
}

/// Runs [`answer_images_with`], counting searches.
fn run_images(
    b: &Body,
    rag: bool,
    answer: Outcome<WithImages>,
) -> ((Native, Option<Images>), usize) {
    let asked = std::cell::Cell::new(0);
    let out = block_on(answer_images_with(b, rag, 120_000, |_| {
        asked.set(asked.get() + 1);
        async move { answer }
    }));
    (out, asked.get())
}

#[test]
fn images_search_runs_for_small_files_too_and_keeps_only_the_requests_files() {
    let b = body(&format!(
        r#"{{"user":"{USER}","projectId":"p","query":"apple","files":[{{"name":"qa-a.png","content":""}},{{"name":"qa-b.md","content":"zebra"}}],"images":true}}"#
    ));
    let text = vec![Hit {
        file: "qa-b.md".into(),
        body: "zebra".into(),
        score: 0.4,
    }];
    let ((native, images), asked) = run_images(&b, true, Outcome::Hits(found(text)));
    assert_eq!(asked, 1, "withImages searches without a large file");
    let images = images.unwrap();
    assert_eq!(images.found.images.len(), 1);
    assert_eq!(images.found.images[0].row.file, "qa-a.png");
    assert_eq!(images.found.indexed.len(), 1);
    // No large file: the text half is not placed (`hits = large.length > 0 ? found.text : []`).
    let Native::Answer(Answer::Answered {
        reported: Some((_, injected)),
        ..
    }) = &native
    else {
        panic!("{native:?}");
    };
    let JValue::Arr(injected) = injected else {
        panic!()
    };
    assert!(injected
        .iter()
        .all(|e| e.get("kind").as_str() == Some("file")));
    let reply = reply_with(&native, Some(&images));
    assert!(
        reply.ends_with(r#","images":{"hits":[{"file":"qa-a.png","kind":"image","meta":{"source":"qa-a.png","page":2},"label":"label qa-a.png","hash":"img:qa","score":0.7}],"indexed":[{"file":"qa-a.png","kind":"image","meta":{"source":"qa-a.png"}}]}}"#),
        "{reply}"
    );
}

#[test]
fn images_with_a_large_file_place_the_text_half_as_excerpts() {
    let big = "walrus ".repeat(600);
    let b = body(&format!(
        r#"{{"user":"{USER}","projectId":"p","query":"walrus","files":[{{"name":"big.txt","content":"{big}"}}],"images":true}}"#
    ));
    let text = vec![Hit {
        file: "big.txt".into(),
        body: "walrus walrus".into(),
        score: 0.5,
    }];
    let ((native, images), _) = run_images(&b, true, Outcome::Hits(found(text)));
    assert!(
        images.unwrap().found.images.is_empty(),
        "no image of the request's files"
    );
    let Native::Answer(Answer::Answered {
        reported: Some((placed, _)),
        ..
    }) = native
    else {
        panic!();
    };
    let JValue::Arr(placed) = placed else {
        panic!()
    };
    assert_eq!(placed.len(), 1);
    assert_eq!(placed[0].get("kind").as_str(), Some("excerpt"));
}

#[test]
fn images_without_an_index_call_no_on_images_and_a_deferral_defers() {
    let b = body(
        r#"{"user":"u1","projectId":"p","query":"q","files":[{"name":"a.md","content":"x"}],"images":true}"#,
    );
    let ((native, images), asked) = run_images(&b, false, Outcome::Hits(WithImages::default()));
    assert_eq!((asked, images), (0, None));
    assert!(matches!(
        native,
        Native::Answer(Answer::Answered { block: Some(_), .. })
    ));
    assert!(!reply(&native).contains("\"images\""));
    let ((native, images), _) = run_images(&b, true, Outcome::Defer("shared engine target"));
    assert_eq!(
        (native, images),
        (Native::Defer("shared engine target"), None)
    );
    let b = body(r#"{"user":"u1","projectId":"p","query":"q","files":[null],"images":true}"#);
    let ((native, _), asked) = run_images(&b, true, Outcome::Hits(WithImages::default()));
    assert_eq!((native, asked), (Native::Answer(Answer::Threw), 0));
}

#[test]
fn an_unreadable_meta_drops_that_row_from_the_answer() {
    let images = Images {
        found: WithImages {
            text: vec![],
            images: vec![ImageHit {
                row: ImageRow {
                    file: "a.png".into(),
                    meta: "not json".into(),
                },
                label: Some("l".into()),
                hash: Some("h".into()),
                score: 1.0,
            }],
            indexed: vec![],
        },
    };
    let native = Native::Answer(Answer::Answered {
        block: Some("T".into()),
        reported: Some((JValue::Arr(vec![]), JValue::Arr(vec![]))),
    });
    assert_eq!(
        reply_with(&native, Some(&images)),
        r#"{"text":"T","placed":[],"injected":[],"images":{"hits":[],"indexed":[]}}"#
    );
}
