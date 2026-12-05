//! noevia-rs#963 (privacy): the composer's Web chip for a chat turn this front relays to core.
//!
//! The native preparation enforces the chip itself (chat-prepare `offer.rs`, noevia-rs#924): chip OFF offers
//! no web egress box. A turn it does not prepare (any `Outcome::Defer`, e.g. an account with a routing mode,
//! and every turn of an account the native executor does not run) is relayed to core's
//! `/internal/chat/turn`, and core reads no chip: its Automatic toolbox step adds the web search box for a
//! message that asks to search, and its tool gate prefetches `tavily_search`. Core has no request field that
//! removes a box (`turnToolboxes` only adds), so the front holds the line where every such call comes back:
//! core runs each MCP tool call through this front (`NOEVIA_RUST_MCP_CALLS`, mcp_call.rs `execute`), and so
//! does the native executor for a turn core hands back.
//!
//! [`mark`] notes the turn, before it is relayed, with the web egress boxes its body rules out
//! (chat-prepare [`web_egress_off`]: chip OFF, or missing and not picked by an older client's
//! `turnToolboxes`, minus a box the message `@` mentions). While a turn of an account is marked, [`refused`]
//! answers a call of that account (or of no account) to a tool of a ruled-out box with the refusal text, and
//! nothing is sent. Calls carry the account, not the turn (core's `/v1/mcp/call` body names no turn), so a
//! second turn of the same account running at the same time (another tab with the chip ON) is refused web
//! egress too until the marked turn ends: fail closed. Turns with the chip ON are never marked.
//!
//! The [`Mark`] is held by the relay and then by core's answer body ([`hold`]). An answer read to its end
//! (core's last event: core calls nothing after it) clears the mark at once; any other end (the client went
//! away, the lease was lost, core failed) keeps it [`GRACE`] longer, since core may have a call already on its
//! way when it notices. A marked answer's `tools_scope` events lose the ruled-out boxes, so the client never
//! shows "Using: Web search" on a chip-OFF turn.
//!
//! Without the front's tool calls ([`enforced`] false) core runs every call itself and nothing here can stop
//! one: a turn with `webChip: false` is refused before it is relayed ([`unenforceable`]), and every other
//! marked turn (an older client that sends no chip) logs that it is relayed unguarded.
//!
//! noevia-rs#976: every NDJSON answer relayed this way also gets `public: true` on a tool result of a positively public
//! tool ([`public_tool`]: offered by a search or Wikipedia box of the curated manifest and by no private-data box, as
//! chat-prepare `is_public_tool_name` reads the turn's boxes), unless it was an applied write or already says. Core's
//! answer for such a turn (a routing mode's cloud route, any other defer) is what the client's Sources row reads.
//!
//! noevia-rs#983 (privacy): the name alone is not enough, since any server the account connects may offer a tool of
//! that name. A result is marked only when every run of that tool in the account's current turn went, through this
//! front ([`ran`], from mcp_call.rs `execute`), to the server of a public curated box and not to a directory server.
//! [`begin`] forgets the account's runs as its turn starts; a tool this front did not run (core ran it itself) is
//! never marked.
use axum::body::{Body, Bytes};
use axum::http::{header, Response, StatusCode};
use chat_prepare::offer::web_egress_off;
use js_json::{wtf16, JValue};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

/// How long a mark outlives an answer that did not end cleanly.
pub const GRACE: Duration = Duration::from_secs(30);

/// What a turn with `webChip: false` is answered when this front cannot keep it off the web.
pub const UNENFORCEABLE: &str = "Web search is off for this message, and this server cannot keep it off the web right now, so it was not sent. Turn Web search on for it, or ask an administrator.";

/// A marked turn: its account, and the web egress boxes it rules out.
type Turn = (String, Vec<&'static str>);
/// The marked turns, by id.
static TURNS: LazyLock<Mutex<HashMap<u64, Turn>>> = LazyLock::new(Mutex::default);
static NEXT: AtomicU64 = AtomicU64::new(0);

/// A relayed turn's note; the account's calls to the boxes it rules out are refused while it is held, and
/// for [`GRACE`] after it is dropped without [`Mark::end`].
#[derive(Debug)]
pub struct Mark {
    id: u64,
    off: Vec<&'static str>,
    chip_off: bool,
    ended: bool,
}

impl Mark {
    /// The body said `webChip: false` (not a missing chip).
    pub fn chip_off(&self) -> bool {
        self.chip_off
    }

    /// The turn is over and core calls nothing more for it: the mark goes now.
    pub fn end(mut self) {
        self.ended = true;
    }
}

impl Drop for Mark {
    fn drop(&mut self) {
        if self.ended {
            turns().remove(&self.id);
            return;
        }
        // A thread, not a task: a runtime that stops would drop the task and keep the mark for good.
        let id = self.id;
        let lingered = std::thread::Builder::new()
            .name("web-chip-grace".into())
            .spawn(move || {
                std::thread::sleep(GRACE);
                turns().remove(&id);
            });
        if lingered.is_err() {
            // No thread to wait with: keeping the mark for good would refuse this account's web calls forever.
            turns().remove(&id);
        }
    }
}

fn turns() -> std::sync::MutexGuard<'static, HashMap<u64, Turn>> {
    TURNS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The curated boxes (mcp_toolbox_manifest.json, the list core's `buildToolboxManifest` starts from).
static BOXES: LazyLock<Vec<JValue>> =
    LazyLock::new(
        || match js_json::parse(include_str!("mcp_toolbox_manifest.json")) {
            Ok(JValue::Arr(boxes)) => boxes,
            _ => Vec::new(),
        },
    );

/// Whether curated box `id` offers tool `name`.
fn offers(id: &str, name: &str) -> bool {
    BOXES
        .iter()
        .filter(|b| b.get("id").as_str() == Some(id))
        .any(|b| match b.get("tools") {
            JValue::Arr(tools) => tools.iter().any(|t| t.as_str() == Some(name)),
            _ => false,
        })
}

/// Where a tool ran: its server's id, `None` for a directory server (one a person adds, whatever its id).
type Origin = Option<String>;
/// noevia-rs#983: the runs of each account's current turn, as (tool name, origin).
type Runs = HashMap<String, Vec<(String, Origin)>>;
static RUNS: LazyLock<Mutex<Runs>> = LazyLock::new(Mutex::default);

fn runs() -> std::sync::MutexGuard<'static, Runs> {
    RUNS.lock().unwrap_or_else(|e| e.into_inner())
}

/// A relayed turn of `user` starts: the runs of its earlier turns are forgotten. A second turn of the same account at
/// the same time forgets the first's too, so that one's results stay unmarked (fail closed).
pub fn begin(user: &str) {
    runs().remove(user);
}

/// This front runs tool `name` of `user` on server `server` (`directory`: a directory server).
pub fn ran(user: &str, name: &str, server: &str, directory: bool) {
    runs()
        .entry(user.to_owned())
        .or_default()
        .push((name.to_owned(), (!directory).then(|| server.to_owned())));
}

/// Whether `user`'s current turn ran `name`, and only on the server of a public curated box.
fn ran_public(user: &str, name: &str) -> bool {
    let public_server = |id: &str| {
        BOXES.iter().any(|b| {
            b.get("id")
                .as_str()
                .is_some_and(|b| chat_prepare::tools_mode::HEALTH_PUBLIC_BOXES.contains(&b))
                && b.get("server").as_str() == Some(id)
        })
    };
    let runs = runs();
    let mut of_name = runs
        .get(user)
        .into_iter()
        .flatten()
        .filter(|(n, _)| n == name)
        .peekable();
    of_name.peek().is_some() && of_name.all(|(_, o)| o.as_deref().is_some_and(public_server))
}

/// Notes a chat turn of `user` with request body `body` before it goes to core. `None` when the body rules
/// out no web egress box (the chip is ON, or every box is `@` mentioned). A body that is not a JSON object
/// is never a turn core runs (its edge refuses it), so it is not marked.
pub fn mark(user: &str, body: &[u8]) -> Option<Mark> {
    let text = std::str::from_utf8(body).ok()?;
    let body = wtf16::parse(text).ok().filter(JValue::is_object)?;
    let message = body.get("message").as_str().unwrap_or("");
    let chip = body.get("webChip").as_bool();
    let off = web_egress_off(chip, body.get("turnToolboxes"), message, &offers);
    if off.is_empty() {
        return None;
    }
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    turns().insert(id, (user.to_owned(), off.clone()));
    Some(Mark {
        id,
        off,
        chip_off: chip == Some(false),
        ended: false,
    })
}

/// The answer to a call of `user` to tool `name` while a marked turn of `user` rules out a box offering
/// it: the text the model gets, with nothing sent. A call that names no account cannot be told apart, so
/// any marked turn rules it out. `None` lets the call run.
pub fn refused(user: &str, name: &str) -> Option<String> {
    let blocked = turns()
        .values()
        .any(|(u, off)| (u == user || user.is_empty()) && off.iter().any(|id| offers(id, name)));
    blocked.then(|| {
        format!(
            "ERROR: {name} was not run: Web search is off for this message (the Web chip), so nothing was sent to the web."
        )
    })
}

/// Whether this front refuses core's web calls: core asks it for every MCP call (`NOEVIA_RUST_MCP_CALLS=1`
/// in a build that runs them). Otherwise core runs them itself.
#[cfg(feature = "rust-storage-reads")]
pub fn enforced(app: &crate::App) -> bool {
    app.config.mcp.calls
}

/// A build without the front's tool calls: core runs every call itself.
#[cfg(not(feature = "rust-storage-reads"))]
pub fn enforced(_app: &crate::App) -> bool {
    false
}

/// The answer to a `webChip: false` turn this front cannot keep off the web ([`UNENFORCEABLE`]).
pub fn unenforceable() -> Response<Body> {
    crate::reply::error(StatusCode::CONFLICT, UNENFORCEABLE, true)
}

/// Core's answer `res` with `mark` (if any) held until its body is done with. NDJSON events pass through with the
/// ruled-out boxes taken out of each `tools_scope`, and a public tool's result of `user`'s turn marked public
/// (noevia-rs#976, #983).
pub fn hold(res: Response<Body>, mark: Option<Mark>, user: &str) -> Response<Body> {
    let ndjson = crate::chat_wire::is_ndjson(res.headers());
    if !ndjson && mark.is_none() {
        return res;
    }
    let mut res = res;
    if ndjson {
        // The events may change length.
        res.headers_mut().remove(header::CONTENT_LENGTH);
    }
    res.map(|body| Body::new(Marked::new(body, mark, ndjson, user)))
}

/// tools-mode.cjs `isPublicToolName` over the curated boxes: offered by a search or Wikipedia box and by no
/// private-data box (the core reader is never public).
fn public_tool(name: &str) -> bool {
    use chat_prepare::tools_mode::{is_private_data_box, HEALTH_PUBLIC_BOXES, PRIVATE_CORE_TOOLS};
    let box_offers = |b: &JValue| match b.get("tools") {
        JValue::Arr(tools) => tools.iter().any(|t| t.as_str() == Some(name)),
        _ => false,
    };
    !PRIVATE_CORE_TOOLS.contains(&name)
        && BOXES.iter().any(|b| {
            b.get("id")
                .as_str()
                .is_some_and(|id| HEALTH_PUBLIC_BOXES.contains(&id))
                && box_offers(b)
        })
        && !BOXES
            .iter()
            .any(|b| b.get("id").as_str().is_some_and(is_private_data_box) && box_offers(b))
}

/// `line` when it is a `tool_result` of a [`public_tool`] that `user`'s turn ran only on a public box's server
/// ([`ran_public`]), does not say whether it is public and was not an applied write: the event with `public: true`
/// (chat.cjs `...(!applied && isPublicTool(tc.name) ? { public: true } : {})`).
fn with_public(line: &str, user: &str) -> Option<String> {
    if !line.contains("tool_result") {
        return None;
    }
    let mut event = wtf16::parse(line.trim_end()).ok()?;
    if event.get("type").as_str() != Some("tool_result")
        || event.get("applied") == &JValue::Bool(true)
        || event.get("public") != &JValue::Undefined
        || !event
            .get("name")
            .as_str()
            .is_some_and(|n| public_tool(n) && ran_public(user, n))
    {
        return None;
    }
    let JValue::Obj(items) = &mut event else {
        return None;
    };
    items.push(("public".into(), JValue::Bool(true)));
    wtf16::stringify(&event)
}

struct Marked {
    body: Body,
    mark: Option<Mark>,
    /// The turn's account (its runs say which results are public).
    user: String,
    /// NDJSON: the bytes of a line not yet complete; `None` for any other answer (passed through).
    pending: Option<Vec<u8>>,
    done: bool,
}

impl Marked {
    fn new(body: Body, mark: Option<Mark>, ndjson: bool, user: &str) -> Marked {
        Marked {
            body,
            mark,
            user: user.to_owned(),
            pending: ndjson.then(Vec::new),
            done: false,
        }
    }

    /// Core's last event was read: the turn is over.
    fn ended(&mut self) {
        self.done = true;
        if let Some(mark) = self.mark.take() {
            mark.end();
        }
    }

    /// The complete lines of `pending` (with `all`, the rest too), each `tools_scope` without the ruled-out
    /// boxes and each public tool's result marked public.
    fn lines(&mut self, all: bool) -> Bytes {
        let Some(pending) = self.pending.as_mut() else {
            return Bytes::new();
        };
        let off: &[&str] = self.mark.as_ref().map_or(&[], |m| m.off.as_slice());
        let user = self.user.as_str();
        let cut = if all {
            pending.len()
        } else {
            pending
                .iter()
                .rposition(|b| *b == b'\n')
                .map_or(0, |i| i + 1)
        };
        let ready: Vec<u8> = pending.drain(..cut).collect();
        let mut out = Vec::with_capacity(ready.len());
        for line in ready.split_inclusive(|b| *b == b'\n') {
            match std::str::from_utf8(line)
                .ok()
                .and_then(|l| scope_without(l, off).or_else(|| with_public(l, user).map(Some)))
            {
                Some(Some(kept)) => {
                    out.extend_from_slice(kept.as_bytes());
                    if line.ends_with(b"\n") {
                        out.push(b'\n');
                    }
                }
                Some(None) => {}
                None => out.extend_from_slice(line),
            }
        }
        Bytes::from(out)
    }
}

/// `line` when it is a `tools_scope` event that names a box in `off`: `Some(None)` when no box is left (the
/// event goes), else the event without them, its text the labels left. `None`: the line stays as it is.
fn scope_without(line: &str, off: &[&str]) -> Option<Option<String>> {
    if !line.contains("tools_scope") {
        return None;
    }
    let mut event = wtf16::parse(line.trim_end()).ok()?;
    if event.get("type").as_str() != Some("tools_scope") {
        return None;
    }
    let JValue::Arr(boxes) = event.get("boxes") else {
        return None;
    };
    let kept: Vec<JValue> = boxes
        .iter()
        .filter(|b| !b.get("id").as_str().is_some_and(|id| off.contains(&id)))
        .cloned()
        .collect();
    if kept.len() == boxes.len() {
        return None;
    }
    if kept.is_empty() {
        return Some(None);
    }
    let text = kept
        .iter()
        .map(|b| {
            b.get("label")
                .as_str()
                .or(b.get("id").as_str())
                .unwrap_or("")
        })
        .collect::<Vec<_>>()
        .join(", ");
    let JValue::Obj(items) = &mut event else {
        return None;
    };
    for (k, v) in items.iter_mut() {
        match k.as_str() {
            "text" => *v = JValue::from(text.clone()),
            "boxes" => *v = JValue::Arr(kept.clone()),
            _ => {}
        }
    }
    Some(wtf16::stringify(&event))
}

impl http_body::Body for Marked {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
        if self.done {
            return Poll::Ready(None);
        }
        loop {
            let frame = match Pin::new(&mut self.body).poll_frame(cx) {
                Poll::Ready(None) => {
                    let rest = self.lines(true);
                    self.ended();
                    return Poll::Ready(
                        (!rest.is_empty()).then(|| Ok(http_body::Frame::data(rest))),
                    );
                }
                Poll::Ready(Some(Ok(frame))) => frame,
                other => return other,
            };
            // A body of known length is not polled past its last frame: its end is known here.
            let last = self.body.is_end_stream();
            if self.pending.is_none() {
                if last {
                    self.ended();
                }
                return Poll::Ready(Some(Ok(frame)));
            }
            match frame.into_data() {
                Ok(data) => {
                    if let Some(pending) = self.pending.as_mut() {
                        pending.extend_from_slice(&data);
                    }
                    let out = self.lines(last);
                    if last {
                        self.ended();
                    }
                    if !out.is_empty() {
                        return Poll::Ready(Some(Ok(http_body::Frame::data(out))));
                    }
                    if last {
                        return Poll::Ready(None);
                    }
                }
                Err(frame) => return Poll::Ready(Some(Ok(frame))),
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.done
    }

    fn size_hint(&self) -> http_body::SizeHint {
        if self.pending.is_some() {
            http_body::SizeHint::default()
        } else {
            self.body.size_hint()
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;

    const USER: &str = "qa-963-unit-user";

    fn body(fields: &str) -> Vec<u8> {
        format!(r#"{{"message":"QA search the web for news",{fields}}}"#).into_bytes()
    }

    #[test]
    fn chip_off_refuses_every_web_tool_of_that_account_until_the_turn_ends() {
        let user = format!("{USER}-off");
        let m = mark(&user, &body(r#""webChip":false"#)).expect("marked");
        assert!(m.chip_off());
        for name in [
            "tavily_search",
            "tavily_extract",
            "tavily_research",
            "tavily_crawl",
            "tavily_map",
        ] {
            assert!(refused(&user, name).is_some(), "{name}");
        }
        // Another account, and a tool of no web box, are not this turn's.
        assert_eq!(refused("qa-963-unit-other", "tavily_search"), None);
        assert_eq!(refused(&user, "project_search"), None);
        m.end();
        assert_eq!(refused(&user, "tavily_search"), None, "the turn ended");
    }

    #[test]
    fn chip_on_is_never_marked() {
        assert!(mark(USER, &body(r#""webChip":true"#)).is_none());
        // An older client with no `webChip` says ON by picking the web search box.
        assert!(mark(USER, &body(r#""turnToolboxes":["web-search"]"#)).is_none());
    }

    #[test]
    fn a_missing_chip_without_the_pick_is_off() {
        let user = format!("{USER}-missing");
        let m = mark(&user, &body(r#""turnToolboxes":[]"#)).expect("marked");
        assert!(!m.chip_off(), "not an explicit OFF");
        assert!(refused(&user, "tavily_search").is_some());
        m.end();
    }

    #[test]
    fn an_at_mention_keeps_only_its_own_box() {
        let user = format!("{USER}-mention");
        let m = mark(
            &user,
            br#"{"message":"QA use @tavily_crawl on the site","webChip":false}"#,
        )
        .expect("web search is still off");
        assert_eq!(refused(&user, "tavily_crawl"), None);
        assert_eq!(refused(&user, "tavily_map"), None);
        assert!(refused(&user, "tavily_search").is_some());
        m.end();
        assert!(mark(
            &user,
            br#"{"message":"@web-search and @web-crawl","webChip":false}"#
        )
        .is_none());
    }

    #[test]
    fn a_call_with_no_account_is_refused_while_any_turn_is_marked() {
        let user = format!("{USER}-anyone");
        let m = mark(&user, &body(r#""webChip":false"#)).expect("marked");
        assert!(refused("", "tavily_search").is_some());
        assert_eq!(refused("", "project_search"), None);
        m.end();
    }

    #[tokio::test]
    async fn an_answer_read_to_its_end_clears_the_mark_at_once() {
        let user = format!("{USER}-held");
        let m = mark(&user, &body(r#""webChip":false"#));
        let res = hold(Response::new(Body::from("{}\n")), m, &user);
        assert!(refused(&user, "tavily_search").is_some(), "held");
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&bytes[..], b"{}\n");
        assert_eq!(refused(&user, "tavily_search"), None, "ended with the body");
    }

    #[tokio::test]
    async fn a_known_length_answer_ends_with_its_last_frame() {
        let user = format!("{USER}-length");
        let res = hold(
            Response::new(Body::from("{\"ok\":true}")),
            mark(&user, &body(r#""webChip":false"#)),
            &user,
        );
        let mut body = res.into_body();
        let first = body.frame().await.unwrap().unwrap();
        assert_eq!(
            first.into_data().unwrap(),
            Bytes::from_static(b"{\"ok\":true}")
        );
        // Hyper stops at the length and drops the body without asking for more.
        assert!(http_body::Body::is_end_stream(&body));
        drop(body);
        assert_eq!(refused(&user, "tavily_search"), None, "ended, not kept");
    }

    #[tokio::test]
    async fn an_answer_dropped_before_its_end_keeps_the_mark() {
        let user = format!("{USER}-left");
        let (mut tx, rx) = http_body_util::channel::Channel::<Bytes, axum::Error>::new(1);
        let m = mark(&user, &body(r#""webChip":false"#));
        let res = hold(Response::new(Body::new(rx)), m, &user);
        tx.send_data(Bytes::from_static(b"{}\n")).await.unwrap();
        let mut body = res.into_body();
        let first = body.frame().await.unwrap().unwrap();
        assert_eq!(first.into_data().unwrap(), Bytes::from_static(b"{}\n"));
        // The client goes away mid-answer: core may still have a call on its way.
        drop(body);
        assert!(
            refused(&user, "tavily_search").is_some(),
            "kept for the grace"
        );
        // A mark dropped before the relay answered (the client left first) is kept too.
        let early = format!("{USER}-early");
        drop(mark(&early, &body_bytes()));
        assert!(refused(&early, "tavily_search").is_some());
    }

    fn body_bytes() -> Vec<u8> {
        body(r#""webChip":false"#)
    }

    #[tokio::test]
    async fn a_marked_answer_shows_no_web_box_in_its_scope() {
        let user = format!("{USER}-scope");
        let scope = r#"{"type":"tools_scope","text":"Core tools, Web search, Web crawl","boxes":[{"id":"core","label":"Core tools","inApp":true},{"id":"web-search","label":"Web search","inApp":false},{"id":"web-crawl","label":"Web crawl","inApp":false}]}"#;
        let only_web = r#"{"type":"tools_scope","text":"Web search","boxes":[{"id":"web-search","label":"Web search","inApp":false}]}"#;
        let (mut tx, rx) = http_body_util::channel::Channel::<Bytes, axum::Error>::new(8);
        let mut res = Response::new(Body::new(rx));
        res.headers_mut().insert(
            header::CONTENT_TYPE,
            "application/x-ndjson".parse().unwrap(),
        );
        let res = hold(res, mark(&user, &body(r#""webChip":false"#)), &user);
        // A line split across frames, a scope with nothing left, and an unrelated line.
        let all = format!(
            "{{\"type\":\"status\",\"text\":\"qa\"}}\n{scope}\n{only_web}\n{{\"type\":\"done\"}}"
        );
        let (a, b) = all.split_at(60);
        let (a, b) = (a.to_owned(), b.to_owned());
        tokio::spawn(async move {
            tx.send_data(Bytes::from(a)).await.unwrap();
            tx.send_data(Bytes::from(b)).await.unwrap();
        });
        let out = res.into_body().collect().await.unwrap().to_bytes();
        let out = std::str::from_utf8(&out).unwrap();
        assert_eq!(
            out,
            "{\"type\":\"status\",\"text\":\"qa\"}\n{\"type\":\"tools_scope\",\"text\":\"Core tools\",\"boxes\":[{\"id\":\"core\",\"label\":\"Core tools\",\"inApp\":true}]}\n{\"type\":\"done\"}"
        );
        assert_eq!(refused(&user, "tavily_search"), None, "ended");
    }

    #[test]
    fn the_manifest_names_the_web_boxes_tools() {
        assert!(offers("web-search", "tavily_search"));
        assert!(offers("web-crawl", "tavily_crawl"));
        assert!(!offers("web-search", "tavily_crawl"));
    }

    /// `lines` as core's NDJSON answer of `user`'s turn, relayed.
    async fn relayed(lines: &[&str], user: &str) -> String {
        let mut res = Response::new(Body::from(lines.join("\n")));
        res.headers_mut().insert(
            header::CONTENT_TYPE,
            "application/x-ndjson".parse().unwrap(),
        );
        let out = hold(res, None, user)
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes();
        String::from_utf8(out.to_vec()).unwrap()
    }

    /// noevia-rs#976: a relayed answer (marked or not) gets `public: true` on a public tool's result only.
    #[tokio::test]
    async fn a_relayed_public_tool_result_is_marked_public() {
        let user = "qa-976-public-user";
        begin(user);
        for name in ["tavily_search", "tavily_crawl", "read_project_file"] {
            ran(
                user,
                name,
                if name == "read_project_file" {
                    "noevia"
                } else {
                    "tavily"
                },
                false,
            );
        }
        let lines = [
            r#"{"type":"tool_result","index":0,"name":"tavily_search","text":"{\"results\":[]}"}"#,
            r#"{"type":"tool_result","index":1,"name":"tavily_search","text":"x","public":true}"#,
            r#"{"type":"tool_result","index":2,"name":"tavily_search","text":"x","applied":true}"#,
            r#"{"type":"tool_result","index":3,"name":"tavily_crawl","text":"x"}"#,
            r#"{"type":"tool_result","index":4,"name":"read_project_file","text":"x"}"#,
            r#"{"type":"done"}"#,
        ];
        let out = relayed(&lines, user).await;
        let out: Vec<&str> = out.lines().collect();
        assert_eq!(
            out[0],
            r#"{"type":"tool_result","index":0,"name":"tavily_search","text":"{\"results\":[]}","public":true}"#
        );
        assert_eq!(
            out[1..],
            lines[1..],
            "already public, an applied write, not a search box, the core reader"
        );
        // Not NDJSON and not marked: the answer as it is.
        let plain = hold(Response::new(Body::from("{}")), None, user);
        assert!(plain.headers().get(header::CONTENT_TYPE).is_none());
    }

    /// noevia-rs#983 (privacy): public goes by where the tool ran, never by its name alone.
    #[tokio::test]
    async fn a_clashing_tool_name_of_another_server_is_not_marked_public() {
        let line =
            r#"{"type":"tool_result","index":0,"name":"tavily_search","text":"QA private note"}"#;
        // A server the person added (a directory server), even one named like the curated one.
        let user = "qa-983-directory-user";
        begin(user);
        ran(user, "tavily_search", "tavily", true);
        assert_eq!(relayed(&[line], user).await, line);
        // Another configured server offering a tool of that name.
        let user = "qa-983-other-server-user";
        begin(user);
        ran(user, "tavily_search", "qa-notes", false);
        assert_eq!(relayed(&[line], user).await, line);
        // One run on the public server and one on another: not marked (fail closed).
        let user = "qa-983-mixed-user";
        begin(user);
        ran(user, "tavily_search", "tavily", false);
        ran(user, "tavily_search", "qa-notes", false);
        assert_eq!(relayed(&[line], user).await, line);
        // Not run by this front at all (core ran it itself): not marked.
        let user = "qa-983-unseen-user";
        begin(user);
        assert_eq!(relayed(&[line], user).await, line);
        // A run of an earlier turn is forgotten when the next begins.
        let user = "qa-983-earlier-turn-user";
        ran(user, "tavily_search", "tavily", false);
        begin(user);
        assert_eq!(relayed(&[line], user).await, line);
        // The public server's run: marked.
        ran(user, "tavily_search", "tavily", false);
        assert!(relayed(&[line], user).await.ends_with(r#","public":true}"#));
    }

    /// noevia-rs#983 F4: a result whose text is one JSON string is marked like any other and its text kept as it is; a
    /// line that is a bare JSON string is no event and passes through.
    #[tokio::test]
    async fn a_bare_json_string_result_is_marked_and_kept() {
        let user = "qa-983-bare-string-user";
        begin(user);
        ran(user, "tavily_search", "tavily", false);
        let result = r#"{"type":"tool_result","index":0,"name":"tavily_search","text":"\"QA \\u00e9 \\ud83d\\ude00\""}"#;
        let bare = r#""tool_result""#;
        let out = relayed(&[result, bare], user).await;
        let out: Vec<&str> = out.lines().collect();
        assert_eq!(
            out[0],
            format!("{}{}", &result[..result.len() - 1], r#","public":true}"#)
        );
        assert_eq!(out[1], bare);
    }

    #[test]
    fn a_body_that_is_not_an_object_is_not_marked() {
        assert!(mark(USER, b"[1]").is_none());
        assert!(mark(USER, b"\xff").is_none());
    }
}
