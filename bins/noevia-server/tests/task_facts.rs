//! `NOEVIA_RUST_TASK_FACTS` (src/task_facts.rs) through the whole front. With the front running Code
//! (`NOEVIA_CODE_EXECUTOR=rust`) and Browser (`NOEVIA_RUST_BROWSER=1`) tasks, core's task facts bridge
//! answers only the flag and the role (core rust-task-facts.cjs). A synthetic core on 127.0.0.1 answers
//! the bridge the way core does for the same settings, and records every request it is sent.
//!
//! The parity check: the same requests through a front left on core's bridge (unset) and a front
//! answering itself (`rust`) give the same status and body, and the `rust` front never calls the bridge
//! for a surface it runs. A surface it does not run still asks core. QA-named data only; loopback only.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use noevia_server::config::Config;
use noevia_server::serve::{serve, Limits};
use serde_json::{json, Value};
use server_store::rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const SCHEMA: &str = include_str!("../../../crates/server-store/tests/fixtures/node-schema.sql");
const STORE_TOKEN: &str = "synthetic-store-token-0123456789abcdef";
const START: &str = "0123456789abcdef0123456789abcdef";
const OWNER: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
const MEMBER: &str = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
const PROJECT: &str = "qa-project";
const FACTS: &str = "/internal/tasks/facts";
const TASK: &str = "0123abcd-0123-4abc-8def-0123456789ab";

fn hex(s: &str) -> String {
    Sha256::digest(s.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// What the synthetic core answers on the facts bridge, and every request it was sent.
#[derive(Clone, Default)]
struct Core {
    /// `None`: answer as core does from the rig's settings (see [`Rig::core_answer`]).
    scripted: Arc<Mutex<Option<(u16, Value)>>>,
    seen: Arc<Mutex<Vec<(String, String, Value)>>>,
    data: Arc<Mutex<PathBuf>>,
    env: Arc<Mutex<HashMap<String, String>>>,
}

async fn read_request(c: &mut TcpStream) -> Option<(String, String, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = c.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&buf[..end]).to_string();
        let want = head
            .lines()
            .find_map(|l| {
                l.to_ascii_lowercase()
                    .strip_prefix("content-length:")
                    .map(|v| v.trim().parse::<usize>().unwrap())
            })
            .unwrap_or(0);
        if buf.len() >= end + 4 + want {
            let mut first = head.lines().next()?.split(' ');
            let (m, p) = (first.next()?.to_string(), first.next()?.to_string());
            return Some((m, p, buf[end + 4..end + 4 + want].to_vec()));
        }
    }
}

/// core features.cjs `selected` + `enabled` for the two flags, and rust-task-facts.cjs `handle` for a
/// surface the front runs: the synthetic core's answer, written from core's source, not from the port.
fn core_rule(data: &Path, env: &HashMap<String, String>, body: &Value) -> (u16, Value) {
    let surface = body["surface"].as_str().unwrap_or("");
    let admin = body["admin"] == json!(true);
    let (name, env_name) = match surface {
        "code" => ("codeHarness", "NOEVIA_FEATURE_CODE_HARNESS"),
        "browser" => ("browserExecutor", "NOEVIA_FEATURE_BROWSER_EXECUTOR"),
        _ => return (400, json!({"error": "A user and a surface are required."})),
    };
    let parsed = env.get(env_name).and_then(|raw| {
        match raw.trim().to_lowercase().as_str() {
            "" => None,
            "1" | "true" | "on" | "yes" => Some(true),
            "0" | "false" | "off" | "no" => Some(false),
            other => panic!("the rig sets no invalid env value: {other}"),
        }
    });
    let value = parsed.unwrap_or_else(|| {
        let db = Connection::open(server_store::db_path(data)).unwrap();
        let saved: Option<String> = db
            .query_row(
                "SELECT CASE WHEN typeof(value)='text' AND value IN ('true','false') THEN value ELSE NULL END FROM settings WHERE key=?1",
                [format!("feature:{name}")],
                |r| r.get(0),
            )
            .ok()
            .flatten();
        saved.as_deref() == Some("true")
    });
    // rust-browser-executor.cjs nativeBrowserReason: the front's engine decides.
    let available = surface != "browser"
        || env
            .get("NOEVIA_BROWSER_ENGINE")
            .is_some_and(|e| !e.trim().is_empty());
    if !(available && value) {
        return (200, json!({"enabled": false}));
    }
    if !admin {
        return (200, json!({"enabled": true}));
    }
    (200, json!({"enabled": true, "owner": "front"}))
}

async fn core(core: Core) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut c, _)) = listener.accept().await {
            let core = core.clone();
            tokio::spawn(async move {
                let Some((method, path, body)) = read_request(&mut c).await else {
                    return;
                };
                let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let (status, value) = if path == FACTS {
                    let scripted = core.scripted.lock().unwrap().clone();
                    scripted.unwrap_or_else(|| {
                        let data = core.data.lock().unwrap().clone();
                        let env = core.env.lock().unwrap().clone();
                        core_rule(&data, &env, &body)
                    })
                } else {
                    (418, json!({"error": "QA core answered this", "path": path}))
                };
                core.seen.lock().unwrap().push((method, path, body));
                let text = value.to_string();
                let out = format!("HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}", text.len());
                let _ = c.write_all(out.as_bytes()).await;
            });
        }
    });
    addr
}

fn seed(data: &Path) {
    let db = Connection::open(server_store::db_path(data)).unwrap();
    db.execute_batch(SCHEMA).unwrap();
    let now = noevia_server::identity::now_ms();
    for (uid, name, role) in [
        (OWNER, "QA Owner", "admin"),
        (MEMBER, "QA Member", "member"),
    ] {
        db.execute(
            "INSERT INTO users(id,username,username_norm,display_name,role,password_hash,webauthn_user_id,created_at,updated_at) VALUES(?1,?2,lower(?2),?2,?3,'x',?1,1,1)",
            (uid, name, role),
        )
        .unwrap();
        db.execute(
            "INSERT INTO sessions VALUES(?1,?2,?3,?4,?4,?5,'ua','127.0.0.1')",
            (
                hex(&format!("qa-token-{uid}")),
                uid,
                hex("qa-csrf"),
                now,
                now + 86_400_000,
            ),
        )
        .unwrap();
        let home = data.join("users").join(uid);
        std::fs::create_dir_all(home.join("jobs")).unwrap();
        std::fs::write(
            home.join("projects.json"),
            format!(r#"{{"projects":[{{"id":"{PROJECT}","name":"QA project","goal":"g","instructions":"i","pinned":false,"archived":false,"sourceFolders":[],"memories":[],"files":[],"routing":"auto","modes":["chat"],"toolboxes":["core"],"toolsMode":"auto","chats":[],"createdAt":1,"updatedAt":2}}]}}"#),
        )
        .unwrap();
    }
}

struct Rig {
    _dir: tempfile::TempDir,
    data: PathBuf,
    addr: SocketAddr,
    core: Core,
}

/// One front over its own data directory. `env` adds to (or, with an empty value, removes from) the
/// base environment: both executors on, a browser engine configured (never contacted by a read).
async fn rig(extra: &[(&str, &str)]) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let data = base.join("data");
    std::fs::create_dir_all(&data).unwrap();
    seed(&data);
    let c = Core::default();
    let core_addr = core(c.clone()).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut env: HashMap<String, String> = HashMap::from([
        ("NOEVIA_LEGACY_UPSTREAM".into(), format!("http://{core_addr}")),
        ("UI_PORT".into(), "1".into()),
        ("UI_DATA_DIR".into(), data.display().to_string()),
        (
            "NOEVIA_WEB_DIST".into(),
            data.join("dist").display().to_string(),
        ),
        ("PUBLIC_ORIGIN".into(), format!("http://{addr}")),
        ("NOEVIA_START_ID".into(), START.into()),
        ("NOEVIA_PROJECT_STORE_TOKEN".into(), STORE_TOKEN.into()),
        ("PATH".into(), std::env::var("PATH").unwrap_or_default()),
        ("HOME".into(), base.display().to_string()),
        ("NOEVIA_CODE_EXECUTOR".into(), "rust".into()),
        ("NOEVIA_RUST_BROWSER".into(), "1".into()),
        ("NOEVIA_BROWSER_ENGINE".into(), "http://127.0.0.1:9".into()),
    ]);
    for (k, v) in extra {
        if v.is_empty() {
            env.remove(*k);
        } else {
            env.insert((*k).to_string(), (*v).to_string());
        }
    }
    *c.data.lock().unwrap() = data.clone();
    *c.env.lock().unwrap() = env.clone();
    let app = noevia_server::App::new(Config::from_lookup(|k| env.get(k).cloned()).unwrap());
    tokio::spawn(serve(
        listener,
        app,
        Limits::default(),
        std::future::pending(),
    ));
    Rig {
        _dir: dir,
        data,
        addr,
        core: c,
    }
}

impl Rig {
    async fn call(&self, user: &str, method: &str, path: &str, body: Option<&str>) -> (u16, Value) {
        let body = body.unwrap_or("");
        let mut s = TcpStream::connect(self.addr).await.unwrap();
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: {a}\r\nConnection: close\r\nCookie: cowork_session=qa-token-{user}; cowork_csrf=qa-csrf\r\nOrigin: http://{a}\r\nX-CSRF-Token: qa-csrf\r\nContent-Type: application/json\r\nContent-Length: {n}\r\n\r\n{body}",
            a = self.addr,
            n = body.len()
        );
        s.write_all(req.as_bytes()).await.unwrap();
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out).await;
        let end = out.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&out[..end]).to_ascii_lowercase();
        let status = head[9..12].parse().unwrap();
        (
            status,
            serde_json::from_slice(&out[end + 4..]).unwrap_or(Value::Null),
        )
    }

    /// A settings row as core's admin panel writes one (`value` as given: text or another type).
    fn setting(&self, key: &str, value: Option<&dyn server_store::rusqlite::ToSql>) {
        let db = Connection::open(server_store::db_path(&self.data)).unwrap();
        db.execute("DELETE FROM settings WHERE key=?1", [key]).unwrap();
        if let Some(value) = value {
            let key: &dyn server_store::rusqlite::ToSql = &key;
            db.execute("INSERT INTO settings(key,value) VALUES(?1,?2)", [key, value])
                .unwrap();
        }
    }

    /// How many facts bridge calls core was sent, by surface.
    fn asked(&self, surface: &str) -> usize {
        self.core
            .seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, p, b)| p == FACTS && b["surface"] == json!(surface))
            .count()
    }
}

/// Every read and one action of each surface, as an owner and a member.
fn requests() -> Vec<(&'static str, &'static str, String, Option<&'static str>)> {
    let mut out = Vec::new();
    for user in [OWNER, MEMBER] {
        out.push((user, "GET", "/api/code/active".to_string(), None));
        out.push((user, "GET", format!("/api/projects/{PROJECT}/code"), None));
        out.push((
            user,
            "GET",
            format!("/api/projects/{PROJECT}/code/{TASK}"),
            None,
        ));
        out.push((user, "GET", format!("/api/projects/{PROJECT}/browser"), None));
        out.push((
            user,
            "GET",
            format!("/api/projects/{PROJECT}/browser/{TASK}"),
            None,
        ));
        out.push((
            user,
            "GET",
            "/api/projects/qa-missing/code".to_string(),
            None,
        ));
        out.push((
            user,
            "POST",
            format!("/api/projects/{PROJECT}/code/{TASK}/cancel"),
            None,
        ));
        out.push((
            user,
            "POST",
            format!("/api/projects/{PROJECT}/browser/{TASK}/cancel"),
            None,
        ));
    }
    out
}

type Setting = (&'static str, Option<Value>);

/// The settings states the parity runs through (`None`: no row).
fn states() -> Vec<Vec<Setting>> {
    vec![
        vec![],
        vec![("feature:codeHarness", Some(json!("true")))],
        vec![("feature:browserExecutor", Some(json!("true")))],
        vec![
            ("feature:codeHarness", Some(json!("true"))),
            ("feature:browserExecutor", Some(json!("true"))),
        ],
        vec![
            ("feature:codeHarness", Some(json!("false"))),
            ("feature:browserExecutor", Some(json!("false"))),
        ],
        // Not a typed boolean: the default (off), as features.cjs reads it. (The column's TEXT
        // affinity stores the integer as the text '1'.)
        vec![
            ("feature:codeHarness", Some(json!("TRUE"))),
            ("feature:browserExecutor", Some(json!(1))),
        ],
        vec![("feature:codeHarness", Some(json!(" true")))],
    ]
}

fn apply(rig: &Rig, state: &[Setting]) {
    for key in ["feature:codeHarness", "feature:browserExecutor"] {
        rig.setting(key, None);
    }
    for (key, value) in state {
        match value {
            Some(Value::String(s)) => rig.setting(key, Some(s)),
            Some(Value::Number(n)) => rig.setting(key, Some(&n.as_i64().unwrap())),
            _ => rig.setting(key, None),
        }
    }
}

async fn parity(extra: &[(&str, &str)]) {
    let mut core_env = extra.to_vec();
    core_env.push(("NOEVIA_RUST_TASK_FACTS", ""));
    let mut rust_env = extra.to_vec();
    rust_env.push(("NOEVIA_RUST_TASK_FACTS", "rust"));
    let on_core = rig(&core_env).await;
    let on_rust = rig(&rust_env).await;
    for state in states() {
        apply(&on_core, &state);
        apply(&on_rust, &state);
        for (user, method, path, body) in requests() {
            let a = on_core.call(user, method, &path, body).await;
            let b = on_rust.call(user, method, &path, body).await;
            assert_eq!(a, b, "{state:?} {user} {method} {path}");
        }
    }
    assert!(on_core.asked("code") > 0 && on_core.asked("browser") > 0);
    assert_eq!(
        (on_rust.asked("code"), on_rust.asked("browser")),
        (0, 0),
        "the rust front never asks core for a surface it runs"
    );
}

#[tokio::test]
async fn rust_answers_as_core_for_every_setting_and_never_asks() {
    parity(&[]).await;
}

#[tokio::test]
async fn the_env_flag_wins_over_the_setting_in_both() {
    parity(&[
        ("NOEVIA_FEATURE_CODE_HARNESS", "true"),
        ("NOEVIA_FEATURE_BROWSER_EXECUTOR", "off"),
    ])
    .await;
    parity(&[
        ("NOEVIA_FEATURE_CODE_HARNESS", " no "),
        ("NOEVIA_FEATURE_BROWSER_EXECUTOR", "YES"),
    ])
    .await;
}

#[tokio::test]
async fn without_an_engine_browser_mode_is_off_in_both() {
    parity(&[("NOEVIA_BROWSER_ENGINE", "")]).await;
    parity(&[("NOEVIA_BROWSER_ENGINE", " \t ")]).await;
}

#[tokio::test]
async fn the_switch_off_and_owned_answers_are_core_s() {
    // Unset: every read asks core, whatever the settings say (core's answer is used).
    let rig = rig(&[]).await;
    rig.setting("feature:codeHarness", Some(&"true"));
    *rig.core.scripted.lock().unwrap() = Some((200, json!({"enabled": false})));
    let (s, v) = rig
        .call(OWNER, "GET", &format!("/api/projects/{PROJECT}/code"), None)
        .await;
    assert_eq!(
        (s, v["error"].as_str()),
        (404, Some("Code mode is not enabled on this server."))
    );
    assert_eq!(rig.asked("code"), 1);
}

#[tokio::test]
async fn shadow_asks_core_and_uses_its_answer() {
    let rig = rig(&[("NOEVIA_RUST_TASK_FACTS", "shadow")]).await;
    rig.setting("feature:codeHarness", Some(&"true"));
    // core says off while the front reads on: core's answer (the line names the difference).
    *rig.core.scripted.lock().unwrap() = Some((200, json!({"enabled": false})));
    let (s, _) = rig
        .call(OWNER, "GET", &format!("/api/projects/{PROJECT}/code"), None)
        .await;
    assert_eq!(s, 404);
    // core unavailable: the reads' 503, as before.
    *rig.core.scripted.lock().unwrap() =
        Some((503, json!({"error": "Task facts are unavailable."})));
    let (s, _) = rig.call(OWNER, "GET", "/api/code/active", None).await;
    assert_eq!(s, 503);
    assert_eq!(rig.asked("code"), 2);
}

#[tokio::test]
async fn a_surface_the_front_does_not_run_still_asks_core() {
    // Browser tasks left with core: its facts hold core's approvals, so they stay core's.
    let rig = rig(&[
        ("NOEVIA_RUST_TASK_FACTS", "rust"),
        ("NOEVIA_RUST_BROWSER", ""),
    ])
    .await;
    rig.setting("feature:browserExecutor", Some(&"true"));
    *rig.core.scripted.lock().unwrap() = Some((200, json!({"enabled": false})));
    let (s, v) = rig
        .call(OWNER, "GET", &format!("/api/projects/{PROJECT}/browser"), None)
        .await;
    assert_eq!(
        (s, v["error"].as_str()),
        (404, Some("Browser mode is not enabled on this server."))
    );
    assert_eq!(rig.asked("browser"), 1);
    // Code is the front's: answered without core.
    let (s, v) = rig.call(MEMBER, "GET", "/api/code/active", None).await;
    assert_eq!(
        (s, v["error"].as_str()),
        (404, Some("Code mode is not enabled on this server."))
    );
    assert_eq!(rig.asked("code"), 0);
}

#[tokio::test]
async fn rust_reads_the_setting_each_time() {
    // No restart: features.cjs reads the row on every enabled(); so does the front.
    let rig = rig(&[("NOEVIA_RUST_TASK_FACTS", "rust")]).await;
    let path = format!("/api/projects/{PROJECT}/code");
    assert_eq!(rig.call(MEMBER, "GET", &path, None).await.0, 404);
    rig.setting("feature:codeHarness", Some(&"true"));
    let (s, v) = rig.call(MEMBER, "GET", &path, None).await;
    assert_eq!((s, v["error"].as_str()), (403, Some("Administrator required")));
    rig.setting("feature:codeHarness", Some(&"false"));
    assert_eq!(rig.call(MEMBER, "GET", &path, None).await.0, 404);
    assert_eq!(rig.asked("code"), 0);
}
