//! Rust port track R4: `POST /v1/retrieval/search` on the project-store listener, which core
//! `rag.cjs` `searchProject` asks through `rust-retrieval.cjs` when `NOEVIA_RUST_RETRIEVAL` says so.
//! The index is one Node wrote (crates/project-retrieval F2-F6, recorded search S1 "ties between the
//! two duplicate files"); a plain TCP stub is the embedding service and answers the query vector
//! Node bound. Synthetic QA data only; no model.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]
use axum::{body::Body, http::Request};
use http_body_util::BodyExt;
use noevia_server::project_store::{self, Store, TOKEN_HEADER};
use noevia_server::{config::Config, App};
use serde_json::{json, Value};
use server_store::rusqlite::{self, Connection};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tower::ServiceExt;

const SCHEMA: &str = include_str!("../../../crates/server-store/tests/fixtures/node-schema.sql");
const FIXTURE: &str =
    include_str!("../../../crates/project-retrieval/tests/fixtures/F2-F6-search.json");
const IMAGES: &str =
    include_str!("../../../crates/project-retrieval/tests/fixtures/F14-image-search.json");
const TOKEN: &str = "synthetic-retrieval-store-secret-00000";
const START: &str = "0123456789abcdef0123456789abcdef";
const USER: &str = "0123abcd-0000-4000-8000-0000000000a2";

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

/// Rebuilds a Node-written index from its dump.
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

/// An embedding service answering every `POST /v1/embeddings` with `vector`; counts the requests.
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
                let text = String::from_utf8_lossy(&buf).into_owned();
                let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
                // The same stub is the reranker (TEI `POST /rerank`): it reverses the pool.
                let reply = if head.starts_with("POST /rerank ") {
                    let texts = serde_json::from_str::<Value>(body).unwrap()["texts"]
                        .as_array()
                        .unwrap()
                        .len();
                    json!((0..texts)
                        .map(|i| json!({"index": i, "score": i}))
                        .collect::<Vec<_>>())
                    .to_string()
                } else {
                    count.fetch_add(1, Ordering::SeqCst);
                    json!({ "data": [{ "index": 0, "embedding": vector }] }).to_string()
                };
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
    router: axum::Router,
    embeds: Arc<AtomicUsize>,
    want: Vec<Value>,
}

async fn rig(mode: &str, extra: &[(&str, &str)]) -> Rig {
    let r = recorded();
    let want = r["search"]["hits"].as_array().unwrap().clone();
    let q = &r["search"]["query_vector"];
    rig_on(
        mode,
        extra,
        &r["index"],
        "qa-proj-1",
        "qa-embed-map",
        q,
        want,
        false,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn rig_on(
    mode: &str,
    extra: &[(&str, &str)],
    index: &Value,
    project: &str,
    model: &str,
    query_vector: &Value,
    want: Vec<Value>,
    rerank_on_stub: bool,
) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().to_path_buf();
    let db = Connection::open(server_store::db_path(&data)).unwrap();
    db.execute_batch(SCHEMA).unwrap();
    // The files context searches only for an account with a `users` row (core's `userActive`).
    db.execute(
        "INSERT INTO users (id, username, username_norm, display_name, role, password_hash, webauthn_user_id, disabled_at, created_at, updated_at) VALUES (?1, 'qa-user', 'qa-user', 'QA user', 'member', 'qa-hash', 'qa-webauthn', NULL, 1, 1)",
        rusqlite::params![USER],
    )
    .unwrap();
    drop(db);
    rebuild(
        &data
            .join("users")
            .join(USER)
            .join("rag")
            .join(format!("{project}.db")),
        index,
    );
    let vector: Vec<f64> = query_vector
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_f64().unwrap())
        .collect();
    let (base, embeds) = embedding_stub(vector).await;
    std::fs::write(
        data.join("embedding-config.json"),
        json!({"version": 1, "active": {"model": model, "profile": "embeddinggemma-2", "baseUrl": base}, "next": null, "previous": null}).to_string(),
    )
    .unwrap();
    let mut env: HashMap<String, String> = [
        ("NOEVIA_LEGACY_UPSTREAM", "http://127.0.0.1:9"),
        ("UI_DATA_DIR", data.to_str().unwrap()),
        ("PUBLIC_ORIGIN", "http://127.0.0.1:1"),
        ("NOEVIA_PROJECT_STORE_PORT", "19021"),
        ("NOEVIA_PROJECT_STORE_TOKEN", TOKEN),
        ("NOEVIA_START_ID", START),
        ("NOEVIA_RUST_RETRIEVAL", mode),
        // The files-context route's own switch (noevia#2844) follows the mode in these tests.
        ("NOEVIA_RUST_FILES_CONTEXT", mode),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();
    for (k, v) in extra {
        env.insert((*k).to_owned(), (*v).to_owned());
    }
    if rerank_on_stub {
        for (k, v) in [
            ("NOEVIA_FEATURE_RAG_RERANK", "1"),
            ("RERANK_BACKEND", "tei"),
            ("RERANK_BASE_URL", base.as_str()),
            ("RAG_RERANK_KEEP", "3"),
        ] {
            env.insert(k.to_owned(), v.to_owned());
        }
    }
    let app = App::new(Config::from_lookup(|k| env.get(k).cloned()).unwrap());
    let store = Store {
        data_dir: data.clone(),
        token: TOKEN.into(),
        switch: server_store::RustProjects::owned(),
        start_id: START.into(),
    };
    Rig {
        _dir: dir,
        router: project_store::router_with_app(store, None, Some(app)),
        embeds,
        want,
    }
}

async fn ask_text(r: &Rig, body: &str) -> String {
    let req = Request::builder()
        .method("POST")
        .uri("/v1/retrieval/search")
        .header("content-type", "application/json")
        .header(TOKEN_HEADER, TOKEN)
        .body(Body::from(body.to_owned()))
        .unwrap();
    let res = r.router.clone().oneshot(req).await.unwrap();
    String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap()
}

async fn ask(r: &Rig, token: Option<&str>, body: &str) -> (u16, Value) {
    let mut req = Request::builder()
        .method("POST")
        .uri("/v1/retrieval/search")
        .header("content-type", "application/json");
    if let Some(t) = token {
        req = req.header(TOKEN_HEADER, t);
    }
    let res = r
        .router
        .clone()
        .oneshot(req.body(Body::from(body.to_owned())).unwrap())
        .await
        .unwrap();
    let status = res.status().as_u16();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn query(versions: Value) -> String {
    json!({ "user": USER, "projectId": "qa-proj-1", "query": "echo echo echo", "versions": versions })
        .to_string()
}

#[tokio::test]
async fn answers_nodes_hits_behind_the_secret() {
    assert!(noevia_server::FEATURES.contains(&"rust-retrieval-v1"));
    let r = rig("on", &[]).await;
    assert_eq!(ask(&r, None, &query(json!({}))).await.0, 401);
    assert_eq!(ask(&r, Some("wrong"), &query(json!({}))).await.0, 401);
    let (status, body) = ask(&r, Some(TOKEN), &query(json!({}))).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["hits"].as_array().unwrap(),
        &r.want,
        "Node's six hits, file, body and score"
    );
    assert_eq!(r.embeds.load(Ordering::SeqCst), 1);
    // Node's wanted versions filter as Node's do: the first file is being re-indexed, the second deleted.
    let (_, body) = ask(
        &r,
        Some(TOKEN),
        &query(json!({ "qa-dup-1.md": "qa-new-version", "qa-dup-2.md": null })),
    )
    .await;
    let files: Vec<&str> = body["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["file"].as_str().unwrap())
        .collect();
    assert!(
        !files.is_empty() && files.iter().all(|f| *f == "qa-long-a.md"),
        "the other files' chunks above the floor remain: {body}"
    );
    let (_, body) = ask(
        &r,
        Some(TOKEN),
        &query(json!({ "qa-dup-1.md": "qa-new-version" })),
    )
    .await;
    let files: Vec<&str> = body["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["file"].as_str().unwrap())
        .collect();
    assert!(
        files.len() == 6 && files[..3] == ["qa-dup-2.md"; 3] && !files.contains(&"qa-dup-1.md"),
        "{body}"
    );
}

#[tokio::test]
async fn refuses_bad_bodies_and_defers_what_is_nodes() {
    let r = rig("on", &[]).await;
    for bad in [
        "{",
        r#"{"user":null}"#,
        r#"{"projectId":"qa-proj-1"}"#,
        r#"{"projectId":"qa-proj-1","query":"q","versions":[]}"#,
        r#"{"projectId":"qa-proj-1","query":"q","versions":{"a":1}}"#,
    ] {
        assert_eq!(ask(&r, Some(TOKEN), bad).await.0, 400, "{bad}");
    }
    // The shared index (no account) is Node's.
    let (status, body) = ask(
        &r,
        Some(TOKEN),
        r#"{"user":null,"projectId":"qa-proj-1","query":"q","versions":{}}"#,
    )
    .await;
    assert_eq!((status, body), (200, json!({ "defer": "shared index" })));
    // No index for this project: no hits, nothing embedded.
    let (_, body) = ask(
        &r,
        Some(TOKEN),
        &json!({ "user": USER, "projectId": "qa-proj-none", "query": "q", "versions": {} })
            .to_string(),
    )
    .await;
    assert_eq!(body, json!({ "hits": [] }));
    assert_eq!(r.embeds.load(Ordering::SeqCst), 0);
    // The reranker on but unreachable: the cosine order answers (rerankPool's fallback), here.
    let rr = rig(
        "on",
        &[
            ("NOEVIA_FEATURE_RAG_RERANK", "1"),
            ("RERANK_BASE_URL", "http://127.0.0.1:9"),
            ("RAG_RERANK_DEADLINE_MS", "500"),
        ],
    )
    .await;
    let (_, body) = ask(&rr, Some(TOKEN), &query(json!({}))).await;
    assert_eq!(body["hits"].as_array().unwrap(), &rr.want, "{body}");
    // An account id that is not one: no account directory, no hits (Node's search found the index).
    let (_, body) = ask(&r, Some(TOKEN), &json!({ "user": "qa-not-an-account", "projectId": "qa-proj-1", "query": "q", "versions": {} }).to_string()).await;
    assert_eq!(body, json!({ "hits": [] }));
    // Shadow (one variable feeds both processes): the front answers, Node keeps its own answer.
    let shadow = rig("shadow", &[]).await;
    let (_, body) = ask(&shadow, Some(TOKEN), &query(json!({}))).await;
    assert_eq!(body["hits"].as_array().unwrap(), &shadow.want);
    // Switched off: every question is Node's.
    let off = rig("off", &[]).await;
    assert_eq!(
        ask(&off, Some(TOKEN), &query(json!({}))).await.1,
        json!({ "defer": "off" })
    );
    assert_eq!(off.embeds.load(Ordering::SeqCst), 0);
}

/// A JSON value with every number as f64, so `1` and `1.0` compare equal.
fn norm(v: &Value) -> Value {
    match v {
        Value::Number(n) => json!(n.as_f64().unwrap()),
        Value::Array(a) => Value::Array(a.iter().map(norm).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, v)| (k.clone(), norm(v))).collect()),
        other => other.clone(),
    }
}

/// `images: true` is `searchProjectWithImages`: Node's recorded `{text, images, indexed}` (F14), with
/// the image knobs the front reads from its own environment, as Node reads them from its own.
#[tokio::test]
async fn image_search_answers_nodes_text_images_and_indexed() {
    let f: Value = serde_json::from_str(IMAGES).unwrap();
    for (setting, extra) in [
        (0, &[][..]),
        (
            1,
            &[("RAG_IMAGE_TOP_K", "4"), ("RAG_IMAGE_MIN_SCORE", "0.5")][..],
        ),
    ] {
        let s = &f["settings"][setting];
        let q = s["searches"]
            .as_array()
            .unwrap()
            .iter()
            .find(|q| q["query"] == "alpha echo")
            .unwrap();
        let r = rig_on(
            "on",
            extra,
            &f["snapshots"][q["index"].as_str().unwrap()],
            "qa-proj-img",
            "qa-embed-mm",
            &q["query_vector"],
            Vec::new(),
            false,
        )
        .await;
        let body = json!({ "user": USER, "projectId": "qa-proj-img", "query": "alpha echo", "versions": {}, "images": true }).to_string();
        let (status, got) = ask(&r, Some(TOKEN), &body).await;
        assert_eq!(status, 200, "{got}");
        assert_eq!(norm(&got), norm(&q["out"]), "{}", s["name"]);
        // The meta goes out in Node's key order (JSON.stringify of JSON.parse of the stored text).
        let raw = ask_text(&r, &body).await;
        assert!(
            raw.contains(r#""meta":{"source":"qa-twin-a.png"}"#),
            "{raw}"
        );
        if setting == 1 {
            assert!(
                raw.contains(r#""meta":{"source":"qa-photos.pdf","page":1,"figure":1}"#),
                "{raw}"
            );
        }
        assert_eq!(
            ask(&r, Some(TOKEN), &body.replace("true", "1")).await.0,
            400
        );
    }
}

/// The reranker on and answering: the pool is `RAG_RERANK_POOL` (12) cosine hits, which the reranker
/// reverses; `RAG_RERANK_KEEP` (3) of them come back, the weakest cosine hits first.
#[tokio::test]
async fn the_reranker_picks_the_kept_hits() {
    let r = recorded();
    let rig = rig_on(
        "on",
        &[],
        &r["index"],
        "qa-proj-1",
        "qa-embed-map",
        &r["search"]["query_vector"],
        Vec::new(),
        true,
    )
    .await;
    let (status, body) = ask(&rig, Some(TOKEN), &query(json!({}))).await;
    assert_eq!(status, 200, "{body}");
    let hits = body["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 3, "{body}");
    // Reversed: ascending cosine score.
    let scores: Vec<f64> = hits.iter().map(|h| h["score"].as_f64().unwrap()).collect();
    assert!(scores.windows(2).all(|w| w[0] <= w[1]), "{scores:?}");
    assert!(
        scores[0] < r["search"]["hits"][5]["score"].as_f64().unwrap(),
        "from the wider pool"
    );
}

/// sbstndalton/noevia#2538: core's own client (`server/rust-retrieval.cjs`, run by `node`) against
/// this route over TCP: Node's six hits as the client returns them, and the client's null (search
/// here) for a wrong secret and for the shared index. Needs `NOEVIA_CORE_CHECKOUT` at a core
/// commit that has the client; without one it says so and passes.
#[tokio::test]
async fn cores_own_client_reads_the_routes_answers() {
    let Some(core) = std::env::var_os("NOEVIA_CORE_CHECKOUT") else {
        eprintln!("skipped: NOEVIA_CORE_CHECKOUT is not set");
        return;
    };
    let client = Path::new(&core).join("server/rust-retrieval.cjs");
    if !client.is_file() {
        eprintln!("skipped: core at NOEVIA_CORE_CHECKOUT has no server/rust-retrieval.cjs");
        return;
    }
    let r = rig("on", &[]).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let router = r.router.clone();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let client = serde_json::to_string(client.to_str().unwrap()).unwrap();
    let script = format!(
        r#"const {{ createClient }} = require({client});
const make = (token) => createClient({{ env: {{ NOEVIA_RUST_RETRIEVAL: 'on' }}, port: {port}, token, log: () => {{}} }});
(async () => {{
  const good = make({token}), bad = make('qa-wrong-secret-0123456789abcdef01234');
  const out = {{
    hits: await good.ask('qa-proj-1', 'echo echo echo', {user}, {{}}),
    refused: await bad.ask('qa-proj-1', 'echo echo echo', {user}, {{}}),
    shared: await good.ask('qa-proj-1', 'echo echo echo', null, {{}}),
  }};
  process.stdout.write(JSON.stringify(out));
}})();"#,
        token = serde_json::to_string(TOKEN).unwrap(),
        user = serde_json::to_string(USER).unwrap(),
    );
    // On the blocking pool: the route is served by this test's runtime meanwhile.
    let out = tokio::task::spawn_blocking(move || {
        std::process::Command::new("node")
            .arg("-e")
            .arg(script)
            .output()
    })
    .await
    .unwrap()
    .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(norm(&v["hits"]), norm(&Value::Array(r.want.clone())));
    assert_eq!(
        v["refused"],
        Value::Null,
        "a wrong secret: the client searches itself"
    );
    assert_eq!(v["shared"], Value::Null, "the shared index: deferred");
}

/// Council p19: `POST /v1/retrieval/files-context` with `images: true` (a multimodal chat turn): the
/// front's `filesContext` runs `searchProjectWithImages` over Node's F14 index and answers, for
/// `onImages`, Node's recorded image hits and indexed rows of the request's own files only; the
/// text half is placed as excerpts of the large file, in Node's order, with Node's scores.
#[tokio::test]
async fn files_context_images_are_nodes_recorded_rows_of_the_requests_files() {
    let f: Value = serde_json::from_str(IMAGES).unwrap();
    let q = f["settings"][0]["searches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["query"] == "alpha echo")
        .unwrap();
    let r = rig_on(
        "on",
        &[],
        &f["snapshots"][q["index"].as_str().unwrap()],
        "qa-proj-img",
        "qa-embed-mm",
        &q["query_vector"],
        Vec::new(),
        false,
    )
    .await;
    let named = ["qa-twin-a.png", "qa-notes.md", "qa-photos.pdf"];
    let files: Vec<Value> = named
        .iter()
        .map(|n| {
            let content = if *n == "qa-notes.md" {
                "qa filler line. ".repeat(200)
            } else {
                String::new()
            };
            json!({ "name": n, "content": content })
        })
        .collect();
    let body = |user: Value| {
        json!({ "user": user, "projectId": "qa-proj-img", "query": "alpha echo", "files": files,
            "external": [false, false, false], "attached": false, "images": true, "versions": {} })
        .to_string()
    };
    let post = |token: Option<&'static str>, text: String| {
        let mut req = Request::builder()
            .method("POST")
            .uri("/v1/retrieval/files-context")
            .header("content-type", "application/json");
        if let Some(t) = token {
            req = req.header(TOKEN_HEADER, t);
        }
        let router = r.router.clone();
        async move {
            let res = router
                .oneshot(req.body(Body::from(text)).unwrap())
                .await
                .unwrap();
            let status = res.status().as_u16();
            let bytes = res.into_body().collect().await.unwrap().to_bytes();
            (
                status,
                serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
            )
        }
    };
    assert_eq!(post(None, body(json!(USER))).await.0, 401);
    let (status, got) = post(Some(TOKEN), body(json!(USER))).await;
    assert_eq!(status, 200, "{got}");
    let out = &q["out"];
    let keep = |rows: &Value| -> Value {
        Value::Array(
            rows.as_array()
                .unwrap()
                .iter()
                .filter(|h| named.contains(&h["file"].as_str().unwrap()))
                .cloned()
                .collect(),
        )
    };
    assert_eq!(norm(&got["images"]["hits"]), norm(&keep(&out["images"])));
    assert_eq!(
        norm(&got["images"]["indexed"]),
        norm(&keep(&out["indexed"]))
    );
    assert!(!got["images"]["hits"].as_array().unwrap().is_empty());
    assert!(got["images"]["hits"]
        .as_array()
        .unwrap()
        .iter()
        .all(|h| h["file"] != "qa-twin-b.png"));
    let excerpts: Vec<Value> = out["text"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|h| named.contains(&h["file"].as_str().unwrap()))
        .map(|h| json!({ "file": h["file"], "body": h["body"], "score": h["score"], "kind": "excerpt" }))
        .collect();
    assert!(!excerpts.is_empty());
    let placed: Vec<Value> = got["placed"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "excerpt")
        .cloned()
        .collect();
    assert_eq!(norm(&Value::Array(placed)), norm(&Value::Array(excerpts)));
    assert_eq!(
        r.embeds.load(Ordering::SeqCst),
        1,
        "one query embed for both halves"
    );
    // No account: the shared index is Node's.
    let (status, got) = post(Some(TOKEN), body(Value::Null)).await;
    assert_eq!((status, got), (200, json!({ "defer": "shared index" })));
}

/// noevia#2538: the route's own deadline. With an embedding service that takes the query and never
/// answers (its client would wait 60 s), the route answers `{defer: "deadline"}` at
/// `STORE_DEADLINE` (25 s), under core `rust-retrieval.cjs`'s 30 s, so Node searches itself rather
/// than timing out. Real time: this test takes about 25 s.
#[tokio::test]
async fn a_stalled_embedding_service_ends_in_a_deadline_deferral() {
    use noevia_server::native_retrieval::STORE_DEADLINE;
    use std::time::{Duration, Instant};
    let r = rig("on", &[]).await;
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
    // The active target moves to the stalled service; the search reads the configuration each time.
    let config = r._dir.path().join("embedding-config.json");
    let mut c: Value = serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
    c["active"]["baseUrl"] = json!(format!("http://{addr}"));
    std::fs::write(&config, c.to_string()).unwrap();
    let started = Instant::now();
    let (status, body) = ask(&r, Some(TOKEN), &query(Value::Null)).await;
    let took = started.elapsed();
    assert_eq!((status, body), (200, json!({ "defer": "deadline" })));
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
