//! Which server a tool call goes to, decided by the front (pool item 2, council p26): core
//! `mcp-wiring.cjs` `routeMcpTool`, `operatorServerFor`, `executeOperatorToolCall` and the head of
//! `executeMcpToolCall`, over this front's own discovery snapshot, followed by the call itself
//! ([`mcp_call::execute`], track R5's) and the reducer core runs on a successful result
//! (`tool-result-reduce.cjs`, ported in `chat-turn`'s `reduce.rs`). With this, Node's
//! `executeMcpToolCall` is one request, and the native chat loop can run an MCP tool without Node.
//!
//! The rules (#865, #891):
//!
//! - a call names a tool and, when the model was shown it in a server's box, that server. With a
//!   server, only that server's offer of the name is taken (`ERROR: unknown tool "x" on MCP server
//!   "s"` otherwise), even if another server offers the name;
//! - without one, a name only one server offers goes to it; a name two servers offer is refused,
//!   never guessed (guessing sends the call, and that server's credential, somewhere the model was
//!   not shown); a name nobody offers is `ERROR: unknown tool "x"`;
//! - noevia's own fixed callers (deep research's search and extract) take the one operator server
//!   offering the name: directory servers neither take the call nor make it ambiguous. With no such
//!   server, or two, nothing is sent and the caller gets core's thrown `publicMessage`;
//! - a server the snapshot routes to that is no longer configured, the project-file-edit refusal and
//!   everything after are [`mcp_call::execute`]'s, unchanged.
//!
//! The Nextcloud pass-through is the one credential Node supplies (it holds the storage connection).
//! Core reads it only for a call routed to an `auth=nextcloud` server with no approved edit target, so a
//! routed request that did not carry it gets [`Outcome::NeedsNextcloud`] when it routes there: nothing has
//! been sent, and Node asks again with `nextcloud` (an object, or `null` for none). A request that
//! carries `nextcloud` (even `null`) is never answered that way.
//! An in-process caller with the request gate's identity (the native chat loop) can instead have this
//! front make the pass-through itself ([`run_with_own_nextcloud`], mcp_nextcloud.rs, behind
//! `NOEVIA_RUST_MCP_NEXTCLOUD=1`); `POST /v1/mcp/call-routed` keeps asking Node (its caller is Node).
//!
//! Switch: `NOEVIA_RUST_MCP_ROUTE=1`, together with track R5's `NOEVIA_RUST_MCP_CALLS=1` (the routed call
//! runs R5's executor). Either off, `POST /v1/mcp/call-routed` is a 404 and nothing in core asks it.
//!
//! Named differences from core:
//!
//! - core routes over the snapshot it last fetched from this front (`mcpState`, refreshed in the
//!   background at most every few seconds); the front routes over its current one (`Source::current`,
//!   no discovery round is waited for, as core waits for none). A front with no discovery routes as
//!   core's cleared state does: nothing is offered.
//! - core's routing, fixed-caller and reducer log lines go to stderr here, in core's words; the executor's
//!   own lines (edit-target refusal, rate limits) are R5's `execute`'s, which writes fewer of them.
use crate::mcp_broker::Mcp;
use crate::mcp_call::{execute, Answer, Backend, Request};
use crate::mcp_discovery_actor::{Entry, ServerSpec, Snapshot};
use crate::App;
use axum::body::Body;
use axum::http::Response;
use js_json::JValue;
use std::sync::{Arc, Mutex};
use tool_rate_limit::RateLimit;

/// The switch of the routed call (see the module docs).
pub const SWITCH: &str = "NOEVIA_RUST_MCP_ROUTE";

/// Whether this front answers routed calls: both switches on (`mcp_broker::Settings` `calls`, `route`).
pub fn enabled(settings: &crate::mcp_broker::Settings) -> bool {
    settings.calls && settings.route
}

/// core `executeOperatorToolCall`'s `publicMessage` when no single operator server offers the name.
pub const NOT_CONFIGURED: &str = "Web search is not configured on this server.";

/// core `TOOL_RESULT_CAP` (toolboxes.cjs), the executor's `resultCap`.
pub const RESULT_CAP: usize = 8000;

/// The servers offering one name, as core's `mcpState.offers.get(name)`: a `Map(serverId -> entry)`, so
/// each server once, in the order it was first seen, with the LAST offer of that server for the name.
pub fn offered<'a>(snap: &'a Snapshot, name: &str) -> Vec<(&'a str, &'a Entry)> {
    let mut out: Vec<(&'a str, &'a Entry)> = Vec::new();
    for e in snap.offers.iter().filter(|e| e.name == name) {
        match out.iter_mut().find(|(id, _)| *id == e.server.as_str()) {
            Some(slot) => slot.1 = e,
            None => out.push((e.server.as_str(), e)),
        }
    }
    out
}

/// What [`route`] decided.
#[derive(Clone, Debug, PartialEq)]
pub enum Routed {
    /// The server the call goes to (core `known.serverId`).
    Server(String),
    /// Refused: the text the model gets, and core's log line when core writes one.
    Refused { text: String, log: Option<String> },
}

/// core `routeMcpTool(name, serverId)`. `server` is `None` for core's `undefined`/`null`; an empty
/// string is a server id like any other (and offers nothing).
pub fn route(snap: &Snapshot, name: &str, server: Option<&str>) -> Routed {
    let offers = offered(snap, name);
    if let Some(id) = server {
        return match offers.iter().find(|(s, _)| *s == id) {
            Some((s, _)) => Routed::Server((*s).to_owned()),
            None => Routed::Refused {
                text: format!("ERROR: unknown tool \"{name}\" on MCP server \"{id}\""),
                log: None,
            },
        };
    }
    if offers.len() > 1 {
        let ids: Vec<String> = offers.iter().map(|(s, _)| format!("\"{s}\"")).collect();
        return Routed::Refused {
            text: format!(
                "ERROR: tool \"{name}\" is offered by more than one MCP server, so it was not run."
            ),
            log: Some(format!(
                "[mcp] refused a call to \"{name}\" without a server: offered by {}",
                ids.join(", ")
            )),
        };
    }
    // `mcpState.tools.get(name)`: the first offer of the name (with one server, that server).
    match snap.offers.iter().find(|e| e.name == name) {
        Some(e) => Routed::Server(e.server.clone()),
        None => Routed::Refused {
            text: format!("ERROR: unknown tool \"{name}\""),
            log: None,
        },
    }
}

/// core `MCP_SERVER_BY_ID.get(id)`: of two configured servers with one id, the later (the directory's).
pub fn server_by_id<'a>(servers: &'a [ServerSpec], id: &str) -> Option<&'a ServerSpec> {
    servers.iter().rev().find(|s| s.id == id)
}

/// core `operatorServerFor(name)`: the one operator (non-directory) server offering `name`, or `None`
/// when none or more than one does. An offer by a server that is no longer configured does not count.
pub fn operator_server_for(snap: &Snapshot, servers: &[ServerSpec], name: &str) -> Option<String> {
    let ids: Vec<&str> = offered(snap, name)
        .into_iter()
        .map(|(id, _)| id)
        .filter(|id| server_by_id(servers, id).is_some_and(|s| !s.directory))
        .collect();
    match ids.as_slice() {
        [one] => Some((*one).to_owned()),
        _ => None,
    }
}

/// One routed call, as Node (or the native chat loop) asks for it.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    /// The call's facts; `request.server` is filled in by routing.
    pub request: Request,
    /// The server whose box offered the tool (core `serverId`), if the caller knows it.
    pub server: Option<String>,
    /// A fixed caller (core `executeOperatorToolCall`): only the one operator server offering the name.
    pub operator: bool,
    /// Whether `nextcloud` was supplied (an object, or `null` for none). When it was not and the call
    /// routes to a Nextcloud server, [`Outcome::NeedsNextcloud`].
    pub nextcloud_supplied: bool,
}

const ROUTED_PLACEHOLDER: &str = "\u{0}routed";

impl Call {
    /// The body of `POST /v1/mcp/call-routed`: `POST /v1/mcp/call`'s, with `serverId` (string, `null` or
    /// absent) in place of `server`, and `operator` (boolean, absent = false).
    pub fn from_json(body: &JValue) -> Result<Call, &'static str> {
        let JValue::Obj(items) = body else {
            return Err("invalid call");
        };
        if !matches!(body.get("server"), JValue::Undefined) {
            return Err("invalid call");
        }
        let server = match body.get("serverId") {
            JValue::Str(s) if s.len() <= 256 => Some(s.clone()),
            JValue::Null | JValue::Undefined => None,
            _ => return Err("invalid serverId"),
        };
        let operator = match body.get("operator") {
            JValue::Bool(b) => *b,
            JValue::Undefined => false,
            _ => return Err("invalid operator"),
        };
        let nextcloud_supplied = !matches!(body.get("nextcloud"), JValue::Undefined);
        // The rest is read exactly as the routed-by-Node call reads it.
        let mut fields: Vec<(String, JValue)> = items
            .iter()
            .filter(|(k, _)| k != "serverId" && k != "operator")
            .cloned()
            .collect();
        fields.push(("server".into(), JValue::Str(ROUTED_PLACEHOLDER.into())));
        let mut request = Request::from_json(&JValue::Obj(fields))?;
        request.server = String::new();
        Ok(Call {
            request,
            server,
            operator,
            nextcloud_supplied,
        })
    }
}

/// What a routed call answers.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// What the model gets (already reduced).
    Text(String),
    /// core throws `Error(publicMessage)` (a fixed caller with no single operator server): nothing sent.
    Thrown(String),
    /// The call routes to this Nextcloud server and the pass-through was not supplied: nothing sent.
    NeedsNextcloud { server: String },
}

/// JavaScript `String.prototype.length`.
fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// core's reducer step on a successful result (`reduceToolResult(text, { maxChars: resultCap })`), with
/// its log line when it shortened the text.
pub fn reduced(name: &str, answer: Answer, cap: usize) -> (String, Option<String>) {
    if !answer.reduce {
        return (answer.text, None);
    }
    let r = chat_turn::reduce::reduce_tool_result(&answer.text, cap);
    let log = r.reduced.then(|| {
        format!(
            "[tool-result] {name}: {} \u{2192} {} chars",
            js_len(&answer.text),
            js_len(&r.text)
        )
    });
    (r.text, log)
}

/// core `executeMcpToolCall(name, args, signal, serverId)` (or `executeOperatorToolCall` when
/// `call.operator`) over `snap`, start to end. `logs` gets core's log lines in order.
pub async fn run<B: Backend>(
    b: &B,
    limits: &Mutex<RateLimit>,
    snap: &Snapshot,
    call: &Call,
    cap: usize,
    logs: &mut Vec<String>,
) -> Outcome {
    let name = call.request.name.as_str();
    let servers = b.servers().await;
    let mut server = call.server.clone();
    if call.operator {
        // core: the fixed caller's server is chosen first, then the call is routed to it by id.
        match operator_server_for(snap, &servers, name) {
            Some(id) => server = Some(id),
            None => {
                logs.push(format!("[mcp] refused \"{name}\" for a fixed caller: no single operator MCP server offers it"));
                return Outcome::Thrown(NOT_CONFIGURED.into());
            }
        }
    }
    let id = match route(snap, name, server.as_deref()) {
        Routed::Server(id) => id,
        Routed::Refused { text, log } => {
            logs.extend(log);
            return Outcome::Text(text);
        }
    };
    let editing = call
        .request
        .edit_target
        .as_deref()
        .is_some_and(|t| !t.is_empty());
    if !call.nextcloud_supplied
        && !editing
        && server_by_id(&servers, &id).is_some_and(|s| s.auth == "nextcloud")
    {
        return Outcome::NeedsNextcloud { server: id };
    }
    let mut request = call.request.clone();
    request.server = id;
    let answer = execute(b, limits, &request).await;
    let (text, log) = reduced(name, answer, cap);
    logs.extend(log);
    Outcome::Text(text)
}

/// What a call that routed to a Nextcloud server without the pass-through becomes once this front has
/// made the pass-through itself (mcp_nextcloud.rs, council p28-4). No `Debug`: the call carries the
/// credential.
pub enum Supplied {
    /// Run it again with `nextcloud` supplied (the headers, or none: then R5's executor answers core's
    /// "needs your Nextcloud account" text, as core does for `mcpAuthHeaders()` = null).
    Call(Call),
    /// The pass-through could not be made: nothing sent. core's call throws there (its storage read
    /// threw); the front answers its own "unavailable" text, as R5's executor does when it cannot make
    /// a credential itself.
    Text(String),
}

/// [`Supplied`] for `call` and the front's own [`crate::mcp_nextcloud::Decision`]; core's refusal
/// warning, if any, is pushed to `logs` (core logs it inside `mcpAuthHeaders`, before the call).
pub fn supply(
    call: &Call,
    decision: &crate::mcp_nextcloud::Decision,
    logs: &mut Vec<String>,
) -> Supplied {
    logs.extend(decision.warning());
    let nextcloud = match decision {
        // The headers are made for one account; a call that acts in another workspace never carries
        // them (nor another account's rate-limit key with them).
        crate::mcp_nextcloud::Decision::Headers(p)
            if call.request.workspace_user.as_deref() == Some(p.user()) =>
        {
            Some(p.as_request())
        }
        crate::mcp_nextcloud::Decision::Headers(_) => {
            return Supplied::Text(format!(
                "ERROR calling {}: {}",
                call.request.name,
                crate::mcp_call::UNAVAILABLE
            ))
        }
        crate::mcp_nextcloud::Decision::None | crate::mcp_nextcloud::Decision::Refused { .. } => {
            None
        }
        crate::mcp_nextcloud::Decision::Unreadable
        | crate::mcp_nextcloud::Decision::OtherAccount => {
            return Supplied::Text(format!(
                "ERROR calling {}: {}",
                call.request.name,
                crate::mcp_call::UNAVAILABLE
            ))
        }
    };
    let mut next = call.clone();
    next.request.nextcloud = nextcloud;
    next.nextcloud_supplied = true;
    Supplied::Call(next)
}

/// [`run`] for an in-process caller that holds the request gate's identity (the native chat loop). A
/// call that routes to a Nextcloud server without the pass-through awaits `pass` for it (`None`: the
/// switch `NOEVIA_RUST_MCP_NEXTCLOUD` is off, and the outcome is [`run`]'s "needed", as before) and runs
/// again with it: the same snapshot routes it to the same server, and nothing was sent the first time.
/// `pass` is only polled then (an `async fn`'s future does nothing before it is polled), so a call to
/// any other server reads no storage.
pub async fn run_with_own_nextcloud<B, Fut>(
    b: &B,
    limits: &Mutex<RateLimit>,
    snap: &Snapshot,
    call: &Call,
    cap: usize,
    logs: &mut Vec<String>,
    pass: Option<Fut>,
) -> Outcome
where
    B: Backend,
    Fut: std::future::Future<Output = crate::mcp_nextcloud::Decision>,
{
    let outcome = run(b, limits, snap, call, cap, logs).await;
    let Some(pass) = pass else {
        return outcome;
    };
    if !matches!(outcome, Outcome::NeedsNextcloud { .. }) {
        return outcome;
    }
    match supply(call, &pass.await, logs) {
        Supplied::Text(t) => Outcome::Text(t),
        Supplied::Call(next) => run(b, limits, snap, &next, cap, logs).await,
    }
}

/// The `pass` of [`run_with_own_nextcloud`] for the signed-in `identity` acting in `workspace_user`'s
/// workspace: `None` unless `NOEVIA_RUST_MCP_NEXTCLOUD=1`. The operator's `MCP_NEXTCLOUD_ORIGINS` is
/// read as core reads it at boot (here: when the pass-through is asked for).
pub fn own_nextcloud(
    app: &Arc<App>,
    identity: &server_auth::Identity,
    workspace_user: Option<&str>,
) -> Option<impl std::future::Future<Output = crate::mcp_nextcloud::Decision>> {
    if !crate::mcp_nextcloud::enabled() {
        return None;
    }
    Some(crate::mcp_nextcloud::resolve(
        Arc::clone(app),
        identity.clone(),
        workspace_user.map(str::to_owned),
        Arc::new(crate::mcp_nextcloud::Origins::from_env()),
    ))
}

impl Outcome {
    /// The wire form: `{ text }`, `{ thrown }` or `{ nextcloud: "needed", server }`.
    pub fn to_json(&self) -> JValue {
        match self {
            Outcome::Text(t) => JValue::obj([("text", JValue::Str(t.clone()))]),
            Outcome::Thrown(m) => JValue::obj([("thrown", JValue::Str(m.clone()))]),
            Outcome::NeedsNextcloud { server } => JValue::obj([
                ("nextcloud", JValue::Str("needed".into())),
                ("server", JValue::Str(server.clone())),
            ]),
        }
    }
}

/// `POST /v1/mcp/call-routed` (after the store secret): one call routed here (see the module docs) -> 200
/// with [`Outcome::to_json`]. 404 unless both `NOEVIA_RUST_MCP_CALLS` and `NOEVIA_RUST_MCP_ROUTE` are on;
/// 400 for a body that is not a routed call; 503 when the front cannot build its clients. As
/// `POST /v1/mcp/call`, the call runs in its own task: the request going away stops it.
pub async fn op(app: &Arc<App>, mcp: &Arc<Mcp>, body: &JValue) -> Response<Body> {
    use crate::mcp_routes::{internal, internal_error};
    if !enabled(&app.config.mcp) {
        return internal_error(404, "not found");
    }
    let call = match Call::from_json(body) {
        Ok(c) => c,
        Err(why) => return internal_error(400, why),
    };
    let snap = crate::mcp_discovery_backend::handle(app)
        .map_or_else(|| Arc::new(Snapshot::default()), |h| h.source.current());
    let Some((backend, gone)) = crate::mcp_call::app_backend(app, mcp).await else {
        return internal_error(503, "unavailable");
    };
    let task = tokio::spawn(async move {
        let mut logs = Vec::new();
        let outcome = run(&backend, backend.limits(), &snap, &call, RESULT_CAP, &mut logs).await;
        drop(backend);
        (outcome, logs)
    });
    // Held until the answer is in: dropping this handler (the caller went away) drops `gone`.
    let answer = task.await;
    drop(gone);
    match answer {
        Ok((outcome, logs)) => {
            for line in logs {
                eprintln!("noevia-server: {line}");
            }
            internal(200, &outcome.to_json())
        }
        Err(_) => internal_error(500, "the call failed"),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn nc_call() -> Call {
        Call::from_json(
            &js_json::parse(
                r#"{"name":"nc_notes_search_notes","serverId":"nc","arguments":{"q":"qa"},"user":"u-qa","workspaceUser":"u-qa","write":false}"#,
            )
            .unwrap(),
        )
        .unwrap()
    }

    fn decision(base: &str, user: &str, secret: &str) -> crate::mcp_nextcloud::Decision {
        crate::mcp_nextcloud::decide(
            Some("u-qa"),
            |_| crate::mcp_nextcloud::Storage::Connection {
                dav: true,
                base_url: base.into(),
                username: user.into(),
                secret: zeroize::Zeroizing::new(secret.as_bytes().to_vec()),
            },
            &crate::mcp_nextcloud::Origins::parse("https://cloud.example.test"),
        )
    }

    #[test]
    fn the_fronts_own_pass_through_is_supplied_and_nothing_else_changes() {
        let call = nc_call();
        assert!(!call.nextcloud_supplied);
        let mut logs = Vec::new();
        let Supplied::Call(next) = supply(
            &call,
            &decision("https://cloud.example.test/dav", "qa", "pw"),
            &mut logs,
        ) else {
            unreachable!()
        };
        assert!(logs.is_empty());
        assert!(next.nextcloud_supplied);
        let headers = next.request.nextcloud.clone().unwrap();
        assert_eq!(
            headers.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
            ["Authorization", "X-Cowork-User-ID"]
        );
        assert_eq!(headers.get(1).map(|h| h.1.as_str()), Some("u-qa"));
        let mut same = next.clone();
        same.request.nextcloud = None;
        same.nextcloud_supplied = false;
        assert_eq!(same, call);
    }

    #[test]
    fn none_and_a_refused_origin_are_supplied_as_none_with_cores_warning() {
        let call = nc_call();
        for (d, warned) in [
            (decision("https://cloud.example.test/dav", "", "pw"), false),
            (decision("https://other.example.test/dav", "qa", "pw"), true),
        ] {
            let mut logs = Vec::new();
            let Supplied::Call(next) = supply(&call, &d, &mut logs) else {
                unreachable!()
            };
            assert!(next.nextcloud_supplied);
            assert_eq!(next.request.nextcloud, None);
            assert_eq!(logs.len(), usize::from(warned), "{logs:?}");
        }
    }

    #[test]
    fn an_unreadable_connection_or_another_accounts_workspace_sends_nothing() {
        for d in [
            crate::mcp_nextcloud::Decision::Unreadable,
            crate::mcp_nextcloud::Decision::OtherAccount,
        ] {
            assert!(matches!(
                supply(&nc_call(), &d, &mut Vec::new()),
                Supplied::Text(t) if t == "ERROR calling nc_notes_search_notes: MCP tools are unavailable right now. Try again in a moment."
            ));
        }
    }

    #[test]
    fn headers_made_for_another_workspace_are_never_supplied() {
        let mut call = nc_call();
        call.request.workspace_user = Some("u-other".into());
        assert!(matches!(
            supply(
                &call,
                &decision("https://cloud.example.test/dav", "qa", "pw"),
                &mut Vec::new()
            ),
            Supplied::Text(_)
        ));
        call.request.workspace_user = None;
        assert!(matches!(
            supply(
                &call,
                &decision("https://cloud.example.test/dav", "qa", "pw"),
                &mut Vec::new()
            ),
            Supplied::Text(_)
        ));
    }

    fn entry(name: &str, server: &str, read_only: Option<bool>) -> Entry {
        Entry {
            name: name.into(),
            server: server.into(),
            tool: JValue::Null,
            read_only,
        }
    }

    fn spec(id: &str, auth: &str, directory: bool) -> ServerSpec {
        ServerSpec {
            id: id.into(),
            url: format!("http://{id}.lan/mcp"),
            auth: auth.into(),
            directory,
            title: None,
            added_by: None,
            token_env: None,
        }
    }

    fn snap(offers: &[(&str, &str)]) -> Snapshot {
        Snapshot {
            offers: offers.iter().map(|(n, s)| entry(n, s, None)).collect(),
            ..Snapshot::default()
        }
    }

    #[test]
    fn offers_are_a_map_by_server_first_seen_last_kept() {
        let s = Snapshot {
            offers: vec![
                entry("t", "b", Some(true)),
                entry("t", "a", None),
                entry("t", "b", Some(false)),
                entry("u", "a", None),
            ],
            ..Snapshot::default()
        };
        let o = offered(&s, "t");
        assert_eq!(o.iter().map(|(id, _)| *id).collect::<Vec<_>>(), ["b", "a"]);
        assert_eq!(o[0].1.read_only, Some(false));
        assert!(offered(&s, "none").is_empty());
    }

    #[test]
    fn a_named_server_takes_only_its_own_offer() {
        let s = snap(&[("t", "a"), ("t", "b"), ("only", "a")]);
        assert_eq!(route(&s, "t", Some("b")), Routed::Server("b".into()));
        assert_eq!(route(&s, "only", Some("a")), Routed::Server("a".into()));
        assert_eq!(
            route(&s, "only", Some("b")),
            Routed::Refused {
                text: "ERROR: unknown tool \"only\" on MCP server \"b\"".into(),
                log: None
            }
        );
        assert_eq!(
            route(&s, "t", Some("")),
            Routed::Refused {
                text: "ERROR: unknown tool \"t\" on MCP server \"\"".into(),
                log: None
            }
        );
    }

    #[test]
    fn without_a_server_two_offers_are_refused_one_is_taken() {
        let s = snap(&[("t", "a"), ("t", "b"), ("t", "a"), ("one", "c")]);
        assert_eq!(
            route(&s, "t", None),
            Routed::Refused {
                text: "ERROR: tool \"t\" is offered by more than one MCP server, so it was not run."
                    .into(),
                log: Some(
                    "[mcp] refused a call to \"t\" without a server: offered by \"a\", \"b\"".into()
                ),
            }
        );
        assert_eq!(route(&s, "one", None), Routed::Server("c".into()));
        assert_eq!(
            route(&s, "gone", None),
            Routed::Refused {
                text: "ERROR: unknown tool \"gone\"".into(),
                log: None
            }
        );
        // One server offering a name twice is one server.
        let twice = snap(&[("t", "a"), ("t", "a")]);
        assert_eq!(route(&twice, "t", None), Routed::Server("a".into()));
    }

    #[test]
    fn a_fixed_caller_takes_the_one_operator_server() {
        let servers = [
            spec("search", "bearer", false),
            spec("second", "bearer", false),
            spec("dir-x", "none", true),
            // An operator id a directory entry also took: the later (directory) one is the server.
            spec("dup", "none", false),
            spec("dup", "none", true),
        ];
        let s = snap(&[
            ("q", "search"),
            ("q", "dir-x"),
            ("two", "search"),
            ("two", "second"),
            ("dironly", "dir-x"),
            ("d", "dup"),
            ("ghost", "unconfigured"),
        ]);
        assert_eq!(
            operator_server_for(&s, &servers, "q"),
            Some("search".into())
        );
        assert_eq!(operator_server_for(&s, &servers, "two"), None);
        assert_eq!(operator_server_for(&s, &servers, "dironly"), None);
        assert_eq!(operator_server_for(&s, &servers, "d"), None);
        assert_eq!(operator_server_for(&s, &servers, "ghost"), None);
        assert_eq!(operator_server_for(&s, &servers, "nothing"), None);
    }

    #[test]
    fn a_routed_body_is_read_strictly() {
        let ok = js_json::parse(
            r#"{"name":"t","serverId":"s","arguments":{"q":1},"user":"u","operator":false}"#,
        )
        .unwrap();
        let c = Call::from_json(&ok).unwrap();
        assert_eq!(
            (c.server.as_deref(), c.operator, c.nextcloud_supplied),
            (Some("s"), false, false)
        );
        assert_eq!(c.request.server, "");
        assert_eq!(c.request.user, "u");
        let with_none =
            js_json::parse(r#"{"name":"t","serverId":null,"nextcloud":null,"operator":true}"#)
                .unwrap();
        let c = Call::from_json(&with_none).unwrap();
        assert_eq!(
            (c.server, c.operator, c.nextcloud_supplied, c.request.nextcloud),
            (None, true, true, None)
        );
        for bad in [
            r#"{"name":"t","server":"s"}"#,
            r#"{"name":"t","serverId":5}"#,
            r#"{"name":"t","operator":"yes"}"#,
            r#"{"serverId":"s"}"#,
            r#"{"name":"t","nextcloud":"x"}"#,
            r#"["name"]"#,
        ] {
            assert!(
                Call::from_json(&js_json::parse(bad).unwrap()).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn only_a_success_is_reduced_and_logged_in_utf16_units() {
        let plain = Answer {
            text: "x".repeat(9000),
            reduce: false,
        };
        assert_eq!(reduced("t", plain, RESULT_CAP), ("x".repeat(9000), None));
        let long = "😀".repeat(5000);
        let (text, log) = reduced(
            "t",
            Answer {
                text: long.clone(),
                reduce: true,
            },
            RESULT_CAP,
        );
        let want = chat_turn::reduce::reduce_tool_result(&long, RESULT_CAP).text;
        assert_eq!(text, want);
        assert_eq!(
            log,
            Some(format!(
                "[tool-result] t: 10000 \u{2192} {} chars",
                want.encode_utf16().count()
            ))
        );
        let short = Answer {
            text: "ok".into(),
            reduce: true,
        };
        assert_eq!(reduced("t", short, RESULT_CAP), ("ok".into(), None));
    }

    #[test]
    fn the_wire_forms() {
        let j = |o: Outcome| js_json::stringify(&o.to_json()).unwrap();
        assert_eq!(j(Outcome::Text("a".into())), r#"{"text":"a"}"#);
        assert_eq!(
            j(Outcome::Thrown(NOT_CONFIGURED.into())),
            r#"{"thrown":"Web search is not configured on this server."}"#
        );
        assert_eq!(
            j(Outcome::NeedsNextcloud {
                server: "nc".into()
            }),
            r#"{"nextcloud":"needed","server":"nc"}"#
        );
    }
}
