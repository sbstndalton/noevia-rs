//! `NOEVIA_RUST_INFERENCE_BUDGET=1`: Node-off native inference-budget reads, watchdog, load fence,
//! and Node-free `PUT /api/models/{inference-budget,idle-unload,preset}` (port worker 4), plus
//! parity against noevia-core `server/inference-budget.cjs` `get()` and core ownership guards.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use base64::Engine as _;
use js_json::{wtf16, JValue};
use noevia_server::{
    config::Config,
    inference_budget::{DbRows, Reader, STARTUP_LOG, SWITCH},
    model_maint::{
        budget_watch::{Io as _, NativeIo},
        Maint,
    },
    serve::{serve, Limits},
    App,
};
use serde_json::{json, Value};
use server_store::rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
};

const A: &str = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
const B: &str = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb";
const ADMIN: &str = "Cookie: cowork_session=admin-token; cowork_csrf=csrf\r\n";
const MEMBER: &str = "Cookie: cowork_session=member-token; cowork_csrf=csrf\r\n";
const SECRET: &str = "synthetic-store-token-0123456789abcdef";
const LOADER_TOKEN: &str = "synthetic-loader-token-0123456789";
const SIZING_CASES: &str = include_str!("fixtures/model-sizing/cases.json");
const BUDGET_CASES: &str =
    include_str!("../../../crates/model-writes/tests/fixtures/budget-get-cases.json");
const DEFAULT_MEMINFO: &str = "MemTotal:       67108864 kB\nMemAvailable:   1 kB\n";

fn hex(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))
}

fn seed(dir: &Path) -> Connection {
    let db = Connection::open(dir.join("cowork.db")).unwrap();
    db.execute_batch(include_str!(
        "../../../crates/server-store/tests/fixtures/node-schema.sql"
    ))
    .unwrap();
    let now = noevia_server::identity::now_ms();
    for (uid, role, token) in [(A, "admin", "admin-token"), (B, "member", "member-token")] {
        db.execute(
            "INSERT INTO users(id,username,username_norm,display_name,role,password_hash,webauthn_user_id,created_at,updated_at) VALUES(?1,?1,?1,'QA',?2,'x',?1,?3,?3)",
            (uid, role, now),
        )
        .unwrap();
        db.execute(
            "INSERT INTO sessions VALUES(?1,?2,?3,?4,?4,?5,'ua','127.0.0.1')",
            (hex(token), uid, hex("csrf"), now, now + 86_400_000),
        )
        .unwrap();
    }
    db
}

fn lay_models(dir: &Path) {
    let cases: Value = serde_json::from_str(SIZING_CASES).unwrap();
    let f = cases["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == "models/good.gguf")
        .unwrap();
    let file = dir.join("models/good.gguf");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(
        &file,
        base64::engine::general_purpose::STANDARD
            .decode(f["b64"].as_str().unwrap())
            .unwrap(),
    )
    .unwrap();
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_len(f["size"].as_u64().unwrap())
        .unwrap();
    std::fs::write(
        dir.join("models.ini"),
        "version = 1\n[good]\nmodel = /models/good.gguf\nctx-size = 16384\n[gone]\nmodel = /models/gone.gguf\n",
    )
    .unwrap();
    // The listing's routing model is a system-one model by role (owner order 2026-12-01).
    std::fs::write(
        dir.join("models.roles.json"),
        r#"{"laya_multilingual_f16":"laya"}"#,
    )
    .unwrap();
}

async fn http_call(
    addr: SocketAddr,
    method: &str,
    path: &str,
    cookie_hdr: &str,
    with_csrf: bool,
    body: &str,
) -> (u16, String, String) {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let csrf = if with_csrf {
        format!("Origin: http://{addr}\r\nX-CSRF-Token: csrf\r\n")
    } else {
        String::new()
    };
    let ct = if body.is_empty() {
        String::new()
    } else {
        "Content-Type: application/json\r\n".to_owned()
    };
    let raw = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n{cookie_hdr}{csrf}{ct}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    s.write_all(raw.as_bytes()).await.unwrap();
    let mut bytes = Vec::new();
    tokio::time::timeout(Duration::from_secs(20), s.read_to_end(&mut bytes))
        .await
        .unwrap()
        .unwrap();
    let text = String::from_utf8(bytes).unwrap();
    let (h, b) = text.split_once("\r\n\r\n").unwrap();
    (
        h.split_whitespace().nth(1).unwrap().parse().unwrap(),
        h.to_ascii_lowercase(),
        b.to_owned(),
    )
}

async fn spawn_stub(
    route: impl Fn(&str) -> (u16, String) + Send + Sync + 'static,
) -> (
    u16,
    Arc<AtomicUsize>,
    Arc<Mutex<Vec<String>>>,
    oneshot::Sender<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (hits_c, seen_c, route) = (Arc::clone(&hits), Arc::clone(&seen), Arc::new(route));
    let (tx, mut rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut rx => break,
                accepted = listener.accept() => {
                    let Ok((mut c, _)) = accepted else { break };
                    let (hits_c, seen_c, route) = (Arc::clone(&hits_c), Arc::clone(&seen_c), Arc::clone(&route));
                    tokio::spawn(async move {
                        let mut buf = Vec::new();
                        let mut chunk = [0u8; 8192];
                        let request = loop {
                            let Ok(n) = c.read(&mut chunk).await else { return };
                            if n == 0 { return; }
                            buf.extend_from_slice(&chunk[..n]);
                            let t = String::from_utf8_lossy(&buf).into_owned();
                            if let Some((h, b)) = t.split_once("\r\n\r\n") {
                                let want = h
                                    .lines()
                                    .find_map(|l| {
                                        l.to_ascii_lowercase()
                                            .strip_prefix("content-length: ")
                                            .map(|v| v.parse::<usize>().unwrap_or(0))
                                    })
                                    .unwrap_or(0);
                                if b.len() >= want {
                                    break t;
                                }
                            }
                        };
                        hits_c.fetch_add(1, Ordering::SeqCst);
                        let first_line = request.lines().next().unwrap_or("").to_owned();
                        seen_c.lock().unwrap().push(first_line);
                        let (code, body) = route(&request);
                        let out = format!(
                            "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = c.write_all(out.as_bytes()).await;
                    });
                }
            }
        }
    });
    (port, hits, seen, tx)
}

async fn spawn_node_off() -> (
    u16,
    Arc<AtomicUsize>,
    Arc<Mutex<Vec<String>>>,
    oneshot::Sender<()>,
) {
    spawn_stub(|_| {
        (
            503,
            r#"{"error":"QA rehearsal: Node is off","code":"QA_NODE_OFF"}"#.to_owned(),
        )
    })
    .await
}

async fn spawn_front(
    dir: &Path,
    node_port: u16,
    extra: &[(&str, String)],
) -> (SocketAddr, oneshot::Sender<()>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut env: HashMap<String, String> = [
        (
            "NOEVIA_LEGACY_UPSTREAM",
            format!("http://127.0.0.1:{node_port}"),
        ),
        ("UI_DATA_DIR", dir.display().to_string()),
        ("PUBLIC_ORIGIN", format!("http://{addr}")),
        ("NOEVIA_PROJECT_STORE_TOKEN", SECRET.to_owned()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    for (k, v) in extra {
        env.insert((*k).to_owned(), v.clone());
    }
    let app = App::new(Config::from_lookup(|k| env.get(k).cloned()).unwrap());
    let (tx, rx) = oneshot::channel();
    let task = tokio::spawn(serve(listener, app, Limits::default(), async {
        let _ = rx.await;
    }));
    (addr, tx, task)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn switch_off_reproduces_node_off_503_and_switch_on_bypasses_node_off_with_zero_node_hits() {
    let listing_body = json!({"data":[
        {"id":"good","source":"preset","can_remove":true,"status":{"value":"loaded","args":["--model","/models/good.gguf"]},"meta":{"n_ctx_train":32768},"architecture":{"input_modalities":["text","image"]}},
        {"id":"gone","source":"preset","status":{"value":"unloaded","failed":true,"args":["--model","/models/gone.gguf"]}},
        {"id":"laya_multilingual_f16","source":"preset","status":{"value":"unloaded"}},
        {"id":"syn-embed","source":"preset","status":{"value":"unloaded","args":["--embedding"]}},
        {"id":"syn-sleeper","source":"cache","status":{"value":"sleeping"},"meta":{"size":3400000000.0}}
    ]})
    .to_string();
    let (engine_port, _, _, stop_engine) = spawn_stub(move |req| {
        if req.starts_with("GET /models ") {
            (200, listing_body.clone())
        } else {
            (404, "{}".to_owned())
        }
    })
    .await;
    let (loader_port, _, _, stop_loader) = spawn_stub(|req| {
        if req.starts_with("GET /api/v1/models") {
            return (
                200,
                json!({"models":[{"modelId":"good","sections":["good"],"bytes":4831838208u64,"shape":{"arch":"llama"}}]})
                    .to_string(),
            );
        }
        if req.starts_with("GET /api/v1/idle-unload ") {
            return (200, r#"{"seconds":1800,"source":"default"}"#.to_owned());
        }
        if req.starts_with("PUT /api/v1/idle-unload ") {
            return (
                200,
                r#"{"seconds":600,"source":"setting","fallbackSeconds":1800,"fallbackSource":"default","preset":"written"}"#
                    .to_owned(),
            );
        }
        (404, "{}".to_owned())
    })
    .await;

    // 1. Switch OFF (unset and "0"): GET inference-budget fails 503 because Node is off, and the
    //    PUT routes still call Node's /internal/auto-roles/invalidate bridge.
    for off in [None, Some("0")] {
        let dir = tempfile::tempdir().unwrap();
        lay_models(dir.path());
        let _db = seed(dir.path());
        let (node_port, hits, seen, stop_node) = spawn_node_off().await;
        let mut extra = vec![
            ("MODEL_MANAGER_KIND", "llamacpp".to_owned()),
            (
                "MODEL_MANAGER_BASE_URL",
                format!("http://127.0.0.1:{engine_port}"),
            ),
            (
                "LLAMACPP_PRESET_PATH",
                dir.path().join("models.ini").display().to_string(),
            ),
            (
                "LLAMACPP_MODELS_PATH",
                dir.path().join("models").display().to_string(),
            ),
        ];
        if let Some(v) = off {
            extra.push((SWITCH, v.to_owned()));
        }
        let (addr, stop_front, task) = spawn_front(dir.path(), node_port, &extra).await;
        let (st, _, body) = http_call(
            addr,
            "GET",
            "/api/models/inference-budget",
            ADMIN,
            false,
            "",
        )
        .await;
        assert_eq!(
            st, 503,
            "off={off:?} GET must fail 503 when Node is off: {body}"
        );
        let (st_put, _, _) = http_call(
            addr,
            "PUT",
            "/api/models/inference-budget",
            ADMIN,
            true,
            r#"{"budgetGib":0}"#,
        )
        .await;
        assert_eq!(st_put, 400);
        let (st_idle, _, _) = http_call(
            addr,
            "PUT",
            "/api/models/idle-unload",
            ADMIN,
            true,
            r#"{"seconds":-1}"#,
        )
        .await;
        assert_eq!(st_idle, 404);
        let (st_preset, _, _) = http_call(
            addr,
            "PUT",
            "/api/models/preset",
            ADMIN,
            true,
            r#"{"model":"good"}"#,
        )
        .await;
        assert_eq!(st_preset, 400);
        let seen_list = seen.lock().unwrap().clone();
        assert!(
            seen_list
                .iter()
                .any(|l| l.starts_with("POST /internal/models/facts ")),
            "off={off:?}: {seen_list:?}"
        );
        assert_eq!(
            seen_list
                .iter()
                .filter(|l| l.starts_with("POST /internal/auto-roles/invalidate "))
                .count(),
            3,
            "off={off:?}: {seen_list:?}"
        );
        assert!(hits.load(Ordering::SeqCst) >= 4);
        let _ = stop_front.send(());
        let _ = task.await;
        let _ = stop_node.send(());
    }

    // 2. Switch ON ("1"): GET + PUT inference-budget, sizing reads, PUT idle-unload, and PUT
    //    preset all succeed/validate natively with ZERO Node hits.
    let dir = tempfile::tempdir().unwrap();
    lay_models(dir.path());
    let db = seed(dir.path());
    let (node_port, hits, seen, stop_node) = spawn_node_off().await;
    let extra = vec![
        (SWITCH, "1".to_owned()),
        ("INFERENCE_MEMORY_BUDGET_GIB", "10".to_owned()),
        ("MODEL_MANAGER_KIND", "llamacpp".to_owned()),
        (
            "MODEL_MANAGER_BASE_URL",
            format!("http://127.0.0.1:{engine_port}"),
        ),
        (
            "LLAMACPP_PRESET_PATH",
            dir.path().join("models.ini").display().to_string(),
        ),
        (
            "LLAMACPP_MODELS_PATH",
            dir.path().join("models").display().to_string(),
        ),
        (
            "MODEL_LOADER_URL",
            format!("http://127.0.0.1:{loader_port}"),
        ),
        ("MODEL_LOADER_TOKEN", LOADER_TOKEN.to_owned()),
        ("EMBEDDING_MODEL", "syn-embed".to_owned()),
    ];
    let (addr, stop_front, task) = spawn_front(dir.path(), node_port, &extra).await;

    // Auth / RBAC gates before any work.
    let (st, _, _) = http_call(addr, "GET", "/api/models/inference-budget", "", false, "").await;
    assert_eq!(st, 401);
    let (st, _, _) = http_call(
        addr,
        "GET",
        "/api/models/inference-budget",
        MEMBER,
        false,
        "",
    )
    .await;
    assert_eq!(st, 403);
    let (st, _, _) = http_call(
        addr,
        "PUT",
        "/api/models/inference-budget",
        "",
        false,
        r#"{"budgetGib":8}"#,
    )
    .await;
    assert_eq!(st, 401);
    let (st, _, _) = http_call(
        addr,
        "PUT",
        "/api/models/inference-budget",
        MEMBER,
        true,
        r#"{"budgetGib":8}"#,
    )
    .await;
    assert_eq!(st, 403);
    let (st, _, _) = http_call(
        addr,
        "PUT",
        "/api/models/inference-budget",
        ADMIN,
        false,
        r#"{"budgetGib":8}"#,
    )
    .await;
    assert_eq!(st, 403, "missing CSRF must refuse 403");

    // Initial GET: deployment default 10 GiB (clamped to host), and `gone` filtered out natively (#1708).
    let host = model_writes::budget::host_ram_gib(
        std::fs::read_to_string("/proc/meminfo")
            .as_deref()
            .map_err(|_| ()),
    );
    let range = model_writes::budget::range(host);
    let initial_expected = range.max_gib.min(range.min_gib.max(10.0));
    let (st, hdrs, body) = http_call(
        addr,
        "GET",
        "/api/models/inference-budget",
        ADMIN,
        false,
        "",
    )
    .await;
    assert_eq!(st, 200, "{body}");
    assert!(hdrs.contains("cache-control: no-store"), "{hdrs}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["budgetGib"].as_f64(), Some(initial_expected));
    assert_eq!(v["source"], "deployment");
    assert_eq!(v["defaultGib"].as_f64(), Some(10.0));
    assert_eq!(v["minGib"].as_f64(), Some(2.0));
    assert_eq!(v["maxGib"].as_f64(), Some(range.max_gib));
    assert_eq!(v["hostRamGib"].as_f64(), range.host_ram_gib);
    let names: Vec<&str> = v["models"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["model"].as_str())
        .collect();
    assert!(names.contains(&"good"), "{names:?}");
    assert!(
        !names.contains(&"gone"),
        "native missingFile scan must exclude deleted preset model: {names:?}"
    );
    assert!(
        names.contains(&"syn-embed") && names.contains(&"laya_multilingual_f16"),
        "sidecar and system models must remain visible: {names:?}"
    );

    // PUT invalid, PUT unsupported JSON (503 directly without forwarding to Node), PUT valid save.
    let (st, _, body) = http_call(
        addr,
        "PUT",
        "/api/models/inference-budget",
        ADMIN,
        true,
        r#"{"budgetGib":0}"#,
    )
    .await;
    assert_eq!(st, 400, "{body}");
    let (st, _, body) = http_call(
        addr,
        "PUT",
        "/api/models/inference-budget",
        ADMIN,
        true,
        r#"{"budgetGib":1e400}"#,
    )
    .await;
    assert_eq!(st, 503, "{body}");
    assert!(body.contains("RUST_MODEL_WRITES_OWNED"), "{body}");

    let save_gib = range.max_gib.min(12.5);
    let (st, _, body) = http_call(
        addr,
        "PUT",
        "/api/models/inference-budget",
        ADMIN,
        true,
        &format!(r#"{{"budgetGib":{save_gib}}}"#),
    )
    .await;
    assert_eq!(st, 200, "{body}");
    let saved_v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(saved_v["budgetGib"].as_f64(), Some(save_gib));
    assert_eq!(saved_v["source"], "admin");

    // Immediate GET reflects the saved row from SQLite WAL without restart or Node.
    let (st, _, body) = http_call(
        addr,
        "GET",
        "/api/models/inference-budget",
        ADMIN,
        false,
        "",
    )
    .await;
    assert_eq!(st, 200, "{body}");
    let after: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(after["budgetGib"].as_f64(), Some(save_gib));
    assert_eq!(after["source"], "admin");

    // Lower budget to 4 GiB -> good (>4.5 GiB) no longer fits on the very next GET.
    let (st, _, body) = http_call(
        addr,
        "PUT",
        "/api/models/inference-budget",
        ADMIN,
        true,
        r#"{"budgetGib":4}"#,
    )
    .await;
    assert_eq!(st, 200, "{body}");
    let (st, _, body) = http_call(
        addr,
        "GET",
        "/api/models/inference-budget",
        ADMIN,
        false,
        "",
    )
    .await;
    assert_eq!(st, 200, "{body}");
    let after4: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(after4["budgetGib"].as_f64(), Some(4.0));
    let good = after4["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["model"] == "good")
        .unwrap();
    assert_eq!(good["fits"], false);

    // Audit rows recorded in SQLite.
    let audit_count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM audit_events WHERE action='inference.budget'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(audit_count, 2);

    // Sizing reads (`estimate` + `preset/suggest`) also use native budget without Node.
    let (st, _, body) = http_call(
        addr,
        "GET",
        "/api/models/estimate?model=good",
        ADMIN,
        false,
        "",
    )
    .await;
    assert_eq!(st, 200, "{body}");
    let (st, _, body) = http_call(
        addr,
        "GET",
        "/api/models/preset/suggest?model=good",
        ADMIN,
        false,
        "",
    )
    .await;
    assert_eq!(st, 200, "{body}");

    // PUT /api/models/idle-unload and PUT /api/models/preset: zero /internal/auto-roles/invalidate hits!
    let (st, _, body) = http_call(
        addr,
        "PUT",
        "/api/models/idle-unload",
        MEMBER,
        true,
        r#"{"seconds":600}"#,
    )
    .await;
    assert_eq!(st, 403, "{body}");
    let (st, _, body) = http_call(
        addr,
        "PUT",
        "/api/models/idle-unload",
        ADMIN,
        true,
        r#"{"seconds":-1}"#,
    )
    .await;
    assert_eq!(st, 400, "{body}");
    let (st, _, body) = http_call(
        addr,
        "PUT",
        "/api/models/idle-unload",
        ADMIN,
        true,
        r#"{"seconds":1e400}"#,
    )
    .await;
    assert_eq!(st, 503, "{body}");

    let (st, _, body) = http_call(
        addr,
        "PUT",
        "/api/models/preset",
        MEMBER,
        true,
        r#"{"model":"good"}"#,
    )
    .await;
    assert_eq!(st, 403, "{body}");
    let (st, _, body) = http_call(
        addr,
        "PUT",
        "/api/models/preset",
        ADMIN,
        true,
        r#"{"model":"good","options":{"ctx-size":"8192"}}"#,
    )
    .await;
    assert_eq!(st, 400, "{body}");
    let (st, _, body) = http_call(
        addr,
        "PUT",
        "/api/models/preset",
        ADMIN,
        true,
        r#"{"model":"good","n":1e400}"#,
    )
    .await;
    assert_eq!(st, 503, "{body}");

    // Give any accidental background task a moment; Node must have received ZERO hits.
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "switch ON must never touch Node: {:?}",
        seen.lock().unwrap()
    );

    let _ = stop_front.send(());
    let _ = task.await;
    let _ = stop_node.send(());
    let _ = stop_engine.send(());
    let _ = stop_loader.send(());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn watchdog_and_load_fence_read_budget_natively_without_node() {
    let dir = tempfile::tempdir().unwrap();
    let db = seed(dir.path());
    db.execute(
        "INSERT OR REPLACE INTO settings(key,value) VALUES('inference:memory-budget', ?1)",
        [r#"{"budgetGib":12}"#],
    )
    .unwrap();
    let (node_port, node_hits, node_seen, stop_node) = spawn_node_off().await;
    let (engine_port, engine_hits, _, stop_engine) = spawn_stub(|req| {
        if req.starts_with("POST /models/load ") {
            (200, r#"{"ok":true}"#.to_owned())
        } else {
            (200, r#"{"data":[]}"#.to_owned())
        }
    })
    .await;
    let base_url = format!("http://127.0.0.1:{engine_port}");
    let env: HashMap<String, String> = [
        (
            "NOEVIA_LEGACY_UPSTREAM",
            format!("http://127.0.0.1:{node_port}"),
        ),
        ("NOEVIA_PROJECT_STORE_TOKEN", SECRET.to_owned()),
        ("UI_DATA_DIR", dir.path().display().to_string()),
        ("MODEL_MANAGER_KIND", "llamacpp".to_owned()),
        ("MODEL_MANAGER_BASE_URL", base_url),
        (SWITCH, "1".to_owned()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    let get = |k: &str| env.get(k).cloned();
    let engine = Arc::new(server_stats::Engine::from_lookup(&get).unwrap());
    let sizing = Arc::new(noevia_server::model_sizing::Sizing::from_lookup(
        engine.kind(),
        Arc::clone(&engine),
        &get,
    ));
    let maint = Arc::new(Maint::from_lookup(engine.kind(), &engine, sizing, &get).unwrap());

    // 1. Watchdog NativeIo::budget() reads 12.0 directly from SQLite with 0 Node hits.
    let io = NativeIo::from_lookup(Arc::clone(&maint), &get, Path::new("/nonexistent-drm"))
        .unwrap()
        .expect("llama.cpp watchdog IO");
    assert_eq!(io.budget().await, Some(12.0));
    assert_eq!(node_hits.load(Ordering::SeqCst), 0);

    // 2. Durable load fence in budget-watch-<suffix> refuses POST /models/load while budget == 12.
    let fence_dir = dir.path().join(format!("budget-watch-{}", maint.suffix));
    std::fs::create_dir_all(&fence_dir).unwrap();
    let model_hash = hex("qa-model");
    std::fs::write(
        fence_dir.join(format!("{model_hash}.context")),
        r#"{"revision":null,"revisionKnown":true,"budgetGib":12.0}"#,
    )
    .unwrap();
    std::fs::write(
        fence_dir.join(format!("{model_hash}.json")),
        r#"{"model":"qa-model","revision":null,"budgetGib":12.0,"at":1700000000000.0,"recorded":true}"#,
    )
    .unwrap();

    let router = maint.router.as_ref().expect("router");
    let load = json!({"model": "qa-model"});
    let refused = router
        .request(
            reqwest::Method::POST,
            "/models/load",
            Some(&load),
            None,
            Duration::from_secs(2),
        )
        .await
        .expect("fence refuses before hitting engine");
    assert_eq!((refused.ok, refused.status), (false, 409));
    assert_eq!(
        refused
            .body
            .as_ref()
            .and_then(|b| b.get("code"))
            .and_then(Value::as_str),
        Some("inference_budget_unloaded")
    );
    assert_eq!(engine_hits.load(Ordering::SeqCst), 0);
    assert_eq!(node_hits.load(Ordering::SeqCst), 0);

    // 3. Updating the SQLite budget row to 14 clears the fence and updates watchdog::budget() at once.
    db.execute(
        "INSERT OR REPLACE INTO settings(key,value) VALUES('inference:memory-budget', ?1)",
        [r#"{"budgetGib":14}"#],
    )
    .unwrap();
    assert_eq!(io.budget().await, Some(14.0));
    let allowed = router
        .request(
            reqwest::Method::POST,
            "/models/load",
            Some(&load),
            None,
            Duration::from_secs(2),
        )
        .await
        .expect("budget change clears fence and reaches engine");
    assert_eq!((allowed.ok, allowed.status), (true, 200));
    assert_eq!(engine_hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        node_hits.load(Ordering::SeqCst),
        0,
        "watchdog + load fence must never touch Node: {:?}",
        node_seen.lock().unwrap()
    );

    let _ = stop_node.send(());
    let _ = stop_engine.send(());
}

#[test]
fn startup_refuses_invalid_switch_without_echo_and_startup_log_is_secret_free() {
    assert!(STARTUP_LOG.contains("NOEVIA_RUST_INFERENCE_BUDGET=1"));
    assert!(!STARTUP_LOG.contains("token") && !STARTUP_LOG.contains("secret"));
    let bin = env!("CARGO_BIN_EXE_noevia-server");
    let out = std::process::Command::new(bin)
        .env_clear()
        .env("NOEVIA_LEGACY_UPSTREAM", "http://127.0.0.1:9")
        .env("UI_DATA_DIR", "/tmp")
        .env(SWITCH, "qa-bad-secret-value")
        .output()
        .expect("run noevia-server");
    assert!(!out.status.success(), "invalid switch must refuse startup");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains(SWITCH), "{stderr}");
    assert!(
        !stderr.contains("qa-bad-secret-value"),
        "startup error must never echo switch value: {stderr}"
    );
}

fn unbase64(text: &str) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(text)
        .expect("valid base64")
}

fn write_sqlite_row(db: &Connection, row: &JValue) {
    let bytes = || match (row.get("text"), row.get("base64")) {
        (_, JValue::Str(b)) => unbase64(b),
        (JValue::Str(t), _) => t.as_bytes().to_vec(),
        _ => Vec::new(),
    };
    match row.get("class").as_str().expect("storage class") {
        "missing" => {
            db.execute(
                "DELETE FROM settings WHERE key='inference:memory-budget'",
                [],
            )
            .unwrap();
        }
        "null" => {
            db.execute(
                "INSERT OR REPLACE INTO settings(key,value) VALUES('inference:memory-budget', NULL)",
                [],
            )
            .unwrap();
        }
        "integer" => {
            let v = row.get("value").as_num().unwrap() as i64;
            db.execute(
                "INSERT OR REPLACE INTO settings(key,value) VALUES('inference:memory-budget', ?1)",
                [v],
            )
            .unwrap();
        }
        "real" => {
            let v = row.get("value").as_num().unwrap();
            db.execute(
                "INSERT OR REPLACE INTO settings(key,value) VALUES('inference:memory-budget', ?1)",
                [v],
            )
            .unwrap();
        }
        "text" => {
            let raw = bytes();
            match String::from_utf8(raw) {
                Ok(text) => {
                    db.execute(
                        "INSERT OR REPLACE INTO settings(key,value) VALUES('inference:memory-budget', ?1)",
                        [text],
                    )
                    .unwrap();
                }
                Err(e) => {
                    db.execute(
                        "INSERT OR REPLACE INTO settings(key,value) VALUES('inference:memory-budget', CAST(?1 AS TEXT))",
                        [e.into_bytes()],
                    )
                    .unwrap();
                }
            }
        }
        "blob" => {
            db.execute(
                "INSERT OR REPLACE INTO settings(key,value) VALUES('inference:memory-budget', ?1)",
                [bytes()],
            )
            .unwrap();
        }
        "throws" => {
            let _ = db.execute("ALTER TABLE settings RENAME TO settings_hidden", []);
        }
        other => panic!("unknown class {other}"),
    }
}

fn ensure_settings_table(db: &Connection) {
    let exists: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='settings'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    if exists == 0 {
        let hidden: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='settings_hidden'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        if hidden == 1 {
            db.execute("ALTER TABLE settings_hidden RENAME TO settings", [])
                .unwrap();
        }
    }
}

struct SqliteCaseRun {
    startup_logs: Vec<String>,
    gets: Vec<Option<(String, Vec<String>)>>,
}

fn run_case_over_real_sqlite(c: &JValue) -> SqliteCaseRun {
    let dir = tempfile::tempdir().unwrap();
    let db = Connection::open(dir.path().join("cowork.db")).unwrap();
    db.execute_batch(include_str!(
        "../../../crates/server-store/tests/fixtures/node-schema.sql"
    ))
    .unwrap();
    // Allow NULL value rows to exercise core's `null` storage-class case.
    db.execute_batch(
        "DROP TABLE settings; CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT);",
    )
    .unwrap();
    let meminfo_path = match c.get("meminfo") {
        JValue::Null => dir.path().join("missing-meminfo"),
        JValue::Str(s) => {
            let p = dir.path().join("meminfo");
            std::fs::write(&p, s).unwrap();
            p
        }
        _ => {
            let p = dir.path().join("meminfo");
            std::fs::write(&p, DEFAULT_MEMINFO).unwrap();
            p
        }
    };
    let reads = match c.get("reads") {
        JValue::Arr(r) => r,
        _ => panic!("no reads"),
    };
    let env_val = c.get("env").as_str().map(str::to_owned);
    let logs = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = Arc::clone(&logs);
    let reader = Reader::new(
        Box::new(DbRows::new(Some(dir.path().to_path_buf()))),
        &move |k: &str| {
            (k == "INFERENCE_MEMORY_BUDGET_GIB")
                .then(|| env_val.clone())
                .flatten()
        },
    )
    .with_meminfo(&meminfo_path)
    .with_log(Arc::new(move |line: &str| {
        sink.lock().unwrap().push(line.to_owned())
    }));

    ensure_settings_table(&db);
    write_sqlite_row(&db, &reads[0]);
    reader.start();
    let startup_logs = std::mem::take(&mut *logs.lock().unwrap());

    let mut gets = Vec::new();
    for row in &reads[1..] {
        ensure_settings_table(&db);
        write_sqlite_row(&db, row);
        let fig = reader.get();
        let step_logs = std::mem::take(&mut *logs.lock().unwrap());
        gets.push(fig.map(|f| (wtf16::stringify(&f.to_json()).unwrap(), step_logs)));
    }
    SqliteCaseRun { startup_logs, gets }
}

#[test]
fn recorded_core_budget_get_cases_match_reader_over_real_sqlite() {
    let cases = match wtf16::parse(BUDGET_CASES).unwrap().get("cases") {
        JValue::Arr(items) => items.clone(),
        _ => panic!("no cases"),
    };
    assert!(cases.len() >= 15, "cases={}", cases.len());
    for c in &cases {
        let name = c.get("name").as_str().unwrap();
        let out = run_case_over_real_sqlite(c);
        if c.get("unsupported") == &JValue::Bool(true) {
            assert!(
                out.gets.iter().all(Option::is_none),
                "{name}: expected Unsupported"
            );
            continue;
        }
        let expect = match c.get("expect") {
            JValue::Arr(e) => e,
            _ => panic!("{name}: no expect"),
        };
        if let JValue::Arr(startup) = c.get("startupLogs") {
            let want: Vec<String> = startup
                .iter()
                .map(|s| s.as_str().unwrap().to_owned())
                .collect();
            assert_eq!(out.startup_logs, want, "{name} startupLogs");
        } else {
            assert!(
                out.startup_logs.is_empty(),
                "{name}: {:?}",
                out.startup_logs
            );
        }
        for (i, (got, want)) in out.gets.iter().zip(expect.iter()).enumerate() {
            if want.get("unsupported").as_bool() == Some(true) {
                assert!(got.is_none(), "{name}[{i}] expected Unsupported");
                continue;
            }
            let (json_text, step_logs) = got
                .as_ref()
                .unwrap_or_else(|| panic!("{name}[{i}] expected figure"));
            let parsed = wtf16::parse(json_text).unwrap();
            assert_eq!(parsed.get("budgetGib"), want.get("b"), "{name}[{i}] b");
            assert_eq!(parsed.get("source"), want.get("s"), "{name}[{i}] s");
            assert_eq!(parsed.get("defaultGib"), want.get("d"), "{name}[{i}] d");
            assert_eq!(parsed.get("maxGib"), want.get("max"), "{name}[{i}] max");
            assert_eq!(
                parsed.get("hostRamGib"),
                want.get("host"),
                "{name}[{i}] host"
            );
            assert_eq!(parsed.get("limited"), want.get("lim"), "{name}[{i}] lim");
            let want_logs: Vec<String> = match want.get("logs") {
                JValue::Arr(items) => items
                    .iter()
                    .map(|s| s.as_str().unwrap().to_owned())
                    .collect(),
                _ => Vec::new(),
            };
            assert_eq!(step_logs, &want_logs, "{name}[{i}] logs");
        }
    }
}

/// Live parity oracle against `noevia-core/server/inference-budget.cjs` `get()` and core ownership
/// guards (`rust-model-state-reads.cjs`, `rust-model-writes.cjs`, `rust-budget-watch.cjs`).
///
/// MUST FAIL (never skip!) if `NOEVIA_CORE_CHECKOUT` is unset or missing core files.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "live: needs node and NOEVIA_CORE_CHECKOUT (run with --ignored; fails if checkout missing)"]
async fn live_core_get_oracle_and_ownership_guards_parity() {
    let core = std::env::var_os("NOEVIA_CORE_CHECKOUT")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .expect("NOEVIA_CORE_CHECKOUT must point to a noevia-core checkout (oracle must not skip)");
    for rel in [
        "server/inference-budget.cjs",
        "server/rust-model-state-reads.cjs",
        "server/rust-model-writes.cjs",
        "server/rust-budget-watch.cjs",
    ] {
        let p = core.join(rel);
        assert!(
            p.is_file(),
            "NOEVIA_CORE_CHECKOUT={} is missing required file {}",
            core.display(),
            p.display()
        );
    }

    // 1. Run core's createInferenceBudget.get() oracle over every case in budget-get-cases.json
    //    and compare byte-for-byte against noevia_server::inference_budget::Reader over real SQLite.
    let model_writes_tests =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/model-writes/tests");
    let oracle_out = std::process::Command::new("node")
        .arg(model_writes_tests.join("budget-get-oracle.cjs"))
        .arg(model_writes_tests.join("fixtures/budget-get-cases.json"))
        .env("NOEVIA_CORE_CHECKOUT", &core)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("node must run budget-get-oracle.cjs");
    assert!(
        oracle_out.status.success(),
        "budget-get-oracle.cjs failed: {}",
        String::from_utf8_lossy(&oracle_out.stderr)
    );
    let oracle_val = wtf16::parse(&String::from_utf8(oracle_out.stdout).unwrap()).unwrap();
    let oracle_cases = match oracle_val {
        JValue::Arr(a) => a,
        _ => panic!("oracle returned non-array"),
    };
    let input_cases = match wtf16::parse(BUDGET_CASES).unwrap().get("cases") {
        JValue::Arr(a) => a.clone(),
        _ => panic!("no cases"),
    };
    assert_eq!(oracle_cases.len(), input_cases.len());

    for (c, o) in input_cases.iter().zip(oracle_cases.iter()) {
        let name = c.get("name").as_str().unwrap();
        assert_eq!(o.get("name").as_str(), Some(name));
        let rust = run_case_over_real_sqlite(c);
        if c.get("unsupported") == &JValue::Bool(true) {
            assert!(
                rust.gets.iter().all(Option::is_none),
                "{name}: expected Unsupported"
            );
            continue;
        }
        let core_startup: Vec<String> = match o.get("startupLogs") {
            JValue::Arr(items) => items
                .iter()
                .map(|s| s.as_str().unwrap().to_owned())
                .collect(),
            _ => Vec::new(),
        };
        assert_eq!(
            rust.startup_logs, core_startup,
            "{name} startupLogs vs core"
        );
        let core_gets = match o.get("gets") {
            JValue::Arr(items) => items,
            _ => panic!("{name}: oracle gets not array"),
        };
        let expect = match c.get("expect") {
            JValue::Arr(items) => items,
            _ => panic!("{name}: expect not array"),
        };
        assert_eq!(rust.gets.len(), core_gets.len(), "{name} gets len");
        for (i, ((r, cg), ex)) in rust
            .gets
            .iter()
            .zip(core_gets.iter())
            .zip(expect.iter())
            .enumerate()
        {
            if ex.get("unsupported").as_bool() == Some(true) {
                assert!(r.is_none(), "{name}[{i}] expected Unsupported");
                continue;
            }
            let (rust_json, rust_logs) = r.as_ref().unwrap();
            let core_json = wtf16::stringify(cg.get("get")).unwrap();
            assert_eq!(
                rust_json, &core_json,
                "{name}[{i}] get() byte parity vs core"
            );
            let core_logs: Vec<String> = match cg.get("logs") {
                JValue::Arr(items) => items
                    .iter()
                    .map(|s| s.as_str().unwrap().to_owned())
                    .collect(),
                _ => Vec::new(),
            };
            assert_eq!(rust_logs, &core_logs, "{name}[{i}] logs parity vs core");
        }
    }

    // 2. Verify core ownership guards match Rust ownership and live cross-process SQLite read.
    let dir = tempfile::tempdir().unwrap();
    let db = seed(dir.path());
    let (node_port, hits, _, stop_node) = spawn_node_off().await;
    let (addr, stop_front, task) = spawn_front(
        dir.path(),
        node_port,
        &[
            (SWITCH, "1".to_owned()),
            ("INFERENCE_MEMORY_BUDGET_GIB", "10".to_owned()),
        ],
    )
    .await;
    let host = model_writes::budget::host_ram_gib(
        std::fs::read_to_string("/proc/meminfo")
            .as_deref()
            .map_err(|_| ()),
    );
    let range = model_writes::budget::range(host);
    let target = range.max_gib.min(11.5);
    let (st, _, put_body) = http_call(
        addr,
        "PUT",
        "/api/models/inference-budget",
        ADMIN,
        true,
        &format!(r#"{{"budgetGib":{target}}}"#),
    )
    .await;
    assert_eq!(st, 200, "{put_body}");
    let (st, _, get_body) = http_call(
        addr,
        "GET",
        "/api/models/inference-budget",
        ADMIN,
        false,
        "",
    )
    .await;
    assert_eq!(st, 200, "{get_body}");
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    let saved_row: String = db
        .query_row(
            "SELECT value FROM settings WHERE key='inference:memory-budget'",
            [],
            |r| r.get(0),
        )
        .unwrap();

    let guard_script = r#"
      const path = require('path');
      const assert = require('node:assert/strict');
      const core = process.argv[1];
      const savedRow = process.argv[2];
      const stateReads = require(path.join(core, 'server/rust-model-state-reads.cjs'));
      const writes = require(path.join(core, 'server/rust-model-writes.cjs'));
      const watch = require(path.join(core, 'server/rust-budget-watch.cjs'));
      const { createInferenceBudget } = require(path.join(core, 'server/inference-budget.cjs'));
      assert.equal(stateReads.owned('GET', '/api/models/inference-budget'), true);
      assert.equal(stateReads.ROUTE_REFUSAL.code, 'RUST_MODEL_STATE_READS_OWNED');
      assert.equal(writes.frontOwns({}), true);
      assert.equal(writes.frontOwns({ NOEVIA_RUST_MODEL_WRITES: 'node' }), false);
      for (const p of ['/api/models/inference-budget', '/api/models/idle-unload', '/api/models/preset']) {
        assert.equal(writes.owned('PUT', p), true, p);
      }
      assert.equal(writes.ROUTE_REFUSAL.code, 'RUST_MODEL_WRITES_OWNED');
      assert.equal(watch.BUDGET_WATCH_OWNER, 'noevia-budget-watch-rust/3');
      // Verify core createInferenceBudget.get() over the exact row persisted by the Rust front
      // produces the byte-identical JSON object, and re-reads dynamically without restart.
      let row = null;
      const b = createInferenceBudget({
        store: { get: (k) => (k === 'inference:memory-budget' ? row : undefined) },
        env: { INFERENCE_MEMORY_BUDGET_GIB: '10' },
      });
      assert.equal(b.get().source, 'deployment');
      row = savedRow;
      process.stdout.write(JSON.stringify(b.get()));
    "#;
    let guard_out = std::process::Command::new("node")
        .arg("-e")
        .arg(guard_script)
        .arg(&core)
        .arg(&saved_row)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("node must verify guards and core get() parity");
    assert!(
        guard_out.status.success(),
        "guard/core parity failed: {}",
        String::from_utf8_lossy(&guard_out.stderr)
    );
    let node_get = String::from_utf8(guard_out.stdout).unwrap();
    // Rust GET adds `"models":null` at the end when non-llamacpp; prefix must match core get() byte-for-byte.
    let expected_http = format!("{},\"models\":null}}", node_get.trim_end_matches('}'));
    assert_eq!(
        get_body, expected_http,
        "live HTTP GET vs core get() parity"
    );

    let _ = stop_front.send(());
    let _ = task.await;
    let _ = stop_node.send(());
}
