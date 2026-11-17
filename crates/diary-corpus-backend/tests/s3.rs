//! Replays the recording of the frozen Python S3 backend against its stub
//! (tests/generate_s3_fixtures.py): the port must send the recorded requests (method, raw path,
//! decoded query in order, the headers that matter, body digest) and, fed the recorded replies,
//! return the recorded results. The fixture is `tests/fixtures/s3.json`, or the file named by
//! `DIARY_CORPUS_BACKEND_S3_FIXTURES` (CI records a fresh one first).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use diary_corpus_backend::http::{HttpRequest, HttpResponse, Transport};
use diary_corpus_backend::s3::{Hooks, S3Backend, S3Config};
use diary_corpus_backend::{CorpusBackend, Error, Put};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

const HEADERS: [&str; 9] = [
    "host",
    "authorization",
    "x-amz-content-sha256",
    "x-amz-date",
    "x-amz-security-token",
    "if-match",
    "if-none-match",
    "content-type",
    "accept-encoding",
];

fn fixtures() -> Value {
    let path = std::env::var_os("DIARY_CORPUS_BACKEND_S3_FIXTURES")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/s3.json"));
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("fixture {}: {e}", path.display()));
    serde_json::from_str(&text).expect("fixture json")
}

/// Hands out the recorded replies in order and checks each request against its recording.
struct Replay {
    label: RefCell<String>,
    expected: RefCell<VecDeque<Value>>,
}

impl Replay {
    fn new() -> Self {
        Self {
            label: RefCell::new(String::new()),
            expected: RefCell::new(VecDeque::new()),
        }
    }

    fn load(&self, label: String, requests: &Value) {
        *self.label.borrow_mut() = label;
        *self.expected.borrow_mut() = requests.as_array().unwrap().iter().cloned().collect();
    }

    fn left(&self) -> usize {
        self.expected.borrow().len()
    }
}

impl Transport for &Replay {
    fn send(
        &self,
        request: &HttpRequest,
        _read_limit: Option<usize>,
    ) -> Result<HttpResponse, Error> {
        let label = self.label.borrow().clone();
        let want = self
            .expected
            .borrow_mut()
            .pop_front()
            .unwrap_or_else(|| panic!("{label}: unrecorded request {request:?}"));
        assert_eq!(
            request.method,
            want["method"].as_str().unwrap(),
            "{label}: method"
        );
        assert_eq!(
            request.path,
            want["path"].as_str().unwrap(),
            "{label}: path"
        );
        let query: Vec<Value> = request.query.iter().map(|(k, v)| json!([k, v])).collect();
        assert_eq!(
            Value::Array(query),
            want["query"],
            "{label}: query of {}",
            request.path
        );
        for name in HEADERS {
            assert_eq!(
                request.header(name),
                want["headers"].get(name).and_then(Value::as_str),
                "{label}: header {name}"
            );
        }
        assert_eq!(
            request.body.len() as u64,
            want["body_len"].as_u64().unwrap(),
            "{label}: body length"
        );
        let digest: String = Sha256::digest(&request.body)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(
            digest,
            want["body_sha256"].as_str().unwrap(),
            "{label}: body"
        );
        let reply = &want["response"];
        Ok(HttpResponse {
            status: reply["status"].as_u64().unwrap() as u16,
            headers: reply["headers"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
                .collect(),
            body: STANDARD.decode(reply["b64"].as_str().unwrap()).unwrap(),
        })
    }
}

/// Never asked: the endpoint cases only construct.
struct Nothing;

impl Transport for Nothing {
    fn send(&self, _: &HttpRequest, _: Option<usize>) -> Result<HttpResponse, Error> {
        panic!("no request expected")
    }
}

fn config(params: &Value) -> S3Config {
    let s = |k: &str| {
        params
            .get(k)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    S3Config {
        endpoint_url: s("endpoint_url"),
        bucket: s("bucket"),
        access_key: s("access_key"),
        secret_key: s("secret_key"),
        region: params
            .get("region")
            .and_then(Value::as_str)
            .unwrap_or("us-east-1")
            .to_owned(),
        prefix: s("prefix"),
        session_token: s("session_token"),
    }
}

fn hooks(amz_date: &str, counter: Arc<AtomicU64>, sleeps: Arc<Mutex<Vec<f64>>>) -> Hooks {
    let amz_date = amz_date.to_owned();
    Hooks {
        amz_date: Box::new(move || amz_date.clone()),
        probe_id: Box::new(move || format!("{:032x}", counter.fetch_add(1, Ordering::SeqCst) + 1)),
        sleep: Box::new(move |s| sleeps.lock().unwrap().push(s)),
    }
}

fn check(label: &str, expected: &Value, got: Result<Value, Error>) {
    match (expected.get("value"), expected.get("error"), got) {
        (Some(want), None, Ok(value)) => assert_eq!(value, *want, "{label}: value"),
        (None, Some(want), Err(err)) => {
            assert_eq!(
                err.py_type(),
                want["type"].as_str().unwrap(),
                "{label}: error {err:?} vs {want}"
            );
            match &err {
                Error::Http { status } => assert_eq!(
                    Some(u64::from(*status)),
                    want["status"].as_u64(),
                    "{label}: status"
                ),
                Error::Xml(_) => {}
                other => assert_eq!(
                    other.message(),
                    want["message"].as_str(),
                    "{label}: message"
                ),
            }
        }
        (_, _, got) => panic!("{label}: expected {expected}, got {got:?}"),
    }
}

#[test]
fn endpoints() {
    let f = fixtures();
    let amz = f["amz_date"].as_str().unwrap().to_owned();
    for case in f["endpoints"].as_array().unwrap() {
        let params = &case["params"];
        let label = format!("endpoint {}", params["endpoint_url"]);
        let got = S3Backend::new(&config(params), Nothing, hooks(&amz, Arc::default(), Arc::default())).map(|b| {
            let e = b.endpoint();
            json!({"scheme": e.scheme, "host": e.host, "base": e.base, "bucket": b.bucket(), "prefix": b.prefix(), "region": b.region()})
        });
        check(&label, &case["expected"], got);
    }
}

#[test]
fn recorded_exchanges() {
    let f = fixtures();
    let amz = f["amz_date"].as_str().unwrap().to_owned();
    let cases = f["cases"].as_array().unwrap();
    assert!(cases.len() >= 25);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let replay = Replay::new();
        let sleeps: Arc<Mutex<Vec<f64>>> = Arc::default();
        let backend = S3Backend::new(
            &config(&case["params"]),
            &replay,
            hooks(&amz, Arc::default(), sleeps.clone()),
        )
        .unwrap();
        for (i, step) in case["steps"].as_array().unwrap().iter().enumerate() {
            let op = step["op"].as_str().unwrap();
            let label = format!("{name}/{i}:{op}");
            replay.load(label.clone(), &step["requests"]);
            sleeps.lock().unwrap().clear();
            let path = step["path"].as_str().unwrap();
            let got: Result<Value, Error> = match op {
                "put" => {
                    let put = Put {
                        if_match: step
                            .get("if_match")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        if_none_match: step
                            .get("if_none_match")
                            .and_then(Value::as_str)
                            .unwrap_or("*")
                            .to_owned(),
                        max_retries: step
                            .get("max_retries")
                            .and_then(Value::as_u64)
                            .map_or(5, |n| n as u32),
                    };
                    let data = STANDARD.decode(step["b64"].as_str().unwrap()).unwrap();
                    backend
                        .put(path, &data, &put)
                        .map(|o| json!({"ok": o.ok, "version": o.version, "status": o.status}))
                }
                "get" | "get_bounded" => {
                    let read = if op == "get" {
                        backend.get(path)
                    } else {
                        backend.get_bounded(path, step["limit"].as_i64().unwrap())
                    };
                    read.map(|r| match r {
                        None => json!({"b64": null, "version": null}),
                        Some((d, v)) => json!({"b64": STANDARD.encode(d), "version": v}),
                    })
                }
                "get_text" => backend.get_text(path).map(|r| match r {
                    None => json!({"text": null, "version": null}),
                    Some((t, v)) => json!({"text": t, "version": v}),
                }),
                "exists" => backend.exists(path).map(Value::Bool),
                "list_dir" => backend
                    .list_dir(path)
                    .map(|e| serde_json::to_value(e).unwrap()),
                other => panic!("{label}: {other}"),
            };
            check(&label, &step["expected"], got);
            assert_eq!(replay.left(), 0, "{label}: recorded requests not sent");
            let slept: Vec<Value> = sleeps.lock().unwrap().iter().map(|s| json!(s)).collect();
            assert_eq!(Value::Array(slept), step["sleeps"], "{label}: sleeps");
        }
    }
}

#[test]
fn debug_output_redacts_credentials() {
    let cfg = S3Config {
        endpoint_url: "https://s3.qa.example.invalid".into(),
        bucket: "qa".into(),
        access_key: "QAKEY".into(),
        secret_key: "qa-secret-value".into(),
        ..S3Config::default()
    };
    let text = format!("{cfg:?}");
    assert!(
        !text.contains("qa-secret-value") && !text.contains("QAKEY"),
        "{text}"
    );
    let backend = S3Backend::new(
        &cfg,
        Nothing,
        hooks("20261114T120000Z", Arc::default(), Arc::default()),
    )
    .unwrap();
    let text = format!("{backend:?}");
    assert!(!text.contains("qa-secret-value"), "{text}");
}

#[test]
fn request_debug_redacts_credentials() {
    let request = HttpRequest {
        method: "GET".into(),
        path: "/qa/".into(),
        query: Vec::new(),
        headers: vec![
            (
                "authorization".into(),
                "AWS4-HMAC-SHA256 Credential=QAKEY/x, Signature=abc".into(),
            ),
            ("x-amz-security-token".into(), "qa-session-token".into()),
            ("host".into(), "s3.qa.example.invalid".into()),
        ],
        body: Vec::new(),
    };
    let text = format!("{request:?}");
    assert!(
        !text.contains("QAKEY") && !text.contains("qa-session-token"),
        "{text}"
    );
    assert!(text.contains("s3.qa.example.invalid"), "{text}");
}
