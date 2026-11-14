//! End-to-end tests of the front against a fake Node upstream: route ownership, streaming (SSE
//! flushes per event), client-abort propagation, header and X-Forwarded-For rules, the body cap,
//! the static bundle, /api/ready, the code-network guard and the connection timeouts.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::{Request, Response};
use noevia_server::config::Config;
use noevia_server::routes::{Owner, Switches, ROUTES};
use noevia_server::serve::{serve, Limits};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::sync::{mpsc, oneshot};

type UpBody = http_body_util::combinators::BoxBody<Bytes, std::convert::Infallible>;

/// What the fake Node saw and the knobs a test turns.
#[derive(Default)]
struct Upstream {
    hits: Mutex<Vec<String>>,
    /// The sender side of the current /api/stream response.
    stream: Mutex<Option<http_body_util::channel::Sender<Bytes>>>,
    /// Fires when the client's departure reached Node (a send on the stream failed).
    closed: Mutex<Option<oneshot::Sender<()>>>,
}

async fn upstream_service(
    up: Arc<Upstream>,
    req: Request<Incoming>,
) -> Result<Response<UpBody>, std::convert::Infallible> {
    let path = req.uri().path().to_string();
    let method = req.method().to_string();
    let probe = path == "/api/ready" && method == "GET";
    if !probe {
        up.hits.lock().unwrap().push(format!("{method} {path}"));
    }
    if probe {
        let b = Full::new(Bytes::from(r#"{"ready":true,"version":"node-v1"}"#));
        return Ok(Response::new(b.boxed()));
    }
    if path == "/api/stream" {
        let (tx, body) =
            http_body_util::channel::Channel::<Bytes, std::convert::Infallible>::new(1);
        *up.stream.lock().unwrap() = Some(tx);
        let res = Response::builder()
            .header("content-type", "text/event-stream")
            .header("x-upstream", "1")
            .body(body.boxed())
            .unwrap();
        return Ok(res);
    }
    let headers: HashMap<String, Vec<String>> =
        req.headers().iter().fold(HashMap::new(), |mut m, (k, v)| {
            m.entry(k.to_string())
                .or_default()
                .push(String::from_utf8_lossy(v.as_bytes()).into_owned());
            m
        });
    let body = req.into_body().collect().await.map(|c| c.to_bytes());
    let echo = serde_json::json!({
        "method": method,
        "path": path,
        "headers": headers,
        "bodyLen": body.as_ref().map(|b| b.len()).ok(),
    });
    let res = Response::builder()
        .header("content-type", "application/json")
        .header("x-upstream", "1")
        .header("set-cookie", "a=1; Path=/; HttpOnly")
        .header("set-cookie", "b=2; Path=/")
        .header("connection", "x-hop")
        .header("x-hop", "should-not-pass")
        .body(Full::new(Bytes::from(echo.to_string())).boxed())
        .unwrap();
    Ok(res)
}

async fn start_upstream() -> (Arc<Upstream>, SocketAddr) {
    let up = Arc::new(Upstream::default());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let up2 = Arc::clone(&up);
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let up3 = Arc::clone(&up2);
            tokio::spawn(async move {
                let svc =
                    hyper::service::service_fn(move |r| upstream_service(Arc::clone(&up3), r));
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(hyper_util::rt::TokioIo::new(stream), svc)
                    .await;
            });
        }
    });
    (up, addr)
}

fn dist_dir(tag: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("noevia-server-front-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("assets")).unwrap();
    std::fs::write(
        dir.join("index.html"),
        format!("<!doctype html><title>noevia</title>{}", "x".repeat(2000)),
    )
    .unwrap();
    std::fs::write(
        dir.join("assets/app-abc123.js"),
        "console.log(1);".repeat(200),
    )
    .unwrap();
    std::fs::write(dir.join("theme.js"), "t()").unwrap();
    std::fs::write(dir.join("version.json"), r#"{"version":"rel-1","web":"w"}"#).unwrap();
    std::fs::write(dir.join("logo.png"), [0x89u8, b'P', b'N', b'G']).unwrap();
    dir
}

async fn start_front(upstream: SocketAddr, dist: &Path, trust_proxy: bool) -> SocketAddr {
    let extra: &[(&str, &str)] = if trust_proxy {
        &[("TRUST_PROXY", "true")]
    } else {
        &[]
    };
    start_front_with(upstream, dist, extra, Limits::default(), "127.0.0.1").await
}

async fn start_front_with(
    upstream: SocketAddr,
    dist: &Path,
    extra: &[(&str, &str)],
    limits: Limits,
    bind: &str,
) -> SocketAddr {
    let mut env = HashMap::new();
    env.insert("NOEVIA_LEGACY_UPSTREAM", format!("http://{upstream}"));
    env.insert("UI_PORT", "1".to_string());
    env.insert("NOEVIA_WEB_DIST", dist.display().to_string());
    // The front owns sign-in (sbstndalton/noevia#1071) and needs a data directory to start; an
    // empty one is enough here (identity answers 503 until Node creates cowork.db).
    let data = dist.join(".synthetic-ui-data");
    std::fs::create_dir_all(&data).unwrap();
    env.insert("UI_DATA_DIR", data.display().to_string());
    for (k, v) in extra {
        env.insert(k, v.to_string());
    }
    let config = Config::from_lookup(|k| env.get(k).cloned()).unwrap();
    let app = noevia_server::App::new(config);
    let listener = TcpListener::bind((bind, 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(serve(listener, app, limits, std::future::pending()));
    addr
}

struct Client {
    send: hyper::client::conn::http1::SendRequest<UpBody>,
    conn: tokio::task::JoinHandle<()>,
}

impl Drop for Client {
    fn drop(&mut self) {
        self.conn.abort();
    }
}

async fn client(addr: SocketAddr) -> Client {
    let stream = TcpStream::connect(addr).await.unwrap();
    let (send, conn) = hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream))
        .await
        .unwrap();
    let conn = tokio::spawn(async move {
        let _ = conn.await;
    });
    Client { send, conn }
}

async fn call(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> (Response<Incoming>, Client) {
    let mut c = client(addr).await;
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "front.test");
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let req = b
        .body(Full::new(Bytes::copy_from_slice(body)).boxed())
        .unwrap();
    let res = c.send.send_request(req).await.unwrap();
    (res, c)
}

async fn text(res: Response<Incoming>) -> String {
    String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap()
}

fn sample(route: &str) -> String {
    // The front answers `{*}/original` for its `uploads` segment only (sbstndalton/noevia#2191);
    // any other segment there is Node's.
    if route == "/api/projects/{id}/{*}/original" {
        return "/api/projects/x1/uploads/original".to_string();
    }
    // The front answers a task read for a task id only; anything else there is Node's (sbstndalton/noevia#2257).
    if let Some(prefix) = route.strip_suffix("/{task}") {
        return format!(
            "{}/01234567-89ab-cdef-0123-456789abcdef",
            prefix.replace("{projectId}", "x1")
        );
    }
    let mut out = Vec::new();
    for seg in route.replace("{*?}", "").split('/') {
        out.push(if seg.starts_with('{') {
            "x1".to_string()
        } else {
            seg.to_string()
        });
    }
    out.join("/")
}

#[tokio::test]
async fn every_node_route_reaches_node_and_every_rust_route_does_not() {
    let (up, up_addr) = start_upstream().await;
    let dist = dist_dir("routes");
    let front = start_front(up_addr, &dist, false).await;
    let mut node_routes = 0;
    for r in ROUTES {
        let path = sample(r.path);
        if r.catch_all {
            for p in ["/", "/assets/app-abc123.js", "/c/abc", "/nope"] {
                let (res, _c) = call(front, "GET", p, &[], b"").await;
                assert!(
                    res.headers().get("x-upstream").is_none(),
                    "{p} reached Node"
                );
            }
            continue;
        }
        // With every deployment switch off (the default), a switched flip is still Node's; sign-in,
        // the account and the front read routes have no switch (#1071) and are Rust's.
        match r.owner_under(Switches::default()) {
            Owner::Rust => {
                let method = r.methods.first().copied().unwrap_or("GET");
                // The upload, the sync and the folder plan are the front's whole (round 8).
                let (res, _c) = call(front, method, &path, &[], b"").await;
                assert!(
                    res.headers().get("x-upstream").is_none(),
                    "{path} is rust-owned but reached Node"
                );
                // The account and front read routes answer for themselves (signed out, no
                // database here: 401/503); only readiness is a plain 200.
                if r.path == "/api/ready" {
                    assert_eq!(res.status(), 200, "{path}");
                }
            }
            Owner::Node => {
                node_routes += 1;
                // The residual fallback (residual_fallback.rs) answers Node's former refusals on
                // these Node rows itself: every path behind the model wildcard but its two substantive handlers
                // (checked below).
                let residual = |_: &str| r.path == "/api/models/{*}";
                for method in ["GET", "POST"] {
                    let (res, _c) = call(front, method, &path, &[], b"").await;
                    if residual(method) {
                        assert!(
                            res.headers().get("x-upstream").is_none(),
                            "{method} {path} is a residual answered by the front but reached Node"
                        );
                    } else {
                        assert_eq!(
                            res.headers().get("x-upstream").map(|v| v.as_bytes()),
                            Some(&b"1"[..]),
                            "{method} {path} did not reach Node"
                        );
                    }
                }
            }
        }
    }
    // Exact for this head, so a route that moves (or is added) is a deliberate edit here; the count
    // falls as routes move to the front (105 before
    // sbstndalton/noevia#2185 moved five Diary routes, 100 after, 98 after #2187 moved the two
    // configuration-only model reads, 97 after #2189 moved GET /api/models/estimate, about 91 after
    // #2190 moved the plugin directory, the three pages and the decision settings, 86 after #2191
    // moved a project source's three stored reads and a project's create and delete, 85 after its
    // round 3 moved a source file's delete; #2190 rounds 3+4 then moved the storage integration
    // POSTs, the vault-mirror preferences and the provider test: 78; #2191 round 4 moved the
    // conversation import and round 6 the upload's and the sync's POST, the background start: 75;
    // round 8 made the upload and the sync the front's whole and added the folder plan, which was never a
    // listed Node route: still 75; #2190 round 5 moved the ChatGPT device sign-in, its model list and the
    // provider model lists: 70; round 6 moved the provider registry's list and its one-row route: 68; round 7
    // the off-site backup's seven routes (its eighth path, new-store, was never a Node route) and the four
    // Google Drive connector writes: 57; #2202 moved the five MCP key and sign-in routes (the sign-in
    // callback was never a listed Node route): 52; the close-out moved GET /api/health, GET /api/auto-roles
    // and GET /api/workspace: 49; #2206 moved seven Diary entries (`/api/diary`, the connector endpoint,
    // the context, the exchanges, the storage status and the two connector-credential routes; the local
    // exchange stays Node's): 42; #2202 round 2 moved the six admin directory paths, the permitted view and
    // the connectors list with the Nextcloud permissions: 33; #2191 round 9 moved a project's config, its two
    // instruction-skill paths and the manifests, the skill install and an account's deletion: 28; #2210 moved
    // the preset reload's POST, the evidence read and the model-card import: 25; #2218 moved the research
    // paths, of which only the list was a listed Node route: 24; #2257 moved the active list and a project's
    // #2262 left 19 Node rows; #2281 toolbox, #2282 approval, #2287 settings,
    // Calibration start/read leaves 10; evidence recheck leaves 9; untuned discovery leaves 8;
    // the inference machines registry leaves 7; the missing-file prune (R3 piece 1) leaves 6; the delete (R3 piece 2) leaves 5; load and unload (R3 piece 3) leave 4.
    // #2292 calibration cancellation and #2293 clear leave 14; cancellation and resume leave 12.
    // #2306 moves status GET (11); #2303 moves calibration start/read (10); evidence recheck leaves 9;
    // untuned discovery leaves 8; the inference machines registry leaves 7; the missing-file prune
    // (R3 piece 1) leaves 6; the delete (R3 piece 2) leaves 5; chat ports S5 and S6 move the chat turn's POST and the framing suggestion; 3 real Node rows are left.
    assert!(node_routes >= 3, "{node_routes} node routes");
    // A rust route's other methods are Node's (Node answers POST /api/ready, HEAD on it, ...).
    for (m, p) in [
        ("GET", "/api/tool-approvals/a"),
        ("POST", "/api/tool-approvals/a/"),
        ("POST", "/api/models/autotune"),
        ("HEAD", "/api/models/autotune"),
        ("PATCH", "/api/models/autotune"),
        ("OPTIONS", "/api/models/autotune"),
        ("POST", "/api/ready"),
        ("HEAD", "/api/ready"),
        // The model wildcard's substantive handlers stay Node's beside the residual fallback.
        ("POST", "/api/models/pull"),
        ("GET", "/api/models/mtp-artifact"),
        ("POST", "/"),
        ("DELETE", "/c/x"),
    ] {
        let (res, _c) = call(front, m, p, &[], b"").await;
        assert!(res.headers().get("x-upstream").is_some(), "{m} {p}");
    }
    let hits = up.hits.lock().unwrap().clone();
    assert!(
        !hits.iter().any(|h| h == "GET /" || h == "GET /api/ready"),
        "{hits:?}"
    );
}

#[tokio::test]
async fn sse_events_flush_one_by_one() {
    let (up, up_addr) = start_upstream().await;
    let front = start_front(up_addr, &dist_dir("sse"), false).await;
    let (res, _c) = call(front, "POST", "/api/stream", &[], b"{}").await;
    assert_eq!(res.headers()["content-type"], "text/event-stream");
    let mut body = res.into_body();
    let mut tx = up.stream.lock().unwrap().take().unwrap();
    for i in 0..3 {
        let event = format!("data: {{\"n\":{i}}}\n\n");
        tx.send_data(Bytes::from(event.clone())).await.unwrap();
        // The event must arrive while Node is still holding the stream open.
        let frame = tokio::time::timeout(Duration::from_secs(3), body.frame())
            .await
            .expect("event was buffered, not flushed")
            .unwrap()
            .unwrap();
        assert_eq!(frame.into_data().unwrap(), Bytes::from(event));
    }
    drop(tx);
    assert!(tokio::time::timeout(Duration::from_secs(3), body.frame())
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn client_abort_reaches_node() {
    let (up, up_addr) = start_upstream().await;
    let front = start_front(up_addr, &dist_dir("abort"), false).await;
    let (closed_tx, closed_rx) = oneshot::channel();
    *up.closed.lock().unwrap() = Some(closed_tx);
    let (res, c) = call(front, "POST", "/api/stream", &[], b"{}").await;
    let mut body = res.into_body();
    let mut tx = up.stream.lock().unwrap().take().unwrap();
    tx.send_data(Bytes::from_static(b"data: 1\n\n"))
        .await
        .unwrap();
    let _ = body.frame().await;
    // The browser goes away mid-stream.
    drop(body);
    drop(c);
    let up2 = Arc::clone(&up);
    let (done_tx, mut done_rx) = mpsc::channel::<()>(1);
    tokio::spawn(async move {
        // Node keeps writing; once the front has closed its socket a write fails.
        for _ in 0..200 {
            if tx
                .send_data(Bytes::from_static(b"data: more\n\n"))
                .await
                .is_err()
            {
                if let Some(s) = up2.closed.lock().unwrap().take() {
                    let _ = s.send(());
                }
                let _ = done_tx.send(()).await;
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    tokio::time::timeout(Duration::from_secs(5), closed_rx)
        .await
        .expect("Node never saw the client leave")
        .unwrap();
    assert!(done_rx.recv().await.is_some());
}

#[tokio::test]
async fn headers_cookies_and_forwarded_for() {
    let (_up, up_addr) = start_upstream().await;
    let dist = dist_dir("headers");
    for trust in [false, true] {
        let front = start_front(up_addr, &dist, trust).await;
        let (res, _c) = call(
            front,
            "POST",
            // A route Node answers (POST /api/projects is the front's since #2191 round 2, a project's
            // config since round 9; a browser task's start stays).
            "/api/projects/p1/browser?x=1",
            &[
                ("x-forwarded-for", "6.6.6.6"),
                ("x-noevia-client-ip", "7.7.7.7"),
                ("cookie", "cowork_session=s1"),
                ("x-csrf-token", "t1"),
                ("origin", "http://front.test"),
                ("connection", "keep-alive, x-private"),
                ("x-private", "hop"),
            ],
            b"{\"u\":1}",
        )
        .await;
        let cookies: Vec<_> = res
            .headers()
            .get_all("set-cookie")
            .iter()
            .map(|v| v.to_str().unwrap().to_string())
            .collect();
        assert_eq!(cookies, vec!["a=1; Path=/; HttpOnly", "b=2; Path=/"]);
        assert!(res.headers().get("x-hop").is_none());
        let echo: serde_json::Value = serde_json::from_str(&text(res).await).unwrap();
        assert_eq!(echo["path"], "/api/projects/p1/browser");
        assert_eq!(echo["bodyLen"], 7);
        let h = &echo["headers"];
        assert_eq!(h["host"][0], "front.test");
        assert_eq!(h["cookie"][0], "cowork_session=s1");
        assert_eq!(h["x-csrf-token"][0], "t1");
        assert_eq!(h["origin"][0], "http://front.test");
        assert!(h.get("x-private").is_none());
        if trust {
            // The client's own entry is the rightmost one the front received: that is what
            // Node would have used facing the client; the front sends exactly it.
            assert_eq!(h["x-forwarded-for"], serde_json::json!(["6.6.6.6"]));
        } else {
            assert!(h.get("x-forwarded-for").is_none(), "{h}");
        }
        // #1245: the front's own answer for the client address, whatever the client sent under
        // that name (the test client is the loopback peer).
        let want = if trust { "6.6.6.6" } else { "127.0.0.1" };
        assert_eq!(h["x-noevia-client-ip"], serde_json::json!([want]), "{h}");
    }
    // With TRUST_PROXY, a spoofed prefix never survives: only the rightmost entry is sent.
    let front = start_front(up_addr, &dist, true).await;
    // A GET Node still answers (Settings → Inference machines, used here before, is native now).
    let (res, _c) = call(
        front,
        "GET",
        "/api/model-manager",
        &[("x-forwarded-for", "1.1.1.1, 203.0.113.7")],
        b"",
    )
    .await;
    let echo: serde_json::Value = serde_json::from_str(&text(res).await).unwrap();
    assert_eq!(
        echo["headers"]["x-forwarded-for"],
        serde_json::json!(["203.0.113.7"])
    );
    let (res, _c) = call(front, "GET", "/api/model-manager", &[], b"").await;
    let echo: serde_json::Value = serde_json::from_str(&text(res).await).unwrap();
    assert_eq!(
        echo["headers"]["x-forwarded-for"],
        serde_json::json!(["127.0.0.1"])
    );
}

#[tokio::test]
async fn request_body_cap() {
    // POST /api/chat is the front's relay since chat port S5 (its cap is Core's 413; tests/chat_turn.rs):
    // any other Node route shows the proxy's default cap.
    check_request_body_cap(
        "default-cap",
        "/api/models/pull",
        "/api/import",
        noevia_server::legacy_proxy::BODY_CAP,
    )
    .await;
}

async fn check_request_body_cap(tag: &str, route: &str, accepted_route: &str, cap: u64) {
    let (up, up_addr) = start_upstream().await;
    let front = start_front(up_addr, &dist_dir(tag), false).await;
    // Declared too large: refused without touching Node.
    let (res, _c) = call(
        front,
        "POST",
        route,
        &[("content-length", &(cap + 1).to_string())],
        &[],
    )
    .await;
    assert_eq!(res.status(), 413);
    assert_eq!(res.headers()["x-noevia-api"], "1");
    assert_eq!(text(res).await, r#"{"error":"Request exceeds size limit"}"#);
    assert!(up.hits.lock().unwrap().is_empty());
    // Streamed (chunked) past the cap: cut.
    let mut c = client(front).await;
    let (mut tx, body) =
        http_body_util::channel::Channel::<Bytes, std::convert::Infallible>::new(4);
    let req = Request::post(route)
        .header("host", "front.test")
        .body(body.boxed())
        .unwrap();
    let pending = tokio::spawn(async move { c.send.send_request(req).await.map(|r| r.status()) });
    let chunk = Bytes::from(vec![b'a'; 1024 * 1024]);
    for _ in 0..(cap / (1024 * 1024) + 2) {
        if tx.send_data(chunk.clone()).await.is_err() {
            break;
        }
    }
    drop(tx);
    let status = tokio::time::timeout(Duration::from_secs(20), pending)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status.unwrap(), hyper::StatusCode::PAYLOAD_TOO_LARGE);
    // Exactly the cap passes.
    let (res, _c) = call(
        front,
        "POST",
        accepted_route,
        &[],
        &vec![b'b'; cap as usize],
    )
    .await;
    assert_eq!(res.status(), 200);
    let echo: serde_json::Value = serde_json::from_str(&text(res).await).unwrap();
    assert_eq!(echo["bodyLen"], cap);
}

#[tokio::test]
async fn node_down_is_a_502_and_ready_is_a_503() {
    // Reserve a port without listening. Dropping a temporary listener lets the front
    // or a concurrent fixture reuse this address, making the dead backend live.
    let reserved = TcpSocket::new_v4().unwrap();
    reserved.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let free = reserved.local_addr().unwrap();
    assert_eq!(
        TcpListener::bind(free).await.unwrap_err().kind(),
        std::io::ErrorKind::AddrInUse
    );
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(free))
            .await
            .expect("the reserved, unlistened backend must refuse promptly")
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::ConnectionRefused
    );
    let dist = dist_dir("down");
    std::fs::remove_file(dist.join("version.json")).unwrap();
    let front = start_front(free, &dist, false).await;
    let (res, _c) = call(front, "GET", "/api/model-manager", &[], b"").await;
    assert_eq!(res.status(), 502);
    let (res, _c) = call(front, "GET", "/api/ready", &[], b"").await;
    assert_eq!(res.status(), 503);
    assert_eq!(res.headers()["x-noevia-api"], "1");
    assert_eq!(text(res).await, r#"{"ready":false,"version":"unknown"}"#);
    // The bundle is still served.
    let (res, _c) = call(front, "GET", "/c/x", &[], b"").await;
    assert_eq!(res.status(), 200);
    drop(reserved);
}

#[tokio::test]
async fn ready_reports_node_readiness_and_the_served_version() {
    let (_up, up_addr) = start_upstream().await;
    let dist = dist_dir("ready");
    let front = start_front(up_addr, &dist, false).await;
    let (res, _c) = call(front, "GET", "/api/ready", &[], b"").await;
    let h = res.headers().clone();
    assert_eq!(text(res).await, r#"{"ready":true,"version":"rel-1"}"#);
    for (k, v) in [
        ("content-type", "application/json"),
        ("cache-control", "no-store"),
        ("x-noevia-api", "1"),
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "same-origin"),
        ("x-frame-options", "DENY"),
        ("content-security-policy", noevia_server::reply::CSP),
        ("strict-transport-security", noevia_server::reply::HSTS),
        (
            "permissions-policy",
            noevia_server::reply::PERMISSIONS_POLICY,
        ),
    ] {
        assert_eq!(h[k], v, "{k}");
    }
    std::fs::remove_file(dist.join("version.json")).unwrap();
    let front = start_front(up_addr, &dist, false).await;
    let (res, _c) = call(front, "GET", "/api/ready", &[], b"").await;
    assert_eq!(text(res).await, r#"{"ready":true,"version":"node-v1"}"#);
}

#[tokio::test]
async fn static_bundle_like_static_files_cjs() {
    let (up, up_addr) = start_upstream().await;
    let dist = dist_dir("static");
    let front = start_front(up_addr, &dist, false).await;

    let (res, _c) = call(
        front,
        "GET",
        "/assets/app-abc123.js",
        &[("accept-encoding", "gzip, br")],
        b"",
    )
    .await;
    assert_eq!(res.status(), 200);
    let h = res.headers().clone();
    assert_eq!(h["cache-control"], "public, max-age=31536000, immutable");
    assert_eq!(h["content-type"], "text/javascript; charset=utf-8");
    assert_eq!(h["content-encoding"], "br");
    assert_eq!(h["vary"], "Accept-Encoding");
    assert_eq!(h["x-frame-options"], "DENY");
    assert!(h.get("x-noevia-api").is_none());
    let etag = h["etag"].to_str().unwrap().to_string();
    assert!(etag.ends_with("-br\"") && etag.len() == 27 + 5, "{etag}");
    let br = res.into_body().collect().await.unwrap().to_bytes();
    let mut plain = Vec::new();
    brotli::BrotliDecompress(&mut &br[..], &mut plain).unwrap();
    assert_eq!(plain, "console.log(1);".repeat(200).into_bytes());

    // Revalidation, including a weak tag and a list.
    let (res, _c) = call(
        front,
        "GET",
        "/assets/app-abc123.js",
        &[
            ("accept-encoding", "br"),
            ("if-none-match", &format!("\"zz\", W/{etag}")),
        ],
        b"",
    )
    .await;
    assert_eq!(res.status(), 304);
    assert_eq!(res.headers()["etag"], etag.as_str());

    let (res, _c) = call(
        front,
        "GET",
        "/assets/app-abc123.js",
        &[("accept-encoding", "br;q=0, gzip")],
        b"",
    )
    .await;
    assert_eq!(res.headers()["content-encoding"], "gzip");
    let gz = res.into_body().collect().await.unwrap().to_bytes();
    let mut plain = String::new();
    std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(&gz[..]), &mut plain).unwrap();
    assert_eq!(plain, "console.log(1);".repeat(200));

    let (res, _c) = call(front, "GET", "/theme.js", &[("accept-encoding", "br")], b"").await;
    assert_eq!(res.headers()["cache-control"], "no-cache");
    assert!(res.headers().get("content-encoding").is_none());
    assert!(res.headers().get("vary").is_none());
    assert_eq!(text(res).await, "t()");

    let (res, _c) = call(front, "GET", "/version.json", &[], b"").await;
    assert_eq!(res.headers()["cache-control"], "no-store");
    assert_eq!(res.headers()["content-type"], "application/json");

    let (res, _c) = call(front, "GET", "/logo.png", &[], b"").await;
    assert_eq!(res.headers()["content-type"], "image/png");

    // The shell, for / and for a client place, never cached.
    for p in ["/", "/c/abc", "/settings/models", "/p/x/chats"] {
        let (res, _c) = call(front, "GET", p, &[], b"").await;
        assert_eq!(res.status(), 200, "{p}");
        assert_eq!(res.headers()["cache-control"], "no-store", "{p}");
        assert_eq!(res.headers()["content-type"], "text/html; charset=utf-8");
        assert!(text(res).await.starts_with("<!doctype html>"));
    }
    let (res, _c) = call(front, "HEAD", "/", &[], b"").await;
    assert_eq!(res.status(), 200);
    assert!(res.headers().get("content-length").is_some());
    assert!(res
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .is_empty());

    // Not a file, not a place: JSON 404 (with the security headers, without X-Noevia-API).
    for p in ["/nope", "/assets/missing.js", "/assets/", "/index.html/"] {
        let (res, _c) = call(front, "GET", p, &[], b"").await;
        assert_eq!(res.status(), 404, "{p}");
        assert_eq!(res.headers()["cache-control"], "no-store");
        assert_eq!(
            res.headers()["content-security-policy"],
            noevia_server::reply::CSP
        );
        assert_eq!(text(res).await, r#"{"error":"not found"}"#);
    }
    assert!(up.hits.lock().unwrap().is_empty());

    // #1469: a browser navigation to an unknown page gets the shell with a 404 (never a 304), so
    // the app shows its own not-found page. Sec-Fetch-Dest decides where it is sent; otherwise
    // an Accept naming text/html. Protocol paths and a script's fetch keep the JSON 404.
    let (shell, _c) = call(front, "GET", "/", &[], b"").await;
    let etag = shell.headers()["etag"].to_str().unwrap().to_string();
    for (p, hdrs) in [
        ("/nope", vec![("sec-fetch-dest", "document")]),
        (
            "/nope/deeper",
            vec![("accept", "text/html,application/xhtml+xml")],
        ),
        (
            "/index.html/",
            vec![
                ("sec-fetch-dest", "document"),
                ("if-none-match", etag.as_str()),
            ],
        ),
        (
            "/settings/Models",
            vec![("sec-fetch-dest", ""), ("accept", "text/html")],
        ),
    ] {
        let (res, _c) = call(front, "GET", p, &hdrs, b"").await;
        assert_eq!(res.status(), 404, "{p}");
        assert_eq!(res.headers()["cache-control"], "no-store", "{p}");
        assert_eq!(
            res.headers()["content-type"],
            "text/html; charset=utf-8",
            "{p}"
        );
        assert!(text(res).await.starts_with("<!doctype html>"), "{p}");
    }
    let (res, _c) = call(
        front,
        "HEAD",
        "/nope",
        &[("sec-fetch-dest", "document")],
        b"",
    )
    .await;
    assert_eq!(res.status(), 404);
    assert!(res
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .is_empty());
    for (p, hdrs) in [
        (
            "/nope",
            vec![("sec-fetch-dest", "empty"), ("accept", "text/html")],
        ),
        ("/nope", vec![("accept", "application/json")]),
        ("/assets/missing.js", vec![("sec-fetch-dest", "document")]),
        ("/assets/missing.js", vec![("accept", "text/html")]),
    ] {
        let (res, _c) = call(front, "GET", p, &hdrs, b"").await;
        assert_eq!(res.status(), 404, "{p} {hdrs:?}");
        assert_eq!(text(res).await, r#"{"error":"not found"}"#, "{p} {hdrs:?}");
    }
    assert!(up.hits.lock().unwrap().is_empty());

    // sbstndalton/noevia#2190: the public pages are the front's, byte for byte Node's.
    for p in ["/about", "/privacy"] {
        let (res, _c) = call(front, "GET", p, &[], b"").await;
        assert!(res.headers().get("x-upstream").is_none(), "{p}");
        assert_eq!(res.headers()["content-type"], "text/html; charset=utf-8");
        assert_eq!(res.headers()["cache-control"], "public, max-age=300");
        assert_eq!(res.headers()["x-frame-options"], "DENY");
        assert!(res.headers().get("x-noevia-api").is_none());
        assert!(text(res).await.starts_with("<!doctype html>"));
        let (res, _c) = call(front, "POST", p, &[], b"").await;
        assert!(
            res.headers().get("x-upstream").is_some(),
            "POST {p} stays Node's"
        );
    }
    // Anything Node's URL parsing might read differently goes to Node.
    for p in ["/about/", "/a/%2e%2e/index.html", "/a//b"] {
        let (res, _c) = call(front, "GET", p, &[], b"").await;
        assert!(res.headers().get("x-upstream").is_some(), "{p}");
    }
    // Related origins are now a Rust-owned GET; without Node's database they fail closed
    // here, never fall through to its old callback.
    let (res, _c) = call(front, "GET", "/.well-known/webauthn", &[], b"").await;
    assert_eq!(res.status(), 503);
    assert!(res.headers().get("x-upstream").is_none());
    let (res, _c) = call(front, "HEAD", "/.well-known/webauthn", &[], b"").await;
    assert!(res.headers().get("x-upstream").is_some());

    // A changed file is picked up (cache keyed on mtime and size).
    std::fs::write(dist.join("theme.js"), "t2()").unwrap();
    let (res, _c) = call(front, "GET", "/theme.js", &[], b"").await;
    assert_eq!(text(res).await, "t2()");
}

#[tokio::test]
async fn missing_bundle_is_a_read_error_like_node() {
    let (_up, up_addr) = start_upstream().await;
    let dist =
        std::env::temp_dir().join(format!("noevia-server-front-none-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dist);
    let front = start_front(up_addr, &dist, false).await;
    let (res, _c) = call(front, "GET", "/c/x", &[], b"").await;
    assert_eq!(res.status(), 500);
    assert_eq!(text(res).await, r#"{"error":"read error"}"#);
    let (res, _c) = call(front, "GET", "/nope", &[], b"").await;
    assert_eq!(res.status(), 404);
    // #1469 with no shell to send: the JSON 404, as Node falls through.
    let (res, _c) = call(
        front,
        "GET",
        "/nope",
        &[("sec-fetch-dest", "document")],
        b"",
    )
    .await;
    assert_eq!(res.status(), 404);
    assert_eq!(text(res).await, r#"{"error":"not found"}"#);
}

/// A raw HTTP/1.1 exchange: the bytes the front sent back before closing (or `None` if it
/// kept the connection open past `within`).
async fn raw(addr: SocketAddr, send: &[u8], within: Duration) -> Option<Vec<u8>> {
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(send).await.unwrap();
    let mut out = Vec::new();
    tokio::time::timeout(within, async {
        let mut buf = [0u8; 4096];
        loop {
            match s.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(n) => out.extend_from_slice(&buf[..n]),
            }
        }
    })
    .await
    .ok()
    .map(|()| out)
}

fn status_of(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .lines()
        .next()
        .unwrap_or_default()
        .to_string()
}

#[tokio::test]
async fn code_network_requests_get_a_bare_403_before_any_dispatch() {
    let (up, up_addr) = start_upstream().await;
    let dist = dist_dir("codenet");
    let front = start_front_with(
        up_addr,
        &dist,
        &[("COWORK_CODE_NET_ADDR", "127.0.0.2")],
        Limits::default(),
        "0.0.0.0",
    )
    .await;
    let port = front.port();
    let lo1 = SocketAddr::from(([127, 0, 0, 1], port));
    let lo2 = SocketAddr::from(([127, 0, 0, 2], port));

    // Not the guarded address: proxied, static and ready as usual.
    let (res, _c) = call(lo1, "GET", "/api/whoami", &[], b"").await;
    assert_eq!(res.headers().get("x-upstream").unwrap(), "1");
    let (res, _c) = call(lo1, "GET", "/", &[], b"").await;
    assert_eq!(res.status(), 200);
    assert_eq!(up.hits.lock().unwrap().as_slice(), ["GET /api/whoami"]);

    // The same refusal where 127.0.0.1 itself is the guarded address (runs on every OS).
    let guarded_lo1 = start_front_with(
        up_addr,
        &dist,
        &[("COWORK_CODE_NET_ADDR", "127.0.0.1")],
        Limits::default(),
        "127.0.0.1",
    )
    .await;
    let (res, _c) = call(guarded_lo1, "GET", "/api/whoami", &[], b"").await;
    assert_eq!(res.status(), 403);
    assert_eq!(up.hits.lock().unwrap().as_slice(), ["GET /api/whoami"]);

    // 127.0.0.2 needs the whole of 127/8 on loopback (Linux, CI); macOS only has 127.0.0.1.
    let reachable = matches!(
        tokio::time::timeout(Duration::from_secs(2), TcpStream::connect(lo2)).await,
        Ok(Ok(_))
    );
    if !reachable {
        #[cfg(target_os = "linux")]
        panic!("127.0.0.2 should be reachable on Linux");
        #[cfg(not(target_os = "linux"))]
        return;
    }
    for (method, path) in [
        ("GET", "/api/whoami"),
        ("POST", "/api/chat"),
        ("GET", "/"),
        ("GET", "/assets/app-abc123.js"),
        ("GET", "/api/ready"),
    ] {
        let (res, _c) = call(lo2, method, path, &[], b"").await;
        assert_eq!(res.status(), 403, "{method} {path}");
        let h = res.headers();
        assert_eq!(h.get("content-length").unwrap(), "0");
        assert_eq!(h.get("cache-control").unwrap(), "no-store");
        assert!(h.get("x-upstream").is_none() && h.get("content-security-policy").is_none());
        assert_eq!(text(res).await, "", "{method} {path}");
    }
    // Nothing reached Node, not even the readiness probe's caller.
    assert_eq!(up.hits.lock().unwrap().as_slice(), ["GET /api/whoami"]);
}

#[test]
fn a_malformed_code_net_spec_stops_startup() {
    for bad in ["bad_host", "fe80::1%eth0", "caf\u{e9}"] {
        let env: HashMap<&str, String> = [
            (
                "NOEVIA_LEGACY_UPSTREAM",
                "http://127.0.0.1:9021".to_string(),
            ),
            ("COWORK_CODE_NET_ADDR", bad.to_string()),
            ("UI_DATA_DIR", "/data".to_string()),
        ]
        .into_iter()
        .collect();
        assert!(
            Config::from_lookup(|k| env.get(k).cloned()).is_err(),
            "{bad}"
        );
    }
}

#[tokio::test]
async fn a_half_sent_request_is_closed_within_the_header_bound() {
    let (up, up_addr) = start_upstream().await;
    let limits = Limits {
        header_read: Duration::from_millis(500),
        keep_alive_idle: Duration::from_secs(60),
        max_connections: 16,
    };
    let front = start_front_with(up_addr, &dist_dir("slow"), &[], limits, "127.0.0.1").await;
    // A request line and part of the headers, then nothing.
    let t = std::time::Instant::now();
    let got = raw(
        front,
        b"GET /api/whoami HTTP/1.1\r\nHost: front.test\r\nX-Half",
        Duration::from_secs(5),
    )
    .await;
    assert!(got.is_some(), "a half-sent request was kept open");
    assert!(t.elapsed() < Duration::from_secs(3));

    // Trickling bytes does not extend the bound (slowloris).
    let mut s = TcpStream::connect(front).await.unwrap();
    let t = std::time::Instant::now();
    s.write_all(b"GET / HTTP/1.1\r\n").await.unwrap();
    let closed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if s.write_all(b"X-A: b\r\n").await.is_err() {
                return;
            }
            let mut buf = [0u8; 64];
            if let Ok(Ok(0)) =
                tokio::time::timeout(Duration::from_millis(100), s.read(&mut buf)).await
            {
                return;
            }
        }
    })
    .await;
    assert!(closed.is_ok(), "a trickled request was kept open");
    assert!(t.elapsed() < Duration::from_secs(3));
    assert!(up.hits.lock().unwrap().is_empty());
}

#[tokio::test]
async fn idle_keep_alive_closes_but_a_live_stream_does_not() {
    let (up, up_addr) = start_upstream().await;
    let limits = Limits {
        header_read: Duration::from_secs(30),
        keep_alive_idle: Duration::from_millis(400),
        max_connections: 16,
    };
    let front = start_front_with(up_addr, &dist_dir("idle"), &[], limits, "127.0.0.1").await;
    // One full request, then idle: answered, then closed after the idle bound.
    let t = std::time::Instant::now();
    let got = raw(
        front,
        b"GET /api/whoami HTTP/1.1\r\nHost: front.test\r\n\r\n",
        Duration::from_secs(5),
    )
    .await
    .expect("idle keep-alive connection was kept open");
    assert!(
        status_of(&got).starts_with("HTTP/1.1 200"),
        "{}",
        status_of(&got)
    );
    assert!(t.elapsed() < Duration::from_secs(3));

    // An SSE response that is quiet for longer than the idle bound stays open.
    let (res, _c) = call(front, "GET", "/api/stream", &[], b"").await;
    let mut body = res.into_body();
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let tx = up.stream.lock().unwrap().take();
    let mut tx = tx.expect("stream started");
    tx.send_data(Bytes::from_static(b"data: late\n\n"))
        .await
        .unwrap();
    let frame = tokio::time::timeout(Duration::from_secs(2), body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        frame.into_data().unwrap(),
        Bytes::from_static(b"data: late\n\n")
    );
}

#[tokio::test]
async fn connections_past_the_cap_wait_for_a_free_slot() {
    let (_up, up_addr) = start_upstream().await;
    let limits = Limits {
        header_read: Duration::from_secs(30),
        keep_alive_idle: Duration::from_secs(60),
        max_connections: 1,
    };
    let front = start_front_with(up_addr, &dist_dir("cap1"), &[], limits, "127.0.0.1").await;
    let first = client(front).await;
    // The second connection is accepted by the kernel but not served while the first is open.
    let second = raw(
        front,
        b"GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        Duration::from_millis(500),
    )
    .await;
    assert!(second.is_none(), "served past the cap");
    drop(first);
    let third = raw(
        front,
        b"GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert!(status_of(&third).starts_with("HTTP/1.1 200"));
}

/// Platform (council p17): with NOEVIA_RUST_STATIC_RESIDUAL=1 a bundle request whose raw path is
/// not canonical is answered at Node's WHATWG pathname, as core index.cjs's last mount
/// (spa-routes.cjs `serveStatic(req, res, p)`) answers it; unset or any other value, Node's.
#[tokio::test]
async fn non_canonical_bundle_paths_are_served_at_nodes_pathname_when_switched_on() {
    let (up, up_addr) = start_upstream().await;
    let dist = dist_dir("static-residual");
    let on = start_front_with(
        up_addr,
        &dist,
        &[("NOEVIA_RUST_STATIC_RESIDUAL", "1")],
        Limits::default(),
        "127.0.0.1",
    )
    .await;

    // The shell, at its own name or a client place, never cached.
    for p in [
        "/assets/../index.html",
        "/a/%2e%2E/index.html",
        "/c/./abc",
        "/c/x/../abc",
        "/settings/x/%2E%2e/models",
        "/x/..",
        "/x/../",
        "/.//index.html",
    ] {
        let (res, _c) = call(on, "GET", p, &[], b"").await;
        assert!(res.headers().get("x-upstream").is_none(), "{p}");
        assert_eq!(res.status(), 200, "{p}");
        assert_eq!(res.headers()["cache-control"], "no-store", "{p}");
        assert_eq!(res.headers()["content-type"], "text/html; charset=utf-8");
        assert_eq!(res.headers()["x-frame-options"], "DENY", "{p}");
        assert!(res.headers().get("x-noevia-api").is_none(), "{p}");
        assert!(text(res).await.starts_with("<!doctype html>"), "{p}");
    }
    // A hashed file by its URL path, repeated slashes collapsed as path.normalize does.
    for p in [
        "/x/../assets/app-abc123.js",
        "/assets//app-abc123.js",
        "/assets/./app-abc123.js",
    ] {
        let (res, _c) = call(on, "GET", p, &[("accept-encoding", "gzip")], b"").await;
        assert_eq!(res.status(), 200, "{p}");
        assert_eq!(
            res.headers()["cache-control"],
            "public, max-age=31536000, immutable",
            "{p}"
        );
        assert_eq!(res.headers()["content-encoding"], "gzip", "{p}");
        let gz = res.into_body().collect().await.unwrap().to_bytes();
        let mut plain = String::new();
        std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(&gz[..]), &mut plain)
            .unwrap();
        assert_eq!(plain, "console.log(1);".repeat(200), "{p}");
    }
    for p in ["/x/../version.json", "/.//version.json"] {
        // The second is fixed on purpose against Node (no-cache there): static_residual.rs.
        let (res, _c) = call(on, "GET", p, &[], b"").await;
        assert_eq!(res.headers()["cache-control"], "no-store", "{p}");
        assert_eq!(text(res).await, r#"{"version":"rel-1","web":"w"}"#, "{p}");
    }
    // A `//assets/` pathname is not hashed by its URL path: no-cache, as in Node.
    let (res, _c) = call(on, "GET", "/x/..//assets/app-abc123.js", &[], b"").await;
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["cache-control"], "no-cache");
    let (res, _c) = call(on, "HEAD", "/x/../theme.js", &[], b"").await;
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["cache-control"], "no-cache");
    assert!(res
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .is_empty());
    // The ETag is the canonical path's, so a revalidation is a 304 either way.
    let (res, _c) = call(on, "GET", "/theme.js", &[], b"").await;
    let etag = res.headers()["etag"].to_str().unwrap().to_string();
    let (res, _c) = call(
        on,
        "GET",
        "/y/../theme.js",
        &[("if-none-match", etag.as_str())],
        b"",
    )
    .await;
    assert_eq!(res.status(), 304);

    // Not a file, not a place: Node's JSON 404, or the shell with a 404 for a navigation (#1469).
    for p in [
        "/a//b",
        "/c//abc",
        "/x/../nope",
        "/x/../assets/missing.js",
        "/.//",
    ] {
        let (res, _c) = call(on, "GET", p, &[], b"").await;
        assert!(res.headers().get("x-upstream").is_none(), "{p}");
        assert_eq!(res.status(), 404, "{p}");
        assert_eq!(text(res).await, r#"{"error":"not found"}"#, "{p}");
    }
    let (res, _c) = call(on, "GET", "/a//b", &[("sec-fetch-dest", "document")], b"").await;
    assert_eq!(res.status(), 404);
    assert!(text(res).await.starts_with("<!doctype html>"));
    let (res, _c) = call(
        on,
        "GET",
        "/x/../assets/missing.js",
        &[("sec-fetch-dest", "document")],
        b"",
    )
    .await;
    assert_eq!(text(res).await, r#"{"error":"not found"}"#);
    assert!(up.hits.lock().unwrap().is_empty());

    // Every other owner keeps its requests: /api/ pathnames, the routes file's pages, other
    // methods. These reach Node (the pages' own handlers are not this module's).
    for (method, p) in [
        ("GET", "/x/../api/nothing-here"),
        ("GET", "/api/../api/nothing-here"),
        ("GET", "/x/../api"),
        ("POST", "/assets/../index.html"),
        ("PUT", "/x/../c/abc"),
        ("DELETE", "/a//b"),
        ("HEAD", "/x/../.well-known/webauthn"),
    ] {
        let (res, _c) = call(on, method, p, &[], b"").await;
        assert!(
            res.headers().get("x-upstream").is_some(),
            "{method} {p} stays Node's"
        );
    }

    // Off (unset, or any value but `1`): every one of those paths is Node's, as before.
    for extra in [&[][..], &[("NOEVIA_RUST_STATIC_RESIDUAL", "true")][..]] {
        let off = start_front_with(up_addr, &dist, extra, Limits::default(), "127.0.0.1").await;
        for p in [
            "/assets/../index.html",
            "/x/../assets/app-abc123.js",
            "/assets//app-abc123.js",
            "/c/./abc",
            "/a//b",
        ] {
            let (res, _c) = call(off, "GET", p, &[], b"").await;
            assert!(res.headers().get("x-upstream").is_some(), "{p} {extra:?}");
        }
        // The canonical bundle is the front's either way.
        let (res, _c) = call(off, "GET", "/c/abc", &[], b"").await;
        assert!(res.headers().get("x-upstream").is_none());
    }
}
