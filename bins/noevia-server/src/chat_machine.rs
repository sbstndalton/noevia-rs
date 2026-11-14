//! A native chat turn on one of the owner's Inference machines (#1840, #1849, #1854; council p16-1, the p13-3 and
//! p11-1 CONTINUE 2): what chat_native.rs needs to run a handed-off turn whose `prepared` frame names a machine's row
//! (`machine:<id>`), with `crates/chat-upstream`'s [`MachineHost`] around the front's own host.
//!
//! Inert, twice locked: core hands a machine turn off only to a front whose hand-off caps name [`CAPS_TOKEN`] (core
//! main refuses every machine row, rust-chat-native.cjs `provider`; its half writes the frame's `machine` fact), and
//! this front names it only with [`SWITCH`] set to `1`, [`HOLD_WIRED`] true **and** [`CORE_HALF`] true. The hold is
//! wired (council p18-3): a native turn is counted on its machine for as long as it runs (#1880 `holdMachine`, a
//! measurement there is stopped and refused meanwhile) through the machine service's in-process count
//! (machine_service.rs `begin_native_turn`, beside core's `turnBegin`/`turnEnd`), taken at [`setup`] and given back
//! when the run ends or the client leaves ([`TurnHold`]). [`CORE_HALF`] is false: core's half (the frame's machine
//! fact) is not merged and the release assembly does not pair [`MACHINES_FEATURE`] yet, so this build neither claims
//! the feature nor names the token. A machine frame reaching a front that did not name the token is refused, never
//! run as the local engine (fail closed).
//!
//! What a machine turn gets here, as chat.cjs does once `provider = chatMachines.provider(machineTarget)`:
//! - [`plan`] at the cut: the frame's machine fact against the machine settings as they are now (core
//!   inference-machines.cjs `chatTarget(role)`, engine-admission `machines::chat_target`): the same machine, name,
//!   address and port, and the assigned model unless the turn is a Manual pick (#1849); the row rebuilt
//!   (`chatMachines.provider(t, {contextTokens, thinking})`) must give the frame's label, address
//!   (`${t.baseUrl}/v1/chat/completions`) and runtime limit (`hostedLimit(provider)`: chat.cjs passes no manager);
//!   no lease, no model manager.
//! - [`FrontMachine`] per request: the role's assignment now (the binding's re-check), core `connectError`'s text
//!   from the error the on-this-network client wrote ([`describe`]), the machine-scoped template tools gate
//!   ([`ToolsGate`], chat-template-caps.cjs `createToolsGate`'s machine map over `propsSource(t)`).
//! - the turn's client: model-stream's on-this-network client (the address checked in the socket's own lookup, no
//!   proxy, no redirect followed: a 3xx reaches [`MachineHost`] as an answer and is the redirect failure).
//!
//! A machine's prefill sample goes to core's prefill bridge with `measureScope: 'machine:<id>'` ([`prefill_body`],
//! council p18-3), as chat.cjs records it (`recordSample(…, provider.id)`); never unscoped, which would budget this
//! server's engine with another machine's speed. Core's bridge reads the scope in the same core change that hands a
//! machine turn off (rust-chat-native.cjs machineRow), so a core that sends this front a machine turn reads it.
//!
//! Named differences (front-only, fail closed or local): the assignment is re-checked before every request (Node
//! keeps the captured target); the tools gate's cache is this process's, apart from core's (a cache: both read the
//! same /props).

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock};

use chat_turn::host::Host;
use chat_turn::native::{Ended, Helpers, Process};
use chat_turn::prepared::Prepared;
use chat_upstream::machine::{
    chat_url, Assigned, Machine, MachineBinding, MachineHost, NotBound, Why,
};
use engine_admission::machine_calls::{self, Props};
use engine_admission::machine_health::NetFetch;
use engine_admission::machine_turn::{self, ConnectWhy};
use engine_admission::machines::{self, Target};

use crate::App;

/// The hand-off capability that says this front runs machine turns (core's half: rust-chat-native.cjs lifts
/// `t.machine` for a front naming it and writes the frame's `machine` fact).
pub const CAPS_TOKEN: &str = "machines";
/// The front's switch for naming [`CAPS_TOKEN`]: `1` names it (with [`HOLD_WIRED`] and [`CORE_HALF`]); unset or
/// anything else does not.
pub const SWITCH: &str = "NOEVIA_RUST_CHAT_MACHINES";
/// Whether a native machine turn is counted on its machine while it runs (#1880). True since council p18-3: the
/// machine service's in-process count ([`TurnHold`], machine_service.rs `begin_native_turn`) is taken at [`setup`].
pub const HOLD_WIRED: bool = true;
/// Whether core's half is merged and paired (rust-chat-native.cjs lifts `t.machine` for a front naming
/// [`CAPS_TOKEN`] and writes the frame's `machine` fact; release-assemble pairs [`MACHINES_FEATURE`] with it). False:
/// until then the switch alone names nothing. The change that pairs them turns it true and lists the feature.
pub const CORE_HALF: bool = false;
/// The FEATURES entry of a build that runs machine turns. Listed only once [`offered_by`] can be true for some
/// switch value (tests::features): a front that can never name the token does not claim it.
pub const MACHINES_FEATURE: &str = "chat-machines-v1";
/// How long a machine turn's binding holds after the cut (the provider rows' [`crate::chat_provider::BINDING_MS`]).
pub const BINDING_MS: f64 = crate::chat_provider::BINDING_MS;
/// The settings row core inference-machines.cjs keeps (`readState`).
pub const MACHINES_KEY: &str = "inference:machines";

/// Why a machine frame is not run (logged by chat_native.rs; the client sees the native failure text).
pub const NOT_OFFERED: &str =
    "a machine frame for a front that did not name the machines capability";
pub const NO_MACHINE_FACT: &str = "the frame names a machine row without the machine fact";
pub const NOT_MACHINE_ROW: &str = "the frame's provider is not its machine's row";
pub const LOCAL_ENGINE: &str =
    "the frame asks for the local engine's lease or model manager on a machine";
pub const MODEL: &str = "the frame's model is not the machine's";
pub const MOVED: &str = "the frame's role is not on that machine at that address now";
pub const LABEL: &str = "the frame's provider label is not the machine row's";
pub const ADDRESS: &str = "the frame's upstreamUrl is not the machine's address";
pub const LIMIT: &str = "the frame's runtimeLimit is not the machine row's hosted limit";
pub const NO_CLIENT: &str = "the on-this-network client could not be built";

/// The error texts the machine client writes ([`describe`]) and [`FrontMachine::why`] reads back.
pub const TIMED_OUT: &str = "machine request: no answer in time";
pub const OFF_NETWORK: &str = "machine request: the address is not on this network";

/// Whether this front names [`CAPS_TOKEN`].
pub fn offered() -> bool {
    offered_by(HOLD_WIRED, CORE_HALF, std::env::var(SWITCH).ok().as_deref())
}

/// The hand-off caps header with [`CAPS_TOKEN`] appended when `offered` ([`offered`]); else `caps` unchanged.
pub fn with_caps(caps: String, offered: bool) -> String {
    if offered {
        format!("{caps},{CAPS_TOKEN}")
    } else {
        caps
    }
}

/// [`offered`] for given facts: the hold wired, core's half paired, the switch's value.
pub fn offered_by(hold_wired: bool, core_half: bool, value: Option<&str>) -> bool {
    hold_wired && core_half && value.map(str::trim) == Some("1")
}

/// Whether `id` is a machine's provider row id (`machine:<id>`).
pub fn is_machine_row(id: &str) -> bool {
    id.starts_with("machine:")
}

/// What [`plan`] binds: the request binding and the target as the turn uses it (the frame's model).
#[derive(Debug, Clone, PartialEq)]
pub struct Bound {
    pub binding: MachineBinding,
    pub target: Target,
}

/// How chat_native.rs runs a frame.
#[derive(Debug, Clone, PartialEq)]
pub enum Plan {
    /// Not a machine frame: the provider plan decides (chat_provider.rs).
    NotMachine,
    /// The machine host around the front's, bound by this (boxed: clippy large_enum_variant).
    Machine(Box<Bound>),
    /// Nothing is sent; the turn ends with the native failure text. The reason is for the log.
    Refuse(&'static str),
}

/// The plan for frame `p`: `offered` is [`offered`] as of the hand-off request, `row` the machine settings row's
/// text now (`None`: no row or unreadable).
pub fn plan(p: &Prepared, offered: bool, row: Option<&str>, now_ms: f64) -> Plan {
    if p.machine.is_none() && !is_machine_row(&p.provider.id) {
        return Plan::NotMachine;
    }
    if !offered {
        return Plan::Refuse(NOT_OFFERED);
    }
    let Some(m) = p.machine.as_ref() else {
        return Plan::Refuse(NO_MACHINE_FACT);
    };
    if p.provider.id != format!("machine:{}", m.id) {
        return Plan::Refuse(NOT_MACHINE_ROW);
    }
    if p.manager_enabled || p.model_lease {
        return Plan::Refuse(LOCAL_ENGINE);
    }
    if p.model != m.model {
        return Plan::Refuse(MODEL);
    }
    let Some(now) = machines::chat_target(row, &m.role) else {
        return Plan::Refuse(MOVED);
    };
    if now.machine_id != m.id
        || now.machine_name != m.name
        || now.base_url != m.base_url
        || now.port != m.port
        || !(m.manual || now.model == m.model)
    {
        return Plan::Refuse(MOVED);
    }
    let target = Target {
        model: m.model.clone(),
        ..now
    };
    let provider = machine_turn::provider_row(&target, m.context_tokens, Some(m.thinking_switch));
    if provider.get("label").as_str() != Some(p.provider_label.as_str()) {
        return Plan::Refuse(LABEL);
    }
    let url = chat_url(&target.base_url);
    if p.upstream_url != url {
        return Plan::Refuse(ADDRESS);
    }
    let (tokens, source) = chat_upstream::limit::hosted_limit(&provider);
    if p.runtime_limit.as_ref() != Some(&(tokens, source.to_string())) {
        return Plan::Refuse(LIMIT);
    }
    Plan::Machine(Box::new(Bound {
        binding: MachineBinding {
            machine_id: target.machine_id.clone(),
            role: target.role.clone(),
            base_url: target.base_url.clone(),
            url,
            model: target.model.clone(),
            expires_ms: now_ms + BINDING_MS,
        },
        target,
    }))
}

/// The error text of the machine client's failed request, for [`FrontMachine::why`] (core `connectError`'s cases:
/// a deadline, the on-this-network refusal; anything else is reqwest's own text, as the front's engine client
/// writes it).
pub fn describe(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        return TIMED_OUT.to_string();
    }
    if model_stream::net::refused_in_chain(e) {
        return OFF_NETWORK.to_string();
    }
    let mut at: Option<&(dyn std::error::Error + 'static)> =
        Some(e as &(dyn std::error::Error + 'static));
    while let Some(err) = at {
        if let Some(io) = err.downcast_ref::<std::io::Error>() {
            if io.kind() == std::io::ErrorKind::TimedOut {
                return TIMED_OUT.to_string();
            }
        }
        at = err.source();
    }
    e.to_string()
}

/// [`describe`]'s texts back as core `connectError`'s cases.
pub fn why_of(error: &str) -> Why {
    match error {
        TIMED_OUT => Why::Timeout,
        OFF_NETWORK => Why::NotOnThisNetwork,
        _ => Why::Other,
    }
}

fn connect_why(why: Why) -> ConnectWhy {
    match why {
        Why::NotOnThisNetwork => ConnectWhy::NotOnThisNetwork,
        Why::Redirect => ConnectWhy::Redirect,
        Why::Timeout => ConnectWhy::Timeout,
        Why::Other => ConnectWhy::Other,
    }
}

// ---- the machine-scoped template tools gate ----

/// chat-template-caps.cjs `createToolsGate`'s defaults.
pub const GATE_TTL_MS: f64 = 10.0 * 60.0 * 1000.0;
pub const GATE_UNKNOWN_TTL_MS: f64 = 30.0 * 1000.0;
pub const GATE_MAX: usize = 64;

#[derive(Debug, Clone)]
struct Verdict {
    key: String,
    send_tools: bool,
    until: f64,
}

/// chat-template-caps.cjs `createToolsGate`'s machine map (#1850, #1855): per `scope\u{0}model` (`scope` the machine's
/// provider id) whether a request may carry tools, from the machine's /props chat template. Unknown (props
/// unreachable or not ok, no template, an analysis failure) is yes for 30 s; a verdict holds 10 min; at most 64
/// keys, the oldest written first out; concurrent misses share one lookup (#1018); `mark_unsupported` is #1015's.
pub struct ToolsGate {
    cache: Mutex<Vec<Verdict>>,
    inflight: Mutex<HashMap<String, Arc<tokio::sync::OnceCell<bool>>>>,
    ttl_ms: f64,
    unknown_ttl_ms: f64,
    max: usize,
    now: fn() -> f64,
}

#[allow(clippy::cast_precision_loss)]
fn now_ms() -> f64 {
    crate::identity::now_ms() as f64
}

impl Default for ToolsGate {
    fn default() -> Self {
        ToolsGate::with(GATE_TTL_MS, GATE_UNKNOWN_TTL_MS, GATE_MAX, now_ms)
    }
}

/// `keyOf(model, scope)` with a scope.
pub fn gate_key(scope: &str, model: &str) -> String {
    format!("{scope}\u{0}{model}")
}

impl ToolsGate {
    pub fn with(ttl_ms: f64, unknown_ttl_ms: f64, max: usize, now: fn() -> f64) -> Self {
        ToolsGate {
            cache: Mutex::new(Vec::new()),
            inflight: Mutex::new(HashMap::new()),
            ttl_ms,
            unknown_ttl_ms,
            max,
            now,
        }
    }

    /// The process's gate for every machine turn.
    pub fn shared() -> &'static ToolsGate {
        static GATE: OnceLock<ToolsGate> = OnceLock::new();
        GATE.get_or_init(ToolsGate::default)
    }

    /// `remember(key, sendTools, ttl)`: delete, set (last in order), then evict the oldest beyond the bound.
    fn remember(&self, key: &str, send_tools: bool, ttl: f64) {
        let Ok(mut c) = self.cache.lock() else { return };
        c.retain(|v| v.key != key);
        c.push(Verdict {
            key: key.to_string(),
            send_tools,
            until: (self.now)() + ttl,
        });
        while c.len() > self.max {
            c.remove(0);
        }
    }

    fn hit(&self, key: &str) -> Option<bool> {
        let c = self.cache.lock().ok()?;
        let v = c.iter().find(|v| v.key == key)?;
        ((self.now)() < v.until).then_some(v.send_tools)
    }

    /// The number of keys held (`machineSize()`).
    pub fn len(&self) -> usize {
        self.cache.lock().map_or(0, |c| c.len())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// `allowsTools(propsSource(t), model, signal, scope)`; `template` is the lookup: the `/props` body's
    /// `chat_template` when the answer was ok and it is text, else `None` (unknown).
    pub async fn allows<F, Fut>(&self, scope: &str, model: &str, template: F) -> bool
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Option<String>>,
    {
        let key = gate_key(scope, model);
        if let Some(v) = self.hit(&key) {
            return v;
        }
        let cell = {
            let Ok(mut m) = self.inflight.lock() else {
                return true;
            };
            Arc::clone(m.entry(key.clone()).or_default())
        };
        let k = key.clone();
        let verdict = *cell
            .get_or_init(|| async move {
                let Some(t) = template().await else {
                    self.remember(&k, true, self.unknown_ttl_ms);
                    return true;
                };
                match chat_template_caps::analyze(&t) {
                    Ok(caps) => {
                        self.remember(&k, caps.send_tools, self.ttl_ms);
                        caps.send_tools
                    }
                    Err(_) => {
                        self.remember(&k, true, self.unknown_ttl_ms);
                        true
                    }
                }
            })
            .await;
        if let Ok(mut m) = self.inflight.lock() {
            if m.get(&key).is_some_and(|c| Arc::ptr_eq(c, &cell)) {
                m.remove(&key);
            }
        }
        verdict
    }

    /// `markUnsupported(model, scope)`.
    pub fn mark_unsupported(&self, scope: &str, model: &str) {
        self.remember(&gate_key(scope, model), false, self.ttl_ms);
    }
}

/// The `/props` answer's chat template as the gate's lookup reads it (`r?.ok && typeof r.body?.chat_template ===
/// 'string'`); a thrown lookup is unknown.
pub fn template_of(answer: Result<Props, machine_calls::PropsFailure>) -> Option<String> {
    match answer {
        Ok(Props::Ok { body, .. }) => body.get("chat_template").as_str().map(str::to_string),
        _ => None,
    }
}

// ---- the front's machine side ----

/// The front's [`Machine`] for one turn: `read_row` reads the machine settings row now.
pub struct FrontMachine<R> {
    read_row: R,
    target: Target,
    fetch: NetFetch,
    gate: &'static ToolsGate,
    prefill: Option<PrefillSink>,
}

/// Where a machine turn's prefill sample goes, with its scope: `(model, promptTokens, firstTokenMs, scope)`.
/// chat_native.rs posts [`prefill_body`] to core's `/internal/chat/prefill`.
pub type PrefillSink = Arc<dyn Fn(&str, f64, f64, &str) + Send + Sync>;

/// core's prefill bridge body for a machine's sample (rust-chat-native.cjs PREFILL_PATH with `measureScope`):
/// `{user, model, promptTokens, firstTokenMs, measureScope}`. `scope` is `machine:<id>` ([`FrontMachine`]).
pub fn prefill_body(
    user: &str,
    model: &str,
    prompt: f64,
    first_token_ms: f64,
    scope: &str,
) -> js_json::JValue {
    use chat_turn::js;
    js::obj([
        ("user", js::s(user)),
        ("model", js::s(model)),
        ("promptTokens", js::n(prompt)),
        ("firstTokenMs", js::n(first_token_ms)),
        ("measureScope", js::s(scope)),
    ])
}

impl<R: Fn() -> Option<String> + Sync> FrontMachine<R> {
    pub fn new(read_row: R, target: Target, fetch: NetFetch, gate: &'static ToolsGate) -> Self {
        FrontMachine {
            read_row,
            target,
            fetch,
            gate,
            prefill: None,
        }
    }

    /// The same, recording the machine's prefill samples through `sink` (without one they are not recorded).
    #[must_use]
    pub fn with_prefill(mut self, sink: PrefillSink) -> Self {
        self.prefill = Some(sink);
        self
    }

    fn scope(&self) -> String {
        format!("machine:{}", self.target.machine_id)
    }
}

impl<R: Fn() -> Option<String> + Sync> Machine for FrontMachine<R> {
    fn now(&self, binding: &MachineBinding) -> Option<Assigned> {
        let row = (self.read_row)();
        machines::chat_target(row.as_deref(), &binding.role).map(|t| Assigned {
            machine_id: t.machine_id,
            base_url: t.base_url,
        })
    }
    fn why(&self, error: &str) -> Why {
        why_of(error)
    }
    fn connect_error(&self, why: Why) -> String {
        machine_turn::connect_error(&self.target, connect_why(why))
    }
    async fn template_allows_tools(&self, model: &str) -> bool {
        let scope = self.scope();
        self.gate
            .allows(&scope, model, || async {
                template_of(machine_calls::props(&self.fetch, &self.target, model).await)
            })
            .await
    }
    fn mark_tools_unsupported(&self, model: &str) {
        self.gate.mark_unsupported(&self.scope(), model);
    }
    /// `prefill.recordSample(model, prompt, ms, 'machine:<id>')` through core's bridge (module docs).
    fn prefill_sample(&self, model: &str, prompt: f64, first_token_ms: f64) {
        if let Some(sink) = &self.prefill {
            sink(model, prompt, first_token_ms, &self.scope());
        }
    }
}

/// The machine settings row now (`None`: no text row, or the store unreadable), read as research_routes.rs reads it.
pub fn read_machines_row(app: &App) -> Option<String> {
    let writer = app.writes.writer().ok()?;
    writer
        .read(|r| {
            r.row(
                "SELECT CASE WHEN typeof(value)='text' THEN value ELSE NULL END FROM settings WHERE key=?1",
                [MACHINES_KEY],
                |row| row.get::<_, Option<String>>(0),
            )
        })
        .ok()?
        .flatten()
}

/// What chat_native.rs runs for a frame.
pub enum Setup {
    /// Not a machine frame.
    NotMachine,
    Refused,
    Machine(Box<MachineTurn>),
}

/// Why a machine turn is not run when its machine cannot be held (machine_service `begin_native_turn` refused:
/// that machine's measurement did not stop in time, or the machine state is unreadable). core's turn fails the
/// same way when `turnBegin` refuses (`chatMachines.beginTurn` throws before the request is sent).
pub const NOT_HELD: &str = "the turn could not be counted on its machine";

/// #1880 `holdMachine` for one native turn: the machine service's count, given back once by whichever comes first,
/// the run ending ([`MachineTurn::run`]) or the client leaving (chat.cjs `res.once('close', release)`;
/// chat_native.rs's close watcher). Cloned handles share one count; [`TurnHold::release`] is idempotent.
#[derive(Clone, Debug)]
pub struct TurnHold(Arc<Mutex<Option<crate::machine_service::NativeTurn>>>);

impl TurnHold {
    /// A hold over the count `turn`.
    pub fn new(turn: crate::machine_service::NativeTurn) -> Self {
        TurnHold(Arc::new(Mutex::new(Some(turn))))
    }

    /// Gives the count back (the first call; later calls do nothing).
    pub fn release(&self) {
        let turn = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        drop(turn);
    }

    /// Whether the count is still held.
    pub fn held(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }
}

/// A machine turn bound at the cut, with its on-this-network client and its machine's count.
pub struct MachineTurn {
    app: Arc<App>,
    bound: Bound,
    fetch: NetFetch,
    client: reqwest::Client,
    hold: TurnHold,
}

impl MachineTurn {
    /// The engine client the front host of this turn must use (on this network, no proxy, no redirect followed).
    pub fn client(&self) -> reqwest::Client {
        self.client.clone()
    }

    /// The turn's machine count, for chat_native.rs's close watcher.
    pub fn hold(&self) -> TurnHold {
        self.hold.clone()
    }

    /// Runs the rest of the turn on `host` wrapped in the machine host. The machine's count is given back when it
    /// returns (answer, failure or refusal alike), before the turn record is saved: the save sends nothing to the
    /// machine.
    pub async fn run<H: Host>(
        self,
        host: &H,
        process: &Process,
        helpers: &Helpers<'_>,
        p: &Prepared,
        prefill: PrefillSink,
    ) -> Result<Ended, NotBound> {
        let MachineTurn {
            app,
            bound,
            fetch,
            hold,
            ..
        } = self;
        let machine = FrontMachine::new(
            move || read_machines_row(&app),
            bound.target,
            fetch,
            ToolsGate::shared(),
        )
        .with_prefill(prefill);
        let ended = match MachineHost::new(host, &machine, bound.binding) {
            Ok(wrapped) => Ok(chat_turn::native::run(&wrapped, process, helpers, p).await),
            Err(e) => Err(e),
        };
        hold.release();
        ended
    }
}

/// The plan for the handed-off frame `p` as of now (the settings row read on a blocking thread). A frame that is
/// not a machine's is [`Setup::NotMachine`] and nothing is read.
pub async fn setup(app: &Arc<App>, p: &Prepared) -> Setup {
    if p.machine.is_none() && !is_machine_row(&p.provider.id) {
        return Setup::NotMachine;
    }
    let offer = offered();
    let row = if offer {
        let app2 = Arc::clone(app);
        match tokio::task::spawn_blocking(move || read_machines_row(&app2)).await {
            Ok(row) => row,
            Err(_) => return Setup::Refused,
        }
    } else {
        None
    };
    match plan(p, offer, row.as_deref(), now_ms()) {
        Plan::NotMachine => Setup::NotMachine,
        Plan::Refuse(why) => {
            eprintln!("chat native: machine turn not run: {why}");
            Setup::Refused
        }
        Plan::Machine(bound) => {
            let (Ok(fetch), Ok(client)) =
                (NetFetch::new(), model_stream::net::this_network_client())
            else {
                eprintln!("chat native: machine turn not run: {NO_CLIENT}");
                return Setup::Refused;
            };
            // #1880: counted on its machine before anything is sent there (chat.cjs holdMachine after `ready`). A
            // measurement core's hand-off let start meanwhile is stopped here, as turnBegin stops it.
            let turn = match app
                .machines
                .begin_native_turn(&bound.target.machine_id)
                .await
            {
                Ok(turn) => turn,
                Err(refused) => {
                    eprintln!(
                        "chat native: machine turn not run: {NOT_HELD} ({})",
                        refused.1["code"].as_str().unwrap_or_default()
                    );
                    return Setup::Refused;
                }
            };
            Setup::Machine(Box::new(MachineTurn {
                app: Arc::clone(app),
                bound: *bound,
                fetch,
                client,
                hold: TurnHold::new(turn),
            }))
        }
    }
}

#[cfg(test)]
#[path = "chat_machine_tests.rs"]
mod tests;
