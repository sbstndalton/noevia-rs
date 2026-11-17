//! The in-app `project_search` tool answered by the front (inapp_search.rs) end to end over the
//! native search: a Node-written index (the recorded F2-F6 search fixture of project-retrieval,
//! the "ties between the two duplicate files" search), an embedding service stub answering the
//! recorded query vector, the account row and its projects.json, and `answer_for` as mcp_call.rs's
//! hook calls it. The hits are Node's recorded ones; the tool keeps those of the project's files as
//! stored now and words them as core's tool does.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use js_json::JValue;
use noevia_server::{config::Config, inapp_search, App};
use project_retrieval::search::Versions;
use serde_json::{json, Value};
use server_store::rusqlite::{self, Connection};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const SCHEMA: &str = include_str!("../../../crates/server-store/tests/fixtures/node-schema.sql");
const FIXTURE: &str =
    include_str!("../../../crates/project-retrieval/tests/fixtures/F2-F6-search.json");
const START: &str = "0123456789abcdef0123456789abcdef";
const USER: &str = "0123abcd-0000-4000-8000-0000000000b4";
const PROJECT: &str = "qa-proj-1";

fn recorded() -> (Value, Value) {
    let f: Value = serde_json::from_str(FIXTURE).unwrap();
    let q = f["scenarios"][0]["searches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["note"] == "ties between the two duplicate files")
        .unwrap()
        .clone();
    let index = f["snapshots"][q["index"].as_str().unwrap()].clone();
    (q, index)
}

/// Rebuilds a Node-written index from its dump (as tests/retrieval_store.rs does).
fn rebuild(path: &Path, dump: &Value) {
    embedding_worker::sqlite_vec_loader::register().unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let c = Connection::open(path).unwrap();
    for sql in dump["schema"].as_array().unwrap() {
        c.execute_batch(sql.as_str().unwrap()).unwrap();
    }
    for r in dump["chunks"].as_array().unwrap() {
        c.execute(
            "INSERT INTO chunks (id, file, chunk_no, body, content_hash, version, direct, kind, meta) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            rusqlite::params![r["id"].as_i64(), r["file"].as_str(), r["chunk_no"].as_i64(), r["body"].as_str(), r["content_hash"].as_str(), r["version"].as_str(), r["direct"].as_i64(),r["kind"].as_str(),r["meta"].as_str()],
        )
        .unwrap();
    }
    for r in dump["vec_meta"].as_array().unwrap() {
        c.execute(
            "INSERT INTO vec_meta (key, value) VALUES (?, ?)",
            [r["key"].as_str(), r["value"].as_str()],
        )
        .unwrap();
    }
    for (table, rows) in dump["vectors"].as_object().unwrap() {
        for r in rows.as_array().unwrap() {
            let blob: Vec<u8> = r["embedding"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|x| (x.as_f64().unwrap() as f32).to_le_bytes())
                .collect();
            let id = r["chunk_id"].as_i64().unwrap();
            c.execute(
                &format!("INSERT INTO {table} (chunk_id, embedding) VALUES ({id}, ?)"),
                [blob],
            )
            .unwrap();
        }
    }
    for (table, rows) in dump["maps"].as_object().unwrap() {
        for r in rows.as_array().unwrap() {
            c.execute(
                &format!("INSERT INTO {table} (chunk_id, content_hash) VALUES (?, ?)"),
                rusqlite::params![r["chunk_id"].as_i64(), r["content_hash"].as_str()],
            )
            .unwrap();
        }
    }
}

/// An embedding service answering every request with `vector`; counts the requests.
async fn embedding_stub(vector: Vec<f64>) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&seen);
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                return;
            };
            let (vector, count) = (vector.clone(), Arc::clone(&count));
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = s.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let len = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length: ")
                                    .map(|v| v.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        if body.len() >= len {
                            break;
                        }
                    }
                }
                count.fetch_add(1, Ordering::SeqCst);
                let reply = json!({ "data": [{ "index": 0, "embedding": vector }] }).to_string();
                let out = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                let _ = s.write_all(out.as_bytes()).await;
            });
        }
    });
    (format!("http://{addr}"), seen)
}

struct Rig {
    _dir: tempfile::TempDir,
    app: Arc<App>,
    embeds: Arc<AtomicUsize>,
    /// Node's recorded hits, `(file, body)`.
    want: Vec<(String, String)>,
}

/// `files`: the project's file names as stored now.
async fn rig(mode: &str, files: &[&str], disabled: bool) -> Rig {
    let (q, index) = recorded();
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().to_path_buf();
    let db = Connection::open(server_store::db_path(&data)).unwrap();
    db.execute_batch(SCHEMA).unwrap();
    db.execute(
        "INSERT INTO users(id,username,username_norm,display_name,role,password_hash,webauthn_user_id,disabled_at,created_at,updated_at) VALUES(?1,'qa-search','qa-search','QA','member','x',?1,?2,1,1)",
        rusqlite::params![USER, if disabled { Some(5) } else { None }],
    )
    .unwrap();
    drop(db);
    let account = data.join("users").join(USER);
    rebuild(&account.join("rag").join(format!("{PROJECT}.db")), &index);
    let files: Vec<Value> = files
        .iter()
        .map(|f| json!({ "name": f, "content": format!("QA text of {f}") }))
        .collect();
    std::fs::write(
        account.join("projects.json"),
        json!({ "projects": [{ "id": PROJECT, "name": "QA search", "files": files }] }).to_string(),
    )
    .unwrap();
    let vector: Vec<f64> = q["query_vector"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_f64().unwrap())
        .collect();
    let (base, embeds) = embedding_stub(vector).await;
    std::fs::write(
        data.join("embedding-config.json"),
        // The recorded target (its model and profile name the index's slot), at the stub's address.
        json!({"version": 1, "active": {"model": q["target"]["model"], "profile": q["target"]["profile"], "baseUrl": base}, "next": null, "previous": null}).to_string(),
    )
    .unwrap();
    let env: HashMap<String, String> = [
        ("NOEVIA_LEGACY_UPSTREAM", "http://127.0.0.1:9"),
        ("UI_DATA_DIR", data.to_str().unwrap()),
        ("PUBLIC_ORIGIN", "http://127.0.0.1:1"),
        ("NOEVIA_PROJECT_STORE_PORT", "19022"),
        (
            "NOEVIA_PROJECT_STORE_TOKEN",
            "synthetic-inapp-search-secret-000000",
        ),
        ("NOEVIA_START_ID", START),
        ("NOEVIA_RUST_RETRIEVAL", mode),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();
    let app = App::new(Config::from_lookup(|k| env.get(k).cloned()).unwrap());
    let want = q["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| {
            (
                h["file"].as_str().unwrap().to_owned(),
                h["body"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    Rig {
        _dir: dir,
        app,
        embeds,
        want,
    }
}

/// Core's wanted versions when it re-indexes nothing.
fn none() -> Versions {
    Versions::new()
}

fn args(query: &str) -> JValue {
    JValue::obj([("query", JValue::Str(query.to_owned()))])
}

fn text(v: &JValue) -> (String, bool) {
    let t = match v.get("content") {
        JValue::Arr(items) => items[0].get("text").as_str().unwrap().to_string(),
        _ => panic!("no content: {v:?}"),
    };
    (t, matches!(v.get("isError"), JValue::Bool(true)))
}

/// core's tool over Node's hits: those of present files, `[from f] body`, a blank line between.
fn worded(want: &[(String, String)], present: &[&str]) -> String {
    want.iter()
        .filter(|(f, _)| present.contains(&f.as_str()))
        .map(|(f, b)| format!("[from {f}] {b}"))
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[tokio::test]
async fn answers_nodes_hits_of_the_present_files() {
    let r = rig("on", &["qa-dup-1.md", "qa-long-a.md", "qa-dup-2.md"], false).await;
    assert_eq!(r.want.len(), 6, "Node's six recorded hits");
    let got = inapp_search::answer_for(
        &r.app,
        USER,
        Some(PROJECT),
        &args("  echo echo echo "),
        &none(),
    )
    .await
    .expect("answered by the front");
    let present = ["qa-dup-1.md", "qa-long-a.md", "qa-dup-2.md"];
    assert_eq!(text(&got), (worded(&r.want, &present), false));
    assert_eq!(r.embeds.load(Ordering::SeqCst), 1, "one query embed");
}

#[tokio::test]
async fn drops_rows_of_files_the_project_no_longer_has() {
    // qa-dup-2.md left the project; its index rows remain (a stale row).
    let r = rig("on", &["qa-dup-1.md"], false).await;
    let got = inapp_search::answer_for(
        &r.app,
        USER,
        Some(PROJECT),
        &args("echo echo echo"),
        &none(),
    )
    .await
    .unwrap();
    let (t, failed) = text(&got);
    assert_eq!(t, worded(&r.want, &["qa-dup-1.md"]));
    assert!(!failed && !t.contains("qa-dup-2.md") && t.matches("[from ").count() == 3);
    // None of the hits' files is in the project now.
    let r = rig("on", &["qa-other.md"], false).await;
    let got = inapp_search::answer_for(
        &r.app,
        USER,
        Some(PROJECT),
        &args("echo echo echo"),
        &none(),
    )
    .await
    .unwrap();
    assert_eq!(
        text(&got),
        (
            "Nothing in this project matched \"echo echo echo\".".into(),
            false
        )
    );
}

#[tokio::test]
async fn cores_errors_need_no_search() {
    let r = rig("on", &["qa-dup-1.md"], false).await;
    let got = inapp_search::answer_for(&r.app, USER, Some(PROJECT), &args(" \u{feff} "), &none())
        .await
        .unwrap();
    assert_eq!(text(&got), ("ERROR: a query is required".into(), true));
    let got = inapp_search::answer_for(&r.app, USER, Some("qa-proj-gone"), &args("echo"), &none())
        .await
        .unwrap();
    assert_eq!(
        text(&got),
        (
            "ERROR: this chat is not in a project, so there are no project files".into(),
            true
        )
    );
    assert_eq!(r.embeds.load(Ordering::SeqCst), 0, "nothing embedded");
}

#[tokio::test]
async fn core_answers_unless_retrieval_is_on_and_the_account_active() {
    for mode in ["off", "shadow"] {
        let r = rig(mode, &["qa-dup-1.md"], false).await;
        assert_eq!(
            inapp_search::answer_for(
                &r.app,
                USER,
                Some(PROJECT),
                &args("echo echo echo"),
                &none()
            )
            .await,
            None,
            "{mode}"
        );
        assert_eq!(r.embeds.load(Ordering::SeqCst), 0);
    }
    let r = rig("on", &["qa-dup-1.md"], true).await;
    assert_eq!(
        inapp_search::answer_for(
            &r.app,
            USER,
            Some(PROJECT),
            &args("echo echo echo"),
            &none()
        )
        .await,
        None,
        "a disabled account is core's"
    );
    // The switch itself is unset in this process: the hook leaves every call to core.
    assert!(!inapp_search::enabled());
    let r = rig("on", &["qa-dup-1.md"], false).await;
    assert_eq!(
        inapp_search::answer(
            &r.app,
            USER,
            Some(PROJECT),
            inapp_search::NAME,
            &args("echo echo echo"),
            Some(&none())
        )
        .await,
        None
    );
    assert_eq!(r.embeds.load(Ordering::SeqCst), 0);
}

/// Council p24: core's wanted versions (`searchVersions`) filter the hits as core's own search
/// filters them (`isCurrentVersion`, inside the SQL window and before the top-6 cut, so lower hits
/// of other files move up): a file core re-indexes to another version, or deletes (`null`), has no
/// hits; a file core names at its rows' version, or a file without rows, changes nothing.
#[tokio::test]
async fn cores_wanted_versions_filter_the_hits() {
    let present = ["qa-dup-1.md", "qa-long-a.md", "qa-dup-2.md"];
    let r = rig("on", &present, false).await;
    let (_, index) = recorded();
    let chunk = |id: i64| {
        index["chunks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"].as_i64() == Some(id))
            .unwrap()
            .clone()
    };
    // The recorded chunks in the search's order (score, then id), read from the dump: qa-dup-1.md
    // 15, 14, 13 and qa-dup-2.md 18, 17, 16 (0.896..0.894), then qa-long-a.md 4, 5, 6 (0.374..0.344).
    let by_ids = |ids: &[i64]| {
        ids.iter()
            .map(|id| {
                let c = chunk(*id);
                format!(
                    "[from {}] {}",
                    c["file"].as_str().unwrap(),
                    c["body"].as_str().unwrap()
                )
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    assert_eq!(
        (
            chunk(15)["file"].as_str(),
            chunk(18)["file"].as_str(),
            chunk(4)["file"].as_str()
        ),
        (
            Some("qa-dup-1.md"),
            Some("qa-dup-2.md"),
            Some("qa-long-a.md")
        )
    );
    let ask = |versions: Versions| {
        let app = Arc::clone(&r.app);
        async move {
            let got = inapp_search::answer_for(
                &app,
                USER,
                Some(PROJECT),
                &args("echo echo echo"),
                &versions,
            )
            .await
            .expect("answered by the front");
            text(&got)
        }
    };
    // Re-indexing qa-dup-1.md to a version its rows do not have.
    let reindexing: Versions = [(
        "qa-dup-1.md".to_string(),
        Some("qa-version-not-indexed".to_string()),
    )]
    .into_iter()
    .collect();
    assert_eq!(
        ask(reindexing).await,
        (by_ids(&[18, 17, 16, 4, 5, 6]), false)
    );
    // Deleting qa-dup-2.md (core's wanted version null).
    let deleting: Versions = [("qa-dup-2.md".to_string(), None)].into_iter().collect();
    assert_eq!(ask(deleting).await, (by_ids(&[15, 14, 13, 4, 5, 6]), false));
    // Wanted at the version its rows were written with: Node's recorded answer.
    let v = chunk(15)["version"].as_str().unwrap().to_owned();
    let current: Versions = [("qa-dup-1.md".to_string(), Some(v))].into_iter().collect();
    assert_eq!(ask(current).await, (worded(&r.want, &present), false));
    // A file core names that has no rows changes nothing.
    let other: Versions = [("qa-other.md".to_string(), None)].into_iter().collect();
    assert_eq!(ask(other).await, (worded(&r.want, &present), false));
    assert_eq!(
        r.embeds.load(Ordering::SeqCst),
        4,
        "one query embed per call"
    );
}

/// Council p24: with the switch on, the hook answers only `project_search`, and only when core sent
/// its wanted versions; any other tool, or no versions (an older core), is core's server's.
#[tokio::test]
async fn the_route_needs_the_tool_and_cores_versions() {
    let r = rig("on", &["qa-dup-1.md"], false).await;
    let q = args("echo echo echo");
    for name in [
        "project_read_file",
        "project_list_files",
        "diary_search",
        "Project_search",
    ] {
        assert_eq!(
            inapp_search::route(&r.app, USER, Some(PROJECT), name, &q, Some(&none())).await,
            None,
            "{name}"
        );
    }
    assert_eq!(
        inapp_search::route(&r.app, USER, Some(PROJECT), inapp_search::NAME, &q, None).await,
        None,
        "no searchVersions: core's server"
    );
    assert_eq!(r.embeds.load(Ordering::SeqCst), 0, "nothing embedded");
    let got = inapp_search::route(
        &r.app,
        USER,
        Some(PROJECT),
        inapp_search::NAME,
        &q,
        Some(&none()),
    )
    .await
    .expect("answered by the front");
    assert_eq!(text(&got), (worded(&r.want, &["qa-dup-1.md"]), false));
    assert_eq!(r.embeds.load(Ordering::SeqCst), 1);
}

/// Council p24 (review): a project the front deleted (an outbox tombstone while it is still listed)
/// has no hits, as core's `searchProjectNow` guard answers it: core's "Nothing matched" text, and
/// nothing embedded.
#[tokio::test]
async fn a_tombstoned_project_matches_nothing_without_an_embed() {
    let r = rig("on", &["qa-dup-1.md"], false).await;
    let user_dir = r._dir.path().join("users").join(USER);
    server_projects::outbox::tombstone(&user_dir, PROJECT, None, 1).unwrap();
    let got = inapp_search::answer_for(
        &r.app,
        USER,
        Some(PROJECT),
        &args("echo echo echo"),
        &none(),
    )
    .await
    .expect("answered by the front");
    assert_eq!(
        text(&got),
        (
            "Nothing in this project matched \"echo echo echo\".".into(),
            false
        )
    );
    assert_eq!(r.embeds.load(Ordering::SeqCst), 0, "nothing embedded");
}
