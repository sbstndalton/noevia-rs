//! Council p9 (retrieval): `native_files_context::answer`, the native `rag.cjs` `filesContext` for
//! the chat preparation, over an index Node wrote (crates/project-retrieval F2-F6, recorded search
//! "ties between the two duplicate files", the same one tests/retrieval_store.rs serves) with a
//! plain TCP stub as the embedding service answering the query vector Node bound. The excerpts the
//! context places must be Node's recorded hits, in order, with their scores. Synthetic QA data only;
//! no model.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use chat_prepare::retrieval::{Answer, Request, Source};
use js_json::JValue;
use noevia_server::native_files_context::{answer, Native};
use noevia_server::{config::Config, App};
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
const TOKEN: &str = "synthetic-files-context-secret-000000";
const START: &str = "0123456789abcdef0123456789abcdef";
const USER: &str = "0123abcd-0000-4000-8000-0000000000a2";
const PROJECT: &str = "qa-proj-1";

fn recorded() -> Value {
    let f: Value = serde_json::from_str(FIXTURE).unwrap();
    let q = f["scenarios"][0]["searches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["note"] == "ties between the two duplicate files")
        .unwrap()
        .clone();
    json!({ "search": q, "index": f["snapshots"][q["index"].as_str().unwrap()] })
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
            rusqlite::params![r["id"].as_i64(), r["file"].as_str(), r["chunk_no"].as_i64(), r["body"].as_str(), r["content_hash"].as_str(), r["version"].as_str(), r["direct"].as_i64(), r["kind"].as_str(), r["meta"].as_str()],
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
    dir: tempfile::TempDir,
    app: Arc<App>,
    embeds: Arc<AtomicUsize>,
    /// Node's recorded hits: `[{file, body, score}]`.
    want: Vec<Value>,
    query: String,
}

/// The account (`None`: no `users` row; `Some(disabled)`: a row, `disabled_at` set or not), the Node-written index, the embedding
/// configuration naming the stub, and an `App` with `NOEVIA_RUST_RETRIEVAL=mode`.
async fn rig(mode: &str, account: Option<bool>) -> Rig {
    rig_with(mode, Some(mode), account).await
}

/// [`rig`] with `NOEVIA_RUST_FILES_CONTEXT` given apart (`None`: unset, as on a deployment that
/// only runs the native search).
async fn rig_with(mode: &str, files_context: Option<&str>, account: Option<bool>) -> Rig {
    let r = recorded();
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().to_path_buf();
    let db = Connection::open(server_store::db_path(&data)).unwrap();
    db.execute_batch(SCHEMA).unwrap();
    if let Some(disabled) = account {
        db.execute(
        "INSERT INTO users (id, username, username_norm, display_name, role, password_hash, webauthn_user_id, disabled_at, created_at, updated_at) VALUES (?1, 'qa-user', 'qa-user', 'QA user', 'member', 'qa-hash', 'qa-webauthn', ?2, 1, 1)",
        rusqlite::params![USER, disabled.then_some(1_i64)],
    )
    .unwrap();
    }
    drop(db);
    rebuild(
        &data
            .join("users")
            .join(USER)
            .join("rag")
            .join(format!("{PROJECT}.db")),
        &r["index"],
    );
    let vector: Vec<f64> = r["search"]["query_vector"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_f64().unwrap())
        .collect();
    let (base, embeds) = embedding_stub(vector).await;
    // The recorded target (its profile and model), at the stub's address.
    let target = &r["search"]["target"];
    std::fs::write(
        data.join("embedding-config.json"),
        json!({"version": 1, "active": {"model": target["model"], "profile": target["profile"], "baseUrl": base}, "next": null, "previous": null}).to_string(),
    )
    .unwrap();
    let env: HashMap<String, String> = [
        ("NOEVIA_LEGACY_UPSTREAM", "http://127.0.0.1:9"),
        ("UI_DATA_DIR", data.to_str().unwrap()),
        ("PUBLIC_ORIGIN", "http://127.0.0.1:1"),
        ("NOEVIA_PROJECT_STORE_PORT", "19022"),
        ("NOEVIA_PROJECT_STORE_TOKEN", TOKEN),
        ("NOEVIA_START_ID", START),
        ("NOEVIA_RUST_RETRIEVAL", mode),
    ]
    .into_iter()
    .chain(files_context.map(|v| ("NOEVIA_RUST_FILES_CONTEXT", v)))
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();
    let app = App::new(Config::from_lookup(|k| env.get(k).cloned()).unwrap());
    Rig {
        dir,
        app,
        embeds,
        want: r["search"]["hits"].as_array().unwrap().clone(),
        query: r["search"]["query"].as_str().unwrap().to_owned(),
    }
}

/// The recorded hits' files, each with a text over `DIRECT_INJECT_MAX` (so `filesContext` searches).
fn large_files(want: &[Value]) -> Vec<Source> {
    let mut names: Vec<&str> = Vec::new();
    for h in want {
        let n = h["file"].as_str().unwrap();
        if !names.contains(&n) {
            names.push(n);
        }
    }
    names
        .into_iter()
        .map(|n| {
            Source::plain(JValue::obj([
                ("name", JValue::Str(n.to_owned())),
                ("content", JValue::Str("qa filler line. ".repeat(200))),
            ]))
        })
        .collect()
}

fn request<'a>(project: &'a JValue, files: Vec<Source>, query: &'a str) -> Request<'a> {
    Request {
        project_id: project,
        readable: (0..files.len()).collect(),
        files,
        query,
        user: USER,
        attached: false,
        images: false,
    }
}

fn frame(kind: &str, label: &str, text: &str) -> String {
    let u = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
    String::from_utf16(&prompt_framing::framing::frame_untrusted(
        &u(kind),
        &u(label),
        &u(text),
    ))
    .unwrap()
}

fn answered(native: Native) -> (String, Value, Value) {
    let v = |j: &JValue| serde_json::from_str::<Value>(&js_json::stringify(j).unwrap()).unwrap();
    match native {
        Native::Answer(Answer::Answered {
            block: Some(block),
            reported: Some((placed, injected)),
        }) => (block, v(&placed), v(&injected)),
        other => panic!("not answered: {other:?}"),
    }
}

#[tokio::test]
async fn on_places_nodes_recorded_hits_as_excerpts() {
    let r = rig("on", Some(false)).await;
    let project = JValue::Str(PROJECT.into());
    let req = request(&project, large_files(&r.want), &r.query);
    let (block, placed, injected) = answered(answer(Arc::clone(&r.app), &req).await);
    assert_eq!(r.embeds.load(Ordering::SeqCst), 1, "one query embed");
    let expected: Vec<Value> = r
        .want
        .iter()
        .map(|h| json!({ "file": h["file"], "body": h["body"], "score": h["score"], "kind": "excerpt" }))
        .collect();
    assert!(!expected.is_empty());
    assert_eq!(placed, Value::Array(expected.clone()));
    assert_eq!(injected, Value::Array(expected));
    for h in &r.want {
        let f = frame(
            "excerpt",
            h["file"].as_str().unwrap(),
            h["body"].as_str().unwrap(),
        );
        assert!(block.contains(&f), "missing excerpt of {}", h["file"]);
    }
    // Excerpts placed: no large file's head.
    assert!(!block.contains("qa filler line."));
}

#[tokio::test]
async fn shadow_answers_too_and_off_defers() {
    let r = rig("shadow", Some(false)).await;
    let project = JValue::Str(PROJECT.into());
    let req = request(&project, large_files(&r.want), &r.query);
    let (_, placed, _) = answered(answer(Arc::clone(&r.app), &req).await);
    assert_eq!(placed.as_array().unwrap().len(), r.want.len());

    let off = rig("off", Some(false)).await;
    let req = request(&project, large_files(&off.want), &off.query);
    assert_eq!(
        answer(Arc::clone(&off.app), &req).await,
        Native::Defer("off")
    );
    assert_eq!(off.embeds.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_tombstoned_project_or_a_removed_account_gets_the_heads_without_an_embed() {
    let project = JValue::Str(PROJECT.into());
    let r = rig("on", Some(false)).await;
    let user_dir = r.dir.path().join("users").join(USER);
    server_projects::outbox::tombstone(&user_dir, PROJECT, None, 1).unwrap();
    let req = request(&project, large_files(&r.want), &r.query);
    let (block, placed, injected) = answered(answer(Arc::clone(&r.app), &req).await);
    assert_eq!(r.embeds.load(Ordering::SeqCst), 0);
    assert!(block.contains("qa filler line."));
    // Heads are injected; the question names no file, so none is a reply source.
    assert_eq!(placed, json!([]));
    assert!(injected
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["kind"] == "file"));

    // A removed account (no users row): no search.
    let gone = rig("on", None).await;
    let req = request(&project, large_files(&gone.want), &gone.query);
    let (block, _, _) = answered(answer(Arc::clone(&gone.app), &req).await);
    assert_eq!(gone.embeds.load(Ordering::SeqCst), 0);
    assert!(block.contains("qa filler line."));
}

#[tokio::test]
async fn a_disabled_account_that_still_exists_is_searched_as_node_searches_it() {
    // workspace.cjs isRemoved reads only whether the row exists.
    let r = rig("on", Some(true)).await;
    let project = JValue::Str(PROJECT.into());
    let req = request(&project, large_files(&r.want), &r.query);
    let (_, placed, _) = answered(answer(Arc::clone(&r.app), &req).await);
    assert_eq!(r.embeds.load(Ordering::SeqCst), 1);
    assert_eq!(placed.as_array().unwrap().len(), r.want.len());
}

#[tokio::test]
async fn a_request_without_an_account_is_nodes_shared_index() {
    let r = rig("on", Some(false)).await;
    let project = JValue::Str(PROJECT.into());
    let mut req = request(&project, large_files(&r.want), &r.query);
    req.user = "";
    assert_eq!(
        answer(Arc::clone(&r.app), &req).await,
        Native::Defer("shared index")
    );
    assert_eq!(r.embeds.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn small_files_only_never_embed() {
    let r = rig("on", Some(false)).await;
    let project = JValue::Str(PROJECT.into());
    let files = vec![Source::plain(JValue::obj([
        ("name", JValue::Str("qa-small.md".into())),
        ("content", JValue::Str("a short note".into())),
    ]))];
    let req = request(&project, files, "what is in qa-small.md?");
    let (block, placed, _) = answered(answer(Arc::clone(&r.app), &req).await);
    assert_eq!(r.embeds.load(Ordering::SeqCst), 0);
    assert!(block.contains(&frame("file", "qa-small.md", "a short note")));
    assert_eq!(
        placed,
        json!([{ "file": "qa-small.md", "body": "a short note", "kind": "file" }])
    );
}

// Council p19: the same answers through `POST /v1/retrieval/files-context`'s handler
// (native_files_context/route.rs), as core rust-retrieval.cjs `askFilesContext` sends the body.

/// The route's body for [`large_files`], as core's `filesContextRequest` builds it.
fn route_body(want: &[Value], query: &str, extra: Value) -> Vec<u8> {
    let files: Vec<Value> = large_files(want)
        .into_iter()
        .map(|s| serde_json::from_str(&js_json::stringify(&s.file).unwrap()).unwrap())
        .collect();
    let mut body = json!({
        "user": USER, "projectId": PROJECT, "query": query,
        "external": vec![false; files.len()], "files": files,
        "attached": false, "images": false, "versions": {},
    });
    for (k, v) in extra.as_object().unwrap() {
        body[k] = v.clone();
    }
    serde_json::to_vec(&body).unwrap()
}

async fn route(app: &Arc<App>, body: &[u8]) -> (u16, Value) {
    let (status, text) =
        noevia_server::native_files_context::route::store_answer(Arc::clone(app), body).await;
    (status, serde_json::from_str(&text).unwrap())
}

#[tokio::test]
async fn the_route_answers_what_answer_answers_with_one_embed() {
    let r = rig("on", Some(false)).await;
    let project = JValue::Str(PROJECT.into());
    let req = request(&project, large_files(&r.want), &r.query);
    let (block, placed, injected) = answered(answer(Arc::clone(&r.app), &req).await);
    assert_eq!(r.embeds.load(Ordering::SeqCst), 1);
    let (status, got) = route(&r.app, &route_body(&r.want, &r.query, json!({}))).await;
    assert_eq!(status, 200);
    assert_eq!(
        r.embeds.load(Ordering::SeqCst),
        2,
        "the route searched once"
    );
    assert_eq!(
        got,
        json!({ "text": block, "placed": placed, "injected": injected })
    );
}

#[tokio::test]
async fn compose_only_over_nodes_hits_never_embeds_and_matches_the_search() {
    let r = rig("shadow", Some(false)).await;
    let project = JValue::Str(PROJECT.into());
    let req = request(&project, large_files(&r.want), &r.query);
    let (block, placed, injected) = answered(answer(Arc::clone(&r.app), &req).await);
    let before = r.embeds.load(Ordering::SeqCst);
    let hits: Vec<Value> = r
        .want
        .iter()
        .map(|h| json!({ "file": h["file"], "body": h["body"], "score": h["score"] }))
        .collect();
    let (status, got) = route(
        &r.app,
        &route_body(&r.want, &r.query, json!({ "hits": hits })),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        r.embeds.load(Ordering::SeqCst),
        before,
        "compose only: no embed"
    );
    assert_eq!(
        got,
        json!({ "text": block, "placed": placed, "injected": injected })
    );
}

#[tokio::test]
async fn nodes_wanted_versions_filter_the_routes_search() {
    let r = rig("on", Some(false)).await;
    let gone = r.want[0]["file"].as_str().unwrap().to_owned();
    // A delete Node has not finished (`null`): none of that file's chunks is current.
    let mut versions = serde_json::Map::new();
    versions.insert(gone.clone(), Value::Null);
    let (status, got) = route(
        &r.app,
        &route_body(&r.want, &r.query, json!({ "versions": versions })),
    )
    .await;
    assert_eq!(status, 200);
    let excerpts: Vec<&Value> = got["injected"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "excerpt")
        .collect();
    assert!(excerpts.iter().all(|e| e["file"] != gone.as_str()), "{got}");
    let kept = r.want.iter().filter(|h| h["file"] != gone.as_str()).count();
    assert_eq!(excerpts.len(), kept);
}

#[tokio::test]
async fn the_route_defers_off_and_refuses_a_malformed_body() {
    let off = rig("off", Some(false)).await;
    let (status, got) = route(&off.app, &route_body(&off.want, &off.query, json!({}))).await;
    assert_eq!((status, got), (200, json!({ "defer": "off" })));
    assert_eq!(off.embeds.load(Ordering::SeqCst), 0);
    let (status, got) = route(&off.app, br#"{"user":null}"#).await;
    assert_eq!(
        (status, got),
        (400, json!({ "error": "projectId required" }))
    );
    let on = rig("on", Some(false)).await;
    let (status, got) = route(
        &on.app,
        &route_body(&on.want, &on.query, json!({ "user": null })),
    )
    .await;
    assert_eq!((status, got), (200, json!({ "defer": "shared index" })));
    assert_eq!(on.embeds.load(Ordering::SeqCst), 0);
}

/// noevia#2844: the route has a switch of its own. With only `NOEVIA_RUST_RETRIEVAL` set (a
/// deployment whose front already answers the search) every files-context request is deferred and
/// nothing is searched, embedded or composed; in shadow only Node's own excerpts are composed.
#[tokio::test]
async fn without_its_own_switch_the_route_defers_whatever_the_retrieval_switch_says() {
    for (retrieval, own) in [
        ("on", None),
        ("shadow", None),
        ("on", Some("")),
        ("on", Some("off")),
        ("off", Some("on")),
    ] {
        let r = rig_with(retrieval, own, Some(false)).await;
        for extra in [json!({}), json!({ "hits": [] }), json!({ "images": true })] {
            let (status, got) = route(&r.app, &route_body(&r.want, &r.query, extra)).await;
            assert_eq!(
                (status, got),
                (200, json!({ "defer": "off" })),
                "{retrieval}/{own:?}"
            );
        }
        assert_eq!(r.embeds.load(Ordering::SeqCst), 0, "{retrieval}/{own:?}");
    }
    // Shadow (its own switch, or the retrieval switch holding it back): compose only.
    for (retrieval, own) in [("on", "shadow"), ("shadow", "on"), ("shadow", "shadow")] {
        let r = rig_with(retrieval, Some(own), Some(false)).await;
        let (status, got) = route(&r.app, &route_body(&r.want, &r.query, json!({}))).await;
        assert_eq!((status, got), (200, json!({ "defer": "shadow" })));
        let (status, got) = route(
            &r.app,
            &route_body(&r.want, &r.query, json!({ "hits": [] })),
        )
        .await;
        assert_eq!(status, 200);
        assert!(got["text"].is_string(), "{got}");
        assert_eq!(r.embeds.load(Ordering::SeqCst), 0, "{retrieval}/{own}");
    }
}

/// Council p24 (noevia#2538's deadline case, for this route): an embedding service that takes the
/// query and never answers ends in `{defer: "deadline"}` at `STORE_DEADLINE` (25 s), under core
/// `rust-retrieval.cjs`'s 30 s, so Node's own filesContext answers. Real time: about 25 s.
#[tokio::test]
async fn a_stalled_embedding_service_ends_in_a_deadline_deferral() {
    use noevia_server::native_retrieval::STORE_DEADLINE;
    use std::time::{Duration, Instant};
    let r = rig("on", Some(false)).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let taken = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&taken);
    tokio::spawn(async move {
        // Every connection is kept open and never answered.
        let mut open = Vec::new();
        while let Ok((s, _)) = listener.accept().await {
            count.fetch_add(1, Ordering::SeqCst);
            open.push(s);
        }
    });
    let config = r.dir.path().join("embedding-config.json");
    let mut c: Value = serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
    c["active"]["baseUrl"] = json!(format!("http://{addr}"));
    std::fs::write(&config, c.to_string()).unwrap();
    let started = Instant::now();
    let (status, got) = route(&r.app, &route_body(&r.want, &r.query, json!({}))).await;
    let took = started.elapsed();
    assert_eq!((status, got), (200, json!({ "defer": "deadline" })));
    assert!(
        took >= STORE_DEADLINE && took < STORE_DEADLINE + Duration::from_secs(4),
        "{took:?}"
    );
    assert_eq!(
        taken.load(Ordering::SeqCst),
        1,
        "the query embed was sent once"
    );
    assert_eq!(
        r.embeds.load(Ordering::SeqCst),
        0,
        "the answering stub was not asked"
    );
}
