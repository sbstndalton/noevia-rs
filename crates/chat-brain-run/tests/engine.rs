//! `createEngineCompletion` + `requestPlanArtifact` as framing-reasoner.cjs and plan-constrained-decoding.cjs
//! define them: the URL, the body bytes `JSON.stringify` writes, the one unconstrained retry after 400/422/501,
//! every other failure a rejection, the 4 MiB reply cap and the content read.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::sync::Mutex;

use chat_brain_run::builder::brain_json_schema;
use chat_brain_run::engine::{
    complete, completions_url, constrained_payload, content_of, payload, EngineRow, Post, Reply,
    MAX_REPLY_BYTES,
};
use chat_brain_run::{BoxFut, Completion, Message};
use js_json::JValue;

fn req() -> Completion {
    Completion {
        model: "reasoner-model".into(),
        schema: JValue::obj([("type", JValue::from("object"))]),
        messages: vec![
            Message {
                role: "system",
                content: "S".into(),
            },
            Message {
                role: "user",
                content: "U \"q\"\n".into(),
            },
        ],
    }
}

/// A scripted engine: each post takes the next reply (`Err` = fetch threw) and records (url, body).
struct Engine {
    row: Option<EngineRow>,
    replies: Mutex<Vec<Result<Reply, String>>>,
    seen: Mutex<Vec<(String, String)>>,
}

fn engine(row: Option<EngineRow>, replies: Vec<Result<Reply, String>>) -> Engine {
    Engine {
        row,
        replies: Mutex::new(replies.into_iter().rev().collect()),
        seen: Mutex::default(),
    }
}

fn local(json_schema_param: bool) -> Option<EngineRow> {
    Some(EngineRow {
        base_url: Some("http://127.0.0.1:8080/v1/".into()),
        json_schema_param,
    })
}

impl Post for Engine {
    fn row(&self) -> Option<EngineRow> {
        self.row.clone()
    }
    fn post(&self, url: String, body: Vec<u8>) -> BoxFut<Result<Reply, String>> {
        self.seen
            .lock()
            .unwrap()
            .push((url, String::from_utf8(body).unwrap()));
        let next = self
            .replies
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(Err("no more replies".into()));
        Box::pin(async move { next })
    }
}

fn ok(content: &str) -> Result<Reply, String> {
    let body = JValue::obj([(
        "choices",
        JValue::Arr(vec![JValue::obj([(
            "message",
            JValue::obj([("content", JValue::from(content))]),
        )])]),
    )]);
    Ok(Reply {
        status: 200,
        body: js_json::stringify(&body).unwrap().into_bytes(),
    })
}

fn status(code: u16) -> Result<Reply, String> {
    Ok(Reply {
        status: code,
        body: b"{\"error\":\"x\"}".to_vec(),
    })
}

const PLAIN: &str = r#"{"model":"reasoner-model","messages":[{"role":"system","content":"S"},{"role":"user","content":"U \"q\"\n"}],"stream":false,"temperature":0,"max_tokens":1200}"#;
const CONSTRAINED: &str = r#"{"model":"reasoner-model","messages":[{"role":"system","content":"S"},{"role":"user","content":"U \"q\"\n"}],"stream":false,"temperature":0,"max_tokens":1200,"response_format":{"type":"json_schema","json_schema":{"name":"task_packet","strict":true,"schema":{"type":"object"}}},"chat_template_kwargs":{"enable_thinking":false}}"#;

#[test]
fn the_url_drops_trailing_slashes_and_one_v1() {
    for (base, url) in [
        ("http://e:1", "http://e:1/v1/chat/completions"),
        ("http://e:1/", "http://e:1/v1/chat/completions"),
        ("http://e:1///", "http://e:1/v1/chat/completions"),
        ("http://e:1/v1", "http://e:1/v1/chat/completions"),
        ("http://e:1/v1//", "http://e:1/v1/chat/completions"),
        ("http://e:1/v1/v1", "http://e:1/v1/v1/chat/completions"),
        ("http://e:1/api/v1", "http://e:1/api/v1/chat/completions"),
        ("http://e:1/v10", "http://e:1/v10/v1/chat/completions"),
    ] {
        assert_eq!(completions_url(base), url, "{base}");
    }
}

#[test]
fn the_bodies_are_core_s_bytes() {
    assert_eq!(js_json::stringify(&payload(&req())).unwrap(), PLAIN);
    assert_eq!(
        js_json::stringify(&constrained_payload(&req())).unwrap(),
        CONSTRAINED
    );
}

#[tokio::test]
async fn a_constrained_call_sends_the_schema_and_reads_the_content() {
    let e = engine(local(true), vec![ok("{\"a\":1}")]);
    assert_eq!(complete(&e, &req(), |_| false).await.unwrap(), "{\"a\":1}");
    let seen = e.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, "http://127.0.0.1:8080/v1/chat/completions");
    assert_eq!(seen[0].1, CONSTRAINED);
}

#[tokio::test]
async fn unconstrained_without_the_capability_or_with_a_channel_reasoning_model() {
    for (row, channel) in [(local(false), false), (local(true), true)] {
        let e = engine(row, vec![ok("x")]);
        assert_eq!(complete(&e, &req(), |_| channel).await.unwrap(), "x");
        assert_eq!(e.seen.lock().unwrap()[0].1, PLAIN);
    }
}

#[tokio::test]
async fn an_engine_rejection_retries_once_unconstrained_anything_else_rejects() {
    for code in [400, 422, 501] {
        let e = engine(local(true), vec![status(code), ok("y")]);
        assert_eq!(complete(&e, &req(), |_| false).await.unwrap(), "y", "{code}");
        let seen = e.seen.lock().unwrap();
        assert_eq!(
            seen.iter().map(|s| s.1.as_str()).collect::<Vec<_>>(),
            [CONSTRAINED, PLAIN]
        );
    }
    // The retry failing too is a rejection; so is any other status, a thrown fetch, or a 4xx unconstrained.
    let e = engine(local(true), vec![status(400), status(400)]);
    assert_eq!(
        complete(&e, &req(), |_| false).await,
        Err("engine returned 400".into())
    );
    for first in [status(500), status(404), status(401), Err("reset".into())] {
        let e = engine(local(true), vec![first, ok("never")]);
        assert!(complete(&e, &req(), |_| false).await.is_err());
        assert_eq!(e.seen.lock().unwrap().len(), 1, "no retry");
    }
    let e = engine(local(false), vec![status(400), ok("never")]);
    assert!(complete(&e, &req(), |_| false).await.is_err());
    assert_eq!(e.seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn no_row_no_address_no_content_bad_json_and_oversize_reject() {
    for row in [
        None,
        Some(EngineRow {
            base_url: None,
            json_schema_param: true,
        }),
        Some(EngineRow {
            base_url: Some(String::new()),
            json_schema_param: true,
        }),
    ] {
        let e = engine(row, vec![ok("x")]);
        assert_eq!(
            complete(&e, &req(), |_| false).await,
            Err("no local engine".into())
        );
        assert!(e.seen.lock().unwrap().is_empty());
    }
    let bodies: Vec<Vec<u8>> = vec![
        b"{}".to_vec(),
        b"{\"choices\":[]}".to_vec(),
        b"{\"choices\":[{\"message\":{\"content\":5}}]}".to_vec(),
        b"not json".to_vec(),
        b"".to_vec(),
        b"\xef\xbb\xbf{}".to_vec(),
    ];
    for body in bodies {
        let e = engine(local(false), vec![Ok(Reply { status: 200, body })]);
        assert!(complete(&e, &req(), |_| false).await.is_err());
    }
    // A reply of exactly the cap is read; one byte more is refused.
    let pad = |n: usize| {
        let mut b = b"{\"choices\":[{\"message\":{\"content\":\"z\"}}],\"p\":\"".to_vec();
        b.resize(n - 2, b'p');
        b.extend_from_slice(b"\"}");
        b
    };
    let e = engine(local(false), vec![Ok(Reply { status: 200, body: pad(MAX_REPLY_BYTES) })]);
    assert_eq!(complete(&e, &req(), |_| false).await.unwrap(), "z");
    let e = engine(local(false), vec![Ok(Reply { status: 200, body: pad(MAX_REPLY_BYTES + 1) })]);
    assert!(complete(&e, &req(), |_| false).await.is_err());
    // Invalid UTF-8 inside a string is U+FFFD, as Buffer#toString reads it.
    let mut body = b"{\"choices\":[{\"message\":{\"content\":\"a".to_vec();
    body.push(0xff);
    body.extend_from_slice(b"\"}}]}");
    let e = engine(local(false), vec![Ok(Reply { status: 200, body })]);
    assert_eq!(complete(&e, &req(), |_| false).await.unwrap(), "a\u{fffd}");
}

#[test]
fn content_of_reads_only_a_string_at_choices_0() {
    let v = js_json::parse(r#"{"choices":[{"message":{"content":"a"}},{"message":{"content":"b"}}]}"#).unwrap();
    assert_eq!(content_of(&v).as_deref(), Some("a"));
    assert_eq!(content_of(&JValue::Null), None);
    // core's optional chain indexes an object by its "0" key.
    let v = js_json::parse(r#"{"choices":{"0":{"message":{"content":"x"}}}}"#).unwrap();
    assert_eq!(content_of(&v).as_deref(), Some("x"));
    let v = js_json::parse(r#"{"choices":"abc"}"#).unwrap();
    assert_eq!(content_of(&v), None);
}

#[test]
fn the_brain_schema_goes_in_whole() {
    let mut r = req();
    r.schema = brain_json_schema();
    let body = constrained_payload(&r);
    assert_eq!(
        body.get("response_format").get("json_schema").get("schema"),
        &brain_json_schema()
    );
}

/// Council p26-1: the transcript's lone surrogates go out as `JSON.stringify` writes them (`\udxxx`), and a lone
/// escape in the reply is content, as `JSON.parse` reads it (it was "reply is not JSON" before).
#[tokio::test]
async fn lone_surrogates_go_out_escaped_and_come_back_as_content() {
    let high = js_json::wtf16::lone_char(0xd83d).unwrap();
    let low = js_json::wtf16::lone_char(0xdc00).unwrap();
    let mut r = req();
    r.messages[1].content = format!("QA cut {high}");
    let reply = Ok(Reply {
        status: 200,
        body: br#"{"choices":[{"message":{"content":"QA \udc00 reply"}}]}"#.to_vec(),
    });
    let e = engine(local(false), vec![reply]);
    assert_eq!(
        complete(&e, &r, |_| false).await.unwrap(),
        format!("QA {low} reply")
    );
    {
        let seen = e.seen.lock().unwrap();
        assert!(seen[0].1.contains(r#""content":"QA cut \ud83d""#), "{}", seen[0].1);
        assert!(!seen[0].1.contains(high));
    }
    // Text holding a character of the mapping's own range: refused, never a guessed reading.
    let reply = Ok(Reply {
        status: 200,
        body: "{\"choices\":[{\"message\":{\"content\":\"QA \u{10f800}\"}}]}".as_bytes().to_vec(),
    });
    let e = engine(local(false), vec![reply]);
    assert!(complete(&e, &req(), |_| false).await.is_err());
}
