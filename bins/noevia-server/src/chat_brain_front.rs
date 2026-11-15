//! The chat brain build answered by this process (sbstndalton/noevia#742) instead of core's
//! `/internal/chat-mirror/brain`: crate `chat-brain-run` (core `chat-brain.cjs` createBrainRunner +
//! createBrainBuilder, `framing-reasoner.cjs` admitReasoner + createEngineCompletion) over this
//! process's own stores. Behind `NOEVIA_RUST_CHAT_BRAIN=1`; unset (or anything else), the schedule
//! hands every build to core exactly as before ([`crate::chat_mirror`] `NodeWork`).
//!
//! Native here: the account's chat lookup (free chats plus its non-internal projects' chats, as core's
//! runner `chat`), the transcript (`readHistory`), the tombstones (`readTombstones`), the brain records
//! (`readBrain/writeBrain/removeBrain` in the account's directory), the builder's whole flow, and the
//! engine call itself.
//!
//! Still core's, read over the loopback bridge with the per-start secret (one call before the build,
//! one after the model call for the runner's re-check):
//!
//!   POST /internal/chat-mirror/brain-facts {user, chatId, phase: "build"|"recheck"}
//!     -> 200 {enabled, builder?: {enabled, model, loadedModel, keep|keepError, loadRefusal, engine}}
//!
//! `enabled` = `features.enabled('framingReasoner') && vaultMirrorAvailable(userId) &&
//! readPreferences(dir).enabled` (the runner's gate); `builder` (phase "build" only) =
//! `features.framingReasoner && chatFraming`, `framingSettings.get().framingReasonerModel`,
//! `lastLoadedModel()`, `keepAlongside()` under the rerank settings (or its throw's message),
//! `modelManager.loadRefusal(model)` for the reasoner model (`null` when the manager has none), and the
//! default provider row (`baseUrl`, `jsonSchemaParam`, `providerHeaders(row, {})`). The decision lines
//! (`recordDecision('chat-brain', entry)`) go back in one call after the build:
//!
//!   POST /internal/chat-mirror/brain-decisions {lines: [entry...]}   -> 200 (ignored either way)
//!
//! A facts call that fails or answers anything but that shape is core's thrown dependency: the build
//! reports `error` (and the schedule retries it with backoff), it never guesses a flag.
//!
//! Named differences from core: (1) the keep list and the load guard are read before the build starts
//! (core reads them inside admission, a few milliseconds later); (2) the decision lines reach core's log
//! after the build, not as each is made; (3) the re-check reads the flags once more over the bridge.
//!
//! Council p26-1: with [`AccountGates`] (what the server wires, [`FrontBrain::with_gates`]) the runner's
//! gate, the builder's gate and the reasoner model setting are read here over the account store
//! ([`WithGates`]): the re-check never calls core, a build whose gate is off makes no facts call, core's
//! `enabled`, `builder.enabled` and `builder.model` are replaced by this process's, and the decision lines
//! are written to the data directory's decision log by this process (`chat_brain_run::decision_log`).
//! Core still answers `loadedModel`, the keep list and the load guard. The provider row is this process's
//! (council p28-3, [`default_engine_from`]): `getProvider(DEFAULT_PROVIDER_ID)` is always the deployment's
//! own default row, read from the same environment core reads, so the front asks core with
//! `native: ["engine"]` and core leaves it out (noevia#2903: core's own read threw outside a request).

use crate::research_routes::Research;
use chat_brain_run::decision_log::DecisionLog;
use chat_brain_run::engine::{EngineRow, Post, Reply, MAX_REPLY_BYTES};
use chat_brain_run::wired::Wired;
use chat_brain_run::{Build, Builder, DirStore, Fallback, Runner, Source};
use chat_mirror_sched::{BoxFut, BrainExecutor, Log, StderrLog};
use js_json::JValue;
use server_projects::chat_brain::Brain;
use server_projects::chats::{FREE_CHATS_FILE, TOMBSTONES_FILE};
use server_projects::store::{self, PROJECTS_FILE};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The off switch: `1` answers the build here; anything else leaves it to core.
pub const SWITCH: &str = "NOEVIA_RUST_CHAT_BRAIN";
pub const FACTS_PATH: &str = "/internal/chat-mirror/brain-facts";
pub const DECISIONS_PATH: &str = "/internal/chat-mirror/brain-decisions";
/// `recordDecision('chat-brain', entry)`'s kind.
pub const DECISION_KIND: &str = "chat-brain";
/// One facts read: settings and a model-manager check, nothing slow.
const FACTS_DEADLINE: Duration = Duration::from_secs(15);
const DECISIONS_DEADLINE: Duration = Duration::from_secs(5);
/// The engine call's own transport bound; the builder's 30 s deadline cuts it first.
const ENGINE_DEADLINE: Duration = Duration::from_secs(120);

/// `NOEVIA_RUST_CHAT_BRAIN`, read once at startup by [`crate::config`]: unset, empty or `0` is off
/// (core answers every build, as before); `1` is on; anything else refuses startup, as
/// `NOEVIA_RUST_CHAT_ROUTED_LOCAL` does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Switch {
    #[default]
    Off,
    On,
}

impl Switch {
    pub fn parse(value: Option<&str>) -> Result<Switch, String> {
        match value.map(str::trim).unwrap_or("") {
            "" | "0" => Ok(Switch::Off),
            "1" => Ok(Switch::On),
            _ => Err(format!("{SWITCH} must be unset, 0 or 1")),
        }
    }

    pub fn on(self) -> bool {
        self == Switch::On
    }
}

/// The default engine row as core's `getProvider(DEFAULT_PROVIDER_ID)` + `providerHeaders` give it.
#[derive(Clone, PartialEq, Eq)]
pub struct Engine {
    pub base_url: Option<String>,
    pub json_schema_param: bool,
    /// Header names and values; never logged.
    pub headers: Vec<(String, String)>,
}

/// The facts this process answers itself and names to core in the facts call (`native`), so core
/// leaves them out.
pub const NATIVE_FACTS: [&str; 1] = ["engine"];

/// The builder's engine row answered here: core index.cjs `getProvider(DEFAULT_PROVIDER_ID)` (providers.cjs
/// `{ ...row, capabilities: effectiveCapabilities(row) }` over the merged view, whose first row is always the
/// deployment's default: `mergeProviders` drops any shared or account row of that id), then what core's
/// facts bridge takes of it: `baseUrl` when it is text, `supportsJsonSchema(row)` and the text values of
/// `providerHeaders(row, {})`. `lookup` is the process environment in production (core reads the same
/// variables at start: `INFERENCE_BASE_URL || LEMONADE_BASE_URL || default`, `INFERENCE_API_KEY ||
/// LEMONADE_API_KEY || ''`, `DEFAULT_PROVIDER_ID`, `MODEL_MANAGER_KIND`).
pub fn default_engine_from(lookup: impl Fn(&str) -> Option<String>) -> Option<Engine> {
    let (id, row) = crate::provider_routes::default_row_from(lookup);
    let id = JValue::Str(id);
    let row = engine_facts::provider::get_provider(std::slice::from_ref(&row), &id, id.as_str()?)?;
    let headers = match engine_facts::provider::headers(&row, &JValue::Obj(Vec::new())) {
        Ok(JValue::Obj(pairs)) => pairs
            .into_iter()
            .filter_map(|(k, v)| match v {
                JValue::Str(text) => Some((k, text)),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    Some(Engine {
        base_url: row.get("baseUrl").as_str().map(str::to_string),
        json_schema_param: role_engine::supports_json_schema(&row),
        headers,
    })
}

/// [`default_engine_from`] over this process's environment.
pub fn default_engine() -> Option<Engine> {
    default_engine_from(|k| std::env::var(k).ok())
}

/// Header values carry the provider's credential: `Debug` names the headers only.
impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&str> = self.headers.iter().map(|(k, _)| k.as_str()).collect();
        f.debug_struct("Engine")
            .field("base_url", &self.base_url)
            .field("json_schema_param", &self.json_schema_param)
            .field("headers", &names)
            .finish()
    }
}

/// The builder's core-only facts for one build.
#[derive(Debug, Clone, PartialEq)]
pub struct BuilderFacts {
    pub enabled: bool,
    pub model: String,
    pub loaded_model: Option<String>,
    /// `keepAlongside()`, or its throw's message.
    pub keep: Result<Vec<String>, String>,
    /// `loadRefusal(model)`: `None` when the model manager has no guard.
    pub load_refusal: Option<bool>,
    pub engine: Option<Engine>,
}

/// One facts reply.
#[derive(Debug, Clone, PartialEq)]
pub struct Facts {
    pub enabled: bool,
    pub builder: Option<BuilderFacts>,
}

fn strict_bool(v: &JValue) -> Option<bool> {
    match v {
        JValue::Bool(b) => Some(*b),
        _ => None,
    }
}

fn opt_str(v: &JValue) -> Option<Option<String>> {
    match v {
        JValue::Undefined | JValue::Null => Some(None),
        JValue::Str(s) => Some(Some(s.clone())),
        _ => None,
    }
}

fn parse_engine(v: &JValue) -> Option<Option<Engine>> {
    match v {
        JValue::Undefined | JValue::Null => return Some(None),
        JValue::Obj(_) => {}
        _ => return None,
    }
    let base_url = opt_str(v.get("baseUrl"))?;
    let json_schema_param = match v.get("jsonSchemaParam") {
        JValue::Undefined | JValue::Null => false,
        other => strict_bool(other)?,
    };
    let headers = match v.get("headers") {
        JValue::Undefined | JValue::Null => Vec::new(),
        JValue::Obj(pairs) => {
            let mut out = Vec::with_capacity(pairs.len());
            for (k, val) in pairs {
                out.push((k.clone(), val.as_str()?.to_string()));
            }
            out
        }
        _ => return None,
    };
    Some(Some(Engine {
        base_url,
        json_schema_param,
        headers,
    }))
}

fn parse_builder(v: &JValue) -> Option<BuilderFacts> {
    let JValue::Obj(_) = v else {
        return None;
    };
    let keep = match (v.get("keep"), v.get("keepError")) {
        (_, JValue::Str(message)) => Err(message.clone()),
        (JValue::Arr(items), JValue::Undefined | JValue::Null) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(item.as_str()?.to_string());
            }
            Ok(out)
        }
        _ => return None,
    };
    let load_refusal = match v.get("loadRefusal") {
        JValue::Undefined | JValue::Null => None,
        other => Some(strict_bool(other)?),
    };
    Some(BuilderFacts {
        enabled: strict_bool(v.get("enabled"))?,
        model: match v.get("model") {
            JValue::Undefined | JValue::Null => String::new(),
            JValue::Str(s) => s.clone(),
            _ => return None,
        },
        loaded_model: opt_str(v.get("loadedModel"))?,
        keep,
        load_refusal,
        engine: parse_engine(v.get("engine"))?,
    })
}

/// A facts reply body; `None` for anything but the documented shape (the build's `error`).
pub fn parse_facts(bytes: &[u8], want_builder: bool) -> Option<Facts> {
    let text = std::str::from_utf8(bytes).ok()?;
    let v = js_json::parse(text).ok()?;
    let JValue::Obj(_) = v else {
        return None;
    };
    let enabled = strict_bool(v.get("enabled"))?;
    let builder = match v.get("builder") {
        JValue::Undefined | JValue::Null if !want_builder => None,
        JValue::Undefined | JValue::Null => return None,
        other => Some(parse_builder(other)?),
    };
    Some(Facts { enabled, builder })
}

/// Where the facts come from: core over the bridge here, a table in tests.
pub trait FactsSource: Send + Sync + 'static {
    fn facts(&self, user: &str, chat: &str, build: bool) -> BoxFut<Result<Facts, String>>;
    fn decisions(&self, lines: Vec<JValue>) -> BoxFut<()>;
}

/// Core over the loopback bridge.
pub struct Bridge {
    research: Arc<Research>,
    /// The facts named to core as answered here ([`NATIVE_FACTS`]); empty = core answers them all.
    native: &'static [&'static str],
}

impl FactsSource for Bridge {
    fn facts(&self, user: &str, chat: &str, build: bool) -> BoxFut<Result<Facts, String>> {
        let research = Arc::clone(&self.research);
        let phase = if build { "build" } else { "recheck" };
        let mut body = serde_json::json!({"user": user, "chatId": chat, "phase": phase});
        if build && !self.native.is_empty() {
            body["native"] = serde_json::json!(self.native);
        }
        Box::pin(async move {
            match research.node_call(FACTS_PATH, &body, FACTS_DEADLINE).await {
                Some((200, bytes)) => {
                    parse_facts(&bytes, build).ok_or_else(|| "brain facts unreadable".to_string())
                }
                Some((status, _)) => Err(format!("brain facts answered {status}")),
                None => Err("brain facts unavailable".to_string()),
            }
        })
    }

    fn decisions(&self, lines: Vec<JValue>) -> BoxFut<()> {
        let research = Arc::clone(&self.research);
        Box::pin(async move {
            if lines.is_empty() {
                return;
            }
            let Some(body) = js_json::stringify(&JValue::Obj(vec![(
                "lines".to_string(),
                JValue::Arr(lines),
            )])) else {
                return;
            };
            let _ = research
                .node_call_text(DECISIONS_PATH, body, DECISIONS_DEADLINE)
                .await;
        })
    }
}

/// The facts this process answers itself (council p26-1, p25-1 CONTINUE 5): core's index.cjs gates and the
/// reasoner model setting over this process's own account store, so the re-check never asks core and an
/// account whose gate is off costs no facts call at all.
pub trait Gates: Send + Sync + 'static {
    /// The runner's `enabled(userId)`: `features.enabled('framingReasoner') && vaultMirrorAvailable(userId)
    /// && readPreferences(dir).enabled`.
    fn runner(&self, user: &str) -> Result<bool, String>;
    /// The builder's `enabled()`: `features.enabled('framingReasoner') && features.enabled('chatFraming')`.
    fn builder(&self) -> Result<bool, String>;
    /// The builder's `model()`: `String(framingSettings.get().framingReasonerModel || '')`.
    fn reasoner_model(&self) -> Result<String, String>;
}

/// [`Gates`] over the account store ([`server_account::Account`]); `Err` while it cannot be opened or
/// the feature runtime context is unavailable (core's throw from `features.enabled`).
pub struct AccountGates {
    app: std::sync::Weak<crate::App>,
}

impl AccountGates {
    pub fn new(app: &Arc<crate::App>) -> Self {
        AccountGates {
            app: Arc::downgrade(app),
        }
    }

    fn account(&self) -> Result<Arc<server_account::Account>, String> {
        let app = self.app.upgrade().ok_or("server stopping")?;
        app.accounts
            .account(&app, crate::identity::now_ms())
            .ok_or_else(|| "account store unavailable".to_string())
    }
}

impl Gates for AccountGates {
    fn runner(&self, user: &str) -> Result<bool, String> {
        self.account()?
            .brain_runner_enabled(user)
            .map_err(|e| e.to_string())
    }

    fn builder(&self) -> Result<bool, String> {
        self.account()?
            .brain_builder_enabled()
            .map_err(|e| e.to_string())
    }

    fn reasoner_model(&self) -> Result<String, String> {
        self.account()?
            .brain_reasoner_model()
            .map_err(|e| e.to_string())
    }
}

/// Core's facts with the gates answered here: the re-check is the runner's gate alone; a build reads the
/// runner's gate first and asks core only when it is on, then puts this process's two flags over core's.
/// The gates are SQLite reads, so they run on the blocking pool.
pub struct WithGates<F> {
    core: Arc<F>,
    gates: Arc<dyn Gates>,
    /// Where the decision lines go: this process's own decision log, or (`None`) core's over the bridge.
    log: Option<Arc<DecisionLog>>,
    /// The engine row answered here ([`default_engine_from`]), put over core's; `None` keeps core's.
    engine: Option<Option<Engine>>,
}

impl<F: FactsSource> WithGates<F> {
    pub fn new(core: F, gates: Arc<dyn Gates>) -> Self {
        WithGates {
            core: Arc::new(core),
            gates,
            log: None,
            engine: None,
        }
    }

    /// The builder's engine row answered here, not by core (`getProvider(DEFAULT_PROVIDER_ID)`).
    pub fn with_engine(mut self, engine: Option<Engine>) -> Self {
        self.engine = Some(engine);
        self
    }

    /// The decision lines written here (`recordDecision('chat-brain', entry)` for each object, as core's
    /// `/brain-decisions` does), not sent to core.
    pub fn with_log(mut self, log: DecisionLog) -> Self {
        self.log = Some(Arc::new(log));
        self
    }
}

impl<F: FactsSource> FactsSource for WithGates<F> {
    fn facts(&self, user: &str, chat: &str, build: bool) -> BoxFut<Result<Facts, String>> {
        Box::pin(gated_facts(
            Arc::clone(&self.core),
            Arc::clone(&self.gates),
            self.engine.clone(),
            user.to_string(),
            chat.to_string(),
            build,
        ))
    }

    fn decisions(&self, lines: Vec<JValue>) -> BoxFut<()> {
        let Some(log) = self.log.as_ref().map(Arc::clone) else {
            return self.core.decisions(lines);
        };
        Box::pin(async move {
            if lines.is_empty() {
                return;
            }
            let _ = tokio::task::spawn_blocking(move || {
                for entry in lines.iter().filter(|e| matches!(e, JValue::Obj(_))) {
                    log.record(DECISION_KIND, entry);
                }
            })
            .await;
        })
    }
}

async fn off_thread<T: Send + 'static>(
    gates: Arc<dyn Gates>,
    read: impl FnOnce(&dyn Gates) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    match tokio::task::spawn_blocking(move || read(&*gates)).await {
        Ok(answer) => answer,
        Err(_) => Err("brain gate failed".to_string()),
    }
}

async fn gated_facts<F: FactsSource>(
    core: Arc<F>,
    gates: Arc<dyn Gates>,
    engine: Option<Option<Engine>>,
    user: String,
    chat: String,
    build: bool,
) -> Result<Facts, String> {
    let u = user.clone();
    let enabled = off_thread(Arc::clone(&gates), move |g| g.runner(&u)).await?;
    if !build || !enabled {
        return Ok(Facts {
            enabled,
            builder: None,
        });
    }
    let mut facts = core.facts(&user, &chat, true).await?;
    // The builder's own reads, in its order: enabled(), then model() only when it is on.
    let (builder_on, model) = off_thread(gates, |g| {
        let on = g.builder()?;
        Ok((on, if on { Some(g.reasoner_model()?) } else { None }))
    })
    .await?;
    facts.enabled = enabled;
    if let Some(b) = facts.builder.as_mut() {
        b.enabled = builder_on;
        if let Some(model) = model {
            b.model = model;
        }
        if let Some(engine) = engine {
            b.engine = engine;
        }
    }
    Ok(facts)
}

/// The engine transport: `fetch(url, {method: 'POST', headers, body})`, no proxy, no redirect.
pub struct EnginePost {
    client: reqwest::Client,
    row: Option<Engine>,
}

impl EnginePost {
    pub fn new(client: reqwest::Client, row: Option<Engine>) -> Self {
        EnginePost { client, row }
    }
}

impl Post for EnginePost {
    fn row(&self) -> Option<EngineRow> {
        self.row.as_ref().map(|r| EngineRow {
            base_url: r.base_url.clone(),
            json_schema_param: r.json_schema_param,
        })
    }

    fn post(&self, url: String, body: Vec<u8>) -> BoxFut<Result<Reply, String>> {
        let client = self.client.clone();
        let headers = self.row.as_ref().map(|r| r.headers.clone()).unwrap_or_default();
        Box::pin(async move {
            let mut req = client.post(&url).body(body);
            let mut typed = false;
            for (name, value) in &headers {
                typed |= name.eq_ignore_ascii_case("content-type");
                req = req.header(name.as_str(), value.as_str());
            }
            if !typed {
                req = req.header("Content-Type", "application/json");
            }
            let mut res = req.send().await.map_err(|_| "fetch failed".to_string())?;
            let status = res.status().as_u16();
            let mut body = Vec::new();
            if (200..=299).contains(&status) {
                // At most one byte past the cap is kept, so an over-long body is seen as such.
                while let Some(chunk) = res.chunk().await.map_err(|_| "terminated".to_string())? {
                    let room = (MAX_REPLY_BYTES + 1).saturating_sub(body.len());
                    body.extend_from_slice(chunk.get(..room.min(chunk.len())).unwrap_or(&[]));
                    if body.len() > MAX_REPLY_BYTES {
                        break;
                    }
                }
            }
            Ok(Reply { status, body })
        })
    }
}

/// The flags the runner reads, as the latest facts call gave them. `Err` = that call failed.
type Gate = Arc<Mutex<Result<bool, String>>>;

/// The runner's account reads over this process's files.
pub struct FrontSource {
    data_dir: PathBuf,
    gate: Gate,
}

fn user_dir(data_dir: &Path, user: &str) -> Result<PathBuf, String> {
    store::user_dir(data_dir, user).map_err(|e| format!("{e:?}"))
}

fn read_value(file: &Path) -> Result<Option<JValue>, String> {
    store::read_json(file).map_err(|e| format!("{e:?}"))
}

/// `[...FREE_CHATS, ...PROJECTS.filter((p) => !internalProject(p)).flatMap((p) => p.chats || [])]
/// .find((c) => c && c.id === chatId) || null`.
pub fn find_chat(dir: &Path, chat: &str) -> Result<Option<JValue>, String> {
    let hit = |c: &JValue| matches!(c.get("id"), JValue::Str(id) if id == chat);
    if let Some(JValue::Arr(free)) = read_value(&dir.join(FREE_CHATS_FILE))? {
        if let Some(c) = free.into_iter().find(&hit) {
            return Ok(Some(c));
        }
    }
    let projects = match read_value(&dir.join(PROJECTS_FILE))? {
        Some(parsed) => match parsed.get("projects") {
            JValue::Arr(items) => items.clone(),
            _ => Vec::new(),
        },
        None => Vec::new(),
    };
    for project in projects {
        let JValue::Obj(_) = project else {
            continue;
        };
        let Some(id) = project.get("id").as_str() else {
            // `project.id.startsWith` throws in internalProject.
            return Err("project without id".to_string());
        };
        if store::internal_project_id(id) {
            continue;
        }
        if let JValue::Arr(chats) = project.get("chats") {
            if let Some(c) = chats.iter().find(|c| hit(c)) {
                return Ok(Some(c.clone()));
            }
        }
    }
    Ok(None)
}

/// chat-lists.cjs `readTombstones(dir)`: the string ids, any failure an empty set.
///
/// Lone surrogates are kept (`wtf16::parse`, as `JSON.parse` does): one such entry no longer empties the whole
/// set. Text `JSON.parse` would read but this port cannot hold (a character of the mapping's own range) is
/// `Err`, so the build reports `error` rather than writing a deleted chat's brain back (#811).
pub fn read_tombstones(dir: &Path) -> Result<HashSet<String>, String> {
    let Ok(bytes) = std::fs::read(dir.join(TOMBSTONES_FILE)) else {
        return Ok(HashSet::new());
    };
    // readFileSync(file, 'utf8'): invalid sequences become U+FFFD (never an empty set, which would let a
    // deleted chat's brain be written back, #811).
    match js_json::wtf16::parse(&String::from_utf8_lossy(&bytes)) {
        Ok(JValue::Arr(items)) => Ok(items
            .into_iter()
            .filter_map(|x| match x {
                JValue::Str(s) => Some(s),
                _ => None,
            })
            .collect()),
        Err(js_json::wtf16::Refusal::Unsupported) => Err("tombstones unreadable".to_string()),
        _ => Ok(HashSet::new()),
    }
}

/// `readHistory(chatId)`: the stored `history` array, `[]` when missing or unreadable.
pub fn read_history(dir: &Path, chat: &str) -> JValue {
    let Some(file) = server_export::route::history_file(dir, &JValue::Str(chat.to_string())) else {
        return JValue::Arr(Vec::new());
    };
    match read_value(&file) {
        // `.history || []`.
        Ok(Some(parsed)) if parsed.get("history").truthy() => parsed.get("history").clone(),
        _ => JValue::Arr(Vec::new()),
    }
}

impl Source for FrontSource {
    fn enabled(&self, _user: &str) -> Result<bool, String> {
        self.gate
            .lock()
            .map_err(|_| "brain facts poisoned".to_string())?
            .clone()
    }

    fn chat(&self, user: &str, chat: &str) -> Result<Option<JValue>, String> {
        find_chat(&user_dir(&self.data_dir, user)?, chat)
    }

    fn read_history(&self, user: &str, chat: &str) -> Result<JValue, String> {
        Ok(read_history(&user_dir(&self.data_dir, user)?, chat))
    }

    fn deleted(&self, user: &str) -> Result<HashSet<String>, String> {
        read_tombstones(&user_dir(&self.data_dir, user)?)
    }
}

/// The builder plus the runner's re-check: once the model has answered, the flags are read again
/// from core before the runner looks at them (core reads them live at that point).
pub struct Rechecked<B, F> {
    inner: B,
    facts: Arc<F>,
    gate: Gate,
    user: String,
    chat: String,
}

impl<B: Build, F: FactsSource> Build for Rechecked<B, F> {
    fn build(&self, chat: JValue, history: JValue) -> BoxFut<Result<Brain, Fallback>> {
        let built = self.inner.build(chat, history);
        let (facts, gate) = (Arc::clone(&self.facts), Arc::clone(&self.gate));
        let (user, chat_id) = (self.user.clone(), self.chat.clone());
        Box::pin(async move {
            let brain = built.await?;
            let fresh = facts.facts(&user, &chat_id, false).await.map(|f| f.enabled);
            if let Ok(mut g) = gate.lock() {
                *g = fresh;
            }
            Ok(brain)
        })
    }
}

/// `hasHarmonyReasoning(model)` from role-engine's family table.
fn channel_reasoning(model: &str) -> bool {
    role_engine::has_harmony_reasoning(model)
}

/// The brain executor this process runs under `NOEVIA_RUST_CHAT_BRAIN=1`.
pub struct FrontBrain<F> {
    facts: Arc<F>,
    data_dir: PathBuf,
    client: reqwest::Client,
    log: Arc<dyn Log>,
}

impl FrontBrain<Bridge> {
    pub fn new(research: Arc<Research>, data_dir: PathBuf) -> Self {
        Self::with_facts(
            Bridge {
                research,
                native: &[],
            },
            data_dir,
            Arc::new(StderrLog),
        )
    }
}

impl FrontBrain<WithGates<Bridge>> {
    /// Core's facts with the runner's and the builder's gates answered by `gates` ([`WithGates`]) and the
    /// engine row by this process's environment ([`default_engine`]). The decision lines go to this
    /// process's decision log in the data directory (core's `DATA_DIR`).
    pub fn with_gates(research: Arc<Research>, data_dir: PathBuf, gates: Arc<dyn Gates>) -> Self {
        let log = DecisionLog::new(&data_dir);
        let bridge = Bridge {
            research,
            native: &NATIVE_FACTS,
        };
        Self::with_facts(
            WithGates::new(bridge, gates)
                .with_log(log)
                .with_engine(default_engine()),
            data_dir,
            Arc::new(StderrLog),
        )
    }
}

impl<F: FactsSource> FrontBrain<F> {
    pub fn with_facts(facts: F, data_dir: PathBuf, log: Arc<dyn Log>) -> Self {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(ENGINE_DEADLINE)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        FrontBrain {
            facts: Arc::new(facts),
            data_dir,
            client,
            log,
        }
    }

    /// One build: facts, then the ported runner over them, then the decision lines to core.
    pub async fn run_one(&self, user: &str, chat: &str) -> String {
        let facts = self.facts.facts(user, chat, true).await;
        let (gate_value, builder) = match facts {
            Ok(f) => (Ok(f.enabled), f.builder),
            Err(e) => (Err(e), None),
        };
        let gate: Gate = Arc::new(Mutex::new(gate_value));
        let lines: Arc<Mutex<Vec<JValue>>> = Arc::new(Mutex::new(Vec::new()));
        let b = builder.unwrap_or(BuilderFacts {
            enabled: false,
            model: String::new(),
            loaded_model: None,
            keep: Err("brain facts unavailable".to_string()),
            load_refusal: None,
            engine: None,
        });
        let sink = Arc::clone(&lines);
        let (enabled, model, loaded) = (b.enabled, b.model.clone(), b.loaded_model.clone());
        let keep = b.keep.clone();
        let refusal = b.load_refusal;
        let wired = Wired {
            post: Arc::new(EnginePost::new(self.client.clone(), b.engine.clone())),
            enabled: Box::new(move || enabled),
            model: Box::new(move || model.clone()),
            loaded_model: Box::new(move || loaded.clone()),
            keep_alongside: Box::new(move || -> BoxFut<Result<Vec<String>, String>> {
                let keep = keep.clone();
                Box::pin(async move { keep })
            }),
            load_refusal: refusal.map(|r| {
                let guard: chat_brain_run::wired::LoadRefusal =
                    Arc::new(move |_m: String| -> BoxFut<Result<bool, String>> {
                        Box::pin(async move { Ok(r) })
                    });
                guard
            }),
            channel_reasoning,
            log: Box::new(move |entry: &JValue| {
                if let Ok(mut l) = sink.lock() {
                    l.push(entry.clone());
                }
            }),
        };
        let data_dir = self.data_dir.clone();
        let store = DirStore::new(move |u: &str| user_dir(&data_dir, u));
        let source = FrontSource {
            data_dir: self.data_dir.clone(),
            gate: Arc::clone(&gate),
        };
        let builder = Rechecked {
            inner: Builder::new(wired),
            facts: Arc::clone(&self.facts),
            gate,
            user: user.to_string(),
            chat: chat.to_string(),
        };
        let runner = Runner::new(source, store, builder, Arc::clone(&self.log));
        let reason = runner.run_one(user, chat).await;
        let taken = lines.lock().map(|mut l| std::mem::take(&mut *l)).unwrap_or_default();
        self.facts.decisions(taken).await;
        reason
    }
}

impl<F: FactsSource> BrainExecutor for FrontBrain<F> {
    fn run(&self, user: &str, chat: &str) -> BoxFut<String> {
        let me = FrontBrain {
            facts: Arc::clone(&self.facts),
            data_dir: self.data_dir.clone(),
            client: self.client.clone(),
            log: Arc::clone(&self.log),
        };
        let (user, chat) = (user.to_string(), chat.to_string());
        Box::pin(async move { me.run_one(&user, &chat).await })
    }
}
