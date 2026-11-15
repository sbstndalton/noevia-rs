//! The front-hosted in-app MCP listener (inapp_server.rs) over real sockets: a fake core listener that
//! records what reaches it, fake answers for the project tools, tokens minted as core mints them.
//! Every wait has a deadline.
#![cfg(feature = "rust-storage-reads")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use js_json::JValue;
use mcp_internal::{Invoke, Mint};
use noevia_server::inapp_server::{self, Answers, Config, Listener, UNREACHABLE};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const KEY: &[u8] = b"qa-inapp-listener-key-0123456789";
const DEADLINE: Duration = Duration::from_secs(10);

/// What the fake core saw: target, `Authorization`, body.
type Seen = Arc<Mutex<Vec<(String, Option<String>, String)>>>;

/// A core listener stand-in: answers every request `status` with `body`, recording it.
async fn fake_core(status: u16, body: &'static str) -> (SocketAddr, Seen) {
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    let seen: Seen = Arc::default();
    let log = Arc::clone(&seen);
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = socket.accept().await else {
                return;
            };
            let log = Arc::clone(&log);
            tokio::spawn(async move {
                let service = service_fn(move |req: Request<hyper::body::Incoming>| {
                    let log = Arc::clone(&log);
                    async move {
                        let target = req.uri().to_string();
                        let auth = req
                            .headers()
                            .get("authorization")
                            .map(|v| v.to_str().unwrap().to_owned());
                        let text = req.into_body().collect().await.unwrap().to_bytes();
                        log.lock().unwrap().push((
                            target,
                            auth,
                            String::from_utf8(text.to_vec()).unwrap(),
                        ));
                        let mut res = Response::new(Full::new(Bytes::from_static(body.as_bytes())));
                        *res.status_mut() = hyper::StatusCode::from_u16(status).unwrap();
                        res.headers_mut().insert(
                            "content-type",
                            hyper::header::HeaderValue::from_static("application/json; charset=qa"),
                        );
                        Ok::<_, Infallible>(res)
                    }
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    (addr, seen)
}

/// Fake answers: which tools are native, whether a key is loaded, the answer, and the calls made.
#[derive(Default)]
struct Fake {
    no_key: bool,
    not_native: Vec<&'static str>,
    leave_to_core: bool,
    calls: Mutex<Vec<(Invoke, bool)>>,
}

impl Answers for Fake {
    fn key(&self) -> Option<Vec<u8>> {
        (!self.no_key).then(|| KEY.to_vec())
    }

    fn native(&self, name: &str) -> bool {
        !self.not_native.contains(&name)
    }

    fn answer(&self, invoke: &Invoke, write: bool) -> Option<JValue> {
        self.calls.lock().unwrap().push((invoke.clone(), write));
        if self.leave_to_core {
            return None;
        }
        Some(JValue::obj([(
            "content",
            JValue::Arr(vec![JValue::obj([
                ("type", JValue::from("text")),
                ("text", JValue::from(format!("qa answer of {}", invoke.name))),
            ])]),
        )]))
    }
}

struct Rig {
    addr: SocketAddr,
    seen: Seen,
    fake: Arc<Fake>,
    _stop: tokio::sync::oneshot::Sender<()>,
}

async fn rig_with(fake: Fake, core: Option<(u16, &'static str)>) -> Rig {
    let (core_addr, seen) = match core {
        Some((status, body)) => fake_core(status, body).await,
        // A port nothing listens on: bind one, then drop it.
        None => {
            let s = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            (s.local_addr().unwrap(), Seen::default())
        }
    };
    let socket = mcp_internal::listener::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let addr = socket.local_addr().unwrap();
    let fake = Arc::new(fake);
    let answers: Arc<dyn Answers> = fake.clone();
    let config = Config {
        addr,
        core_origin: format!("http://{core_addr}"),
        path: "/mcp".into(),
    };
    let listener = Arc::new(Listener::new(answers, config).unwrap());
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(inapp_server::run(socket, listener, async move {
        let _ = rx.await;
    }));
    Rig {
        addr,
        seen,
        fake,
        _stop: tx,
    }
}

async fn rig(fake: Fake) -> Rig {
    rig_with(fake, Some((200, r#"{"jsonrpc":"2.0","id":1,"result":{"from":"core"}}"#))).await
}

fn token(uid: &str, pid: Option<&str>, write: bool, target: Option<&str>, jti: &str) -> String {
    mcp_internal::mint(
        KEY,
        &Mint {
            uid: Some(uid),
            pid,
            write,
            target,
            ..Mint::default()
        },
        jti,
        mcp_internal::listener::now_ms(),
    )
}

fn call(id: u32, name: &str, args: &str) -> String {
    format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"{name}","arguments":{args}}}}}"#)
}

/// (status, content-type, body)
async fn send(
    addr: SocketAddr,
    method: &str,
    path: &str,
    auth: Option<&str>,
    body: impl Into<reqwest::Body>,
) -> (u16, String, String) {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut req = client
        .request(method.parse().unwrap(), format!("http://{addr}{path}"))
        .body(body);
    if let Some(a) = auth {
        req = req.header("authorization", format!("Bearer {a}"));
    }
    let res = tokio::time::timeout(DEADLINE, req.send())
        .await
        .expect("deadline")
        .unwrap();
    let status = res.status().as_u16();
    let kind = res
        .headers()
        .get("content-type")
        .map(|v| v.to_str().unwrap().to_owned())
        .unwrap_or_default();
    let text = tokio::time::timeout(DEADLINE, res.text())
        .await
        .expect("deadline")
        .unwrap();
    (status, kind, text)
}

fn seen(r: &Rig) -> Vec<(String, Option<String>, String)> {
    r.seen.lock().unwrap().clone()
}

#[tokio::test]
async fn list_and_initialize_are_cores() {
    let r = rig(Fake::default()).await;
    for body in [
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"initialize","params":{}}"#,
    ] {
        let t = token("qa-user", None, false, None, &format!("qa-jti-{}", body.len()));
        let (status, kind, text) = send(r.addr, "POST", "/mcp?x=1", Some(&t), body).await;
        assert_eq!(status, 200);
        assert_eq!(kind, "application/json; charset=qa");
        assert_eq!(text, r#"{"jsonrpc":"2.0","id":1,"result":{"from":"core"}}"#);
        let last = seen(&r).pop().unwrap();
        assert_eq!(last.0, "/mcp?x=1");
        assert_eq!(last.1, Some(format!("Bearer {t}")));
        assert_eq!(last.2, body);
    }
    assert!(r.fake.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_native_read_is_answered_here_once() {
    let r = rig(Fake::default()).await;
    let t = token("qa-user", Some("qa-proj"), false, None, "qa-jti-read");
    let body = call(7, "project_read_file", r#"{"name":"qa-notes.md"}"#);
    let (status, kind, text) = send(r.addr, "POST", "/mcp", Some(&t), body.clone()).await;
    assert_eq!(status, 200);
    assert_eq!(kind, "application/json");
    assert_eq!(
        text,
        r#"{"jsonrpc":"2.0","id":7,"result":{"content":[{"type":"text","text":"qa answer of project_read_file"}]}}"#
    );
    {
        let calls = r.fake.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        let (inv, write) = &calls[0];
        assert!(!write);
        assert_eq!(inv.ctx.user_id, JValue::from("qa-user"));
        assert_eq!(inv.ctx.project_id, JValue::from("qa-proj"));
        assert_eq!(inv.args.get("name"), &JValue::from("qa-notes.md"));
    }
    // The same token again: the front's replay guard refuses it, and core never sees it.
    let (status, _, text) = send(r.addr, "POST", "/mcp", Some(&t), body).await;
    assert_ne!(status, 200, "{text}");
    assert!(text.contains("\"error\""), "{text}");
    assert_eq!(r.fake.calls.lock().unwrap().len(), 1);
    assert!(seen(&r).is_empty());
}

#[tokio::test]
async fn a_call_the_front_leaves_goes_to_core_with_the_same_token() {
    let r = rig(Fake {
        leave_to_core: true,
        ..Fake::default()
    })
    .await;
    let t = token("qa-user", Some("qa-proj"), false, None, "qa-jti-left");
    let body = call(3, "project_list_files", "{}");
    let (status, _, text) = send(r.addr, "POST", "/mcp", Some(&t), body.clone()).await;
    assert_eq!(status, 200);
    assert!(text.contains("\"from\":\"core\""));
    assert_eq!(r.fake.calls.lock().unwrap().len(), 1);
    assert_eq!(
        seen(&r),
        vec![("/mcp".to_owned(), Some(format!("Bearer {t}")), body)]
    );
}

#[tokio::test]
async fn a_write_needs_the_tokens_write_bit() {
    let r = rig(Fake::default()).await;
    let t = token("qa-user", Some("qa-proj"), false, None, "qa-jti-w0");
    let body = call(4, "project_append_file", r#"{"name":"qa.md","text":"qa"}"#);
    let (status, _, text) = send(r.addr, "POST", "/mcp", Some(&t), body).await;
    assert_eq!(status, 403);
    assert!(text.contains("changes data and was not approved"), "{text}");
    assert!(r.fake.calls.lock().unwrap().is_empty());
    assert!(seen(&r).is_empty());

    let t = token("qa-user", Some("qa-proj"), true, Some("qa-target"), "qa-jti-w1");
    let body = call(5, "project_append_file", r#"{"name":"qa.md","text":"qa"}"#);
    let (status, _, text) = send(r.addr, "POST", "/mcp", Some(&t), body).await;
    assert_eq!(status, 200, "{text}");
    let calls = r.fake.calls.lock().unwrap();
    let (inv, write) = &calls[0];
    assert!(*write);
    assert_eq!(inv.ctx.edit_target.as_deref(), Some("qa-target"));
    assert!(seen(&r).is_empty());
}

#[tokio::test]
async fn one_token_runs_once_across_the_front_and_core() {
    let r = rig(Fake::default()).await;
    // Spent on a native call, then replayed on a relayed one: refused here, core never sees it.
    let t = token("qa-user", Some("qa-proj"), false, None, "qa-jti-cross-1");
    let (status, _, _) = send(r.addr, "POST", "/mcp", Some(&t), call(20, "project_list_files", "{}")).await;
    assert_eq!(status, 200);
    let (status, _, text) = send(r.addr, "POST", "/mcp", Some(&t), call(21, "qa_other_tool", "{}")).await;
    assert_eq!(status, 401);
    assert_eq!(
        text,
        r#"{"jsonrpc":"2.0","id":21,"error":{"code":-32004,"message":"this authorization has already been used"}}"#
    );
    assert!(seen(&r).is_empty());
    // Relayed first, then replayed on a native call: refused here, the tool does not run.
    let t = token("qa-user", Some("qa-proj"), false, None, "qa-jti-cross-2");
    let (status, _, _) = send(r.addr, "POST", "/mcp", Some(&t), call(22, "qa_other_tool", "{}")).await;
    assert_eq!(status, 200);
    assert_eq!(seen(&r).len(), 1);
    let calls_before = r.fake.calls.lock().unwrap().len();
    let (status, _, _) = send(r.addr, "POST", "/mcp", Some(&t), call(23, "project_list_files", "{}")).await;
    assert_eq!(status, 401);
    assert_eq!(r.fake.calls.lock().unwrap().len(), calls_before);
    // Listing is not a call: the same token lists through core as often as core lets it.
    let t = token("qa-user", None, false, None, "qa-jti-cross-3");
    for _ in 0..2 {
        let (status, _, _) = send(
            r.addr,
            "POST",
            "/mcp",
            Some(&t),
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
        )
        .await;
        assert_eq!(status, 200);
    }
    assert_eq!(seen(&r).len(), 3);
}

#[tokio::test]
async fn a_bad_token_on_a_native_call_is_refused_here() {
    let r = rig(Fake::default()).await;
    let body = call(6, "project_list_files", "{}");
    for auth in [None, Some("not-a-token")] {
        let (status, _, text) = send(r.addr, "POST", "/mcp", auth, body.clone()).await;
        assert_eq!(status, 401, "{text}");
        assert!(text.contains("unauthorized"), "{text}");
    }
    assert!(r.fake.calls.lock().unwrap().is_empty());
    assert!(seen(&r).is_empty());
}

#[tokio::test]
async fn without_a_key_or_a_native_tool_everything_is_cores() {
    for fake in [
        Fake {
            no_key: true,
            ..Fake::default()
        },
        Fake {
            not_native: vec!["project_list_files"],
            ..Fake::default()
        },
    ] {
        let r = rig(fake).await;
        let t = token("qa-user", None, false, None, "qa-jti-core");
        let body = call(8, "project_list_files", "{}");
        let (status, _, _) = send(r.addr, "POST", "/mcp", Some(&t), body.clone()).await;
        assert_eq!(status, 200);
        assert_eq!(seen(&r).len(), 1);
        assert!(r.fake.calls.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn a_diary_or_unknown_call_is_cores() {
    let r = rig(Fake::default()).await;
    let t = token("qa-user", None, false, None, "qa-jti-other");
    let body = call(9, "qa_other_tool", "{}");
    let (status, _, _) = send(r.addr, "POST", "/mcp", Some(&t), body.clone()).await;
    assert_eq!(status, 200);
    assert_eq!(seen(&r)[0].2, body);
    assert!(r.fake.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn other_methods_paths_and_big_bodies_are_answered_here() {
    let r = rig(Fake::default()).await;
    for (method, path) in [("GET", "/mcp"), ("POST", "/other"), ("PUT", "/mcp")] {
        let (status, kind, text) = send(r.addr, method, path, None, "{}").await;
        assert_eq!(status, 404, "{method} {path}");
        assert_eq!(kind, "application/json");
        assert_eq!(text, r#"{"error":"not found"}"#);
    }
    let big = vec![b' '; mcp_internal::MAX_BODY_BYTES + 1];
    let (status, _, text) = send(r.addr, "POST", "/mcp", None, big).await;
    assert_eq!(status, 400);
    assert_eq!(
        text,
        r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"invalid request"}}"#
    );
    assert!(seen(&r).is_empty());
}

#[tokio::test]
async fn cores_status_comes_back_and_an_unreachable_core_is_a_502() {
    let r = rig_with(Fake::default(), Some((401, r#"{"jsonrpc":"2.0","id":1,"error":{}}"#))).await;
    let (status, _, text) = send(
        r.addr,
        "POST",
        "/mcp",
        None,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
    )
    .await;
    assert_eq!(status, 401);
    assert_eq!(text, r#"{"jsonrpc":"2.0","id":1,"error":{}}"#);

    let r = rig_with(Fake::default(), None).await;
    let (status, kind, text) = send(
        r.addr,
        "POST",
        "/mcp",
        None,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
    )
    .await;
    assert_eq!(status, 502);
    assert_eq!(kind, "application/json");
    assert!(text.contains(UNREACHABLE), "{text}");
}

#[tokio::test]
async fn a_switch_that_is_off_binds_nothing() {
    let get = |_: &str| None::<String>;
    assert_eq!(inapp_server::config(&get), Ok(None));
}

/// The front's real in-app read (`project_file_read::inapp_answer`, the function mcp_call.rs uses)
/// behind the listener, over a QA data directory.
struct DataAnswers {
    data: std::path::PathBuf,
}

impl Answers for DataAnswers {
    fn key(&self) -> Option<Vec<u8>> {
        Some(KEY.to_vec())
    }

    fn native(&self, name: &str) -> bool {
        matches!(name, "project_list_files" | "project_read_file")
    }

    fn answer(&self, invoke: &Invoke, write: bool) -> Option<JValue> {
        assert!(!write);
        noevia_server::project_file_read::inapp_answer(
            &self.data,
            invoke.ctx.user_id.as_str()?,
            invoke.ctx.project_id.as_str(),
            &invoke.name,
            &invoke.args,
            |_| true,
        )
    }
}

const QA_USER: &str = "0000aaaa-1111-2222-3333-444455556666";

fn qa_data() -> std::path::PathBuf {
    let data = std::env::temp_dir().join(format!("qa-p23-inapp-server-{}", std::process::id()));
    let dir = data.join("users").join(QA_USER);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("projects.json"),
        r#"{"projects":[{"id":"qa-proj","name":"QA","files":[{"name":"QA-notes.md","content":"QA notes text"}]}]}"#,
    )
    .unwrap();
    data
}

#[tokio::test]
async fn the_real_inapp_read_answers_through_the_listener_as_in_the_call_path() {
    let data = qa_data();
    let (core_addr, core_seen) =
        fake_core(200, r#"{"jsonrpc":"2.0","id":1,"result":{"from":"core"}}"#).await;
    let socket = mcp_internal::listener::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let addr = socket.local_addr().unwrap();
    let answers: Arc<dyn Answers> = Arc::new(DataAnswers { data: data.clone() });
    let config = Config {
        addr,
        core_origin: format!("http://{core_addr}"),
        path: "/mcp".into(),
    };
    let listener = Arc::new(Listener::new(answers, config).unwrap());
    let (_stop, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(inapp_server::run(socket, listener, async move {
        let _ = rx.await;
    }));

    for (i, (name, args)) in [
        ("project_list_files", "{}"),
        ("project_read_file", r#"{"name":"QA-notes.md"}"#),
        ("project_read_file", r#"{"name":"QA-missing.md"}"#),
    ]
    .into_iter()
    .enumerate()
    {
        let t = token(QA_USER, Some("qa-proj"), false, None, &format!("qa-jti-real-{i}"));
        let (status, _, text) = send(addr, "POST", "/mcp", Some(&t), call(11, name, args)).await;
        assert_eq!(status, 200, "{text}");
        let direct = noevia_server::project_file_read::inapp_answer(
            &data,
            QA_USER,
            Some("qa-proj"),
            name,
            &js_json::parse(args).unwrap(),
            |_| true,
        );
        match direct {
            Some(result) => {
                let want =
                    js_json::stringify(&mcp_internal::rpc_ok(&JValue::Num(11.0), result)).unwrap();
                assert_eq!(text, want);
            }
            // The call path leaves it to core: so does the listener.
            None => assert!(text.contains("\"from\":\"core\""), "{text}"),
        }
    }
    let relayed = core_seen.lock().unwrap().len();
    assert!(relayed <= 1, "only the missing file may be core's");
    let first = send(
        addr,
        "POST",
        "/mcp",
        Some(&token(QA_USER, Some("qa-proj"), false, None, "qa-jti-real-list")),
        call(12, "project_list_files", "{}"),
    )
    .await;
    assert!(first.2.contains("QA-notes.md"), "{}", first.2);

    // A project this account does not have: the front answers core's error itself.
    let t = token(QA_USER, Some("qa-proj-gone"), false, None, "qa-jti-real-gone");
    let (status, _, text) = send(addr, "POST", "/mcp", Some(&t), call(13, "project_list_files", "{}")).await;
    assert_eq!(status, 200);
    assert!(text.contains("\"isError\":true"), "{text}");
    assert_eq!(core_seen.lock().unwrap().len(), relayed);
    // An account with no data here (core's runAs would answer it): core answers it.
    let t = token("0000bbbb-1111-2222-3333-444455556666", Some("qa-proj"), false, None, "qa-jti-real-nouser");
    let (status, _, text) = send(addr, "POST", "/mcp", Some(&t), call(14, "project_list_files", "{}")).await;
    assert_eq!(status, 200);
    assert!(text.contains("\"from\":\"core\""), "{text}");
    assert_eq!(core_seen.lock().unwrap().len(), relayed + 1);
    let _ = std::fs::remove_dir_all(&data);
}
