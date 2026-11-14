//! Platform (council p17): the front with NOEVIA_RUST_STATIC_RESIDUAL=1 against core's own
//! answers for non-canonical bundle targets, recorded by tools/static-residual/record.cjs (core
//! spa-routes.cjs serveStatic at `new URL(target).pathname`, over static-files.cjs) into
//! tests/fixtures/static-residual-node.v1.json. Compared per answer: status, Content-Type,
//! Cache-Control, ETag, Content-Encoding, Vary and the decoded body (not for HEAD, whose body
//! never reaches the wire). Compressed bytes are not compared: two brotli encoders may differ.
//!
//! Without the fixture the test says so and passes; STATIC_RESIDUAL_ORACLE_REQUIRED=1 (CI, the
//! builder) makes a missing fixture or an empty comparison a failure.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use noevia_server::config::Config;
use noevia_server::routes::Switches;
use noevia_server::serve::{serve, Limits};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::Path;
use tokio::net::{TcpListener, TcpStream};

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/static-residual-node.v1.json"
);

fn required() -> bool {
    std::env::var("STATIC_RESIDUAL_ORACLE_REQUIRED").as_deref() == Ok("1")
}

async fn front(dist: &Path) -> SocketAddr {
    // Nothing listens on the upstream: a request the front forwarded would answer 502 and differ
    // from every recorded answer.
    let gone = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = gone.local_addr().unwrap();
    drop(gone);
    let data = dist.join(".synthetic-ui-data");
    std::fs::create_dir_all(&data).unwrap();
    let env: HashMap<&str, String> = [
        ("NOEVIA_LEGACY_UPSTREAM", format!("http://{upstream}")),
        ("UI_PORT", "1".to_string()),
        ("NOEVIA_WEB_DIST", dist.display().to_string()),
        ("UI_DATA_DIR", data.display().to_string()),
        ("NOEVIA_RUST_STATIC_RESIDUAL", "1".to_string()),
    ]
    .into_iter()
    .collect();
    let config = Config::from_lookup(|k| env.get(k).cloned()).unwrap();
    let app = noevia_server::App::new(config);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(serve(listener, app, Limits::default(), std::future::pending()));
    addr
}

async fn ask(
    addr: SocketAddr,
    method: &str,
    target: &str,
    headers: &serde_json::Map<String, Value>,
) -> (u16, HashMap<String, String>, Vec<u8>) {
    let stream = TcpStream::connect(addr).await.unwrap();
    let (mut send, conn) =
        hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream))
            .await
            .unwrap();
    let conn = tokio::spawn(async move {
        let _ = conn.await;
    });
    let mut b = hyper::Request::builder()
        .method(method)
        .uri(target)
        .header("host", "front.test");
    for (k, v) in headers {
        b = b.header(k.as_str(), v.as_str().unwrap());
    }
    let res = send
        .send_request(b.body(Full::new(Bytes::new())).unwrap())
        .await
        .unwrap();
    let status = res.status().as_u16();
    let head: HashMap<String, String> = res
        .headers()
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_string()))
        .collect();
    let body = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    conn.abort();
    (status, head, body)
}

fn decoded(encoding: Option<&str>, body: Vec<u8>) -> Vec<u8> {
    match encoding {
        Some("br") => {
            let mut plain = Vec::new();
            brotli::BrotliDecompress(&mut &body[..], &mut plain).unwrap();
            plain
        }
        Some("gzip") => {
            let mut plain = Vec::new();
            std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(&body[..]), &mut plain)
                .unwrap();
            plain
        }
        _ => body,
    }
}

#[tokio::test]
async fn front_answers_non_canonical_bundle_targets_as_core_does() {
    let Ok(text) = std::fs::read_to_string(FIXTURE) else {
        assert!(
            !required(),
            "{FIXTURE} missing: record it with tools/static-residual/record.cjs"
        );
        eprintln!("static-residual oracle: no fixture recorded, nothing compared");
        return;
    };
    let fixture: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(fixture["version"], 1);
    let dist = tempfile::tempdir().unwrap();
    for (name, body) in fixture["files"].as_object().unwrap() {
        let file = dist.path().join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, body.as_str().unwrap()).unwrap();
    }
    let addr = front(dist.path()).await;
    let answers = fixture["answers"].as_array().unwrap();
    let mut compared = 0;
    for a in answers {
        let (method, target) = (a["method"].as_str().unwrap(), a["target"].as_str().unwrap());
        let headers = a["headers"].as_object().unwrap();
        let case = format!("{method} {target} {headers:?}");
        // Node's pathname is the front's, and every recorded target is one this module takes.
        let uri: axum::http::Uri = target.parse().unwrap();
        let pathname = noevia_server::identity::whatwg_pathname_of(&uri);
        assert_eq!(pathname.as_deref(), a["pathname"].as_str(), "{case}");
        assert_eq!(
            noevia_server::static_residual::bundle_path(
                method,
                uri.path(),
                pathname.as_deref(),
                Switches::default()
            )
            .as_deref(),
            a["pathname"].as_str(),
            "{case}"
        );
        let (status, head, body) = ask(addr, method, target, headers).await;
        assert_eq!(u64::from(status), a["status"].as_u64().unwrap(), "{case}");
        for name in [
            "content-type",
            "cache-control",
            "etag",
            "content-encoding",
            "vary",
        ] {
            // Fixed on purpose against Node (static_residual.rs): `//version.json` is no-store.
            let fixed = name == "cache-control"
                && a["pathname"] == "//version.json"
                && a["reply"][name] == "no-cache";
            let want = if fixed {
                Some("no-store")
            } else {
                a["reply"][name].as_str()
            };
            assert_eq!(head.get(name).map(String::as_str), want, "{case}: {name}");
        }
        if method != "HEAD" {
            let plain = decoded(head.get("content-encoding").map(String::as_str), body);
            let length = u64::try_from(plain.len()).unwrap();
            assert_eq!(length, a["bodyLength"].as_u64().unwrap(), "{case}");
            assert_eq!(
                hex(&Sha256::digest(&plain)),
                a["bodySha256"].as_str().unwrap(),
                "{case}"
            );
        }
        compared += 1;
    }
    assert!(compared > 0 || !required(), "no answer compared");
    eprintln!("static-residual oracle: {compared} answers compared");
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
