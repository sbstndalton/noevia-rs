//! sbstndalton/noevia#2953: `GET /api/workspace/search?q=` through the real HTTP front. With
//! NOEVIA_PROJECT_TEXT_SEARCH=1 the front answers it from the signed-in account's own project text;
//! unset (or any other value) the request goes to Node like any path nobody names. A dead legacy
//! upstream makes every proxied request answer 502, which is how "went to Node" is seen here.
//! Synthetic QA accounts and files only.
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
use serde_json::{json, Value};
use server_store::rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::{collections::HashMap, path::Path, sync::Arc};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
};

const QA_A: &str = "aaaaaaaa-1111-4aaa-8aaa-aaaaaaaaaaaa";
const QA_B: &str = "bbbbbbbb-2222-4bbb-8bbb-bbbbbbbbbbbb";
const COOKIE_A: &str = "cowork_session=qa-token-a; cowork_csrf=csrf";
const COOKIE_B: &str = "cowork_session=qa-token-b; cowork_csrf=csrf";
const SWITCH: (&str, &str) = ("NOEVIA_PROJECT_TEXT_SEARCH", "1");
const ROUTE: &str = "/api/workspace/search";

fn hex(s: &str) -> String {
    Sha256::digest(s.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

async fn call(
    addr: std::net::SocketAddr,
    method: &str,
    target: &str,
    cookie: &str,
) -> (u16, String) {
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(
        format!(
            "{method} {target} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nCookie: {cookie}\r\nX-CSRF-Token: csrf\r\nOrigin: http://{addr}\r\nContent-Length: 0\r\n\r\n"
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    let mut bytes = Vec::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(20),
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

fn seed_database(dir: &Path) {
    let db = Connection::open(dir.join("cowork.db")).unwrap();
    db.execute_batch(include_str!(
        "../../../crates/server-store/tests/fixtures/node-schema.sql"
    ))
    .unwrap();
    let now = noevia_server::identity::now_ms();
    for (user, token) in [(QA_A, "qa-token-a"), (QA_B, "qa-token-b")] {
        db.execute("INSERT INTO users(id,username,username_norm,display_name,role,password_hash,webauthn_user_id,created_at,updated_at) VALUES(?1,?1,?1,'Synthetic QA','member','x',?1,1,1)", [user]).unwrap();
        db.execute(
            "INSERT INTO sessions VALUES(?1,?2,?3,?4,?4,?5,'ua','127.0.0.1')",
            (hex(token), user, hex("csrf"), now, now + 86400000),
        )
        .unwrap();
    }
}

/// Account A: an inline note, an extracted document and a file without text. Account B: one note of
/// its own, and a pointer named like A's text file (which B's directory does not hold).
fn seed_files(dir: &Path) {
    let reference = "a".repeat(64);
    let a = dir.join("users").join(QA_A);
    let sources = a.join("project-sources").join("qa-project-a");
    std::fs::create_dir_all(&sources).unwrap();
    std::fs::write(
        sources.join(format!("{reference}.txt")),
        "Page 1\r\n\tThe HELIOTROPE budget\u{0}\u{1b}[0m of account A (synthetic).",
    )
    .unwrap();
    std::fs::write(
        a.join("projects.json"),
        json!({"projects":[
            {"id":"qa-project-a","name":"QA project A","files":[
                {"name":"qa-note.md","content":"Synthetic QA note: the heliotrope plan."},
                {"name":"qa-report.pdf","textRef":reference,"chars":60},
                {"name":"qa-picture.png"},
            ]},
            {"id":"cowork-diary-extras","files":[{"name":"qa-diary.md","content":"heliotrope"}]},
        ]})
        .to_string(),
    )
    .unwrap();
    let b = dir.join("users").join(QA_B);
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(
        b.join("projects.json"),
        json!({"projects":[{"id":"qa-project-b","name":"QA project B","files":[
            {"name":"qa-b-note.md","content":"Account B's own heliotrope line."},
            {"name":"qa-b-pointer.pdf","textRef":reference},
        ]}]})
        .to_string(),
    )
    .unwrap();
}

async fn start(dir: &Path, extra: &[(&str, &str)]) -> (std::net::SocketAddr, oneshot::Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let origin = format!("http://{addr}");
    let mut env: HashMap<&str, String> = HashMap::from([
        ("NOEVIA_LEGACY_UPSTREAM", "http://127.0.0.1:9".into()),
        ("UI_DATA_DIR", dir.display().to_string()),
        ("TRUST_PROXY", "true".into()),
        ("NOEVIA_FEATURE_NATIVE_CLIENT_AUTH", "1".into()),
        ("PUBLIC_ORIGIN", origin),
    ]);
    for (k, v) in extra {
        env.insert(k, (*v).to_string());
    }
    let config = Config::from_lookup(|k| env.get(k).cloned()).unwrap();
    let app = App::new(config);
    let (stop, rx) = oneshot::channel();
    tokio::spawn(serve(
        listener,
        Arc::clone(&app),
        Limits::default(),
        async {
            let _ = rx.await;
        },
    ));
    (addr, stop)
}

fn files(reply: &str) -> Vec<(String, String, String)> {
    let v: Value = serde_json::from_str(reply).unwrap();
    v["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["projectId"].as_str().unwrap().to_owned(),
                f["name"].as_str().unwrap().to_owned(),
                f["excerpt"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[tokio::test]
async fn switch_unset_the_path_is_nodes_as_any_unlisted_one() {
    let d = tempfile::tempdir().unwrap();
    seed_database(d.path());
    seed_files(d.path());
    let target = format!("{ROUTE}?q=heliotrope");
    // noevia#3208: the switch is strict, so a misspelled "on" refuses startup instead of
    // leaving the switch silently off.
    for bad in ["true", "on", " 1", "2"] {
        let env: HashMap<&str, String> = HashMap::from([
            ("NOEVIA_LEGACY_UPSTREAM", "http://127.0.0.1:9".into()),
            ("UI_DATA_DIR", d.path().display().to_string()),
            ("TRUST_PROXY", "true".into()),
            ("NOEVIA_FEATURE_NATIVE_CLIENT_AUTH", "1".into()),
            ("PUBLIC_ORIGIN", "http://127.0.0.1:9".into()),
            ("NOEVIA_PROJECT_TEXT_SEARCH", bad.to_string()),
        ]);
        assert_eq!(
            Config::from_lookup(|k| env.get(k).cloned())
                .err()
                .as_deref(),
            Some("NOEVIA_PROJECT_TEXT_SEARCH must be unset, 0 or 1"),
            "{bad:?}"
        );
    }
    for extra in [
        &[][..],
        &[("NOEVIA_PROJECT_TEXT_SEARCH", "0")][..],
        &[("NOEVIA_PROJECT_TEXT_SEARCH", "")][..],
    ] {
        let (addr, stop) = start(d.path(), extra).await;
        // Exactly what a path nobody names gets: proxied, signed in or not.
        for cookie in [COOKIE_A, ""] {
            let unlisted = call(
                addr,
                "GET",
                "/api/qa-nobody-names-this?q=heliotrope",
                cookie,
            )
            .await;
            assert_eq!(call(addr, "GET", &target, cookie).await, unlisted);
        }
        assert_eq!(call(addr, "GET", &target, COOKIE_A).await.0, 502);
        assert_eq!(call(addr, "POST", &target, COOKIE_A).await.0, 502);
        let _ = stop.send(());
    }
}

#[tokio::test]
async fn switch_on_an_account_finds_its_own_file_text_only() {
    let d = tempfile::tempdir().unwrap();
    seed_database(d.path());
    seed_files(d.path());
    let (addr, stop) = start(d.path(), &[SWITCH]).await;
    let target = format!("{ROUTE}?q=%20HelioTrope%20");
    // The gate first, with its siblings' body.
    assert_eq!(
        call(addr, "GET", &target, "").await,
        (401, r#"{"error":"unauthorized"}"#.to_string())
    );
    assert_eq!(
        call(addr, "GET", "/api/workspace", "").await,
        (401, r#"{"error":"unauthorized"}"#.to_string())
    );
    let (status, reply) = call(addr, "GET", &target, COOKIE_A).await;
    assert_eq!(status, 200, "{reply}");
    assert_eq!(
        files(&reply),
        [
            (
                "qa-project-a".to_owned(),
                "qa-note.md".to_owned(),
                "Synthetic QA note: the heliotrope plan.".to_owned()
            ),
            (
                "qa-project-a".to_owned(),
                "qa-report.pdf".to_owned(),
                "Page 1 The HELIOTROPE budget [0m of account A (synthetic).".to_owned()
            ),
        ]
    );
    assert_eq!(
        serde_json::from_str::<Value>(&reply).unwrap()["truncated"],
        false
    );
    // Account B: its own note; nothing of account A's, by file name, project or text.
    let (status, reply) = call(addr, "GET", &target, COOKIE_B).await;
    assert_eq!(status, 200, "{reply}");
    assert_eq!(
        files(&reply),
        [(
            "qa-project-b".to_owned(),
            "qa-b-note.md".to_owned(),
            "Account B's own heliotrope line.".to_owned()
        )]
    );
    assert!(!reply.contains("account A") && !reply.contains("qa-project-a"));
    let (status, reply) = call(addr, "GET", &format!("{ROUTE}?q=budget"), COOKIE_B).await;
    assert_eq!(
        (status, reply.as_str()),
        (200, r#"{"files":[],"truncated":false}"#)
    );
    // The query rule: too short answers nothing, too long is the chat search's 400.
    for q in ["", "?q=", "?q=h", "?other=heliotrope"] {
        assert_eq!(
            call(addr, "GET", &format!("{ROUTE}{q}"), COOKIE_A).await,
            (200, r#"{"files":[],"truncated":false}"#.to_string()),
            "{q}"
        );
    }
    assert_eq!(
        call(
            addr,
            "GET",
            &format!("{ROUTE}?q={}", "h".repeat(200)),
            COOKIE_A
        )
        .await
        .0,
        200
    );
    assert_eq!(
        call(
            addr,
            "GET",
            &format!("{ROUTE}?q={}", "h".repeat(201)),
            COOKIE_A
        )
        .await,
        (
            400,
            r#"{"error":"Search for at most 200 characters."}"#.to_string()
        )
    );
    // Only the GET of exactly this path is the front's.
    for (method, path) in [
        ("POST", target.clone()),
        ("DELETE", target.clone()),
        ("GET", format!("{ROUTE}/?q=heliotrope")),
        ("GET", format!("{ROUTE}/qa?q=heliotrope")),
    ] {
        assert_eq!(
            call(addr, method, &path, COOKIE_A).await.0,
            502,
            "{method} {path}"
        );
    }
    // The workspace list beside it is unchanged, and still has no text.
    let (status, reply) = call(addr, "GET", "/api/workspace", COOKIE_A).await;
    assert_eq!(status, 200);
    assert!(reply.contains("qa-note.md") && !reply.contains("heliotrope plan"));
    let _ = stop.send(());
}
