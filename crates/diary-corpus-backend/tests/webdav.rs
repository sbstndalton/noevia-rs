//! Replays the recording of the frozen Python WebDAV backend (noevia-services#239's webdav.py)
//! against its stub in two dialects (tests/generate_webdav_fixtures.py): the port must send the
//! recorded requests and, fed the recorded replies, return the recorded results. The fixture is
//! `tests/fixtures/webdav.json`, or the file named by `DIARY_CORPUS_BACKEND_WEBDAV_FIXTURES`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use diary_corpus_backend::http::{HttpRequest, HttpResponse, Transport};
use diary_corpus_backend::webdav::{WebDavBackend, WebDavConfig};
use diary_corpus_backend::{CorpusBackend, Error, Put};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};

const HEADERS: [&str; 7] = [
    "host",
    "authorization",
    "accept-encoding",
    "if-match",
    "if-none-match",
    "content-type",
    "depth",
];

fn fixtures() -> Value {
    let path = std::env::var_os("DIARY_CORPUS_BACKEND_WEBDAV_FIXTURES")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/webdav.json")
        });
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

fn config(params: &Value) -> WebDavConfig {
    let s = |k: &str| {
        params
            .get(k)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    WebDavConfig {
        base_url: s("base_url"),
        username: s("username"),
        password: s("password"),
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
fn recorded_exchanges() {
    let f = fixtures();
    let cases = f["cases"].as_array().unwrap();
    assert!(cases.len() >= 15);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let replay = Replay::new();
        let sleeps: Arc<Mutex<Vec<f64>>> = Arc::default();
        let recorder = sleeps.clone();
        let backend = WebDavBackend::new(
            &config(&case["params"]),
            &replay,
            Box::new(move |s| recorder.lock().unwrap().push(s)),
        )
        .unwrap();
        assert_eq!(
            Value::Bool(backend.checks_first()),
            case["checks_first"],
            "{name}: checks_first"
        );
        assert_eq!(
            json!(backend.base_path()),
            case["base_path"],
            "{name}: base_path"
        );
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
            if name == "listing-semicolon" {
                // Named difference D10: Python's urlparse cuts `;b.md` off as params and lists `a`;
                // the port keeps the name. Everything else in the row is Python's.
                let mut want = step["expected"]["value"].clone();
                assert_eq!(want[0]["name"], "a", "{label}: the recorded Python listing");
                want[0]["name"] = json!("a;b.md");
                want[0]["path"] = json!("d/a;b.md");
                assert_eq!(got.unwrap(), want, "{label}");
            } else {
                check(&label, &step["expected"], got);
            }
            assert_eq!(replay.left(), 0, "{label}: recorded requests not sent");
            let slept: Vec<Value> = sleeps.lock().unwrap().iter().map(|s| json!(s)).collect();
            assert_eq!(Value::Array(slept), step["sleeps"], "{label}: sleeps");
        }
    }
}

#[test]
fn debug_output_redacts_credentials() {
    let cfg = WebDavConfig {
        base_url: "https://dav.qa.example.invalid/remote.php/dav/files/qa-user/".into(),
        username: "qa-user".into(),
        password: "qa-app-token-value".into(),
    };
    assert!(!format!("{cfg:?}").contains("qa-app-token-value"));
    let backend = WebDavBackend::new(&cfg, Nothing, Box::new(|_| {})).unwrap();
    assert!(!format!("{backend:?}").contains("qa-app-token-value"));
}

/// Never asked: construction only.
struct Nothing;

impl Transport for Nothing {
    fn send(&self, _: &HttpRequest, _: Option<usize>) -> Result<HttpResponse, Error> {
        panic!("no request expected")
    }
}

#[test]
fn space_address_rule() {
    assert!(diary_corpus_backend::webdav::space_address(
        "/dav/spaces/s1$p1/Diary/"
    ));
    assert!(!diary_corpus_backend::webdav::space_address(
        "/remote.php/dav/files/qa/"
    ));
}

/// A key whose dot segments leave the configured base is refused before any request (README D12).
#[test]
fn a_key_that_leaves_the_base_is_refused_without_a_request() {
    for base in [
        "https://dav.qa.example.invalid/remote.php/dav/files/qa-user/Diary/",
        "https://dav.qa.example.invalid/remote.php/dav/files/qa-user/x/../Diary/",
    ] {
        let cfg = WebDavConfig {
            base_url: base.into(),
            username: "qa-user".into(),
            password: "qa-app-token-value".into(),
        };
        let backend = WebDavBackend::new(&cfg, Nothing, Box::new(|_| {})).unwrap();
        for key in [
            "../other/file.md",
            "a/../../other/file.md",
            "../Diary-other/file.md",
            "../../../../etc/passwd",
            "..",
            // Refused outright, wherever they would lead: encoded dots and separators,
            // backslashes, control characters, empty segments.
            "%2e%2e/file.md",
            "a/%2E%2E/%2e%2e/file.md",
            "a%2fb.md",
            "a%2Fb.md",
            "a%5cb.md",
            "..\\other\\file.md",
            "a\\b.md",
            "a//file.md",
            "a/b//",
            "a/\u{0}b.md",
            "a/b\n.md",
        ] {
            let refused = |got: Result<(), Error>| match got {
                Err(Error::Value(message)) => {
                    assert!(
                        message.starts_with("corpus path escapes configured base: "),
                        "{message}"
                    );
                }
                other => panic!("{base} {key}: {other:?}"),
            };
            refused(backend.get(key).map(|_| ()));
            refused(backend.put(key, b"x", &Put::default()).map(|_| ()));
            refused(backend.exists(key).map(|_| ()));
            refused(backend.list_dir(key).map(|_| ()));
        }
    }
}
