//! Replays `fixtures/node-chat-brain.v1.json` (written by `record_chat_brain.cjs` from noevia-core's own
//! chat-brain.cjs): every recorded brain, model output, retrieval block, linked block and clip must come out of
//! `server_projects::chat_brain` exactly. Recorded at the core commit in `fixtures/node-chat-brain.core-ref`; the
//! `Recorded chat upstream` workflow records it again there and compares.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::collections::HashMap;

use js_json::JValue;
use server_projects::chat_brain::{
    clip_transcript, linked_brain_block, parse_brain, render_brain_context, render_brain_markdown,
    validate_brain, Entry,
};

fn recorded() -> JValue {
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/node-chat-brain.v1.json");
    let text = std::fs::read_to_string(&file).unwrap_or_else(|e| {
        panic!(
            "{}: {e}; record it with record_chat_brain.cjs",
            file.display()
        )
    });
    js_json::parse(&text).expect("fixture")
}

fn arr(v: &JValue) -> &[JValue] {
    match v {
        JValue::Arr(a) => a,
        other => panic!("not an array: {other:?}"),
    }
}

fn text(v: &JValue) -> &str {
    v.as_str().unwrap()
}

fn parsed(v: &JValue) -> JValue {
    js_json::parse(text(v)).unwrap()
}

/// A recorded number, or `"Infinity"` / `"NaN"` / `"-Infinity"` as text.
fn number(v: &JValue) -> f64 {
    match v {
        JValue::Num(n) => *n,
        JValue::Str(s) if s == "Infinity" => f64::INFINITY,
        JValue::Str(s) if s == "-Infinity" => f64::NEG_INFINITY,
        JValue::Str(s) if s == "NaN" => f64::NAN,
        other => panic!("not a number: {other:?}"),
    }
}

#[test]
fn every_recorded_brain_output_block_and_clip() {
    let rec = recorded();
    let JValue::Obj(sources) = rec.get("sources") else {
        panic!("no sources")
    };
    assert_eq!(sources.len(), 2);

    let validate = arr(rec.get("validate"));
    assert_eq!(validate.len(), 711);
    assert_eq!(
        ["parse", "context", "linked", "clip"].map(|k| arr(rec.get(k)).len()),
        [27, 160, 120, 8]
    );
    let (mut ok, mut refused) = (0, 0);
    for case in validate {
        let input = text(case.get("input"));
        match validate_brain(&parsed(case.get("input"))) {
            Ok(b) => {
                assert_eq!(case.get("ok"), &JValue::Bool(true), "{input}");
                assert_eq!(
                    js_json::stringify(&b.to_json()).unwrap(),
                    text(case.get("brain")),
                    "{input}"
                );
                assert_eq!(
                    render_brain_markdown(&b),
                    text(case.get("markdown")),
                    "{input}"
                );
                ok += 1;
            }
            Err(e) => {
                assert_eq!(case.get("ok"), &JValue::Bool(false), "{input}: {e}");
                assert_eq!(e, text(case.get("error")), "{input}");
                refused += 1;
            }
        }
    }
    assert!(ok > 20 && refused > 20, "{ok} accepted, {refused} refused");

    for case in arr(rec.get("parse")) {
        let input = text(case.get("input"));
        match parse_brain(input) {
            Ok(b) => {
                assert_eq!(case.get("ok"), &JValue::Bool(true), "{input:?}");
                assert_eq!(
                    js_json::stringify(&b.to_json()).unwrap(),
                    text(case.get("brain"))
                );
            }
            Err((reason, error)) => {
                assert_eq!(case.get("ok"), &JValue::Bool(false), "{input:?}");
                assert_eq!(reason.code(), text(case.get("reason")), "{input:?}");
                assert_eq!(error, text(case.get("error")), "{input:?}");
            }
        }
    }

    let mut nonempty = 0;
    for (i, case) in arr(rec.get("context")).iter().enumerate() {
        let entries: Vec<Entry> = arr(&parsed(case.get("entries")))
            .iter()
            .map(|e| Entry {
                title: e.get("title").as_str().unwrap_or_default().to_string(),
                brain: e.get("brain").clone(),
            })
            .collect();
        let got = render_brain_context(&entries, number(case.get("maxChars")));
        assert_eq!(got, text(case.get("out")), "context case {i}");
        nonempty += usize::from(!got.is_empty());
    }
    assert!(nonempty > 10);

    for (i, case) in arr(rec.get("linked")).iter().enumerate() {
        let stored = parsed(case.get("stored"));
        let JValue::Obj(stored) = stored else {
            panic!("stored")
        };
        let stored: HashMap<String, JValue> = stored.into_iter().collect();
        let mut reads: Vec<String> = Vec::new();
        let got = linked_brain_block(
            case.get("enabled") == &JValue::Bool(true),
            &parsed(case.get("frame")),
            case.get("chatId").as_str(),
            &parsed(case.get("chats")),
            &mut |id: &str| {
                reads.push(id.to_string());
                stored.get(id).cloned()
            },
            number(case.get("maxChars")),
        );
        assert_eq!(got, text(case.get("out")), "linked case {i}");
        let want: Vec<&str> = arr(case.get("reads")).iter().map(text).collect();
        assert_eq!(reads, want, "linked case {i} reads");
    }

    for case in arr(rec.get("clip")) {
        let max = number(case.get("max")) as usize;
        assert_eq!(
            clip_transcript(text(case.get("text")), max),
            text(case.get("out")),
            "max {max}"
        );
    }
}
