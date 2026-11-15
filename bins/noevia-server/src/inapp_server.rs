//! The in-app MCP server's loopback listener, hosted by the front (council p23, after p13-4's
//! `crates/mcp-internal`): core `mcp-internal.cjs` `startInternalServer` for the project tools the front
//! already answers natively, with everything else relayed unchanged to core's own listener.
//!
//! Why a relay and not the whole server: core's catalogue has two halves, the project tools
//! (`mcp-internal-tools.cjs` "Project documents"/"Project writes") and the Diary group, and the Diary half
//! stays core's (no Diary work while the storage move holds). So the front never answers `initialize`,
//! `tools/list` or a Diary call itself: core does, byte for byte, through this listener.
//!
//! Per request, as core's listener:
//! - only `POST <path>` (the query ignored) is read; anything else is core's `404 {"error":"not found"}`,
//!   answered here before the body is read (core answers it the same way, so there is nothing to relay);
//! - the body is read up to [`mcp_internal::MAX_BODY_BYTES`] under a deadline (past either: core's 400
//!   `invalid request`, the crate's named difference noevia#2783);
//! - a `tools/call` of a project tool the front answers natively ([`Answers::native`]) is verified here
//!   by the crate's [`Handler`] (signature, version, expiry, the `w` bit of a write, the single-use
//!   `jti`), then answered by the same code `mcp_call.rs` uses in its call path:
//!   `project_file_read::inapp_answer` (`NOEVIA_RUST_INAPP_READS=1`) and `inapp_writes::answer`
//!   (`NOEVIA_RUST_INAPP_WRITES=1`). One implementation of each tool, not a second copy;
//! - anything else, and a native call the front's code leaves to core (`None`: an account core's
//!   `runAs` refuses, a project read that fails, a wording the port does not match), is sent to core's
//!   listener with the same body and `Authorization`, and core's status, `Content-Type` and body come back.
//!
//! The token's single use holds across the two: every `tools/call` spends its `jti` in the front's guard
//! first, the native ones in the handler and the relayed ones just before the relay
//! ([`Listener::spend_relayed`]); a token spent here is refused here with core's words whichever way its
//! next use would go, and a relayed call reaches core's own guard, which has not seen it, so core runs it
//! once. The front relays only when its code did not start the tool (a
//! write that may have begun answers "outcome unknown" in `inapp_writes.rs`, never `None`).
//!
//! Switch: `NOEVIA_RUST_INAPP_SERVER=1` (off by default) with `NOEVIA_RUST_INAPP_SERVER_ADDR` (a loopback
//! `ip:port` to listen on) and `NOEVIA_RUST_INAPP_SERVER_CORE` (core's listener, `http://<loopback
//! ip>:<port>/<path>`; its path is this listener's path). Off, or with either value missing or not
//! loopback, nothing binds and nothing changes: the internal server entry in `MCP_SERVERS` keeps
//! pointing at core's listener. Pointing it at this one is a deployment step, not part of this module.
//!
//! Named differences from core's listener (beyond the crate's): a relay that core does not answer within
//! [`RELAY_DEADLINE`], or that cannot reach core, is answered 502 with a JSON-RPC error
//! ([`UNREACHABLE`]); core's own reply is cut off past [`RELAY_REPLY_CAP`] bytes the same way. Core's
//! listener has no deadline of its own on a tool call; the callers (mcp_egress, core `mcp.cjs`) give up
//! after 60 s, well before this one.
use crate::App;
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::header::{HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use js_json::JValue;
use mcp_internal::{Handler, Invoke, Reply, Step, MAX_BODY_BYTES};
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};

/// The switch.
pub const SWITCH: &str = "NOEVIA_RUST_INAPP_SERVER";
/// Where this listener binds (loopback `ip:port`).
pub const ADDR_ENV: &str = "NOEVIA_RUST_INAPP_SERVER_ADDR";
/// Core's listener, which answers everything this one does not.
pub const CORE_ENV: &str = "NOEVIA_RUST_INAPP_SERVER_CORE";
/// How long a relayed request may take.
pub const RELAY_DEADLINE: Duration = Duration::from_secs(120);
/// The most of core's reply that is relayed (core `mcp.cjs` reads at most 8 MiB of a reply).
pub const RELAY_REPLY_CAP: usize = 8 * 1024 * 1024;
/// mcp_call.rs's words for a write whose task failed.
const WRITE_UNKNOWN: &str = "noevia could not finish this write, so it cannot tell whether it was saved. Outcome unknown: sync this project's Sources to check whether it was saved before trying again.";
/// The JSON-RPC error message of a relay that failed.
pub const UNREACHABLE: &str = "the in-app MCP server could not be reached";

/// The listener's settings, read from the environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub addr: SocketAddr,
    /// Core's listener: `http://ip:port` (no path).
    pub core_origin: String,
    /// The JSON-RPC path, shared with core's listener.
    pub path: String,
}

/// `Ok(None)`: the switch is off. `Err`: on, but the values cannot be used (nothing binds).
pub fn config(get: &dyn Fn(&str) -> Option<String>) -> Result<Option<Config>, String> {
    if get(SWITCH).as_deref() != Some("1") {
        return Ok(None);
    }
    let addr_text = get(ADDR_ENV).unwrap_or_default();
    let addr: SocketAddr = addr_text
        .trim()
        .parse()
        .map_err(|_| format!("{ADDR_ENV} is not an ip:port"))?;
    if !addr.ip().is_loopback() {
        return Err(format!("{ADDR_ENV} must be a loopback address"));
    }
    let core = get(CORE_ENV).unwrap_or_default();
    let (core_origin, path) = core_target(core.trim())?;
    let core_addr: SocketAddr = core_origin
        .trim_start_matches("http://")
        .parse()
        .map_err(|_| format!("{CORE_ENV} is not http://ip:port/path"))?;
    if core_addr == addr {
        return Err(format!("{CORE_ENV} is this listener's own address"));
    }
    Ok(Some(Config {
        addr,
        core_origin,
        path,
    }))
}

/// `http://<loopback ip literal>:<port><path>` -> (`http://ip:port`, path). No credentials, query or
/// fragment, no host name (a name could resolve off-box), a non-empty absolute path of visible ASCII.
fn core_target(url: &str) -> Result<(String, String), String> {
    let bad = || format!("{CORE_ENV} is not http://<loopback ip>:<port>/<path>");
    let rest = url.strip_prefix("http://").ok_or_else(bad)?;
    let slash = rest.find('/').ok_or_else(bad)?;
    let (authority, path) = rest.split_at(slash);
    if path.len() < 2
        || !path.bytes().all(|b| b.is_ascii_graphic())
        || path.contains(['?', '#', '%'])
        || authority.contains('@')
    {
        return Err(bad());
    }
    let addr: SocketAddr = authority.parse().map_err(|_| bad())?;
    if !addr.ip().is_loopback() || addr.port() == 0 {
        return Err(format!("{CORE_ENV} must be a loopback address"));
    }
    let host = match addr.ip() {
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => format!("[{ip}]"),
    };
    Ok((format!("http://{host}:{}", addr.port()), path.to_owned()))
}

/// What the listener asks of its host. The tool answers are blocking (file and storage work).
pub trait Answers: Send + Sync {
    /// The capability-token key, `None` while the front's secret keys are not loaded (core then answers
    /// every request: it always holds its key).
    fn key(&self) -> Option<Vec<u8>>;
    /// Whether the front answers this project tool natively at all.
    fn native(&self, name: &str) -> bool;
    /// The tool's JSON-RPC `result` for a verified call, or `None` to leave it to core. `write` is the
    /// tool's write flag (the handler only lets a write through with the token's `w` set).
    fn answer(&self, invoke: &Invoke, write: bool) -> Option<JValue>;
}

/// Which way one request goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// A `tools/call` of this project tool, for the front.
    Native(String),
    /// Everything else, for core.
    Core,
}

/// The project tool a request calls, if the request is plainly one: a JSON object whose `method` is
/// `tools/call` and whose `params.name` is a string naming a tool the front answers. Anything odd (not
/// JSON, an array, a surrogate escape) goes to core, which answers it as it always has. A key given twice
/// counts with its last value, as `JSON.parse` and the handler read it.
pub fn route(body: &[u8], native: &dyn Fn(&str) -> bool) -> Route {
    let Ok(text) = std::str::from_utf8(body) else {
        return Route::Core;
    };
    if surrogate_escape(text) {
        return Route::Core;
    }
    let Ok(message) = js_json::parse(text) else {
        return Route::Core;
    };
    if !matches!(message, JValue::Obj(_)) {
        return Route::Core;
    }
    if message.get("method").as_str() != Some("tools/call") {
        return Route::Core;
    }
    let params = message.get("params");
    if !matches!(params, JValue::Obj(_)) {
        return Route::Core;
    }
    match params.get("name").as_str() {
        Some(name) if mcp_internal::project_tools::NAMES.contains(&name) && native(name) => {
            Route::Native(name.to_owned())
        }
        _ => Route::Core,
    }
}

/// A `\uD800`..`\uDFFF` escape anywhere (half of a pair or alone). Core's `JSON.parse` keeps a lone
/// one as JS text, which a Rust string cannot hold; such a call is core's, pairs included (rare: the
/// callers send UTF-8).
fn surrogate_escape(text: &str) -> bool {
    let b = text.as_bytes();
    b.windows(4).enumerate().any(|(i, w)| {
        matches!(
            w,
            [b'\\', b'u', b'd' | b'D', b'8'..=b'9' | b'a'..=b'f' | b'A'..=b'F']
        ) && backslashes_before(b, i) % 2 == 0
    })
}

/// How many backslashes come right before `b[i]` (an even count leaves `b[i]` an escape's start).
fn backslashes_before(b: &[u8], i: usize) -> usize {
    b.get(..i)
        .map_or(0, |head| head.iter().rev().take_while(|c| **c == b'\\').count())
}

/// The listener: the host's answers, a handler per key (its replay guard lives as long as the key),
/// the relay client and the settings.
pub struct Listener {
    answers: Arc<dyn Answers>,
    handler: Mutex<Option<(Vec<u8>, Arc<Handler>)>>,
    client: reqwest::Client,
    config: Config,
    clock: Arc<dyn Fn() -> f64 + Send + Sync>,
    deadlines: mcp_internal::listener::Deadlines,
}

impl std::fmt::Debug for Listener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Listener")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl Listener {
    pub fn new(answers: Arc<dyn Answers>, config: Config) -> Result<Listener, String> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(RELAY_DEADLINE)
            // No idle connection is kept: one core closed meanwhile (Node's 5 s keep-alive) would turn a
            // call whose token the front may already have spent into a 502.
            .pool_max_idle_per_host(0)
            .build()
            .map_err(|e| format!("relay client: {e}"))?;
        Ok(Listener {
            answers,
            handler: Mutex::new(None),
            client,
            config,
            clock: Arc::new(mcp_internal::listener::now_ms),
            deadlines: mcp_internal::listener::Deadlines::default(),
        })
    }

    pub fn with_clock(mut self, clock: Arc<dyn Fn() -> f64 + Send + Sync>) -> Listener {
        self.clock = clock;
        self
    }

    pub fn with_deadlines(mut self, deadlines: mcp_internal::listener::Deadlines) -> Listener {
        self.deadlines = deadlines;
        self
    }

    /// The handler for `key`: the same one (and replay guard) while the key stays.
    fn handler_for(&self, key: &[u8]) -> Arc<Handler> {
        let mut slot = self
            .handler
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((k, h)) = slot.as_ref() {
            if k == key {
                return Arc::clone(h);
            }
        }
        let h = Arc::new(Handler::new(
            key,
            mcp_internal::project_tools::definitions(),
        ));
        *slot = Some((key.to_vec(), Arc::clone(&h)));
        h
    }

    /// One `POST <path>` with its body: the front's reply, or `None` to relay it to core.
    pub fn decide(&self, url: &str, body: &[u8], auth: Option<&str>) -> Option<Reply> {
        let answers = &self.answers;
        let route = route(body, &|n| answers.native(n));
        let key = self.answers.key()?;
        let handler = self.handler_for(&key);
        let now = (self.clock)();
        let Route::Native(name) = route else {
            return self.spend_relayed(&handler, &key, body, auth, now);
        };
        match handler.listen("POST", url, &self.config.path, Some(body), auth, now) {
            Step::Reply(r) => Some(r),
            Step::Invoke(inv) => {
                if inv.name != name {
                    return None;
                }
                let write = mcp_internal::project_tools::definitions()
                    .iter()
                    .any(|d| d.name == name && d.write);
                let result = self.answers.answer(&inv, write)?;
                Some(Reply {
                    status: 200,
                    body: Some(mcp_internal::rpc_ok(&inv.id, result)),
                })
            }
        }
    }

    /// A `tools/call` relayed to core spends its token here too, so that one token runs once across both
    /// guards in either order (a token is not bound to a tool: spent on a native call, it must not run a
    /// relayed one, and the reverse). Only a token core would also spend gets here: it verifies, is not a
    /// listing token and has a user (core checks those first and answers them itself). A token already
    /// spent is answered with core's words; anything else is relayed (`None`).
    ///
    /// Named difference: core spends a token only once it found the tool (and, for a write, `w`); a call
    /// core refuses for an unknown tool or a missing `w` therefore spends its token here but not in core,
    /// and that token's second use is refused here where core would run it. Tokens are minted per call.
    fn spend_relayed(
        &self,
        handler: &Handler,
        key: &[u8],
        body: &[u8],
        auth: Option<&str>,
        now: f64,
    ) -> Option<Reply> {
        let message = js_json::parse(std::str::from_utf8(body).ok()?).ok()?;
        if !message.truthy() || message.get("method").as_str() != Some("tools/call") {
            return None;
        }
        let token = auth.and_then(|a| a.strip_prefix("Bearer ")).unwrap_or("");
        let claims = mcp_internal::verify(key, token, now).ok()?;
        if claims.get("d").truthy() || !claims.get("uid").truthy() {
            return None;
        }
        if handler.guard().consume(&claims, now) {
            return None;
        }
        Some(Reply {
            status: 401,
            body: Some(mcp_internal::rpc_error(
                message.get("id"),
                -32004.0,
                "this authorization has already been used",
            )),
        })
    }

    /// core's listener's answer to the same request.
    async fn relay(&self, url: &str, body: Bytes, auth: Option<HeaderValue>) -> Response<Full<Bytes>> {
        let mut request = self
            .client
            .post(format!("{}{url}", self.config.core_origin))
            .header(CONTENT_TYPE.as_str(), "application/json")
            .body(body);
        if let Some(a) = auth {
            request = request.header(AUTHORIZATION.as_str(), a.as_bytes());
        }
        let Ok(mut reply) = request.send().await else {
            return unreachable();
        };
        let status = reply.status().as_u16();
        let kind = reply.headers().get(CONTENT_TYPE.as_str()).cloned();
        let mut out = Vec::new();
        loop {
            match reply.chunk().await {
                Ok(Some(chunk)) => {
                    if out.len() + chunk.len() > RELAY_REPLY_CAP {
                        return unreachable();
                    }
                    out.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(_) => return unreachable(),
            }
        }
        let mut res = Response::new(Full::new(Bytes::from(out)));
        *res.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
        if let Some(k) = kind.and_then(|k| HeaderValue::from_bytes(k.as_bytes()).ok()) {
            res.headers_mut().insert(CONTENT_TYPE, k);
        }
        res
    }

    async fn request(self: Arc<Self>, req: Request<Incoming>) -> Response<Full<Bytes>> {
        let url = url_of(&req);
        let target = url.split('?').next().unwrap_or("");
        if req.method() != hyper::Method::POST || target != self.config.path {
            drop(req);
            return respond(&Reply {
                status: 404,
                body: Some(JValue::obj([("error", JValue::from("not found"))])),
            });
        }
        let auth_raw = req.headers().get(AUTHORIZATION).cloned();
        // `req.headers.authorization || ''`: a value that is not visible ASCII reads as no token.
        let auth = auth_raw
            .as_ref()
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let limited = Limited::new(req.into_body(), MAX_BODY_BYTES);
        let body = match tokio::time::timeout(self.deadlines.body, limited.collect()).await {
            Ok(Ok(collected)) => collected.to_bytes(),
            _ => return respond(&invalid_request()),
        };
        let this = Arc::clone(&self);
        let (u, b) = (url.clone(), body.clone());
        let decided = tokio::task::spawn_blocking(move || this.decide(&u, &b, auth.as_deref())).await;
        match decided {
            Ok(Some(reply)) => respond(&reply),
            Ok(None) => self.relay(&url, body, auth_raw).await,
            // A panicking tool: core's 400 for a handler that throws past `handle`. Its token is spent
            // here, so it is not relayed.
            Err(_) => respond(&invalid_request()),
        }
    }
}

fn url_of(req: &Request<Incoming>) -> String {
    let uri = req.uri();
    if uri.authority().is_some() {
        return uri.to_string();
    }
    uri.path_and_query()
        .map_or_else(|| uri.path().to_owned(), |pq| pq.as_str().to_owned())
}

fn invalid_request() -> Reply {
    Reply {
        status: 400,
        body: Some(mcp_internal::rpc_error(
            &JValue::Null,
            -32600.0,
            "invalid request",
        )),
    }
}

fn unreachable() -> Response<Full<Bytes>> {
    respond(&Reply {
        status: 502,
        body: Some(mcp_internal::rpc_error(&JValue::Null, -32603.0, UNREACHABLE)),
    })
}

fn respond(reply: &Reply) -> Response<Full<Bytes>> {
    let mut res = Response::new(Full::new(Bytes::from(reply.payload())));
    *res.status_mut() =
        StatusCode::from_u16(reply.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    res.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    res
}

async fn connection(listener: Arc<Listener>, stream: TcpStream) -> Result<(), hyper::Error> {
    let headers = listener.deadlines.headers;
    let limit = listener.deadlines.connection;
    let service = service_fn(move |req| {
        let listener = Arc::clone(&listener);
        async move { Ok::<_, Infallible>(listener.request(req).await) }
    });
    let conn = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(headers)
        .serve_connection(TokioIo::new(stream), service);
    let mut conn = std::pin::pin!(conn);
    tokio::select! {
        done = conn.as_mut() => done,
        () = tokio::time::sleep(limit) => {
            conn.as_mut().graceful_shutdown();
            conn.await
        }
    }
}

/// Accepts connections until `shutdown` completes (loopback peers only).
pub async fn run<F>(socket: TcpListener, listener: Arc<Listener>, shutdown: F)
where
    F: std::future::Future<Output = ()>,
{
    let mut shutdown = std::pin::pin!(shutdown);
    loop {
        tokio::select! {
            () = &mut shutdown => return,
            accepted = socket.accept() => match accepted {
                Ok((stream, peer)) => {
                    if !peer.ip().is_loopback() {
                        continue;
                    }
                    let listener = Arc::clone(&listener);
                    tokio::spawn(async move {
                        let _ = connection(listener, stream).await;
                    });
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            },
        }
    }
}

/// The front's answers: its keys and its native in-app reads and writes.
struct AppAnswers {
    app: Arc<App>,
}

impl Answers for AppAnswers {
    fn key(&self) -> Option<Vec<u8>> {
        crate::mcp_discovery_backend::internal_token_key(self.app.mcp.as_ref()?)
    }

    fn native(&self, name: &str) -> bool {
        match name {
            "project_list_files" | "project_read_file" => {
                crate::project_file_read::inapp_enabled() && self.app.config.data_dir.is_some()
            }
            _ => {
                crate::inapp_writes::enabled()
                    && edit_target_lookup::inapp::TOOLS.contains(&name)
            }
        }
    }

    fn answer(&self, invoke: &Invoke, write: bool) -> Option<JValue> {
        let uid = invoke.ctx.user_id.as_str()?;
        let pid = match &invoke.ctx.project_id {
            JValue::Str(p) => Some(p.as_str()),
            JValue::Null | JValue::Undefined => None,
            _ => return None,
        };
        if write {
            // A write that panicked may have begun: answered as mcp_call.rs answers it (outcome unknown),
            // never relayed and never a protocol error the model might retry blindly.
            let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                crate::inapp_writes::answer(
                    &self.app,
                    uid,
                    pid,
                    &invoke.name,
                    &invoke.args,
                    invoke.ctx.edit_target.as_deref(),
                    true,
                )
            }));
            return run.unwrap_or_else(|_| {
                eprintln!("noevia-server: an in-app project write task failed; answered as outcome unknown");
                Some(edit_target_lookup::inapp::error_result(WRITE_UNKNOWN))
            });
        }
        let data = self.app.config.data_dir.as_deref()?;
        crate::project_file_read::inapp_answer(data, uid, pid, &invoke.name, &invoke.args, |u| {
            crate::project_file_read::account_active(data, u)
        })
    }
}

/// Starts the listener when the switch is on and its values are good; `None` otherwise (off: silently;
/// unusable values or a failed bind: one line on stderr, the front runs on without it).
pub async fn spawn(
    app: &Arc<App>,
    get: &dyn Fn(&str) -> Option<String>,
    mut stop: tokio::sync::watch::Receiver<bool>,
) -> Option<tokio::task::JoinHandle<()>> {
    let config = match config(get) {
        Ok(Some(c)) => c,
        Ok(None) => return None,
        Err(why) => {
            eprintln!("noevia-server: in-app MCP listener not started: {why}");
            return None;
        }
    };
    let socket = match mcp_internal::listener::bind(config.addr).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!(
                "noevia-server: in-app MCP listener cannot listen on {}: {e}",
                config.addr
            );
            return None;
        }
    };
    let answers = Arc::new(AppAnswers {
        app: Arc::clone(app),
    });
    let listener = match Listener::new(answers, config.clone()) {
        Ok(l) => Arc::new(l),
        Err(why) => {
            eprintln!("noevia-server: in-app MCP listener not started: {why}");
            return None;
        }
    };
    println!(
        "noevia-server: in-app MCP listener on {} (other calls to {})",
        config.addr, config.core_origin
    );
    Some(tokio::spawn(run(socket, listener, async move {
        let _ = stop.wait_for(|s| *s).await;
    })))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + '_ {
        move |k| {
            pairs
                .iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| (*v).to_owned())
        }
    }

    #[test]
    fn off_unless_exactly_one() {
        assert_eq!(config(&env(&[])), Ok(None));
        assert_eq!(config(&env(&[(SWITCH, "true")])), Ok(None));
        assert_eq!(config(&env(&[(SWITCH, " 1")])), Ok(None));
    }

    #[test]
    fn on_needs_loopback_values() {
        let good = [
            (SWITCH, "1"),
            (ADDR_ENV, "127.0.0.1:7811"),
            (CORE_ENV, "http://127.0.0.1:7810/mcp"),
        ];
        assert_eq!(
            config(&env(&good)),
            Ok(Some(Config {
                addr: "127.0.0.1:7811".parse().unwrap(),
                core_origin: "http://127.0.0.1:7810".into(),
                path: "/mcp".into(),
            }))
        );
        let v6 = [
            (SWITCH, "1"),
            (ADDR_ENV, "[::1]:7811"),
            (CORE_ENV, "http://[::1]:7810/rpc"),
        ];
        let c = config(&env(&v6)).unwrap().unwrap();
        assert_eq!(c.core_origin, "http://[::1]:7810");
        assert_eq!(c.path, "/rpc");
        for (addr, core) in [
            ("", "http://127.0.0.1:7810/mcp"),
            ("0.0.0.0:7811", "http://127.0.0.1:7810/mcp"),
            ("10.0.0.5:7811", "http://127.0.0.1:7810/mcp"),
            ("127.0.0.1:7811", ""),
            ("127.0.0.1:7811", "http://localhost:7810/mcp"),
            ("127.0.0.1:7811", "http://10.0.0.5:7810/mcp"),
            ("127.0.0.1:7811", "https://127.0.0.1:7810/mcp"),
            ("127.0.0.1:7811", "http://127.0.0.1:7810"),
            ("127.0.0.1:7811", "http://127.0.0.1:7810/"),
            ("127.0.0.1:7811", "http://127.0.0.1:7810/mcp?x=1"),
            ("127.0.0.1:7811", "http://127.0.0.1:7810/m%63p"),
            ("127.0.0.1:7811", "http://u:p@127.0.0.1:7810/mcp"),
            ("127.0.0.1:7811", "http://127.0.0.1:0/mcp"),
            ("127.0.0.1:7811", "http://127.0.0.1:7811/mcp"),
        ] {
            let e = [(SWITCH, "1"), (ADDR_ENV, addr), (CORE_ENV, core)];
            assert!(config(&env(&e)).is_err(), "{addr} {core}");
        }
    }

    fn all(_: &str) -> bool {
        true
    }

    #[test]
    fn only_plain_project_calls_are_native() {
        let call = |name: &str| {
            format!(r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"{name}","arguments":{{}}}}}}"#)
        };
        for name in mcp_internal::project_tools::NAMES {
            assert_eq!(route(call(name).as_bytes(), &all), Route::Native(name.into()));
        }
        assert_eq!(
            route(call("project_read_file").as_bytes(), &|n| n != "project_read_file"),
            Route::Core
        );
        for body in [
            call("diary_search"),
            call("toString"),
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#.into(),
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#.into(),
            r#"[{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"project_list_files"}}]"#.into(),
            r#"{"method":"tools/call","method":"tools/list","params":{"name":"project_list_files"}}"#.into(),
            r#"{"method":"tools/call","params":{"name":"project_list_files","name":"diary_search"}}"#.into(),
            r#"{"method":"tools/call","params":{"name":"project_list_files"},"params":{"name":"x"}}"#.into(),
            r#"{"method":"tools/call","params":[]}"#.into(),
            r#"{"method":"tools/call","params":{"name":1}}"#.into(),
            r#"{"method":"tools/call""#.into(),
            String::new(),
            "null".into(),
        ] {
            assert_eq!(route(body.as_bytes(), &all), Route::Core, "{body}");
        }
        assert_eq!(route(&[0xff, 0xfe], &all), Route::Core);
        // A surrogate escape (lone or paired) is core's; an escaped backslash before `u` is not one.
        for args in [r#"{"name":"qa\ud83d"}"#, r#"{"name":"qa\uD83D\uDE00"}"#, r#"{"name":"\\\udc00"}"#] {
            let body = format!(r#"{{"method":"tools/call","params":{{"name":"project_read_file","arguments":{args}}}}}"#);
            assert_eq!(route(body.as_bytes(), &all), Route::Core, "{body}");
        }
        for args in [r#"{"name":"qa\\ud83d"}"#, r#"{"name":"qa\u00e9"}"#] {
            let body = format!(r#"{{"method":"tools/call","params":{{"name":"project_read_file","arguments":{args}}}}}"#);
            assert_eq!(route(body.as_bytes(), &all), Route::Native("project_read_file".into()), "{body}");
        }
    }
}
