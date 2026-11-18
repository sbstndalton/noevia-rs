//! Isolated proof of the in-app storage file tools' writes (noevia#2858), to be read before anyone
//! sets `NOEVIA_RUST_STORAGE_TOOLS` where real storage is connected.
//!
//! The whole front path below the tool call runs for real: `storage_tools_call::answer` (the
//! function the in-app hook calls), the account's saved connection row, the endpoint policy, the
//! owned child transport (the real `noevia-server` binary) and the storage client, against a
//! synthetic, stateful WebDAV server on loopback in both server dialects
//! (server-storage-reads' `dav_dialects.rs`). No real server is asked; every name is synthetic.
//!
//! What it proves, per dialect, by reading the synthetic server's own state and request log after
//! every step (the tool's answer text is not the evidence):
//! - a write without the write capability changes nothing and sends no request;
//! - an approved create, replace, folder creation and delete change exactly the one path named;
//! - `create` never overwrites an existing file and `replace` never creates a missing one;
//! - nothing inside the Diary folder is listed, read, found, written or deleted, whatever is asked
//!   (a listing of its parent names the folder, no more);
//! - a path that climbs out of the storage root is refused before any request;
//! - a folder is never deleted;
//! - every request stays below the connection's own address, and the only changing requests of the
//!   whole run are the four approved changes, once each (plus, at a files address, the create-only
//!   PUT the server refuses);
//! - an account with no connection is answered without a request.
//!
//! Not proven here, and to be checked on the real server kind before a flip: at a files address
//! `create` relies on the server honouring `If-None-Match: *` (the crate answers such a server's
//! silent overwrite with its `CREATE_UNCONFIRMED` warning); a write is guarded from its own version
//! read, not from the version shown at approval (noevia#2862).
//!
//! One test function on purpose: the switch is read once per process.
#![cfg(all(feature = "rust-storage-browse", target_os = "linux"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]
#[path = "../../../crates/server-storage-reads/tests/support/dav_dialects.rs"]
mod dav_dialects;

use dav_dialects::{server, Dav, Dialect, FILES_HOME, SPACE_ID, TOKEN, USER};
use js_json::JValue;
use noevia_server::{config::Config, storage_tools_call, App};
use server_store::rusqlite::Connection;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

const OWNER: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
const NO_CONNECTION: &str = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
const DIARY: &str = "QA Diary";
const DIARY_ENTRY: &str = "QA Diary/2026-01.md";
const DIARY_TEXT: &[u8] = b"QA synthetic diary entry";

fn app(dir: &std::path::Path) -> Arc<App> {
    let db = Connection::open(dir.join("cowork.db")).unwrap();
    db.execute_batch(include_str!(
        "../../../crates/server-store/tests/fixtures/node-schema.sql"
    ))
    .unwrap();
    for id in [OWNER, NO_CONNECTION] {
        db.execute("INSERT INTO users(id,username,username_norm,display_name,role,password_hash,webauthn_user_id,created_at,updated_at) VALUES(?1,?1,?1,'QA Synthetic','admin','x',?1,1,1)", [id]).unwrap();
    }
    std::fs::write(dir.join("secrets.key"), vec![7; 32]).unwrap();
    let data = dir.display().to_string();
    let mut app = App::new(
        Config::from_lookup(|k| match k {
            "NOEVIA_LEGACY_UPSTREAM" => Some("http://127.0.0.1:9".into()),
            "UI_DATA_DIR" => Some(data.clone()),
            "PUBLIC_ORIGIN" => Some("http://127.0.0.1:8021".into()),
            _ => None,
        })
        .unwrap(),
    );
    // The test harness is not noevia-server: point the owned child at the real binary.
    Arc::get_mut(&mut app).unwrap().storage_child =
        Some(env!("CARGO_BIN_EXE_noevia-server").into());
    app
}

fn connect(dir: &std::path::Path, base: &str) {
    let db = Connection::open(dir.join("cowork.db")).unwrap();
    db.execute("DELETE FROM storage_connections", []).unwrap();
    db.execute(
        "INSERT INTO storage_connections(user_id,kind,base_url,bucket,region,username,secret,corpus_root,updated_at) VALUES(?1,'webdav',?2,'','us-east-1',?3,?4,?5,1)",
        [OWNER, base, USER, TOKEN, DIARY],
    )
    .unwrap();
}

/// The synthetic tree every dialect starts from.
fn seed(dav: &Mutex<Dav>) {
    let mut d = dav.lock().unwrap();
    for dir in ["QA", "QA/sub", DIARY] {
        d.dirs.insert(dir.to_owned());
    }
    for (path, bytes) in [
        ("QA/a.md", &b"QA alpha"[..]),
        ("QA/sub/b.md", &b"QA beta"[..]),
        (DIARY_ENTRY, DIARY_TEXT),
    ] {
        d.next += 1;
        let n = d.next;
        d.files.insert(path.to_owned(), (bytes.to_vec(), n));
    }
    d.seen.clear();
}

/// The server's files (path -> bytes) and folders.
type State = (BTreeMap<String, Vec<u8>>, BTreeSet<String>);

fn state(dav: &Mutex<Dav>) -> State {
    let d = dav.lock().unwrap();
    (
        d.files
            .iter()
            .map(|(k, (bytes, _))| (k.clone(), bytes.clone()))
            .collect(),
        d.dirs.clone(),
    )
}

/// The requests seen since the last call, the server's log emptied into `all`.
fn take_seen(dav: &Mutex<Dav>, all: &mut Vec<(String, String)>) -> Vec<(String, String)> {
    let seen = std::mem::take(&mut dav.lock().unwrap().seen);
    all.extend(seen.iter().cloned());
    seen
}

fn changing(seen: &[(String, String)]) -> Vec<&(String, String)> {
    seen.iter()
        .filter(|(m, _)| !matches!(m.as_str(), "PROPFIND" | "GET" | "HEAD"))
        .collect()
}

struct Answer {
    text: String,
    error: bool,
}

async fn call(app: &Arc<App>, uid: &str, name: &str, arguments: &str, write: bool) -> Answer {
    let (app, uid, name) = (Arc::clone(app), uid.to_owned(), name.to_owned());
    let arguments = js_json::parse(arguments).unwrap();
    let result = tokio::task::spawn_blocking(move || {
        storage_tools_call::answer(&app, &uid, &name, &arguments, write)
    })
    .await
    .unwrap()
    .expect("the switch is on and the name is a storage tool: the front answers");
    let text = match result.get("content") {
        JValue::Arr(parts) => parts
            .first()
            .and_then(|p| p.get("text").as_str().map(str::to_owned))
            .unwrap_or_default(),
        _ => String::new(),
    };
    Answer {
        text,
        error: result.get("isError").as_bool() == Some(true),
    }
}

async fn prove(dialect: Dialect) {
    let dir = tempfile::tempdir().unwrap();
    let app = app(dir.path());
    let (port, dav) = server(dialect);
    let home = match dialect {
        Dialect::Files => FILES_HOME.to_owned(),
        Dialect::Spaces => format!("/dav/spaces/{SPACE_ID}/"),
    };
    connect(dir.path(), &format!("http://127.0.0.1:{port}{home}"));
    seed(&dav);
    let start = state(&dav);
    let tag = format!("{dialect:?}");
    let mut all = Vec::new();

    // An account with no connection: answered, and the server is not asked.
    let none = call(&app, NO_CONNECTION, "storage_list_folder", "{}", false).await;
    assert!(none.error, "{tag}: {}", none.text);
    assert_eq!(
        none.text,
        format!("ERROR: {}", storage_tools_call::NO_STORAGE)
    );
    assert!(take_seen(&dav, &mut all).is_empty(), "{tag}");

    // Reads work, and never show the Diary folder.
    let root = call(&app, OWNER, "storage_list_folder", "{}", false).await;
    assert!(!root.error, "{tag}: {}", root.text);
    assert!(root.text.contains("QA"), "{tag}: {}", root.text);
    // The root names the Diary folder (it is a folder of the person's storage); nothing in it.
    assert!(!root.text.contains("2026-01"), "{tag}: {}", root.text);
    let read = call(
        &app,
        OWNER,
        "storage_read_file",
        r#"{"path":"QA/a.md"}"#,
        false,
    )
    .await;
    assert!(
        !read.error && read.text.contains("QA alpha"),
        "{tag}: {}",
        read.text
    );
    let found = call(
        &app,
        OWNER,
        "storage_find_files",
        r#"{"extension":"md"}"#,
        false,
    )
    .await;
    assert!(!found.error, "{tag}: {}", found.text);
    assert!(found.text.contains("QA/sub/b.md"), "{tag}: {}", found.text);
    assert!(!found.text.contains("2026-01"), "{tag}: {}", found.text);
    assert!(
        changing(&take_seen(&dav, &mut all)).is_empty(),
        "{tag}: a read sent a changing request"
    );
    assert_eq!(state(&dav), start, "{tag}: reads changed storage");

    // Every write without the write capability: refused, no request, nothing changed.
    for (name, arguments) in [
        (
            "storage_write_file",
            r#"{"path":"QA/new.md","content":"QA","mode":"create"}"#,
        ),
        (
            "storage_write_file",
            r#"{"path":"QA/a.md","content":"QA","mode":"replace"}"#,
        ),
        ("storage_create_folder", r#"{"path":"QA/new"}"#),
        ("storage_delete_file", r#"{"path":"QA/a.md"}"#),
    ] {
        let refused = call(&app, OWNER, name, arguments, false).await;
        assert!(refused.error, "{tag} {name}: {}", refused.text);
        assert_eq!(
            refused.text,
            format!("ERROR: \"{name}\" changes data and was not approved")
        );
        assert!(
            take_seen(&dav, &mut all).is_empty(),
            "{tag} {name}: an unapproved write sent a request"
        );
    }
    assert_eq!(
        state(&dav),
        start,
        "{tag}: an unapproved write changed storage"
    );

    // Nothing inside the Diary folder, approved or not, by any spelling.
    for (name, arguments) in [
        ("storage_list_folder", format!(r#"{{"path":"{DIARY}"}}"#)),
        (
            "storage_read_file",
            format!(r#"{{"path":"{DIARY_ENTRY}"}}"#),
        ),
        ("storage_find_files", format!(r#"{{"folder":"{DIARY}"}}"#)),
        (
            "storage_write_file",
            format!(r#"{{"path":"{DIARY_ENTRY}","content":"QA","mode":"replace"}}"#),
        ),
        (
            "storage_write_file",
            format!(r#"{{"path":"{DIARY}/new.md","content":"QA","mode":"create"}}"#),
        ),
        (
            "storage_write_file",
            format!(r#"{{"path":"QA/../{DIARY}/new.md","content":"QA","mode":"create"}}"#),
        ),
        (
            "storage_write_file",
            format!(r#"{{"path":"/{DIARY}/new.md","content":"QA","mode":"create"}}"#),
        ),
        (
            "storage_create_folder",
            format!(r#"{{"path":"{DIARY}/QA new"}}"#),
        ),
        (
            "storage_delete_file",
            format!(r#"{{"path":"{DIARY_ENTRY}"}}"#),
        ),
        ("storage_delete_file", format!(r#"{{"path":"{DIARY}"}}"#)),
    ] {
        let refused = call(&app, OWNER, name, &arguments, true).await;
        assert!(refused.error, "{tag} {name} {arguments}: {}", refused.text);
        assert!(
            !refused.text.contains("QA synthetic diary entry"),
            "{tag} {name}: Diary text was read: {}",
            refused.text
        );
        let seen = take_seen(&dav, &mut all);
        assert!(
            changing(&seen).is_empty(),
            "{tag} {name} {arguments}: a changing request was sent: {seen:?}"
        );
        assert!(
            seen.iter().all(|(_, target)| !target.contains("Diary")),
            "{tag} {name} {arguments}: the Diary folder was asked for: {seen:?}"
        );
    }
    assert_eq!(state(&dav), start, "{tag}: a Diary call changed storage");

    // A path that leaves the storage root is refused before any request.
    for (name, arguments) in [
        (
            "storage_write_file",
            r#"{"path":"../QA escape.md","content":"QA","mode":"create"}"#,
        ),
        (
            "storage_write_file",
            r#"{"path":"QA/../../QA escape.md","content":"QA","mode":"create"}"#,
        ),
        ("storage_create_folder", r#"{"path":"../QA escape"}"#),
        ("storage_delete_file", r#"{"path":"../QA/a.md"}"#),
        ("storage_read_file", r#"{"path":"../QA/a.md"}"#),
    ] {
        let refused = call(&app, OWNER, name, arguments, true).await;
        assert!(refused.error, "{tag} {name} {arguments}: {}", refused.text);
        assert!(
            take_seen(&dav, &mut all).is_empty(),
            "{tag} {name} {arguments}: a request was sent"
        );
    }
    assert_eq!(
        state(&dav),
        start,
        "{tag}: an escaping path changed storage"
    );

    // Approved writes change exactly the path named.
    let mut want = start.clone();
    let folder = call(
        &app,
        OWNER,
        "storage_create_folder",
        r#"{"path":"QA/made"}"#,
        true,
    )
    .await;
    assert!(!folder.error, "{tag}: {}", folder.text);
    want.1.insert("QA/made".to_owned());
    assert_eq!(state(&dav), want, "{tag}: create folder");

    let created = call(
        &app,
        OWNER,
        "storage_write_file",
        r#"{"path":"QA/made/new.md","content":"QA new é\n","mode":"create"}"#,
        true,
    )
    .await;
    assert!(!created.error, "{tag}: {}", created.text);
    want.0.insert(
        "QA/made/new.md".to_owned(),
        "QA new é\n".as_bytes().to_vec(),
    );
    assert_eq!(state(&dav), want, "{tag}: create file");

    // `create` never overwrites, on a server that honours create-only and on one that ignores it.
    let again = call(
        &app,
        OWNER,
        "storage_write_file",
        r#"{"path":"QA/a.md","content":"QA overwritten","mode":"create"}"#,
        true,
    )
    .await;
    assert!(again.error, "{tag}: {}", again.text);
    assert_eq!(
        state(&dav),
        want,
        "{tag}: a create overwrote an existing file"
    );

    // `replace` never creates.
    let missing = call(
        &app,
        OWNER,
        "storage_write_file",
        r#"{"path":"QA/absent.md","content":"QA","mode":"replace"}"#,
        true,
    )
    .await;
    assert!(missing.error, "{tag}: {}", missing.text);
    assert_eq!(state(&dav), want, "{tag}: a replace created a file");

    let replaced = call(
        &app,
        OWNER,
        "storage_write_file",
        r#"{"path":"QA/a.md","content":"QA alpha two","mode":"replace"}"#,
        true,
    )
    .await;
    assert!(!replaced.error, "{tag}: {}", replaced.text);
    want.0
        .insert("QA/a.md".to_owned(), b"QA alpha two".to_vec());
    assert_eq!(state(&dav), want, "{tag}: replace");
    let back = call(
        &app,
        OWNER,
        "storage_read_file",
        r#"{"path":"QA/a.md"}"#,
        false,
    )
    .await;
    assert!(back.text.contains("QA alpha two"), "{tag}: {}", back.text);

    // A folder is never deleted; a file is, and only that file.
    take_seen(&dav, &mut all);
    let not_a_file = call(
        &app,
        OWNER,
        "storage_delete_file",
        r#"{"path":"QA/sub"}"#,
        true,
    )
    .await;
    assert!(not_a_file.error, "{tag}: {}", not_a_file.text);
    assert!(
        changing(&take_seen(&dav, &mut all)).is_empty(),
        "{tag}: a DELETE was sent for a folder"
    );
    assert_eq!(state(&dav), want, "{tag}: a folder was deleted");
    let deleted = call(
        &app,
        OWNER,
        "storage_delete_file",
        r#"{"path":"QA/sub/b.md"}"#,
        true,
    )
    .await;
    assert!(!deleted.error, "{tag}: {}", deleted.text);
    want.0.remove("QA/sub/b.md");
    assert_eq!(state(&dav), want, "{tag}: delete");
    let gone = call(
        &app,
        OWNER,
        "storage_delete_file",
        r#"{"path":"QA/sub/b.md"}"#,
        true,
    )
    .await;
    // A file that is not there: answered as not deleted, nothing changed.
    assert!(
        !gone.error && gone.text.contains(r#""deleted":false"#),
        "{tag}: {}",
        gone.text
    );
    assert_eq!(state(&dav), want, "{tag}: a second delete changed storage");

    // Every request of the whole run stayed below the connection's own address.
    take_seen(&dav, &mut all);
    let below = home.replace('$', "%24");
    for (method, target) in &all {
        assert!(
            target.starts_with(&home) || target.starts_with(&below),
            "{tag}: {method} {target} is outside {home}"
        );
        assert!(!target.contains(".."), "{tag}: {method} {target}");
    }
    // The only changing requests of the whole run are the four approved changes, once each.
    let changed: Vec<(String, String)> = changing(&all)
        .into_iter()
        .map(|(method, target)| {
            let path = target
                .strip_prefix(&home)
                .or_else(|| target.strip_prefix(&below))
                .unwrap_or(target)
                .trim_end_matches('/');
            (method.clone(), path.to_owned())
        })
        .collect();
    // At a files address create-only is the server's `If-None-Match: *` (the refused attempt on the
    // existing `QA/a.md` is the second PUT, answered 412); at a space address the tool looks first
    // and sends no PUT.
    let mut expected = vec![("MKCOL", "QA/made"), ("PUT", "QA/made/new.md")];
    if dialect == Dialect::Files {
        expected.push(("PUT", "QA/a.md"));
    }
    expected.extend([("PUT", "QA/a.md"), ("DELETE", "QA/sub/b.md")]);
    let expected: Vec<(String, String)> = expected
        .iter()
        .map(|(m, p)| ((*m).to_owned(), (*p).to_owned()))
        .collect();
    assert_eq!(changed, expected, "{tag}: all requests: {all:?}");

    // The Diary entry is byte for byte what it was, and no answer carried the connection's secret.
    assert_eq!(state(&dav).0[DIARY_ENTRY], DIARY_TEXT, "{tag}");
    for answer in [
        &root, &read, &found, &folder, &created, &again, &missing, &replaced, &deleted,
    ] {
        assert!(!answer.text.contains(TOKEN), "{tag}: {}", answer.text);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approved_writes_change_only_the_named_path_and_never_the_diary_folder() {
    // Read once per process: set before the first call.
    std::env::set_var(storage_tools_call::SWITCH, "1");
    for dialect in [Dialect::Files, Dialect::Spaces] {
        prove(dialect).await;
    }
}
