//! `NOEVIA_RUST_RETRIEVAL_ENGINE=lease` through the front's own configuration: a project whose active
//! embedding target has no address of its own is searched natively on the shared engine, under the
//! embedding admission lease Core latches (`{model, embedding: true}`, core
//! `inference-admission-lease.cjs`), with the inference key Node's `inferenceHeaders()` sends. A
//! synthetic Core (the lease routes) and a synthetic engine (`/v1/embeddings`), plain TCP on
//! 127.0.0.1; the index is one Node wrote (crates/project-retrieval F2-F6). No model.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use noevia_server::config::Config;
use noevia_server::native_retrieval::{engine, Inputs, Outcome, TOP_K};
use serde_json::{json, Value};
use server_store::rusqlite::{self, Connection};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const FIXTURE: &str =
    include_str!("../../../crates/project-retrieval/tests/fixtures/F2-F6-search.json");
const TOKEN: &str = "synthetic-retrieval-store-secret-00000";
const START: &str = "0123456789abcdef0123456789abcdef";
const USER: &str = "0123abcd-0000-4000-8000-0000000000a3";
const KEY: &str = "qa-inference-key-0001";
const LEASE_PATH: &str = "/internal/inference-admission/lease/";
const NOW: f64 = 1_800_000_000_000.0;

type Responder = Arc<dyn Fn(&str, &str, &str) -> (u16, String) + Send + Sync>;

/// A plain HTTP stub: every request is logged `METHOD path headers-lowercased\n\nbody`.
struct Stub {
    addr: SocketAddr,
    log: Arc<Mutex<Vec<String>>>,
}

impl Stub {
    async fn start(respond: Responder) -> Stub {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&log);
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                let (respond, seen) = (Arc::clone(&respond), Arc::clone(&seen));
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 8192];
                    let (head, body) = loop {
                        let n = s.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&buf).into_owned();
                        if let Some((h, b)) = text.split_once("\r\n\r\n") {
                            let want = h
                                .lines()
                                .find_map(|l| {
                                    l.to_ascii_lowercase()
                                        .strip_prefix("content-length: ")
                                        .map(|v| v.trim().parse::<usize>().unwrap())
                                })
                                .unwrap_or(0);
                            if b.len() >= want {
                                break (h.to_owned(), b.to_owned());
                            }
                        }
                    };
                    let line = head.lines().next().unwrap_or("").to_owned();
                    let mut parts = line.split(' ');
                    let (m, p) = (
                        parts.next().unwrap_or("").to_owned(),
                        parts.next().unwrap_or("").to_owned(),
                    );
                    seen.lock()
                        .unwrap()
                        .push(format!("{m} {p} {}\n\n{body}", head.to_ascii_lowercase()));
                    let (status, text) = respond(&m, &p, &body);
                    let out = format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
                        text.len()
                    );
                    let _ = s.write_all(out.as_bytes()).await;
                });
            }
        });
        Stub { addr, log }
    }
    fn seen(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
    fn count(&self, starts: &str) -> usize {
        self.seen().iter().filter(|l| l.starts_with(starts)).count()
    }
}

/// Core's lease routes: the latch takes the id this process issued (`PUT <path>/<id>` with a body),
/// renewals and give-backs answer as Core does. `refuse`: every latch is Core's 503 busy refusal.
fn core(refuse: bool) -> Responder {
    Arc::new(move |m, p, body| {
        let Some(id) = p.strip_prefix(LEASE_PATH) else {
            return (404, "{}".into());
        };
        if m == "PUT" && !body.is_empty() {
            if refuse {
                return (
                    503,
                    json!({"error": "The model is busy.", "code": "busy"}).to_string(),
                );
            }
            return (201, json!({"lease": id, "ttlMs": 30000}).to_string());
        }
        if p.ends_with("/renew") {
            return (200, json!({"ttlMs": 30000}).to_string());
        }
        (204, String::new())
    })
}

/// The shared engine: every `POST /v1/embeddings` answers `vector`.
fn engine_answering(vector: Value) -> Responder {
    Arc::new(move |m, p, _| {
        if m == "POST" && p == "/v1/embeddings" {
            (
                200,
                json!({"data": [{"index": 0, "embedding": vector}]}).to_string(),
            )
        } else {
            (404, "{}".into())
        }
    })
}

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

struct Rig {
    dir: tempfile::TempDir,
    config: Config,
    core: Stub,
    engine: Stub,
    want: Vec<(String, String)>,
    model: String,
}

/// Node's S1 search "mixed files" over the index Node wrote, with its active target moved onto the
/// shared engine (no `baseUrl`), and the front configured by `env`.
async fn rig(env: &[(&str, &str)], refuse: bool) -> Rig {
    // A Core start is registered with this process's admission authority before any lease is issued.
    engine_admission::authority::global()
        .node_session("retrieval-engine-test", 1)
        .unwrap();
    let f: Value = serde_json::from_str(FIXTURE).unwrap();
    let q = f["scenarios"][0]["searches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["note"] == "mixed files")
        .unwrap()
        .clone();
    let dir = tempfile::tempdir().unwrap();
    rebuild(
        &dir.path()
            .join("users")
            .join(USER)
            .join("rag")
            .join("qa-proj-1.db"),
        &f["snapshots"][q["index"].as_str().unwrap()],
    );
    let mut target = q["target"].clone();
    target["baseUrl"] = Value::Null;
    std::fs::write(
        dir.path().join("embedding-config.json"),
        json!({"version": 1, "active": target, "next": null, "previous": null}).to_string(),
    )
    .unwrap();
    // This start's embedding worker is running (paired with Core): its current snapshot.
    std::fs::write(
        dir.path().join("embedding-worker-status.json"),
        json!({"protocol": "rust-embedding-worker-v1", "start": START, "at": NOW - 500.0,
               "service": {"managed": true, "enabled": true}, "serviceAt": NOW - 500.0, "ownershipStatus": "confirmed"})
        .to_string(),
    )
    .unwrap();
    let core = Stub::start(core(refuse)).await;
    let engine = Stub::start(engine_answering(q["query_vector"].clone())).await;
    let mut vars: HashMap<String, String> = [
        ("NOEVIA_LEGACY_UPSTREAM", format!("http://{}", core.addr)),
        ("INFERENCE_BASE_URL", format!("http://{}/v1", engine.addr)),
        ("INFERENCE_API_KEY", KEY.to_owned()),
        ("UI_DATA_DIR", dir.path().display().to_string()),
        ("PUBLIC_ORIGIN", "http://127.0.0.1:1".to_owned()),
        ("NOEVIA_PROJECT_STORE_PORT", "19021".to_owned()),
        ("NOEVIA_PROJECT_STORE_TOKEN", TOKEN.to_owned()),
        ("NOEVIA_START_ID", START.to_owned()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    for (k, v) in env {
        vars.insert((*k).to_owned(), (*v).to_owned());
    }
    let config = Config::from_lookup(|k| vars.get(k).cloned()).unwrap();
    Rig {
        want: q["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| {
                (
                    h["file"].as_str().unwrap().to_owned(),
                    h["body"].as_str().unwrap().to_owned(),
                )
            })
            .collect(),
        model: target["model"].as_str().unwrap().to_owned(),
        dir,
        config,
        core,
        engine,
    }
}

fn never() -> bool {
    false
}

async fn search(r: &Rig) -> Outcome {
    let env = HashMap::new();
    r.config
        .retrieval
        .retrieve(Inputs {
            data_dir: r.dir.path(),
            user: USER,
            project: "qa-proj-1",
            question: "alpha bravo",
            start: START,
            now_ms: NOW,
            maintenance_held: &never,
            rerank_env: Some(&env),
            versions: Default::default(),
            limit: TOP_K,
            until: None,
        })
        .await
}

fn pairs(o: Outcome) -> Vec<(String, String)> {
    match o {
        Outcome::Hits(h) => h.into_iter().map(|h| (h.file, h.body)).collect(),
        Outcome::Defer(why) => panic!("deferred: {why}"),
    }
}

/// Waits (bounded) until `cond` holds: the lease's give-back is answered after the search returns.
async fn settle(cond: impl Fn() -> bool) -> bool {
    for _ in 0..200 {
        if cond() {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    cond()
}

const ON: [(&str, &str); 2] = [
    ("NOEVIA_RUST_RETRIEVAL", "on"),
    ("NOEVIA_RUST_RETRIEVAL_ENGINE", "lease"),
];

#[tokio::test]
async fn a_shared_engine_target_is_searched_under_the_embedding_lease() {
    let r = rig(&ON, false).await;
    assert_eq!(pairs(search(&r).await), r.want);
    // One latch of the embedding lease, before the embed, then given back.
    let core = r.core.seen();
    let put = core
        .iter()
        .position(|l| l.starts_with(&format!("PUT {LEASE_PATH}")))
        .expect("the lease was asked");
    let body: Value = serde_json::from_str(core[put].split_once("\n\n").unwrap().1).unwrap();
    assert_eq!(body, json!({"model": r.model, "embedding": true}));
    assert_eq!(r.core.count(&format!("PUT {LEASE_PATH}")), 1);
    assert!(settle(|| r.core.count(&format!("DELETE {LEASE_PATH}")) == 1).await);
    // The shared engine got the query, `/v1` once, with Node's inference key.
    let engine = r.engine.seen();
    assert_eq!(engine.len(), 1);
    assert!(
        engine[0].starts_with("POST /v1/embeddings "),
        "{}",
        engine[0]
    );
    assert!(
        engine[0].contains(&format!(
            "authorization: bearer {}",
            KEY.to_ascii_lowercase()
        )),
        "Node's inferenceHeaders()"
    );
    let sent: Value = serde_json::from_str(engine[0].split_once("\n\n").unwrap().1).unwrap();
    assert_eq!(sent["model"], json!(r.model));
}

#[tokio::test]
async fn a_refused_lease_defers_and_nothing_is_embedded() {
    let r = rig(&ON, true).await;
    assert_eq!(search(&r).await, Outcome::Defer(engine::REFUSED));
    assert_eq!(r.core.count(&format!("PUT {LEASE_PATH}")), 1);
    assert!(r.engine.seen().is_empty(), "no embed without the lease");
}

#[tokio::test]
async fn without_the_engine_switch_a_shared_engine_target_still_defers() {
    for env in [
        &[("NOEVIA_RUST_RETRIEVAL", "on")][..],
        &[
            ("NOEVIA_RUST_RETRIEVAL", "on"),
            ("NOEVIA_RUST_RETRIEVAL_ENGINE", "off"),
        ][..],
    ] {
        let r = rig(env, false).await;
        assert_eq!(search(&r).await, Outcome::Defer("shared engine target"));
        assert!(r.core.seen().is_empty(), "no lease asked");
        assert!(r.engine.seen().is_empty(), "nothing embedded");
    }
}

#[tokio::test]
async fn a_target_with_its_own_address_also_takes_the_lease() {
    let r = rig(&ON, false).await;
    // The same target, now with its own address (the engine stub stands in for the service).
    let f: Value = serde_json::from_str(
        &std::fs::read_to_string(r.dir.path().join("embedding-config.json")).unwrap(),
    )
    .unwrap();
    let mut target = f["active"].clone();
    target["baseUrl"] = json!(format!("http://{}", r.engine.addr));
    std::fs::write(
        r.dir.path().join("embedding-config.json"),
        json!({"version": 1, "active": target, "next": null, "previous": null}).to_string(),
    )
    .unwrap();
    assert_eq!(pairs(search(&r).await), r.want);
    assert_eq!(r.core.count(&format!("PUT {LEASE_PATH}")), 1);
    let engine = r.engine.seen();
    assert_eq!(engine.len(), 1);
    // An explicit address never receives the inference key (as Node's embedOnce).
    assert!(!engine[0].contains("authorization:"), "{}", engine[0]);
}

/// Without this start's current worker snapshot Core is not known to speak `embedding: true`: no
/// lease is asked, a shared-engine target defers, and a target with its own address is searched
/// as today (no lease, no key).
#[tokio::test]
async fn without_a_paired_worker_no_lease_is_asked() {
    let r = rig(&ON, false).await;
    let status = r.dir.path().join("embedding-worker-status.json");
    let mut stale: Value =
        serde_json::from_str(&std::fs::read_to_string(&status).unwrap()).unwrap();
    stale["at"] = json!(NOW - 20_000.0);
    std::fs::write(&status, stale.to_string()).unwrap();
    assert_eq!(search(&r).await, Outcome::Defer("shared engine target"));
    // Current, but Core's ownership proof unconfirmed: the worker still republishes its snapshot.
    let mut unconfirmed = stale.clone();
    unconfirmed["at"] = json!(NOW - 500.0);
    unconfirmed["ownershipStatus"] = json!("ownership unconfirmed since 1799999990000");
    std::fs::write(&status, unconfirmed.to_string()).unwrap();
    assert_eq!(search(&r).await, Outcome::Defer("shared engine target"));
    std::fs::remove_file(&status).unwrap();
    assert_eq!(search(&r).await, Outcome::Defer("shared engine target"));
    assert!(r.core.seen().is_empty(), "no lease asked");
    assert!(r.engine.seen().is_empty(), "nothing embedded");
    let f: Value = serde_json::from_str(
        &std::fs::read_to_string(r.dir.path().join("embedding-config.json")).unwrap(),
    )
    .unwrap();
    let mut target = f["active"].clone();
    target["baseUrl"] = json!(format!("http://{}", r.engine.addr));
    std::fs::write(
        r.dir.path().join("embedding-config.json"),
        json!({"version": 1, "active": target, "next": null, "previous": null}).to_string(),
    )
    .unwrap();
    assert_eq!(pairs(search(&r).await), r.want);
    assert!(r.core.seen().is_empty(), "still no lease");
    assert_eq!(r.engine.seen().len(), 1);
}
