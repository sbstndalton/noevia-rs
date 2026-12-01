//! `GET /api/auto-roles` through the real front (sbstndalton/noevia#2190 close-out, capability
//! `rust-auto-roles`): the gate, the account's auto-roles.json as it is on disk, the snapshot Node
//! publishes (served catalogue, roles on other machines, their models), and what stays Node's (the
//! PUT). The legacy upstream is dead, so a request that fell through to Node would answer 502.
//! Synthetic accounts and model names only.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    dead_code
)]
use noevia_server::{
    config::Config,
    serve::{serve, Limits},
    App,
};
use server_store::rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const SCHEMA: &str = include_str!("../../../crates/server-store/tests/fixtures/node-schema.sql");
const A: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
const B: &str = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
const COOKIE_A: &str = "cowork_session=session-a; cowork_csrf=csrf";
const COOKIE_B: &str = "cowork_session=session-b; cowork_csrf=csrf";

fn hex(s: &str) -> String {
    Sha256::digest(s.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn seed(dir: &std::path::Path) {
    let db = Connection::open(server_store::db_path(dir)).unwrap();
    db.execute_batch(SCHEMA).unwrap();
    let now = noevia_server::identity::now_ms();
    for (uid, name, token, diary) in [
        (A, "ada", "session-a", true),
        (B, "bob", "session-b", false),
    ] {
        db.execute("INSERT INTO users(id,username,username_norm,display_name,role,password_hash,webauthn_user_id,created_at,updated_at) VALUES(?1,?2,?2,'Synthetic','member','x',?1,1,1)", (uid, name)).unwrap();
        if diary {
            db.execute(
                "INSERT INTO user_features(user_id,diary_enabled,updated_at) VALUES(?1,1,1)",
                [uid],
            )
            .unwrap();
        }
        db.execute(
            "INSERT INTO sessions VALUES(?1,?2,?3,?4,?4,?5,'ua','127.0.0.1')",
            (hex(token), uid, hex("csrf"), now, now + 86_400_000),
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("users").join(uid)).unwrap();
    }
}

async fn front(dir: &std::path::Path) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let env = HashMap::from([
        ("NOEVIA_LEGACY_UPSTREAM", "http://127.0.0.1:9".to_string()),
        ("UI_DATA_DIR", dir.display().to_string()),
        ("PUBLIC_ORIGIN", format!("http://{addr}")),
    ]);
    let app = App::new(Config::from_lookup(|k| env.get(k).cloned()).unwrap());
    tokio::spawn(serve(
        listener,
        app,
        Limits::default(),
        std::future::pending(),
    ));
    addr
}

struct Answer {
    status: u16,
    headers: HashMap<String, String>,
    text: String,
}

async fn call(addr: std::net::SocketAddr, method: &str, path: &str, cookie: &str) -> Answer {
    let csrf = if method == "GET" {
        String::new()
    } else {
        format!("Origin: http://{addr}\r\nX-CSRF-Token: csrf\r\n")
    };
    let cookie = if cookie.is_empty() {
        String::new()
    } else {
        format!("Cookie: {cookie}\r\n")
    };
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(
        format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n{cookie}Content-Length: 0\r\n{csrf}\r\n")
            .as_bytes(),
    )
    .await
    .unwrap();
    let mut bytes = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(40), s.read_to_end(&mut bytes)).await;
    let text = String::from_utf8(bytes).unwrap();
    let (h, b) = text.split_once("\r\n\r\n").unwrap();
    let mut lines = h.lines();
    let status = lines
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let headers = lines
        .filter_map(|l| l.split_once(": "))
        .map(|(k, v)| (k.to_lowercase(), v.to_owned()))
        .collect();
    Answer {
        status,
        headers,
        text: b.to_owned(),
    }
}

const A_DIR_FILE: &str = "auto-roles.json";

fn roles_file(dir: &std::path::Path, user: &str, text: &str) {
    std::fs::write(dir.join("users").join(user).join(A_DIR_FILE), text).unwrap();
}

/// What Node's publisher writes (core published-snapshot.cjs / rust-auto-roles.cjs), at `written_at`.
fn publish(dir: &std::path::Path, state: &str, written_at: i64, every_ms: i64) {
    std::fs::write(
        dir.join("auto-roles-snapshot.json"),
        format!(
            r#"{{"version":1,"kind":"auto-roles","writtenAt":{written_at},"everyMs":{every_ms},{state}}}"#
        ),
    )
    .unwrap();
}

fn fresh(dir: &std::path::Path, state: &str) {
    publish(dir, state, noevia_server::identity::now_ms(), 15_000);
}

fn data() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    seed(dir.path());
    dir
}

const CATALOGUE: &str = r#""catalogue":[{"name":"alpha","missingFile":false},{"name":"beta","missingFile":false},{"name":"ghost","missingFile":true}],"machineRoles":[],"machineModels":[]"#;

#[tokio::test]
async fn the_gate_is_nodes_and_a_member_reads_their_own_roles() {
    let dir = data();
    roles_file(dir.path(), A, r#"{"fast":"alpha","smart":"beta"}"#);
    roles_file(dir.path(), B, r#"{"fast":"beta","smart":"beta"}"#);
    fresh(dir.path(), CATALOGUE);
    let addr = front(dir.path()).await;
    let r = call(addr, "GET", "/api/auto-roles", "").await;
    assert_eq!(
        (r.status, r.text.as_str()),
        (401, r#"{"error":"unauthorized"}"#)
    );
    let r = call(addr, "GET", "/api/auto-roles", COOKIE_A).await;
    assert_eq!(r.status, 200);
    assert_eq!(
        r.text,
        r#"{"configured":true,"roles":{"fast":"alpha","smart":"beta"},"missing":[]}"#
    );
    assert_eq!(r.headers["content-type"], "application/json");
    assert_eq!(r.headers["cache-control"], "no-store");
    assert_eq!(r.headers["x-noevia-api"], "1");
    // Each account reads its own file.
    let r = call(addr, "GET", "/api/auto-roles", COOKIE_B).await;
    assert_eq!(
        r.text,
        r#"{"configured":true,"roles":{"fast":"beta","smart":"beta"},"missing":[]}"#
    );
}

#[tokio::test]
async fn a_role_the_engine_no_longer_serves_is_missing_in_cores_order() {
    let dir = data();
    // The file's key order is the answer's `roles`; `missing` follows core's role order; a model
    // whose file is gone counts as missing; an empty role is not a role.
    roles_file(
        dir.path(),
        A,
        r#"{"creative":"nowhere","smart":"ghost","fast":"alpha","code":"","vision":"alpha"}"#,
    );
    fresh(dir.path(), CATALOGUE);
    let addr = front(dir.path()).await;
    let r = call(addr, "GET", "/api/auto-roles", COOKIE_A).await;
    assert_eq!(
        r.text,
        r#"{"configured":true,"roles":{"creative":"nowhere","smart":"ghost","fast":"alpha","code":"","vision":"alpha"},"missing":[{"role":"smart","model":"ghost"},{"role":"creative","model":"nowhere"}]}"#
    );
}

#[tokio::test]
async fn roles_on_other_machines_are_not_checked_here_and_their_models_are_listed() {
    let dir = data();
    roles_file(
        dir.path(),
        A,
        r#"{"fast":"remote-one","smart":"gone-here","vision":"remote-two"}"#,
    );
    fresh(
        dir.path(),
        r#""catalogue":[{"name":"alpha","missingFile":false}],"machineRoles":["fast","vision"],"machineModels":[{"model":"remote-one","machine":{"id":"m1","name":"Box"},"roles":["fast"]},{"model":"remote-two","machine":{"id":"m2","name":"Other"},"roles":["vision"]}]"#,
    );
    let addr = front(dir.path()).await;
    let r = call(addr, "GET", "/api/auto-roles", COOKIE_A).await;
    assert_eq!(
        r.text,
        r#"{"configured":true,"roles":{"fast":"remote-one","smart":"gone-here","vision":"remote-two"},"missing":[{"role":"smart","model":"gone-here"}],"machineModels":[{"model":"remote-one","machine":{"id":"m1","name":"Box"},"roles":["fast"]},{"model":"remote-two","machine":{"id":"m2","name":"Other"},"roles":["vision"]}]}"#
    );
}

#[tokio::test]
async fn an_unusable_snapshot_reads_as_an_engine_that_cannot_be_reached() {
    let dir = data();
    roles_file(dir.path(), A, r#"{"fast":"anything","smart":"anything"}"#);
    let addr = front(dir.path()).await;
    let silent =
        r#"{"configured":true,"roles":{"fast":"anything","smart":"anything"},"missing":[]}"#;
    let file = dir.path().join("auto-roles-snapshot.json");
    // Missing: nothing is reported missing and no machine models are listed.
    assert_eq!(
        call(addr, "GET", "/api/auto-roles", COOKIE_A).await.text,
        silent
    );
    // noevia#2586: each snapshot below is dated from the clock read just before it is written; a
    // single reading taken here left a loaded runner one second before "29 s old" turned stale.
    let now = noevia_server::identity::now_ms;
    // The same models, published, are missing.
    let state = r#""catalogue":[{"name":"other","missingFile":false}],"machineRoles":[],"machineModels":[{"model":"m","machine":{"id":"i","name":"n"},"roles":["fast"]}]"#;
    let loud = r#"{"configured":true,"roles":{"fast":"anything","smart":"anything"},"missing":[{"role":"fast","model":"anything"},{"role":"smart","model":"anything"}],"machineModels":[{"model":"m","machine":{"id":"i","name":"n"},"roles":["fast"]}]}"#;
    fresh(dir.path(), state);
    assert_eq!(
        call(addr, "GET", "/api/auto-roles", COOKIE_A).await.text,
        loud
    );
    // Older than two intervals (30 s here), from the future, of another kind or version, or damaged: silent again.
    publish(dir.path(), state, now() - 25_000, 15_000);
    assert_eq!(
        call(addr, "GET", "/api/auto-roles", COOKIE_A).await.text,
        loud
    );
    publish(dir.path(), state, now() - 40_000, 15_000);
    assert_eq!(
        call(addr, "GET", "/api/auto-roles", COOKIE_A).await.text,
        silent
    );
    publish(dir.path(), state, now() + 60_000, 15_000);
    assert_eq!(
        call(addr, "GET", "/api/auto-roles", COOKIE_A).await.text,
        silent
    );
    let now = now();
    for text in [
        format!(r#"{{"version":1,"kind":"rag-status","writtenAt":{now},"everyMs":15000,{state}}}"#),
        format!(r#"{{"version":3,"kind":"auto-roles","writtenAt":{now},"everyMs":15000,{state}}}"#),
        format!(
            r#"{{"version":1,"kind":"auto-roles","writtenAt":{now},"everyMs":15000,"catalogue":"all","machineRoles":[],"machineModels":[]}}"#
        ),
        format!(
            r#"{{"version":1,"kind":"auto-roles","writtenAt":{now},"everyMs":15000,"catalogue":[{{"name":5}}],"machineRoles":[],"machineModels":[]}}"#
        ),
        format!(
            r#"{{"version":1,"kind":"auto-roles","writtenAt":{now},"everyMs":15000,"catalogue":[],"machineRoles":[1],"machineModels":[]}}"#
        ),
        format!(
            r#"{{"version":1,"kind":"auto-roles","writtenAt":{now},"everyMs":15000,"catalogue":[]}}"#
        ),
        r#"{"version":1,"kind":"auto-roles""#.to_owned(),
        String::new(),
    ] {
        std::fs::write(&file, &text).unwrap();
        assert_eq!(
            call(addr, "GET", "/api/auto-roles", COOKIE_A).await.text,
            silent,
            "{text}"
        );
    }
    // An unknown catalogue (null) says nothing is missing, as core does for an engine it cannot read.
    fresh(
        dir.path(),
        r#""catalogue":null,"machineRoles":[],"machineModels":[]"#,
    );
    assert_eq!(
        call(addr, "GET", "/api/auto-roles", COOKIE_A).await.text,
        silent
    );
}

#[tokio::test]
async fn a_missing_or_damaged_roles_file_is_not_configured_and_each_read_is_fresh() {
    let dir = data();
    fresh(dir.path(), CATALOGUE);
    let addr = front(dir.path()).await;
    let none = r#"{"configured":false,"roles":null,"missing":[]}"#;
    assert_eq!(
        call(addr, "GET", "/api/auto-roles", COOKIE_A).await.text,
        none
    );
    for text in ["", "{not json", "null", "0", "false", "\"\""] {
        roles_file(dir.path(), A, text);
        assert_eq!(
            call(addr, "GET", "/api/auto-roles", COOKIE_A).await.text,
            none,
            "{text:?}"
        );
    }
    roles_file(dir.path(), A, r#"{"fast":"alpha","smart":"nope"}"#);
    assert!(call(addr, "GET", "/api/auto-roles", COOKIE_A)
        .await
        .text
        .contains(r#""model":"nope""#));
    roles_file(dir.path(), A, r#"{"fast":"alpha","smart":"beta"}"#);
    assert!(call(addr, "GET", "/api/auto-roles", COOKIE_A)
        .await
        .text
        .contains(r#""missing":[]"#));
}

#[tokio::test]
async fn the_first_request_of_an_account_makes_its_directory_and_no_method_reaches_node() {
    let dir = data();
    std::fs::remove_dir(dir.path().join("users").join(B)).unwrap();
    fresh(dir.path(), CATALOGUE);
    let addr = front(dir.path()).await;
    let r = call(addr, "GET", "/api/auto-roles", COOKIE_B).await;
    assert_eq!(r.text, r#"{"configured":false,"roles":null,"missing":[]}"#);
    assert!(dir.path().join("users").join(B).is_dir());
    // The native PUT rejects an empty body; unsupported methods and shapes get Node's recorded
    // 404 from the front's residual (Node, dead here, is never asked).
    assert_eq!(
        call(addr, "PUT", "/api/auto-roles", COOKIE_A).await.status,
        400
    );
    for method in ["POST", "DELETE"] {
        assert_eq!(
            call(addr, method, "/api/auto-roles", COOKIE_A).await.status,
            404,
            "{method}"
        );
    }
    assert_eq!(
        call(addr, "GET", "/api/auto-roles/", COOKIE_A).await.status,
        404
    );
}

fn marker(dir: &std::path::Path) -> std::path::PathBuf {
    dir.join("snapshot-demand")
}

#[tokio::test]
async fn a_signed_in_read_asks_node_to_publish_and_waits_for_it_only_after_idle() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = data();
    roles_file(dir.path(), A, r#"{"fast":"anything"}"#);
    let addr = front(dir.path()).await;
    let silent = r#"{"configured":true,"roles":{"fast":"anything"},"missing":[]}"#;
    let loud = r#"{"configured":true,"roles":{"fast":"anything"},"missing":[{"role":"fast","model":"anything"}],"machineModels":[{"model":"m","machine":{"id":"i","name":"n"},"roles":["fast"]}]}"#;
    let state = r#""catalogue":[{"name":"other","missingFile":false}],"machineRoles":[],"machineModels":[{"model":"m","machine":{"id":"i","name":"n"},"roles":["fast"]}]"#;
    // Signed out: no marker.
    assert_eq!(call(addr, "GET", "/api/auto-roles", "").await.status, 401);
    assert!(!marker(dir.path()).exists());
    // Idle and nothing published: silent after the wait (no machineModels), still a 200.
    let started = std::time::Instant::now();
    let r = call(addr, "GET", "/api/auto-roles", COOKIE_A).await;
    assert_eq!((r.status, r.text.as_str()), (200, silent));
    assert!(
        started.elapsed() >= Duration::from_millis(1900),
        "{:?}",
        started.elapsed()
    );
    let mode = std::fs::metadata(marker(dir.path()))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    // The marker is live and Node is not publishing: answered without the two-second wait
    // (noevia#2586: the bound is the wait itself, not one second a loaded runner can exceed).
    let started = std::time::Instant::now();
    assert_eq!(
        call(addr, "GET", "/api/auto-roles", COOKIE_A).await.text,
        silent
    );
    assert!(
        started.elapsed() < Duration::from_millis(1900),
        "{:?}",
        started.elapsed()
    );
    // Idle again, and Node wakes inside the wait: the answer carries what it published.
    std::fs::OpenOptions::new()
        .write(true)
        .open(marker(dir.path()))
        .unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(90))
        .unwrap();
    let writer = {
        let path = dir.path().to_path_buf();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            fresh(&path, state);
        })
    };
    let started = std::time::Instant::now();
    let r = call(addr, "GET", "/api/auto-roles", COOKIE_A).await;
    writer.await.unwrap();
    assert_eq!(r.text, loud);
    assert!(
        started.elapsed() >= Duration::from_millis(450),
        "{:?}",
        started.elapsed()
    );
    assert!(
        started.elapsed() < Duration::from_millis(1900),
        "{:?}",
        started.elapsed()
    );
}

const SECRET: &str = "synthetic-auto-roles-secret-00000000000";

async fn write_front(dir: &std::path::Path, node: std::net::SocketAddr) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let env = HashMap::from([
        ("NOEVIA_LEGACY_UPSTREAM", format!("http://{node}")),
        ("NOEVIA_PROJECT_STORE_TOKEN", SECRET.to_owned()),
        ("UI_DATA_DIR", dir.display().to_string()),
        ("PUBLIC_ORIGIN", format!("http://{addr}")),
    ]);
    let app = App::new(Config::from_lookup(|k| env.get(k).cloned()).unwrap());
    tokio::spawn(serve(
        listener,
        app,
        Limits::default(),
        std::future::pending(),
    ));
    addr
}
async fn put_roles(addr: std::net::SocketAddr, text: &str, cookie: &str) -> Answer {
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(format!("PUT /api/auto-roles HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nCookie: {cookie}\r\nOrigin: http://{addr}\r\nX-CSRF-Token: csrf\r\nContent-Length: {}\r\n\r\n{text}",text.len()).as_bytes()).await.unwrap();
    let mut bytes = Vec::new();
    tokio::time::timeout(Duration::from_secs(40), s.read_to_end(&mut bytes))
        .await
        .unwrap()
        .unwrap();
    let text = String::from_utf8(bytes).unwrap();
    let (h, b) = text.split_once("\r\n\r\n").unwrap();
    Answer {
        status: h.split_whitespace().nth(1).unwrap().parse().unwrap(),
        headers: HashMap::new(),
        text: b.to_owned(),
    }
}
struct EngineStub {
    addr: std::net::SocketAddr,
    calls: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    catalogue: std::sync::Arc<std::sync::Mutex<serde_json::Value>>,
    pause: std::sync::Arc<tokio::sync::Notify>,
    entered: std::sync::Arc<tokio::sync::Notify>,
    pause_once: std::sync::Arc<std::sync::atomic::AtomicBool>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for EngineStub {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn engine() -> EngineStub {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let catalogue = std::sync::Arc::new(std::sync::Mutex::new(serde_json::json!([
        {"name":"alpha"},{"name":"beta"},{"name":"creative"},{"name":"vectors","labels":["embedding"]}
    ])));
    let pause = std::sync::Arc::new(tokio::sync::Notify::new());
    let entered = std::sync::Arc::new(tokio::sync::Notify::new());
    let pause_once = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (c, k, p, e, once) = (
        calls.clone(),
        catalogue.clone(),
        pause.clone(),
        entered.clone(),
        pause_once.clone(),
    );
    let task = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let (c, k, p, e, once) = (c.clone(), k.clone(), p.clone(), e.clone(), once.clone());
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut part = [0; 4096];
                loop {
                    let n = stream.read(&mut part).await.unwrap();
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&part[..n]);
                    if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let h = String::from_utf8_lossy(&buf[..i]);
                        let len = h
                            .lines()
                            .find_map(|l| {
                                l.to_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|x| x.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if buf.len() >= i + 4 + len {
                            break;
                        }
                    }
                }
                let text = String::from_utf8_lossy(&buf);
                assert!(text.contains(SECRET));
                let path = text.split_whitespace().nth(1).unwrap().to_owned();
                c.lock().unwrap().push(path.clone());
                if path.ends_with("/facts") && once.swap(false, std::sync::atomic::Ordering::SeqCst)
                {
                    e.notify_one();
                    p.notified().await;
                }
                let body = if path.ends_with("/facts") {
                    serde_json::json!({"catalogue":k.lock().unwrap().clone()}).to_string()
                } else {
                    "{\"ok\":true}".into()
                };
                stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
            });
        }
    });
    EngineStub {
        addr,
        calls,
        catalogue,
        pause,
        entered,
        pause_once,
        task,
    }
}

#[tokio::test]
async fn put_is_native_per_user_and_byte_compatible_retaining_omitted_creative() {
    let dir = data();
    let node = engine().await;
    let addr = write_front(dir.path(), node.addr).await;
    let saved = put_roles(
        addr,
        r#"{"smart":" beta ","fast":"\ufeffalpha ","creative":"creative","ignored":1e400}"#,
        COOKIE_A,
    )
    .await;
    assert_eq!(
        (saved.status, saved.text.as_str()),
        (
            200,
            r#"{"configured":true,"roles":{"fast":"alpha","smart":"beta","creative":"creative"}}"#
        )
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("users").join(A).join(A_DIR_FILE)).unwrap(),
        "{\n  \"fast\": \"alpha\",\n  \"smart\": \"beta\",\n  \"creative\": \"creative\"\n}"
    );
    assert!(!dir.path().join("users").join(B).join(A_DIR_FILE).exists());
    assert_eq!(
        put_roles(addr, r#"{"fast":"alpha","smart":"beta"}"#, COOKIE_A)
            .await
            .text,
        saved.text
    );
    let r = put_roles(
        addr,
        r#"{"fast":"alpha","smart":"beta","creative":null}"#,
        COOKIE_A,
    )
    .await;
    assert_eq!(
        r.text,
        r#"{"configured":true,"roles":{"fast":"alpha","smart":"beta"}}"#
    );
}

#[tokio::test]
async fn put_uses_nodes_exact_validation_status_and_body_order() {
    let dir = data();
    let node = engine().await;
    let addr = write_front(dir.path(), node.addr).await;
    for (body,error) in [
        ("{","invalid JSON"),("null","request body must be a JSON object"),("[]","request body must be a JSON object"),
        ("{}","both fast and smart model names are required"),
        (r#"{"fast":"gone","smart":"missing"}"#,"unknown model(s): gone, missing"),
        (r#"{"fast":"alpha","smart":"beta","creative":"vectors"}"#,"The creative role needs a chat model; vectors is an embedding, reranking or routing model."),
    ] { let r=put_roles(addr,body,COOKIE_A).await;assert_eq!(r.status,400,"{body}: {}",r.text);assert_eq!(serde_json::from_str::<serde_json::Value>(&r.text).unwrap()["error"],error); }
    assert!(!dir.path().join("users").join(A).join(A_DIR_FILE).exists());
    *node.catalogue.lock().unwrap() = serde_json::Value::Null;
    assert_eq!(
        put_roles(addr, r#"{"fast":"unknown","smart":"another"}"#, COOKIE_A)
            .await
            .status,
        200
    );
    *node.catalogue.lock().unwrap() = serde_json::json!([]);
    assert_eq!(
        put_roles(addr, r#"{"fast":"unknown","smart":"another"}"#, COOKIE_A)
            .await
            .status,
        400
    );
}

#[tokio::test]
async fn only_admin_save_triggers_the_existing_warmer() {
    let dir = data();
    let node = engine().await;
    let addr = write_front(dir.path(), node.addr).await;
    assert_eq!(
        put_roles(addr, r#"{"fast":"alpha","smart":"beta"}"#, COOKIE_B)
            .await
            .status,
        200
    );
    assert!(!node
        .calls
        .lock()
        .unwrap()
        .iter()
        .any(|p| p.ends_with("/warm")));
    let db = Connection::open(server_store::db_path(dir.path())).unwrap();
    db.execute("UPDATE users SET role='admin' WHERE id=?1", [A])
        .unwrap();
    assert_eq!(
        put_roles(addr, r#"{"fast":"alpha","smart":"beta"}"#, COOKIE_A)
            .await
            .status,
        200
    );
    assert_eq!(
        node.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|p| p.ends_with("/warm"))
            .count(),
        1
    );
    assert_eq!(
        node.calls.lock().unwrap().last().unwrap(),
        "/internal/auto-roles/invalidate"
    );
}

#[tokio::test]
async fn slow_catalogue_does_not_block_reads_or_either_users_writes() {
    let dir = data();
    fresh(dir.path(), CATALOGUE);
    roles_file(dir.path(), A, r#"{"fast":"old","smart":"old"}"#);
    let node = engine().await;
    let addr = write_front(dir.path(), node.addr).await;
    node.pause_once
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let write = tokio::spawn(put_roles(
        addr,
        r#"{"fast":"alpha","smart":"beta"}"#,
        COOKIE_A,
    ));
    node.entered.notified().await;
    // A stalled RPC may exceed the old three-second flock deadline. Node keeps
    // answering reads and other saves while that request waits for its catalogue.
    let read = tokio::time::timeout(
        Duration::from_secs(1),
        call(addr, "GET", "/api/auto-roles", COOKIE_A),
    )
    .await;
    assert!(read.is_ok(), "same-user read waited for the slow catalogue");
    assert_eq!(read.unwrap().status, 200);
    for cookie in [COOKIE_B, COOKIE_A] {
        let save = tokio::time::timeout(
            Duration::from_secs(1),
            put_roles(
                addr,
                r#"{"fast":"alpha","smart":"beta","creative":"creative"}"#,
                cookie,
            ),
        )
        .await;
        assert!(
            save.is_ok(),
            "an independent save waited for the slow catalogue"
        );
        assert_eq!(save.unwrap().status, 200);
    }
    tokio::time::sleep(Duration::from_millis(3100)).await;
    node.pause.notify_one();
    assert_eq!(write.await.unwrap().status, 200);
    // The old request must retain Creative from the newer committed save.
    assert!(call(addr, "GET", "/api/auto-roles", COOKIE_A)
        .await
        .text
        .contains("creative"));
}

#[tokio::test]
async fn private_cleanup_and_boot_proof_are_authenticated_and_share_the_native_writer() {
    let dir = data();
    let node = engine().await;
    roles_file(
        dir.path(),
        A,
        r#"{"fast":"alpha","smart":"beta","creative":"gone"}"#,
    );
    roles_file(dir.path(), B, r#"{"fast":"gone","smart":"gone"}"#);
    let env = HashMap::from([
        ("NOEVIA_LEGACY_UPSTREAM", format!("http://{}", node.addr)),
        ("UI_DATA_DIR", dir.path().display().to_string()),
        ("NOEVIA_PROJECT_STORE_TOKEN", SECRET.to_owned()),
    ]);
    let app = App::new(Config::from_lookup(|k| env.get(k).cloned()).unwrap());
    let store = noevia_server::project_store::Store {
        data_dir: dir.path().to_owned(),
        token: std::sync::Arc::from(SECRET),
        switch: server_store::RustProjects::owned(),
        start_id: std::sync::Arc::from("synthetic-start"),
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = noevia_server::auto_roles_routes::store_route(store, Some(app));
    let task = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let client = reqwest::Client::new();
    let base = format!("http://{addr}/v1/auto-roles");
    assert_eq!(
        client
            .post(format!("{base}/clear"))
            .header("content-type", "application/json")
            .body(serde_json::json!({"user":A,"name":"gone"}).to_string())
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let proof = client
        .post(format!("{base}/proof"))
        .header("x-noevia-store-token", SECRET)
        .send()
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&proof.text().await.unwrap()).unwrap(),
        serde_json::json!({"capability":"rust-auto-roles-write"})
    );
    let cleared = client
        .post(format!("{base}/clear"))
        .header("x-noevia-store-token", SECRET)
        .header("content-type", "application/json")
        .body(serde_json::json!({"user":A,"name":"gone"}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(cleared.status(), 200);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&cleared.text().await.unwrap()).unwrap(),
        serde_json::json!({"cleared":["creative"]})
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("users").join(B).join(A_DIR_FILE)).unwrap(),
        "null"
    );
    assert_eq!(
        node.calls.lock().unwrap().as_slice(),
        [
            "/internal/auto-roles/invalidate",
            "/internal/auto-roles/invalidate"
        ]
    );
    task.abort();
}

// ── NOEVIA_RUST_AUTO_ROLES_NATIVE=1 (Node-off native path + Core parity oracle) ───────────────

struct NodeOffStub {
    addr: std::net::SocketAddr,
    hits: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for NodeOffStub {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Simulates `sandbox.sh nodeoff <name> all`: every request reaching Node returns
/// 503 `{"error":"QA rehearsal: Node is off","code":"QA_NODE_OFF"}` and is recorded.
async fn node_off_stub() -> NodeOffStub {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let h = hits.clone();
    let task = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let h = h.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let text = String::from_utf8_lossy(&buf[..n]);
                if let Some(first) = text.lines().next() {
                    h.lock().unwrap().push(first.to_owned());
                }
                let body = r#"{"error":"QA rehearsal: Node is off","code":"QA_NODE_OFF"}"#;
                let _ = stream
                    .write_all(
                        format!(
                            "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            });
        }
    });
    NodeOffStub { addr, hits, task }
}

struct RouterAndLoaderStub {
    addr: std::net::SocketAddr,
    models_body: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    scan_body: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for RouterAndLoaderStub {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn router_and_loader_stub(models_json: &str, scan_json: &str) -> RouterAndLoaderStub {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let models_body = std::sync::Arc::new(std::sync::Mutex::new(Some(models_json.to_owned())));
    let scan_body = std::sync::Arc::new(std::sync::Mutex::new(Some(scan_json.to_owned())));
    let (mb, sb) = (models_body.clone(), scan_body.clone());
    let task = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let (mb, sb) = (mb.clone(), sb.clone());
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let text = String::from_utf8_lossy(&buf[..n]);
                let path = text
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("");
                let (status, body) = if path == "/models" || path == "/v1/models" {
                    match mb.lock().unwrap().clone() {
                        Some(b) => ("200 OK", b),
                        None => ("503 Service Unavailable", r#"{"error":"down"}"#.to_owned()),
                    }
                } else if path.starts_with("/api/v1/models") {
                    match sb.lock().unwrap().clone() {
                        Some(b) => ("200 OK", b),
                        None => ("503 Service Unavailable", r#"{"error":"down"}"#.to_owned()),
                    }
                } else {
                    ("404 Not Found", "{}".to_owned())
                };
                let _ = stream
                    .write_all(
                        format!(
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            });
        }
    });
    RouterAndLoaderStub {
        addr,
        models_body,
        scan_body,
        task,
    }
}

async fn front_with_env(
    dir: &std::path::Path,
    node_addr: std::net::SocketAddr,
    extra: &[(&str, String)],
) -> (std::net::SocketAddr, std::sync::Arc<App>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut env = HashMap::from([
        ("NOEVIA_LEGACY_UPSTREAM", format!("http://{node_addr}")),
        ("UI_DATA_DIR", dir.display().to_string()),
        ("PUBLIC_ORIGIN", format!("http://{addr}")),
        ("NOEVIA_PROJECT_STORE_TOKEN", SECRET.to_owned()),
    ]);
    for (k, v) in extra {
        env.insert(*k, v.clone());
    }
    let app = App::new(Config::from_lookup(|k| env.get(k).cloned()).unwrap());
    tokio::spawn(serve(
        listener,
        app.clone(),
        Limits::default(),
        std::future::pending(),
    ));
    (addr, app)
}

#[tokio::test]
async fn native_mode_serves_get_put_and_clear_with_zero_node_calls_under_nodeoff_503() {
    let dir = data();
    let node = node_off_stub().await;
    let router_json = serde_json::json!({
        "object": "list",
        "data": [
            {"id": "alpha", "source": "preset", "status": {"value": "loaded", "args": ["--model", "/m/alpha.gguf"]}},
            {"id": "alpha-long", "source": "preset", "status": {"value": "unloaded", "args": ["--model", "/m/alpha.gguf"]}},
            {"id": "beta", "source": "preset", "status": {"value": "unloaded", "args": ["--model", "/m/beta.gguf"]}},
            {"id": "creative-m", "source": "preset", "status": {"value": "unloaded", "args": ["--model", "/m/creative.gguf"]}},
            {"id": "ghost", "source": "preset", "status": {"value": "unloaded", "args": ["--model", "/m/ghost.gguf"]}},
            {"id": "vectors", "source": "preset", "status": {"value": "unloaded", "args": ["--model", "/m/v.gguf", "--embeddings"]}},
            {"id": "rerank-m", "source": "preset", "status": {"value": "unloaded", "args": ["--model", "/m/r.gguf", "--reranking"]}},
            {"id": "custom-sys", "source": "preset", "status": {"value": "unloaded", "args": ["--model", "/m/sys.gguf"]}},
            {"id": "0123456789abcdef0123456789abcdef", "status": {"value": "unloaded", "args": []}},
            {"id": "sidecar-emb", "source": "preset", "status": {"value": "unloaded", "args": ["--model", "/m/emb.gguf"]}}
        ]
    })
    .to_string();
    let scan_json = serde_json::json!({
        "models": [
            {"modelId": "alpha", "sections": ["alpha"], "bytes": 1000},
            {"modelId": "beta", "sections": ["beta"], "bytes": 1000},
            {"modelId": "creative-m", "sections": ["creative-m"], "bytes": 1000},
            {"modelId": "vectors", "sections": ["vectors"], "bytes": 1000},
            {"modelId": "rerank-m", "sections": ["rerank-m"], "bytes": 1000},
            {"modelId": "custom-sys", "sections": ["custom-sys"], "bytes": 1000}
        ]
    })
    .to_string();
    let stub = router_and_loader_stub(&router_json, &scan_json).await;

    let presets_dir = tempfile::tempdir().unwrap();
    let presets_path = presets_dir.path().join("models.ini");
    std::fs::write(&presets_path, "[alpha]\nmodel=/m/alpha.gguf\n").unwrap();
    std::fs::write(
        presets_dir.path().join("models.roles.json"),
        r#"{"custom-sys":"system-routing"}"#,
    )
    .unwrap();

    // 1. Regression check: with switch OFF against the same 503 Node, PUT fails 503.
    let (addr_off, _) = front_with_env(
        dir.path(),
        node.addr,
        &[
            ("MODEL_MANAGER_KIND", "llamacpp".to_owned()),
            ("MODEL_MANAGER_BASE_URL", format!("http://{}", stub.addr)),
            ("MODEL_LOADER_URL", format!("http://{}", stub.addr)),
            ("LLAMACPP_PRESET_PATH", presets_path.display().to_string()),
        ],
    )
    .await;
    let off_put = put_roles(addr_off, r#"{"fast":"alpha","smart":"beta"}"#, COOKIE_A).await;
    assert_eq!(off_put.status, 503);
    assert!(
        !node.hits.lock().unwrap().is_empty(),
        "OFF mode must have attempted Node bridge"
    );
    node.hits.lock().unwrap().clear();

    // 2. Native ON against the same 503 Node: ZERO Node hits across GET, PUT, and clear!
    let (addr_on, app_on) = front_with_env(
        dir.path(),
        node.addr,
        &[
            ("NOEVIA_RUST_AUTO_ROLES_NATIVE", "1".to_owned()),
            ("MODEL_MANAGER_KIND", "llamacpp".to_owned()),
            ("MODEL_MANAGER_BASE_URL", format!("http://{}", stub.addr)),
            ("MODEL_LOADER_URL", format!("http://{}", stub.addr)),
            ("LLAMACPP_PRESET_PATH", presets_path.display().to_string()),
            ("EMBEDDING_MODEL", "sidecar-emb".to_owned()),
        ],
    )
    .await;

    // Seed inference:machines with remote roles (testing CHAT_ROLES order: code before vision,
    // plus #1855 exclusion of a model name that also appears in the local catalogue).
    {
        let db = Connection::open(server_store::db_path(dir.path())).unwrap();
        let machines = serde_json::json!({
            "version": 1,
            "machines": [{"id": "m1", "name": "Remote Box", "address": "http://10.0.0.5"}],
            "assignments": {
                "chatFast": {"machine": "m1", "port": 8080, "model": "alpha"},
                "chatCode": {"machine": "m1", "port": 8080, "model": "remote-only"},
                "vision": {"machine": "m1", "port": 8080, "model": "remote-only"}
            }
        })
        .to_string();
        db.execute(
            "INSERT OR REPLACE INTO settings(key, value) VALUES('inference:machines', ?1)",
            [machines],
        )
        .unwrap();
    }

    // Valid PUT with trim + Creative save
    let saved = put_roles(
        addr_on,
        r#"{"fast":" alpha ","smart":"beta","creative":"creative-m","code":"beta"}"#,
        COOKIE_A,
    )
    .await;
    assert_eq!(
        (saved.status, saved.text.as_str()),
        (
            200,
            r#"{"configured":true,"roles":{"fast":"alpha","smart":"beta","code":"beta","creative":"creative-m"}}"#
        )
    );
    // Omitted creative retains previous creative
    let retained = put_roles(addr_on, r#"{"fast":"alpha","smart":"beta"}"#, COOKIE_A).await;
    assert_eq!(
        (retained.status, retained.text.as_str()),
        (
            200,
            r#"{"configured":true,"roles":{"fast":"alpha","smart":"beta","creative":"creative-m"}}"#
        )
    );
    // Validation refusals matching Core:
    // - unknown model
    let unk = put_roles(addr_on, r#"{"fast":"alpha","smart":"no-such"}"#, COOKIE_A).await;
    assert_eq!(
        (unk.status, unk.text.as_str()),
        (400, r#"{"error":"unknown model(s): no-such"}"#)
    );
    // - long_of variant filtered out of catalogue
    let long_v = put_roles(addr_on, r#"{"fast":"alpha-long","smart":"beta"}"#, COOKIE_A).await;
    assert_eq!(
        (long_v.status, long_v.text.as_str()),
        (400, r#"{"error":"unknown model(s): alpha-long"}"#)
    );
    // - 32-hex hash id filtered out of catalogue
    let hash_v = put_roles(
        addr_on,
        r#"{"fast":"0123456789abcdef0123456789abcdef","smart":"beta"}"#,
        COOKIE_A,
    )
    .await;
    assert_eq!(
        (hash_v.status, hash_v.text.as_str()),
        (
            400,
            r#"{"error":"unknown model(s): 0123456789abcdef0123456789abcdef"}"#
        )
    );
    // - embedding label from router status.args
    let emb = put_roles(addr_on, r#"{"fast":"vectors","smart":"beta"}"#, COOKIE_A).await;
    assert_eq!(
        (emb.status, emb.text.as_str()),
        (
            400,
            r#"{"error":"The fast role needs a chat model; vectors is an embedding, reranking or routing model."}"#
        )
    );
    // - reranking label from router status.args
    let rrk = put_roles(addr_on, r#"{"fast":"alpha","smart":"rerank-m"}"#, COOKIE_A).await;
    assert_eq!(
        (rrk.status, rrk.text.as_str()),
        (
            400,
            r#"{"error":"The smart role needs a chat model; rerank-m is an embedding, reranking or routing model."}"#
        )
    );
    // - system role from models.roles.json
    let sys = put_roles(
        addr_on,
        r#"{"fast":"alpha","smart":"custom-sys"}"#,
        COOKIE_A,
    )
    .await;
    assert_eq!(
        (sys.status, sys.text.as_str()),
        (
            400,
            r#"{"error":"The smart role needs a chat model; custom-sys is an embedding, reranking or routing model."}"#
        )
    );

    // GET: fast (no 2s demand stall, no snapshot-demand file), detects missingFile (`ghost`),
    // skips machineRoles (`fast`, `code`, `vision`), lists machineModels (`remote-only` with
    // roles ["code","vision"], excluding `alpha` which is in local catalogue).
    roles_file(
        dir.path(),
        A,
        r#"{"fast":"missing-but-on-machine","smart":"ghost","vision":"remote-only","code":"remote-only","creative":"creative-m"}"#,
    );
    let started = std::time::Instant::now();
    let got = call(addr_on, "GET", "/api/auto-roles", COOKIE_A).await;
    assert!(
        started.elapsed() < Duration::from_millis(1500),
        "native GET must not wait for snapshot-demand: {:?}",
        started.elapsed()
    );
    assert!(
        !marker(dir.path()).exists(),
        "native GET must not touch snapshot-demand"
    );
    assert_eq!(
        (got.status, got.text.as_str()),
        (
            200,
            r#"{"configured":true,"roles":{"fast":"missing-but-on-machine","smart":"ghost","vision":"remote-only","code":"remote-only","creative":"creative-m"},"missing":[{"role":"smart","model":"ghost"}],"machineModels":[{"model":"remote-only","machine":{"id":"m1","name":"Remote Box"},"roles":["code","vision"]}]}"#
        )
    );

    // Clear role references natively with Node off (503)
    let cleared = noevia_server::auto_roles_routes::clear_role_references(
        &app_on,
        dir.path(),
        A,
        "creative-m",
    )
    .await
    .unwrap();
    assert_eq!(cleared, vec!["creative"]);

    // Engine unreachable -> PUT falls back to unknown-names-allowed (still refusing the embedding
    // service's assigned model, #3516: its assignment, not its name),
    // GET reports missing: [] while preserving machineModels.
    *stub.models_body.lock().unwrap() = None;
    let saved_down = put_roles(
        addr_on,
        r#"{"fast":"unlisted-chat","smart":"also-chat","creative":null}"#,
        COOKIE_A,
    )
    .await;
    assert_eq!(
        (saved_down.status, saved_down.text.as_str()),
        (
            200,
            r#"{"configured":true,"roles":{"fast":"unlisted-chat","smart":"also-chat"}}"#
        )
    );
    let bad_down = put_roles(
        addr_on,
        r#"{"fast":"sidecar-emb","smart":"also-chat"}"#,
        COOKIE_A,
    )
    .await;
    assert_eq!(bad_down.status, 400);
    let got_down = call(addr_on, "GET", "/api/auto-roles", COOKIE_A).await;
    assert_eq!(
        (got_down.status, got_down.text.as_str()),
        (
            200,
            r#"{"configured":true,"roles":{"fast":"unlisted-chat","smart":"also-chat"},"missing":[],"machineModels":[{"model":"alpha","machine":{"id":"m1","name":"Remote Box"},"roles":["fast"]},{"model":"remote-only","machine":{"id":"m1","name":"Remote Box"},"roles":["code","vision"]}]}"#
        )
    );

    assert!(
        node.hits.lock().unwrap().is_empty(),
        "native mode must make zero Node calls, saw: {:?}",
        *node.hits.lock().unwrap()
    );
}

/// Live parity oracle against real `noevia-core` (`NOEVIA_CORE_CHECKOUT` set, same convention as
/// `crates/server-store/tests/node_guard.rs`): compares `native_published` + `answer` byte-for-byte
/// against core `rust-auto-roles.cjs` + `auto-roles-check.cjs` + `chat-machines.cjs`.
#[test]
fn native_published_and_answer_match_core_oracle_byte_for_byte() {
    let Ok(core) = std::env::var("NOEVIA_CORE_CHECKOUT") else {
        eprintln!("NOEVIA_CORE_CHECKOUT not set: skipped");
        return;
    };
    let script = r#"
      const path = require('node:path');
      const core = process.argv[1];
      const { autoRolesState } = require(path.join(core, 'server/rust-auto-roles.cjs'));
      const { missingRoles } = require(path.join(core, 'server/auto-roles-check.cjs'));
      const { createChatMachines } = require(path.join(core, 'server/chat-machines.cjs'));
      const cases = JSON.parse(process.argv[2]);
      (async () => {
        const out = [];
        for (const c of cases) {
          const s = c.machines;
          const findMachine = (id) => (s.machines || []).find((m) => m.id === id) || null;
          const ROLE_TO_SVC = { fast: 'chatFast', smart: 'chatSmart', code: 'chatCode', creative: 'chatCreative', vision: 'vision' };
          const machinesApi = {
            machine: findMachine,
            chatTarget(role) {
              const svc = ROLE_TO_SVC[role];
              const a = s.assignments && s.assignments[svc];
              if (!a || !a.machine) return null;
              const m = findMachine(a.machine);
              if (!m) return null;
              return { role, service: svc, machine: { id: m.id, name: m.name, address: m.address }, port: a.port, model: a.model, baseUrl: `${m.address}:${a.port}` };
            },
          };
          const cm = createChatMachines({ machines: machinesApi });
          const st = await autoRolesState({
            servedCatalogue: async () => c.catalogue,
            remoteRoles: () => cm.remoteRoles(),
            machineModels: () => cm.machineModels(),
          });
          const localRoles = c.roles ? Object.fromEntries(Object.entries(c.roles).filter(([k]) => !st.machineRoles.includes(k))) : null;
          const missing = missingRoles(localRoles, st.catalogue);
          const configured = !!c.roles;
          const ans = { configured, roles: configured ? c.roles : null, missing };
          if (st.machineModels.length) ans.machineModels = st.machineModels;
          out.push(JSON.stringify(ans));
        }
        process.stdout.write(JSON.stringify(out));
      })().catch((e) => { console.error(e); process.exit(1); });
    "#;

    let cases = serde_json::json!([
        {
            "name": "unconfigured_empty",
            "catalogue": [{"name": "alpha", "missingFile": false}],
            "machines": {"version": 1, "machines": [], "assignments": {}},
            "roles": null
        },
        {
            "name": "all_local_present_and_missing_file",
            "catalogue": [{"name": "alpha", "missingFile": false}, {"name": "ghost", "missingFile": true}],
            "machines": {"version": 1, "machines": [], "assignments": {}},
            "roles": {"fast": "alpha", "smart": "ghost", "vision": "gone", "code": "", "creative": "alpha"}
        },
        {
            "name": "remote_machines_order_and_1855_dedupe",
            "catalogue": [{"name": "alpha", "missingFile": false}, {"name": "ghost", "missingFile": true}],
            "machines": {
                "version": 1,
                "machines": [
                    {"id": "m1", "name": "Box One", "address": "http://10.0.0.1"},
                    {"id": "m2", "name": "Box Two", "address": "http://10.0.0.2"}
                ],
                "assignments": {
                    "chatFast": {"machine": "m1", "port": 8080, "model": "alpha"},
                    "chatCode": {"machine": "m1", "port": 8080, "model": "shared-remote"},
                    "vision": {"machine": "m1", "port": 8080, "model": "shared-remote"},
                    "chatCreative": {"machine": "m2", "port": 8081, "model": "ghost"}
                }
            },
            "roles": {"fast": "not-local", "smart": "ghost", "vision": "shared-remote", "code": "shared-remote", "creative": "ghost"}
        },
        {
            "name": "catalogue_null_keeps_all_machine_models",
            "catalogue": null,
            "machines": {
                "version": 1,
                "machines": [{"id": "m1", "name": "Box One", "address": "http://10.0.0.1"}],
                "assignments": {
                    "chatSmart": {"machine": "m1", "port": 8080, "model": "alpha"},
                    "vision": {"machine": "m1", "port": 8080, "model": "beta"}
                }
            },
            "roles": {"fast": "anything", "smart": "alpha"}
        }
    ]);

    let out = std::process::Command::new("node")
        .arg("-e")
        .arg(script)
        .arg(&core)
        .arg(cases.to_string())
        .stdin(std::process::Stdio::null())
        .output()
        .expect("node runs");
    assert!(
        out.status.success(),
        "node oracle failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let expected: Vec<String> = serde_json::from_slice(&out.stdout).unwrap();

    for (case, core_json) in cases.as_array().unwrap().iter().zip(&expected) {
        let cat: Option<Vec<(String, bool)>> = case["catalogue"].as_array().map(|arr| {
            arr.iter()
                .map(|m| {
                    (
                        m["name"].as_str().unwrap().to_owned(),
                        m["missingFile"].as_bool().unwrap_or(false),
                    )
                })
                .collect()
        });
        let published =
            noevia_server::auto_roles_routes::native_published(cat.as_deref(), &case["machines"]);
        let roles_j = js_json::wtf16::parse(&case["roles"].to_string()).unwrap();
        let rust_json = noevia_server::auto_roles_routes::answer(roles_j, &published);
        assert_eq!(
            &rust_json, core_json,
            "parity mismatch on case {}",
            case["name"]
        );
    }
}
