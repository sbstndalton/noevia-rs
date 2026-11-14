//! `startEngineRelayFromEnv`'s server (#1876): HTTP/1.1 on one address, the relay's handler behind
//! it, and the limits that keep slow or token-less connections from pinning it: the request head
//! within `headers_timeout`, the whole request body within `request_timeout`, at most
//! `max_connections` open (a connection over the limit is closed at once). Every JSON answer carries
//! `Content-Length` and `Cache-Control: no-store`; a relayed answer streams with the machine's
//! status and content type. A [`Reply::Cut`] (the lease closed) drops the connection without an
//! answer, and so does a cut in the middle of a relayed answer.
//!
//! As Node's `http.Server` with `SERVER_LIMITS` (noevia#2676 item 5):
//! - a request body that has not arrived whole within `request_timeout` is answered
//!   `408 Request Timeout` with `Connection: close`, and the connection is closed (Node's
//!   `ERR_HTTP_REQUEST_TIMEOUT` answer; it has no body, so no `Cache-Control` either);
//! - a connection kept alive closes once it has been idle for `keep_alive_timeout` after its last
//!   answer ended (Node's `keepAliveTimeout`): idle means no request in flight and no byte of a
//!   next request read since. A byte of a next request leaves the connection to the head timeout,
//!   as Node clears its keep-alive timer on data. Before its first request a connection has only
//!   the head timeout, as in Node;
//! - an answer on a connection that stays open says so as Node's does: `Connection: keep-alive`
//!   and `Keep-Alive: timeout=<keep_alive_timeout in whole seconds>`.
//!
//! Named differences left (hyper's head timer):
//! - a head that does not arrive within `headers_timeout` is dropped without an answer; Node
//!   writes the same 408 first. Either way the connection is closed and no request reaches the
//!   relay;
//! - on a kept-alive connection hyper starts the head timer when the connection goes idle (after
//!   the previous answer), not at the next request's first byte as Node does: a follow-up's head
//!   must arrive within `headers_timeout` of the previous answer's end. With `headers_timeout`
//!   at or below `keep_alive_timeout` hyper would close an idle connection first (without the
//!   graceful path); `SERVER_LIMITS` (10 s head, 5 s keep-alive) keep the keep-alive timer first.
use crate::bind::Limits;
use crate::{BodyFail, BodySource, Chunk, Machines, Relay, Reply, Request};
use bytes::Bytes;
use http_body_util::{combinators::UnsyncBoxBody, BodyExt, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::header::{HeaderValue, CACHE_CONTROL, CONNECTION, CONTENT_LENGTH, CONTENT_TYPE};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, Semaphore};
use tokio::time::Instant;

type Error = Box<dyn std::error::Error + Send + Sync>;
type Body = UnsyncBoxBody<Bytes, Error>;

/// The lease closed while the request was in flight: the connection goes, with no answer.
#[derive(Debug)]
struct Cut;

impl std::fmt::Display for Cut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the relay lease closed")
    }
}

impl std::error::Error for Cut {}

/// The request body as hyper gives it, read whole within the request's time. `timed_out` tells the
/// listener that a [`Reply::Cut`] came from this time running out (a 408), not from the lease.
struct ReqBody {
    body: Incoming,
    within: Duration,
    timed_out: Arc<AtomicBool>,
}

impl BodySource for ReqBody {
    async fn read(self, cap: usize) -> Result<Vec<u8>, BodyFail> {
        let mut body = self.body;
        let reading = async {
            let mut out = Vec::new();
            while let Some(frame) = body.frame().await {
                let frame = frame.map_err(|_| BodyFail::Failed)?;
                if let Ok(data) = frame.into_data() {
                    if out.len() + data.len() > cap {
                        return Err(BodyFail::TooLarge);
                    }
                    out.extend_from_slice(&data);
                }
            }
            Ok(out)
        };
        match tokio::time::timeout(self.within, reading).await {
            Ok(read) => read,
            Err(_) => {
                self.timed_out.store(true, Ordering::SeqCst);
                Err(BodyFail::TimedOut)
            }
        }
    }
}

/// What the idle keep-alive timer watches on one connection.
#[derive(Default)]
struct Activity {
    state: Mutex<Idle>,
    changed: Notify,
}

#[derive(Default)]
struct Idle {
    /// Requests whose answer has not ended (been written whole, or dropped).
    in_flight: usize,
    /// When the last answer ended; `None` before the first.
    done_at: Option<Instant>,
    /// A byte was read since then (a next request is arriving: hyper's head timer decides).
    read_since: bool,
}

impl Activity {
    fn with(&self, f: impl FnOnce(&mut Idle) -> bool) {
        let changed = f(&mut self.state.lock().unwrap_or_else(PoisonError::into_inner));
        if changed {
            self.changed.notify_waiters();
        }
    }

    fn read(&self) {
        self.with(|s| !std::mem::replace(&mut s.read_since, true));
    }

    fn begin(&self) {
        self.with(|s| {
            s.in_flight += 1;
            true
        });
    }

    fn end(&self) {
        self.with(|s| {
            s.in_flight = s.in_flight.saturating_sub(1);
            s.done_at = Some(Instant::now());
            s.read_since = false;
            true
        });
    }

    /// Resolves once the connection has been idle for `after` since its last answer ended.
    async fn idle(&self, after: Duration) {
        loop {
            // Made before the state is read: `notify_waiters` reaches it from here on.
            let changed = self.changed.notified();
            let deadline = {
                let s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                match s.done_at {
                    Some(at) if s.in_flight == 0 && !s.read_since => Some(at + after),
                    _ => None,
                }
            };
            match deadline {
                Some(at) if Instant::now() >= at => return,
                Some(at) => {
                    tokio::select! {
                        () = changed => {}
                        () = tokio::time::sleep_until(at) => {}
                    }
                }
                None => changed.await,
            }
        }
    }
}

/// Ends one request's part in [`Activity`] when dropped: with its answer's body, which hyper drops
/// once the answer is written whole (or the connection is gone).
struct InFlight(Arc<Activity>);

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.end();
    }
}

/// The connection's socket, counting the bytes it reads for [`Activity`].
struct Watched {
    inner: TcpStream,
    activity: Arc<Activity>,
}

impl AsyncRead for Watched {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let me = self.get_mut();
        let before = buf.filled().len();
        let polled = Pin::new(&mut me.inner).poll_read(cx, buf);
        if matches!(polled, Poll::Ready(Ok(()))) && buf.filled().len() > before {
            me.activity.read();
        }
        polled
    }
}

impl AsyncWrite for Watched {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

/// Node's `ERR_HTTP_REQUEST_TIMEOUT` answer: 408, `Connection: close`, no body.
fn request_timeout() -> Response<Body> {
    let mut res = Response::new(
        Full::new(Bytes::new())
            .map_err(|never: std::convert::Infallible| -> Error { match never {} })
            .boxed_unsync(),
    );
    *res.status_mut() = StatusCode::REQUEST_TIMEOUT;
    res.headers_mut()
        .insert(CONNECTION, HeaderValue::from_static("close"));
    res
}

/// Node's `shouldKeepAlive` for a request: HTTP/1.1 unless it says `close`, HTTP/1.0 only when it
/// says `keep-alive` (the `Connection` header's comma-separated tokens, any case).
fn keeps_alive(version: hyper::Version, headers: &hyper::HeaderMap) -> bool {
    let has = |token: &str| {
        headers.get_all(CONNECTION).iter().any(|v| {
            v.to_str()
                .is_ok_and(|v| v.split(',').any(|t| t.trim().eq_ignore_ascii_case(token)))
        })
    };
    match version {
        hyper::Version::HTTP_11 => !has("close"),
        hyper::Version::HTTP_10 => has("keep-alive"),
        _ => false,
    }
}

fn text(v: Option<&HeaderValue>) -> Option<String> {
    // Node reads header values as Latin-1.
    v.map(|v| v.as_bytes().iter().map(|&b| char::from(b)).collect())
}

fn json(status: u16, body: String) -> Response<Body> {
    let n = body.len();
    let mut res = Response::new(
        Full::new(Bytes::from(body))
            .map_err(|never: std::convert::Infallible| -> Error { match never {} })
            .boxed_unsync(),
    );
    *res.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let h = res.headers_mut();
    h.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    h.insert(CONTENT_LENGTH, HeaderValue::from(n));
    h.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

async fn answer<M: Machines>(
    relay: &Relay<M>,
    req: hyper::Request<Incoming>,
    limits: Limits,
    activity: Arc<Activity>,
) -> Result<Response<Body>, Cut> {
    activity.begin();
    let in_flight = InFlight(activity);
    let (parts, body) = req.into_parts();
    let keep_alive = keeps_alive(parts.version, &parts.headers);
    let timed_out = Arc::new(AtomicBool::new(false));
    let request = Request {
        method: parts.method.as_str().to_string(),
        url: parts
            .uri
            .path_and_query()
            .map_or_else(|| "/".to_string(), |p| p.as_str().to_string()),
        authorization: text(parts.headers.get(hyper::header::AUTHORIZATION)),
        accept: text(parts.headers.get(hyper::header::ACCEPT)),
        body: ReqBody {
            body,
            within: limits.request_timeout,
            timed_out: Arc::clone(&timed_out),
        },
    };
    let mut res = match relay.handle(request).await {
        Reply::Cut if timed_out.load(Ordering::SeqCst) => return Ok(request_timeout()),
        Reply::Json { status, body } => json(status, body),
        Reply::Cut => return Err(Cut),
        Reply::Stream(relayed) => {
            let status = StatusCode::from_u16(relayed.status()).unwrap_or(StatusCode::BAD_GATEWAY);
            let ctype = HeaderValue::from_str(relayed.content_type())
                .unwrap_or_else(|_| HeaderValue::from_static("application/json"));
            let frames = futures_util::stream::unfold(Some(relayed), |state| async move {
                let mut relayed = state?;
                match relayed.next().await {
                    Chunk::Data(d) => Some((Ok(Frame::data(Bytes::from(d))), Some(relayed))),
                    Chunk::End => None,
                    Chunk::Cut => Some((Err(Box::new(Cut) as Error), None)),
                }
            });
            let mut res = Response::new(BodyExt::boxed_unsync(StreamBody::new(frames)));
            *res.status_mut() = status;
            res.headers_mut().insert(CONTENT_TYPE, ctype);
            res.headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            res
        }
    };
    if keep_alive {
        let h = res.headers_mut();
        h.insert(CONNECTION, HeaderValue::from_static("keep-alive"));
        // `Keep-Alive: timeout=${Math.floor(keepAliveTimeout / 1000)}`.
        let secs = limits.keep_alive_timeout.as_secs();
        if let Ok(v) = HeaderValue::from_str(&format!("timeout={secs}")) {
            h.insert(hyper::header::HeaderName::from_static("keep-alive"), v);
        }
    }
    // The request's part in the idle timer ends with its answer's body.
    let (parts, body) = res.into_parts();
    let body = body
        .map_err(move |e| {
            let _held = &in_flight;
            e
        })
        .boxed_unsync();
    Ok(Response::from_parts(parts, body))
}

/// Serve `relay` on `listener` until `stop` resolves (connections already open finish on their own).
pub async fn serve<M: Machines>(
    listener: TcpListener,
    relay: Arc<Relay<M>>,
    limits: Limits,
    stop: impl Future<Output = ()>,
) {
    let slots = Arc::new(Semaphore::new(limits.max_connections));
    tokio::pin!(stop);
    loop {
        let (stream, _) = tokio::select! {
            () = &mut stop => return,
            accepted = listener.accept() => match accepted {
                Ok(a) => a,
                // A failed accept (out of descriptors, a reset) is that connection's alone.
                Err(_) => continue,
            },
        };
        // `maxConnections`: one over the limit is closed at once.
        let Ok(slot) = Arc::clone(&slots).try_acquire_owned() else {
            drop(stream);
            continue;
        };
        let relay = Arc::clone(&relay);
        tokio::spawn(async move {
            let _slot = slot;
            let activity = Arc::new(Activity::default());
            let io = Watched {
                inner: stream,
                activity: Arc::clone(&activity),
            };
            let on_requests = Arc::clone(&activity);
            let service = service_fn(move |req| {
                let (relay, activity) = (Arc::clone(&relay), Arc::clone(&on_requests));
                async move { answer(&relay, req, limits, activity).await }
            });
            let conn = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(limits.headers_timeout)
                .keep_alive(true)
                .serve_connection(TokioIo::new(io), service);
            tokio::pin!(conn);
            // `keepAliveTimeout`: an idle kept-alive connection is closed (gracefully: nothing is
            // in flight by then).
            tokio::select! {
                _ = conn.as_mut() => return,
                () = activity.idle(limits.keep_alive_timeout) => conn.as_mut().graceful_shutdown(),
            }
            let _ = conn.await;
        });
    }
}
