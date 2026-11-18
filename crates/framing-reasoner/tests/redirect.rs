//! D5 (sbstndalton/noevia#3036): the native completion refuses redirects. Driven through a real
//! loopback HTTP transport with redirects refused: origin A answers 302 to a second loopback
//! origin B, and B must see no connection at all, so neither the provider authorization header
//! nor the request body reaches it. Synthetic QA data only.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use framing_reasoner::*;
use js_json::JValue;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const QA_AUTH: &str = "Bearer qa-redirect-token";

/// A test-only transport over a real HTTP client that does not follow redirects.
struct Loopback {
    base: String,
    client: reqwest::Client,
}

struct HttpBody(Option<reqwest::Response>);

impl Body for HttpBody {
    async fn read(&mut self) -> Result<Option<Vec<u8>>, TransportError> {
        let Some(r) = self.0.as_mut() else {
            return Ok(None);
        };
        r.chunk()
            .await
            .map(|c| c.map(|b| b.to_vec()))
            .map_err(|e| TransportError {
                detail: e.to_string(),
            })
    }
    fn cancel(&mut self) {
        self.0 = None;
    }
}

impl CompletionDeps for Loopback {
    type Body = HttpBody;
    fn provider(&self) -> JValue {
        JValue::obj([("baseUrl", self.base.as_str().into())])
    }
    fn headers(&self, _: &JValue, mut base: Vec<(String, String)>) -> Vec<(String, String)> {
        base.push(("Authorization".into(), QA_AUTH.into()));
        base
    }
    async fn fetch(
        &self,
        req: Request,
        _cancel: Cancel,
    ) -> Result<Response<HttpBody>, TransportError> {
        let mut b = self.client.post(&req.url);
        for (k, v) in &req.headers {
            b = b.header(k, v);
        }
        if let Some(body) = req.body {
            b = b.body(body);
        }
        let r = b.send().await.map_err(|e| TransportError {
            detail: e.to_string(),
        })?;
        Ok(Response {
            status: r.status().as_u16(),
            body: HttpBody(Some(r)),
        })
    }
}

/// Reads one request (head and its `Content-Length` body) as text.
async fn read_request(sock: &mut tokio::net::TcpStream) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = sock.read(&mut chunk).await.unwrap();
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        let text = String::from_utf8_lossy(&buf).into_owned();
        if let Some(end) = text.find("\r\n\r\n") {
            let len = text[..end]
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            if buf.len() >= end + 4 + len {
                break;
            }
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

#[tokio::test]
async fn redirect_is_refused_and_the_second_origin_sees_nothing() {
    // Origin B: counts every connection it accepts (any request would need one).
    let b = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let b_addr = b.local_addr().unwrap();
    let b_hits = Arc::new(AtomicUsize::new(0));
    let hits = b_hits.clone();
    let b_task = tokio::spawn(async move {
        loop {
            let (mut sock, _) = b.accept().await.unwrap();
            hits.fetch_add(1, Ordering::SeqCst);
            let _ = read_request(&mut sock).await;
            let reply = "{\"choices\":[{\"message\":{\"content\":\"qa-followed\"}}]}";
            let _ = sock
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                        reply.len()
                    )
                    .as_bytes(),
                )
                .await;
        }
    });

    // Origin A: records the request and answers 302 to B.
    let a = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a_addr = a.local_addr().unwrap();
    let a_seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = a_seen.clone();
    let a_task = tokio::spawn(async move {
        loop {
            let (mut sock, _) = a.accept().await.unwrap();
            let req = read_request(&mut sock).await;
            seen.lock().unwrap().push(req);
            let _ = sock
                .write_all(
                    format!(
                        "HTTP/1.1 302 Found\r\nLocation: http://{b_addr}/v1/chat/completions\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                    .as_bytes(),
                )
                .await;
        }
    });

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let engine = EngineCompletion::new(Loopback {
        base: format!("http://{a_addr}"),
        client,
    });
    let messages = JValue::Arr(vec![JValue::obj([
        ("role", "user".into()),
        ("content", "qa-redirect-message".into()),
    ])]);
    let out = engine
        .complete(
            "qa-r",
            &messages,
            &JValue::obj([("type", "object".into())]),
            &Cancel::new(),
            Some(Duration::from_secs(30)),
        )
        .await;

    assert_eq!(out, Err(CompletionError::Status(302)));
    // A got exactly the one POST, carrying the authorization header and the body ...
    let a_reqs = a_seen.lock().unwrap().clone();
    assert_eq!(a_reqs.len(), 1);
    let lower = a_reqs[0].to_ascii_lowercase();
    assert!(lower.starts_with("post /v1/chat/completions "));
    assert!(lower.contains(&format!("authorization: {}", QA_AUTH.to_ascii_lowercase())));
    assert!(a_reqs[0].contains("qa-redirect-message"));
    // ... and B received no connection at all: nothing was followed.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(b_hits.load(Ordering::SeqCst), 0);
    a_task.abort();
    b_task.abort();
}
