//! Port worker 6 (`NOEVIA_RUST_CHAT_PREPARE=1`): end-to-end native chat turn preparation &
//! Node-free execution tests, engine health/load tests, and live Core parity oracle.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::{Request, Response};
use noevia_server::chat_prepare_native;
use noevia_server::config::Config;
use noevia_server::serve::{serve, Limits};
use server_store::rusqlite::Connection;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const SCHEMA: &str = include_str!("../../../crates/server-store/tests/fixtures/node-schema.sql");
const CODE: &str = "synthetic-port6-code";
const ORIGIN: &str = "http://127.0.0.1:18021";
const STORE_TOKEN: &str = "synthetic-store-token-0123456789abcdef";
const START: &str = "0123456789abcdef0123456789abcdef";

type UpBody = http_body_util::combinators::BoxBody<Bytes, std::io::Error>;

fn json_res(status: u16, body: String) -> Response<UpBody> {
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(body)).map_err(|e| match e {}).boxed())
        .unwrap()
}

/// Stand-in Node upstream that records every request and refuses with 503 `QA_NODE_OFF` (proving
/// native turns never touch Node, and uncovered / OFF turns fail closed to Node).
struct DeadNode {
    addr: SocketAddr,
    hits: Mutex<Vec<String>>,
    /// port-6g: core's `turn-fence` op is answered (not counted in `hits`): each body asked, and
    /// whether it answers [`FENCE_TOKEN`] (else 404, an older core without the op).
    fences: Mutex<Vec<serde_json::Value>>,
    fence_ok: AtomicBool,
}

/// The token the stand-in core's `turn-fence` op answers.
const FENCE_TOKEN: &str = "0f0e0d0c0b0a09080706050403020100";

async fn dead_node() -> Arc<DeadNode> {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let node = Arc::new(DeadNode {
        addr: listener.local_addr().unwrap(),
        hits: Mutex::new(Vec::new()),
        fences: Mutex::new(Vec::new()),
        fence_ok: AtomicBool::new(true),
    });
    let n = Arc::clone(&node);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let n = Arc::clone(&n);
            tokio::spawn(async move {
                let svc = hyper::service::service_fn(move |req: Request<Incoming>| {
                    let n = Arc::clone(&n);
                    async move {
                        if req.uri().path() == "/internal/chat/native/turn-fence" {
                            let bytes = req.into_body().collect().await.unwrap().to_bytes();
                            n.fences
                                .lock()
                                .unwrap()
                                .push(serde_json::from_slice(&bytes).unwrap());
                            return Ok::<_, std::io::Error>(if n.fence_ok.load(Ordering::SeqCst) {
                                json_res(200, format!(r#"{{"token":"{FENCE_TOKEN}"}}"#))
                            } else {
                                json_res(404, r#"{"error":"Not found"}"#.to_owned())
                            });
                        }
                        let line = format!("{} {}", req.method(), req.uri().path());
                        n.hits.lock().unwrap().push(line);
                        Ok::<_, std::io::Error>(json_res(
                            503,
                            r#"{"error":"node off","code":"QA_NODE_OFF"}"#.to_owned(),
                        ))
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(hyper_util::rt::TokioIo::new(stream), svc)
                    .await;
            });
        }
    });
    node
}

/// Mock local llama.cpp engine answering `/models`, `/props`, `/models/load`, `/gate/*` (404),
/// and `/v1/chat/completions` (streaming SSE chunks + recording request payloads).
struct MockEngine {
    addr: SocketAddr,
    loaded: AtomicBool,
    sleeping: AtomicBool,
    already_running_on_load: AtomicBool,
    /// The one chat model `/models` lists (the model decider's table must know a name to pick it).
    served: Mutex<String>,
    chat_requests: Mutex<Vec<serde_json::Value>>,
    load_requests: Mutex<Vec<String>>,
}

async fn mock_engine(loaded: bool) -> Arc<MockEngine> {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let eng = Arc::new(MockEngine {
        addr: listener.local_addr().unwrap(),
        loaded: AtomicBool::new(loaded),
        sleeping: AtomicBool::new(false),
        already_running_on_load: AtomicBool::new(false),
        served: Mutex::new("good".to_owned()),
        chat_requests: Mutex::new(Vec::new()),
        load_requests: Mutex::new(Vec::new()),
    });
    let e = Arc::clone(&eng);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let e = Arc::clone(&e);
            tokio::spawn(async move {
                let svc = hyper::service::service_fn(move |req: Request<Incoming>| {
                    let e = Arc::clone(&e);
                    async move {
                        let method = req.method().as_str().to_owned();
                        let path = req.uri().path().to_owned();
                        let raw = req.collect().await.unwrap().to_bytes();
                        if path.starts_with("/gate/") {
                            return Ok::<_, std::io::Error>(json_res(
                                404,
                                r#"{"error":"no gate here"}"#.to_owned(),
                            ));
                        }
                        if path == "/models" || path == "/v1/models" {
                            let state = if e.sleeping.load(Ordering::SeqCst) {
                                "sleeping"
                            } else if e.loaded.load(Ordering::SeqCst) {
                                "loaded"
                            } else {
                                "unloaded"
                            };
                            let served = e.served.lock().unwrap().clone();
                            let mut data = Vec::new();
                            if !served.is_empty() {
                                data.push(serde_json::json!({ "id": served, "status": { "value": state, "args": [] } }));
                            }
                            data.push(serde_json::json!({ "id": "nomic-embed-text", "status": { "value": "unloaded", "args": ["--embeddings"] } }));
                            let body =
                                serde_json::json!({ "object": "list", "data": data }).to_string();
                            return Ok(json_res(200, body));
                        }
                        if path == "/props" {
                            return Ok(json_res(
                                200,
                                r#"{"n_ctx":16384,"default_generation_settings":{"n_ctx":16384},"total_slots":2,"build_info":"qa-stub"}"#.to_owned(),
                            ));
                        }
                        if method == "POST" && path == "/models/load" {
                            let v: serde_json::Value =
                                serde_json::from_slice(&raw).unwrap_or_default();
                            let m = v
                                .get("model")
                                .and_then(|x| x.as_str())
                                .unwrap_or("")
                                .to_owned();
                            e.load_requests.lock().unwrap().push(m);
                            e.loaded.store(true, Ordering::SeqCst);
                            if e.already_running_on_load.load(Ordering::SeqCst) {
                                return Ok(json_res(
                                    400,
                                    r#"{"error":"model already running"}"#.to_owned(),
                                ));
                            }
                            return Ok(json_res(200, r#"{"success":true}"#.to_owned()));
                        }
                        if method == "POST" && path == "/v1/chat/completions" {
                            let v: serde_json::Value =
                                serde_json::from_slice(&raw).unwrap_or_default();
                            e.chat_requests.lock().unwrap().push(v.clone());
                            let model = v
                                .get("model")
                                .and_then(|x| x.as_str())
                                .unwrap_or("good")
                                .to_owned();
                            let stream = v.get("stream").and_then(|x| x.as_bool()).unwrap_or(false);
                            if !stream {
                                return Ok(json_res(
                                    200,
                                    serde_json::json!({
                                        "id": "qa-title",
                                        "object": "chat.completion",
                                        "created": 0,
                                        "model": model,
                                        "choices": [{ "index": 0, "message": { "role": "assistant", "content": "QA Synthetic Title" }, "finish_reason": "stop" }],
                                        "usage": { "prompt_tokens": 5, "completion_tokens": 3, "total_tokens": 8 }
                                    })
                                    .to_string(),
                                ));
                            }
                            let sse = format!(
                                "data: {{\"id\":\"qa-1\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"{model}\",\"choices\":[{{\"index\":0,\"delta\":{{\"role\":\"assistant\",\"content\":\"Hello from native prepare.\"}},\"finish_reason\":null}}]}}\n\ndata: {{\"id\":\"qa-1\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"{model}\",\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"stop\"}}],\"usage\":{{\"prompt_tokens\":10,\"completion_tokens\":5,\"total_tokens\":15}}}}\n\ndata: [DONE]\n\n"
                            );
                            return Ok(Response::builder()
                                .status(200)
                                .header("content-type", "text/event-stream")
                                .body(
                                    Full::new(Bytes::from(sse))
                                        .map_err(|err| match err {})
                                        .boxed(),
                                )
                                .unwrap());
                        }
                        Ok(json_res(404, r#"{"error":"not found"}"#.to_owned()))
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(hyper_util::rt::TokioIo::new(stream), svc)
                    .await;
            });
        }
    });
    eng
}

struct TestFront {
    _dir: tempfile::TempDir,
    user: String,
    user_dir: PathBuf,
    addr: SocketAddr,
    jar: String,
    csrf: String,
    node: Arc<DeadNode>,
    engine: Arc<MockEngine>,
    app: Arc<noevia_server::App>,
}

/// The front's synthetic environment. Shared by every test front and by the one process-wide latch front.
fn base_env(
    data: &Path,
    node_addr: SocketAddr,
    engine_addr: SocketAddr,
    prepare_on: bool,
) -> HashMap<&'static str, String> {
    let mut env: HashMap<&str, String> = HashMap::new();
    env.insert("NOEVIA_LEGACY_UPSTREAM", format!("http://{node_addr}"));
    env.insert("UI_PORT", "1".into());
    env.insert("UI_DATA_DIR", data.display().to_string());
    env.insert("NOEVIA_WEB_DIST", data.join("dist").display().to_string());
    env.insert("PUBLIC_ORIGIN", ORIGIN.into());
    env.insert("NOEVIA_START_ID", START.into());
    env.insert("NOEVIA_PROJECT_STORE_TOKEN", STORE_TOKEN.into());
    env.insert("MODEL_MANAGER_KIND", "llamacpp".into());
    env.insert("INFERENCE_BASE_URL", format!("http://{engine_addr}"));
    env.insert("NOEVIA_CHAT_EXECUTOR", "native".into());
    env.insert(
        "NOEVIA_RUST_CHAT_PREPARE",
        if prepare_on { "1" } else { "0" }.into(),
    );
    env.insert("NOEVIA_RUST_ADMISSION_LATCH", "rust".into());
    let ini_path = data.join("models.ini");
    std::fs::write(
        &ini_path,
        "[good]\nmodel = /nonexistent/good.gguf\nctx-size = 16384\n",
    )
    .unwrap();
    env.insert("LLAMACPP_PRESETS_PATH", ini_path.display().to_string());
    env.insert("NOEVIA_RUST_LOAD_REFUSAL", "rust".into());
    env.insert("NOEVIA_RUST_INFERENCE_BUDGET", "1".into());
    env.insert("NOEVIA_RUST_CHAT_SAVES", "1".into());
    env.insert("NOEVIA_RUST_USAGE_WRITES", "1".into());
    env
}

/// #691: the admission latch is process-wide and the first `install` wins. If that first install were bound to
/// a test's own front, its engine, node and runtime would die with that test and every later test in the same
/// process would see an unavailable engine (flaky only in parallel runs). So the one latch is installed from a
/// dedicated front with its own engine, node and runtime, on a thread that lives as long as the process.
fn ensure_shared_latch() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        std::thread::Builder::new()
            .name("shared-latch".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(1)
                    .enable_all()
                    .build()
                    .unwrap();
                rt.block_on(async move {
                    let node = dead_node().await;
                    let engine = mock_engine(true).await;
                    let dir = tempfile::tempdir().unwrap();
                    let data = dir.path().to_path_buf();
                    let env = base_env(&data, node.addr, engine.addr, true);
                    let app = noevia_server::App::new(
                        Config::from_lookup(|k| env.get(k).cloned()).unwrap(),
                    );
                    let _ = noevia_server::model_maint::admission_latch::install(
                        &app.config.maint,
                        app.config.autotune.as_ref(),
                        false,
                    );
                    tx.send(()).unwrap();
                    // Keep the node, engine, app and data dir alive for the whole process.
                    let _keep = (node, engine, app, dir);
                    std::future::pending::<()>().await;
                });
            })
            .unwrap();
        rx.recv_timeout(std::time::Duration::from_secs(30))
            .expect("shared latch front did not start");
    });
}

async fn spawn_front(
    prepare_on: bool,
    engine_loaded: bool,
    install_latch: bool,
    extra_env: &[(&str, &str)],
) -> TestFront {
    let node = dead_node().await;
    let engine = mock_engine(engine_loaded).await;
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().to_path_buf();
    let c = Connection::open(server_store::db_path(&data)).unwrap();
    c.execute_batch(SCHEMA).unwrap();
    c.execute(
        "INSERT INTO settings VALUES('setup_code_hash', ?1)",
        [server_auth::js::digest(CODE)],
    )
    .unwrap();
    let mut env = base_env(&data, node.addr, engine.addr, prepare_on);
    for &(k, v) in extra_env {
        env.insert(k, v.to_owned());
    }
    let app = noevia_server::App::new(Config::from_lookup(|k| env.get(k).cloned()).unwrap());
    if install_latch {
        ensure_shared_latch();
    }
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(serve(
        listener,
        Arc::clone(&app),
        Limits::default(),
        std::future::pending(),
    ));
    let setup = format!(
        r#"{{"setupCode":"{CODE}","username":"owner","password":"synthetic port6 password","diaryEnabled":false}}"#
    );
    let mut s = TcpStream::connect(addr).await.unwrap();
    let req = format!("POST /api/setup/complete HTTP/1.1\r\nhost: front.test\r\nconnection: close\r\norigin: {ORIGIN}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{setup}", setup.len());
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    s.read_to_end(&mut out).await.unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(text.starts_with("HTTP/1.1 201"), "{text}");
    let cookies: Vec<String> = text
        .lines()
        .filter_map(|l| {
            l.strip_prefix("set-cookie: ")
                .map(|v| v.split(';').next().unwrap().to_string())
        })
        .collect();
    let csrf = cookies[1].split_once('=').unwrap().1.to_string();
    let jar = cookies.join("; ");
    let user: String = c
        .query_row("SELECT id FROM users", [], |r| r.get(0))
        .unwrap();
    let user_dir = server_projects::store::user_dir(&data, &user).unwrap();
    std::fs::create_dir_all(&user_dir).unwrap();
    node.hits.lock().unwrap().clear();
    TestFront {
        _dir: dir,
        user,
        user_dir,
        addr,
        jar,
        csrf,
        node,
        engine,
        app,
    }
}

fn all_system_text(reqs: &[serde_json::Value]) -> String {
    reqs.iter()
        .find(|r| r.get("stream").and_then(|s| s.as_bool()) == Some(true))
        .and_then(|r| r.get("messages").and_then(|m| m.as_array()))
        .map(|msgs| {
            msgs.iter()
                .filter(|m| m.get("role").and_then(|r| r.as_str()) == Some("system"))
                .filter_map(|m| m.get("content").and_then(|c| c.as_str()))
                .collect::<Vec<_>>()
                .join("\n\n")
        })
        .unwrap_or_default()
}

fn last_user_text(reqs: &[serde_json::Value]) -> String {
    reqs.iter()
        .find(|r| r.get("stream").and_then(|s| s.as_bool()) == Some(true))
        .and_then(|r| r.get("messages").and_then(|m| m.as_array()))
        .and_then(|msgs| {
            msgs.iter()
                .rev()
                .find(|m| m.get("role").and_then(|r| r.as_str()) == Some("user"))
                .and_then(|m| m.get("content").and_then(|c| c.as_str()))
        })
        .unwrap_or_default()
        .to_owned()
}

async fn post_chat(
    addr: SocketAddr,
    jar: Option<&str>,
    csrf: Option<&str>,
    body: &str,
) -> (u16, String) {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let mut hdrs = format!(
        "POST /api/chat HTTP/1.1\r\nhost: front.test\r\nconnection: close\r\norigin: {ORIGIN}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n",
        body.len()
    );
    if let Some(j) = jar {
        hdrs.push_str(&format!("cookie: {j}\r\n"));
    }
    if let Some(c) = csrf {
        hdrs.push_str(&format!("x-csrf-token: {c}\r\n"));
    }
    hdrs.push_str("\r\n");
    s.write_all(hdrs.as_bytes()).await.unwrap();
    s.write_all(body.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw).into_owned();
    let status: u16 = text
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let body_part = text
        .split_once("\r\n\r\n")
        .map_or("", |(_, b)| b)
        .to_owned();
    (status, body_part)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_prepare_serves_covered_turns_with_zero_node_hits_and_defers_uncovered() {
    let f = spawn_front(
        true,
        true,
        true,
        &[
            ("NOEVIA_FEATURE_CHAT_FRAMING", "1"),
            ("COWORK_DECISION_URL", "http://127.0.0.1:18040"),
        ],
    )
    .await;

    // 1. Auth & CSRF refusals answered natively with 0 Node hits.
    let (st, _) = post_chat(f.addr, None, None, r#"{"message":"hi","history":[]}"#).await;
    assert_eq!(st, 401);
    let (st, _) = post_chat(
        f.addr,
        Some(&f.jar),
        None,
        r#"{"message":"hi","history":[]}"#,
    )
    .await;
    assert_eq!(st, 403);
    assert!(f.node.hits.lock().unwrap().is_empty());

    // 2. Manual-default free-chat turn on fresh boot (no auto-roles.json, last_loaded initially None):
    //    adopts `good` from engine `/models` and streams SSE with 0 Node hits.
    assert_eq!(f.app.config.maint.last_loaded(), None);
    let (st, sse) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"chatId":"qa-manual-1","message":"QA synthetic: hi","history":[]}"#,
    )
    .await;
    assert_eq!(st, 200, "{sse}");
    assert!(sse.contains(r#""type":"meta","model":"good""#), "{sse}");
    assert!(sse.contains(r#""type":"tools_scope""#), "{sse}");
    assert!(sse.contains("Hello from native prepare."), "{sse}");
    assert!(sse.contains(r#""type":"done","model":"good""#), "{sse}");
    assert_eq!(f.app.config.maint.last_loaded().as_deref(), Some("good"));
    assert!(
        f.node.hits.lock().unwrap().is_empty(),
        "manual-default must not touch Node: {:?}",
        *f.node.hits.lock().unwrap()
    );

    // 3. Automatic turns (fast + code with CODE_ROUTE_NOTE).
    std::fs::write(
        f.user_dir.join("auto-roles.json"),
        r#"{"fast":"good","smart":"good","code":"good"}"#,
    )
    .unwrap();
    let (st, sse) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"chatId":"qa-auto-smart","message":"QA synthetic: explain step by step why the sky is blue","history":[]}"#,
    )
    .await;
    assert_eq!(st, 200, "{sse}");
    assert!(sse.contains(r#""route":"smart""#), "{sse}");
    assert!(
        sse.contains(r#""routingDecision":{"offered":[{"id":"fast""#)
            && sse.contains(r#""effectiveRole":"smart","backend":"legacy""#)
            && sse.contains(r#""status":"fallback","fallbackReason":"disabled""#),
        "auto turns state Core's disabled-fallback routingDecision: {sse}"
    );
    assert!(f.node.hits.lock().unwrap().is_empty());

    // port-22: a turn the rules leave to the Fast model's classifier is native now: one classifier
    // request at the engine (its non-verdict reply fails open to Fast), no Node.
    f.engine.chat_requests.lock().unwrap().clear();
    let (st, sse) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"chatId":"qa-auto-ask","message":"QA synthetic: hello there","history":[]}"#,
    )
    .await;
    assert_eq!(st, 200, "{sse}");
    assert!(sse.contains(r#""route":"fast""#), "{sse}");
    assert!(f.node.hits.lock().unwrap().is_empty());
    let classifier = f
        .engine
        .chat_requests
        .lock()
        .unwrap()
        .iter()
        .filter(|v| {
            [
                chat_prepare::router::SYSTEM_PROMPT,
                chat_prepare::router::SYSTEM_PROMPT_CODE,
            ]
            .contains(&v["messages"][0]["content"].as_str().unwrap_or(""))
        })
        .count();
    assert_eq!(classifier, 1, "one classifier request");

    f.engine.chat_requests.lock().unwrap().clear();
    let (st, sse) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"chatId":"qa-auto-code","message":"Fix this bug:\n```rust\nfn main() { panic!(); }\n```","history":[]}"#,
    )
    .await;
    assert_eq!(st, 200, "{sse}");
    assert!(sse.contains(r#""route":"code""#), "{sse}");
    let reqs = f.engine.chat_requests.lock().unwrap().clone();
    let sys_text = all_system_text(&reqs);
    assert!(
        sys_text.contains(chat_prepare::shadow::CODE_ROUTE_NOTE),
        "code route must include CODE_ROUTE_NOTE: {sys_text}"
    );
    assert!(f.node.hits.lock().unwrap().is_empty());

    // auto-roles.json stays saved, so free-chat turns below are Automatic: their messages match a
    // Smart rule (a classifier-ask turn defers to Core).

    // 4. Confirmed chatFrame free-chat turn (`NOEVIA_FEATURE_CHAT_FRAMING=1`, `brainContext` off).
    std::fs::write(
        f.user_dir.join(server_projects::chats::FREE_CHATS_FILE),
        r#"[{"id":"qa-framed-1","title":"QA framed","frame":{"kind":"search","tags":["qa-tag"],"links":[],"confirmed":true,"source":"user"}}]"#,
    )
    .unwrap();
    f.engine.chat_requests.lock().unwrap().clear();
    let (st, sse) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"chatId":"qa-framed-1","message":"QA synthetic: framed turn, step by step","history":[]}"#,
    )
    .await;
    assert_eq!(st, 200, "{sse}");
    let sys_text = all_system_text(&f.engine.chat_requests.lock().unwrap());
    assert!(
        sys_text.contains("Chat frame (set by the user)"),
        "confirmed chatFrame must appear in system message: {sys_text}"
    );
    assert!(f.node.hits.lock().unwrap().is_empty());

    // 5. Project turn with readable knowledge file (`files` native `filesContext` + `sources` event).
    std::fs::write(
        f.user_dir.join(server_projects::store::PROJECTS_FILE),
        r#"{"projects":[
          {"id":"qa-proj-1","name":"QA Proj","routing":"manual","model":"good","files":[{"name":"notes.md","content":"Synthetic project note alpha."}]},
          {"id":"qa-proj-bad-model","name":"QA Bad","routing":"manual","model":"nomic-embed-text","files":[]},
          {"id":"qa-proj-assets","name":"QA Img","routing":"manual","model":"good","files":[],"assets":[{"id":"a1.png","name":"a1.png"}]},
          {"id":"cowork-chat-context-qa-ctx-1","name":"Chat context","files":[{"name":"attach.txt","content":"Synthetic attachment beta."}]}
        ]}"#,
    )
    .unwrap();
    f.engine.chat_requests.lock().unwrap().clear();
    let (st, sse) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"projectId":"qa-proj-1","chatId":"qa-pchat-1","message":"What is in notes.md?","history":[]}"#,
    )
    .await;
    assert_eq!(st, 200, "{sse}");
    assert!(sse.contains(r#""type":"sources""#), "{sse}");
    let reqs = f.engine.chat_requests.lock().unwrap().clone();
    let sys_text = all_system_text(&reqs);
    assert!(
        sys_text.contains("Synthetic project note alpha."),
        "sys={sys_text:?} reqs={reqs:?} sse={sse}"
    );
    assert!(f.node.hits.lock().unwrap().is_empty());

    // 6. Free-chat attachments context project (`spaceId: "free"`).
    f.engine.chat_requests.lock().unwrap().clear();
    let (st, sse) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"spaceId":"free","chatId":"qa-ctx-1","message":"Summarize attach.txt step by step","history":[]}"#,
    )
    .await;
    assert_eq!(st, 200, "{sse}");
    let user_msg = last_user_text(&f.engine.chat_requests.lock().unwrap());
    assert!(
        user_msg.contains("Synthetic attachment beta."),
        "{user_msg}"
    );
    assert!(f.node.hits.lock().unwrap().is_empty());

    // 7. Pre-stream refusals (404 missing project, 409 non-chat project model, 409 stale auto role).
    let (st, body) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"projectId":"no-such-project","chatId":"qa-404","message":"hi","history":[]}"#,
    )
    .await;
    assert_eq!(st, 404, "{body}");
    assert!(body.contains("no such project"), "{body}");

    let (st, body) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"projectId":"qa-proj-bad-model","chatId":"qa-409","message":"hi","history":[]}"#,
    )
    .await;
    assert_eq!(st, 409, "{body}");
    assert!(body.contains("nomic-embed-text"), "{body}");

    std::fs::write(
        f.user_dir.join("auto-roles.json"),
        r#"{"fast":"gone-model","smart":"good"}"#,
    )
    .unwrap();
    let (st, body) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"chatId":"qa-stale","message":"hi","history":[]}"#,
    )
    .await;
    // #3505: a role whose model is gone answers with a served chat model instead of the 409, the
    // saved roles stay as they are, and the route says it fell back.
    assert_eq!(st, 200, "{body}");
    assert!(body.contains("\"fallbacks\""), "{body}");
    assert!(body.contains("gone-model"), "{body}");
    assert_eq!(
        std::fs::read_to_string(f.user_dir.join("auto-roles.json")).unwrap(),
        r#"{"fast":"gone-model","smart":"good"}"#
    );
    assert!(f.node.hits.lock().unwrap().is_empty());

    // 8. Fail-closed deferral of uncovered turns (assets, compactOnly, skillId -> hits DeadNode 503).
    std::fs::write(
        f.user_dir.join("auto-roles.json"),
        r#"{"fast":"good","smart":"good"}"#,
    )
    .unwrap();
    for payload in [
        r#"{"projectId":"qa-proj-assets","chatId":"qa-img","message":"look","history":[]}"#,
        // A compaction of a real chat is native since port-18; with no chat id core refuses it (400), so it defers.
        r#"{"message":"x","compactOnly":true,"history":[]}"#,
        r#"{"chatId":"qa-skill","message":"x","skillId":"s1","history":[]}"#,
    ] {
        f.node.hits.lock().unwrap().clear();
        let (st, body) = post_chat(f.addr, Some(&f.jar), Some(&f.csrf), payload).await;
        assert_eq!(st, 503, "{payload} -> {body}");
        assert!(
            f.node
                .hits
                .lock()
                .unwrap()
                .iter()
                .any(|h| h == "POST /internal/chat/turn"),
            "uncovered turn must defer to Node: {payload}"
        );
    }

    // 9. Project turn with existing skill-history.json ledger must fail closed and defer to Core.
    std::fs::write(f.user_dir.join("skill-history.json"), "{}").unwrap();
    f.node.hits.lock().unwrap().clear();
    let (st, body) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"projectId":"qa-proj-1","chatId":"qa-pchat-ledger","message":"hi","history":[]}"#,
    )
    .await;
    assert_eq!(st, 503, "{body}");
    assert!(
        f.node
            .hits
            .lock()
            .unwrap()
            .iter()
            .any(|h| h == "POST /internal/chat/turn"),
        "project turn with skill-history.json must defer to Node"
    );

    // 10. port-6d: tool gate, routing modes and System One on (a second front on this latch).
    tool_gate_routing_modes_and_system_one_native_where_core_makes_no_call().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn supervision_and_tool_gate_are_native() {
    // noevia-rs#681: step supervision alone is served natively (the frame says `supervise: true` and the
    // executor asks core's supervise op after a tool round); the tool gate still defers to Node.
    let f = spawn_front(
        true,
        true,
        false,
        &[
            ("NOEVIA_FEATURE_STEP_SUPERVISION", "1"),
            ("COWORK_DECISION_URL", "http://127.0.0.1:18040"),
        ],
    )
    .await;
    let (st, body) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"chatId":"qa-sup-1","message":"QA synthetic: hi","history":[]}"#,
    )
    .await;
    assert_eq!(st, 200, "{body}");
    assert!(
        !f.node
            .hits
            .lock()
            .unwrap()
            .iter()
            .any(|h| h == "POST /internal/chat/turn"),
        "a supervised turn is native"
    );
    let f = spawn_front(
        true,
        true,
        false,
        &[
            ("NOEVIA_FEATURE_STEP_SUPERVISION", "1"),
            ("NOEVIA_FEATURE_TOOL_GATE", "1"),
            ("COWORK_DECISION_URL", "http://127.0.0.1:18040"),
        ],
    )
    .await;
    let (st, body) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"chatId":"qa-gate-1","message":"QA synthetic: hi","history":[]}"#,
    )
    .await;
    // port-6e: the gate with tools is native too (its decision call falls back: nothing listens).
    assert_eq!(st, 200, "{body}");
    assert!(
        !f.node
            .hits
            .lock()
            .unwrap()
            .iter()
            .any(|h| h == "POST /internal/chat/turn"),
        "a gated turn is native"
    );
}

/// #3505 with the model decider ON (it is, unless NOEVIA_RUST_MODEL_DECIDER=0): the decider's table has
/// measured both saved models; the engine serves only the Fast one. Smart's model is gone, the turn's Smart
/// role is the served model, and the decider's pick (on this hard ask it would have chosen Smart) never puts
/// the gone model back: the request the engine gets, and the route the client reads, name the served one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_model_decider_never_puts_a_gone_model_back() {
    const SERVED: &str = "gemma-4-E4B-it-qat-UD-Q4_K_XL";
    const GONE: &str = "Qwen3.8-27B-V3.1-UD-Q4_K_XL";
    let roles = format!(r#"{{"fast":"{SERVED}","smart":"{GONE}"}}"#);
    let f = spawn_front(true, true, false, &[]).await;
    *f.engine.served.lock().unwrap() = SERVED.to_owned();
    std::fs::write(f.user_dir.join("auto-roles.json"), &roles).unwrap();
    for (n, message) in [
        "Prove that zebracanary sums are even and derive the general rule step by step.",
        "Hi, how are you?",
    ]
    .into_iter()
    .enumerate()
    {
        f.engine.chat_requests.lock().unwrap().clear();
        let payload = serde_json::json!({"chatId": format!("qa-3505-d{n}"), "message": message, "history": []});
        let (st, body) = post_chat(f.addr, Some(&f.jar), Some(&f.csrf), &payload.to_string()).await;
        // The status assertion names what the front did, so a failure says why: the chat requests the
        // engine got (a gone model asked for), any model loads it was asked for, and whether the turn
        // was handed to Node. The test's Node records every request it gets and answers 503, so a turn
        // deferred to core shows up in `to_node`. A 502 with none of these is the native executor
        // failing inside the native path (for example loading a model the engine does not have).
        let reqs = f.engine.chat_requests.lock().unwrap().clone();
        let asked: Vec<&str> = reqs.iter().filter_map(|r| r["model"].as_str()).collect();
        let loads = f.engine.load_requests.lock().unwrap().clone();
        let to_node = f.node.hits.lock().unwrap().clone();
        assert_eq!(
            st, 200,
            "turn {n}: engine chat requests for {asked:?}, engine load requests {loads:?}, handed to Node {to_node:?}, body {body}"
        );
        assert!(body.contains("model_gone"), "{body}");
        let streamed = reqs
            .iter()
            .find(|r| r.get("stream").and_then(|s| s.as_bool()) == Some(true))
            .expect("a streamed request");
        assert_eq!(streamed["model"], SERVED, "turn {n}: {streamed}");
        assert!(!body.contains(&format!(r#""model":"{GONE}""#)), "{body}");
    }
    assert_eq!(
        std::fs::read_to_string(f.user_dir.join("auto-roles.json")).unwrap(),
        roles
    );
}

/// #3505: no served chat model at all (only an embedding): the 409 stands, with the fixed code and
/// the gone roles in the body so a client reads no sentence. A Vision role whose model is gone, with
/// no vision model served, is left unset: the Fast model answers and no note names Vision.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_409_body_and_vision_with_no_vision_model() {
    let f = spawn_front(true, true, false, &[]).await;
    // Only an embedding is served: no chat model can stand in.
    f.engine.served.lock().unwrap().clear();
    std::fs::write(
        f.user_dir.join("auto-roles.json"),
        r#"{"fast":"gone-a","smart":"gone-b"}"#,
    )
    .unwrap();
    let (st, body) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"chatId":"qa-3505-409","message":"QA synthetic: hi","history":[]}"#,
    )
    .await;
    assert_eq!(st, 409, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["code"], "auto_roles_stale", "{body}");
    assert!(v["error"].as_str().unwrap().contains("gone-a"), "{body}");
    assert_eq!(
        v["missing"],
        serde_json::json!([
            {"role": "fast", "model": "gone-a"},
            {"role": "smart", "model": "gone-b"}
        ]),
        "{body}"
    );

    let f = spawn_front(true, true, false, &[]).await;
    std::fs::write(
        f.user_dir.join("auto-roles.json"),
        r#"{"fast":"good","smart":"good","vision":"gone-eyes"}"#,
    )
    .unwrap();
    let (st, body) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"chatId":"qa-3505-vis","message":"QA synthetic: hi","history":[]}"#,
    )
    .await;
    assert_eq!(st, 200, "{body}");
    assert!(!body.contains("model_gone"), "{body}");
    assert!(!body.contains("gone-eyes"), "{body}");
}

/// #3505: every saved role names a model that is no longer installed (the production case after
/// the llama-1 switch): the Automatic chat still answers, on the one served chat model, and the
/// roles file is left alone. With the switch OFF the turn is Node's, as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_auto_roles_fall_back_to_a_served_model() {
    const ROLES: &str = r#"{"fast":"gone-a","smart":"gone-b","vision":"gone-c"}"#;
    let f = spawn_front(true, true, false, &[]).await;
    std::fs::write(f.user_dir.join("auto-roles.json"), ROLES).unwrap();
    let (st, body) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"chatId":"qa-3505","message":"QA synthetic: hi","history":[]}"#,
    )
    .await;
    assert_eq!(st, 200, "{body}");
    assert!(body.contains("model_gone"), "{body}");
    let reqs = f.engine.chat_requests.lock().unwrap().clone();
    let streamed = reqs
        .iter()
        .find(|r| r.get("stream").and_then(|s| s.as_bool()) == Some(true))
        .expect("a streamed request");
    assert_eq!(streamed["model"], "good", "{streamed}");
    assert_eq!(
        std::fs::read_to_string(f.user_dir.join("auto-roles.json")).unwrap(),
        ROLES
    );
    assert!(f.node.hits.lock().unwrap().is_empty());

    // Switch OFF: Node answers the turn (the test's Node is dead), nothing is decided here.
    let off = spawn_front(false, true, false, &[]).await;
    std::fs::write(off.user_dir.join("auto-roles.json"), ROLES).unwrap();
    let (st, body) = post_chat(
        off.addr,
        Some(&off.jar),
        Some(&off.csrf),
        r#"{"chatId":"qa-3505-off","message":"QA synthetic: hi","history":[]}"#,
    )
    .await;
    assert_eq!(st, 503, "{body}");
    assert!(off
        .node
        .hits
        .lock()
        .unwrap()
        .iter()
        .any(|h| h == "POST /internal/chat/turn"));
}

/// #3505 follow-up: the Code engine's target model is `code || smart || last loaded` of the roles,
/// and a gone Code or Smart model no longer reaches the Code pipeline: the served chat model stands
/// in (the engine facts, like the chat turn), and the roles file is left alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_code_engine_never_gets_a_gone_code_or_smart_model() {
    let core = || async {
        Some(js_json::JValue::obj([
            ("paused", js_json::JValue::Bool(false)),
            (
                "engine",
                js_json::JValue::obj([("model", js_json::JValue::Null)]),
            ),
        ]))
    };
    let record = js_json::JValue::obj([
        ("id", js_json::JValue::from("p1")),
        ("name", js_json::JValue::from("QA")),
    ]);
    let f = spawn_front(true, true, false, &[]).await;
    let file = f.user_dir.join("auto-roles.json");
    for (roles, want) in [
        // Both gone: the one served chat model answers for Code.
        (r#"{"code":"gone-a","smart":"gone-b"}"#, "good"),
        // Code gone, Smart still served: Code borrows the nearest served role.
        (r#"{"code":"gone-a","smart":"good"}"#, "good"),
        // Only Smart set, and gone.
        (r#"{"smart":"gone-b"}"#, "good"),
        // Code served: its saved model stands.
        (r#"{"code":"good","smart":"gone-b"}"#, "good"),
    ] {
        std::fs::write(&file, roles).unwrap();
        let res = noevia_server::code_facts::native(&f.app, &f.user, &record, core)
            .await
            .unwrap();
        assert_eq!(
            res.get("engine").get("model").as_str(),
            Some(want),
            "{roles} -> {res:?}"
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), roles);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn switch_off_relays_to_node_as_before() {
    let f = spawn_front(false, true, false, &[]).await;
    let (st, body) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"chatId":"qa-off-1","message":"QA synthetic: off","history":[]}"#,
    )
    .await;
    assert_eq!(st, 503, "{body}");
    assert!(
        f.node
            .hits
            .lock()
            .unwrap()
            .iter()
            .any(|h| h == "POST /internal/chat/turn"),
        "switch OFF must relay to Node"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn engine_health_and_load_work_directly_against_llamacpp_router() {
    let f = spawn_front(true, false, false, &[]).await;
    // Unloaded initially: health returns empty all_models_loaded.
    let h0 = chat_prepare_native::engine_health(&f.app).await.unwrap();
    assert_eq!(
        h0.get("all_models_loaded"),
        &js_json::JValue::Arr(Vec::new())
    );
    // Load `good` -> router transitions to loaded and adopts last_loaded.
    assert!(chat_prepare_native::engine_load(&f.app, "good", Some("lease-1")).await);
    assert_eq!(f.app.config.maint.last_loaded().as_deref(), Some("good"));
    let h1 = chat_prepare_native::engine_health(&f.app).await.unwrap();
    let js_json::JValue::Arr(rows) = h1.get("all_models_loaded") else {
        panic!("expected array");
    };
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get("model_name").as_str(), Some("good"));
    assert_eq!(rows[0].get("loaded"), &js_json::JValue::Bool(true));
    assert_eq!(rows[0].get("backend_alive"), &js_json::JValue::Bool(true));
    assert_eq!(
        rows[0].get("recipe_options").get("ctx_size").as_num(),
        Some(16384.0)
    );

    // Already-running 400 counts as ok.
    f.engine
        .already_running_on_load
        .store(true, Ordering::SeqCst);
    assert!(chat_prepare_native::engine_load(&f.app, "good", None).await);

    // Sleeping model skips POST /models/load and reports sleeping=true in health.
    f.engine.load_requests.lock().unwrap().clear();
    f.engine.sleeping.store(true, Ordering::SeqCst);
    assert!(chat_prepare_native::engine_load(&f.app, "good", None).await);
    assert!(f.engine.load_requests.lock().unwrap().is_empty());
    let h2 = chat_prepare_native::engine_health(&f.app).await.unwrap();
    let js_json::JValue::Arr(rows2) = h2.get("all_models_loaded") else {
        panic!("expected array");
    };
    assert_eq!(rows2[0].get("sleeping"), &js_json::JValue::Bool(true));
}

/// Live parity oracle against real `noevia-core`: compares `createChatHandler` (`server/chat.cjs`
/// with `nativeHandoff`) against Rust `chat_prepare::shadow::compare_with` + `chat_prepare_native`
/// across free-chat Auto (fast/smart/code), Manual-default, confirmed chatFrame, project with
/// readable knowledge file, free-chat attachments context project, and pre-stream 404/409/400
/// refusals. MUST FAIL (never skip!) when `NOEVIA_CORE_CHECKOUT` is unset or missing core files.
#[test]
#[ignore = "live: needs node and NOEVIA_CORE_CHECKOUT (run with --ignored; fails if checkout missing)"]
fn live_core_chat_prepare_parity_oracle() {
    let core = std::env::var_os("NOEVIA_CORE_CHECKOUT")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .expect("NOEVIA_CORE_CHECKOUT must point to a noevia-core checkout (oracle must not skip)");
    // port-6g: this oracle runs against the core named in chat-prepare-native-oracle-core.ref (one with the
    // native turn-fence op, noevia-core#423), not the chat-prepare crate's older recording pin; the checkout
    // must be that commit when it is a git checkout, and must carry the op either way.
    let pin = include_str!("chat-prepare-native-oracle-core.ref").trim();
    assert!(
        pin.len() == 40 && pin.bytes().all(|b| b.is_ascii_hexdigit()),
        "bad pin"
    );
    if core.join(".git").exists() {
        let head = std::process::Command::new("git")
            .arg("-C")
            .arg(&core)
            .args(["rev-parse", "HEAD"])
            .output()
            .expect("git rev-parse");
        assert_eq!(
            String::from_utf8_lossy(&head.stdout).trim(),
            pin,
            "NOEVIA_CORE_CHECKOUT must be at the oracle pin"
        );
    }
    let fence_src = std::fs::read_to_string(core.join("server/turn-fence.cjs")).unwrap_or_default();
    let native_src =
        std::fs::read_to_string(core.join("server/rust-chat-native.cjs")).unwrap_or_default();
    assert!(
        fence_src.contains("function startTurn(") && native_src.contains("'turn-fence'"),
        "NOEVIA_CORE_CHECKOUT lacks the native turn-fence op"
    );
    for rel in [
        "server/chat.cjs",
        "server/rust-chat-native.cjs",
        "server/rag.cjs",
        "server/llamacpp-manager.cjs",
    ] {
        let p = core.join(rel);
        assert!(
            p.is_file(),
            "NOEVIA_CORE_CHECKOUT={} is missing required file {}",
            core.display(),
            p.display()
        );
    }

    let script = r#"
      'use strict';
      const path = require('node:path');
      for (const k of ['log', 'info', 'warn', 'error', 'debug']) {
        console[k] = (...a) => { process.stderr.write(a.map(String).join(' ') + '\n'); };
      }
      const fs = require('node:fs');
      const os = require('node:os');
      const { EventEmitter } = require('node:events');
      const root = process.argv[1];
      const serverRequire = (f) => require(path.join(root, 'server', f));
      const { createChatHandler } = serverRequire('chat.cjs');
      const toolboxesLib = serverRequire('toolboxes.cjs');
      const { missingRoles, staleRolesError } = serverRequire('auto-roles-check.cjs');
      const diaryExtras = serverRequire('diary-extras.cjs');
      const ragLib = serverRequire('rag.cjs');
      const nativeLib = serverRequire('rust-chat-native.cjs');

      process.env.MODEL_MANAGER_KIND = 'llamacpp';
      process.env.INFERENCE_BASE_URL = 'http://qa-engine.invalid';
      process.env.TZ = 'UTC';

      const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'port6-oracle-'));
      const tb = toolboxesLib.createToolboxes({
        mcpBoxes: () => [],
        offered: () => true,
        prefill: { budgetFor: () => null, rateFor: () => null },
      });
      const coreBox = tb.allToolboxes()[0];

      async function runCase(c) {
        const wsDir = path.join(dir, c.name);
        fs.mkdirSync(wsDir, { recursive: true });
        if (c.instructions) fs.writeFileSync(path.join(wsDir, 'account-instructions.json'), c.instructions);
        if (c.memory) fs.writeFileSync(path.join(wsDir, 'account-memory.json'), c.memory);
        const freeChats = c.freeChats || [];
        fs.writeFileSync(path.join(wsDir, 'free-chats.json'), JSON.stringify(freeChats));
        const projects = c.projects || [];
        fs.writeFileSync(path.join(wsDir, 'projects.json'), JSON.stringify({ projects }));
        if (c.roles) fs.writeFileSync(path.join(wsDir, 'auto-roles.json'), JSON.stringify(c.roles));

        const logs = [];
        const saves = [];
        const handoffSecret = 'qa-oracle-handoff-secret-0123456789abcdef';
        const handler = createChatHandler({
          fs, path, crypto: require('node:crypto'), fetch: async () => { throw new Error('unexpected fetch'); },
          HISTORY_CAP: 1000, DEFAULT_PROVIDER_ID: 'default', DIARY_BASE: 'http://qa-diary.invalid', TOOL_RESULT_CAP: 8000,
          reasoningEffort: serverRequire('reasoning-effort.cjs'),
          diaryExtras,
          createToolExchange: serverRequire('tool-exchange.cjs').createToolExchange,
          rag: {
            filesContext: (pid, files, query, uid, onSources, opts) =>
              ragLib.filesContext(pid, files, query, uid, onSources, opts),
          },
          prefill: { recordSample() {}, budgetFor: () => null },
          reduceToolResult: (t) => ({ text: String(t) }),
          authService: { diaryEnabled: () => false, db: { prepare: () => ({ get: () => undefined }) } },
          toolPolicy: { mode: () => 'allow' },
          modelManager: { enabled: true, baseUrl: 'http://qa-engine.invalid', props: async () => ({}), acquireLease: async () => null },
          requestScope: { getStore: () => ({ authn: { user: { id: 'qa-user', role: 'admin' } }, workspace: { userId: 'qa-user', dir: wsDir } }) },
          currentWorkspace: () => ({ userId: 'qa-user', dir: wsDir, assetDir: () => wsDir }),
          json: (res, status, payload) => { res.status = status; res.jsonBody = payload; res.writableEnded = true; },
          getProject: (id) => projects.find((p) => p.id === id) || null,
          getProvider: () => ({ id: 'default', label: 'Local inference', baseUrl: 'http://qa-engine.invalid', apiKey: '', shared: true, capabilities: { jsonSchemaParam: true } }),
          providerHeaders: () => ({}),
          // port-10: the chat-list entry core makes for an id-less project turn, recorded.
          saveChats: (pid, chats) => { saves.push([pid, JSON.parse(JSON.stringify(chats))]); return []; },
          endpointApproved: () => true,
          diaryHeaders: () => ({}),
          autoRoles: () => c.roles || null,
          lastLoadedModel: () => c.lastLoaded || null,
          // port-6d: the real System One router (enabled, a backend that must not be asked) and the real
          // tool gate (enabled, a decision service that must not be asked), their text-free logs kept.
          classifyFastOrSmart: c.systemOne ? (msg) => serverRequire('system-one-router.cjs').createSystemOneRouter({
            enabled: () => true, roles: () => c.roles || null, getBackend: () => ({ id: 'decision-service', wording: 'standard',
              decide: async () => { throw new Error('decision service must not be asked'); } }),
            fallback: async (m) => serverRequire('auto-router.cjs').createAutoRouter({}).heuristicWantsSmart(m) ? 'smart' : 'fast',
            log: (entry) => logs.push(['route', entry]) }).classifyWithDetails(msg) : async (msg) => {
            const ar = serverRequire('auto-router.cjs').createAutoRouter({});
            if (c.roles && c.roles.code && ar.heuristicWantsCode(msg)) return { role: 'code', routingDecision: null };
            if (ar.heuristicWantsSmart(msg)) return { role: 'smart', routingDecision: null };
            return { role: 'fast', routingDecision: null };
          },
          servedCatalogue: async () => c.catalogue || [{ name: 'good', loaded: true, labels: [] }],
          modelsInstalled: async () => c.catalogue || [{ name: 'good', loaded: true, labels: [] }],
          missingRoles, staleRolesError,
          visionProbe: { supportsImages: async () => false },
          visionDescriptions: new Map(),
          skillsIndexFor: () => [],
          chatSkillRouter: { select: async () => ({ loaded: [] }) },
          chatToolRouter: { select: async (ids) => ({ ids, routed: false }) },
          chatFramingEnabled: () => c.chatFraming === true,
          freeChats: () => freeChats,
          DEFAULT_TOOLBOXES: ['core'], CONNECTOR_BOXES: new Set(['gdrive']),
          connectedBoxes: () => [],
          allToolboxes: () => [coreBox],
          resolveTools: tb.resolveTools,
          isWriteTool: () => false,
          executeToolCall: async () => 'unused',
          oauthServerIds: () => new Set(), accountReady: () => false,
          chatWideApproved: () => false, awaitApproval: async () => 'deny',
          recordUsage() {}, recordToolUse() {},
          sourceJobs: { settle: async () => ({ notReady: [], aborted: false }) },
          chatTitles: { save() {}, autoNamed: () => true },
          grantContext: async () => ({ holder: { kind: 'absent' } }),
          routingModes: c.routingModes ? { enabled: () => true, settings: () => ({ mode: null, whenSensitive: 'ask', cloud: { providerId: '' } }),
            sensitivity: async () => { throw new Error('sensitivity must not be asked'); }, log: (e) => logs.push(['routing', e]) } : { enabled: () => false },
          toolGate: c.toolGate ? serverRequire('tool-gate.cjs').createToolGate({ enabled: () => true, isWriteTool: () => false,
            decide: async () => { throw new Error('decision service must not be asked'); }, log: (entry) => logs.push(['tool-gate', entry]) }) : null,
          brainContext: { enabled: () => false, chats: () => [], read: () => null, maxChars: () => 2000 },
          nativeHandoff: { requested: () => true, capabilities: () => new Set(['skills', 'once', 'turn-fence']), supervising: () => false },
        });

        const res = new EventEmitter();
        res.status = 200; res.chunks = []; res.headersSent = false; res.writableEnded = false;
        res.writeHead = (s) => { res.status = s; res.headersSent = true; };
        res.write = (chunk) => { res.chunks.push(String(chunk)); };
        res.end = () => { res.writableEnded = true; };
        const req = { headers: { 'x-noevia-chat-handoff': handoffSecret, 'x-noevia-chat-handoff-caps': 'skills,once,turn-fence' } };
        await handler.handleChat(req, res, c.body, { user: { id: 'qa-user', role: 'admin' } });
        const lines = res.chunks.join('').split('\n').map((l) => l.replace(/^data:\s*/, '').trim()).filter((l) => l.startsWith('{')).map((l) => JSON.parse(l));
        const prepared = lines.find((e) => e.type === 'prepared') || null;
        const meta = lines.find((e) => e.type === 'meta') || null;
        // port-6g: the token core handed off is its registry's newest for the chat (turn-fence.cjs), the one the
        // native op answers for a turn the front prepares itself.
        const fence = prepared?.chat?.turnFence ?? null;
        const fenceLatest = fence === null || typeof c.body.chatId !== 'string' ? null
          : serverRequire('turn-fence.cjs').latest('qa-user', serverRequire('chat-lists.cjs').safeChatId(c.body.chatId), fence);
        return { name: c.name, wsDir, status: res.status, jsonBody: res.jsonBody || null, prepared, logs, meta, fence, fenceLatest, saves };
      }

      const cases = [
        { name: 'auto_fast', roles: { fast: 'good', smart: 'good', code: 'good' }, lastLoaded: 'good', body: { chatId: 'c1', message: 'hi there', history: [] } },
        { name: 'auto_code', roles: { fast: 'good', smart: 'good', code: 'good' }, lastLoaded: 'good', body: { chatId: 'c2', message: 'Fix this bug:\n```rust\nfn main() { panic!(); }\n```', history: [] } },
        { name: 'manual_default', roles: null, lastLoaded: 'good', body: { chatId: 'c3', message: 'hello manual', history: [] } },
        { name: 'framed_free', chatFraming: true, freeChats: [{ id: 'c4', title: 'QA', frame: { kind: 'search', tags: ['t1'], links: [], confirmed: true, source: 'user' } }], roles: { fast: 'good', smart: 'good' }, lastLoaded: 'good', body: { chatId: 'c4', message: 'find something', history: [] } },
        { name: 'project_files', roles: null, lastLoaded: 'good', projects: [{ id: 'p1', name: 'P1', routing: 'manual', model: 'good', files: [{ name: 'notes.md', content: 'QA alpha text.' }] }], body: { projectId: 'p1', chatId: 'pc1', message: 'Check notes.md please', history: [] } },
        { name: 'context_project', roles: { fast: 'good', smart: 'good' }, lastLoaded: 'good', projects: [{ id: 'cowork-chat-context-c6', name: 'Ctx', files: [{ name: 'a.txt', content: 'QA ctx text.' }] }], body: { spaceId: 'free', chatId: 'c6', message: 'Read a.txt', history: [] } },
        { name: 'gated_no_tools', toolGate: true, routingModes: true, systemOne: true, roles: null, lastLoaded: 'good', projects: [{ id: 'p8', name: 'P8', routing: 'manual', model: 'good', toolsMode: 'manual', toolboxes: [], files: [] }], body: { projectId: 'p8', chatId: 'pc8', message: 'hello gated', history: [] } },
        { name: 'system_one_precheck', toolGate: true, routingModes: true, systemOne: true, roles: { fast: 'good', smart: 'good' }, lastLoaded: 'good', projects: [{ id: 'p9', name: 'P9', routing: 'auto', toolsMode: 'manual', toolboxes: [], files: [] }], body: { projectId: 'p9', chatId: 'pc9', message: 'tell me a joke', history: [] } },
        { name: 'new_project_chat', roles: null, lastLoaded: 'good', projects: [{ id: 'p10', name: 'P10', routing: 'manual', model: 'good', toolsMode: 'manual', toolboxes: [], files: [] }], body: { projectId: 'p10', message: 'hello new chat', history: [] } },
        { name: 'refuse_missing_project', roles: null, lastLoaded: 'good', projects: [], body: { projectId: 'missing', chatId: 'pm', message: 'hi', history: [] } },
        { name: 'refuse_no_model', roles: null, lastLoaded: null, body: { chatId: 'c7', message: 'hi', history: [] } },
        // port-18: the Compact action (compactOnly), its refusal without a chat id.
        { name: 'compact_manual', roles: null, lastLoaded: 'good', body: {"chatId":"c11","compactOnly":true,"message":"","history":[{"role":"user","content":"QA synthetic: first ask"},{"role":"assistant","content":"QA synthetic: first answer"}]} },
        { name: 'compact_auto', roles: { fast: 'good', smart: 'good', code: 'good' }, lastLoaded: 'good', body: {"chatId":"c12","compactOnly":true,"message":"","history":[{"role":"user","content":"QA synthetic: first ask"},{"role":"assistant","content":"QA synthetic: first answer"}]} },
        { name: 'compact_framed', chatFraming: true, freeChats: [{ id: 'c13', title: 'QA', frame: { kind: 'search', tags: ['t1'], links: [], confirmed: true, source: 'user' } }], roles: { fast: 'good', smart: 'good' }, lastLoaded: 'good', body: {"chatId":"c13","compactOnly":true,"message":"","history":[{"role":"user","content":"QA synthetic: first ask"},{"role":"assistant","content":"QA synthetic: first answer"}]} },
        { name: 'compact_project_gated', toolGate: true, routingModes: true, projects: [{ id: 'p14', name: 'P14', routing: 'manual', model: 'good', toolsMode: 'manual', toolboxes: [], files: [] }], roles: null, lastLoaded: 'good', body: {"projectId":"p14","chatId":"pc14","compactOnly":true,"message":"","history":[{"role":"user","content":"QA synthetic: first ask"},{"role":"assistant","content":"QA synthetic: first answer"}]} },
        { name: 'refuse_compact_no_chat', roles: null, lastLoaded: 'good', body: { compactOnly: true, message: '', history: [] } },
      ];

      (async () => {
        const out = [];
        for (const c of cases) out.push(await runCase(c));
        process.stdout.write(JSON.stringify({ dir, coreBox, out }));
        process.exit(0);
      })().catch((err) => { console.error(err); process.exit(1); });
    "#;

    let output = std::process::Command::new("node")
        .arg("-e")
        .arg(script)
        .arg(&core)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("node must run chat prepare parity oracle");
    assert!(
        output.status.success(),
        "node oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed = js_json::wtf16::parse(&String::from_utf8(output.stdout).unwrap()).unwrap();
    let tmp_dir = parsed.get("dir").as_str().unwrap().to_owned();
    let core_box = parsed.get("coreBox");
    let tb = chat_prepare::toolboxes::Toolbox {
        id: core_box.get("id").as_str().unwrap().to_owned(),
        label: core_box.get("label").as_str().unwrap_or("Core").to_owned(),
        source: "builtin".to_owned(),
        in_app: true,
        server: None,
        tools: match core_box.get("tools") {
            js_json::JValue::Arr(a) => a.clone(),
            _ => Vec::new(),
        },
        reads: match core_box.get("reads") {
            js_json::JValue::Arr(a) => a
                .iter()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect(),
            _ => Vec::new(),
        },
    };
    let tools = noevia_server::chat_prepare_shadow::Tools {
        boxes: vec![tb],
        writes: Default::default(),
        in_app: Default::default(),
    };
    let js_json::JValue::Arr(results) = parsed.get("out") else {
        panic!("expected out array");
    };
    let mut matched = 0usize;
    for r in results {
        let name = r.get("name").as_str().unwrap();
        let status = r.get("status").as_num().unwrap() as u16;
        if name == "refuse_missing_project" {
            assert_eq!(status, 404, "{name}");
            assert_eq!(
                r.get("jsonBody").get("error").as_str(),
                Some("no such project")
            );
            continue;
        }
        if name == "refuse_compact_no_chat" {
            assert_eq!(status, 400, "{name}");
            assert_eq!(
                r.get("jsonBody").get("error").as_str(),
                Some("Choose an ordinary chat to compact")
            );
            continue;
        }
        if name == "refuse_no_model" {
            assert_eq!(status, 400, "{name}");
            assert_eq!(
                r.get("jsonBody").get("error").as_str(),
                Some("no model selected and none loaded — pick one in the model popup")
            );
            continue;
        }
        let ws_dir = Path::new(r.get("wsDir").as_str().unwrap());
        let frame = r.get("prepared");
        assert!(frame.is_object(), "{name}: expected prepared frame");
        if name == "new_project_chat" {
            port10_new_chat_checks(r);
        } else {
            assert_eq!(r.get("saves"), &js_json::JValue::Arr(Vec::new()), "{name}");
        }
        // port-6g: core hands off its newest-turn token (32 hex) and it is still the chat's newest.
        let fence = frame.get("chat").get("turnFence").as_str().unwrap_or("");
        // port-10: an id-less turn's fence is keyed on no chat; core hands none off (as the native op).
        assert!(
            (name == "new_project_chat" && fence.is_empty())
                || fence.len() == 32
                    && fence
                        .bytes()
                        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
            "{name}: chat.turnFence {fence:?}"
        );
        if name != "new_project_chat" {
            assert_eq!(r.get("fenceLatest").as_bool(), Some(true), "{name}");
        }
        port6d_oracle_checks(name, r);
        if name.starts_with("compact_") {
            port18_compact_checks(name, r);
        }
        let body_json = match name {
            "auto_fast" => r#"{"chatId":"c1","message":"hi there","history":[]}"#,
            "auto_code" => {
                r#"{"chatId":"c2","message":"Fix this bug:\n```rust\nfn main() { panic!(); }\n```","history":[]}"#
            }
            "manual_default" => r#"{"chatId":"c3","message":"hello manual","history":[]}"#,
            "framed_free" => r#"{"chatId":"c4","message":"find something","history":[]}"#,
            "project_files" => {
                r#"{"projectId":"p1","chatId":"pc1","message":"Check notes.md please","history":[]}"#
            }
            "context_project" => {
                r#"{"spaceId":"free","chatId":"c6","message":"Read a.txt","history":[]}"#
            }
            "gated_no_tools" => {
                r#"{"projectId":"p8","chatId":"pc8","message":"hello gated","history":[]}"#
            }
            "system_one_precheck" => {
                r#"{"projectId":"p9","chatId":"pc9","message":"tell me a joke","history":[]}"#
            }
            "new_project_chat" => r#"{"projectId":"p10","message":"hello new chat","history":[]}"#,
            "compact_manual" => {
                r#"{"chatId":"c11","compactOnly":true,"message":"","history":[{"role":"user","content":"QA synthetic: first ask"},{"role":"assistant","content":"QA synthetic: first answer"}]}"#
            }
            "compact_auto" => {
                r#"{"chatId":"c12","compactOnly":true,"message":"","history":[{"role":"user","content":"QA synthetic: first ask"},{"role":"assistant","content":"QA synthetic: first answer"}]}"#
            }
            "compact_framed" => {
                r#"{"chatId":"c13","compactOnly":true,"message":"","history":[{"role":"user","content":"QA synthetic: first ask"},{"role":"assistant","content":"QA synthetic: first answer"}]}"#
            }
            "compact_project_gated" => {
                r#"{"projectId":"p14","chatId":"pc14","compactOnly":true,"message":"","history":[{"role":"user","content":"QA synthetic: first ask"},{"role":"assistant","content":"QA synthetic: first answer"}]}"#
            }
            _ => unreachable!(),
        };
        let rows = (js_json::JValue::Undefined, js_json::JValue::Undefined);
        let facts = noevia_server::chat_prepare_shadow::Facts {
            time_zone: "UTC",
            flags: noevia_server::chat_prepare_shadow::Flags {
                chat_framing: Some(name == "framed_free" || name == "compact_framed"),
                brain_context: Some(false),
            },
            tools: Some(&tools),
            settings: Some(&rows),
            last_loaded: Some("good"),
        };
        let verdict = noevia_server::chat_prepare_shadow::run_extended(
            ws_dir,
            body_json.as_bytes(),
            frame,
            facts,
            None,
            None,
        );
        assert_eq!(
            verdict,
            chat_prepare::shadow::Verdict::Match,
            "oracle mismatch on {name}: {}",
            verdict.line()
        );
        matched += 1;
    }
    let _ = std::fs::remove_dir_all(&tmp_dir);
    assert_eq!(
        matched, 13,
        "all 13 live Core turns must match byte-for-byte"
    );
}

/// port-18: what core hands off for the Compact action, beside the shadow's match: the frame says
/// `compactOnly` and no record, the replay ends on the history (no new user turn), a confirmed chat
/// frame gives no block, nothing is retrieved (no `sources`), no decision call is logged (the tool gate
/// does not run), and no chat-list entry is made.
fn port18_compact_checks(name: &str, r: &js_json::JValue) {
    use js_json::JValue;
    let frame = r.get("prepared");
    assert_eq!(
        frame.get("turn").get("compactOnly"),
        &JValue::Bool(true),
        "{name}"
    );
    assert_eq!(
        frame.get("turn").get("record"),
        &JValue::Bool(false),
        "{name}"
    );
    assert_eq!(
        frame.get("turn").get("message").as_str(),
        Some(""),
        "{name}"
    );
    let JValue::Arr(msgs) = frame.get("messages") else {
        panic!("{name}: messages");
    };
    assert_eq!(
        msgs.last().and_then(|m| m.get("role").as_str()),
        Some("assistant"),
        "{name}: the replay ends on the history"
    );
    let system = msgs
        .first()
        .and_then(|m| m.get("content").as_str())
        .unwrap_or("");
    assert!(!system.contains("t1"), "{name}: no frame block");
    assert!(frame.get("gate").is_nullish(), "{name}: no gate");
    assert_eq!(
        r.get("logs"),
        &JValue::Arr(Vec::new()),
        "{name}: no decision logs"
    );
    assert_eq!(
        r.get("saves"),
        &JValue::Arr(Vec::new()),
        "{name}: no chat-list entry"
    );
}

fn decision_lines(f: &TestFront) -> String {
    std::fs::read_to_string(f._dir.path().join("system-one-decisions.jsonl")).unwrap_or_default()
}

fn node_turned(f: &TestFront) -> bool {
    f.node
        .hits
        .lock()
        .unwrap()
        .iter()
        .any(|h| h == "POST /internal/chat/turn")
}

/// port-6d, run by the main native test once its front is up: the admission latch is process-wide and the first
/// install wins, so this second front relies on the one that test installs.
async fn tool_gate_routing_modes_and_system_one_native_where_core_makes_no_call() {
    // port-6d: with toolGate, routingModes and systemOneRouting all on, a turn is native when core
    // would make no decision-service call for it: no tools resolved (the gate's `no-tools`), no routing
    // mode in force, and System One's precheck (or a manual turn). The rest still defers.
    let f = spawn_front(
        true,
        true,
        false,
        &[
            ("NOEVIA_FEATURE_TOOL_GATE", "1"),
            ("NOEVIA_FEATURE_ROUTING_MODES", "1"),
            ("NOEVIA_FEATURE_SYSTEM_ONE_ROUTING", "1"),
            ("COWORK_DECISION_URL", "http://127.0.0.1:18040"),
        ],
    )
    .await;
    std::fs::write(
        f.user_dir.join(server_projects::store::PROJECTS_FILE),
        r#"{"projects":[
          {"id":"qa-proj-notools","name":"QA none","routing":"manual","model":"good","toolsMode":"manual","toolboxes":[],"files":[]},
          {"id":"qa-proj-auto","name":"QA auto","routing":"auto","toolsMode":"manual","toolboxes":[],"files":[]},
          {"id":"qa-proj-rm","name":"QA rm","routing":"auto","toolsMode":"manual","toolboxes":[],"files":[],"routingMode":{"mode":"local"}}
        ]}"#,
    )
    .unwrap();

    // Manual turn, no tools: native, and the gate's no-tools decision is logged as core logs it.
    let (st, body) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"projectId":"qa-proj-notools","chatId":"qa-6d-1","message":"QA synthetic: hi","history":[]}"#,
    )
    .await;
    assert_eq!(st, 200, "{body}");
    assert!(!node_turned(&f), "no-tools turn is native");
    let log = decision_lines(&f);
    assert!(
        log.contains(r#""kind":"tool-gate""#) && log.contains(r#""reason":"no-tools""#),
        "{log}"
    );

    // port-6e: a free chat offers tools: the gate's Stage 2 asks the decision service natively; nothing
    // listens there, so it falls back to no tool (as core: no-backend-answered, cause network).
    let (st, body) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"chatId":"qa-6d-2","message":"QA synthetic: hi","history":[]}"#,
    )
    .await;
    assert_eq!(st, 200, "{body}");
    assert!(!node_turned(&f), "a gated turn with tools is native now");
    let log = decision_lines(&f);
    assert!(
        log.contains(r#""reason":"no-backend-answered""#) && log.contains(r#""cause":"network""#),
        "{log}"
    );

    // Automatic, no mode set, System One precheck (a plainly simple ask): native, Fast, logged.
    std::fs::write(
        f.user_dir.join("auto-roles.json"),
        r#"{"fast":"good","smart":"good"}"#,
    )
    .unwrap();
    f.node.hits.lock().unwrap().clear();
    let (st, body) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"projectId":"qa-proj-auto","chatId":"qa-6d-3","message":"tell me a joke","history":[]}"#,
    )
    .await;
    assert_eq!(st, 200, "{body}");
    assert!(!node_turned(&f), "precheck turn is native");
    // Automatic Fast with no project effort: thinking off, as core (fastRouteThinkingOff).
    assert!(!body.contains("thinkingCap"), "{body}");
    let log = decision_lines(&f);
    assert!(
        log.contains(r#""kind":"route""#) && log.contains(r#""precheck":true"#),
        "{log}"
    );

    // port-6e: a message System One asks the decision service about is native; the unanswered call
    // falls back to the auto router's rules, logged as core logs it.
    let (st, body) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"projectId":"qa-proj-auto","chatId":"qa-6d-4","message":"QA synthetic: explain step by step why the sky is blue, compare it with sunsets and reason it through in detail","history":[]}"#,
    )
    .await;
    assert_eq!(st, 200, "{body}");
    assert!(!node_turned(&f), "a System One decision is native now");
    let log = decision_lines(&f);
    assert!(
        log.contains(r#""selected":"legacy""#)
            && log.contains(r#""fellBack":"no-backend-answered""#),
        "{log}"
    );
    assert!(body.contains(r#""fallbackCause":"network""#), "{body}");
    f.node.hits.lock().unwrap().clear();

    // port-22: the unanswered decision call falls back to the rules, which Ask: the classifier is asked
    // natively (once, at the engine), its non-verdict reply fails open to Fast, as core.
    f.engine.chat_requests.lock().unwrap().clear();
    let (st, body) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"projectId":"qa-proj-auto","chatId":"qa-22-1","message":"QA synthetic: tell me about kettles","history":[]}"#,
    )
    .await;
    assert_eq!(st, 200, "{body}");
    assert!(!node_turned(&f), "a classifier ask is native now");
    let asked: Vec<_> = f
        .engine
        .chat_requests
        .lock()
        .unwrap()
        .iter()
        .filter(|v| {
            [
                chat_prepare::router::SYSTEM_PROMPT,
                chat_prepare::router::SYSTEM_PROMPT_CODE,
            ]
            .contains(&v["messages"][0]["content"].as_str().unwrap_or(""))
        })
        .cloned()
        .collect();
    assert_eq!(asked.len(), 1, "one classifier request");
    assert_eq!(asked[0]["model"], "good");
    assert_eq!(asked[0]["chat_template_kwargs"]["enable_thinking"], false);
    assert!(body.contains(r#""effectiveRole":"fast""#), "{body}");
    f.node.hits.lock().unwrap().clear();

    // A project routing mode, then an account routing mode, defer.
    for (payload, file) in [
        (
            r#"{"projectId":"qa-proj-rm","chatId":"qa-6d-5","message":"tell me a joke","history":[]}"#,
            false,
        ),
        (
            r#"{"projectId":"qa-proj-auto","chatId":"qa-6d-6","message":"tell me a joke","history":[]}"#,
            true,
        ),
    ] {
        if file {
            std::fs::write(f.user_dir.join("routing-mode.json"), r#"{"mode":"local"}"#).unwrap();
        }
        f.node.hits.lock().unwrap().clear();
        let (st, body) = post_chat(f.addr, Some(&f.jar), Some(&f.csrf), payload).await;
        assert_eq!(st, 503, "{payload} -> {body}");
        assert!(node_turned(&f), "routing mode defers: {payload}");
    }
}

/// port-6d: what core did on the gated turns, against what the native prepare writes for them: the
/// handoff (no `gate`), no decision-service call (the stubs throw), the gate log `no-tools` and System
/// One's precheck log, byte for byte as chat_prepare_native builds them, and the precheck's
/// routingDecision as chat_prepare::system_one builds it.
fn port6d_oracle_checks(name: &str, r: &js_json::JValue) {
    use js_json::JValue;
    let logs = match r.get("logs") {
        JValue::Arr(a) => a.clone(),
        _ => Vec::new(),
    };
    let at = |l: &JValue, i: usize| match l {
        JValue::Arr(a) => a.get(i).cloned().unwrap_or(JValue::Null),
        _ => JValue::Null,
    };
    let kinds: Vec<String> = logs
        .iter()
        .map(|l| at(l, 0).as_str().unwrap_or("").to_owned())
        .collect();
    let entry = |kind: &str| {
        logs.iter()
            .find(|l| at(l, 0).as_str() == Some(kind))
            .map(|l| {
                let mut e = at(l, 1);
                // the gate's elapsed time is measured, not compared
                if let JValue::Obj(items) = &mut e {
                    for (k, v) in items.iter_mut() {
                        if k == "ms" && kind == "tool-gate" {
                            *v = JValue::Num(0.0);
                        }
                    }
                }
                chat_turn::js::stringify(&e)
            })
    };
    match name {
        "gated_no_tools" => {
            assert!(
                r.get("prepared").get("gate").is_nullish(),
                "{name}: no gate"
            );
            assert_eq!(kinds, vec!["tool-gate"], "{name}: core logs only the gate");
            assert_eq!(
                entry("tool-gate").as_deref(),
                Some(
                    r#"{"event":"decision","source":"none","tool":"none","mode":null,"confidence":null,"offered":0,"ms":0,"reason":"no-tools"}"#
                ),
                "{name}"
            );
        }
        "system_one_precheck" => {
            assert!(
                r.get("prepared").get("gate").is_nullish(),
                "{name}: no gate"
            );
            assert_eq!(kinds, vec!["route", "tool-gate"], "{name}: route then gate");
            assert_eq!(
                entry("route").as_deref(),
                Some(
                    r#"{"selected":"fast","options":2,"margin":null,"ms":0,"fellBack":null,"cause":null,"precheck":true}"#
                ),
                "{name}"
            );
            let roles = js_json::wtf16::parse(r#"{"fast":"good","smart":"good"}"#).unwrap();
            let wording = JValue::from("standard");
            let id = JValue::from("decision-service");
            let router = chat_prepare::system_one::Router {
                roles: &roles,
                enabled: true,
                backend: Some(chat_prepare::system_one::Backend {
                    id: &id,
                    wording: &wording,
                }),
                precheck: true,
                deadline_ms: chat_prepare::system_one::DECISION_DEADLINE_DEFAULT_MS,
                service_models: &[],
            };
            let chat_prepare::system_one::Start::Simple(c) = router.start("tell me a joke") else {
                panic!("{name}: expected the precheck");
            };
            assert_eq!(
                chat_turn::js::stringify(r.get("meta").get("routingDecision")),
                chat_turn::js::stringify(&c.decision),
                "{name}: routingDecision"
            );
        }
        _ => assert!(kinds.is_empty(), "{name}: no decision logs"),
    }
}

/// port-6g (noevia-rs#566): every natively prepared turn with a chat asks core's registry for its
/// turn fence (op `turn-fence`, once, with only the account, the chat as core keys it and a 32-hex
/// turn id), as chat.cjs starts one for every turn (a newer turn ends an older turn's late
/// approvals). A turn without writes is still served when core cannot answer (an older core). The
/// write-turn branch (defer `turn-fence`) is the unit test port6g_turn_fence_helpers_fail_closed and
/// the sandbox scenario (a Drive-like write toolbox needs a connected account).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_turns_take_core_s_turn_fence() {
    let f = spawn_front(true, true, true, &[]).await;
    let (st, sse) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"chatId":"qa-fchat.1","message":"QA synthetic: hi","history":[]}"#,
    )
    .await;
    assert_eq!(st, 200, "{sse}");
    assert!(
        f.node.hits.lock().unwrap().is_empty(),
        "{:?}",
        *f.node.hits.lock().unwrap()
    );
    {
        let fences = f.node.fences.lock().unwrap();
        assert_eq!(fences.len(), 1, "{fences:?}");
        let asked = &fences[0];
        assert_eq!(
            asked["chat"], "qa-fchat1",
            "the chat as core keys it (safeChatId)"
        );
        assert!(asked["user"].as_str().is_some_and(|u| !u.is_empty()));
        let turn = asked["turn"].as_str().unwrap();
        assert!(turn.len() == 32 && turn.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        assert_eq!(
            asked.as_object().unwrap().len(),
            3,
            "user, chat and turn only: {asked}"
        );
    }

    // Core cannot answer: a turn without writes is served as before.
    f.node.fence_ok.store(false, Ordering::SeqCst);
    let (st, sse) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"chatId":"qa-fchat-2","message":"QA synthetic: hi again","history":[]}"#,
    )
    .await;
    assert_eq!(st, 200, "{sse}");
    assert_eq!(f.node.fences.lock().unwrap().len(), 2);
    assert!(f.node.hits.lock().unwrap().is_empty());

    // No chat: nothing to fence, nothing asked.
    let (st, sse) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"message":"QA synthetic: no chat","history":[]}"#,
    )
    .await;
    assert_eq!(st, 200, "{sse}");
    assert_eq!(f.node.fences.lock().unwrap().len(), 2);
}

/// Chat executor slice 2, step D (`NOEVIA_RUST_CHAT_FENCE=1` beside `NOEVIA_RUST_TURN_FENCE=1`): the native prepare
/// takes the turn's token from this front's own fence owner. Node's `turn-fence` op is never asked (a Node-off
/// front has no one to ask), the turn is still served natively, and the token is the owner's newest for the chat
/// as core keys it. Without TURN_FENCE there is no owner: the switch is inert and Node's op is asked as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_turns_mint_their_fence_in_process_under_chat_fence() {
    let f = spawn_front(
        true,
        true,
        true,
        &[
            ("NOEVIA_RUST_TURN_FENCE", "1"),
            ("NOEVIA_RUST_CHAT_FENCE", "1"),
        ],
    )
    .await;
    let (st, sse) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"chatId":"qa-fchat.1","message":"QA synthetic: hi","history":[]}"#,
    )
    .await;
    assert_eq!(st, 200, "{sse}");
    assert!(sse.contains(r#""type":"done""#), "{sse}");
    // The owner's startup gate may tell Node the fences closed (a loopback push, answered or not); nothing else.
    assert!(
        f.node
            .hits
            .lock()
            .unwrap()
            .iter()
            .all(|h| h == "POST /internal/chat/turn-fence/closed"),
        "{:?}",
        *f.node.hits.lock().unwrap()
    );
    assert!(
        f.node.fences.lock().unwrap().is_empty(),
        "Node's turn-fence op is not asked: {:?}",
        *f.node.fences.lock().unwrap()
    );
    let owner = f.app.turn_fences.as_ref().unwrap();
    assert_eq!(owner.size(), 1, "the turn's token is the owner's");
    // A turn without a chat has nothing to fence.
    let (st, _) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"message":"QA synthetic: no chat","history":[]}"#,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(owner.size(), 1);

    // CHAT_FENCE without TURN_FENCE: no owner, inert; Node's op answers as before.
    let g = spawn_front(true, true, true, &[("NOEVIA_RUST_CHAT_FENCE", "1")]).await;
    assert!(g.app.turn_fences.is_none());
    let (st, sse) = post_chat(
        g.addr,
        Some(&g.jar),
        Some(&g.csrf),
        r#"{"chatId":"qa-fchat-2","message":"QA synthetic: hi","history":[]}"#,
    )
    .await;
    assert_eq!(st, 200, "{sse}");
    assert_eq!(g.node.fences.lock().unwrap().len(), 1);
}

/// port-18: the Compact action is prepared natively: a free chat's compaction streams core's pre-handoff
/// events, then the executor's forced fit ends it with `done` (no round, so the engine is never asked
/// to answer, no title, no `sources`), with nothing from Node. Core's refusals (no chat id), a
/// `compactOnly` that is truthy but not `true`, and a compaction of a project with knowledge files go
/// to core.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compact_turn_is_native_and_core_keeps_its_refusals() {
    let f = spawn_front(true, true, true, &[]).await;
    // Warm-up, as a fresh front's first turn adopts the loaded model.
    let (st, sse) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"chatId":"qa-warm18","message":"QA synthetic: hi","history":[]}"#,
    )
    .await;
    assert_eq!(st, 200, "{sse}");
    let asked_before = f.engine.chat_requests.lock().unwrap().len();
    let (st, sse) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"chatId":"qa-compact18","compactOnly":true,"message":"","history":[{"role":"user","content":"QA synthetic: first"},{"role":"assistant","content":"QA synthetic: answer"}]}"#,
    )
    .await;
    assert_eq!(st, 200, "{sse}");
    assert!(
        f.node.hits.lock().unwrap().is_empty(),
        "a compaction must not touch Node: {:?}",
        *f.node.hits.lock().unwrap()
    );
    // The executor's forced fit (chat_turn::native, the one every handed-off compaction runs): two
    // messages hold no older exchange, so it ends with the fit refusal core sends, before any round.
    assert!(
        sse.contains("Not enough older messages to compact"),
        "{sse}"
    );
    for kind in ["meta", "telemetry", "tools_scope"] {
        assert!(
            sse.contains(&format!(r#""type":"{kind}""#)),
            "{kind}: {sse}"
        );
    }
    assert!(!sse.contains(r#""type":"sources""#), "{sse}");
    assert!(!sse.contains(r#""type":"title""#), "{sse}");
    assert!(!sse.contains(r#""type":"delta""#), "{sse}");
    // No summary call, and no round.
    assert_eq!(
        f.engine.chat_requests.lock().unwrap().len(),
        asked_before,
        "a compaction is not answered"
    );

    let projects = r#"{"projects":[{"id":"proj-qa18","name":"QA port18","routing":"manual","model":"good","toolsMode":"manual","toolboxes":[],"files":[{"name":"notes.md","content":"QA synthetic text."}]}]}"#;
    std::fs::write(f.user_dir.join("projects.json"), projects).unwrap();
    for payload in [
        // core: 400 "Choose an ordinary chat to compact"
        r#"{"compactOnly":true,"message":"","history":[]}"#,
        // truthy but not true: core prepares it as a compaction but hands off compactOnly false
        r#"{"chatId":"qa-c18b","compactOnly":1,"message":"","history":[]}"#,
        // knowledge files read for the empty message
        r#"{"projectId":"proj-qa18","chatId":"qa-c18c","compactOnly":true,"message":"","history":[]}"#,
    ] {
        f.node.hits.lock().unwrap().clear();
        let (st, body) = post_chat(f.addr, Some(&f.jar), Some(&f.csrf), payload).await;
        assert_eq!(st, 503, "{payload} -> {body}");
        assert!(node_turned(&f), "goes to core: {payload}");
    }
}

/// port-10: a project turn with no chat id is prepared natively: the turn streams with a new chat id
/// of core's shape in its meta event, and the project's chat list holds core's entry for it (one write,
/// nothing from Node). A turn core may refuse after making the chat (here: no model) goes to core with
/// nothing written.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn new_project_chat_is_native_and_writes_cores_entry_once() {
    let f = spawn_front(true, true, true, &[]).await;
    // Warm-up, as a fresh front's first turn adopts the loaded model.
    let (st, sse) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"chatId":"qa-warm","message":"QA synthetic: hi","history":[]}"#,
    )
    .await;
    assert_eq!(st, 200, "{sse}");
    let projects = r#"{"projects":[{"id":"proj-qa10","name":"QA port10","routing":"manual","model":"good","toolsMode":"manual","toolboxes":[],"files":[],"chats":[{"id":"qa-old","title":"QA old","updatedAt":5,"preview":""}],"instructionSkills":{}}]}"#;
    std::fs::write(f.user_dir.join("projects.json"), projects).unwrap();
    let (st, sse) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"projectId":"proj-qa10","message":"QA synthetic: new project chat","history":[]}"#,
    )
    .await;
    assert_eq!(st, 200, "{sse}");
    // What the engine answers is not this test's (a second turn may meet the stub's lease, #691).
    assert!(sse.contains(r#""type":"tools_scope""#), "{sse}");
    assert!(
        f.node.hits.lock().unwrap().is_empty(),
        "a new project chat must not touch Node: {:?}",
        *f.node.hits.lock().unwrap()
    );
    let meta = sse
        .lines()
        .find(|l| l.contains(r#""type":"meta""#))
        .expect("meta event");
    let meta = js_json::wtf16::parse(meta.trim().trim_start_matches("data:").trim()).unwrap();
    let id = meta.get("chatId").as_str().expect("meta chatId").to_owned();
    let rest = id.strip_prefix("p-").unwrap();
    let (ms, tail) = rest.split_once('-').unwrap();
    assert!(ms.parse::<i64>().is_ok() && tail.len() == 6, "{id}");
    let stored =
        js_json::wtf16::parse(&std::fs::read_to_string(f.user_dir.join("projects.json")).unwrap())
            .unwrap();
    let js_json::JValue::Arr(list) = stored.get("projects") else {
        panic!("projects")
    };
    let js_json::JValue::Arr(chats) = list[0].get("chats").clone() else {
        panic!("chats")
    };
    assert_eq!(chats.len(), 2, "{chats:?}");
    let entry = &chats[0];
    assert_eq!(entry.get("id").as_str(), Some(id.as_str()));
    assert_eq!(entry.get("title").as_str(), Some("New task"));
    assert_eq!(entry.get("preview").as_str(), Some(""));
    assert!(entry.get("updatedAt").as_num().is_some());
    let js_json::JValue::Obj(fields) = entry else {
        panic!("entry")
    };
    let keys: Vec<&str> = fields.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(keys, ["id", "title", "updatedAt", "preview"]);
    assert_eq!(chats[1].get("id").as_str(), Some("qa-old"));

    // An empty chat id is none too (chat.cjs `body.chatId || null`).
    let (st, sse) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"projectId":"proj-qa10","chatId":"","message":"QA synthetic: second","history":[]}"#,
    )
    .await;
    assert_eq!(st, 200, "{sse}");
    assert!(f.node.hits.lock().unwrap().is_empty());
    let stored = std::fs::read_to_string(f.user_dir.join("projects.json")).unwrap();
    assert_eq!(stored.matches("\"New task\"").count(), 2, "{stored}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn new_project_chat_refusal_goes_to_core_with_nothing_written() {
    let f = spawn_front(true, false, true, &[]).await;
    let projects = r#"{"projects":[{"id":"proj-qa10","name":"QA port10","routing":"manual","toolsMode":"manual","toolboxes":[],"files":[],"chats":[],"instructionSkills":{}}]}"#;
    std::fs::write(f.user_dir.join("projects.json"), projects).unwrap();
    let (st, _) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"projectId":"proj-qa10","message":"QA synthetic: no model","history":[]}"#,
    )
    .await;
    assert_ne!(st, 200);
    assert!(
        !f.node.hits.lock().unwrap().is_empty(),
        "the refusal must be core's"
    );
    assert_eq!(
        std::fs::read_to_string(f.user_dir.join("projects.json")).unwrap(),
        projects,
        "nothing written by the front"
    );
}

/// port-10: what core does for a project turn with no chat id, which the native preparation mirrors:
/// one `saveChats(projectId, [{ id, title: 'New task', updatedAt, preview: '' }])` with an id of the
/// shape `server_projects::chats::new_project_chat_id` makes, that id as the frame's chat id, context
/// id and key and in the meta event, while the title and `record` read `body.chatId` (none).
fn port10_new_chat_checks(r: &js_json::JValue) {
    use js_json::JValue;
    let JValue::Arr(saves) = r.get("saves") else {
        panic!("saves")
    };
    assert_eq!(saves.len(), 1, "one chat-list save");
    let JValue::Arr(call) = &saves[0] else {
        panic!("call")
    };
    assert_eq!(call[0].as_str(), Some("p10"));
    let JValue::Arr(metas) = &call[1] else {
        panic!("metas")
    };
    assert_eq!(metas.len(), 1);
    let JValue::Obj(fields) = &metas[0] else {
        panic!("meta")
    };
    let keys: Vec<&str> = fields.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(keys, ["id", "title", "updatedAt", "preview"], "core's meta");
    assert_eq!(metas[0].get("title").as_str(), Some("New task"));
    assert_eq!(metas[0].get("preview").as_str(), Some(""));
    assert!(metas[0].get("updatedAt").as_num().is_some());
    let id = metas[0].get("id").as_str().unwrap();
    let (ms, tail) = id.strip_prefix("p-").unwrap().split_once('-').unwrap();
    assert!(ms.parse::<i64>().is_ok(), "{id}");
    // Math.random().toString(36).slice(2, 8): up to six base-36 digits (ours: always six).
    assert!(
        (1..=6).contains(&tail.len())
            && tail
                .bytes()
                .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase()),
        "{id}"
    );
    let frame = r.get("prepared");
    let chat = frame.get("chat");
    for key in ["id", "contextId", "key"] {
        assert_eq!(chat.get(key).as_str(), Some(id), "chat.{key}");
    }
    assert_eq!(chat.get("title").get("chatId").as_str(), Some(""));
    assert_eq!(chat.get("title").get("listId").as_str(), Some("p10"));
    assert_eq!(chat.get("grantScope").as_str(), Some("project:p10"));
    assert_eq!(frame.get("turn").get("record"), &JValue::Bool(false));
    assert_eq!(frame.get("turn").get("projectId").as_str(), Some("p10"));
    assert_eq!(r.get("meta").get("chatId").as_str(), Some(id));
}

/// port-11: a project holding image assets. A turn that attaches none of them (`turnImageIds: []`,
/// what the web sends for a text turn) is native and reads no asset file: the engine sees the
/// unattached note. Every turn that would read or name an attached image, or that sends no
/// `turnImageIds` list (or an invalid one), goes to core.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn project_with_images_is_native_only_when_none_are_attached() {
    let f = spawn_front(true, true, true, &[]).await;
    let (st, sse) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"chatId":"qa-warm","message":"QA synthetic: hi","history":[]}"#,
    )
    .await;
    assert_eq!(st, 200, "{sse}");
    // The asset file is a symlink to a file outside the asset folder: the native turn must not read it.
    let assets = f.user_dir.join("project-assets").join("proj-qa11");
    std::fs::create_dir_all(&assets).unwrap();
    let outside = f.user_dir.join("qa-outside-secret.txt");
    std::fs::write(&outside, "QA-SECRET-NEVER-SENT").unwrap();
    std::os::unix::fs::symlink(&outside, assets.join("img-qa1")).unwrap();
    std::fs::write(assets.join("img-qa2"), b"\x89PNG\r\n\x1a\nQA").unwrap();
    let projects = r#"{"projects":[{"id":"proj-qa11","name":"QA port11","routing":"manual","model":"good","toolsMode":"manual","toolboxes":[],"files":[],"chats":[],"instructionSkills":{},"assets":[{"id":"img-qa1","name":"qa one.png","mime":"image/png"},{"id":"img-qa2","name":"qa two.png","mime":"image/png"}]}]}"#;
    std::fs::write(f.user_dir.join("projects.json"), projects).unwrap();
    f.engine.chat_requests.lock().unwrap().clear();
    let (st, sse) = post_chat(
        f.addr,
        Some(&f.jar),
        Some(&f.csrf),
        r#"{"projectId":"proj-qa11","chatId":"qa-img-none","message":"QA synthetic: text turn","history":[],"turnImageIds":[]}"#,
    )
    .await;
    assert_eq!(st, 200, "{sse}");
    assert!(sse.contains(r#""type":"tools_scope""#), "{sse}");
    assert!(
        f.node.hits.lock().unwrap().is_empty(),
        "an unattached-images turn must not touch Node: {:?}",
        *f.node.hits.lock().unwrap()
    );
    assert!(!sse.contains("QA-SECRET"), "{sse}");
    let reqs = f.engine.chat_requests.lock().unwrap().clone();
    if !reqs.is_empty() {
        let sys = all_system_text(&reqs);
        assert!(
            sys.contains(r#"This project has image sources ("qa one.png", "qa two.png") that are not attached to this message."#),
            "{sys}"
        );
        let all = serde_json::to_string(&reqs).unwrap();
        assert!(
            !all.contains("QA-SECRET") && !all.contains("image_url"),
            "{all}"
        );
    }
    for payload in [
        // attaches a symlinked file / a plain file / a missing one
        r#"{"projectId":"proj-qa11","chatId":"qa-img-1","message":"look","history":[],"turnImageIds":["img-qa1"]}"#,
        r#"{"projectId":"proj-qa11","chatId":"qa-img-2","message":"look","history":[],"turnImageIds":["img-qa2"]}"#,
        // no list: every image rides along
        r#"{"projectId":"proj-qa11","chatId":"qa-img-3","message":"look","history":[]}"#,
    ] {
        f.node.hits.lock().unwrap().clear();
        let (st, body) = post_chat(f.addr, Some(&f.jar), Some(&f.csrf), payload).await;
        assert_eq!(st, 503, "{payload} -> {body}");
        assert!(
            f.node
                .hits
                .lock()
                .unwrap()
                .iter()
                .any(|h| h == "POST /internal/chat/turn"),
            "must defer to Node: {payload}"
        );
    }
    // Invalid lists: the front's own 400 (core's chat-mode.cjs check), before any preparation.
    for payload in [
        r#"{"projectId":"proj-qa11","chatId":"qa-img-4","message":"look","history":[],"turnImageIds":"img-qa2"}"#,
        r#"{"chatId":"qa-img-5","message":"look","history":[],"turnImageIds":[""]}"#,
    ] {
        let (st, body) = post_chat(f.addr, Some(&f.jar), Some(&f.csrf), payload).await;
        assert_eq!(st, 400, "{payload} -> {body}");
    }
}
