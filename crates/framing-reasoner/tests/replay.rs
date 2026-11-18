//! Every row of tests/fixtures/framing-reasoner.v1.json, recorded from noevia-core's
//! framing-reasoner.cjs by tools/gen-fixtures.cjs, replayed through the port: for each completion
//! case the requests the fake engine saw (url, method, headers in order, the exact body bytes) and
//! the outcome; for each admission case the answer and the load-guard calls.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use framing_reasoner::*;
use js_json::{wtf16, JValue};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn fixture() -> JValue {
    let text = include_str!("fixtures/framing-reasoner.v1.json");
    wtf16::parse(text).expect("fixture parses")
}

fn arr(v: &JValue) -> &[JValue] {
    match v {
        JValue::Arr(items) => items,
        other => panic!("not an array: {other:?}"),
    }
}

fn s(v: &JValue) -> String {
    v.as_str().expect("a string").to_owned()
}

struct Chunks {
    left: VecDeque<Vec<u8>>,
    seen: Arc<Mutex<Seen>>,
}

impl Body for Chunks {
    async fn read(&mut self) -> Result<Option<Vec<u8>>, TransportError> {
        Ok(self.left.pop_front())
    }
    fn cancel(&mut self) {
        self.seen.lock().unwrap().cancelled_bodies += 1;
        self.left.clear();
    }
}

#[derive(Default)]
struct Seen {
    requests: Vec<Request>,
    cancelled_bodies: usize,
}

struct Fake {
    provider: JValue,
    replies: Mutex<VecDeque<JValue>>,
    seen: Arc<Mutex<Seen>>,
    pad: (String, String),
}

fn reply_text(r: &JValue, pad: &(String, String)) -> String {
    match r.get("padTo").as_num() {
        Some(n) => {
            let n = n as usize - pad.0.len() - pad.1.len();
            format!("{}{}{}", pad.0, "a".repeat(n), pad.1)
        }
        None => s(r.get("text")),
    }
}

impl CompletionDeps for Fake {
    type Body = Chunks;
    fn provider(&self) -> JValue {
        self.provider.clone()
    }
    fn headers(&self, provider: &JValue, mut base: Vec<(String, String)>) -> Vec<(String, String)> {
        if let Some(key) = provider.get("qaKey").as_str() {
            base.push(("Authorization".into(), format!("Bearer {key}")));
        }
        base
    }
    async fn fetch(
        &self,
        req: Request,
        _cancel: Cancel,
    ) -> Result<Response<Chunks>, TransportError> {
        self.seen.lock().unwrap().requests.push(req);
        let r = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("scripted reply");
        if r.get("transport") == &JValue::Bool(true) {
            return Err(TransportError {
                detail: "QA engine down".into(),
            });
        }
        let bytes = reply_text(&r, &self.pad).into_bytes();
        Ok(Response {
            status: r.get("status").as_num().expect("status") as u16,
            body: Chunks {
                left: bytes.chunks(64 * 1024).map(<[u8]>::to_vec).collect(),
                seen: self.seen.clone(),
            },
        })
    }
}

fn kind(e: &CompletionError) -> &'static str {
    match e {
        CompletionError::NoEngine => "no_engine",
        CompletionError::Status(_) => "status",
        CompletionError::Transport(_) => "transport",
        CompletionError::TooLarge => "too_large",
        CompletionError::InvalidJson => "invalid_json",
        CompletionError::Unsupported => "unsupported",
        CompletionError::NoContent => "no_content",
        CompletionError::Cancelled => "cancelled",
        CompletionError::Deadline => "deadline",
    }
}

#[test]
fn sources_match_the_recorded_node_files() {
    let f = fixture();
    for (name, sha) in SOURCES {
        assert_eq!(f.get("sources").get(name).as_str(), Some(sha), "{name}");
    }
    assert_eq!(f.get("cap").as_num(), Some(MAX_REPLY_BYTES as f64));
    assert_eq!(
        f.get("maxOutputTokens").as_num(),
        Some(f64::from(MAX_OUTPUT_TOKENS))
    );
}

#[tokio::test]
async fn completion_cases_replay_byte_for_byte() {
    let f = fixture();
    let pad = (s(f.get("padHead")), s(f.get("padTail")));
    let cases = arr(f.get("completion"));
    assert!(cases.len() >= 30);
    for c in cases {
        let name = s(c.get("name"));
        let seen = Arc::new(Mutex::new(Seen::default()));
        let fake = Fake {
            provider: c.get("provider").clone(),
            replies: Mutex::new(arr(c.get("replies")).iter().cloned().collect()),
            seen: seen.clone(),
            pad: pad.clone(),
        };
        let engine = EngineCompletion::new(fake);
        let out = engine
            .complete(
                &s(c.get("model")),
                c.get("messages"),
                c.get("schema"),
                &Cancel::new(),
                None,
            )
            .await;
        assert!(
            engine.deps().replies.lock().unwrap().is_empty(),
            "{name}: replies left unread"
        );

        let seen = seen.lock().unwrap();
        let want = arr(c.get("requests"));
        assert_eq!(seen.requests.len(), want.len(), "{name}: request count");
        for (i, (got, w)) in seen.requests.iter().zip(want).enumerate() {
            assert_eq!(got.url, s(w.get("url")), "{name}#{i}: url");
            assert_eq!(got.method, s(w.get("method")), "{name}#{i}: method");
            let headers: Vec<(String, String)> = arr(w.get("headers"))
                .iter()
                .map(|h| (s(&arr(h)[0]), s(&arr(h)[1])))
                .collect();
            assert_eq!(got.headers, headers, "{name}#{i}: headers");
            assert_eq!(
                got.body.as_deref(),
                Some(s(w.get("body")).as_str()),
                "{name}#{i}: body bytes"
            );
            assert_eq!(got.timeout_ms, None);
        }
        // D4: a non-2xx reply's body and an oversize one are cancelled, nothing else.
        let cap = f.get("cap").as_num().unwrap();
        let stopped = arr(c.get("replies"))
            .iter()
            .filter(|r| match r.get("status").as_num() {
                Some(st) => !(200.0..300.0).contains(&st) || r.get("padTo").as_num() > Some(cap),
                None => false,
            })
            .count();
        assert_eq!(seen.cancelled_bodies, stopped, "{name}: cancelled bodies");

        let o = c.get("outcome");
        match (o.get("ok").as_bool(), &out) {
            (Some(true), Ok(content)) => match o.get("content") {
                JValue::Str(want) => assert_eq!(content, want, "{name}: content"),
                other => assert_eq!(
                    Some(wtf16::len(content) as f64),
                    other.get("len").as_num(),
                    "{name}: content length"
                ),
            },
            (Some(false), Err(e)) => {
                assert_eq!(kind(e), s(o.get("kind")), "{name}: error kind");
                assert_eq!(
                    e.status().map(f64::from),
                    o.get("status").as_num(),
                    "{name}: status"
                );
            }
            _ => panic!("{name}: outcome {out:?}, recorded {o:?}"),
        }
    }
}

#[tokio::test]
async fn admission_cases_replay() {
    let f = fixture();
    let cases = arr(f.get("admit"));
    assert_eq!(cases.len(), 11);
    for c in cases {
        let name = s(c.get("name"));
        let input = c.get("input");
        let keep: Option<Vec<String>> = match input.get("keep") {
            JValue::Undefined => Some(Vec::new()),
            JValue::Arr(items) => Some(items.iter().map(s).collect()),
            _ => None,
        };
        let calls = Arc::new(Mutex::new(Vec::<String>::new()));
        let guard = s(c.get("guard"));
        let seen = calls.clone();
        let answer = match guard.as_str() {
            "allow" => Ok(false),
            "refuse" => Ok(true),
            _ => Err(()),
        };
        let g = (guard != "none").then_some(move |m: String| {
            seen.lock().unwrap().push(m);
            async move { answer }
        });
        let got = admit_reasoner(
            &s(input.get("model")),
            input.get("answerModel").as_str(),
            input.get("answerIsLocal") == &JValue::Bool(true),
            keep.as_deref(),
            g,
        )
        .await;
        let want = match c.get("result") {
            JValue::Null => None,
            v => Some(s(v)),
        };
        assert_eq!(got.map(|r| r.as_str().to_owned()), want, "{name}: result");
        let want_calls: Vec<String> = arr(c.get("guardCalls")).iter().map(s).collect();
        assert_eq!(*calls.lock().unwrap(), want_calls, "{name}: guard calls");
    }
}

// ── D1: the caller's cancel and deadline (not in the Node recording) ────────────────────────

struct Hang {
    saw_cancel: Arc<Mutex<Option<Cancel>>>,
}

impl CompletionDeps for Hang {
    type Body = Chunks;
    fn provider(&self) -> JValue {
        JValue::obj([("baseUrl", "http://qa-engine:8080".into())])
    }
    fn headers(&self, _: &JValue, base: Vec<(String, String)>) -> Vec<(String, String)> {
        base
    }
    async fn fetch(
        &self,
        _req: Request,
        cancel: Cancel,
    ) -> Result<Response<Chunks>, TransportError> {
        *self.saw_cancel.lock().unwrap() = Some(cancel.clone());
        cancel.cancelled().await;
        Err(TransportError {
            detail: "aborted".into(),
        })
    }
}

#[tokio::test]
async fn deadline_stops_the_request() {
    let saw = Arc::new(Mutex::new(None));
    let engine = EngineCompletion::new(Hang {
        saw_cancel: saw.clone(),
    });
    let out = engine
        .complete(
            "qa-r",
            &JValue::Arr(Vec::new()),
            &JValue::obj([("type", "object".into())]),
            &Cancel::new(),
            Some(Duration::from_millis(30)),
        )
        .await;
    assert_eq!(out, Err(CompletionError::Deadline));
    assert!(saw.lock().unwrap().as_ref().unwrap().is_cancelled());
}

#[tokio::test]
async fn caller_cancel_stops_the_request() {
    let saw = Arc::new(Mutex::new(None));
    let engine = EngineCompletion::new(Hang {
        saw_cancel: saw.clone(),
    });
    let cancel = Cancel::new();
    let later = cancel.clone();
    let (messages, schema) = (JValue::Arr(Vec::new()), JValue::Null);
    let (out, ()) = tokio::join!(
        engine.complete("qa-r", &messages, &schema, &cancel, None),
        async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            later.cancel();
        }
    );
    assert_eq!(out, Err(CompletionError::Cancelled));
    assert!(saw.lock().unwrap().as_ref().unwrap().is_cancelled());
}

#[tokio::test]
async fn already_cancelled_sends_nothing() {
    let saw = Arc::new(Mutex::new(None));
    let engine = EngineCompletion::new(Hang {
        saw_cancel: saw.clone(),
    });
    let cancel = Cancel::new();
    cancel.cancel();
    let out = engine
        .complete(
            "qa-r",
            &JValue::Arr(Vec::new()),
            &JValue::Null,
            &cancel,
            None,
        )
        .await;
    assert_eq!(out, Err(CompletionError::Cancelled));
    assert!(saw.lock().unwrap().is_none());
}

#[test]
fn url_and_switch() {
    assert_eq!(SWITCH, "NOEVIA_RUST_REASONER_COMPLETION");
    assert_eq!(
        completions_url("http://e/v1//"),
        "http://e/v1/chat/completions"
    );
    assert_eq!(
        completions_url("http://e/v1/v1"),
        "http://e/v1/v1/chat/completions"
    );
    assert_eq!(completions_url("http://e"), "http://e/v1/chat/completions");
}

// ── D1: a settled rejection never issues its retry past a stop ──────────────────────────────

/// A json-schema engine whose every reply is a ready 400. The first fetch blocks the thread
/// for `block` (a rejection that settles without yielding) and fires `fire` if given.
struct Reject {
    sent: Arc<Mutex<usize>>,
    block: Duration,
    fire: Option<Cancel>,
}

impl CompletionDeps for Reject {
    type Body = Chunks;
    fn provider(&self) -> JValue {
        JValue::obj([
            ("baseUrl", "http://qa-engine:8080".into()),
            (
                "capabilities",
                JValue::obj([("jsonSchemaParam", JValue::Bool(true))]),
            ),
        ])
    }
    fn headers(&self, _: &JValue, base: Vec<(String, String)>) -> Vec<(String, String)> {
        base
    }
    async fn fetch(
        &self,
        _req: Request,
        _cancel: Cancel,
    ) -> Result<Response<Chunks>, TransportError> {
        *self.sent.lock().unwrap() += 1;
        std::thread::sleep(self.block);
        if let Some(c) = &self.fire {
            c.cancel();
        }
        Ok(Response {
            status: 400,
            body: Chunks {
                left: VecDeque::new(),
                seen: Arc::new(Mutex::new(Seen::default())),
            },
        })
    }
}

async fn rejected(
    block: Duration,
    fire: Option<Cancel>,
    cancel: &Cancel,
    deadline: Option<Duration>,
) -> (Result<String, CompletionError>, usize) {
    let sent = Arc::new(Mutex::new(0));
    let engine = EngineCompletion::new(Reject {
        sent: sent.clone(),
        block,
        fire,
    });
    let (messages, schema) = (
        JValue::Arr(Vec::new()),
        JValue::obj([("type", "object".into())]),
    );
    let out = engine
        .complete("qa-r", &messages, &schema, cancel, deadline)
        .await;
    let n = *sent.lock().unwrap();
    (out, n)
}

#[tokio::test]
async fn expired_deadline_wins_over_ready_work() {
    let (out, sent) = rejected(Duration::ZERO, None, &Cancel::new(), Some(Duration::ZERO)).await;
    assert_eq!(out, Err(CompletionError::Deadline));
    assert_eq!(sent, 0);
}

#[tokio::test]
async fn no_retry_after_the_deadline() {
    let (out, sent) = rejected(
        Duration::from_millis(40),
        None,
        &Cancel::new(),
        Some(Duration::from_millis(20)),
    )
    .await;
    assert_eq!(out, Err(CompletionError::Deadline));
    assert_eq!(sent, 1);
}

#[tokio::test]
async fn no_retry_after_a_cancel() {
    let cancel = Cancel::new();
    let (out, sent) = rejected(Duration::ZERO, Some(cancel.clone()), &cancel, None).await;
    assert_eq!(out, Err(CompletionError::Cancelled));
    assert_eq!(sent, 1);
}

#[tokio::test]
async fn retry_within_the_deadline_still_runs() {
    let (out, sent) = rejected(
        Duration::ZERO,
        None,
        &Cancel::new(),
        Some(Duration::from_secs(30)),
    )
    .await;
    // Both attempts are 400: the retry ran and its rejection is the answer.
    assert_eq!(out, Err(CompletionError::Status(400)));
    assert_eq!(sent, 2);
}

#[tokio::test]
async fn unrepresentable_deadline_is_no_deadline() {
    // `Duration::MAX` overflows the clock (sbstndalton/noevia#3054): no panic, no deadline, and
    // the call runs to its answer (both attempts, as with no deadline at all).
    let (out, sent) = rejected(Duration::ZERO, None, &Cancel::new(), Some(Duration::MAX)).await;
    assert_eq!(out, Err(CompletionError::Status(400)));
    assert_eq!(sent, 2);
}

#[tokio::test]
async fn redirect_from_the_transport_is_a_status_error() {
    // The transport must refuse redirects (sbstndalton/noevia#3036); a 3xx it hands back is
    // answered as an error, never followed and never retried.
    let f = fixture();
    let c = arr(f.get("completion"))
        .iter()
        .find(|c| c.get("name").as_str() == Some("redirect_status_error"))
        .expect("recorded 302 case");
    assert_eq!(arr(c.get("requests")).len(), 1);
    assert_eq!(c.get("outcome").get("status").as_num(), Some(302.0));
}
