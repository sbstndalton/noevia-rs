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
use axum::body::{Body, Bytes};
use axum::http::{header, Response, StatusCode};
use chat_prepare::offer::web_egress_off;
use js_json::{wtf16, JValue};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

/// How long a mark outlives an answer that did not end cleanly.
pub const GRACE: Duration = Duration::from_secs(30);

/// What a turn with `webChip: false` is answered when this front cannot keep it off the web.
pub const UNENFORCEABLE: &str = "Web search is off for this message, and this server cannot keep it off the web right now, so it was not sent. Turn Web search on for it, or ask an administrator.";

/// A marked turn: its account, the web egress boxes it rules out, and once its [`Mark`] is dropped without
/// [`Mark::end`], when the mark goes.
struct Turn {
    user: String,
    off: Vec<&'static str>,
    until: Option<Instant>,
}

impl Turn {
    /// The mark still holds at `now`: before its deadline, or no deadline yet (still held).
    fn holds(&self, now: Instant) -> bool {
        self.until.is_none_or(|until| now < until)
    }
}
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
        linger(self.id, Instant::now() + GRACE, &SWEEPER, spawn_thread);
    }
}

/// Starts `run` on a thread of its own.
type Spawn = fn(Box<dyn FnOnce() + Send>) -> std::io::Result<()>;

/// How often the sweeper takes out marks past their deadline.
const SWEEP: Duration = Duration::from_secs(5);

/// The sweeper thread is running (or being started).
static SWEEPER: AtomicBool = AtomicBool::new(false);

fn spawn_thread(run: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("web-chip-sweeper".into())
        .spawn(run)
        .map(drop)
}

/// Keeps mark `id` until `until`, and makes sure the one sweeper runs (`started`, through `spawn`). The deadline
/// is what ends the mark: [`refused`] reads it, so a sweeper that cannot start never lets a mark go early (the
/// guard would fail open); its marks are only kept in memory longer, and the next drop tries again. A thread,
/// not a task: a runtime that stops would drop the task.
fn linger(id: u64, until: Instant, started: &AtomicBool, spawn: Spawn) {
    if let Some(turn) = turns().get_mut(&id) {
        turn.until = Some(until);
    }
    if started.swap(true, Ordering::SeqCst) {
        return;
    }
    let run = spawn(Box::new(|| loop {
        std::thread::sleep(SWEEP);
        sweep(&mut turns(), Instant::now());
    }));
    if run.is_err() {
        started.store(false, Ordering::SeqCst);
    }
}

/// Takes the marks past their deadline at `now` out of `turns`.
fn sweep(turns: &mut HashMap<u64, Turn>, now: Instant) {
    turns.retain(|_, turn| turn.holds(now));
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
    turns().insert(
        id,
        Turn {
            user: user.to_owned(),
            off: off.clone(),
            until: None,
        },
    );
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
    refused_at(user, name, Instant::now())
}

/// [`refused`] at `now`: a mark past its deadline no longer counts, swept or not.
fn refused_at(user: &str, name: &str, now: Instant) -> Option<String> {
    let blocked = turns().values().any(|t| {
        t.holds(now)
            && (t.user == user || user.is_empty())
            && t.off.iter().any(|id| offers(id, name))
    });
    blocked.then(|| refusal(name))
}

/// The text of [`refused`] for tool `name`.
fn refusal(name: &str) -> String {
    format!(
        "ERROR: {name} was not run: Web search is off for this message (the Web chip), so nothing was sent to the web."
    )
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
/// ruled-out boxes taken out of each `tools_scope`, and a public tool's result marked public (noevia-rs#976).
pub fn hold(res: Response<Body>, mark: Option<Mark>) -> Response<Body> {
    let ndjson = crate::chat_wire::is_ndjson(res.headers());
    if !ndjson && mark.is_none() {
        return res;
    }
    let mut res = res;
    if ndjson {
        // The events may change length.
        res.headers_mut().remove(header::CONTENT_LENGTH);
    }
    res.map(|body| Body::new(Marked::new(body, mark, ndjson)))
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

/// `line` when it is a `tool_result` to add to, else `None`:
/// - a [`public_tool`]'s result that does not say whether it is public and was not an applied write gets
///   `public: true` (chat.cjs `...(!applied && isPublicTool(tc.name) ? { public: true } : {})`);
/// - on a `marked` turn, [`refused`]'s answer to the call gets `notRun: true` and `reason: "webOff"`
///   (noevia-rs#989), which the client shows as a call the Web chip kept off the web.
fn with_marks(line: &str, marked: bool) -> Option<String> {
    if !line.contains("tool_result") {
        return None;
    }
    let mut event = wtf16::parse(line.trim_end()).ok()?;
    if event.get("type").as_str() != Some("tool_result") {
        return None;
    }
    let name = event.get("name").as_str().unwrap_or_default().to_owned();
    let public = event.get("applied") != &JValue::Bool(true)
        && event.get("public") == &JValue::Undefined
        && public_tool(&name);
    let web_off = marked
        && event.get("reason") == &JValue::Undefined
        && event.get("text").as_str() == Some(refusal(&name).as_str());
    if !public && !web_off {
        return None;
    }
    let JValue::Obj(items) = &mut event else {
        return None;
    };
    if public {
        items.push(("public".into(), JValue::Bool(true)));
    }
    if web_off {
        items.retain(|(k, _)| k != "notRun");
        items.push(("notRun".into(), JValue::Bool(true)));
        items.push(("reason".into(), JValue::from("webOff".to_owned())));
    }
    wtf16::stringify(&event)
}

struct Marked {
    body: Body,
    mark: Option<Mark>,
    /// NDJSON: the bytes of a line not yet complete; `None` for any other answer (passed through).
    pending: Option<Vec<u8>>,
    done: bool,
}

impl Marked {
    fn new(body: Body, mark: Option<Mark>, ndjson: bool) -> Marked {
        Marked {
            body,
            mark,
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
        let marked = self.mark.is_some();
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
                .and_then(|l| scope_without(l, off).or_else(|| with_marks(l, marked).map(Some)))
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
        let res = hold(Response::new(Body::from("{}\n")), m);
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
        let res = hold(Response::new(Body::new(rx)), m);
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
        let res = hold(res, mark(&user, &body(r#""webChip":false"#)));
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

    /// noevia-rs#976: a relayed answer (marked or not) gets `public: true` on a public tool's result only.
    #[tokio::test]
    async fn a_relayed_public_tool_result_is_marked_public() {
        let lines = [
            r#"{"type":"tool_result","index":0,"name":"tavily_search","text":"{\"results\":[]}"}"#,
            r#"{"type":"tool_result","index":1,"name":"tavily_search","text":"x","public":true}"#,
            r#"{"type":"tool_result","index":2,"name":"tavily_search","text":"x","applied":true}"#,
            r#"{"type":"tool_result","index":3,"name":"tavily_crawl","text":"x"}"#,
            r#"{"type":"tool_result","index":4,"name":"read_project_file","text":"x"}"#,
            r#"{"type":"done"}"#,
        ];
        let mut res = Response::new(Body::from(lines.join("\n")));
        res.headers_mut().insert(
            header::CONTENT_TYPE,
            "application/x-ndjson".parse().unwrap(),
        );
        let out = hold(res, None)
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes();
        let out: Vec<&str> = std::str::from_utf8(&out).unwrap().lines().collect();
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
        let plain = hold(Response::new(Body::from("{}")), None);
        assert!(plain.headers().get(header::CONTENT_TYPE).is_none());
    }

    fn ndjson(lines: &[String]) -> Response<Body> {
        let mut res = Response::new(Body::from(lines.join("\n")));
        res.headers_mut().insert(
            header::CONTENT_TYPE,
            "application/x-ndjson".parse().unwrap(),
        );
        res
    }

    async fn events(res: Response<Body>) -> Vec<JValue> {
        let out = res.into_body().collect().await.unwrap().to_bytes();
        std::str::from_utf8(&out)
            .unwrap()
            .lines()
            .map(|l| wtf16::parse(l).unwrap())
            .collect()
    }

    fn result(index: u32, name: &str, text: &str) -> String {
        wtf16::stringify(&JValue::obj([
            ("type", JValue::from("tool_result".to_owned())),
            ("index", JValue::from(index)),
            ("name", JValue::from(name.to_owned())),
            ("text", JValue::from(text.to_owned())),
        ]))
        .unwrap()
    }

    /// noevia-rs#989: on a chip-OFF turn the refused web call's `tool_result` says `notRun` and why; no other
    /// result does, and a chip-ON (unmarked) turn's results never do.
    #[tokio::test]
    async fn a_chip_off_refusal_is_marked_not_run_for_the_web_chip() {
        let user = format!("{USER}-989");
        let m = mark(&user, &body(r#""webChip":false"#)).expect("marked");
        let text = refused(&user, "tavily_search").expect("refused");
        let lines = vec![
            result(0, "tavily_search", &text),
            result(1, "tavily_search", "{\"results\":[]}"),
            result(2, "read_project_file", "x"),
        ];
        let out = events(hold(ndjson(&lines), Some(m))).await;
        assert_eq!(out[0].get("notRun"), &JValue::Bool(true));
        assert_eq!(out[0].get("reason").as_str(), Some("webOff"));
        assert_eq!(out[0].get("text").as_str(), Some(text.as_str()));
        for (i, e) in out.iter().enumerate().skip(1) {
            assert_eq!(e.get("notRun"), &JValue::Undefined, "{i}");
            assert_eq!(e.get("reason"), &JValue::Undefined, "{i}");
        }
        // Chip ON: the turn is not marked, so nothing is added (the same text included).
        let out = events(hold(ndjson(&lines), None)).await;
        for (i, e) in out.iter().enumerate() {
            assert_eq!(e.get("notRun"), &JValue::Undefined, "{i}");
            assert_eq!(e.get("reason"), &JValue::Undefined, "{i}");
        }
    }

    /// noevia-rs#975: a sweeper thread that cannot start must never let a mark go early (the guard would fail
    /// open); the mark is kept until its deadline and goes then.
    #[test]
    fn a_mark_whose_sweeper_cannot_start_is_kept_until_its_deadline() {
        use std::sync::atomic::AtomicUsize;
        static TRIED: AtomicUsize = AtomicUsize::new(0);
        fn no_thread(_: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
            TRIED.fetch_add(1, Ordering::SeqCst);
            Err(std::io::Error::other("qa-975: no thread"))
        }
        let user = format!("{USER}-975-nothread");
        let m = mark(&user, &body_bytes()).expect("marked");
        let id = m.id;
        std::mem::forget(m);
        let now = Instant::now();
        let until = now + GRACE;
        let started = AtomicBool::new(false);
        linger(id, until, &started, no_thread);
        assert_eq!(TRIED.load(Ordering::SeqCst), 1, "the failure was injected");
        assert!(!started.load(Ordering::SeqCst), "the next drop tries again");
        assert!(
            refused_at(&user, "tavily_search", now).is_some(),
            "kept, not removed early"
        );
        assert!(refused_at(&user, "tavily_search", until - Duration::from_millis(1)).is_some());
        assert_eq!(
            refused_at(&user, "tavily_search", until),
            None,
            "gone at its deadline"
        );
        turns().remove(&id);
    }

    /// noevia-rs#975: dropped marks go at their own deadlines, and one sweeper serves them all.
    #[test]
    fn dropped_marks_expire_at_their_deadlines_with_one_sweeper() {
        use std::sync::atomic::AtomicUsize;
        static STARTS: AtomicUsize = AtomicUsize::new(0);
        fn counted(_: Box<dyn FnOnce() + Send>) -> std::io::Result<()> {
            STARTS.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        let user = format!("{USER}-975-expiry");
        let (a, b) = (
            mark(&user, &body_bytes()).expect("marked"),
            mark(&user, &body_bytes()).expect("marked"),
        );
        let ids = [a.id, b.id];
        std::mem::forget(a);
        std::mem::forget(b);
        let now = Instant::now();
        let started = AtomicBool::new(false);
        linger(ids[0], now + GRACE, &started, counted);
        linger(ids[1], now + 2 * GRACE, &started, counted);
        assert_eq!(
            STARTS.load(Ordering::SeqCst),
            1,
            "one sweeper, started once"
        );
        assert!(refused_at(&user, "tavily_search", now).is_some());
        assert!(
            refused_at(&user, "tavily_search", now + GRACE).is_some(),
            "the later mark is still kept"
        );
        assert_eq!(
            refused_at(&user, "tavily_search", now + 2 * GRACE),
            None,
            "both gone"
        );
        for id in ids {
            turns().remove(&id);
        }
    }

    /// noevia-rs#975: the sweeper takes out only marks past their deadline; a held mark has none.
    #[test]
    fn the_sweep_takes_out_only_marks_past_their_deadline() {
        let now = Instant::now();
        let turn = |until| Turn {
            user: USER.to_owned(),
            off: vec!["web-search"],
            until,
        };
        let mut map = HashMap::from([
            (0, turn(None)),
            (1, turn(Some(now))),
            (2, turn(Some(now + GRACE))),
        ]);
        sweep(&mut map, now);
        let mut left: Vec<u64> = map.keys().copied().collect();
        left.sort_unstable();
        assert_eq!(left, [0, 2]);
        sweep(&mut map, now + GRACE);
        assert_eq!(
            map.keys().copied().collect::<Vec<_>>(),
            [0],
            "held marks stay"
        );
    }

    #[test]
    fn a_body_that_is_not_an_object_is_not_marked() {
        assert!(mark(USER, b"[1]").is_none());
        assert!(mark(USER, b"\xff").is_none());
    }
}
