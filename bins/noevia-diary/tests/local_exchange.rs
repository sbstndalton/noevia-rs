//! POST /api/local-exchange served by the main process (front.rs, with
//! DIARY_RUST_LOCAL_EXCHANGE=on and the embedding owner) against the exchanges recorded from the
//! frozen Python route (tests/local-exchange-fixtures.json, from
//! tests/generate_local_exchange_fixtures.py), one run per recorded base configuration. The stub
//! engine replays Python's recorded replies by request, so a request Rust sends differently finds
//! no reply and fails the case. Per case: the status, the JSON reply, the text of a reply that is
//! no JSON, or the stream's events (exchange ids masked), the chat requests, and that no
//! embedding was asked for. A case recorded `native: false` must reach the child instead, with
//! nothing sent to the engine. Synthetic data only.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use axum::body::Body;
use axum::http::{Request, Response};
use noevia_diary::front::{self, Front};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

const FIXTURE: &str = include_str!("local-exchange-fixtures.json");
const CTL: &str = "synthetic-control-token";
const SECRET: &str = "synthetic-parent-secret";
/// What the stub child answers: a request that reached it was not served here.
const CHILD: u16 = 207;

#[derive(Default)]
struct Stub {
    /// The recorded chat calls: (request, status, reply, stream, used).
    recorded: Vec<(Value, u16, String, bool, bool)>,
    /// The chat requests received since the last take.
    seen: Vec<Value>,
    embeddings: usize,
}

async fn stub_engine(stub: Arc<Mutex<Stub>>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = axum::Router::new().fallback(move |req: Request<Body>| {
        let stub = stub.clone();
        async move {
            let path = req.uri().path().to_owned();
            let bytes = axum::body::to_bytes(req.into_body(), 1 << 24)
                .await
                .unwrap_or_default();
            let json_reply = |status: u16, v: Value| {
                Response::builder()
                    .status(status)
                    .header("content-type", "application/json")
                    .body(Body::from(v.to_string()))
                    .unwrap()
            };
            if path.ends_with("/models") {
                return json_reply(
                    200,
                    json!({"data": [{"id": "qa-chat"}, {"id": "qa-aux"},
                        {"id": "qa-embed", "status": {"value": "loaded", "args": ["--embedding"]}}]}),
                );
            }
            let payload: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            let mut s = stub.lock().unwrap();
            if path.ends_with("/embeddings") {
                s.embeddings += 1;
                return json_reply(500, json!({"error": "a local exchange embeds nothing"}));
            }
            s.seen.push(payload.clone());
            let found = s
                .recorded
                .iter_mut()
                .find(|(request, _, _, _, used)| !*used && *request == payload);
            match found {
                Some((_, status, reply, stream, used)) => {
                    *used = true;
                    Response::builder()
                        .status(*status)
                        .header(
                            "content-type",
                            if *stream {
                                "text/event-stream"
                            } else {
                                "application/json"
                            },
                        )
                        .body(Body::from(reply.clone()))
                        .unwrap()
                }
                None => json_reply(599, json!({"error": "no recorded reply for this request"})),
            }
        }
    });
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/v1")
}

/// A stub child: it answers 207 and counts what reached it.
async fn stub_child(reached: Arc<Mutex<Vec<usize>>>) -> u16 {
    let router = axum::Router::new().fallback(move |req: Request<Body>| {
        let reached = reached.clone();
        async move {
            let bytes = axum::body::to_bytes(req.into_body(), 1 << 26)
                .await
                .unwrap_or_default();
            reached.lock().unwrap().push(bytes.len());
            Response::builder()
                .status(CHILD)
                .body(Body::from("child"))
                .unwrap()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, router).await });
    port
}

/// The recorder's masking: each exchange id, in order of appearance, becomes XID-n.
struct Mask {
    re: regex::Regex,
    uid: String,
    ids: HashMap<String, String>,
}

impl Mask {
    fn new(uid: &str) -> Self {
        Mask {
            re: regex::Regex::new(
                r"[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}",
            )
            .unwrap(),
            uid: uid.to_string(),
            ids: HashMap::new(),
        }
    }

    fn text(&mut self, text: &str) -> String {
        let mut out = String::new();
        let mut at = 0;
        for m in self.re.find_iter(text) {
            out.push_str(&text[at..m.start()]);
            let id = m.as_str();
            if id == self.uid {
                out.push_str(id);
            } else {
                let n = self.ids.len() + 1;
                let masked = self
                    .ids
                    .entry(id.to_string())
                    .or_insert_with(|| format!("XID-{n}"));
                out.push_str(masked);
            }
            at = m.end();
        }
        out.push_str(&text[at..]);
        out
    }

    /// Masked in the order Python's `json.dumps` writes the reply (the recorder masks that text):
    /// the result's keys in insertion order, `xid` before `files`.
    fn value(&mut self, v: &Value) -> Value {
        let mut v = v.clone();
        if let Some(xid) = v.get("xid").and_then(Value::as_str).map(str::to_owned) {
            let masked = self.text(&xid);
            v["xid"] = json!(masked);
        }
        serde_json::from_str(&self.text(&v.to_string())).unwrap()
    }
}

/// The request a case's rule stands for, as the recorder's `expand`.
fn expand(request: &Value) -> Vec<u8> {
    if let Some(raw) = request.get("$raw") {
        return raw.as_str().unwrap().as_bytes().to_vec();
    }
    let mut request = request.as_object().unwrap().clone();
    if let Some(spec) = request.remove("$files") {
        let (count, bytes) = (
            spec["count"].as_u64().unwrap(),
            usize::try_from(spec["bytes"].as_u64().unwrap()).unwrap(),
        );
        let files: serde_json::Map<String, Value> = (0..count)
            .map(|i| (format!("QA big/f{i:03}.md"), json!("q".repeat(bytes))))
            .collect();
        request.insert("files".into(), Value::Object(files));
    }
    if let Some(chars) = request.remove("$message_chars") {
        let chars = usize::try_from(chars.as_u64().unwrap()).unwrap();
        request.insert("message".into(), json!("q".repeat(chars)));
    }
    serde_json::to_vec(&Value::Object(request)).unwrap()
}

struct Served {
    front: Arc<Front>,
    public: std::net::SocketAddr,
    stub: Arc<Mutex<Stub>>,
    reached: Arc<Mutex<Vec<usize>>>,
    _dirs: (tempfile::TempDir, tempfile::TempDir),
}

/// A main process over one recorded base configuration; `switch`: DIARY_RUST_LOCAL_EXCHANGE=on.
async fn served(fixture: &Value, run: &Value, switch: bool, writers: Value) -> Served {
    let token = fixture["token"].as_str().unwrap().to_string();
    let dir = tempfile::tempdir().unwrap();
    let stub = Arc::new(Mutex::new(Stub::default()));
    for case in run["cases"].as_array().unwrap() {
        for call in case["chat"].as_array().unwrap() {
            stub.lock().unwrap().recorded.push((
                call["request"].clone(),
                u16::try_from(call["status"].as_u64().unwrap()).unwrap(),
                call["reply"].as_str().unwrap().to_string(),
                call["stream"].as_bool().unwrap(),
                false,
            ));
        }
    }
    let engine = stub_engine(stub.clone()).await;

    // This process's reading of the recorded config.yaml: the settings Python's state used.
    let config_dir = tempfile::tempdir().unwrap();
    let yaml = run["config_yaml"]
        .as_str()
        .unwrap()
        .replace("STUB", &engine)
        .replace("SCRATCH", dir.path().to_str().unwrap());
    let yaml_path = config_dir.path().join("config.yaml");
    std::fs::write(&yaml_path, yaml).unwrap();
    let loaded = diary_operator::config::load(
        Some(yaml_path.as_path()),
        config_dir.path(),
        &std::collections::BTreeMap::new(),
    )
    .unwrap();
    let mut settings = diary_operator::server_config::exchange_settings(&loaded.data).unwrap();
    for key in ["db_path", "embedding_state_path"] {
        if let Some(r) = settings.cfg["retrieval"].as_object_mut() {
            r.insert(key.into(), json!(""));
        }
    }
    let recorded = &fixture["settings"];
    assert_eq!(settings.cfg, recorded["cfg"]);
    assert_eq!(
        settings.max_answer_tokens,
        recorded["max_answer_tokens"].as_i64().unwrap()
    );
    let setup = noevia_diary::exchange::Setup {
        settings,
        system_prompt: noevia_diary::exchange::Prompt::Text(
            recorded["system_prompt"].as_str().unwrap().to_string(),
        ),
        templates: recorded["templates"].as_object().unwrap().clone(),
    };

    let reached = Arc::new(Mutex::new(Vec::new()));
    let f = Arc::new(
        Front::new(CTL.into(), SECRET.into(), stub_child(reached.clone()).await)
            .with_write_wait(std::time::Duration::from_secs(10)),
    );
    if switch {
        f.set_local_exchange_setup(setup);
    }
    let public = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let control = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (public_addr, control_addr) = (public.local_addr().unwrap(), control.local_addr().unwrap());
    tokio::spawn(front::serve_with(public, f.clone(), front::public));
    tokio::spawn(front::serve_with(control, f.clone(), front::control));
    let config = json!({
        "native_writers": writers, "native_routes": [],
        "port": 0, "control_token": CTL, "forward_secret": SECRET, "auth_token": token, "tenant_key": "",
        "data_root": dir.path().to_str().unwrap(), "legacy_user_id": "",
        "corpus": run["corpus"],
        "llm": {"main": {"base_url": engine, "chat_model": "qa-chat", "setting_key": "LLM_CHAT_MODEL",
                          "fallback_setting_key": "LLM_CHAT_FALLBACK_MODEL"},
                "aux": {"base_url": engine, "chat_model": "qa-aux", "setting_key": "LLM_AUX_MODEL",
                         "fallback_setting_key": "LLM_AUX_FALLBACK_MODEL"},
                "aux_prefers_main": true, "configured": "qa-chat"},
        "corpus_write_impl": "rust",
    });
    let r = reqwest::Client::new()
        .post(format!("http://{control_addr}/internal/child/config"))
        .header("x-noevia-diary-control", CTL)
        .body(config.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let target = &fixture["embedding_target"];
    let embedder = diary_answer::embedder::HttpEmbedder::fixed(
        diary_answer::model::Config {
            base_url: engine.clone(),
            timeout_s: 20.0,
            max_retries: 1,
            ..diary_answer::model::Config::default()
        },
        diary_retrieval::Target::new(
            target["base_url"].as_str(),
            target["model"].as_str().unwrap(),
            target["profile"].as_str().unwrap(),
        ),
        tokio::runtime::Handle::current(),
    );
    assert!(f
        .app()
        .unwrap()
        .save_embedder
        .set(Arc::new(embedder))
        .is_ok());
    Served {
        front: f,
        public: public_addr,
        stub,
        reached,
        _dirs: (dir, config_dir),
    }
}

/// One request as a case's headers rule says (`auth`: false or another token; `uid`).
async fn send(
    s: &Served,
    fixture: &Value,
    rule: &Value,
    body: Vec<u8>,
    content_type: Option<&str>,
) -> (u16, String) {
    let mut req = reqwest::Client::new()
        .post(format!("http://{}/api/local-exchange", s.public))
        .body(body);
    if let Some(kind) = content_type {
        req = req.header("content-type", kind);
    }
    match rule.get("auth") {
        None | Some(Value::Bool(true)) => {
            req = req.header(
                "authorization",
                format!("Bearer {}", fixture["token"].as_str().unwrap()),
            );
        }
        Some(Value::String(other)) => req = req.header("authorization", format!("Bearer {other}")),
        Some(_) => {}
    }
    let uid = rule
        .get("uid")
        .and_then(Value::as_str)
        .unwrap_or_else(|| fixture["uid"].as_str().unwrap());
    if !uid.is_empty() {
        req = req.header("x-cowork-user-id", uid);
    }
    let resp = req.send().await.unwrap();
    let status = resp.status().as_u16();
    (status, resp.text().await.unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_exchanges_answer_as_the_python_route() {
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    let uid = fixture["uid"].as_str().unwrap().to_string();
    for run in fixture["runs"].as_array().unwrap() {
        let layout = run["layout"].as_str().unwrap();
        let s = served(&fixture, run, true, json!([uid])).await;
        let mut mask = Mask::new(&uid);
        let mut native = 0;
        for case in run["cases"].as_array().unwrap() {
            let name = format!("{layout}/{}", case["case"].as_str().unwrap());
            {
                let mut stub = s.stub.lock().unwrap();
                stub.seen.clear();
                stub.embeddings = 0;
            }
            s.reached.lock().unwrap().clear();
            // The bytes Python was sent when they are recorded: they keep the order of `files`.
            let body = match case["sent"].as_str() {
                Some(sent) => sent.as_bytes().to_vec(),
                None => expand(&case["request"]),
            };
            let sent = body.len();
            let (status, text) = send(
                &s,
                &fixture,
                &case["headers"],
                body,
                Some("application/json"),
            )
            .await;
            if !case["native"].as_bool().unwrap() {
                // The child's: it got the same bytes, and nothing reached the engine.
                assert_eq!(status, CHILD, "{name}: {text}");
                assert_eq!(*s.reached.lock().unwrap(), vec![sent], "{name}");
                assert!(s.stub.lock().unwrap().seen.is_empty(), "{name}");
                continue;
            }
            native += 1;
            let expected: Vec<Value> = case["chat"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| c["request"].clone())
                .collect();
            if u64::from(status) != case["status"].as_u64().unwrap() {
                // The usual cause: a chat request that differs from Python's (no recorded reply).
                let seen = Value::Array(s.stub.lock().unwrap().seen.clone());
                let expected = Value::Array(expected.clone());
                assert!(
                    seen == expected,
                    "{name}: the chat requests differ at {} (status {status}: {text})",
                    first_difference(&seen, &expected, "chat")
                );
            }
            assert_eq!(
                u64::from(status),
                case["status"].as_u64().unwrap(),
                "{name}: {text}"
            );
            assert!(
                s.reached.lock().unwrap().is_empty(),
                "{name}: forwarded to the child"
            );
            if let Some(expected) = case.get("events") {
                let events: Vec<Value> = text
                    .split("\n\n")
                    .filter_map(|f| f.strip_prefix("data: "))
                    .map(|e| mask.value(&serde_json::from_str(e).unwrap()))
                    .collect();
                assert_eq!(&json!(events), expected, "{name}");
            } else if let Some(expected) = case.get("text") {
                assert_eq!(&json!(text), expected, "{name}");
            } else {
                let v: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(mask.value(&v), case["json"], "{name}");
            }
            let stub = s.stub.lock().unwrap();
            assert_eq!(stub.seen, expected, "{name}: the chat requests");
            assert_eq!(
                stub.embeddings as u64,
                case["embeddings"].as_u64().unwrap(),
                "{name}: the embedding requests"
            );
        }
        assert!(native >= 5, "{layout}: the run's cases were served here");
        // No local exchange leaves a session behind (Python keeps none either, but for the
        // upper-case tenant id it fails to remove: recorded as `sessions_left`).
        assert!(s.front.app().unwrap().sessions.is_empty(), "{layout}");
    }
}

/// A layer in front of the model that answers 200 with its own failure notice as the content
/// (release job 0140): the notice is never saved as the companion's reply. The reply is the
/// empty-answer refusal, as recorded for an empty answer; no save step asks the engine anything.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failure_notice_from_the_engine_is_refused_and_never_saved() {
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    let uid = fixture["uid"].as_str().unwrap().to_string();
    let recorded = &fixture["runs"][0];
    let find = |name: &str| -> Value {
        recorded["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["case"] == name)
            .unwrap_or_else(|| panic!("no recorded case {name}"))
            .clone()
    };
    for notice in [
        "Couldn't reach the local model — nothing was saved. You can resend.",
        "Couldn\u{2019}t reach the model.",
        "The local model did not answer in time — nothing was saved. You can resend.",
        "The model returned no final answer — nothing was saved. You can resend.\n[LOG: ok]",
        "  the model stream failed. Check the backend before retrying.",
    ] {
        for (case, refusal) in [("no-files", "empty"), ("stream-no-files", "stream-empty")] {
            // The recorded case, with the engine's first answer replaced by the notice.
            let mut case = find(case);
            let refusal = find(refusal);
            let first = &mut case["chat"][0];
            let streamed = first["stream"].as_bool().unwrap();
            first["reply"] = json!(if streamed {
                let chunks = [
                    json!({"choices": [{"delta": {"content": notice}}]}),
                    json!({"choices": [{"delta": {}, "finish_reason": "stop"}]}),
                ];
                chunks
                    .iter()
                    .map(|c| format!("data: {c}\n\n"))
                    .collect::<String>()
                    + "data: [DONE]\n\n"
            } else {
                json!({"choices": [{"message": {"content": notice}, "finish_reason": "stop"}]})
                    .to_string()
            });
            let mut run = recorded.clone();
            run["cases"] = json!([case.clone()]);
            let s = served(&fixture, &run, true, json!([uid])).await;
            let body = case["sent"].as_str().unwrap().as_bytes().to_vec();
            let (status, text) = send(
                &s,
                &fixture,
                &case["headers"],
                body,
                Some("application/json"),
            )
            .await;
            let name = format!("{} / {notice:?}", case["case"]);
            assert_eq!(
                u64::from(status),
                refusal["status"].as_u64().unwrap(),
                "{name}: {text}"
            );
            if let Some(expected) = refusal.get("events") {
                let events: Vec<Value> = text
                    .split("\n\n")
                    .filter_map(|f| f.strip_prefix("data: "))
                    .map(|e| serde_json::from_str(e).unwrap())
                    .collect();
                assert_eq!(&json!(events), expected, "{name}");
            } else {
                let v: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(v, refusal["json"], "{name}");
                assert!(v.get("files").is_none(), "{name}");
            }
            // Only the answer was asked for: no save decision, no summary.
            assert_eq!(s.stub.lock().unwrap().seen.len(), 1, "{name}");
            assert!(
                s.reached.lock().unwrap().is_empty(),
                "{name}: forwarded to the child"
            );
        }
    }
}

/// With the switch unset, for another tenant than this process writes, without a JSON media type
/// or for a tenant being deleted, every local exchange is the child's, untouched.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn everything_else_is_the_childs() {
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    let uid = fixture["uid"].as_str().unwrap().to_string();
    let run = &fixture["runs"][0];
    let case = &run["cases"][0];
    assert_eq!(case["case"], "plain");
    let body = expand(&case["request"]);
    let none = json!({});

    let off = served(&fixture, run, false, json!([uid])).await;
    let (status, _) = send(
        &off,
        &fixture,
        &none,
        body.clone(),
        Some("application/json"),
    )
    .await;
    assert_eq!(status, CHILD, "the switch is unset");
    let (status, _) = send(
        &off,
        &fixture,
        &json!({"uid": "not-a-tenant"}),
        body.clone(),
        Some("application/json"),
    )
    .await;
    assert_eq!(status, CHILD, "the switch is unset: Python's 400 too");
    assert_eq!(off.reached.lock().unwrap().len(), 2);

    let other = served(
        &fixture,
        run,
        true,
        json!(["00000000-0000-4000-8000-000000000001"]),
    )
    .await;
    let (status, _) = send(
        &other,
        &fixture,
        &none,
        body.clone(),
        Some("application/json"),
    )
    .await;
    assert_eq!(status, CHILD, "not a writer tenant of this process");

    let on = served(&fixture, run, true, json!([uid])).await;
    let (status, _) = send(&on, &fixture, &none, body.clone(), None).await;
    assert_eq!(status, CHILD, "no media type");
    let (status, _) = send(&on, &fixture, &none, body.clone(), Some("text/plain")).await;
    assert_eq!(status, CHILD, "not a JSON media type");
    on.front.app().unwrap().writers.fence(&uid);
    let (status, _) = send(&on, &fixture, &none, body, Some("application/json")).await;
    assert_eq!(status, CHILD, "a tenant being deleted");
    for s in [&off, &other, &on] {
        assert!(s.stub.lock().unwrap().seen.is_empty());
    }
}

/// Where two JSON values first differ: the path, and for strings a window around the position.
fn first_difference(got: &Value, want: &Value, path: &str) -> String {
    match (got, want) {
        (Value::Array(a), Value::Array(b)) => {
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                if x != y {
                    return first_difference(x, y, &format!("{path}[{i}]"));
                }
            }
            format!("{path}: {} items here, {} recorded", a.len(), b.len())
        }
        (Value::Object(a), Value::Object(b)) => {
            for (k, x) in a {
                match b.get(k) {
                    Some(y) if x == y => {}
                    Some(y) => return first_difference(x, y, &format!("{path}.{k}")),
                    None => return format!("{path}.{k}: only here"),
                }
            }
            let missing: Vec<&String> = b.keys().filter(|k| !a.contains_key(*k)).collect();
            format!("{path}: recorded keys missing here {missing:?}")
        }
        (Value::String(a), Value::String(b)) => {
            let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
            let at = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
            let window =
                |s: &[char]| -> String { s.iter().skip(at.saturating_sub(60)).take(160).collect() };
            format!(
                "{path} char {at} (lengths {} / {}):\n  here:     {:?}\n  recorded: {:?}",
                a.len(),
                b.len(),
                window(&a),
                window(&b)
            )
        }
        _ => format!("{path}:\n  here:     {got}\n  recorded: {want}"),
    }
}
