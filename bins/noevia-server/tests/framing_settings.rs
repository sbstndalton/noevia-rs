//! `GET` and `PUT /api/admin/framing-settings` through the real front with
//! NOEVIA_RUST_FRAMING_SETTINGS=1, replayed against the recorded Node oracle
//! (tests/fixtures/framing-settings-node.v1.json, made by framing-settings-generate.cjs from
//! noevia-core origin/main). Every case has its own data directory and its own front; the
//! legacy upstream is dead, so a request that fell through to Node would fail.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]
use noevia_server::{
    config::Config,
    serve::{serve, Limits},
    App,
};
use server_store::rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
};

const A: &str = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
const B: &str = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb";
const P: &str = "/api/admin/framing-settings";
const ORACLE: &str = include_str!("fixtures/framing-settings-node.v1.json");

fn hex(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))
}

/// One request; `cookie` is None for no session. Returns the status and the body text.
async fn call(
    addr: std::net::SocketAddr,
    method: &str,
    cookie: Option<&str>,
    body: &[u8],
) -> (u16, String) {
    let mut s = TcpStream::connect(addr).await.unwrap();
    // A signed-in request that is not a GET carries the same origin and CSRF token the front checks
    // before any route (core index.cjs CSRF gate), so the route's own 405 and PUT answers are reached.
    let cookie = cookie.map_or(String::new(), |c| {
        let csrf = if method == "GET" {
            String::new()
        } else {
            format!("Origin: http://{addr}\r\nX-CSRF-Token: csrf\r\n")
        };
        format!("Cookie: {c}\r\n{csrf}")
    });
    let head = format!(
        "{method} {P} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n{cookie}Content-Length: {}\r\n",
        body.len()
    );
    s.write_all(format!("{head}\r\n").as_bytes()).await.unwrap();
    let _ = s.write_all(body).await;
    let mut bytes = Vec::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(15),
        s.read_to_end(&mut bytes),
    )
    .await
    .unwrap()
    .unwrap();
    let text = String::from_utf8(bytes).unwrap();
    let (h, b) = text.split_once("\r\n\r\n").unwrap();
    (
        h.split_whitespace().nth(1).unwrap().parse().unwrap(),
        b.to_string(),
    )
}

struct Front {
    addr: std::net::SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

async fn front(dir: &std::path::Path) -> Front {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let env = HashMap::from([
        ("NOEVIA_LEGACY_UPSTREAM", "http://127.0.0.1:9".to_string()),
        ("UI_DATA_DIR", dir.display().to_string()),
        ("PUBLIC_ORIGIN", format!("http://{addr}")),
        ("NOEVIA_RUST_FRAMING_SETTINGS", "1".to_string()),
    ]);
    let app = App::new(Config::from_lookup(|k| env.get(k).cloned()).unwrap());
    let (tx, rx) = oneshot::channel();
    let task = tokio::spawn(serve(listener, app, Limits::default(), async {
        let _ = rx.await;
    }));
    Front {
        addr,
        stop: Some(tx),
        task,
    }
}

impl Front {
    async fn stop(mut self) {
        let _ = self.stop.take().unwrap().send(());
        let _ = self.task.await;
    }
}

/// A schema-complete data directory with an administrator and a member session.
fn seed(dir: &std::path::Path) -> Connection {
    let db = Connection::open(dir.join("cowork.db")).unwrap();
    db.execute_batch(include_str!(
        "../../../crates/server-store/tests/fixtures/node-schema.sql"
    ))
    .unwrap();
    let now = noevia_server::identity::now_ms();
    for (uid, role, t) in [(A, "admin", "admin-token"), (B, "member", "member-token")] {
        db.execute("INSERT INTO users(id,username,username_norm,display_name,role,password_hash,webauthn_user_id,created_at,updated_at) VALUES(?1,?1,?1,'Synthetic',?2,'x',?1,?3,?3)", (uid, role, now))
            .unwrap();
        db.execute(
            "INSERT INTO sessions VALUES(?1,?2,?3,?4,?4,?5,'ua','127.0.0.1')",
            (hex(t), uid, hex("csrf"), now, now + 86400000),
        )
        .unwrap();
    }
    db
}

fn stored(db: &Connection) -> Option<String> {
    db.query_row(
        "SELECT value FROM settings WHERE key='framing:roles'",
        [],
        |r| r.get(0),
    )
    .ok()
}

fn audits(db: &Connection) -> Vec<(String, String, String)> {
    let mut st = db
        .prepare("SELECT actor_user_id,target_user_id,action,detail FROM audit_events WHERE action LIKE 'framing.%' ORDER BY id")
        .unwrap();
    st.query_map([], |r| {
        let actor: String = r.get(0)?;
        let target: String = r.get(1)?;
        Ok((format!("{actor}/{target}"), r.get(2)?, r.get(3)?))
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

const ADMIN: &str = "cowork_session=admin-token; cowork_csrf=csrf";
const MEMBER: &str = "cowork_session=member-token; cowork_csrf=csrf";

#[tokio::test]
async fn framing_settings_replay_the_recorded_node_oracle() {
    let oracle: serde_json::Value = serde_json::from_str(ORACLE).unwrap();
    let cases = oracle["cases"].as_array().unwrap();
    assert!(cases.len() > 150, "the oracle has {} cases", cases.len());
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let d = tempfile::tempdir().unwrap();
        let db = seed(d.path());
        if let Some(seed) = case["seed"].as_str() {
            db.execute(
                "INSERT INTO settings(key,value) VALUES('framing:roles', ?1)",
                [seed],
            )
            .unwrap();
        }
        let cookie = match case["user"].as_str().unwrap() {
            "admin" => Some(ADMIN),
            "member" => Some(MEMBER),
            _ => None,
        };
        let body: Vec<u8> = match (case["bodyLength"].as_u64(), case["body"].as_str()) {
            (Some(n), _) => vec![b' '; n as usize],
            (None, Some(raw)) => raw.as_bytes().to_vec(),
            (None, None) => Vec::new(),
        };
        let front = front(d.path()).await;
        let (status, text) =
            call(front.addr, case["method"].as_str().unwrap(), cookie, &body).await;
        let stored_after = stored(&db);
        let audit_after = audits(&db);
        front.stop().await;

        let expect = &case["expect"];
        assert_eq!(
            status,
            expect["status"].as_u64().unwrap() as u16,
            "{name}: status"
        );
        let want_body = expect["body"].as_str().unwrap();
        if status == 200 {
            assert_eq!(text, want_body, "{name}: body");
        } else {
            let got: serde_json::Value = serde_json::from_str(&text).unwrap();
            let want: serde_json::Value = serde_json::from_str(want_body).unwrap();
            assert_eq!(got, want, "{name}: error body");
        }
        assert_eq!(
            stored_after,
            expect["stored"].as_str().map(str::to_string),
            "{name}: stored row"
        );
        let want_audits: Vec<(String, String, String)> = expect["audits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| {
                let actor = a["actor"].as_str().unwrap();
                (
                    format!("{actor}/{actor}"),
                    a["action"].as_str().unwrap().to_string(),
                    a["detail"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        assert_eq!(audit_after, want_audits, "{name}: audit rows");
    }
}
