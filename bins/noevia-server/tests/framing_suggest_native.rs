//! Node-off area A (sbstndalton/noevia#3518): `POST /api/chat-framing/suggest` with
//! `NOEVIA_RUST_FRAMING_SUGGEST` ON and OFF, with Node answering and with Node stopped, through a whole
//! front on loopback. The decision service and the embedding endpoint are synthetic stand-ins on
//! 127.0.0.1 (no model runs); Node is a stand-in for core's bridge, or a closed port (Node stopped).
//! Synthetic data only.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use js_json::JValue;
use noevia_server::config::Config;
use noevia_server::serve::{serve, Limits};
use server_store::rusqlite::Connection;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const SCHEMA: &str = include_str!("../../../crates/server-store/tests/fixtures/node-schema.sql");
const CODE: &str = "synthetic-framing-code";
const ORIGIN: &str = "http://127.0.0.1:18021";
const STORE_TOKEN: &str = "synthetic-store-token-0123456789abcdef";
const START: &str = "0123456789abcdef0123456789abcdef";
const PATH: &str = "/api/chat-framing/suggest";
const BRIDGE_ANSWER: &str = r#"{"frame":{"kind":"question","from":"node"},"reason":null}"#;

type Seen = Arc<Mutex<Vec<String>>>;

/// An axum stand-in on 127.0.0.1:0 answering every request with `answer(path, body)`.
async fn stand_in(answer: fn(&str, &str) -> (u16, String)) -> (SocketAddr, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let s = Arc::clone(&seen);
    let app = axum::Router::new().fallback(move |req: axum::extract::Request| {
        let s = Arc::clone(&s);
        async move {
            let path = req.uri().path().to_owned();
            let bytes = axum::body::to_bytes(req.into_body(), 8 << 20)
                .await
                .unwrap();
            let body = String::from_utf8(bytes.to_vec()).unwrap();
            s.lock().unwrap().push(format!("{path} {body}"));
            let (status, text) = answer(&path, &body);
            axum::response::Response::builder()
                .status(status)
                .header("content-type", "application/json")
                .body(axum::body::Body::from(text))
                .unwrap()
        }
    });
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (addr, seen)
}

/// The decision service: the kind is `idea`; a project or tag question picks the first (best ranked)
/// option.
fn decision(_path: &str, body: &str) -> (u16, String) {
    let req = js_json::wtf16::parse(body).unwrap();
    let ids: Vec<String> = match req.get("options") {
        JValue::Arr(os) => os
            .iter()
            .map(|o| o.get("id").as_str().unwrap().to_owned())
            .collect(),
        _ => panic!("options: {body}"),
    };
    let sel = if ids.iter().any(|i| i == "idea") {
        "idea".to_owned()
    } else {
        ids[0].clone()
    };
    let rest = 0.1 / (ids.len() as f64 - 1.0);
    let scores = JValue::Obj(
        ids.iter()
            .map(|i| (i.clone(), JValue::Num(if *i == sel { 0.9 } else { rest })))
            .collect(),
    );
    let out = JValue::obj([
        ("selected", JValue::from(sel.as_str())),
        ("scores", scores),
        (
            "model",
            JValue::from(noevia_server::chat_decision_native::REPORTED_MODEL),
        ),
    ]);
    (200, js_json::stringify(&out).unwrap())
}

/// The embedding endpoint: a text about the garden points one way, anything else the other.
fn embeddings(path: &str, body: &str) -> (u16, String) {
    assert_eq!(path, "/v1/embeddings", "{path}");
    let req: serde_json::Value = serde_json::from_str(body).unwrap();
    let data: Vec<serde_json::Value> = req["input"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let v = if t.as_str().unwrap().to_lowercase().contains("garden") {
                [1.0, 0.0]
            } else {
                [0.0, 1.0]
            };
            serde_json::json!({"index": i, "embedding": v})
        })
        .collect();
    (200, serde_json::json!({ "data": data }).to_string())
}

/// core's bridge: a fixed answer that names Node.
fn bridge(_path: &str, _body: &str) -> (u16, String) {
    (200, BRIDGE_ANSWER.to_owned())
}

struct Front {
    dir: tempfile::TempDir,
    addr: SocketAddr,
    jar: String,
    csrf: String,
    node: Seen,
    decisions: Seen,
    embeds: Seen,
}

struct Setup {
    native: bool,
    node_up: bool,
    framing: bool,
}

async fn front(s: Setup) -> Front {
    let (decision_addr, decisions) = stand_in(decision).await;
    let (embed_addr, embeds) = stand_in(embeddings).await;
    let (node_addr, node) = if s.node_up {
        stand_in(bridge).await
    } else {
        // Node stopped: a port nothing listens on.
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        drop(l);
        (addr, Arc::new(Mutex::new(Vec::new())))
    };
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().to_path_buf();
    let c = Connection::open(server_store::db_path(&data)).unwrap();
    c.execute_batch(SCHEMA).unwrap();
    c.execute(
        "INSERT INTO settings VALUES('setup_code_hash', ?1)",
        [server_auth::js::digest(CODE)],
    )
    .unwrap();
    std::fs::write(
        data.join("embedding-config.json"),
        format!(
            r#"{{"version":1,"active":{{"model":"qa-embed","profile":"nomic-v1","baseUrl":"http://{embed_addr}"}}}}"#
        ),
    )
    .unwrap();
    let mut env: HashMap<&str, String> = HashMap::new();
    env.insert("NOEVIA_LEGACY_UPSTREAM", format!("http://{node_addr}"));
    env.insert("UI_PORT", "1".into());
    env.insert("UI_DATA_DIR", data.display().to_string());
    env.insert("NOEVIA_WEB_DIST", data.join("dist").display().to_string());
    env.insert("PUBLIC_ORIGIN", ORIGIN.into());
    env.insert("NOEVIA_START_ID", START.into());
    env.insert("NOEVIA_PROJECT_STORE_TOKEN", STORE_TOKEN.into());
    env.insert("COWORK_DECISION_URL", format!("http://{decision_addr}"));
    if s.framing {
        env.insert("NOEVIA_FEATURE_CHAT_FRAMING", "true".into());
    }
    if s.native {
        env.insert(
            noevia_server::chat_framing_suggest_native::SWITCH,
            "1".into(),
        );
    }
    let app = noevia_server::App::new(Config::from_lookup(|k| env.get(k).cloned()).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(serve(
        listener,
        app,
        Limits::default(),
        std::future::pending(),
    ));
    let setup = format!(
        r#"{{"setupCode":"{CODE}","username":"owner","password":"synthetic framing password","diaryEnabled":false}}"#
    );
    let mut st = TcpStream::connect(addr).await.unwrap();
    let req = format!("POST /api/setup/complete HTTP/1.1\r\nhost: front.test\r\nconnection: close\r\norigin: {ORIGIN}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{setup}", setup.len());
    st.write_all(req.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    st.read_to_end(&mut out).await.unwrap();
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
    // The account's workspace: two Chat-mode projects, an archived and an internal one, chats with tags.
    let udir = data.join("users").join(&user);
    std::fs::create_dir_all(&udir).unwrap();
    std::fs::write(
        udir.join("projects.json"),
        r#"{"projects":[
          {"id":"p-garden","name":"Garden plans","chats":[
            {"id":"c-roses","title":"Garden roses","updatedAt":5,"frame":{"kind":"idea","tags":["garden"]}}]},
          {"id":"p-tax","name":"Tax papers","chats":[
            {"id":"c-tax","title":"Tax deadline","updatedAt":9,"frame":{"kind":"action","tags":["tax"]}}]},
          {"id":"p-old","name":"Old garden","archived":true,"chats":[]},
          {"id":"cowork-diary-extras","name":"Diary garden","chats":[
            {"id":"c-hidden","title":"Hidden garden","updatedAt":99}]}
        ]}"#,
    )
    .unwrap();
    std::fs::write(
        udir.join("free-chats.json"),
        r#"[{"id":"c-free","title":"Weekend garden","updatedAt":7},{"id":"c-self","title":"This garden chat","updatedAt":10}]"#,
    )
    .unwrap();
    Front {
        dir,
        addr,
        jar,
        csrf,
        node,
        decisions,
        embeds,
    }
}

async fn post(f: &Front, body: &str) -> (u16, String) {
    let mut c = TcpStream::connect(f.addr).await.unwrap();
    let req = format!("POST {PATH} HTTP/1.1\r\nhost: front.test\r\nconnection: close\r\norigin: {ORIGIN}\r\ncontent-type: application/json\r\ncontent-length: {}\r\ncookie: {}\r\nx-csrf-token: {}\r\n\r\n{body}", body.len(), f.jar, f.csrf);
    c.write_all(req.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    tokio::time::timeout(std::time::Duration::from_secs(60), c.read_to_end(&mut out))
        .await
        .unwrap()
        .unwrap();
    let text = String::from_utf8(out).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    (head[9..12].parse().unwrap(), body.to_owned())
}

const GARDEN: &str = r#"{"message":"How should I plan my garden this spring?","chatId":"c-self"}"#;
const FRAMED: &str = r#"{"frame":{"projectId":"p-garden","kind":"idea","tags":["garden"],"links":["c-free","c-roses"],"confirmed":false,"source":"suggested"},"reason":null}"#;

#[tokio::test(flavor = "multi_thread")]
async fn switch_on_frames_natively_with_node_up_and_with_node_stopped() {
    for node_up in [true, false] {
        let f = front(Setup {
            native: true,
            node_up,
            framing: true,
        })
        .await;
        let (status, body) = post(&f, GARDEN).await;
        assert_eq!((status, body.as_str()), (200, FRAMED), "node_up={node_up}");
        // Core's bridge was never asked.
        assert!(f.node.lock().unwrap().is_empty(), "node_up={node_up}");
        // Kind, then project and tag: three decisions, one embedding batch of 1 + 2 chats + 2 projects
        // + 2 tags (this chat, the internal project and the archived one are not offered).
        let decisions = f.decisions.lock().unwrap().clone();
        assert_eq!(decisions.len(), 3, "{decisions:?}");
        assert!(decisions[0].contains("What kind of chat does this first message start?"));
        let embeds = f.embeds.lock().unwrap().clone();
        assert_eq!(embeds.len(), 1, "{embeds:?}");
        // The client writes every unit escaped; compare the decoded texts.
        let (path, sent) = embeds[0].split_once(' ').unwrap();
        assert_eq!(path, "/v1/embeddings");
        let sent: serde_json::Value = serde_json::from_str(sent).unwrap();
        assert_eq!(
            sent["input"],
            serde_json::json!([
                "How should I plan my garden this spring?",
                "Tax deadline",
                "Weekend garden",
                "Garden roses",
                "Garden plans",
                "Tax papers",
                "garden",
                "tax"
            ])
        );
        assert_eq!(sent["model"], "qa-embed");
        // The text-free decision-log line.
        let log = std::fs::read_to_string(f.dir.path().join("system-one-decisions.jsonl")).unwrap();
        // core's record() spreads the entry over its own fields, so the frame's kind is the line's `kind`.
        let line = log
            .lines()
            .find(|l| l.contains(r#""purpose":"chat.frame""#))
            .unwrap();
        assert!(line.contains(r#""kind":"idea""#), "{line}");
        assert!(
            line.contains(r#""purpose":"chat.frame","framed":true"#),
            "{line}"
        );
        assert!(!line.contains("garden"), "{line}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn switch_off_keeps_the_bridge_and_node_stopped_is_the_old_break() {
    // Node up: the bridge's answer, unchanged.
    let f = front(Setup {
        native: false,
        node_up: true,
        framing: true,
    })
    .await;
    assert_eq!(post(&f, GARDEN).await, (200, BRIDGE_ANSWER.to_owned()));
    assert_eq!(f.node.lock().unwrap().len(), 1);
    assert!(f.decisions.lock().unwrap().is_empty());
    // Node stopped: the fail-open answer (what #3518 fixes with the switch on).
    let f = front(Setup {
        native: false,
        node_up: false,
        framing: true,
    })
    .await;
    assert_eq!(
        post(&f, GARDEN).await,
        (200, r#"{"frame":null,"reason":"error"}"#.to_owned())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn switch_on_disabled_and_empty_answers_and_the_route_rules_stay() {
    let f = front(Setup {
        native: true,
        node_up: false,
        framing: false,
    })
    .await;
    assert_eq!(
        post(&f, GARDEN).await,
        (200, r#"{"frame":null,"reason":"disabled"}"#.to_owned())
    );
    let f = front(Setup {
        native: true,
        node_up: false,
        framing: true,
    })
    .await;
    assert_eq!(
        post(&f, r#"{"message":" \n\t"}"#).await,
        (200, r#"{"frame":null,"reason":"empty"}"#.to_owned())
    );
    // The front's own checks run first, as before.
    assert_eq!(post(&f, "{").await.0, 400);
    assert_eq!(post(&f, r#"{"message":5}"#).await.0, 400);
    assert!(f.decisions.lock().unwrap().is_empty());
    assert!(f.node.lock().unwrap().is_empty());
}
