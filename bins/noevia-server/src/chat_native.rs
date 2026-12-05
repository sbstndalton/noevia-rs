//! The native chat executor (track R8): `POST /api/chat` for the accounts the executor switch names,
//! the turn run by `crates/chat-turn` after core prepared it.
//!
//! [`serve`] relays the turn to core's `/internal/chat/turn` as chat_turn.rs does, with one more header
//! (`x-noevia-chat-handoff`, the per-start secret; any copy the client sent is removed). Core answers a
//! relayed turn as NDJSON (chat port S7, core rust-chat-wire.cjs), runs its preparation as always and,
//! for a turn the native executor can run, ends it with one `prepared` line (rust-chat-native.cjs); any
//! other turn core runs to the end on the same stream. The answer [`serve`] gives chat_turn.rs is that
//! NDJSON body with core's own headers: core's lines as core wrote them until `prepared`, then the lines
//! [`chat_turn::native::run`] writes with [`FrontHost`] (`JSON.stringify(event) + "\n"`, as core's wire
//! writes each event). So chat_wire.rs writes the client's event stream (the headers, the heartbeat, the
//! frames, the checks, the failure frame) and chat_admission.rs holds the gate's lease (S8) for both
//! executors alike; when either drops the body (the client left, or the lease was lost), the native turn
//! sees the client gone. [`chat_turn::after::Saving`] keeps what the turn leaves.
//!
//! Shadow (P7a): `NOEVIA_CHAT_PREPARE` (chat_prepare_shadow.rs) also prepares a handed-off turn natively and
//! logs whether the messages are core's; the turn still runs from core's frame. `NOEVIA_RUST_MODEL_DECIDER`
//! (model_decider.rs) reads a handed-off Automatic turn with the model decider and logs its pick beside core's; when core's
//! decision model did not choose (`route.source` unavailable or timeout), the decider's pick runs the turn.
//!
//! Switch: `NOEVIA_CHAT_EXECUTOR` (config.rs): unset or `node` is today's relay; `native:<user id>,...`
//! names accounts; `native` is everyone. The turn's cards use this front's approval registry (chat port S9,
//! [`approvals`]); its chat-wide grants are core's to check, redeem and revoke (the tool bridges, D17).
//! The Diary space itself (`spaceId: 'diary'`, the companion's own exchange) and a Cowork start are never handed off
//! (chat_turn.rs only calls here for a turn); Diary extras and Diary project turns are (track R16).
//!
//! What the turn needs of this process, and where it comes from:
//! - the client's stream: NDJSON lines into the response body ([`Wire`]), which chat_wire.rs frames (its
//!   5 s keep-alive included); the 4 s partial saver (chat-partial.cjs); the turn record fed with every
//!   event sent;
//! - the engine: the prepared `upstreamUrl`, with the model's admission lease (engine-admission
//!   `Ask::Engine`) on every request;
//! - core, through its loopback bridges (rust-chat-native.cjs): tool runs and Drive write targets, the
//!   model manager's health and load, the template tools gate, the engine-busy signal, the chat title
//!   store, usage and prefill samples (with NOEVIA_RUST_CHAT_SAVES the title store, and with
//!   NOEVIA_RUST_USAGE_WRITES too the usage records, are this process's own: chat_saves.rs);
//! - this process: the account's state files and partial (its workspace directory), the tool policy,
//!   the audit log, the transcript append and the tombstones, and the approval registry (S9); the framing
//!   reasoner, the reasoning trace and the tool gate's log (chat_framing_native.rs).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::Body;
use axum::http::{header, HeaderValue, Response};
use bytes::Bytes;
use chat_turn::after::{Keep, Saving};
use chat_turn::handoff::{Frames, Piece};
use chat_turn::host::{
    Answer, EditTarget, EngineRequest, GateRefusal, Host, Ran, Read, Scrub, Skill, Target, ToolRun,
};
use chat_turn::js;
use chat_turn::native::{self, Helpers, Process};
use chat_turn::prepared::Prepared;
use chat_turn::record::TurnRecord;
use http_body::Frame;
use js_json::{wtf16, JValue};
use tokio::sync::mpsc;

use crate::App;

/// The header core reads to hand the turn off (rust-chat-native.cjs HANDOFF_HEADER).
pub const HANDOFF_HEADER: &str = "x-noevia-chat-handoff";
/// The longest line before the hand-off the turn record reads (an event line past it still passes on).
const OBSERVE_CAP: usize = 1024 * 1024;
/// What the turn record reads of core's lines before the hand-off at most: the preparation sends a handful
/// of events (meta, sources, telemetry, status, warning, tools_scope, route_pending). Past this (a turn core
/// runs itself), nothing more is read; every byte still passes on.
const OBSERVE_TOTAL: usize = 4 * 1024 * 1024;
const OBSERVE_EVENTS: usize = 256;
/// How many of core's bytes may wait in the body before reading core waits for the client (backpressure, as
/// the relay of a Node turn has it through its socket).
const FORWARD_QUEUE: usize = 1024 * 1024;
const BRIDGE_TIMEOUT: Duration = Duration::from_secs(30);
/// Core's step supervisor answers within its own deadline (step-supervision.cjs: at most 2 s); later is `continue`.
const SUPERVISE_TIMEOUT: Duration = Duration::from_secs(10);
/// The reasoning trace's write is awaited at most this long before `done` (the write itself is bounded by the
/// trace cap); later, the reply goes on.
const TRACE_WAIT: Duration = Duration::from_secs(2);
/// Core's grant check for a native turn's write (rust-chat-native.cjs GRANT_PATH; D17).
const GRANT_PATH: &str = "/internal/chat/tools/grant";
/// Core's revoke of the chat's grant (rust-chat-native.cjs REVOKE_PATH; Node's revokeChatGrant).
const REVOKE_PATH: &str = "/internal/chat/tools/revoke";
/// Tool runs can take long (a browser task, a large Drive read); core's own call has no deadline either.
const TOOL_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Which accounts the native executor runs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Switch {
    /// Every turn goes to core, as before (the default).
    #[default]
    Node,
    /// These accounts' turns go native.
    Accounts(Vec<String>),
    /// Every account's.
    All,
}

impl Switch {
    /// `NOEVIA_CHAT_EXECUTOR`: unset, empty or `node`; `native`; `native:<id>,<id>`.
    pub fn parse(value: Option<&str>) -> Result<Switch, String> {
        let v = value.map(str::trim).unwrap_or("");
        match v {
            "" | "node" => Ok(Switch::Node),
            "native" => Ok(Switch::All),
            _ => match v.strip_prefix("native:") {
                Some(list) => {
                    let ids: Vec<String> = list
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect();
                    if ids.is_empty()
                        || ids.iter().any(|id| {
                            id.len() > 64
                                || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                        })
                    {
                        Err(
                            "NOEVIA_CHAT_EXECUTOR: native:<account id>,... needs account ids"
                                .into(),
                        )
                    } else {
                        Ok(Switch::Accounts(ids))
                    }
                }
                None => Err(
                    "NOEVIA_CHAT_EXECUTOR must be node, native or native:<account id>,...".into(),
                ),
            },
        }
    }

    pub fn names(&self, user: &str) -> bool {
        match self {
            Switch::Node => false,
            Switch::All => true,
            Switch::Accounts(ids) => ids.iter().any(|id| id == user),
        }
    }
}

/// What a native turn asks of the chat approval registry (chat port S9's `approval_registry`) for its cards,
/// and the chat's permission binding. The grant check, its redeem and its revoke are core's (D17: Node's
/// `chatWideApproved`, `redeemChatGrant` and `revokeChatGrant` behind the tool bridges), so that Node's
/// revocation epochs and dispatch fence stay the one authority for a write under "Allow for this chat".
pub trait Approvals: Send + Sync {
    /// The chat's permission binding for `scope` (chat.cjs permissionContext), or `None` when it cannot
    /// be verified (store failing, chat moved, deleted or held elsewhere). Blocking (the store's file lock).
    fn binding(&self, user: &str, chat: &str, scope: &str, holder: &JValue) -> Option<JValue>;
    /// Opens the card's question (S9 `openApproval`) before the card is shown: false when it could not be.
    fn open(&self, user: &str, request: &JValue) -> bool;
    /// Waits for the opened question's answer: "approve", "deny", "timeout" or "unavailable", with the time the
    /// registry accepted it ([`CardAnswer::at`]). Dropping the future (the client left) withdraws the question, as
    /// Node's dropped long-poll does (#679).
    fn wait(
        &self,
        user: &str,
        request: &JValue,
    ) -> Pin<Box<dyn std::future::Future<Output = CardAnswer> + Send>>;
    /// Withdraws an opened question the turn will not wait for any more (S9 `cancel`: the turn stopped).
    fn cancel(&self, user: &str, id: &str);
    /// Keeps what the open question's card shows (its `tool_pending` event), so another or a reloaded tab
    /// of the chat can show the card again (#2936, #2490). Nothing by default.
    fn show(&self, _user: &str, _id: &str, _event: &JValue) {}
}

/// A card's answer ([`Approvals::wait`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardAnswer {
    pub outcome: String,
    /// When the registry accepted the answer (ms since the epoch); `None` when none was (a timeout, no question).
    /// noevia-rs#566: a held approval's `turnFence.approvedAt`, so a revoke after the acceptance ends it and a
    /// late delivery of the answer cannot extend it.
    pub at: Option<i64>,
}

impl CardAnswer {
    pub fn new(outcome: &str, at: Option<i64>) -> Self {
        Self {
            outcome: outcome.to_string(),
            at,
        }
    }
}

/// The front's own registry (`App::approvals`) and grant contexts (server-projects chat_move).
struct Registry {
    app: Arc<App>,
}

impl Approvals for Registry {
    fn binding(&self, user: &str, chat: &str, scope: &str, holder: &JValue) -> Option<JValue> {
        use server_projects::chat_move::Holder;
        let start = self.app.config.start_id.as_deref()?;
        let data = self.app.config.data_dir.as_deref()?;
        let canonical = crate::approval_registry::safe_id(chat);
        if canonical.is_empty() || user.is_empty() || scope.is_empty() {
            return None;
        }
        let context = server_projects::chat_move::grant_context(data, user, chat, start).ok()?;
        // chat-grant-context.cjs validate, then permissionContext: a tombstoned chat, or one another holder
        // than the turn's now holds, binds nothing.
        let held_elsewhere = match &context.holder {
            Holder::Absent => false,
            Holder::Free => holder.get("kind").as_str() != Some("free"),
            Holder::Project(id) => {
                holder.get("kind").as_str() != Some("project")
                    || holder.get("id").as_str() != Some(id.as_str())
            }
        };
        if context.tombstoned
            || held_elsewhere
            || context.canonical != canonical
            || context.start != start
        {
            return None;
        }
        let held = match &context.holder {
            Holder::Free => js::obj([("kind", js::s("free"))]),
            Holder::Absent => js::obj([("kind", js::s("absent"))]),
            Holder::Project(id) => js::obj([("kind", js::s("project")), ("id", js::s(id.clone()))]),
        };
        // chat-grant-context.cjs binding(): this key order.
        Some(js::obj([
            ("user", js::s(user)),
            ("canonicalChatId", js::s(canonical.clone())),
            ("scope", js::s(scope)),
            (
                "context",
                js::obj([
                    ("canonicalChatId", js::s(canonical)),
                    ("holder", held),
                    ("generation", js::s(context.generation)),
                    ("start", js::s(context.start)),
                    ("tombstoned", JValue::Bool(false)),
                ]),
            ),
        ]))
    }

    fn open(&self, user: &str, request: &JValue) -> bool {
        question(user, request).is_some_and(|q| self.app.approvals.open(q).is_ok())
    }

    fn wait(
        &self,
        user: &str,
        request: &JValue,
    ) -> Pin<Box<dyn std::future::Future<Output = CardAnswer> + Send>> {
        use crate::approval_registry::Outcome;
        let app = Arc::clone(&self.app);
        let user = user.to_string();
        let id = request.get("id").as_str().unwrap_or("").to_string();
        Box::pin(async move {
            match app.approvals.wait_answered(&user, &id).await {
                Ok((Outcome::Approve, at)) => CardAnswer::new("approve", at),
                Ok((Outcome::Deny, at)) => CardAnswer::new("deny", at),
                Ok((Outcome::Timeout, _)) => CardAnswer::new("timeout", None),
                // A routing answer to a write question, or no such question: not an approval.
                Ok(_) | Err(_) => CardAnswer::new("unavailable", None),
            }
        })
    }

    fn cancel(&self, user: &str, id: &str) {
        self.app.approvals.cancel(user, id);
    }

    fn show(&self, user: &str, id: &str, event: &JValue) {
        if let Ok(event) = serde_json::from_str::<serde_json::Value>(&js::stringify(event)) {
            self.app.approvals.show(user, id, &event);
        }
    }
}

/// The registry question for the gate's card request (`{id, userId, chatId, scope, binding, once}`).
fn question(user: &str, request: &JValue) -> Option<crate::approval_registry::Question> {
    use crate::approval_registry::{Kind, Question};
    let text = |k: &str| request.get(k).as_str().map(str::to_string);
    let binding = match request.get("binding") {
        JValue::Obj(_) => serde_json::from_str(&js::stringify(request.get("binding"))).ok(),
        _ => None,
    };
    Some(Question {
        id: text("id")?,
        user: user.to_string(),
        kind: Kind::Write,
        chat: text("chatId"),
        scope: text("scope").filter(|s| !s.is_empty()),
        binding,
        // #2446: approve_all on a once card approves that call only.
        once: request.get("once") == &JValue::Bool(true),
    })
}

/// Tests only: a process-wide registry stand-in that [`approvals`] returns instead of the front's own.
static INSTALLED: std::sync::RwLock<Option<Arc<dyn Approvals>>> = std::sync::RwLock::new(None);

/// Test-only seam: stores (or with `None` removes) a process-wide [`Approvals`], which [`approvals`] then
/// returns instead of the front's registry, so an end-to-end test can answer recorded cards (a timeout
/// included) at once. Nothing in the binary calls this.
#[doc(hidden)]
pub fn install_approvals(a: Option<Arc<dyn Approvals>>) {
    if let Ok(mut installed) = INSTALLED.write() {
        *installed = a;
    }
}

/// The approvals a native turn uses: the front's registry (chat port S9 is on main), or a test's stand-in.
pub(crate) fn approvals(app: &Arc<App>) -> Arc<dyn Approvals> {
    let installed = INSTALLED.read().ok().and_then(|a| a.clone());
    installed.unwrap_or_else(|| {
        Arc::new(Registry {
            app: Arc::clone(app),
        })
    })
}

/// Whether this turn goes native: the switch names the account and this front can run it.
pub(crate) fn wanted(app: &Arc<App>, user: &str) -> bool {
    app.config.chat_executor.names(user)
}

/// The bytes queued in a [`Wire`] and not yet taken by chat_wire.rs.
#[derive(Default)]
struct Queued {
    bytes: AtomicUsize,
    drained: tokio::sync::Notify,
}

/// The NDJSON body chat_wire.rs reads: core's bytes, then the native turn's lines, ended when the sender goes.
struct Wire(mpsc::UnboundedReceiver<Bytes>, Arc<Queued>);

impl http_body::Body for Wire {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let polled = self.0.poll_recv(cx);
        if let Poll::Ready(Some(b)) = &polled {
            self.1.bytes.fetch_sub(b.len(), Ordering::SeqCst);
            self.1.drained.notify_waiters();
        }
        polled.map(|b| b.map(|b| Ok(Frame::data(b))))
    }
}

/// Queues `b` for the client: false when the client has gone.
fn push(tx: &mpsc::UnboundedSender<Bytes>, queued: &Queued, b: Bytes) -> bool {
    let n = b.len();
    queued.bytes.fetch_add(n, Ordering::SeqCst);
    if tx.send(b).is_err() {
        queued.bytes.fetch_sub(n, Ordering::SeqCst);
        return false;
    }
    true
}

/// Waits while more than [`FORWARD_QUEUE`] bytes wait for the client; false when the client has gone.
async fn room(tx: &mpsc::UnboundedSender<Bytes>, queued: &Queued) -> bool {
    loop {
        let drained = queued.drained.notified();
        if tx.is_closed() {
            return false;
        }
        if queued.bytes.load(Ordering::SeqCst) <= FORWARD_QUEUE {
            return true;
        }
        tokio::select! {
            () = drained => {}
            () = tx.closed() => return false,
        }
    }
}

/// Relays the turn with the hand-off asked for, and runs it natively from the `prepared` frame.
/// `extra` is what chat_turn.rs sends core (token, user, the gate's lease); `relay` sends it.
/// `shadow`: the request body, when the turn is also prepared natively in shadow (chat_prepare_shadow.rs).
/// `detach`: the turn outlives its client (chat_detach.rs, noevia-rs#918).
pub(crate) async fn serve<F, Fut>(
    app: &Arc<App>,
    identity: server_auth::Identity,
    shadow: Option<Bytes>,
    detach: Option<Arc<crate::chat_detach::Detach>>,
    relay: F,
) -> Option<Response<Body>>
where
    F: FnOnce(HeaderValue) -> Fut,
    Fut: std::future::Future<Output = Option<Response<Body>>>,
{
    let mut token = HeaderValue::from_str(app.config.research.front_token()?).ok()?;
    token.set_sensitive(true);
    let approvals = approvals(app);
    let res = relay(token).await?;
    // A JSON refusal, or a core that is not this front's pair (chat_turn.rs answers those).
    if !crate::chat_wire::is_ndjson(res.headers()) {
        return Some(res);
    }
    let (mut parts, core) = res.into_parts();
    // The body is no longer core's own: its length (if core named one) is not this body's.
    parts.headers.remove(header::CONTENT_LENGTH);
    let (tx, rx) = mpsc::unbounded_channel();
    let queued = Arc::new(Queued::default());
    tokio::spawn(drive(
        Arc::clone(app),
        identity,
        core,
        tx,
        Arc::clone(&queued),
        approvals,
        shadow,
        detach,
    ));
    Some(Response::from_parts(parts, Body::new(Wire(rx, queued))))
}

/// A turn prepared natively by [`crate::chat_prepare_native`] (no Core `/internal/chat/turn` relay),
/// checked and ready: `pre_events` are queued on the NDJSON response stream and [`Staged::start`] then
/// runs [`chat_turn::native::run`] through the same [`FrontHost`] and [`Wire`] used for Core
/// hand-offs. Everything that can fail is done (frame read, pre-handoff events queued, response built), nothing has run yet. Dropping it
/// runs nothing; [`Staged::start`] cannot fail. The native preparation stages before a side effect
/// it must not repeat (a new project chat's list entry), so nothing can defer after that effect.
pub(crate) struct Staged {
    app: Arc<App>,
    identity: server_auth::Identity,
    user: String,
    user_dir: PathBuf,
    data_dir: PathBuf,
    tx: mpsc::UnboundedSender<Bytes>,
    queued: Arc<Queued>,
    approvals: Arc<dyn Approvals>,
    pre_events: Vec<JValue>,
    frame: JValue,
    parsed: Prepared,
    res: Response<Body>,
    detach: Option<Arc<crate::chat_detach::Detach>>,
}

pub(crate) fn stage_prepared(
    app: &Arc<App>,
    identity: server_auth::Identity,
    user_dir: PathBuf,
    data_dir: PathBuf,
    pre_events: Vec<JValue>,
    frame: JValue,
    detach: Option<Arc<crate::chat_detach::Detach>>,
) -> Option<Staged> {
    let parsed = Prepared::read(&frame).ok()?;
    let user = identity.user.id.clone();
    let approvals = approvals(app);
    let (tx, rx) = mpsc::unbounded_channel();
    let queued = Arc::new(Queued::default());
    for event in &pre_events {
        let line = format!("{}\n", js::stringify(event));
        if !push(&tx, &queued, Bytes::from(line)) {
            return None;
        }
    }
    let res = Response::builder()
        .status(axum::http::StatusCode::OK)
        .header(header::CONTENT_TYPE, crate::chat_wire::NDJSON_TYPE)
        .body(Body::new(Wire(rx, Arc::clone(&queued))))
        .ok()?;
    Some(Staged {
        app: Arc::clone(app),
        identity,
        user,
        user_dir,
        data_dir,
        tx,
        queued,
        approvals,
        pre_events,
        frame,
        parsed,
        res,
        detach,
    })
}

impl Staged {
    /// Runs the staged turn ([`chat_turn::native::run`] through [`FrontHost`] and [`Wire`]).
    pub(crate) fn start(self) -> Response<Body> {
        // noevia-rs#918: the front runs this turn, so it keeps a detached one's reply; settled before the answer goes
        // out, so it carries the kept header (chat_detach.rs `drain`) and its client is told first.
        if let Some(d) = &self.detach {
            if d.keep() {
                let _ = push(&self.tx, &self.queued, crate::chat_detach::event(true));
            }
        }
        tokio::spawn(drive_prepared(
            self.app,
            self.identity,
            self.user,
            self.user_dir,
            self.data_dir,
            self.tx,
            self.queued,
            self.approvals,
            self.pre_events,
            self.frame,
            self.parsed,
            None,
            self.detach,
        ));
        self.res
    }
}

/// Strips a client's copy of the hand-off header (only the front may ask for one).
pub(crate) fn strip_client_header(headers: &mut axum::http::HeaderMap) {
    headers.remove(HANDOFF_HEADER);
    headers.remove(chat_turn::handoff::HANDOFF_CAPS_HEADER);
}

/// Adds the hand-off header to what chat_turn.rs sends core.
/// The headers that ask core for the hand-off: the secret, and what this executor runs (core keeps a turn
/// needing anything it does not name, such as instruction skills, in Node). With [`RoutedLocal::On`] the caps
/// also name [`ROUTED_LOCAL_CAP`].
///
/// With [`ChatProviders::On`] the caps also name [`PROVIDERS_CAP`] (after everything else), so core hands
/// off a plain provider row's turn, which chat_provider.rs runs (noevia#2996 stage A2). Off, the value is
/// exactly what it was.
///
/// #844 PR-B: with [`ChatEgress::On`] (which config.rs allows only with [`ChatProviders::On`]) the caps also name
/// [`EGRESS_CAP`], last, so core hands off an external row's and a cloud route's turn, which chat_provider.rs cuts and
/// runs with the egress gate. Off, the value is exactly what it was.
pub(crate) fn handoff_headers(
    token: HeaderValue,
    routed_local: RoutedLocal,
    providers: ChatProviders,
    egress: ChatEgress,
) -> [(&'static str, HeaderValue); 2] {
    let caps = match (providers, egress) {
        (ChatProviders::Off, _) => HeaderValue::from_static(routed_local.caps()),
        (ChatProviders::On, ChatEgress::Off) => {
            HeaderValue::from_str(&format!("{},{PROVIDERS_CAP}", routed_local.caps()))
                .unwrap_or_else(|_| HeaderValue::from_static(routed_local.caps()))
        }
        (ChatProviders::On, ChatEgress::On) => HeaderValue::from_str(&format!(
            "{},{PROVIDERS_CAP},{EGRESS_CAP}",
            routed_local.caps()
        ))
        .unwrap_or_else(|_| HeaderValue::from_static(routed_local.caps())),
    };
    [
        (HANDOFF_HEADER, token),
        (chat_turn::handoff::HANDOFF_CAPS_HEADER, caps),
    ]
}

/// The caps token of a front that runs a plain provider row's turn itself (core rust-chat-native.cjs
/// `plainProviderRow`; chat-upstream `refusal::CAP` predicts core's answer with it).
pub const PROVIDERS_CAP: &str = chat_upstream::refusal::CAP;

/// The switch for [`PROVIDERS_CAP`].
pub const PROVIDERS_SWITCH: &str = "NOEVIA_RUST_CHAT_PROVIDERS";

/// Whether the hand-off names [`PROVIDERS_CAP`] (`NOEVIA_RUST_CHAT_PROVIDERS`, config.rs; noevia#2996 stage A2).
///
/// Named, core hands off a plain provider row's turn (non-default, no Inference machine, not external, not
/// the sign-in provider, no route target) and this executor calls the row itself over chat-upstream's
/// provider host, its key read only through provider_key.rs `chat_row_key` (bound keys open only on their
/// own row). Off (the default), every provider row's turn stays in Node, as before.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChatProviders {
    /// Not named (the default).
    #[default]
    Off,
    /// Named.
    On,
}

impl ChatProviders {
    /// `NOEVIA_RUST_CHAT_PROVIDERS`: unset, empty or `0` is off; `1` is on; anything else refuses startup,
    /// and so does `1` in a build without the provider store (`rust-storage-reads`).
    pub fn parse(value: Option<&str>) -> Result<ChatProviders, String> {
        match value.map(str::trim).unwrap_or("") {
            "" | "0" => Ok(ChatProviders::Off),
            "1" if cfg!(feature = "rust-storage-reads") => Ok(ChatProviders::On),
            "1" => Err(format!(
                "{PROVIDERS_SWITCH}=1 needs a build with the provider store (rust-storage-reads)"
            )),
            _ => Err(format!("{PROVIDERS_SWITCH} must be unset, 0 or 1")),
        }
    }
}

/// noevia-rs#957 (rs#956 review finding 2): whether a turn is an egress turn: its frame carries egress facts
/// (`facts`), or its provider row runs with an egress gate (`gated`, an external row or a cloud route). chat-turn
/// `run_gated` refuses a turn where the two disagree, so either one marks it. An egress turn sends every tool call
/// to core's execute bridge, takes no native target lookup, and is refused a call without a turn fence.
fn turn_egress(facts: bool, gated: bool) -> bool {
    facts || gated
}

/// noevia-rs#957: why an egress turn's call (or, noevia-rs#969, its card lookup) without a turn fence was refused.
fn unfenced_text(name: &str) -> String {
    format!(
        "{name} could not be checked against this chat, so it was not run. Nothing was changed."
    )
}

/// noevia-rs#957: the tool answer for an egress turn's call that has no turn fence: not run, nothing sent to core.
fn unfenced(name: &str) -> Ran {
    Ran::Done {
        text: format!("ERROR: {}", unfenced_text(name)),
        failed: true,
        not_run: true,
    }
}

/// #844 PR-B: the caps token of a front that runs an external row's and a cloud route's turns with the egress gate
/// (chat-upstream `refusal::EGRESS_CAP` predicts core's answer with it; lifted only together with [`PROVIDERS_CAP`]).
pub const EGRESS_CAP: &str = chat_upstream::refusal::EGRESS_CAP;

/// The switch for [`EGRESS_CAP`].
pub const EGRESS_SWITCH: &str = "NOEVIA_RUST_CHAT_EGRESS";

/// Whether the hand-off names [`EGRESS_CAP`] (`NOEVIA_RUST_CHAT_EGRESS`, config.rs; #844 PR-B).
///
/// Named, core hands off an external row's turn and a cloud route's turn (never an Inference machine, never the
/// sign-in row) and this executor runs chat.cjs's per-call egress rules, the cloud hold, the private-tools note and
/// the off-box title rule itself (chat-turn `egress`), the row's key read only through provider_key.rs
/// `chat_row_key`. Off (the default), those turns stay in Node, as before.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChatEgress {
    /// Not named (the default).
    #[default]
    Off,
    /// Named.
    On,
}

impl ChatEgress {
    /// `NOEVIA_RUST_CHAT_EGRESS`: unset, empty or `0` is off; `1` is on; anything else refuses startup (the value
    /// is not repeated). config.rs also refuses `1` without `NOEVIA_RUST_CHAT_PROVIDERS=1` and a native executor.
    pub fn parse(value: Option<&str>) -> Result<ChatEgress, String> {
        match value.map(str::trim).unwrap_or("") {
            "" | "0" => Ok(ChatEgress::Off),
            "1" => Ok(ChatEgress::On),
            _ => Err(format!("{EGRESS_SWITCH} must be unset, 0 or 1")),
        }
    }
}

/// The caps token for a turn routing modes kept local (core rust-chat-native.cjs `ROUTED_LOCAL_CAP`;
/// chat-upstream `refusal::ROUTED_LOCAL_CAP` predicts core's answer with it).
pub const ROUTED_LOCAL_CAP: &str = "routed-local";

/// [`chat_turn::handoff::HANDOFF_CAPS`] (whatever it lists) and then [`ROUTED_LOCAL_CAP`], last.
static HANDOFF_CAPS_ROUTED_LOCAL: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| format!("{},{ROUTED_LOCAL_CAP}", chat_turn::handoff::HANDOFF_CAPS));

/// Whether the hand-off names [`ROUTED_LOCAL_CAP`] (`NOEVIA_RUST_CHAT_ROUTED_LOCAL`, config.rs; council p21-1).
///
/// A routing-modes (#778) Automatic turn whose router kept it local runs on the default provider row; core
/// keeps every turn with a route target ('provider'), so today such a turn always runs in Node. Named, core
/// hands off a local route with no cloud row (`routeTargetKept`), which this executor runs as any default-row
/// turn: after core's cut chat.cjs reads the route only to ask whether it is a cloud route (the cloud hold, the
/// title rule, the off-box checks), and the `routing` meta line is core's, sent before the cut. A cloud route
/// stays in Node whatever is named. An older core does not know the token and keeps the turn, as before.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RoutedLocal {
    /// Not named (the default): a routed turn stays in Node.
    #[default]
    Off,
    /// Named.
    On,
}

impl RoutedLocal {
    /// `NOEVIA_RUST_CHAT_ROUTED_LOCAL`: unset, empty or `0` is off; `1` is on; anything else refuses startup.
    pub fn parse(value: Option<&str>) -> Result<RoutedLocal, String> {
        match value.map(str::trim).unwrap_or("") {
            "" | "0" => Ok(RoutedLocal::Off),
            "1" => Ok(RoutedLocal::On),
            _ => Err("NOEVIA_RUST_CHAT_ROUTED_LOCAL must be unset, 0 or 1".into()),
        }
    }

    /// The caps header's value.
    pub fn caps(self) -> &'static str {
        match self {
            RoutedLocal::Off => chat_turn::handoff::HANDOFF_CAPS,
            RoutedLocal::On => HANDOFF_CAPS_ROUTED_LOCAL.as_str(),
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn drive(
    app: Arc<App>,
    identity: server_auth::Identity,
    core: Body,
    tx: mpsc::UnboundedSender<Bytes>,
    queued: Arc<Queued>,
    approvals: Arc<dyn Approvals>,
    shadow: Option<Bytes>,
    detach: Option<Arc<crate::chat_detach::Detach>>,
) {
    use http_body_util::BodyExt;
    let user = identity.user.id.clone();
    let mut frames = Frames::new();
    let mut core = core;
    let mut lines = Lines::default();
    let prepared = loop {
        // The client gone (or the gate's lease lost: chat_admission.rs drops the body) while core is
        // quiet: dropping core's stream here ends its turn, as the relay of a Node turn does (#679).
        let next = tokio::select! {
            f = core.frame() => f,
            () = tx.closed() => {
                journal_after_left(&app, &user, &mut frames, &mut core).await;
                return;
            }
        };
        let Some(frame) = next else {
            break None;
        };
        let Ok(frame) = frame else { break None };
        let Ok(data) = frame.into_data() else {
            continue;
        };
        let mut handed = None;
        let mut gone = false;
        for piece in frames.feed(&data) {
            if gone {
                // The client left (below): a frame already in this chunk handed a Diary journal over, which is
                // finished here (track R16).
                if let Piece::Prepared(p) = piece {
                    Journal::finish_with(&app, &user, journal_handle(&p), Vec::new());
                }
                continue;
            }
            match piece {
                Piece::Forward(bytes) => {
                    lines.feed(&bytes);
                    // The client left: closing core's stream ends its turn, which keeps it (#679).
                    gone = !push(&tx, &queued, Bytes::from(bytes)) || !room(&tx, &queued).await;
                }
                Piece::Prepared(p) => handed = Some(Some(p)),
                Piece::Unreadable => handed = Some(None),
            }
        }
        if gone {
            return;
        }
        if let Some(h) = handed {
            break h;
        }
    };
    if !frames.handed_off() {
        // Core ran the turn itself (or its stream broke): what it held back goes on, chat_wire.rs judges it.
        // Not this front's to keep: its client leaving ends it, detached or not, and it is told so (chat_detach.rs).
        if let Some(d) = &detach {
            if d.disown() {
                let _ = push(&tx, &queued, crate::chat_detach::event(false));
            }
        }
        let rest = frames.rest();
        if !rest.is_empty() {
            let _ = push(&tx, &queued, Bytes::from(rest));
        }
        return;
    }
    let forwarded = lines.events;
    drop(core);
    let failed = |tx: &mpsc::UnboundedSender<Bytes>| {
        let e = js::obj([
            ("type", js::s("error")),
            ("text", js::s(native::FAILED_TEXT)),
        ]);
        let _ = tx.send(Bytes::from(format!("{}\n", js::stringify(&e))));
    };
    let Some(frame) = prepared else {
        eprintln!("chat native: core's prepared frame does not parse");
        return failed(&tx);
    };
    let p = match Prepared::read(&frame) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("chat native: {}", e.0);
            Journal::fail(&app, &user, journal_handle(&frame));
            return failed(&tx);
        }
    };
    let Some(data_dir) = app.config.data_dir.clone() else {
        Journal::fail(&app, &user, p.diary_journal.clone());
        return failed(&tx);
    };
    let Ok(user_dir) = server_projects::store::user_dir(&data_dir, &user) else {
        Journal::fail(&app, &user, p.diary_journal.clone());
        return failed(&tx);
    };
    drive_prepared(
        app, identity, user, user_dir, data_dir, tx, queued, approvals, forwarded, frame, p,
        shadow, detach,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn drive_prepared(
    app: Arc<App>,
    identity: server_auth::Identity,
    user: String,
    user_dir: PathBuf,
    data_dir: PathBuf,
    tx: mpsc::UnboundedSender<Bytes>,
    queued: Arc<Queued>,
    approvals: Arc<dyn Approvals>,
    forwarded: Vec<JValue>,
    frame: JValue,
    mut p: Prepared,
    shadow: Option<Bytes>,
    detach: Option<Arc<crate::chat_detach::Detach>>,
) {
    // noevia-rs#918: the front runs this turn, so it keeps the reply of a detached one (told once: a staged turn
    // was settled as it started).
    if let Some(d) = &detach {
        if d.keep() {
            let _ = push(&tx, &queued, crate::chat_detach::event(true));
        }
    }
    // Track R8 P7a: the same turn prepared natively beside core's frame, compared and logged only.
    // The model decider reads the same turn beside core's pick (NOEVIA_RUST_MODEL_DECIDER; logged only).
    // Row 53: when core's decision model did not choose (not configured, not loaded, unreachable, or late), the
    // decider's pick runs the turn instead; otherwise it is only read beside core's.
    crate::model_decider::apply(&app, user_dir.clone(), &frame, &mut p).await;
    crate::model_decider::spawn(&app, user_dir.clone(), &frame);
    if let Some(body) = shadow {
        crate::chat_prepare_shadow::spawn(Arc::clone(&app), user_dir.clone(), body, frame);
    }
    // noevia#2996 stage A2: a plain provider row's turn (chat_provider.rs), only from a front that named
    // `providers` (NOEVIA_RUST_CHAT_PROVIDERS); every other frame runs on the front's host as before.
    // The request's identity binds the egress gate's storage projection (chat_provider.rs).
    #[cfg(not(feature = "rust-storage-reads"))]
    let _ = &identity;
    #[cfg(feature = "rust-storage-reads")]
    let provider = {
        let offered = app.config.chat_providers == ChatProviders::On;
        let egress = app.config.chat_egress == ChatEgress::On;
        match crate::chat_provider::setup(&app, offered, egress, &data_dir, &identity, &p).await {
            crate::chat_provider::Setup::Plain => None,
            crate::chat_provider::Setup::Refused => {
                Journal::fail(&app, &user, p.diary_journal.clone());
                let e = js::obj([
                    ("type", js::s("error")),
                    ("text", js::s(native::FAILED_TEXT)),
                ]);
                let _ = tx.send(Bytes::from(format!("{}\n", js::stringify(&e))));
                return;
            }
            // noevia-rs#953: the row's address failed the address rules; nothing was sent to it.
            crate::chat_provider::Setup::AddressRefused(text) => {
                Journal::fail(&app, &user, p.diary_journal.clone());
                let e = js::obj([("type", js::s("error")), ("text", js::s(text))]);
                let _ = tx.send(Bytes::from(format!("{}\n", js::stringify(&e))));
                return;
            }
            crate::chat_provider::Setup::Provider(turn) => Some(turn),
        }
    };
    // noevia-rs#937: a turn with egress facts or an egress gate sends every tool call to core's execute bridge.
    #[cfg(feature = "rust-storage-reads")]
    let egress = turn_egress(
        p.egress.is_some(),
        provider.as_ref().is_some_and(|turn| turn.egress_gated()),
    );
    #[cfg(not(feature = "rust-storage-reads"))]
    let egress = turn_egress(p.egress.is_some(), false);
    // noevia#2996 R2: a turn on the default row whose deployment has a key sends it as its bearer, read
    // through provider_key.rs `chat_row_key`, with a client that follows no redirect (Node's
    // `redirect: 'error'`), so the key never follows a 3xx elsewhere.
    #[cfg(feature = "rust-storage-reads")]
    let default_key = provider.is_none().then(|| {
        crate::chat_provider::DefaultKey::for_turn(
            app.config.chat_providers == ChatProviders::On,
            &p,
        )
    });
    #[cfg(feature = "rust-storage-reads")]
    let default_key = default_key.flatten();
    #[cfg(feature = "rust-storage-reads")]
    let client = match (&provider, &default_key) {
        (Some(turn), _) => turn.client(),
        (None, Some(_)) => {
            let Some(c) = crate::chat_provider::provider_client() else {
                eprintln!(
                    "chat native: default-row turn not run: {}",
                    crate::chat_provider::NO_CLIENT
                );
                Journal::fail(&app, &user, p.diary_journal.clone());
                let e = js::obj([
                    ("type", js::s("error")),
                    ("text", js::s(native::FAILED_TEXT)),
                ]);
                let _ = tx.send(Bytes::from(format!("{}\n", js::stringify(&e))));
                return;
            };
            c
        }
        (None, None) => engine_client(),
    };
    #[cfg(not(feature = "rust-storage-reads"))]
    let client = engine_client();
    // #2936: where this turn's user message sits in the transcript when the turn starts; a card answered
    // after the client left runs only while the transcript still ends there (same length, same entry).
    let answers = match p
        .record
        .then(|| p.title.chat_id.clone())
        .filter(|c| !c.is_empty())
    {
        Some(c) => {
            let mark = TurnMark::start(&user, &c);
            let (d, u, cc, m) = (data_dir.clone(), user.clone(), c.clone(), p.message.clone());
            let at = tokio::task::spawn_blocking(move || ends_with_user(&d, &u, &cc, &m))
                .await
                .ok()
                .flatten();
            Some((c, p.message.clone(), at, mark))
        }
        None => None,
    };
    let host = Arc::new(FrontHost {
        app: Arc::clone(&app),
        user,
        user_dir,
        data_dir,
        tx,
        queued,
        saving: Mutex::new(Saving::new(TurnRecord::new(crate::identity::now_ms))),
        partial: PartialGate::default(),
        journal: OnceLock::new(),
        lease: Mutex::new(None),
        lease_token: Mutex::new(None),
        lease_model: Mutex::new(None),
        approvals,
        client,
        #[cfg(feature = "rust-storage-reads")]
        default_key,
        hold: tokio::sync::watch::Sender::new(false),
        answers,
        turn_fence: p.turn_fence.clone(),
        approved_at: AtomicI64::new(0),
        egress,
        detach: detach.clone(),
    });
    for v in &forwarded {
        host.observe(v, false);
    }
    // chat.cjs partialId: the chat's safe id; one with nothing left saves no partial.
    let chat = p
        .record
        .then(|| p.chat_id.clone())
        .flatten()
        .filter(|c| !chat_turn::after::safe_chat_id(c).is_empty());
    if let Some(c) = &chat {
        // What core's saver left at the cut; the 4 s saver below goes on (noevia#2750: this once ended it).
        clear_partial(&host.user_dir, &chat_turn::after::safe_chat_id(c));
    }
    // Track R16: a Diary extras preparation's recovery journal, fed every event from here on.
    if let Some(handle) = &p.diary_journal {
        let journal = Journal::start(Arc::clone(&host.app), host.user.clone(), handle.clone());
        let _ = host.journal.set(journal);
    }
    let ticks = tokio::spawn(ticks(Arc::clone(&host), chat.clone()));
    // Node's `close` handler gives the lease back the moment the client leaves, before the turn's
    // own end (the audit, the tool-use count and the save come after it).
    let watcher = {
        let host = Arc::clone(&host);
        tokio::spawn(async move {
            closed(&host.tx).await;
            host.release_lease();
        })
    };
    let process = process();
    let helpers = helpers();
    #[cfg(feature = "rust-storage-reads")]
    let ended = match provider {
        None => native::run(&*host, process, &helpers, &p).await,
        Some(turn) => match (*turn).run(&*host, process, &helpers, &p).await {
            Ok(ended) => ended,
            Err(e) => {
                // plan() only cuts what ProviderHost takes; refused all the same if they ever differ.
                eprintln!("chat native: provider turn not run: {e:?}");
                host.emit(&js::obj([
                    ("type", js::s("error")),
                    ("text", js::s(native::FAILED_TEXT)),
                ]));
                native::Ended::Error
            }
        },
    };
    #[cfg(not(feature = "rust-storage-reads"))]
    let ended = native::run(&*host, process, &helpers, &p).await;
    ticks.abort();
    // A tick already writing may outlive the abort: the gate holds the turn's end until it is done (review F1).
    let _ = ticks.await;
    watcher.abort();
    // handleChatTurn's finally finishes the Diary journal first (track R16).
    if let Some(journal) = host.journal.get() {
        journal.finish().await;
    }
    let left = matches!(ended, native::Ended::Left) || host.left();
    // noevia-rs#918: a detached turn's client left only by an explicit Stop (chat_detach.rs); otherwise the front
    // keeps its finished reply, whether or not the client is still there.
    let client = if left {
        // noevia-rs#974: an explicit Stop keeps the reply so far as the client's own Stop does (`stopped`), not as
        // interrupted.
        if detach.as_ref().is_some_and(|d| d.stopped()) {
            chat_turn::after::Client::Stopped
        } else {
            chat_turn::after::Client::Left
        }
    } else if detach.is_some() {
        // Review m5: a detached turn that did not end on `done` keeps its reply so far, marked interrupted.
        chat_turn::after::Client::Detached {
            done: matches!(ended, native::Ended::Done),
        }
    } else {
        chat_turn::after::Client::Stayed
    };
    let keep = Arc::clone(&host);
    let message = p.message.clone();
    // handleChatTurn's finally reads `body.chatId` (the title's chatId: the request's own id when it is
    // text), not chat.cjs's chatId, which a new project chat gets made up for it.
    let turn_chat = Some(p.title.chat_id.clone()).filter(|c| !c.is_empty());
    let record = p.record;
    let _ = tokio::task::spawn_blocking(move || {
        if let Ok(saving) = keep.saving.lock() {
            saving.finish(
                &*keep,
                turn_chat.as_deref(),
                record,
                &message,
                client,
                crate::identity::now_ms(),
            );
        }
    })
    .await;
}

/// The partial saver (4 s) while the native part runs (chat_wire.rs writes the keep-alive).
async fn ticks(host: Arc<FrontHost>, chat: Option<String>) {
    let Some(c) = chat else { return };
    let mut save = tokio::time::interval(Duration::from_secs(4));
    save.tick().await;
    loop {
        save.tick().await;
        if host.left() {
            return;
        }
        let entry = host
            .saving
            .lock()
            .ok()
            .and_then(|s| s.record.partial_entry());
        if let Some(entry) = entry {
            let mut file = chat_turn::record::partial_file(&entry, crate::identity::now_ms());
            if let Some(start) = host.app.config.start_id.clone() {
                js::set(&mut file, "running", js::obj([("start", js::s(start))]));
            }
            let (h, safe) = (Arc::clone(&host), chat_turn::after::safe_chat_id(&c));
            let _ = tokio::task::spawn_blocking(move || h.tick_partial(&safe, &file)).await;
        }
    }
}

/// Core's lines before the hand-off, read for the turn record (object lines only; a line longer than
/// [`OBSERVE_CAP`] is not read, it still passes on).
#[derive(Default)]
struct Lines {
    held: Vec<u8>,
    skipping: bool,
    read: usize,
    full: bool,
    events: Vec<JValue>,
}

impl Lines {
    fn feed(&mut self, bytes: &[u8]) {
        if self.full {
            return;
        }
        self.read += bytes.len();
        if self.read > OBSERVE_TOTAL || self.events.len() >= OBSERVE_EVENTS {
            // Core is running the turn itself: its lines are not the hand-off's.
            self.full = true;
            self.held = Vec::new();
            return;
        }
        let mut rest = bytes;
        while !rest.is_empty() {
            let end = rest.iter().position(|b| *b == b'\n');
            let take = end.map_or(rest.len(), |at| at + 1);
            let (part, after) = rest.split_at(take);
            rest = after;
            if !self.skipping {
                self.held.extend_from_slice(part);
                if self.held.len() > OBSERVE_CAP {
                    self.held = Vec::new();
                    self.skipping = true;
                }
            }
            if end.is_some() {
                if !self.skipping {
                    let line = std::mem::take(&mut self.held);
                    let text = line.strip_suffix(b"\n").unwrap_or(&line);
                    if let Some(v) = std::str::from_utf8(text)
                        .ok()
                        .and_then(|t| wtf16::parse(t).ok())
                        .filter(|v| matches!(v, JValue::Obj(_)))
                    {
                        self.events.push(v);
                    }
                }
                self.skipping = false;
            }
        }
    }
}

/// One client for every native turn's engine calls; like Node's fetch it takes no proxy from the environment.
fn engine_client() -> reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .no_proxy()
                .build()
                .unwrap_or_else(|_| reqwest::Client::new())
        })
        .clone()
}

fn process() -> &'static Process {
    static PROCESS: std::sync::OnceLock<Process> = std::sync::OnceLock::new();
    PROCESS.get_or_init(Process::default)
}

fn helpers() -> Helpers<'static> {
    Helpers {
        clean_search_args: &|n, a| chat_turn::helpers::clean_search_args(n, a).into_owned(),
        announces_tool_action: &chat_turn::helpers::announces_tool_action,
        announced_note: chat_turn::helpers::ANNOUNCED_NOTE,
        reduce_tool_result: &|t, cap| chat_turn::reduce::reduce_tool_result(t, cap).text,
        source_links: &chat_turn::helpers::source_links,
        fallback_text: &|s| chat_turn::helpers::fallback_text(s),
        final_answer_note: chat_turn::helpers::FINAL_ANSWER_NOTE,
        // core's TOOL_RESULT_CAP (toolboxes.cjs), the model's copy of a tool result.
        tool_result_cap: 8000,
    }
}

/// The 4 s partial saver's gate (review F1): its ticks write until the turn's end has kept or cleared the
/// partial, never after. Only the end closes it; the start of the turn only clears what core left (noevia#2750).
#[derive(Default)]
struct PartialGate(Mutex<bool>);

impl PartialGate {
    /// Runs `write` unless the turn's end came first (under the gate's lock, so the end cannot come between).
    fn tick(&self, write: impl FnOnce()) {
        let Ok(ended) = self.0.lock() else {
            return;
        };
        if !*ended {
            write();
        }
    }

    /// The turn's end: `then` runs under the lock, and no tick writes after it.
    fn end(&self, then: impl FnOnce()) {
        let mut ended = self.0.lock().unwrap_or_else(|e| e.into_inner());
        *ended = true;
        then();
    }
}

/// core's diary-journal op (rust-chat-native.cjs, track R16).
const JOURNAL_PATH: &str = "/internal/chat/native/diary-journal";
/// The most events one journal call carries (core takes up to 10000; a tool result is at most 8000 units).
const JOURNAL_BATCH: usize = 256;
/// How long the turn's end waits for the journal's last call.
const JOURNAL_FINISH: Duration = Duration::from_secs(3);
/// How long a client gone before the hand-off leaves core's stream open for a frame already on the way.
const JOURNAL_LEFT: Duration = Duration::from_millis(100);

enum JournalItem {
    Event(JValue),
    Finish,
}

/// Track R16: a Diary extras preparation's recovery journal (core diary-jobs.cjs), held by core under the frame's
/// handle (rust-chat-journal.cjs). Every event the turn sends goes to it in order, as chat.cjs `send` feeds it, through
/// core's diary-journal op: one call at a time, each with what came while the last one ran. The turn's end finishes
/// it. A call that fails stops the feeding, and the finish is still sent (without the events since): a record whose
/// events were lost reads `uncertain` (diary-jobs.cjs finish).
struct Journal {
    tx: mpsc::UnboundedSender<JournalItem>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Journal {
    fn start(app: Arc<App>, user: String, handle: String) -> Journal {
        let (tx, mut rx) = mpsc::unbounded_channel::<JournalItem>();
        let task = tokio::spawn(async move {
            let mut live = true;
            while let Some(first) = rx.recv().await {
                let mut events = Vec::new();
                let mut finish = false;
                let mut next = Some(first);
                while let Some(item) = next.take() {
                    match item {
                        JournalItem::Event(e) => events.push(e),
                        JournalItem::Finish => finish = true,
                    }
                    if !finish && events.len() < JOURNAL_BATCH {
                        next = rx.try_recv().ok();
                    }
                }
                if !live && finish {
                    events.clear();
                }
                if live || finish {
                    let body = js::obj([
                        ("user", js::s(user.clone())),
                        ("handle", js::s(handle.clone())),
                        ("events", JValue::Arr(events)),
                        ("finish", JValue::Bool(finish)),
                    ]);
                    let answer = app
                        .config
                        .research
                        .node_call_text(JOURNAL_PATH, js::stringify(&body), BRIDGE_TIMEOUT)
                        .await;
                    if !matches!(answer, Some((204, _))) {
                        eprintln!(
                            "chat native: the Diary journal stopped (status {:?})",
                            answer.map(|(s, _)| s)
                        );
                        live = false;
                    }
                }
                if finish {
                    break;
                }
            }
        });
        Journal {
            tx,
            task: Mutex::new(Some(task)),
        }
    }

    fn event(&self, event: &JValue) {
        let _ = self.tx.send(JournalItem::Event(event.clone()));
    }

    /// A turn that ends before it runs (the frame unreadable, no account folder): the client got the failure text,
    /// so the journal gets it too and is finished, as chat.cjs would journal its own error.
    fn fail(app: &Arc<App>, user: &str, handle: Option<String>) {
        let error = js::obj([
            ("type", js::s("error")),
            ("text", js::s(native::FAILED_TEXT)),
        ]);
        Journal::finish_with(app, user, handle, vec![error]);
    }

    /// One call: `events`, then the journal's finish (a turn that never ran here). Its answer is not waited for.
    fn finish_with(app: &Arc<App>, user: &str, handle: Option<String>, events: Vec<JValue>) {
        let Some(handle) = handle else { return };
        let body = js::obj([
            ("user", js::s(user)),
            ("handle", js::s(handle)),
            ("events", JValue::Arr(events)),
            ("finish", JValue::Bool(true)),
        ]);
        let app = Arc::clone(app);
        tokio::spawn(async move {
            let _ = app
                .config
                .research
                .node_call_text(JOURNAL_PATH, js::stringify(&body), BRIDGE_TIMEOUT)
                .await;
        });
    }

    /// The turn's end: what is left, then the journal's finish (waited for, at most [`JOURNAL_FINISH`]).
    async fn finish(&self) {
        let _ = self.tx.send(JournalItem::Finish);
        let task = self.task.lock().ok().and_then(|mut t| t.take());
        if let Some(task) = task {
            let _ = tokio::time::timeout(JOURNAL_FINISH, task).await;
        }
    }
}

/// The client left while core was still preparing (#679: dropping core's stream ends its turn). Core may have
/// handed the turn off just then, a Diary journal with it (its frame already on the way): what core sent within a
/// moment is read for that frame, and its journal is finished, as Node's turn would end it (track R16).
async fn journal_after_left(app: &Arc<App>, user: &str, frames: &mut Frames, core: &mut Body) {
    use http_body_util::BodyExt;
    let deadline = tokio::time::sleep(JOURNAL_LEFT);
    tokio::pin!(deadline);
    loop {
        let next = tokio::select! {
            f = core.frame() => f,
            () = &mut deadline => return,
        };
        let Some(Ok(frame)) = next else { return };
        let Ok(data) = frame.into_data() else {
            continue;
        };
        for piece in frames.feed(&data) {
            match piece {
                Piece::Prepared(p) => {
                    return Journal::finish_with(app, user, journal_handle(&p), Vec::new());
                }
                Piece::Unreadable => return,
                Piece::Forward(_) => {}
            }
        }
    }
}

/// The journal handle of a frame [`Prepared::read`] refused, when it names one.
fn journal_handle(frame: &JValue) -> Option<String> {
    frame
        .get("turn")
        .get("diaryJournal")
        .as_str()
        .filter(|h| h.len() == 32 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .map(str::to_string)
}

/// chat-partial.cjs endPartial (sbstndalton/noevia#2146): a finished reply's partial is removed; one that cannot be
/// removed loses its `running` marker instead, so the history route does not take it for a reply still running here
/// (now that the 4 s saver writes that marker again, noevia#2750).
fn end_partial_file(user_dir: &Path, chat: &str) {
    let path = server_projects::partial::file_for(user_dir, chat);
    match std::fs::remove_file(&path) {
        Ok(()) => return,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => eprintln!(
            "chat native: could not remove a finished reply's partial; rewriting it without the running marker: {e}"
        ),
    }
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    let Ok(JValue::Obj(items)) = wtf16::parse(&text) else {
        return;
    };
    if !items.iter().any(|(k, _)| k == "running") {
        return;
    }
    let ended = JValue::Obj(items.into_iter().filter(|(k, _)| k != "running").collect());
    write_unmarked(&path, &js::stringify(&ended));
}

/// chat-partial.cjs writeUnmarked: atomically when the folder allows it, else in place. False when neither worked.
fn write_unmarked(path: &Path, text: &str) -> bool {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if crate::gdrive::write_atomic(path, text).is_ok() {
        return true;
    }
    match std::fs::write(path, text) {
        Ok(()) => true,
        Err(e) => {
            eprintln!("chat native: could not rewrite a finished reply's partial either; its running marker stays: {e}");
            false
        }
    }
}

/// Removes a chat's partial file (chat-partial.cjs clearPartial, at the start of a turn).
fn clear_partial(user_dir: &Path, chat: &str) {
    let path = server_projects::partial::file_for(user_dir, chat);
    if std::fs::remove_file(&path).is_err() && path.exists() {
        eprintln!("chat native: could not remove a finished reply's partial");
    }
}

/// One native turn's side of this process.
pub(crate) struct FrontHost {
    app: Arc<App>,
    user: String,
    user_dir: PathBuf,
    data_dir: PathBuf,
    tx: mpsc::UnboundedSender<Bytes>,
    queued: Arc<Queued>,
    saving: Mutex<Saving>,
    /// Closed by the turn's end: a partial tick that comes later writes nothing (review F1).
    partial: PartialGate,
    /// A Diary extras preparation's recovery journal (track R16), set once at the turn's start.
    journal: OnceLock<Journal>,
    lease: Mutex<Option<engine_admission::Lease>>,
    /// The turn's `x-noevia-lease` value, as [`Host::lease`] returned it (the load bridge carries it).
    lease_token: Mutex<Option<String>>,
    /// The model the turn's lease was taken for: a lease the gate no longer knows is taken again for it.
    lease_model: Mutex<Option<String>>,
    approvals: Arc<dyn Approvals>,
    client: reqwest::Client,
    /// noevia#2996 R2: the default row's deployment key for this turn's `upstreamUrl` (switch on only).
    #[cfg(feature = "rust-storage-reads")]
    default_key: Option<crate::chat_provider::DefaultKey>,
    /// True while the turn waits on an open card, and then runs the call it approves, after its client
    /// left (#2936, #2490): the turn is not "left" meanwhile. Cleared once that call ran or was refused.
    hold: tokio::sync::watch::Sender<bool>,
    /// The saved chat, the user message this turn answers and the transcript's length when the turn
    /// started with that message as its last entry (`None`: the turn keeps no record). A card answered
    /// after the client left runs only while the transcript still has that length and ends with it.
    /// The [`TurnMark`] says whether a newer native turn started in that chat since (any retry, regenerate or
    /// resend, whatever its text).
    answers: Option<(String, String, Option<usize>, Arc<TurnMark>)>,
    /// noevia-rs#566: core's newest-turn token for the chat (prepared `chat.turnFence`). A held call carries it to
    /// core's execute bridge, which refuses the call, up to its outbound write, once a newer turn started in the chat
    /// or the chat was deleted: the front's own checks ([`Self::held_call_current`]) end before the call is sent.
    turn_fence: Option<String>,
    /// noevia-rs#566: when the held card was approved (ms since the epoch, 0: none). A held call carries it to core
    /// (`turnFence.approvedAt`), which refuses it once that approval expired or the chat's grants were revoked since.
    approved_at: AtomicI64,
    /// noevia-rs#937: the turn carries egress facts or runs with an egress gate (a handed-off external row or a
    /// cloud route). None of its calls is answered by a tool this front runs itself (`read_project_file`, Drive,
    /// MCP, page save): each goes to core's execute bridge, which enforces the private-tool and Diary-folder rules.
    egress: bool,
    /// noevia-rs#918: the turn outlives its client (chat_detach.rs).
    detach: Option<Arc<crate::chat_detach::Detach>>,
}

/// The transcript's length when its last entry is the user message `message` (#2936): a newer message, even
/// with the same text, makes the transcript longer.
fn ends_with_user(data: &Path, user: &str, chat: &str, message: &str) -> Option<usize> {
    let now = server_projects::transcript::read(data, user, chat).ok()?;
    let JValue::Arr(h) = &now.history else {
        return None;
    };
    let last = h.last()?;
    (last.get("role").as_str() == Some("user") && last.get("content").as_str() == Some(message))
        .then_some(h.len())
}

/// The newest native turn per (user, chat) on this front (#2936): a card answered after its client left runs only
/// while no newer turn started in that chat. In memory, as the open cards are (a restart clears both; one front
/// process, no guard across instances); an entry lives while its turn does. The mark is taken as soon as core has
/// handed the turn off (the first point the chat is known here), before the transcript is read and before any card
/// can open; a newer turn core keeps itself, or one refused before its hand-off, takes no mark, and then only the
/// transcript check ([`ends_with_user`]) guards. A newer turn that took a mark and ended removes its entry: the older
/// mark stays stale (its late approvals run nothing).
struct TurnMark {
    key: (String, String),
    turn: u64,
}

static TURNS: std::sync::LazyLock<Mutex<std::collections::HashMap<(String, String), u64>>> =
    std::sync::LazyLock::new(Mutex::default);
static NEXT_TURN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

impl TurnMark {
    /// The id is allocated and installed under one lock, so the mark installed last is always the newest. A poisoned
    /// map installs nothing: that mark is never the latest (its late approvals run nothing).
    fn start(user: &str, chat: &str) -> Arc<Self> {
        let key = (user.to_string(), chat.to_string());
        let turn = match TURNS.lock() {
            Ok(mut turns) => {
                let turn = NEXT_TURN.fetch_add(1, Ordering::Relaxed);
                turns.insert(key.clone(), turn);
                turn
            }
            Err(_) => 0,
        };
        Arc::new(Self { key, turn })
    }

    /// Whether this is still the newest turn in its chat (a poisoned map answers no).
    fn latest(&self) -> bool {
        TURNS
            .lock()
            .is_ok_and(|turns| turns.get(&self.key) == Some(&self.turn))
    }
}

/// Whether a held call's card answer is still current (#2936, #3002): the transcript ends where the turn started
/// (`at` is where it did, `now` where it does) AND no newer native turn took a mark in the chat since.
fn held_answer_current(at: Option<usize>, now: Option<usize>, mark: &TurnMark) -> bool {
    at.is_some() && now == at && mark.latest()
}

/// [`Host::left`]: the client is gone, unless a held call (a card answered after the client left) keeps the turn,
/// which it does only while this turn is still the chat's newest (`mark`: `None` when the turn keeps no record).
fn turn_is_left(client_gone: bool, hold: bool, mark: Option<&TurnMark>) -> bool {
    let held = hold && mark.is_some_and(TurnMark::latest);
    client_gone && !held
}

impl Drop for TurnMark {
    fn drop(&mut self) {
        if let Ok(mut turns) = TURNS.lock() {
            if turns.get(&self.key) == Some(&self.turn) {
                turns.remove(&self.key);
            }
        }
    }
}

/// An engine answer being read.
pub(crate) struct EngineBody {
    response: Option<reqwest::Response>,
    pending: VecDeque<Bytes>,
}

/// An engine request's headers on `r`: the turn's current lease in place of the one the request was
/// built with, every `Authorization` value marked sensitive (a provider row's bearer holds its key;
/// sbstndalton/noevia-rs#843 R-c), and the default row's `bearer` last, in place of any
/// `Authorization` the request carries (#843 N1: never two). Answers the lease value sent.
fn engine_headers(
    mut r: reqwest::RequestBuilder,
    headers: &[(String, String)],
    current: Option<String>,
    bearer: Option<HeaderValue>,
) -> (reqwest::RequestBuilder, Option<String>) {
    let mut sent = None;
    for (k, v) in headers {
        if k.eq_ignore_ascii_case(LEASE_HEADER) {
            let value = current.clone().unwrap_or_else(|| v.clone());
            r = r.header(k, &value);
            sent = Some(value);
        } else if k.eq_ignore_ascii_case(header::AUTHORIZATION.as_str()) {
            if bearer.is_none() {
                r = crate::bearer::with_authorization(r, v);
            }
        } else {
            r = r.header(k, v);
        }
    }
    if let Some(b) = bearer {
        r = r.header(header::AUTHORIZATION, b);
    }
    (r, sent)
}

impl FrontHost {
    /// One engine request; its `x-noevia-lease` is the turn's current lease (a renewed one replaces
    /// the value the turn put in). Also answers the lease value this request actually carried, which is
    /// the one a `lease_unknown` refusal is about (sbstndalton/noevia-rs#609 review: after a renewal
    /// the request's own header still names the first lease).
    async fn send_engine(
        &self,
        request: &EngineRequest,
    ) -> Result<(reqwest::Response, Option<String>), String> {
        let current = self.lease_token.lock().ok().and_then(|t| t.clone());
        let r = self.client.post(&request.url).body(request.body.clone());
        #[cfg(feature = "rust-storage-reads")]
        let bearer = self
            .default_key
            .as_ref()
            .and_then(|k| k.header(&request.url));
        #[cfg(not(feature = "rust-storage-reads"))]
        let bearer = None;
        let (mut r, sent) = engine_headers(r, &request.headers, current, bearer);
        if let Some(ms) = request.timeout_ms {
            r = r.timeout(Duration::from_millis(ms));
        }
        let send = send_bounded(r, request.first_byte_ms);
        tokio::select! {
            a = send => a.map(|a| (a, sent)),
            () = closed(&self.tx) => Err("This operation was aborted".into()),
        }
    }

    /// `lease.renew(stale)`: a new lease for the turn's model in place of the one `sent` named. True
    /// when the request may be sent again: another request renewed it meanwhile, or a new lease is
    /// held. False when the turn's lease was given back already or the renewal was refused.
    async fn renew_lease(&self, sent: &str) -> bool {
        let current = self.lease_token.lock().ok().and_then(|t| t.clone());
        if current.as_deref() != Some(sent) {
            return current.is_some();
        }
        let held = self.lease.lock().is_ok_and(|l| l.is_some());
        let model = self.lease_model.lock().ok().and_then(|m| m.clone());
        let Some(model) = model.filter(|_| held) else {
            return false;
        };
        Host::release_lease(self);
        if let Ok(mut t) = self.lease_token.lock() {
            *t = None;
        }
        eprintln!("[inference-gate] {{\"event\":\"lease-renew\"}}");
        matches!(Host::lease(self, &model).await, Ok(Some(_)))
            && self.lease_token.lock().is_ok_and(|t| t.is_some())
    }

    /// `left`: the client went away. A kept detached turn's error is not a failed reply either (its reply so far is
    /// kept, interrupted: chat-turn after.rs `Client::Detached`).
    fn observe(&self, event: &JValue, left: bool) {
        let kept = self.detach.as_ref().is_some_and(|d| d.kept());
        if let Ok(mut s) = self.saving.lock() {
            s.observe(event, left || kept);
        }
    }

    /// Resolves once a kept detached turn's client has gone (never for any other turn).
    async fn detached_client_gone(&self) {
        match self.detach.as_ref().filter(|d| d.kept()) {
            Some(d) => d.client_gone().await,
            None => std::future::pending().await,
        }
    }

    fn state_file(&self, id: &str) -> PathBuf {
        self.user_dir.join(format!(
            "context-{}.json",
            context_fit::fingerprint(&js::s(id))
        ))
    }

    /// The 4 s partial save: nothing once the turn's end has kept or cleared the partial.
    fn tick_partial(&self, safe: &str, file: &JValue) {
        self.partial.tick(|| self.write_partial(safe, file));
    }

    fn write_partial(&self, safe: &str, file: &JValue) {
        let path = server_projects::partial::file_for(&self.user_dir, safe);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(e) = crate::gdrive::write_atomic(&path, &js::stringify(file)) {
            eprintln!("chat native: could not save the partial reply: {e}");
        }
    }

    /// A JSON call on core's loopback bridges, its body written as JS writes it. The client gone, the call
    /// is dropped (core's bridge sees its caller go: a load stops, as chat.cjs's does with the turn's signal).
    async fn core(&self, path: &str, body: &JValue, timeout: Duration) -> Option<(u16, JValue)> {
        tokio::select! {
            r = self.core_full(path, body, timeout) => r,
            () = self.gone() => None,
        }
    }

    /// Ends [`Self::hold`]: from now on the turn is left again if its client is gone.
    fn end_hold(&self) {
        if *self.hold.borrow() {
            self.hold.send_replace(false);
        }
    }

    /// Resolves once the client has gone and the turn holds no card answered after that ([`Self::hold`]).
    async fn gone(&self) {
        self.tx.closed().await;
        let mut held = self.hold.subscribe();
        let _ = held.wait_for(|h| !*h).await;
    }

    /// The client left while the card `id` was open (#2936, #2490): the turn waits on for the question's own
    /// timeout, so a reloaded or another tab can answer it. Approved while the transcript still ends with this
    /// turn's user message at the position it had when the turn started, the turn runs that one call ([`Self::hold`] until then) and ends; any other
    /// answer, silence, or a newer message in the chat ends it as stopped, without writing anything.
    async fn wait_after_leaving(
        &self,
        id: &str,
        wait: Pin<Box<dyn std::future::Future<Output = CardAnswer> + Send>>,
    ) -> String {
        let Some((chat, message, at, mark)) = self.answers.clone() else {
            drop(wait);
            self.approvals.cancel(&self.user, id);
            return "aborted".into();
        };
        self.hold.send_replace(true);
        let CardAnswer {
            outcome: answer,
            at: accepted,
        } = wait.await;
        // noevia-rs#566: the approval's time is the registry's acceptance, never this delivery's (an answer without
        // one approves nothing).
        if let (true, Some(accepted)) = (answer == "approve", accepted.filter(|t| *t > 0)) {
            let (data, user) = (self.data_dir.clone(), self.user.clone());
            let now =
                tokio::task::spawn_blocking(move || ends_with_user(&data, &user, &chat, &message))
                    .await
                    .ok()
                    .flatten();
            let last = at.is_some() && now == at && mark.latest();
            if last {
                self.approved_at.store(accepted, Ordering::SeqCst);
                return answer;
            }
        }
        self.hold.send_replace(false);
        "aborted".into()
    }

    /// The last check before a call is dispatched ([`Host::confirm_call`], and again in
    /// [`Host::execute_tool`]). A card answered after the client
    /// left was checked when its answer arrived ([`Self::wait_after_leaving`]); the gate then awaits its own
    /// target, binding and skill checks, and a newer turn, a newer message or a deleted chat during those must
    /// still stop the call. So the transcript's position is read again and then, with no await between the two,
    /// the newest-turn mark ([`held_answer_current`]). False: the hold is over (the turn is left) and the call
    /// must not run. A call that is not held (its client is there, or it needed no card) has nothing to check.
    ///
    /// This is a check-then-act, as in the original JS: awaits remain AFTER it before core's execute bridge sees
    /// the call (`run_tool`: the read_project_file and current_time `spawn_blocking` paths, the recorded runtime
    /// read, then the HTTP send). What a newer turn does in that window is core's turn fence's to refuse
    /// (noevia-rs#566, up to its outbound write); a newer turn core keeps itself takes no mark here and, writing
    /// in that window, is not seen by this check (noevia#3002).
    async fn held_call_current(&self) -> bool {
        if !*self.hold.borrow() {
            return true;
        }
        // noevia-rs#566: without core's turn fence the call could not be refused in flight, so it is not run.
        let current = match self.answers.clone().filter(|_| self.turn_fence.is_some()) {
            Some((chat, message, at, mark)) => {
                let (data, user) = (self.data_dir.clone(), self.user.clone());
                let now = tokio::task::spawn_blocking(move || {
                    ends_with_user(&data, &user, &chat, &message)
                })
                .await
                .ok()
                .flatten();
                held_answer_current(at, now, &mark)
            }
            None => false,
        };
        if !current {
            self.hold.send_replace(false);
        }
        current
    }

    /// Whether the engine facts (health, load, the tools gate, runtime, busy, prefill) are the front's: under
    /// `NOEVIA_RUST_CHAT_PREPARE=1` as before, and under `NOEVIA_RUST_CHAT_BRIDGES=1` when this front owns the
    /// model manager (a router is configured; without one these stay core's).
    fn engine_native(&self) -> bool {
        let c = &self.app.config;
        if c.chat_prepare_native {
            return true;
        }
        let on = c.chat_bridges && c.maint.router.is_some();
        if on {
            crate::chat_bridges::answered_here(crate::chat_bridges::Group::Engine);
        }
        on
    }

    /// Whether core's Node is the one current_time's recording was made with (core's native op
    /// `runtime`, asked until it answers 200; current_time_tool.rs).
    async fn core_runtime_recorded(&self) -> bool {
        if self.engine_native() {
            return true;
        }
        if let Some(known) = crate::current_time_tool::runtime_known() {
            return known.recorded;
        }
        let asked = self
            .core_full(
                "/internal/chat/native/runtime",
                &js::obj([("user", js::s(self.user.clone()))]),
                BRIDGE_TIMEOUT,
            )
            .await;
        crate::current_time_tool::runtime_answered(asked)
    }

    /// A built-in tool call the front answered: core counts it (recordToolUse, its native op
    /// `tool-used`) before the answer goes on, as its bridge counts a call it runs.
    async fn answered_here(&self, run: &ToolRun, text: String, failed: bool) -> Ran {
        // council p31-1: counted here when NOEVIA_RUST_CHAT_SAVES and NOEVIA_RUST_USAGE_WRITES are on
        // (chat_saves.rs; this process is usage.json's writer either way).
        let counted = if self.app.config.chat_saves.usage() {
            crate::chat_saves::answered_here(crate::chat_saves::Op::ToolUsed);
            let (data, user, name) = (self.data_dir.clone(), self.user.clone(), run.name.clone());
            let native = tokio::task::spawn_blocking(move || {
                crate::chat_saves::tool_used(&data, &user, &name, |u| {
                    crate::project_file_read::account_active(&data, u)
                })
            });
            matches!(native.await, Ok(true)).then_some((204, JValue::Null))
        } else {
            self.core_full(
                "/internal/chat/native/tool-used",
                &js::obj([
                    ("user", js::s(self.user.clone())),
                    ("name", js::s(run.name.clone())),
                ]),
                BRIDGE_TIMEOUT,
            )
            .await
        };
        if !matches!(counted, Some((204, _))) {
            eprintln!(
                "chat native: a {} the front answered was not counted",
                run.name
            );
        }
        Ran::Done {
            text,
            failed,
            not_run: false,
        }
    }

    /// [`Self::core`] that runs to its answer whatever the client does.
    async fn core_full(
        &self,
        path: &str,
        body: &JValue,
        timeout: Duration,
    ) -> Option<(u16, JValue)> {
        let (status, bytes) = self
            .app
            .config
            .research
            .node_call_text(path, js::stringify(body), timeout)
            .await?;
        let v = if bytes.is_empty() {
            JValue::Null
        } else {
            wtf16::parse(&String::from_utf8_lossy(&bytes)).ok()?
        };
        Some((status, v))
    }

    fn core_later(&self, path: &'static str, body: JValue) {
        let app = Arc::clone(&self.app);
        tokio::spawn(async move {
            let _ = app
                .config
                .research
                .node_call_text(path, js::stringify(&body), BRIDGE_TIMEOUT)
                .await;
        });
    }
}

impl Host for FrontHost {
    type Body = EngineBody;

    fn emit(&self, event: &JValue) {
        let left = self.left();
        // chat.cjs `send` journals every event, the client gone or not.
        if let Some(journal) = self.journal.get() {
            journal.event(event);
        }
        self.observe(event, left);
        if event.get("type").as_str() == Some("tool_pending") {
            if let Some(id) = event.get("id").as_str() {
                self.approvals.show(&self.user, id, event);
            }
        }
        if !left {
            let _ = push(
                &self.tx,
                &self.queued,
                Bytes::from(format!("{}\n", js::stringify(event))),
            );
        }
    }

    /// #3570: `NOEVIA_ANSWER_FROM_PREFETCH=0` (or `off`, `false`) gives the model-chosen tool rounds back after a
    /// gate prefetch; anything else, or unset, answers from the prefetch. Read once.
    fn answer_from_prefetch(&self) -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            !std::env::var("NOEVIA_ANSWER_FROM_PREFETCH").is_ok_and(|v| {
                matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "0" | "off" | "false"
                )
            })
        })
    }

    fn left(&self) -> bool {
        // A held call (a card answered after the client left) keeps the turn only while it is still the
        // chat's newest: a newer turn started since makes it left at once, at every check the gate makes.
        turn_is_left(
            self.tx.is_closed(),
            *self.hold.borrow(),
            self.answers.as_ref().map(|(_, _, _, mark)| mark.as_ref()),
        )
    }

    fn now_ms(&self) -> f64 {
        // Milliseconds since 1970: exact in an f64 for the next quarter million years.
        #[allow(clippy::cast_precision_loss)]
        let now = crate::identity::now_ms() as f64;
        now
    }

    async fn lease(&self, model: &str) -> Result<Option<Vec<(String, String)>>, GateRefusal> {
        // A card answered after the client left runs its one call, never another model round (#2936).
        self.end_hold();
        if let Ok(mut m) = self.lease_model.lock() {
            *m = Some(model.to_owned());
        }
        let admission = self.app.config.research.admission();
        let cancel = model_stream::Cancel::new();
        let entered = tokio::select! {
            r = admission.enter(engine_admission::Ask::Engine { model }, &cancel) => r,
            () = closed(&self.tx) => {
                // The client left while the turn waited for the model: it takes nothing (Node's turn
                // signal ends its wait the same way).
                cancel.cancel();
                return Err(GateRefusal {
                    text: "This operation was aborted".into(),
                    code: None,
                    retryable: Some(false),
                });
            }
        };
        match entered {
            Ok(lease) => {
                let headers = lease.headers().to_vec();
                let token = headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("x-noevia-lease"))
                    .map(|(_, v)| v.clone());
                if let Ok(mut t) = self.lease_token.lock() {
                    *t = token;
                }
                if let Ok(mut slot) = self.lease.lock() {
                    *slot = Some(lease);
                }
                // The client may have left between the grant and here: the watcher found no lease then.
                if self.left() {
                    self.release_lease();
                }
                Ok(Some(headers))
            }
            Err(r) => Err(GateRefusal {
                text: r.message,
                code: r.code,
                retryable: Some(r.status == 503 || r.status == 429),
            }),
        }
    }

    fn release_lease(&self) {
        let lease = self.lease.lock().ok().and_then(|mut l| l.take());
        if let Some(l) = lease {
            tokio::spawn(l.release());
        }
    }

    // Core answers health and load 409 `{enabled:false}` when the model manager is off; the turn
    // never asks then (the prepared frame's `managerEnabled`), and either is read as not ok.
    async fn health(&self) -> Option<JValue> {
        if self.engine_native() {
            return crate::chat_prepare_native::engine_health(&self.app).await;
        }
        let (status, v) = self
            .core(
                "/internal/chat/native/health",
                &js::obj([("user", js::s(self.user.clone()))]),
                BRIDGE_TIMEOUT,
            )
            .await?;
        (status == 200 && v.get("ok") == &JValue::Bool(true)).then(|| v.get("body").clone())
    }

    async fn load(&self, model: &str) -> bool {
        let lease = self.lease_token.lock().ok().and_then(|t| t.clone());
        if self.engine_native() {
            return crate::chat_prepare_native::engine_load(&self.app, model, lease.as_deref())
                .await;
        }
        let r = self
            .core(
                "/internal/chat/native/load",
                &js::obj([
                    ("user", js::s(self.user.clone())),
                    ("model", js::s(model)),
                    ("lease", lease.map_or(JValue::Null, js::s)),
                ]),
                Duration::from_secs(600),
            )
            .await;
        r.is_some_and(|(s, v)| s == 200 && v.get("ok") == &JValue::Bool(true))
    }

    async fn template_allows_tools(&self, model: &str) -> bool {
        if self.engine_native() {
            return crate::chat_prepare_native::template_allows_tools(model);
        }
        // Unknown is yes, as the gate itself answers.
        let r = self
            .core(
                "/internal/chat/native/tools-allowed",
                &js::obj([("user", js::s(self.user.clone())), ("model", js::s(model))]),
                BRIDGE_TIMEOUT,
            )
            .await;
        r.is_none_or(|(s, v)| s != 200 || v.get("allowed") != &JValue::Bool(false))
    }

    /// noevia-rs#948: this machine's engine's template, read by the front; a turn whose engine core answers for has
    /// no template here, and its check goes by structure alone.
    async fn tool_call_markers(&self, model: &str) -> Vec<String> {
        if !self.engine_native() {
            return Vec::new();
        }
        crate::chat_tool_move_native::markers(self.app.config.maint.router.as_ref(), model).await
    }

    async fn request(&self, request: &EngineRequest) -> Result<Answer<EngineBody>, String> {
        self.end_hold();
        let answer = with_lease_renewal(
            || self.send_engine(request),
            |sent| async move { self.renew_lease(&sent).await },
        )
        .await?;
        let gated = request
            .headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case(LEASE_HEADER));
        let headers = answer_headers(answer.headers(), gated);
        Ok(Answer {
            status: answer.status().as_u16(),
            headers,
            body: EngineBody {
                response: Some(answer),
                pending: VecDeque::new(),
            },
        })
    }

    async fn read(&self, body: &mut EngineBody, idle_ms: Option<u64>) -> Read {
        if let Some(b) = body.pending.pop_front() {
            return Read::Chunk(b.to_vec());
        }
        let Some(response) = body.response.as_mut() else {
            return Read::End;
        };
        tokio::select! {
            r = chunk_within(response, idle_ms) => match r {
                Some(Ok(Some(b))) => Read::Chunk(b.to_vec()),
                Some(Ok(None)) => Read::End,
                Some(Err(e)) => Read::Failed(e.without_url().to_string()),
                None => {
                    // The round's own abort (chat.cjs roundAbort): the engine connection is let go.
                    body.response = None;
                    Read::Idle
                }
            },
            () = closed(&self.tx) => Read::Aborted,
        }
    }

    async fn text(&self, body: EngineBody, cap: usize) -> (String, bool) {
        let mut out: Vec<u8> = body
            .pending
            .iter()
            .flat_map(|b| b.iter().copied())
            .collect();
        let Some(mut response) = body.response else {
            return (String::from_utf8_lossy(&out).into_owned(), false);
        };
        while out.len() <= cap {
            let next = tokio::select! {
                c = response.chunk() => c,
                () = closed(&self.tx) => break,
            };
            match next {
                Ok(Some(b)) => out.extend_from_slice(&b),
                _ => break,
            }
        }
        let capped = out.len() > cap;
        out.truncate(cap);
        (String::from_utf8_lossy(&out).into_owned(), capped)
    }

    fn read_state(&self, id: &str) -> JValue {
        std::fs::read_to_string(self.state_file(id))
            .ok()
            .and_then(|t| wtf16::parse(&t).ok())
            .unwrap_or_else(|| JValue::Obj(Vec::new()))
    }

    fn save_state(&self, id: &str, state: &JValue) -> Result<(), String> {
        if self.app.config.data_dir.is_none() || !self.user_dir.is_dir() {
            return Err("the account's workspace is gone".into());
        }
        crate::gdrive::write_atomic(&self.state_file(id), &js::stringify(state))
            .map_err(|e| e.to_string())
    }

    fn mark_tools_unsupported(&self, model: &str) {
        if self.engine_native() {
            crate::chat_prepare_native::mark_tools_unsupported(model);
            return;
        }
        self.core_later(
            "/internal/chat/native/tools-unsupported",
            js::obj([("user", js::s(self.user.clone())), ("model", js::s(model))]),
        );
    }

    fn gate_record(&self, event: &str, tool: &str) {
        // tool-gate.cjs record, in this process's decision log (chat_framing_native.rs): checked first, then one
        // of a bounded number of side writes (more are dropped: a log only).
        use crate::chat_framing_native as framing;
        let Some(dir) = self.app.config.data_dir.clone() else {
            return;
        };
        if !framing::gate_input_ok(event, tool) {
            return;
        }
        let Some(slot) = framing::SideWrite::take() else {
            return;
        };
        let (event, tool) = (event.to_owned(), tool.to_owned());
        tokio::task::spawn_blocking(move || {
            let _slot = slot;
            framing::gate_record(&dir, &event, &tool)
        });
    }

    async fn engine_busy(&self) -> bool {
        // chat.cjs asks inferenceBusy(1): its turn is one count in core's gate. A native turn holds the
        // route's admission lease (S8) and, while it lasts, the model's lease: each is one count there.
        let own = 1 + usize::from(self.lease.lock().is_ok_and(|l| l.is_some()));
        if self.engine_native() && self.app.config.maint.admission_latch {
            return self.app.config.maint.authority.inferences() > own;
        }
        let r = self
            .core(
                "/internal/chat/native/busy",
                &js::obj([("user", js::s(self.user.clone())), ("own", js::count(own))]),
                BRIDGE_TIMEOUT,
            )
            .await;
        r.is_some_and(|(s, v)| s == 200 && v.get("busy") == &JValue::Bool(true))
    }

    async fn condense(
        &self,
        kind: &str,
        message: &str,
        tool: &str,
        result_text: &str,
        model: &str,
    ) -> Option<(String, JValue)> {
        // #740: the framing reasoner on the gate's prefetched read, run here (chat_framing_native.rs); any skip
        // keeps the framed raw result. Its inputs are checked before anything runs; the whole condense (reads,
        // admission, the engine call) is bounded; the client gone, the completion stops (chat.cjs: the signal).
        use crate::chat_framing_native as framing;
        if !framing::condense_input_ok(kind, tool, model) {
            return None;
        }
        let cancel = framing_reasoner::Cancel::new();
        let logs = framing::Logs::default();
        let run = async {
            let reasoner = framing::FrontReasoner::new(Arc::clone(&self.app), logs.clone()).await;
            framing::condense(&reasoner, kind, message, tool, result_text, model, &cancel).await
        };
        let budget = Duration::from_millis(framing::CONDENSE_BUDGET_MS);
        let out = tokio::select! {
            r = tokio::time::timeout(budget, run) => r.ok().flatten(),
            () = self.gone() => None,
        };
        cancel.cancel();
        logs.flush(self.app.config.data_dir.clone());
        out
    }

    async fn reasoner_trace(&self, trace: &JValue, answer_chars: f64, answer_ms: f64) {
        // #740: the person's opt-in trace, in their workspace (chat_framing_native.rs), written before `done` as
        // chat.cjs writes it; a trace never changes the reply. Checked first, one of a bounded number of side
        // writes, awaited at most TRACE_WAIT; only for an account that still stands.
        use crate::chat_framing_native as framing;
        if !framing::trace_valid(trace, answer_chars, answer_ms) {
            return;
        }
        let Some(slot) = framing::SideWrite::take() else {
            return;
        };
        let (dir, data, user, trace) = (
            self.user_dir.clone(),
            self.data_dir.clone(),
            self.user.clone(),
            trace.clone(),
        );
        let write = tokio::task::spawn_blocking(move || {
            let _slot = slot;
            crate::project_file_read::account_active(&data, &user)
                && framing::reasoner_trace(&data, &dir, &trace, answer_chars, answer_ms)
        });
        let _ = tokio::time::timeout(TRACE_WAIT, write).await;
    }

    async fn supervise(&self, round: i32, outputs: &[JValue], goal: &str, wrote: bool) -> String {
        // Track R15: core's step supervisor (chat.cjs superviseNextStep) through the supervise op; no answer, or one
        // not understood, is `continue` (the supervisor's own fallback).
        let body = js::obj([
            ("user", js::s(self.user.clone())),
            ("round", js::n(f64::from(round))),
            ("goal", js::s(goal)),
            ("outputs", JValue::Arr(outputs.to_vec())),
            ("wrote", JValue::Bool(wrote)),
        ]);
        if self.app.config.chat_bridges {
            let pairs: Option<Vec<(String, String)>> = outputs
                .iter()
                .map(|m| {
                    Some((
                        m.get("role").as_str()?.to_owned(),
                        m.get("content").as_str()?.to_owned(),
                    ))
                })
                .collect();
            if let Some(pairs) = pairs {
                match crate::chat_bridges::supervise(
                    &self.app,
                    round,
                    &pairs,
                    goal,
                    wrote,
                    self.gone(),
                )
                .await
                {
                    crate::chat_bridges::Verdict::Action(a) => {
                        crate::chat_bridges::answered_here(crate::chat_bridges::Group::Supervise);
                        return a.to_string();
                    }
                    crate::chat_bridges::Verdict::AskCore => {}
                }
            }
        }
        let r = self
            .core("/internal/chat/native/supervise", &body, SUPERVISE_TIMEOUT)
            .await;
        match r {
            Some((200, v)) => match v.get("action").as_str() {
                Some(a @ ("verify" | "escalate")) => a.to_string(),
                _ => "continue".to_string(),
            },
            Some((status, _)) => {
                eprintln!("chat native: the step supervisor answered {status}; the turn continues unsupervised for this round");
                "continue".to_string()
            }
            None => "continue".to_string(),
        }
    }

    async fn title_auto_named(&self, list: Option<&str>, chat: &str, first_message: &str) -> bool {
        // council p31-1: the front's own lists when NOEVIA_RUST_CHAT_SAVES is on (chat_saves.rs).
        if self.app.config.chat_saves.titles() {
            crate::chat_saves::answered_here(crate::chat_saves::Op::TitleAutoNamed);
            let (data, user) = (self.data_dir.clone(), self.user.clone());
            let (list, chat, first) = (
                list.map(str::to_owned),
                chat.to_owned(),
                first_message.to_owned(),
            );
            let asked = tokio::task::spawn_blocking(move || {
                crate::chat_saves::auto_named(&data, &user, list.as_deref(), &chat, &first, |u| {
                    crate::project_file_read::account_active(&data, u)
                })
            });
            // As the bridge call: the client gone, the answer is not waited for.
            return tokio::select! {
                r = asked => matches!(r, Ok(true)),
                () = closed(&self.tx) => false,
            };
        }
        let body = js::obj([
            ("user", js::s(self.user.clone())),
            ("listId", list.map_or(JValue::Null, js::s)),
            ("chatId", js::s(chat)),
            ("firstMessage", js::s(first_message)),
        ]);
        let r = self
            .core(
                "/internal/chat/native/title-auto-named",
                &body,
                BRIDGE_TIMEOUT,
            )
            .await;
        r.is_some_and(|(s, v)| s == 200 && v.get("autoNamed") == &JValue::Bool(true))
    }

    fn title_save(&self, list: Option<&str>, chat: &str, title: &str, first_message: &str) {
        // council p31-1: saved in the front's own lists when NOEVIA_RUST_CHAT_SAVES is on (chat_saves.rs).
        if self.app.config.chat_saves.titles() {
            crate::chat_saves::answered_here(crate::chat_saves::Op::TitleSave);
            let (data, user) = (self.data_dir.clone(), self.user.clone());
            let (list, chat, title, first) = (
                list.map(str::to_owned),
                chat.to_owned(),
                title.to_owned(),
                first_message.to_owned(),
            );
            tokio::task::spawn_blocking(move || {
                crate::chat_saves::save_title(
                    &data,
                    &user,
                    list.as_deref(),
                    &chat,
                    &title,
                    &first,
                    |u| crate::project_file_read::account_active(&data, u),
                )
            });
            return;
        }
        self.core_later(
            "/internal/chat/native/title-save",
            js::obj([
                ("user", js::s(self.user.clone())),
                ("listId", list.map_or(JValue::Null, js::s)),
                ("chatId", js::s(chat)),
                ("title", js::s(title)),
                ("firstMessage", js::s(first_message)),
            ]),
        );
    }

    fn record_usage(&self, model: &str, reported: &JValue) {
        // council p31-1: recorded here when NOEVIA_RUST_CHAT_SAVES and NOEVIA_RUST_USAGE_WRITES are on.
        if self.app.config.chat_saves.usage() {
            crate::chat_saves::answered_here(crate::chat_saves::Op::Usage);
            let (data, user) = (self.data_dir.clone(), self.user.clone());
            let (model, reported) = (model.to_owned(), reported.clone());
            tokio::task::spawn_blocking(move || {
                if !crate::chat_saves::usage(&data, &user, &model, &reported, |u| {
                    crate::project_file_read::account_active(&data, u)
                }) {
                    eprintln!("chat native: a reply's usage was not recorded");
                }
            });
            return;
        }
        self.core_later(
            "/internal/chat/usage",
            js::obj([
                ("user", js::s(self.user.clone())),
                ("model", js::s(model)),
                ("reported", reported.clone()),
            ]),
        );
    }

    fn prefill_sample(&self, model: &str, prompt: f64, first_token_ms: f64) {
        if self.engine_native() {
            return;
        }
        self.core_later(
            "/internal/chat/prefill",
            js::obj([
                ("user", js::s(self.user.clone())),
                ("model", js::s(model)),
                ("promptTokens", js::n(prompt)),
                ("firstTokenMs", js::n(first_token_ms)),
            ]),
        );
    }

    fn mtp_evidence(&self, _model: &str, _drafted: f64, _accepted: f64) {
        // Draft acceptance evidence stays with the model engine's own observations (named difference).
    }

    fn user_id(&self) -> String {
        self.user.clone()
    }

    fn uuid(&self) -> String {
        uuid_v4()
    }

    fn tool_policy(&self, name: &str, write: bool) -> String {
        crate::connector_routes::mode_of(&self.app, &self.user, name, write).to_string()
    }

    async fn write_target(&self, name: &str, args: &str, chat_key: Option<&str>) -> Target {
        // Chat executor slice 2: a Drive write's target from this front's own Drive tools (NOEVIA_RUST_TOOL_EXEC
        // with `drive` or `mcp`; None: core's bridge). noevia-rs#957: never on an egress turn, whose lookup is
        // core's (the same rules core's execute bridge applies to the call itself).
        if !self.egress && (self.app.config.tool_exec.drive || self.app.config.tool_exec.mcp) {
            if let Some(found) = crate::tool_runner::target(
                &self.app,
                &self.data_dir,
                &self.user,
                name,
                args,
                chat_key,
            )
            .await
            {
                return found;
            }
        }
        let mut body = vec![
            ("user", js::s(self.user.clone())),
            ("name", js::s(name)),
            ("args", js::s(args)),
            ("chatKey", chat_key.map_or(JValue::Null, js::s)),
        ];
        // noevia-rs#969: an egress turn's lookup goes to core only after the fence check, with the fence and mark.
        if self.egress {
            let Some(fence) = self.lookup_fence(chat_key) else {
                return Target::Refused(unfenced_text(name));
            };
            body.extend(fence);
        }
        let body = js::obj(body);
        match self
            .core("/internal/chat/tools/target", &body, BRIDGE_TIMEOUT)
            .await
        {
            Some((200, v)) => {
                if let Some(e) = v.get("error").as_str() {
                    Target::Refused(e.to_string())
                } else if let Some(t) = v.get("target").as_str() {
                    Target::Found {
                        target: t.to_string(),
                        kind: v.get("kind").as_str().map(str::to_string),
                    }
                } else {
                    Target::None
                }
            }
            // chat.cjs: a lookup that fails refuses the write before its card.
            _ => Target::Refused("The file this would change could not be looked up".into()),
        }
    }

    async fn edit_target(&self, project_id: Option<&str>, name: &str, args: &str) -> EditTarget {
        self.edit_target_with(project_id, name, args, crate::edit_target_native::enabled())
            .await
    }

    async fn skills_revoked(
        &self,
        project_id: &str,
        loaded: &[Skill],
    ) -> Option<Vec<(String, String)>> {
        let body = js::obj([
            ("user", js::s(self.user.clone())),
            ("projectId", js::s(project_id)),
            ("loaded", skills_json(loaded)),
        ]);
        match self
            .core("/internal/chat/skills/revoked", &body, BRIDGE_TIMEOUT)
            .await
        {
            Some((200, v)) => match v.get("gone") {
                JValue::Arr(items) => items
                    .iter()
                    .map(|g| {
                        Some((
                            g.get("file").as_str()?.to_string(),
                            g.get("name").as_str()?.to_string(),
                        ))
                    })
                    .collect(),
                _ => None,
            },
            _ => None,
        }
    }

    async fn skills_read(
        &self,
        project_id: &str,
        chat_id: Option<&str>,
        candidates: &[Skill],
        args: &str,
        result: &str,
    ) -> Option<Vec<Skill>> {
        let body = js::obj([
            ("user", js::s(self.user.clone())),
            ("projectId", js::s(project_id)),
            ("chatId", chat_id.map_or(JValue::Null, js::s)),
            ("candidates", skills_json(candidates)),
            ("args", js::s(args)),
            ("result", js::s(result)),
        ]);
        match self
            .core("/internal/chat/skills/read", &body, BRIDGE_TIMEOUT)
            .await
        {
            Some((200, v)) => skills_of(v.get("loaded")),
            _ => None,
        }
    }

    async fn skills_scrub(
        &self,
        project_id: &str,
        chat_id: Option<&str>,
        messages: &[JValue],
    ) -> Option<Scrub> {
        let body = js::obj([
            ("user", js::s(self.user.clone())),
            ("projectId", js::s(project_id)),
            ("chatId", chat_id.map_or(JValue::Null, js::s)),
            ("messages", JValue::Arr(messages.to_vec())),
        ]);
        let (status, v) = self
            .core("/internal/chat/skills/scrub", &body, BRIDGE_TIMEOUT)
            .await?;
        if status != 200 {
            return None;
        }
        let JValue::Arr(changed) = v.get("changed") else {
            return None;
        };
        let changed = changed
            .iter()
            .map(|c| match c {
                JValue::Arr(pair) => match (
                    pair.first().and_then(JValue::as_num),
                    pair.get(1).and_then(JValue::as_str),
                ) {
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    (Some(i), Some(text))
                        if i >= 0.0 && i.fract() == 0.0 && (i as usize) < messages.len() =>
                    {
                        Some((i as usize, text.to_string()))
                    }
                    _ => None,
                },
                _ => None,
            })
            .collect::<Option<Vec<_>>>()?;
        let JValue::Arr(removed) = v.get("removed") else {
            return None;
        };
        let removed = removed
            .iter()
            .map(|r| r.as_str().map(str::to_string))
            .collect::<Option<Vec<_>>>()?;
        Some(Scrub { changed, removed })
    }

    async fn permission_binding(
        &self,
        chat_id: Option<&str>,
        scope: &str,
        holder: &JValue,
    ) -> Result<JValue, ()> {
        let Some(chat) = chat_id else {
            return Ok(JValue::Null);
        };
        let approvals = Arc::clone(&self.approvals);
        let (user, chat, scope, holder) = (
            self.user.clone(),
            chat.to_string(),
            scope.to_string(),
            holder.clone(),
        );
        tokio::task::spawn_blocking(move || approvals.binding(&user, &chat, &scope, &holder))
            .await
            .ok()
            .flatten()
            .ok_or(())
    }

    async fn chat_wide_approved(
        &self,
        chat_id: Option<&str>,
        scope: &str,
        binding: &JValue,
        exchange_key: &str,
    ) -> Option<String> {
        let chat = chat_id?;
        if matches!(binding, JValue::Null) {
            return None;
        }
        // Chat executor slice 3 (NOEVIA_RUST_CHAT_GRANTS=1): asked of this front's own registry (chat_grants.rs),
        // within the bridge's caps; anything it would have refused is no grant (the card asks).
        if self.app.config.chat_grants {
            let fits = |v: &str, cap: usize| !v.is_empty() && wtf16::len(v) <= cap;
            if !fits(chat, crate::turn_fence::CHAT_ID_CAP)
                || !fits(scope, crate::turn_fence::SCOPE_CAP)
                || !fits(exchange_key, 200)
                || !binding.is_object()
            {
                return None;
            }
            let binding =
                serde_json::from_str::<serde_json::Value>(&js::stringify(binding)).ok()?;
            return crate::chat_grants::check(
                &self.app,
                &self.data_dir,
                &self.user,
                chat,
                scope,
                &binding,
                exchange_key,
            )
            .await;
        }
        let body = js::obj([
            ("user", js::s(self.user.clone())),
            ("chat", js::s(chat)),
            ("scope", js::s(scope)),
            ("binding", binding.clone()),
            ("exchangeKey", js::s(exchange_key)),
        ]);
        // A core without the grant bridge (404) or any other answer: no grant, so the card is asked (D17).
        // Run to its answer when the client leaves meanwhile, as Node's grant check does: the gate then
        // refuses as cancelled (with a grant) or as stopped on the card (without one).
        let (status, v) = self.core_full(GRANT_PATH, &body, BRIDGE_TIMEOUT).await?;
        let handle = v.get("handle").as_str()?;
        (status == 200
            && v.get("granted") == &JValue::Bool(true)
            && handle.len() == 32
            && handle
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
        .then(|| handle.to_string())
    }

    async fn open_approval(&self, request: &JValue) -> bool {
        self.approvals.open(&self.user, request)
    }

    async fn confirm_call(&self) -> bool {
        self.held_call_current().await
    }

    async fn await_approval(&self, request: &JValue) -> String {
        let id = request.get("id").as_str().unwrap_or("").to_string();
        // rust-approval-registry.cjs wait: a turn already stopped, or stopped while waiting, withdraws the
        // question (#679: a later answer finds nothing, and no grant comes of it).
        // A card asked after an earlier one was answered with the client gone is not waited for (#2936).
        self.end_hold();
        let mut wait = self.approvals.wait(&self.user, request);
        if self.left() {
            drop(wait);
            self.approvals.cancel(&self.user, &id);
            return "aborted".into();
        }
        // #2936, #2490: the client leaving while the card is open no longer withdraws it at once.
        // noevia-rs#918 review m1: a kept detached turn whose client has gone has nobody to answer its card, and must
        // not hold the gate for the card's 5 minutes: the card is withdrawn.
        let answer = tokio::select! {
            d = &mut wait => d.outcome,
            () = closed(&self.tx) => self.wait_after_leaving(&id, wait).await,
            () = self.detached_client_gone() => "aborted".to_string(),
        };
        if answer == "aborted" {
            self.approvals.cancel(&self.user, &id);
        }
        answer
    }

    async fn revoke_grant(&self, chat_id: Option<&str>) {
        let Some(chat) = chat_id else {
            return;
        };
        // Chat executor slice 3: revoked in this process (the registry first, then this front's fences and
        // Node's acknowledgement); an unconfirmed revoke is recorded and retried there.
        if self.app.config.chat_grants {
            let _ = crate::chat_grants::revoke(&self.app, &self.user, chat).await;
            return;
        }
        let body = js::obj([("user", js::s(self.user.clone())), ("chat", js::s(chat))]);
        // Node's revokeChatGrant moves its epoch first and retries an unconfirmed revoke; when core cannot
        // be asked, the front's own revoke still ends the grant here (and asks Node to acknowledge it).
        if !matches!(
            self.core_full(REVOKE_PATH, &body, BRIDGE_TIMEOUT).await,
            Some((200, _))
        ) {
            let _ = self.app.revoke_approvals(&self.user, chat).await;
        }
    }

    /// #844 R1 (noevia-rs#901): chat.cjs `holdForCloud`: `routingModes.log(entry)`, which core's index.cjs writes as
    /// `recordDecision('routing', entry)` (decision-log.cjs: the `[system-one] routing` line and the data dir's
    /// decision file), then the console line. Codes only (P03); a failed write never fails the turn.
    fn routing_held(&self, entry: &JValue, line: &str) {
        crate::chat_framing_native::decision_log(&self.data_dir, "routing", entry);
        eprintln!("{line}");
    }

    fn audit(&self, event: &str, details: &JValue) {
        let app = Arc::clone(&self.app);
        let (user, event, detail) = (self.user.clone(), event.to_string(), js::stringify(details));
        tokio::task::spawn_blocking(move || {
            let at = crate::identity::now_ms();
            let written = app.writes.writer().and_then(|w| {
                w.write(|tx| {
                    tx.execute(
                        "INSERT INTO audit_events(actor_user_id,target_user_id,action,detail,created_at) VALUES(?1,?2,?3,?4,?5)",
                        server_store::rusqlite::params![user, user, event, detail, at],
                    )?;
                    Ok(())
                })
            });
            if let Err(e) = written {
                eprintln!("chat native: audit not written: {e}");
            }
        });
    }

    async fn execute_tool(&self, run: &ToolRun) -> Ran {
        // The gate asked [`Host::confirm_call`] just before this; a call that reaches the executor some other
        // way while a late approval is held is checked here as well.
        if !self.held_call_current().await {
            return Ran::Aborted;
        }
        let ran = self.run_tool(run).await;
        // The one call a card answered after the client left was for has run: the turn now ends (#2936).
        self.end_hold();
        ran
    }
}

impl FrontHost {
    /// [`Host::edit_target`] with `NOEVIA_RUST_EDIT_TARGET` as `native` (read once per process in production).
    async fn edit_target_with(
        &self,
        project_id: Option<&str>,
        name: &str,
        args: &str,
        native: bool,
    ) -> EditTarget {
        // Track R14: the front's own lookup when NOEVIA_RUST_EDIT_TARGET=1 (None: core's bridge). noevia-rs#957:
        // never on an egress turn, whose lookup is core's.
        if native && !self.egress {
            if let Some(found) =
                crate::edit_target_native::lookup(&self.app, &self.user, project_id, name, args)
                    .await
            {
                return found;
            }
        }
        let mut body = vec![
            ("user", js::s(self.user.clone())),
            ("projectId", project_id.map_or(JValue::Null, js::s)),
            ("name", js::s(name)),
            ("args", js::s(args)),
        ];
        // noevia-rs#969: an egress turn's lookup goes to core only after the fence check, with the fence and mark.
        if self.egress {
            let Some(fence) = self.lookup_fence(None) else {
                return EditTarget::Refused(unfenced_text(name));
            };
            body.extend(fence);
        }
        let body = js::obj(body);
        match self
            .core("/internal/chat/tools/edit-target", &body, BRIDGE_TIMEOUT)
            .await
        {
            Some((200, v)) => {
                if let Some(e) = v.get("error").as_str() {
                    return EditTarget::Refused(e.to_string());
                }
                match (v.get("path").as_str(), v.get("digest").as_str()) {
                    (Some(path), Some(digest))
                        if digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()) =>
                    {
                        EditTarget::Found {
                            path: path.to_string(),
                            account: v.get("account").as_str().map(str::to_string),
                            digest: digest.to_string(),
                        }
                    }
                    _ => EditTarget::Failed,
                }
            }
            _ => EditTarget::Failed,
        }
    }

    async fn run_tool(&self, run: &ToolRun) -> Ran {
        self.run_tool_with(run, crate::project_file_read::enabled())
            .await
    }

    /// noevia-rs#957: whether this call would carry the turn's fence to core: the turn has a token, and a chat
    /// (the card's, or the call's own chat key when no card holds it), as the execute body below sends it.
    fn fenced(&self, run: &ToolRun) -> bool {
        let held = *self.hold.borrow();
        self.turn_fence.is_some() && (self.answers.is_some() || (!held && run.chat_key.is_some()))
    }

    /// Track R5: get_current_time answered here when `enabled` (NOEVIA_RUST_CURRENT_TIME, read once per process in
    /// production) and the recording proves the answer equal to core's (current_time_tool.rs); core still counts it.
    /// noevia-rs#969 (rs#968 review finding 2): never on an egress turn, whose call goes to core's execute bridge
    /// after the fence check (nothing is asked of core, answered here or counted with core before that check).
    async fn current_time_here(&self, run: &ToolRun, enabled: bool) -> Option<Ran> {
        if self.egress || !enabled || run.name != crate::current_time_tool::NAME {
            return None;
        }
        if !self.core_runtime_recorded().await {
            return None;
        }
        let (data, user, call) = (self.data_dir.clone(), self.user.clone(), run.clone());
        let native = tokio::task::spawn_blocking(move || {
            crate::current_time_tool::answer(
                &data,
                &user,
                &call,
                crate::identity::now_ms() as f64,
                |u| crate::project_file_read::account_active(&data, u),
            )
        });
        match native.await {
            Ok(Some((text, failed))) => Some(self.answered_here(run, text, failed).await),
            _ => None,
        }
    }

    /// noevia-rs#969 (rs#968 review finding 2): the fields an egress turn's card lookup carries to core: the turn
    /// fence {chat, token} for the chat [`Self::fenced`] would name (the card's, or `chat_key` when no card holds
    /// it) and the `"egress": true` mark, as the execute body does. `None`: no fence, the lookup is refused and
    /// nothing reaches core.
    fn lookup_fence(&self, chat_key: Option<&str>) -> Option<[(&'static str, JValue); 2]> {
        let held = *self.hold.borrow();
        let chat = self
            .answers
            .as_ref()
            .map(|(chat, ..)| chat.clone())
            .or_else(|| chat_key.filter(|_| !held).map(str::to_owned))?;
        let token = self.turn_fence.clone()?;
        Some([
            (
                "turnFence",
                js::obj([("chat", js::s(chat)), ("token", js::s(token))]),
            ),
            ("egress", JValue::Bool(true)),
        ])
    }

    /// [`Self::run_tool`] with `NOEVIA_RUST_READ_FILE` as `read_file` (read once per process in production).
    async fn run_tool_with(&self, run: &ToolRun, read_file: bool) -> Ran {
        // noevia-rs#937 (review finding 2): an egress turn never takes the tools this front runs itself below
        // (read_project_file, Drive, MCP, page save): every call goes to core's execute bridge, where the
        // private-tool refusal and the Diary-folder storage rule are enforced. Local turns keep the native path.
        // noevia-rs#957: nor the front's own card lookups (`write_target` with NOEVIA_RUST_TOOL_EXEC drive/mcp,
        // `edit_target_with` with NOEVIA_RUST_EDIT_TARGET): an egress turn asks core's /tools/target and
        // /tools/edit-target. An egress call with no turn fence is refused before any request to core.
        let native = !self.egress;
        // Track R13: read_project_file answered here when NOEVIA_RUST_READ_FILE is on and the call is one
        // the port answers as core would (project_file_read.rs); core still counts it.
        if native && read_file && run.name == crate::project_file_read::NAME {
            let (data, user, call) = (self.data_dir.clone(), self.user.clone(), run.clone());
            let native = tokio::task::spawn_blocking(move || {
                crate::project_file_read::answer(&data, &user, &call, |u| {
                    crate::project_file_read::account_active(&data, u)
                })
            });
            if let Ok(Some((text, failed))) = native.await {
                return self.answered_here(run, text, failed).await;
            }
        }
        // Track R5: get_current_time answered here when NOEVIA_RUST_CURRENT_TIME is on (never on an egress turn).
        if let Some(ran) = self
            .current_time_here(run, crate::current_time_tool::enabled())
            .await
        {
            return ran;
        }
        // Chat executor slice 2 (NOEVIA_RUST_TOOL_EXEC): a call of a family this front runs itself never
        // reaches core's execute bridge (tool_runner.rs decides once, before any effect). The turn fence is the
        // one the bridge call below would carry, with the same refusals for a held call without one.
        if native && self.app.config.tool_exec.any() {
            let held = *self.hold.borrow();
            let chat = self
                .answers
                .as_ref()
                .map(|(chat, ..)| chat.clone())
                .or_else(|| run.chat_key.clone().filter(|_| !held));
            let fence = match (chat, &self.turn_fence) {
                (Some(chat), Some(token)) => {
                    let approved_at = if held {
                        let at = self.approved_at.load(Ordering::SeqCst);
                        if at <= 0 {
                            return Ran::Aborted;
                        }
                        Some(at)
                    } else {
                        None
                    };
                    Some(crate::tool_runner::TurnFence {
                        chat,
                        token: token.clone(),
                        approved_at,
                    })
                }
                _ if held => return Ran::Aborted,
                _ => None,
            };
            let (tx, hold) = (self.tx.clone(), self.hold.subscribe());
            let native = crate::tool_runner::run(crate::tool_runner::Call {
                app: Arc::clone(&self.app),
                user: self.user.clone(),
                data_dir: self.data_dir.clone(),
                user_dir: self.user_dir.clone(),
                run: run.clone(),
                fence,
                held,
                stopped: Arc::new(move || tx.is_closed() && !*hold.borrow()),
            })
            .await;
            match native {
                Some(crate::tool_runner::Ended {
                    ran:
                        Ran::Done {
                            text,
                            failed,
                            not_run: false,
                        },
                    count: true,
                }) => return self.answered_here(run, text, failed).await,
                Some(ended) => return ended.ran,
                None => {}
            }
        }
        // noevia-rs#957 (rs#956 review finding 3): an egress turn's call reaches core only with the turn's fence
        // (core#444 keeps no record for a call without one, and would run it unchecked): refused here, before the
        // grant check or any other request to core.
        if self.egress && !self.fenced(run) {
            return unfenced(&run.name);
        }
        // Chat executor slice 3: a call core runs under a grant this front checked itself. The front's handle
        // is taken out (single use) and, while what it was checked against still stands, core is asked for its
        // own handle for the same account, chat, scope, binding and exchange: a second grant check, which
        // authorises nothing by itself. No grant there: not run.
        let mut cores_grant = None;
        if self.app.config.chat_grants {
            if let Some(g) = &run.grant {
                let desk = crate::chat_grants::desk(&self.app);
                {
                    // A handle the desk does not hold (spent, expired or forged) answers nothing: refused.
                    let taken = desk.with_handles(|h| {
                        h.take(
                            &g.handle,
                            &self.user,
                            &g.chat,
                            &g.scope,
                            &run.exchange_key,
                            crate::identity::now_ms(),
                        )
                    });
                    match taken {
                        Some(t) if desk.stands(&self.user, &g.chat, &t) => {}
                        _ => return Ran::Refused,
                    }
                    let ask = js::obj([
                        ("user", js::s(self.user.clone())),
                        ("chat", js::s(g.chat.clone())),
                        ("scope", js::s(g.scope.clone())),
                        ("binding", g.binding.clone()),
                        ("exchangeKey", js::s(run.exchange_key.clone())),
                    ]);
                    let Some((200, v)) = self.core_full(GRANT_PATH, &ask, BRIDGE_TIMEOUT).await
                    else {
                        return Ran::Unavailable;
                    };
                    match v.get("handle").as_str() {
                        Some(handle)
                            if v.get("granted") == &JValue::Bool(true)
                                && crate::turn_fence::is_token(handle) =>
                        {
                            cores_grant = Some(chat_turn::host::GrantRun {
                                handle: handle.to_string(),
                                ..g.clone()
                            });
                        }
                        _ => return Ran::Refused,
                    }
                }
            }
        }
        let mut body = vec![
            ("user", js::s(self.user.clone())),
            (
                "projectId",
                run.project_id.clone().map_or(JValue::Null, js::s),
            ),
            ("name", js::s(run.name.clone())),
            ("args", js::s(run.args.clone())),
            (
                "allowed",
                JValue::Arr(run.allowed.iter().cloned().map(js::s).collect()),
            ),
            (
                "routes",
                JValue::Arr(
                    run.routes
                        .iter()
                        .map(|(a, b)| JValue::Arr(vec![js::s(a.clone()), js::s(b.clone())]))
                        .collect(),
                ),
            ),
            ("chatKey", run.chat_key.clone().map_or(JValue::Null, js::s)),
            ("exchangeKey", js::s(run.exchange_key.clone())),
            (
                "editTarget",
                run.edit_target.clone().map_or(JValue::Null, js::s),
            ),
        ];
        // noevia-rs#566: every call carries core's turn fence when the turn has one (core refuses a write in a fenced
        // chat without it, up to its outbound write). A call a card answered after the client left is `held`, with
        // the time it was approved: core refuses it without both; [`Self::held_call_current`] already stopped one
        // without a fence.
        let held = *self.hold.borrow();
        let chat = self
            .answers
            .as_ref()
            .map(|(chat, ..)| chat.clone())
            .or_else(|| run.chat_key.clone().filter(|_| !held));
        match (chat, &self.turn_fence) {
            (Some(chat), Some(token)) => {
                let mut fence = vec![("chat", js::s(chat)), ("token", js::s(token.clone()))];
                if held {
                    let at = self.approved_at.load(Ordering::SeqCst);
                    if at <= 0 {
                        return Ran::Aborted;
                    }
                    fence.push(("approvedAt", JValue::Num(at as f64)));
                    body.push(("held", JValue::Bool(true)));
                }
                body.push(("turnFence", js::obj(fence)));
                // noevia-rs#957 / noevia-core#445 item 2: an egress turn's call is marked, so core refuses a marked
                // call whose fence token it holds no record of (a restart, or a token it never issued).
                if self.egress {
                    body.push(("egress", JValue::Bool(true)));
                }
            }
            _ if held => return Ran::Aborted,
            _ if self.egress => return unfenced(&run.name),
            _ => {}
        }
        if let Some(g) = cores_grant.as_ref().or(run.grant.as_ref()) {
            body.push((
                "grant",
                js::obj([
                    ("handle", js::s(g.handle.clone())),
                    ("chat", js::s(g.chat.clone())),
                    ("scope", js::s(g.scope.clone())),
                    ("binding", g.binding.clone()),
                ]),
            ));
        }
        let body = js::obj(body);
        // Node's tool gets the turn's abort signal when the client leaves and the turn still takes its
        // answer: the front asks core to abort the run, and waits for it.
        let call = self.core_full("/internal/chat/tools/execute", &body, TOOL_TIMEOUT);
        tokio::pin!(call);
        let answer = tokio::select! {
            r = &mut call => r,
            () = self.gone() => {
                self.core_later(
                    "/internal/chat/tools/abort",
                    js::obj([
                        ("user", js::s(self.user.clone())),
                        ("exchangeKey", js::s(run.exchange_key.clone())),
                    ]),
                );
                call.await
            }
        };
        match answer {
            // A grant core did not redeem: the call did not run.
            Some((200, v))
                if run.grant.is_some() && v.get("redeem").as_str() == Some("refused") =>
            {
                Ran::Refused
            }
            Some((200, v)) if v.get("redeem").as_str() == Some("aborted") => Ran::Aborted,
            Some((200, v)) if v.get("redeem").as_str().is_some() => Ran::Unavailable,
            // A grant core refused to read (400) was never run: not checked.
            Some((400, _)) if run.grant.is_some() => Ran::Unavailable,
            Some((200, v)) => Ran::Done {
                text: v.get("text").as_str().unwrap_or("").to_string(),
                failed: v.get("failed") == &JValue::Bool(true),
                not_run: v.get("notRun") == &JValue::Bool(true),
            },
            Some((_, v)) => Ran::Threw(
                v.get("error")
                    .as_str()
                    .unwrap_or("the tool bridge failed")
                    .to_string(),
            ),
            None => Ran::Threw("the tool bridge did not answer".into()),
        }
    }
}

impl Keep for FrontHost {
    fn append_if_last(&self, chat: &str, message: &str, entry: &JValue) -> Result<String, String> {
        use server_projects::transcript::{append_if_last_as, Appended};
        match append_if_last_as(
            &self.data_dir,
            &self.user,
            chat,
            message,
            entry,
            server_projects::journal::Origin::Turn,
        ) {
            Ok(Appended::Saved { .. }) => Ok("saved".into()),
            Ok(Appended::NotLast) => Ok("not-last".into()),
            Ok(Appended::NoUserMessage) => Ok("no-user-message".into()),
            Ok(Appended::Deleted) => Ok("deleted".into()),
            Err(e) => Err(format!("{e:?}")),
        }
    }

    fn keep_partial(&self, chat: &str, file: &JValue) {
        // chat-partial.cjs finish({ keep }): written without the running marker; if that fails, endPartial.
        self.partial.end(|| {
            let path = server_projects::partial::file_for(&self.user_dir, chat);
            if !write_unmarked(&path, &js::stringify(file)) {
                end_partial_file(&self.user_dir, chat);
            }
        });
    }

    fn end_partial(&self, chat: &str) {
        self.partial.end(|| end_partial_file(&self.user_dir, chat));
    }

    fn tombstoned(&self, chat: &str) -> bool {
        server_projects::transcript::tombstoned(&self.user_dir, chat).unwrap_or(false)
    }

    fn delete_unlisted(&self, chat: &str) {
        let _ = server_projects::chat_delete::delete(
            &self.data_dir,
            &self.user,
            chat,
            server_projects::chat_delete::Kind::Unlisted,
            server_projects::journal::Origin::Turn,
            server_store::RustProjects::owned(),
        );
    }
}

/// Skills as the bridges carry them: `[{file, hash, name}]`.
fn skills_json(list: &[Skill]) -> JValue {
    JValue::Arr(
        list.iter()
            .map(|k| {
                js::obj([
                    ("file", js::s(k.file.clone())),
                    ("hash", js::s(k.hash.clone())),
                    ("name", js::s(k.name.clone())),
                ])
            })
            .collect(),
    )
}

/// `[{file, hash, name}]` read back; `None` for anything else.
fn skills_of(v: &JValue) -> Option<Vec<Skill>> {
    let JValue::Arr(items) = v else { return None };
    items
        .iter()
        .map(|k| {
            Some(Skill {
                file: k.get("file").as_str()?.to_string(),
                hash: k.get("hash").as_str()?.to_string(),
                name: k.get("name").as_str()?.to_string(),
            })
        })
        .collect()
}

/// Resolves once the client has gone (the response body dropped).
/// Sends a request, bounding only the connect and the response headers by `first_byte_ms` (the body is
/// never cut by it, unlike reqwest's total `timeout`).
/// The gate's lease header (inference-gate-client.cjs `LEASE_HEADER`) and refusal-code header
/// (`REFUSAL_HEADER`).
const LEASE_HEADER: &str = "x-noevia-lease";
const GATE_REFUSAL_HEADER: &str = "x-noevia-gate-refusal";

/// An engine answer's headers for the turn. `x-noevia-gate-refusal` is the inference gate's own word, so it
/// counts only on a request sent under the turn's gate lease (`gated`); from any other upstream (a provider
/// row, a cloud default) it is dropped, so a provider cannot pass its error off as a gate refusal with a
/// code and a retry hint (noevia-rs#831).
fn answer_headers(headers: &reqwest::header::HeaderMap, gated: bool) -> Vec<(String, String)> {
    headers
        .iter()
        .filter(|(k, _)| gated || k.as_str() != GATE_REFUSAL_HEADER)
        .filter_map(|(k, v)| {
            v.to_str()
                .ok()
                .map(|v| (k.as_str().to_string(), v.to_string()))
        })
        .collect()
}

/// The lease value a request carried, if any.
/// inference-gate-client.cjs `fetch`: a request the gate answers 409 `lease_unknown` (a forced reload
/// or unload ended the lease, or it idled out) takes a new lease (`renew`, given the value it carried)
/// and is sent again once. `send` answers the lease value the request carried (the turn's current
/// lease, not the one its headers were built with); that value is what `renew` is given. Without a
/// lease it carried, or when the renewal is refused, the gate's answer goes back as it is.
async fn with_lease_renewal<S, SF, R, RF>(
    mut send: S,
    renew: R,
) -> Result<reqwest::Response, String>
where
    S: FnMut() -> SF,
    SF: std::future::Future<Output = Result<(reqwest::Response, Option<String>), String>>,
    R: FnOnce(String) -> RF,
    RF: std::future::Future<Output = bool>,
{
    let (answer, carried) = send().await?;
    let unknown = answer.status() == reqwest::StatusCode::CONFLICT
        && answer
            .headers()
            .get(GATE_REFUSAL_HEADER)
            .is_some_and(|v| v.as_bytes() == b"lease_unknown");
    match carried {
        Some(sent) if unknown => {
            if renew(sent).await {
                drop(answer);
                send().await.map(|(a, _)| a)
            } else {
                Ok(answer)
            }
        }
        _ => Ok(answer),
    }
}

async fn send_bounded(
    r: reqwest::RequestBuilder,
    first_byte_ms: Option<u64>,
) -> Result<reqwest::Response, String> {
    let sent = match first_byte_ms {
        Some(ms) => tokio::time::timeout(Duration::from_millis(ms), r.send())
            .await
            .map_err(|_| "timed out waiting for the engine".to_string())?,
        None => r.send().await,
    };
    sent.map_err(|e| e.without_url().to_string())
}

/// The next body chunk, or `None` when `idle_ms` passes without one.
async fn chunk_within(
    response: &mut reqwest::Response,
    idle_ms: Option<u64>,
) -> Option<Result<Option<Bytes>, reqwest::Error>> {
    let next = response.chunk();
    match idle_ms {
        Some(ms) => tokio::time::timeout(Duration::from_millis(ms), next)
            .await
            .ok(),
        None => Some(next.await),
    }
}

async fn closed(tx: &mpsc::UnboundedSender<Bytes>) {
    tx.closed().await;
}

fn uuid_v4() -> String {
    use rand_core::RngCore;
    let mut b = [0u8; 16];
    rand_core::OsRng.fill_bytes(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// sbstndalton/noevia-rs#843 R-c and N1: a provider row's `Authorization` goes out sensitive; with
    /// the default row's bearer it is sent once, that bearer, last; the lease is the current one.
    #[test]
    fn engine_headers_send_the_bearer_sensitive_and_once() {
        let c = reqwest::Client::new();
        let hs = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect()
        };
        let row = hs(&[
            ("Content-Type", "application/json"),
            ("Authorization", "Bearer sk-qa-row"),
        ]);
        let (r, sent) = engine_headers(c.post("http://127.0.0.1:9/x"), &row, None, None);
        let req = r.build().unwrap();
        let auth: Vec<_> = req
            .headers()
            .get_all(header::AUTHORIZATION)
            .iter()
            .collect();
        assert_eq!(auth.len(), 1);
        let a = auth.first().unwrap();
        assert!(a.is_sensitive());
        assert_eq!(a.to_str().unwrap(), "Bearer sk-qa-row");
        assert_eq!(sent, None);

        let with_lease = hs(&[
            (LEASE_HEADER, "T1"),
            ("authorization", "Bearer sk-qa-forged"),
        ]);
        let deploy = crate::bearer::bearer("sk-qa-deploy");
        let (r, sent) = engine_headers(
            c.post("http://127.0.0.1:9/x"),
            &with_lease,
            Some("T2".into()),
            deploy,
        );
        let req = r.build().unwrap();
        let auth: Vec<_> = req
            .headers()
            .get_all(header::AUTHORIZATION)
            .iter()
            .collect();
        assert_eq!(auth.len(), 1, "never two Authorization headers");
        let a = auth.first().unwrap();
        assert!(a.is_sensitive());
        assert_eq!(a.to_str().unwrap(), "Bearer sk-qa-deploy");
        assert_eq!(req.headers()[LEASE_HEADER], "T2");
        assert_eq!(sent.as_deref(), Some("T2"));
    }

    /// A one-connection engine on loopback: `script` writes what it likes after the request is read.
    async fn engine<F, Fut>(script: F) -> String
    where
        F: FnOnce(tokio::net::TcpStream) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send,
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = sock.read(&mut buf).await;
            script(sock).await;
        });
        url
    }

    fn post(url: &str) -> reqwest::RequestBuilder {
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(url)
            .body("{}")
    }

    #[tokio::test]
    async fn slow_headers_are_refused_at_the_first_byte_deadline() {
        let url = engine(|_sock| async move {
            // The socket stays open, no header sent.
            tokio::time::sleep(Duration::from_secs(5)).await;
            drop(_sock);
        })
        .await;
        let t = std::time::Instant::now();
        let e = send_bounded(post(&url), Some(200)).await.unwrap_err();
        assert_eq!(e, "timed out waiting for the engine");
        assert!(t.elapsed() < Duration::from_secs(3));
    }

    #[tokio::test]
    async fn a_stream_longer_than_the_deadline_with_chunks_flowing_completes() {
        let url = engine(|mut sock| async move {
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n")
                .await;
            for _ in 0..6 {
                tokio::time::sleep(Duration::from_millis(100)).await;
                let _ = sock.write_all(b"1\r\nx\r\n").await;
            }
            let _ = sock.write_all(b"0\r\n\r\n").await;
        })
        .await;
        // The deadline (250 ms) is shorter than the whole stream (about 600 ms).
        let mut r = send_bounded(post(&url), Some(250)).await.unwrap();
        let mut got = 0;
        while let Some(c) = chunk_within(&mut r, Some(1000)).await.unwrap().unwrap() {
            got += c.len();
        }
        assert_eq!(got, 6);
    }

    #[tokio::test]
    async fn an_idle_stream_ends_at_the_idle_limit() {
        let url = engine(|mut sock| async move {
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\nx\r\n")
                .await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        })
        .await;
        let mut r = send_bounded(post(&url), Some(1000)).await.unwrap();
        assert!(chunk_within(&mut r, Some(200))
            .await
            .unwrap()
            .unwrap()
            .is_some());
        let t = std::time::Instant::now();
        assert!(chunk_within(&mut r, Some(200)).await.is_none());
        assert!(t.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn routed_local_reads_unset_0_and_1_and_names_the_token_only_when_on() {
        assert_eq!(RoutedLocal::parse(None), Ok(RoutedLocal::Off));
        assert_eq!(RoutedLocal::parse(Some("")), Ok(RoutedLocal::Off));
        assert_eq!(RoutedLocal::parse(Some(" 0 ")), Ok(RoutedLocal::Off));
        assert_eq!(RoutedLocal::parse(Some("1")), Ok(RoutedLocal::On));
        for bad in ["true", "on", "yes", "2", "rust", "1,1", "routed-local"] {
            assert!(RoutedLocal::parse(Some(bad)).is_err(), "{bad}");
        }
        assert_eq!(RoutedLocal::default(), RoutedLocal::Off);
        // Off is today's header, byte for byte.
        assert_eq!(RoutedLocal::Off.caps(), chat_turn::handoff::HANDOFF_CAPS);
        // On is today's tokens and one more, last.
        assert_eq!(
            RoutedLocal::On.caps(),
            format!("{},{ROUTED_LOCAL_CAP}", chat_turn::handoff::HANDOFF_CAPS)
        );
        let tokens: Vec<&str> = RoutedLocal::On.caps().split(',').collect();
        assert_eq!(
            tokens.iter().filter(|t| **t == ROUTED_LOCAL_CAP).count(),
            1,
            "named once"
        );
        assert!(!chat_turn::handoff::HANDOFF_CAPS
            .split(',')
            .any(|t| t == ROUTED_LOCAL_CAP));
        let token = HeaderValue::from_static("qa-secret");
        for (switch, caps) in [
            (RoutedLocal::Off, chat_turn::handoff::HANDOFF_CAPS),
            (RoutedLocal::On, HANDOFF_CAPS_ROUTED_LOCAL.as_str()),
        ] {
            let [(secret_name, secret), (caps_name, value)] =
                handoff_headers(token.clone(), switch, ChatProviders::Off, ChatEgress::Off);
            assert_eq!(secret_name, HANDOFF_HEADER);
            assert_eq!(secret, token);
            assert_eq!(caps_name, chat_turn::handoff::HANDOFF_CAPS_HEADER);
            assert_eq!(value.to_str().unwrap(), caps);
        }
    }

    /// noevia#2996 stage A2: `NOEVIA_RUST_CHAT_PROVIDERS` names `providers` only when on, after every
    /// other token (the routed-local one included); off, the header is today's byte for byte.
    #[test]
    fn chat_providers_reads_unset_0_and_1_and_names_the_token_only_when_on() {
        assert_eq!(ChatProviders::parse(None), Ok(ChatProviders::Off));
        assert_eq!(ChatProviders::parse(Some("")), Ok(ChatProviders::Off));
        assert_eq!(ChatProviders::parse(Some(" 0 ")), Ok(ChatProviders::Off));
        assert_eq!(ChatProviders::parse(Some(" 1 ")), Ok(ChatProviders::On));
        for bad in ["true", "on", "yes", "2", "providers", "1,1"] {
            assert!(ChatProviders::parse(Some(bad)).is_err(), "{bad}");
        }
        assert_eq!(ChatProviders::default(), ChatProviders::Off);
        assert_eq!(PROVIDERS_CAP, "providers");
        assert!(!chat_turn::handoff::HANDOFF_CAPS
            .split(',')
            .any(|t| t == PROVIDERS_CAP));
        let token = HeaderValue::from_static("qa-secret");
        for (routed, providers, caps) in [
            (
                RoutedLocal::Off,
                ChatProviders::Off,
                chat_turn::handoff::HANDOFF_CAPS.to_string(),
            ),
            (
                RoutedLocal::On,
                ChatProviders::Off,
                HANDOFF_CAPS_ROUTED_LOCAL.to_string(),
            ),
            (
                RoutedLocal::Off,
                ChatProviders::On,
                format!("{},providers", chat_turn::handoff::HANDOFF_CAPS),
            ),
            (
                RoutedLocal::On,
                ChatProviders::On,
                format!("{},providers", HANDOFF_CAPS_ROUTED_LOCAL.as_str()),
            ),
        ] {
            let [(_, secret), (caps_name, value)] =
                handoff_headers(token.clone(), routed, providers, ChatEgress::Off);
            assert_eq!(secret, token);
            assert_eq!(caps_name, chat_turn::handoff::HANDOFF_CAPS_HEADER);
            assert_eq!(value.to_str().unwrap(), caps, "{routed:?} {providers:?}");
            // What core reads from it (chat-upstream's mirror of its caps parsing).
            let named = chat_upstream::refusal::caps(value.to_str().unwrap());
            assert_eq!(
                named.contains(&PROVIDERS_CAP),
                providers == ChatProviders::On
            );
        }
    }

    /// #844 PR-B `switch_off_caps_byte_equal`: `NOEVIA_RUST_CHAT_EGRESS` reads unset, 0 and 1 only; off, the caps are
    /// today's byte for byte whatever else is on; on, `egress-gate-v1` is named once, last, after `providers`, and
    /// core's mirror lifts an external row only then.
    #[test]
    fn switch_off_caps_byte_equal() {
        assert_eq!(ChatEgress::parse(None), Ok(ChatEgress::Off));
        assert_eq!(ChatEgress::parse(Some("")), Ok(ChatEgress::Off));
        assert_eq!(ChatEgress::parse(Some(" 0 ")), Ok(ChatEgress::Off));
        assert_eq!(ChatEgress::parse(Some(" 1 ")), Ok(ChatEgress::On));
        for bad in ["true", "on", "yes", "2", "egress-gate-v1", "1,1"] {
            let err = ChatEgress::parse(Some(bad)).unwrap_err();
            assert!(!err.contains(bad), "must not echo the value: {err}");
        }
        assert_eq!(ChatEgress::default(), ChatEgress::Off);
        assert_eq!(EGRESS_CAP, "egress-gate-v1");
        assert!(!chat_turn::handoff::HANDOFF_CAPS
            .split(',')
            .any(|t| t == EGRESS_CAP));
        let token = HeaderValue::from_static("qa-secret");
        for routed in [RoutedLocal::Off, RoutedLocal::On] {
            for providers in [ChatProviders::Off, ChatProviders::On] {
                // Off: exactly the header this front sent before #844.
                let [_, (_, before)] =
                    handoff_headers(token.clone(), routed, providers, ChatEgress::Off);
                let want = match providers {
                    ChatProviders::Off => routed.caps().to_string(),
                    ChatProviders::On => format!("{},providers", routed.caps()),
                };
                assert_eq!(before.to_str().unwrap(), want, "{routed:?} {providers:?}");
                let [_, (_, on)] =
                    handoff_headers(token.clone(), routed, providers, ChatEgress::On);
                let named = chat_upstream::refusal::caps(on.to_str().unwrap());
                match providers {
                    // Never named without `providers` (config.rs refuses that start anyway).
                    ChatProviders::Off => assert_eq!(on, before),
                    ChatProviders::On => {
                        assert_eq!(on.to_str().unwrap(), format!("{want},egress-gate-v1"));
                        assert_eq!(named.iter().filter(|t| **t == EGRESS_CAP).count(), 1);
                    }
                }
                let external = chat_upstream::refusal::Facts {
                    provider_id: Some("qa-external".into()),
                    default_provider_id: Some("default".into()),
                    external: true,
                    ..Default::default()
                };
                let before_named = chat_upstream::refusal::caps(before.to_str().unwrap());
                assert_eq!(
                    chat_upstream::refusal::with_caps(&external, &before_named),
                    Some("provider")
                );
                assert_eq!(
                    chat_upstream::refusal::with_caps(&external, &named).is_none(),
                    providers == ChatProviders::On
                );
            }
        }
    }

    #[test]
    fn concurrent_starts_leave_the_last_installed_mark_newest() {
        let marks: Vec<Arc<TurnMark>> = std::thread::scope(|s| {
            let hs: Vec<_> = (0..16)
                .map(|_| s.spawn(|| TurnMark::start("qa-user-race", "qa-chat-race")))
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        // Exactly one is the latest, and it holds the highest id (allocation and insert are one step).
        let latest: Vec<_> = marks.iter().filter(|m| m.latest()).collect();
        let top = marks.iter().map(|m| m.turn).max().unwrap();
        assert_eq!(latest.iter().map(|m| m.turn).collect::<Vec<_>>(), [top]);
    }

    /// noevia#3002: the newest-turn half of the late-approval recheck, with the transcript position unchanged: a
    /// newer native turn that took a mark in the chat (any retry, regenerate or resend) makes the held call stale,
    /// and `left` ends the old turn at once, though nothing was written to the transcript.
    #[test]
    fn a_newer_turns_mark_alone_makes_a_held_call_stale_and_the_turn_left() {
        let old = TurnMark::start("qa-user-3002", "qa-chat-1");
        // Nothing newer: the position is the same and the mark is the latest, so the call stays current and the
        // held turn is not left though its client is gone.
        assert!(held_answer_current(Some(4), Some(4), &old));
        assert!(!turn_is_left(true, true, Some(&old)));
        // The position check still counts on its own: moved, or never known.
        assert!(!held_answer_current(Some(4), Some(5), &old));
        assert!(!held_answer_current(None, None, &old));
        // A newer native turn starts in the chat DURING the gate's awaits: only its mark changed.
        let newer = TurnMark::start("qa-user-3002", "qa-chat-1");
        assert!(
            !held_answer_current(Some(4), Some(4), &old),
            "the stale mark stops the call"
        );
        assert!(held_answer_current(Some(4), Some(4), &newer));
        assert!(
            turn_is_left(true, true, Some(&old)),
            "and the old turn is left at once"
        );
        assert!(!turn_is_left(true, true, Some(&newer)));
        // No hold, or the client still there: the mark does not matter; a turn with no record is never held.
        assert!(!turn_is_left(false, true, Some(&old)));
        assert!(turn_is_left(true, false, Some(&newer)));
        assert!(turn_is_left(true, true, None));
    }

    #[test]
    fn a_newer_turn_in_the_chat_makes_the_older_one_stale() {
        let old = TurnMark::start("qa-user-mark", "qa-chat-1");
        assert!(old.latest());
        let other_chat = TurnMark::start("qa-user-mark", "qa-chat-2");
        let other_user = TurnMark::start("qa-user-mark-2", "qa-chat-1");
        assert!(old.latest() && other_chat.latest() && other_user.latest());
        // A retry, regenerate or resend in the same chat: the old turn is no longer the newest, whatever its text.
        let newer = TurnMark::start("qa-user-mark", "qa-chat-1");
        assert!(!old.latest() && newer.latest());
        // The old turn ending does not take the newer one's entry with it; the newest one's end removes it.
        drop(old);
        assert!(newer.latest());
        // A newer turn that ends (or aborts) first: the older mark stays stale.
        let older = TurnMark::start("qa-user-mark", "qa-chat-1");
        let newest = TurnMark::start("qa-user-mark", "qa-chat-1");
        drop(newest);
        assert!(!older.latest() && !newer.latest());
        drop(older);
        drop(newer);
        assert!(!TURNS
            .lock()
            .unwrap()
            .contains_key(&("qa-user-mark".to_string(), "qa-chat-1".to_string())));
    }

    #[test]
    fn the_switch_reads_node_native_and_accounts() {
        assert_eq!(Switch::parse(None), Ok(Switch::Node));
        assert_eq!(Switch::parse(Some(" node ")), Ok(Switch::Node));
        assert_eq!(Switch::parse(Some("native")), Ok(Switch::All));
        let some = Switch::parse(Some("native:qa-user-1, qa-user-2")).unwrap();
        assert!(some.names("qa-user-2") && !some.names("qa-user-3"));
        assert!(Switch::parse(Some("native:")).is_err());
        assert!(Switch::parse(Some("rust")).is_err());
        assert!(Switch::parse(Some("native:a b")).is_err());
        assert!(!Switch::Node.names("x"));
    }

    #[test]
    fn a_card_request_becomes_the_registry_question_once_included() {
        let request = |once: bool| {
            js::obj([
                ("id", js::s("ap-1")),
                ("userId", js::s("qa-user")),
                ("chatId", js::s("qa-chat-1")),
                ("scope", js::s("project:qa")),
                ("binding", js::obj([("user", js::s("qa-user"))])),
                ("once", JValue::Bool(once)),
            ])
        };
        let q = question("qa-user", &request(true)).unwrap();
        assert!(q.once);
        assert_eq!(
            (q.id.as_str(), q.chat.as_deref(), q.scope.as_deref()),
            ("ap-1", Some("qa-chat-1"), Some("project:qa"))
        );
        assert_eq!(q.binding, Some(serde_json::json!({"user": "qa-user"})));
        assert!(!question("qa-user", &request(false)).unwrap().once);
        let no_chat = js::obj([
            ("id", js::s("ap-2")),
            ("chatId", JValue::Null),
            ("scope", js::s("")),
            ("binding", JValue::Null),
            ("once", JValue::Bool(false)),
        ]);
        let q = question("qa-user", &no_chat).unwrap();
        assert_eq!((q.chat, q.scope, q.binding), (None, None, None));
        assert!(question("qa-user", &js::obj([("once", JValue::Bool(true))])).is_none());
    }

    #[test]
    fn the_start_of_a_turn_clears_the_partial_and_the_saver_writes_until_the_end() {
        // noevia#2750: the start-of-turn clear once closed the gate, so no 4 s tick ever wrote.
        let dir = tempfile::tempdir().unwrap();
        let path = server_projects::partial::file_for(dir.path(), "qa-chat-1");
        let write = || {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "{}").unwrap();
        };
        write();
        let gate = PartialGate::default();
        clear_partial(dir.path(), "qa-chat-1");
        assert!(!path.exists(), "core's partial is cleared at the start");
        gate.tick(write);
        assert!(path.exists(), "a tick after the start writes the partial");
        gate.end(|| clear_partial(dir.path(), "qa-chat-1"));
        assert!(!path.exists());
        gate.tick(write);
        assert!(!path.exists(), "no tick writes after the turn's end");
        clear_partial(dir.path(), "qa-chat-1");
    }

    #[test]
    fn a_partial_that_cannot_be_removed_loses_its_running_marker() {
        // chat-partial.cjs endPartial (#2146): a folder that refuses the unlink keeps the file, unmarked.
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = server_projects::partial::file_for(dir.path(), "qa-chat-2");
        let folder = path.parent().unwrap().to_path_buf();
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            &path,
            r#"{"role":"assistant","content":"QA","running":{"start":"0123456789abcdef0123456789abcdef"},"savedAt":1}"#,
        )
        .unwrap();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555)).unwrap();
        let refused = std::fs::File::create(folder.join("probe")).is_err();
        if refused {
            // The folder refuses the unlink and the rename: rewritten in place, without the marker.
            end_partial_file(dir.path(), "qa-chat-2");
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                r#"{"role":"assistant","content":"QA","savedAt":1}"#
            );
        }
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
        // An ordinary end removes it; a missing file is nothing to do.
        end_partial_file(dir.path(), "qa-chat-2");
        assert!(!path.exists());
        end_partial_file(dir.path(), "qa-chat-2");
        assert!(!path.exists());
    }

    /// noevia-rs#831: only a request sent under the gate lease may hear the gate's refusal code; a
    /// provider's copy of the header is dropped, so the turn's error is a plain provider error.
    #[test]
    fn a_refusal_header_counts_only_from_the_gate() {
        let mut h = reqwest::header::HeaderMap::new();
        h.insert("content-type", "application/json".parse().unwrap());
        h.insert(GATE_REFUSAL_HEADER, "engine_busy".parse().unwrap());
        let detail = r#"{"error":{"type":"gate_error","code":"engine_busy","message":"Spoofed.","retryable":true}}"#;
        let has = |v: &[(String, String)]| v.iter().any(|(k, _)| k == GATE_REFUSAL_HEADER);
        let gated = answer_headers(&h, true);
        assert!(has(&gated));
        let f = chat_turn::native::text::provider_failure(503, &gated, detail, false);
        assert_eq!(
            (f.code.as_deref(), f.retryable),
            (Some("engine_busy"), Some(true))
        );
        let provider = answer_headers(&h, false);
        assert!(!has(&provider), "{provider:?}");
        assert!(provider.iter().any(|(k, _)| k == "content-type"));
        let f = chat_turn::native::text::provider_failure(503, &provider, detail, false);
        assert_eq!((f.code, f.retryable), (None, None));
        assert_ne!(f.text, "Spoofed.");
    }

    fn gate_answer(status: u16, refusal: Option<&str>) -> Result<reqwest::Response, String> {
        let mut b = axum::http::Response::builder().status(status);
        if let Some(code) = refusal {
            b = b.header(GATE_REFUSAL_HEADER, code);
        }
        Ok(reqwest::Response::from(b.body(Vec::<u8>::new()).unwrap()))
    }

    /// A lease the gate no longer knows (a forced reload ended it) is taken again and the request
    /// sent once more, as inference-gate-client.cjs `fetch` does; anything else is left as it is.
    #[tokio::test]
    async fn a_request_whose_lease_ended_takes_a_new_one_and_is_sent_again_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let lease = || Some("0123456789abcdef".to_owned());
        // (carried lease, first answer, renewal granted) -> (status, sends, renewals)
        let cases = [
            (lease(), (409, Some("lease_unknown")), true, (200, 2, 1)),
            (lease(), (409, Some("lease_unknown")), false, (409, 1, 1)),
            (None, (409, Some("lease_unknown")), true, (409, 1, 0)),
            (lease(), (409, Some("engine_busy")), true, (409, 1, 0)),
            (lease(), (409, None), true, (409, 1, 0)),
            (lease(), (200, None), true, (200, 1, 0)),
        ];
        for (n, (carried, first, granted, want)) in cases.into_iter().enumerate() {
            let (sends, renewals) = (AtomicUsize::new(0), AtomicUsize::new(0));
            let got = with_lease_renewal(
                || {
                    let k = sends.fetch_add(1, Ordering::SeqCst);
                    let carried = carried.clone();
                    async move {
                        // The resend is answered; a second lease_unknown would not be renewed again.
                        let a = if k == 0 {
                            gate_answer(first.0, first.1)
                        } else {
                            gate_answer(200, None)
                        };
                        a.map(|a| (a, carried))
                    }
                },
                |sent| {
                    assert_eq!(Some(&sent), carried.as_ref(), "{n}");
                    renewals.fetch_add(1, Ordering::SeqCst);
                    async move { granted }
                },
            )
            .await
            .unwrap();
            assert_eq!(
                (
                    got.status().as_u16(),
                    sends.load(Ordering::SeqCst),
                    renewals.load(Ordering::SeqCst)
                ),
                want,
                "case {n}"
            );
        }
    }

    /// sbstndalton/noevia-rs#609 review BLOCKER: two lease losses on separate requests of one turn.
    /// Every request was built with the turn's first lease (T1) in its headers; after the first loss
    /// the turn holds T2, and the next request carries T2. When T2 ends too, the renewal must be about
    /// T2 (and take T3), not about T1, which `renew_lease` reads as "renewed meanwhile" and would answer
    /// by sending the dead T2 again. Mirrors `send_engine` (current lease replaces the header) and
    /// `renew_lease` (a stale value is not renewed again).
    #[tokio::test]
    async fn a_second_lost_lease_in_one_turn_is_renewed_again() {
        use std::sync::Mutex as M;
        let current = M::new(Some("T1".to_owned()));
        let dead = M::new(vec!["T1".to_owned()]);
        let renewed_for = M::new(Vec::<String>::new());
        let next = M::new(2u32);
        let send = || {
            let sent = current
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| "T1".into());
            let lost = dead.lock().unwrap().contains(&sent);
            async move {
                let a = if lost {
                    gate_answer(409, Some("lease_unknown"))
                } else {
                    gate_answer(200, None)
                };
                a.map(|a| (a, Some(sent)))
            }
        };
        let renew = |sent: String| {
            renewed_for.lock().unwrap().push(sent.clone());
            let mut c = current.lock().unwrap();
            let ok = if c.as_deref() != Some(sent.as_str()) {
                c.is_some()
            } else {
                let mut n = next.lock().unwrap();
                *c = Some(format!("T{n}"));
                *n += 1;
                true
            };
            async move { ok }
        };
        // Request A: T1 was ended by a forced reload.
        let a = with_lease_renewal(send, renew).await.unwrap();
        assert_eq!(a.status().as_u16(), 200);
        // Request B (its headers still say T1): the turn's T2 is ended too.
        dead.lock().unwrap().push("T2".into());
        let b = with_lease_renewal(send, renew).await.unwrap();
        assert_eq!(
            b.status().as_u16(),
            200,
            "the second loss takes a new lease"
        );
        assert_eq!(*renewed_for.lock().unwrap(), ["T1", "T2"]);
        assert_eq!(current.lock().unwrap().as_deref(), Some("T3"));
    }

    /// #844 R1 (noevia-rs#901): a result the cloud hold keeps back is logged through the production host as Node
    /// logs it: routing-modes' codes-only entry in the decision log (core `recordDecision('routing', entry)`), not
    /// only the stderr line.
    #[tokio::test]
    async fn a_held_result_writes_the_routing_entry_through_the_front_host() {
        let d = tempfile::tempdir().unwrap();
        let config = crate::config::Config::from_lookup(|key| match key {
            "UI_DATA_DIR" => Some(d.path().display().to_string()),
            "NOEVIA_LEGACY_UPSTREAM" => Some("http://127.0.0.1:9".into()),
            _ => None,
        })
        .unwrap();
        let app = App::new(config);
        let (tx, _rx) = mpsc::unbounded_channel();
        let host = FrontHost {
            approvals: approvals(&app),
            app,
            user: "qa-user".into(),
            user_dir: d.path().join("qa-user"),
            data_dir: d.path().to_path_buf(),
            tx,
            queued: Arc::new(Queued::default()),
            saving: Mutex::new(Saving::new(TurnRecord::new(crate::identity::now_ms))),
            partial: PartialGate::default(),
            journal: OnceLock::new(),
            lease: Mutex::new(None),
            lease_token: Mutex::new(None),
            lease_model: Mutex::new(None),
            client: reqwest::Client::new(),
            #[cfg(feature = "rust-storage-reads")]
            default_key: None,
            hold: tokio::sync::watch::Sender::new(false),
            answers: None,
            turn_fence: None,
            approved_at: AtomicI64::new(0),
            egress: false,
            detach: None,
        };
        // A granted cloud route; the tool result holds a (synthetic) IBAN: the turn's own hold decides it.
        let frame = chat_egress::Frame {
            route_cloud: true,
            ..Default::default()
        };
        let boxes = [chat_egress::CatalogueBox {
            id: "qa-notes",
            tools: vec!["qa_notes_search"],
        }];
        let turn = chat_egress::TurnEgress::build(&frame, true, &boxes).unwrap();
        let mut hold = chat_egress::CloudHold::default();
        let held = turn
            .hold(
                &mut hold,
                "qa_notes_search",
                "QA: DE89 3704 0044 0532 0130 00",
            )
            .unwrap();
        Host::routing_held(&host, &held.log, &held.line);
        let text =
            std::fs::read_to_string(d.path().join(crate::chat_framing_native::DECISION_FILE))
                .unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 1, "{text}");
        let v = wtf16::parse(lines.first().unwrap()).unwrap();
        let keys: Vec<&str> = match &v {
            JValue::Obj(fields) => fields.iter().map(|(k, _)| k.as_str()).collect(),
            _ => Vec::new(),
        };
        assert_eq!(
            keys,
            ["at", "kind", "mode", "route", "reason", "flag"],
            "codes only"
        );
        assert_eq!(v.get("kind").as_str(), Some("routing"));
        assert_eq!(v.get("mode").as_str(), Some("tool-result"));
        assert_eq!(v.get("route").as_str(), Some("held"));
        assert_eq!(v.get("reason").as_str(), Some("sensitive-rule"));
        assert_eq!(v.get("flag").as_str(), Some("iban"));
        assert!(!text.contains("DE89"), "no result text");
    }

    /// noevia-rs#937: a mock of core's bridge on an ephemeral loopback port. Every request's path is kept; each
    /// answer is a tool result core ran (`core-answer`).
    async fn core_bridge() -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
        let (url, paths, _) = core_bridge_bodies().await;
        (url, paths)
    }

    type Seen = Arc<std::sync::Mutex<Vec<String>>>;

    /// noevia-rs#957: [`core_bridge`], with each request's body kept as well (in the order of the paths).
    async fn core_bridge_bodies() -> (String, Seen, Seen) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let paths = Arc::new(std::sync::Mutex::new(Vec::new()));
        let bodies = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = Arc::clone(&paths);
        let kept = Arc::clone(&bodies);
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let (seen, kept) = (Arc::clone(&seen), Arc::clone(&kept));
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    // Headers, then the body by its length.
                    let (head_end, length) = loop {
                        let Ok(n) = sock.read(&mut chunk).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(chunk.get(..n).unwrap_or_default());
                        if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(buf.get(..at).unwrap_or_default())
                                .to_ascii_lowercase();
                            let length = head
                                .lines()
                                .find_map(|l| l.strip_prefix("content-length:"))
                                .and_then(|v| v.trim().parse::<usize>().ok())
                                .unwrap_or(0);
                            break (at + 4, length);
                        }
                    };
                    while buf.len() < head_end + length {
                        match sock.read(&mut chunk).await {
                            Ok(n) if n > 0 => {
                                buf.extend_from_slice(chunk.get(..n).unwrap_or_default())
                            }
                            _ => return,
                        }
                    }
                    let line = String::from_utf8_lossy(&buf);
                    let path = line.split(' ').nth(1).unwrap_or("").to_string();
                    let sent = String::from_utf8_lossy(buf.get(head_end..).unwrap_or_default());
                    kept.lock().unwrap().push(sent.into_owned());
                    seen.lock().unwrap().push(path);
                    let body = r#"{"text":"core-answer","failed":false}"#;
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(reply.as_bytes()).await;
                });
            }
        });
        (url, paths, bodies)
    }

    const TOOL_USER: &str = "00000000-0000-4000-8000-0000000009a7";

    /// noevia-rs#937: a front host for `TOOL_USER` (an active account with one QA project file) whose core bridge
    /// is `core`; `egress` as a handed-off external row's or cloud route's turn sets it.
    fn tool_host(
        d: &Path,
        core: &str,
        tool_exec: Option<&str>,
        egress: bool,
    ) -> (FrontHost, mpsc::UnboundedReceiver<Bytes>) {
        static SCHEMA: OnceLock<&'static str> = OnceLock::new();
        let schema = SCHEMA.get_or_init(|| {
            include_str!("../../../crates/server-store/tests/fixtures/node-schema.sql")
        });
        let db = server_store::rusqlite::Connection::open(server_store::db_path(d)).unwrap();
        db.execute_batch(schema).unwrap();
        db.execute(
            "INSERT INTO users(id,username,username_norm,display_name,role,password_hash,webauthn_user_id,created_at,updated_at) VALUES(?1,'qa-tools','qa-tools','QA tools','member','x',?1,1,1)",
            [TOOL_USER],
        )
        .unwrap();
        drop(db);
        let user_dir = d.join("users").join(TOOL_USER);
        std::fs::create_dir_all(&user_dir).unwrap();
        std::fs::write(
            user_dir.join("projects.json"),
            r#"{"projects":[{"id":"qa-proj","name":"QA","files":[{"name":"QA-notes.md","content":"QA notes text"}]}]}"#,
        )
        .unwrap();
        let config = crate::config::Config::from_lookup(|key| match key {
            "UI_DATA_DIR" => Some(d.display().to_string()),
            "NOEVIA_LEGACY_UPSTREAM" => Some(core.to_string()),
            "NOEVIA_PROJECT_STORE_TOKEN" => Some("qa-bridge-token".into()),
            crate::tool_runner::SWITCH => tool_exec.map(str::to_string),
            _ => None,
        })
        .unwrap();
        let app = App::new(config);
        let (tx, rx) = mpsc::unbounded_channel();
        let host = FrontHost {
            approvals: approvals(&app),
            app,
            user: TOOL_USER.into(),
            user_dir,
            data_dir: d.to_path_buf(),
            tx,
            queued: Arc::new(Queued::default()),
            saving: Mutex::new(Saving::new(TurnRecord::new(crate::identity::now_ms))),
            partial: PartialGate::default(),
            journal: OnceLock::new(),
            lease: Mutex::new(None),
            lease_token: Mutex::new(None),
            lease_model: Mutex::new(None),
            client: reqwest::Client::new(),
            #[cfg(feature = "rust-storage-reads")]
            default_key: None,
            hold: tokio::sync::watch::Sender::new(false),
            answers: None,
            // noevia-rs#957: an egress turn runs with core's turn fence (a call without one is refused).
            turn_fence: egress.then(|| QA_FENCE.to_string()),
            approved_at: AtomicI64::new(0),
            egress,
            detach: None,
        };
        (host, rx)
    }

    fn tool_call(name: &str, args: &str, allowed: &[&str]) -> ToolRun {
        ToolRun {
            project_id: Some("qa-proj".into()),
            name: name.into(),
            args: args.into(),
            allowed: allowed.iter().map(|a| (*a).to_string()).collect(),
            routes: Vec::new(),
            chat_key: Some("qa-chat".into()),
            exchange_key: "qa-exchange".into(),
            edit_target: None,
            grant: None,
        }
    }

    const EXECUTE: &str = "/internal/chat/tools/execute";
    const QA_FENCE: &str = "0123456789abcdef0123456789abcdef";

    /// Whether a JSON body names `key` at its top level.
    fn names(v: &JValue, key: &str) -> bool {
        matches!(v, JValue::Obj(fields) if fields.iter().any(|(k, _)| k == key))
    }

    fn done_text(ran: &Ran) -> String {
        match ran {
            Ran::Done { text, .. } => text.clone(),
            Ran::Threw(e) => format!("threw: {e}"),
            Ran::Refused => "refused".into(),
            Ran::Unavailable => "unavailable".into(),
            Ran::Aborted => "aborted".into(),
        }
    }

    /// noevia-rs#937 (review finding 2): with NOEVIA_RUST_READ_FILE on, an egress turn's read_project_file goes to
    /// core's execute bridge (where the private-tool and Diary-folder rules are enforced); a local turn's is still
    /// answered here (core only counts it).
    #[tokio::test]
    async fn an_egress_turns_project_file_read_goes_to_cores_bridge() {
        let read = crate::project_file_read::NAME;
        let call = tool_call(read, r#"{"name":"QA-notes.md"}"#, &[read]);
        // Local turn: answered natively.
        let d = tempfile::tempdir().unwrap();
        let (core, paths) = core_bridge().await;
        let (host, _rx) = tool_host(d.path(), &core, None, false);
        let ran = host.run_tool_with(&call, true).await;
        assert_eq!(
            done_text(&ran),
            "File \"QA-notes.md\" (13 chars):\n\nQA notes text"
        );
        let local = paths.lock().unwrap().clone();
        assert!(
            !local.iter().any(|p| p == EXECUTE),
            "local turn sent {local:?}"
        );
        // Egress turn: core's execute bridge, and nothing answered here.
        let d = tempfile::tempdir().unwrap();
        let (core, paths) = core_bridge().await;
        let (host, _rx) = tool_host(d.path(), &core, None, true);
        let ran = host.run_tool_with(&call, true).await;
        assert_eq!(done_text(&ran), "core-answer");
        assert_eq!(paths.lock().unwrap().clone(), [EXECUTE]);
    }

    /// noevia-rs#937 (review finding 2): with NOEVIA_RUST_TOOL_EXEC on, an egress turn's Drive, page-save and MCP
    /// calls go to core's execute bridge; a local turn's are still planned and answered here.
    #[tokio::test]
    async fn an_egress_turns_drive_mcp_and_page_calls_go_to_cores_bridge() {
        // Each name is one this front's runner answers itself for a local turn (core's early refusal of a tool
        // the project does not offer, before any executor).
        for name in [
            "drive_create_file",
            "drive_read_file",
            crate::tool_runner::PAGE_SAVE,
            "qa_mcp_search",
        ] {
            let call = tool_call(name, "{}", &["qa-other"]);
            let d = tempfile::tempdir().unwrap();
            let (core, paths) = core_bridge().await;
            let (host, _rx) = tool_host(d.path(), &core, Some("drive,page-save,mcp"), false);
            let ran = host.run_tool_with(&call, false).await;
            let local = paths.lock().unwrap().clone();
            assert!(
                !local.iter().any(|p| p == EXECUTE),
                "{name}: local turn sent {local:?} ({})",
                done_text(&ran)
            );
            assert!(
                done_text(&ran).contains("is not enabled for this project"),
                "{name}: {}",
                done_text(&ran)
            );
            let d = tempfile::tempdir().unwrap();
            let (core, paths) = core_bridge().await;
            let (host, _rx) = tool_host(d.path(), &core, Some("drive,page-save,mcp"), true);
            let ran = host.run_tool_with(&call, false).await;
            assert_eq!(done_text(&ran), "core-answer", "{name}");
            assert_eq!(paths.lock().unwrap().clone(), [EXECUTE], "{name}");
        }
    }

    /// noevia-rs#957 (rs#956 review finding 2): the egress decision `drive_prepared` gives the front host.
    #[test]
    fn a_turn_is_egress_with_facts_or_a_gate() {
        assert!(turn_egress(true, false), "facts only");
        assert!(turn_egress(false, true), "gate only");
        assert!(turn_egress(true, true), "both");
        assert!(!turn_egress(false, false), "neither");
    }

    /// noevia-rs#957 (rs#956 review finding 1): an egress turn's card lookups (`write_target` with
    /// NOEVIA_RUST_TOOL_EXEC drive/mcp, `edit_target` with NOEVIA_RUST_EDIT_TARGET) are core's; a local turn's are
    /// still answered here.
    #[tokio::test]
    async fn an_egress_turns_card_lookups_go_to_cores_bridge() {
        const TARGET: &str = "/internal/chat/tools/target";
        const EDIT: &str = "/internal/chat/tools/edit-target";
        let exec = Some("drive,page-save,mcp");
        let (edit, edit_args) = ("project_append_file", r#"{"name":"QA-notes.md"}"#);
        // Local turn: both looked up here, nothing asked of core.
        let d = tempfile::tempdir().unwrap();
        let (core, paths) = core_bridge().await;
        let (host, _rx) = tool_host(d.path(), &core, exec, false);
        let found = host
            .write_target("qa_mcp_search", "{}", Some("qa-chat"))
            .await;
        assert!(matches!(found, Target::None), "local write target");
        let _ = host
            .edit_target_with(Some("qa-proj"), edit, edit_args, true)
            .await;
        let local = paths.lock().unwrap().clone();
        assert!(
            !local.iter().any(|p| p == TARGET || p == EDIT),
            "local turn sent {local:?}"
        );
        // Egress turn: core's /tools/target and /tools/edit-target, nothing looked up here (a card's chat gives
        // the edit lookup its fence, noevia-rs#969).
        let d = tempfile::tempdir().unwrap();
        let (core, paths) = core_bridge().await;
        let (mut host, _rx) = tool_host(d.path(), &core, exec, true);
        host.answers = Some(qa_answers());
        let _ = host
            .write_target("qa_mcp_search", "{}", Some("qa-chat"))
            .await;
        let _ = host
            .edit_target_with(Some("qa-proj"), edit, edit_args, true)
            .await;
        assert_eq!(paths.lock().unwrap().clone(), [TARGET, EDIT]);
    }

    /// A card's chat for a test host (`answers`): `qa-chat`, as the tool calls' chat key.
    fn qa_answers() -> (String, String, Option<usize>, Arc<TurnMark>) {
        (
            "qa-chat".to_string(),
            "QA message".to_string(),
            None,
            TurnMark::start(TOOL_USER, "qa-chat"),
        )
    }

    /// noevia-rs#969 (rs#968 review finding 2): an egress turn's card lookups reach core only after the fence
    /// check: with the turn's fence {chat, token} and the `"egress": true` mark, or refused with nothing sent when
    /// the turn has no fence for the chat. A local turn's lookups are unchanged (no fence, no mark).
    #[tokio::test]
    async fn an_egress_turns_card_lookups_carry_the_fence_or_are_refused() {
        const TARGET: &str = "/internal/chat/tools/target";
        const EDIT: &str = "/internal/chat/tools/edit-target";
        let (edit, edit_args) = ("project_append_file", r#"{"name":"QA-notes.md"}"#);
        let fence_of = |v: &JValue| {
            (
                v.get("egress").clone(),
                v.get("turnFence").get("chat").as_str().map(str::to_string),
                v.get("turnFence").get("token").as_str().map(str::to_string),
            )
        };
        let want = (
            JValue::Bool(true),
            Some("qa-chat".to_string()),
            Some(QA_FENCE.to_string()),
        );
        // Fenced egress turn: the write lookup takes the call's chat key, the edit lookup the card's chat.
        let d = tempfile::tempdir().unwrap();
        let (core, paths, bodies) = core_bridge_bodies().await;
        let (mut host, _rx) = tool_host(d.path(), &core, None, true);
        let _ = host
            .write_target("qa_mcp_search", "{}", Some("qa-chat"))
            .await;
        host.answers = Some(qa_answers());
        let _ = host
            .edit_target_with(Some("qa-proj"), edit, edit_args, false)
            .await;
        assert_eq!(paths.lock().unwrap().clone(), [TARGET, EDIT]);
        for b in bodies.lock().unwrap().iter() {
            let v = wtf16::parse(b).unwrap();
            assert_eq!(fence_of(&v), want, "{b}");
        }
        // No fence (no token; or no chat for the edit lookup): refused, nothing reaches core.
        for (token, card) in [(None, true), (Some(QA_FENCE), false)] {
            let d = tempfile::tempdir().unwrap();
            let (core, paths) = core_bridge().await;
            let (mut host, _rx) = tool_host(d.path(), &core, None, true);
            host.turn_fence = token.map(str::to_string);
            if card {
                host.answers = Some(qa_answers());
            }
            if token.is_none() {
                let found = host
                    .write_target("qa_mcp_search", "{}", Some("qa-chat"))
                    .await;
                assert!(
                    matches!(&found, Target::Refused(t) if t.starts_with("qa_mcp_search could not be checked")),
                    "{found:?}"
                );
            }
            let found = host
                .edit_target_with(Some("qa-proj"), edit, edit_args, false)
                .await;
            assert!(
                matches!(&found, EditTarget::Refused(t) if t.starts_with("project_append_file could not be checked")),
                "{token:?}: {found:?}"
            );
            let sent = paths.lock().unwrap().clone();
            assert!(sent.is_empty(), "{token:?}: core saw {sent:?}");
        }
        // Local turn, fenced: the same lookups core always got, with no fence and no mark.
        let d = tempfile::tempdir().unwrap();
        let (core, paths, bodies) = core_bridge_bodies().await;
        let (mut host, _rx) = tool_host(d.path(), &core, None, false);
        host.turn_fence = Some(QA_FENCE.to_string());
        host.answers = Some(qa_answers());
        let _ = host
            .write_target("qa_mcp_search", "{}", Some("qa-chat"))
            .await;
        let _ = host
            .edit_target_with(Some("qa-proj"), edit, edit_args, false)
            .await;
        assert_eq!(paths.lock().unwrap().clone(), [TARGET, EDIT]);
        for b in bodies.lock().unwrap().iter() {
            let v = wtf16::parse(b).unwrap();
            assert!(!names(&v, "egress") && !names(&v, "turnFence"), "{b}");
        }
    }

    /// noevia-rs#969 (rs#968 review finding 2): with NOEVIA_RUST_CURRENT_TIME on, an egress turn's get_current_time
    /// is not answered here: nothing is asked of core (no runtime question, no `tool-used` count) before the fence
    /// check; the call goes on to core's execute bridge, refused there without a fence.
    #[tokio::test]
    async fn an_egress_turns_current_time_is_not_answered_or_counted_here() {
        let call = tool_call("get_current_time", "{}", &["get_current_time"]);
        let d = tempfile::tempdir().unwrap();
        let (core, paths) = core_bridge().await;
        let (host, _rx) = tool_host(d.path(), &core, None, true);
        assert!(host.current_time_here(&call, true).await.is_none());
        let sent = paths.lock().unwrap().clone();
        assert!(sent.is_empty(), "core saw {sent:?} before the fence check");
        // Through the executor without a fence: refused, nothing sent.
        let mut unfenced_host = host;
        unfenced_host.turn_fence = None;
        let ran = unfenced_host.run_tool_with(&call, false).await;
        assert!(done_text(&ran).starts_with("ERROR: get_current_time could not be checked"));
        assert!(paths.lock().unwrap().is_empty());
    }

    /// noevia-rs#957 (rs#956 review finding 3): an egress call with no turn fence (no token, or no chat to fence)
    /// is refused with a tool error and never reaches core, where core#444 would find no record and run it.
    #[tokio::test]
    async fn an_egress_call_without_a_turn_fence_never_reaches_core() {
        let call = tool_call("web_search", "{}", &["web_search"]);
        let mut chatless = call.clone();
        chatless.chat_key = None;
        for (run, token) in [
            (&call, None),
            (&chatless, Some(QA_FENCE)),
            (&chatless, None),
        ] {
            let d = tempfile::tempdir().unwrap();
            let (core, paths) = core_bridge().await;
            let (mut host, _rx) = tool_host(d.path(), &core, None, true);
            host.turn_fence = token.map(str::to_string);
            let ran = host.run_tool_with(run, false).await;
            assert!(
                matches!(
                    ran,
                    Ran::Done {
                        failed: true,
                        not_run: true,
                        ..
                    }
                ),
                "{token:?}: {}",
                done_text(&ran)
            );
            assert!(
                done_text(&ran).starts_with("ERROR: web_search could not be checked"),
                "{}",
                done_text(&ran)
            );
            let sent = paths.lock().unwrap().clone();
            assert!(sent.is_empty(), "{token:?}: core saw {sent:?}");
        }
    }

    /// noevia-rs#957 / noevia-core#445 item 2: a fenced egress call carries `"egress": true` next to its
    /// `turnFence` {chat, token}; a local turn's call is unchanged (no mark, fenced or not).
    #[tokio::test]
    async fn a_fenced_egress_call_carries_the_egress_mark_and_its_token() {
        let call = tool_call("web_search", "{}", &["web_search"]);
        let body_of = |bodies: &Seen| {
            let all = bodies.lock().unwrap().clone();
            assert_eq!(all.len(), 1, "{all:?}");
            wtf16::parse(all.first().unwrap()).unwrap()
        };
        // Egress turn with its fence.
        let d = tempfile::tempdir().unwrap();
        let (core, paths, bodies) = core_bridge_bodies().await;
        let (host, _rx) = tool_host(d.path(), &core, None, true);
        let ran = host.run_tool_with(&call, false).await;
        assert_eq!(done_text(&ran), "core-answer");
        assert_eq!(paths.lock().unwrap().clone(), [EXECUTE]);
        let v = body_of(&bodies);
        assert_eq!(v.get("egress"), &JValue::Bool(true));
        assert_eq!(v.get("turnFence").get("token").as_str(), Some(QA_FENCE));
        assert_eq!(v.get("turnFence").get("chat").as_str(), Some("qa-chat"));
        // Local turn, fenced and unfenced: the same call core always got, with no mark.
        for token in [Some(QA_FENCE), None] {
            let d = tempfile::tempdir().unwrap();
            let (core, paths, bodies) = core_bridge_bodies().await;
            let (mut host, _rx) = tool_host(d.path(), &core, None, false);
            host.turn_fence = token.map(str::to_string);
            let ran = host.run_tool_with(&call, false).await;
            assert_eq!(done_text(&ran), "core-answer", "{token:?}");
            assert_eq!(paths.lock().unwrap().clone(), [EXECUTE], "{token:?}");
            let v = body_of(&bodies);
            assert!(!names(&v, "egress"), "{token:?}: {}", js::stringify(&v));
            assert_eq!(names(&v, "turnFence"), token.is_some(), "{token:?}");
        }
    }

    #[test]
    fn uuids_are_version_four() {
        let u = uuid_v4();
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
        assert!(matches!(&u[19..20], "8" | "9" | "a" | "b"));
    }
}
