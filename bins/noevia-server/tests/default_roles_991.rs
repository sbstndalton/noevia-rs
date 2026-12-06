//! noevia-rs#991: the server-wide default chat roles (`/api/admin/default-roles`, administrators
//! only) through the real front: the gate order, the shape check, the file it keeps, that no
//! account's file is touched, and how a role resolves (the account's, else the default's, else
//! today's fallback). The legacy upstream is dead. Synthetic accounts and model names only.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]
use js_json::wtf16;
use noevia_server::{
    auto_roles_routes::read_effective_roles,
    config::Config,
    serve::{serve, Limits},
    App,
};
use server_store::rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const SCHEMA: &str = include_str!("../../../crates/server-store/tests/fixtures/node-schema.sql");
const A: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
const B: &str = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
const ADMIN: &str = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
const COOKIE_A: &str = "cowork_session=session-a; cowork_csrf=csrf";
const COOKIE_B: &str = "cowork_session=session-b; cowork_csrf=csrf";
const COOKIE_ADMIN: &str = "cowork_session=session-c; cowork_csrf=csrf";
const PATH: &str = "/api/admin/default-roles";
const DEFAULT_FILE: &str = "shared-default-roles.json";

fn hex(s: &str) -> String {
    Sha256::digest(s.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn data() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let db = Connection::open(server_store::db_path(dir.path())).unwrap();
    db.execute_batch(SCHEMA).unwrap();
    let now = noevia_server::identity::now_ms();
    for (uid, name, token, role) in [
        (A, "ada", "session-a", "member"),
        (B, "bob", "session-b", "member"),
        (ADMIN, "cat", "session-c", "admin"),
    ] {
        db.execute("INSERT INTO users(id,username,username_norm,display_name,role,password_hash,webauthn_user_id,created_at,updated_at) VALUES(?1,?2,?2,'Synthetic',?3,'x',?1,1,1)", (uid, name, role)).unwrap();
        db.execute(
            "INSERT INTO sessions VALUES(?1,?2,?3,?4,?4,?5,'ua','127.0.0.1')",
            (hex(token), uid, hex("csrf"), now, now + 86_400_000),
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("users").join(uid)).unwrap();
    }
    dir
}

async fn front(dir: &Path) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let env = HashMap::from([
        ("NOEVIA_LEGACY_UPSTREAM", "http://127.0.0.1:9".to_string()),
        ("NOEVIA_RUST_AUTO_ROLES_NATIVE", "1".to_string()),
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

async fn call(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    cookie: &str,
    body: &str,
) -> (u16, String) {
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
        format!(
            "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n{cookie}{csrf}Content-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    let mut bytes = Vec::new();
    tokio::time::timeout(Duration::from_secs(40), s.read_to_end(&mut bytes))
        .await
        .unwrap()
        .unwrap();
    let text = String::from_utf8(bytes).unwrap();
    let (h, b) = text.split_once("\r\n\r\n").unwrap();
    (
        h.split_whitespace().nth(1).unwrap().parse().unwrap(),
        b.to_owned(),
    )
}

fn user(dir: &Path, id: &str) -> PathBuf {
    dir.join("users").join(id)
}

/// Every account file as (path, bytes, modified time), to prove a default write leaves them be.
fn account_files(dir: &Path) -> Vec<(PathBuf, Vec<u8>, std::time::SystemTime)> {
    let mut out = Vec::new();
    for id in [A, B, ADMIN] {
        for entry in std::fs::read_dir(user(dir, id)).unwrap() {
            let path = entry.unwrap().path();
            if path.is_file() {
                let meta = std::fs::metadata(&path).unwrap();
                out.push((
                    path.clone(),
                    std::fs::read(&path).unwrap(),
                    meta.modified().unwrap(),
                ));
            }
        }
    }
    out.sort();
    out
}

const DEFAULT: &str = r#"{"fast":"d-fast","smart":"d-smart","code":"d-code"}"#;

#[tokio::test]
async fn unauthenticated_is_401_and_a_member_is_403_before_anything_is_written() {
    let dir = data();
    let addr = front(dir.path()).await;
    for method in ["GET", "PUT", "DELETE"] {
        let (status, text) = call(addr, method, PATH, "", DEFAULT).await;
        assert_eq!(
            (status, text.as_str()),
            (401, r#"{"error":"unauthorized"}"#),
            "{method}"
        );
    }
    for method in ["PUT", "DELETE", "GET"] {
        let (status, text) = call(addr, method, PATH, COOKIE_A, DEFAULT).await;
        assert_eq!(
            (status, text.as_str()),
            (403, r#"{"error":"Administrator required"}"#),
            "{method}"
        );
    }
    // Even an invalid body from a member is 403, not 400: the role check comes first.
    let (status, _) = call(addr, "PUT", PATH, COOKIE_B, "[]").await;
    assert_eq!(status, 403);
    assert!(!dir.path().join(DEFAULT_FILE).exists());
    let (status, _) = call(addr, "POST", PATH, COOKIE_ADMIN, DEFAULT).await;
    assert_eq!(status, 405);
}

#[tokio::test]
async fn an_invalid_shape_is_400_and_nothing_is_written() {
    let dir = data();
    let addr = front(dir.path()).await;
    for (body, error) in [
        ("[]", "request body must be a JSON object"),
        ("\"d-fast\"", "request body must be a JSON object"),
        ("{nope", "invalid JSON"),
        (
            r#"{"fast":"d-fast"}"#,
            "both fast and smart model names are required",
        ),
        (
            r#"{"fast":"d-fast","smart":"  "}"#,
            "both fast and smart model names are required",
        ),
        (
            r#"{"fast":5,"smart":"d-smart"}"#,
            "both fast and smart model names are required",
        ),
    ] {
        let (status, text) = call(addr, "PUT", PATH, COOKIE_ADMIN, body).await;
        assert_eq!(status, 400, "{body}: {text}");
        assert_eq!(text, format!(r#"{{"error":"{error}"}}"#), "{body}");
    }
    assert!(!dir.path().join(DEFAULT_FILE).exists());
}

#[tokio::test]
async fn a_default_write_touches_no_account_and_resolves_per_role() {
    let dir = data();
    std::fs::write(
        user(dir.path(), A).join("auto-roles.json"),
        r#"{"fast":"a-fast","smart":"a-smart"}"#,
    )
    .unwrap();
    let addr = front(dir.path()).await;
    // First requests make the accounts' directories as they would be before any default.
    for cookie in [COOKIE_A, COOKIE_B, COOKIE_ADMIN] {
        assert_eq!(
            call(addr, "GET", "/api/auto-roles", cookie, "").await.0,
            200
        );
    }
    let before = account_files(dir.path());
    tokio::time::sleep(Duration::from_millis(20)).await;

    let (status, text) = call(addr, "PUT", PATH, COOKIE_ADMIN, DEFAULT).await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(
        text,
        r#"{"configured":true,"roles":{"fast":"d-fast","smart":"d-smart","code":"d-code"}}"#
    );
    // Stored as data, the same shape as an account's roles.
    let stored = std::fs::read_to_string(dir.path().join(DEFAULT_FILE)).unwrap();
    assert_eq!(
        wtf16::stringify(&wtf16::parse(&stored).unwrap()).unwrap(),
        r#"{"fast":"d-fast","smart":"d-smart","code":"d-code"}"#
    );
    assert_eq!(account_files(dir.path()), before);
    for id in [B, ADMIN] {
        assert!(!user(dir.path(), id).join("auto-roles.json").exists());
    }
    let (status, text) = call(addr, "GET", PATH, COOKIE_ADMIN, "").await;
    assert_eq!(
        (status, text.as_str()),
        (
            200,
            r#"{"configured":true,"roles":{"fast":"d-fast","smart":"d-smart","code":"d-code"}}"#
        )
    );

    // An account with no roles gets the default; an account's own role wins over it.
    assert_eq!(
        wtf16::stringify(&read_effective_roles(&user(dir.path(), B))).unwrap(),
        r#"{"fast":"d-fast","smart":"d-smart","code":"d-code"}"#
    );
    assert_eq!(
        wtf16::stringify(&read_effective_roles(&user(dir.path(), A))).unwrap(),
        r#"{"fast":"a-fast","smart":"a-smart","code":"d-code"}"#
    );
    assert!(!user(dir.path(), B).join("auto-roles.json").exists());

    // The account's GET keeps its fields and adds where each role comes from.
    let (_, text) = call(addr, "GET", "/api/auto-roles", COOKIE_B, "").await;
    assert_eq!(
        text,
        r#"{"configured":false,"roles":null,"missing":[],"effective":{"fast":{"model":"d-fast","source":"default"},"smart":{"model":"d-smart","source":"default"},"vision":{"model":null,"source":"fallback"},"code":{"model":"d-code","source":"default"},"creative":{"model":null,"source":"fallback"}}}"#
    );
    let (_, text) = call(addr, "GET", "/api/auto-roles", COOKIE_A, "").await;
    assert_eq!(
        text,
        r#"{"configured":true,"roles":{"fast":"a-fast","smart":"a-smart"},"missing":[],"effective":{"fast":{"model":"a-fast","source":"account"},"smart":{"model":"a-smart","source":"account"},"vision":{"model":null,"source":"fallback"},"code":{"model":"d-code","source":"default"},"creative":{"model":null,"source":"fallback"}}}"#
    );

    // An omitted Creative is kept, as for an account; a second write still touches no account.
    let (status, _) = call(
        addr,
        "PUT",
        PATH,
        COOKIE_ADMIN,
        r#"{"fast":"d-fast","smart":"d-smart","creative":"d-creative"}"#,
    )
    .await;
    assert_eq!(status, 200);
    let (_, text) = call(
        addr,
        "PUT",
        PATH,
        COOKIE_ADMIN,
        r#"{"fast":"d2","smart":"d2"}"#,
    )
    .await;
    assert_eq!(
        text,
        r#"{"configured":true,"roles":{"fast":"d2","smart":"d2","creative":"d-creative"}}"#
    );
    assert_eq!(account_files(dir.path()), before);
}

#[tokio::test]
async fn no_default_leaves_todays_fallback_and_answer_unchanged() {
    let dir = data();
    std::fs::write(
        user(dir.path(), A).join("auto-roles.json"),
        r#"{"fast":"a-fast","smart":"a-smart"}"#,
    )
    .unwrap();
    let addr = front(dir.path()).await;
    let today_a = r#"{"configured":true,"roles":{"fast":"a-fast","smart":"a-smart"},"missing":[]}"#;
    let today_b = r#"{"configured":false,"roles":null,"missing":[]}"#;
    let check = |label: &'static str| {
        let dir = dir.path().to_path_buf();
        async move {
            assert_eq!(
                read_effective_roles(&user(&dir, B)),
                js_json::JValue::Null,
                "{label}"
            );
            assert_eq!(
                wtf16::stringify(&read_effective_roles(&user(&dir, A))).unwrap(),
                r#"{"fast":"a-fast","smart":"a-smart"}"#,
                "{label}"
            );
            assert_eq!(
                call(addr, "GET", "/api/auto-roles", COOKIE_A, "").await.1,
                today_a,
                "{label}"
            );
            assert_eq!(
                call(addr, "GET", "/api/auto-roles", COOKIE_B, "").await.1,
                today_b,
                "{label}"
            );
        }
    };
    check("never set").await;
    let (_, text) = call(addr, "GET", PATH, COOKIE_ADMIN, "").await;
    assert_eq!(text, r#"{"configured":false,"roles":null}"#);
    assert_eq!(call(addr, "PUT", PATH, COOKIE_ADMIN, DEFAULT).await.0, 200);
    let (status, text) = call(addr, "DELETE", PATH, COOKIE_ADMIN, "").await;
    assert_eq!(
        (status, text.as_str()),
        (200, r#"{"configured":false,"roles":null}"#)
    );
    assert!(!dir.path().join(DEFAULT_FILE).exists());
    check("removed").await;
    // Removing a default that is not there is not an error.
    assert_eq!(call(addr, "DELETE", PATH, COOKIE_ADMIN, "").await.0, 200);
}
