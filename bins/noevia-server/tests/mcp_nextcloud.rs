//! mcp_nextcloud.rs over a real store: the account's `storage_connections` row, its credential sealed
//! for that account with the data directory's `secrets.key`, read through the front's own projection
//! (the same read the connectors page makes). Synthetic accounts and credentials only; nothing is
//! contacted.
#![cfg(feature = "rust-storage-reads")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]
#[path = "mcp_support/mod.rs"]
mod support;
use base64::Engine as _;
use noevia_server::mcp_nextcloud::{resolve, resolve_blocking, Decision, Origins};
use server_auth::{Credential, Identity, PublicUser, Role};
use server_store::rusqlite::Connection;
use std::sync::Arc;
use support::{seal, seed, A, B};

fn app(dir: &std::path::Path) -> Arc<noevia_server::App> {
    let data = dir.to_string_lossy().into_owned();
    let config = noevia_server::config::Config::from_lookup(|key| match key {
        "NOEVIA_LEGACY_UPSTREAM" => Some("http://127.0.0.1:9".into()),
        "UI_DATA_DIR" => Some(data.clone()),
        "NOEVIA_START_ID" => Some("11111111111111111111111111111111".into()),
        "PUBLIC_ORIGIN" => Some("https://noevia.example.test".into()),
        _ => None,
    })
    .unwrap();
    noevia_server::App::new(config)
}

fn who(user: &str) -> Identity {
    Identity {
        user: PublicUser {
            id: user.into(),
            username: user.into(),
            display_name: "Synthetic".into(),
            role: Role::Member,
            disabled: false,
            diary_enabled: false,
            onboarded: true,
        },
        account_role: Role::Member,
        credential: Credential::Session {
            id_hash: "synthetic".into(),
            csrf_hash: "synthetic".into(),
            credential_epoch: None,
        },
    }
}

fn storage(db: &Connection, user: &str, kind: &str, base: &str, name: &str, secret: &str) {
    db.execute(
        "INSERT OR REPLACE INTO storage_connections(user_id,kind,base_url,username,secret,corpus_root,updated_at) VALUES(?1,?2,?3,?4,?5,'',1)",
        (user, kind, base, name, secret),
    )
    .unwrap();
}

fn origins() -> Origins {
    Origins::parse("https://cloud.example.test,http://nc.lan:8080")
}

fn basic(plain: &str) -> String {
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(plain)
    )
}

fn headers(d: &Decision) -> Vec<(String, String)> {
    match d {
        Decision::Headers(p) => p.as_request().pairs().to_vec(),
        other => panic!("not headers: {other:?}"),
    }
}

// App::new is made inside a runtime, as every front test makes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_nextcloud_or_webdav_connection_on_the_list_gives_cores_two_headers() {
    let d = tempfile::tempdir().unwrap();
    let db = seed(d.path());
    let app = app(d.path());
    storage(
        &db,
        A,
        "nextcloud",
        "https://cloud.example.test/remote.php/dav",
        "qa-alice",
        &seal("qa-app-password-1", Some(A), 1),
    );
    let got = resolve_blocking(&app, &who(A), Some(A), &origins());
    assert_eq!(
        headers(&got),
        [
            ("Authorization".to_string(), basic("qa-alice:qa-app-password-1")),
            ("X-Cowork-User-ID".to_string(), A.to_string())
        ]
    );
    // A generic WebDAV form for the same server qualifies as well (core: the list, not the kind).
    storage(
        &db,
        A,
        "webdav",
        "http://nc.lan:8080/remote.php/dav/files/qa",
        "qa-alice",
        &seal("qa: pässword", Some(A), 2),
    );
    let got = resolve_blocking(&app, &who(A), Some(A), &origins());
    assert_eq!(headers(&got)[0].1, basic("qa-alice:qa: pässword"));
}

// App::new is made inside a runtime, as every front test makes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anything_else_is_none_and_an_address_off_the_list_is_refused() {
    let d = tempfile::tempdir().unwrap();
    let db = seed(d.path());
    let app = app(d.path());
    let none = |app: &Arc<noevia_server::App>, why: &str| {
        let got = resolve_blocking(app, &who(A), Some(A), &origins());
        assert!(matches!(got, Decision::None), "{why}: {got:?}");
        assert_eq!(got.request_value(), Some(js_json::JValue::Null), "{why}");
    };
    // No row: the local default.
    none(&app, "no row");
    // No workspace in the scope: nothing is read.
    assert!(matches!(
        resolve_blocking(&app, &who(A), None, &origins()),
        Decision::None
    ));
    storage(&db, A, "local", "", "", "");
    none(&app, "local");
    storage(
        &db,
        A,
        "s3",
        "https://cloud.example.test",
        "qa-alice",
        &seal("qa-secret", Some(A), 3),
    );
    none(&app, "s3");
    storage(
        &db,
        A,
        "nextcloud",
        "https://cloud.example.test",
        "",
        &seal("qa-secret", Some(A), 4),
    );
    none(&app, "no user name");
    storage(
        &db,
        A,
        "nextcloud",
        "https://cloud.example.test",
        "qa-alice",
        "",
    );
    none(&app, "no credential");
    // A credential no key opens, or one sealed for another account, reads as none (core's getStorage).
    storage(
        &db,
        A,
        "nextcloud",
        "https://cloud.example.test",
        "qa-alice",
        "enc:v2:AAAA-not-a-sealed-value",
    );
    none(&app, "unopenable");
    storage(
        &db,
        A,
        "nextcloud",
        "https://cloud.example.test",
        "qa-alice",
        &seal("qa-secret", Some(B), 5),
    );
    none(&app, "sealed for another account");
    // On the list only by a different port or scheme: refused, with core's warning.
    for base in [
        "http://cloud.example.test/dav",
        "https://cloud.example.test:8443/dav",
        "https://nc.lan:8080/dav",
    ] {
        storage(
            &db,
            A,
            "nextcloud",
            base,
            "qa-alice",
            &seal("qa-secret", Some(A), 6),
        );
        let got = resolve_blocking(&app, &who(A), Some(A), &origins());
        assert_eq!(
            got.warning(),
            Some(format!("[mcp] refusing to forward credentials for {base}: origin not in MCP_NEXTCLOUD_ORIGINS")),
            "{base}"
        );
    }
    // An operator who declared nothing forwards nothing.
    storage(
        &db,
        A,
        "nextcloud",
        "https://cloud.example.test",
        "qa-alice",
        &seal("qa-secret", Some(A), 7),
    );
    let got = resolve_blocking(&app, &who(A), Some(A), &Origins::parse(""));
    assert!(matches!(got, Decision::Refused { .. }), "{got:?}");
}

// App::new is made inside a runtime, as every front test makes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_accounts_workspace_and_missing_keys_never_forward_anything() {
    let d = tempfile::tempdir().unwrap();
    let db = seed(d.path());
    let app = app(d.path());
    storage(
        &db,
        A,
        "nextcloud",
        "https://cloud.example.test",
        "qa-alice",
        &seal("qa-secret", Some(A), 8),
    );
    // B signed in, acting in A's workspace: A's credential is never read for B.
    let got = resolve_blocking(&app, &who(B), Some(A), &origins());
    assert!(matches!(got, Decision::OtherAccount), "{got:?}");
    assert_eq!(got.request_value(), None);
    // B in B's own workspace has no connection.
    assert!(matches!(
        resolve_blocking(&app, &who(B), Some(B), &origins()),
        Decision::None
    ));
    // Without the key file: a row cannot be opened (no answer core would send); no row is still none.
    std::fs::remove_file(d.path().join("secrets.key")).unwrap();
    let got = resolve_blocking(&app, &who(A), Some(A), &origins());
    assert!(matches!(got, Decision::Unreadable), "{got:?}");
    assert_eq!(got.request_value(), None);
    assert!(matches!(
        resolve_blocking(&app, &who(B), Some(B), &origins()),
        Decision::None
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resolve_runs_the_same_read_off_the_async_workers() {
    let d = tempfile::tempdir().unwrap();
    let db = seed(d.path());
    let app = app(d.path());
    storage(
        &db,
        A,
        "nextcloud",
        "https://cloud.example.test",
        "qa-alice",
        &seal("qa-secret", Some(A), 9),
    );
    let got = resolve(
        Arc::clone(&app),
        who(A),
        Some(A.to_string()),
        Arc::new(origins()),
    )
    .await;
    assert_eq!(headers(&got)[0].1, basic("qa-alice:qa-secret"));
    assert_eq!(headers(&got)[1].1, A);
}
