//! The chat framing suggestion made in this process (Node-off area A, sbstndalton/noevia#3518), behind
//! `NOEVIA_RUST_FRAMING_SUGGEST=1` (strict, off by default). Off, chat_framing_suggest.rs relays every
//! suggestion to core's loopback bridge as before; on, the front makes it itself and core is not asked,
//! so a suggestion no longer needs Node.
//!
//! Ported from core at noevia-core main 2026-12-01: rust-chat-framing-suggest.cjs `createSuggestBridge`
//! (the lists and `asUser`), index.cjs's wiring (`enabled`, `deadlineMs`, `decide`, `embed`, `log`) and
//! chat-framing.cjs `createChatFraming().suggest`:
//!
//! 1. The account's workspace ([`server_projects::workspace_view::load`]); one that cannot be read is
//!    `{frame:null, reason:'error'}`, before anything else (core's `workspace()` throw).
//! 2. `enabled()`: features.enabled('chatFraming') with the decision service available
//!    (chat_prepare_native.rs `read_chat_flags`, the same evaluation the native turn makes) and a
//!    configured backend; else `reason:'disabled'`. An empty (all white space) message is `'empty'`.
//! 3. The budget: `Number(decisionSettings.timeoutMs) > 0`, else 1,500 ms, for the whole suggestion.
//! 4. The kind decision (purpose `chat.frame.kind`) and one embedding call (the message as the query,
//!    the 50 most recent other titled chats, up to 64 project names and up to 64 tags as documents)
//!    run together. No kind is `'no-kind'`. Once the kind has answered, an unfinished embedding gets
//!    `min(250 ms, what is left)`; past that the frame is the kind alone.
//! 5. Related chats: cosine >= 0.5, best three. The project and tag options are pre-ranked by the same
//!    vectors (seven each plus "None of these") and decided together. A deadline after the kind still
//!    frames (kind and related chats); before it, `'deadline'`.
//! 6. The text-free `chat-frame` decision-log line (`{purpose, framed, kind, fellBack, ms}`), then the
//!    answer `{frame, reason}`.
//!
//! The embedding is core's `rag.embed`: the saved active target (`embedding-config.json`, else the
//! environment's), refused while the maintenance lease is held or while the managed embedding service is
//! off (`embeddingOff`), each text framed for the target's profile, one batch with a one-by-one retry.
//! Any failure there only drops the vectors (core's `embedAll` catch).
//!
//! Defers (the request then goes to the bridge, as with the switch off): the feature settings cannot be
//! read, or the native decide() cannot answer as core would (`Unmatched`, e.g. a label whose UTF-16 cut
//! would split a pair).
//!
//! Node bugs fixed here (noted on #3518):
//! - N1 core's `internalProject(proj)` calls `proj.id.startsWith` and throws for a project with no string
//!   id, so one malformed project in projects.json turned every suggestion into `reason:'error'`. Such a
//!   project is skipped here (it can be neither offered nor matched).
//!
//! Named differences from core:
//! - D1 vectors are held as f32 (as the native retrieval holds them); cosine sums in f64. A score within
//!   f32 rounding of the 0.5 threshold or of another score may order differently.
//! - D2 ties between tags used equally often are ordered by UTF-16 code units, not `localeCompare`.
//! - D3 a chat whose `updatedAt` is not a number (NaN) sorts as 0; core's comparator answers NaN there,
//!   which V8 reads as "equal" (not a consistent order).
//! - D4 `framingRouterModel` is not sent: core puts it in `context.roleModel`, which no decision backend
//!   reads (decision-settings.cjs and decision-endpoint.cjs ignore it), so the service request is the same.
//! - D5 a batch whose rows lack a vector is a failed embedding (no vectors) here; core retries it one
//!   text at a time.
use crate::chat_decision_native::{self as decision, Decided};
use crate::App;
use chat_turn::js;
use embedding_worker::{http::Http, runtime, Target};
use js_json::{wtf16, JValue};
use project_retrieval::policy::{current_snapshot, embedding_off, observe, Observation};
use prompt_framing::embedding_input::{self, Kind, Profile};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// The switch: strict `^1$`, off by default (read once at start, config.rs).
pub const SWITCH: &str = "NOEVIA_RUST_FRAMING_SUGGEST";

/// chat-framing.cjs `KINDS` and `KIND_LABELS`.
const KINDS: [(&str, &str); 5] = [
    ("search", "Looking something up or finding information"),
    ("action", "Asking for something to be done, changed or sent"),
    ("idea", "Brainstorming, exploring or developing an idea"),
    ("question", "Asking a question to be explained or answered"),
    ("code", "Programming, code, errors or software"),
];
const NONE: &str = "__none";
const NONE_LABEL: &str = "None of these";
/// What the decision service accepts per choice; only `MAX_OPTIONS - 1` items are offered.
const MAX_OPTIONS: usize = 8;
const RELATED_MIN: f64 = 0.5;
const RELATED_MAX: usize = 3;
const RELATED_POOL: usize = 50;
const EMBED_PROJECTS: usize = 64;
const EMBED_TAGS: usize = 64;
const DEFAULT_DEADLINE_MS: f64 = 1500.0;
const EMBED_GRACE_MS: f64 = 250.0;
/// `String(message || '').slice(0, 1000)`.
const TEXT_CAP: usize = 1000;
/// Node's `setTimeout` takes at most this; a longer (or shorter than 1 ms) delay fires after 1 ms.
const TIMEOUT_MAX: f64 = 2_147_483_647.0;

const KIND_QUESTION: &str = "What kind of chat does this first message start?";
const PROJECT_QUESTION: &str = "Which of the user's projects does this chat belong to?";
const TAG_QUESTION: &str = "Which existing tag fits this chat best?";

/// One decision the suggestion asks for.
pub struct Ask {
    pub purpose: &'static str,
    pub question: &'static str,
    pub options: Vec<(String, String)>,
    pub state_text: String,
    /// `constraints.deadlineMs`: what is left of the budget.
    pub deadline_ms: f64,
}

/// What the suggestion needs from outside: the decision service and the embedding.
pub trait Engine: Sync {
    /// core `choose()`: the selected option id, `None` for a fallback or an answer outside the options;
    /// `Err(code)` when this port cannot ask as core would (the whole suggestion defers).
    fn decide(&self, ask: Ask)
        -> impl Future<Output = Result<Option<String>, &'static str>> + Send;
    /// core `embedAll()`: one vector per text, or `None` on any failure.
    fn embed(
        &self,
        texts: Vec<(Kind, String)>,
    ) -> impl Future<Output = Option<Vec<Vec<f32>>>> + Send;
}

/// The lists core's bridge builds as the user (`workspace()`).
#[derive(Debug, Default, Clone)]
pub struct Lists {
    /// Chat-mode destinations: not internal, not archived, as `{id, name}` (both strings).
    pub projects: Vec<(String, String)>,
    /// The free chats, then every chat of every non-internal project (archived ones too).
    pub chats: Vec<JValue>,
}

/// index.cjs `workspace()` over the account's projects and free chats.
pub fn lists(projects: &[JValue], free_chats: &[JValue]) -> Lists {
    let mut out = Lists {
        projects: Vec::new(),
        chats: free_chats.to_vec(),
    };
    for project in projects {
        // N1: core throws here for a project without a string id; it is skipped instead.
        let Some(id) = project.get("id").as_str() else {
            continue;
        };
        if server_projects::store::internal_project_id(id) {
            continue;
        }
        // project-modes.cjs chatDestination: an object that is not archived.
        if project.get("archived") != &JValue::Bool(true) {
            if let Some(name) = project.get("name").as_str() {
                out.projects.push((id.to_owned(), name.to_owned()));
            }
        }
        // `proj.chats || []` under flatMap: a list is spread, any other truthy value is one item.
        match project.get("chats") {
            JValue::Arr(items) => out.chats.extend(items.iter().cloned()),
            other if other.truthy() => out.chats.push(other.clone()),
            _ => {}
        }
    }
    out
}

/// chat-framing.cjs `existingTags(chats)`: every tag on the chats' frames, most used first (D2).
pub fn existing_tags(chats: &[JValue]) -> Vec<String> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for chat in chats {
        let Some(frame) = server_projects::frame::normalize(chat.get("frame")) else {
            continue;
        };
        if let JValue::Arr(tags) = frame.get("tags") {
            for tag in tags.iter().filter_map(JValue::as_str) {
                match counts.iter_mut().find(|(t, _)| t == tag) {
                    Some(slot) => slot.1 += 1,
                    None => counts.push((tag.to_owned(), 1)),
                }
            }
        }
    }
    counts.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.0.encode_utf16().cmp(b.0.encode_utf16()))
    });
    counts.into_iter().map(|(t, _)| t).collect()
}

/// tool-router.cjs `cosine(a, b)`.
pub fn cosine(a: &[f32], b: &[f32]) -> f64 {
    let (mut dot, mut na, mut nb) = (0.0f64, 0.0f64, 0.0f64);
    for (x, y) in a.iter().zip(b) {
        let (x, y) = (f64::from(*x), f64::from(*y));
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na != 0.0 && nb != 0.0 {
        dot / (na * nb).sqrt()
    } else {
        0.0
    }
}

/// `Number(deadlineMs()) > 0 ? Number(deadlineMs()) : DEFAULT_DEADLINE_MS`.
pub fn budget_ms(timeout: &JValue) -> f64 {
    let n = js::to_number(timeout);
    if n > 0.0 {
        n
    } else {
        DEFAULT_DEADLINE_MS
    }
}

/// The suggestion's answer, `{frame, reason}`.
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    pub frame: Option<JValue>,
    pub reason: Option<&'static str>,
}

impl Answer {
    fn none(reason: &'static str) -> Answer {
        Answer {
            frame: None,
            reason: Some(reason),
        }
    }

    fn framed(frame: Option<JValue>) -> Answer {
        match frame {
            Some(f) => Answer {
                frame: Some(f),
                reason: None,
            },
            None => Answer::none("error"),
        }
    }

    pub fn to_value(&self) -> JValue {
        JValue::obj([
            ("frame", self.frame.clone().unwrap_or(JValue::Null)),
            ("reason", self.reason.map_or(JValue::Null, JValue::from)),
        ])
    }

    /// The `chat-frame` decision-log entry.
    pub fn log_entry(&self, ms: f64) -> JValue {
        JValue::obj([
            ("purpose", JValue::from("chat.frame")),
            ("framed", JValue::Bool(self.frame.is_some())),
            (
                "kind",
                self.frame
                    .as_ref()
                    .and_then(|f| f.get("kind").as_str())
                    .map_or(JValue::Null, JValue::from),
            ),
            ("fellBack", self.reason.map_or(JValue::Null, JValue::from)),
            ("ms", JValue::Num(ms)),
        ])
    }
}

/// `frameOf({kind, links, projectId, tag})`: `normalizeFrame` of a suggested, unconfirmed frame.
fn frame_of(
    kind: &str,
    links: &[String],
    project: Option<&str>,
    tag: Option<&str>,
) -> Option<JValue> {
    let project = project.filter(|p| *p != NONE);
    let tags: Vec<JValue> = tag
        .filter(|t| *t != NONE)
        .map(|t| vec![JValue::from(t)])
        .unwrap_or_default();
    server_projects::frame::normalize(&JValue::obj([
        ("kind", JValue::from(kind)),
        ("projectId", project.map_or(JValue::Null, JValue::from)),
        ("tags", JValue::Arr(tags)),
        (
            "links",
            JValue::Arr(links.iter().map(|l| JValue::from(l.as_str())).collect()),
        ),
        ("confirmed", JValue::Bool(false)),
        ("source", JValue::from("suggested")),
    ]))
}

/// What a deadline leaves: the kind once it answered, and the related chats once they are known.
#[derive(Default)]
struct Partial {
    kind: Option<String>,
    links: Vec<String>,
}

fn lock(p: &Mutex<Partial>) -> std::sync::MutexGuard<'_, Partial> {
    p.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A total order key for `(b.updatedAt || 0) - (a.updatedAt || 0)` (D3).
fn updated_key(chat: &JValue) -> f64 {
    let v = chat.get("updatedAt");
    let n = if v.truthy() { js::to_number(v) } else { 0.0 };
    if n.is_nan() {
        0.0
    } else {
        n + 0.0
    }
}

/// The best `MAX_OPTIONS - 1` of `items` by score, the list order breaking ties.
fn rank<T: Clone>(items: &[T], score: impl Fn(usize) -> f64) -> Vec<T> {
    let mut scored: Vec<(f64, usize)> = (0..items.len()).map(|i| (score(i), i)).collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    scored
        .into_iter()
        .take(MAX_OPTIONS - 1)
        .filter_map(|(_, i)| items.get(i).cloned())
        .collect()
}

fn ms(x: f64) -> Duration {
    Duration::from_secs_f64(x.max(0.0) / 1000.0)
}

/// chat-framing.cjs `run()`. `Err` defers the suggestion.
#[allow(clippy::too_many_arguments)]
async fn run(
    engine: &impl Engine,
    message: &str,
    chat_id: Option<&str>,
    lists: &Lists,
    started: f64,
    budget: f64,
    clock: &(dyn Fn() -> f64 + Sync),
    partial: &Mutex<Partial>,
) -> Result<Answer, &'static str> {
    let text = js::slice(message, TEXT_CAP);
    let left = || (budget - (clock() - started)).max(1.0);
    let mut pool: Vec<&JValue> = lists
        .chats
        .iter()
        .filter(|c| {
            c.get("id").as_str().is_some_and(|id| Some(id) != chat_id)
                && c.get("title").as_str().is_some_and(js::has_text)
        })
        .collect();
    pool.sort_by(|a, b| updated_key(b).total_cmp(&updated_key(a)));
    pool.truncate(RELATED_POOL);
    let mut tags = existing_tags(&lists.chats);
    tags.truncate(EMBED_TAGS);
    let projects: Vec<&(String, String)> = lists.projects.iter().take(EMBED_PROJECTS).collect();

    let mut texts: Vec<(Kind, String)> = vec![(Kind::Query, text.clone())];
    for c in &pool {
        texts.push((
            Kind::Document,
            c.get("title").as_str().unwrap_or("").to_owned(),
        ));
    }
    texts.extend(projects.iter().map(|p| (Kind::Document, p.1.clone())));
    texts.extend(tags.iter().map(|t| (Kind::Document, t.clone())));
    let wanted = texts.len();

    let kind_ask = engine.decide(Ask {
        purpose: "chat.frame.kind",
        question: KIND_QUESTION,
        options: KINDS
            .iter()
            .map(|(id, label)| ((*id).to_owned(), (*label).to_owned()))
            .collect(),
        state_text: text.clone(),
        deadline_ms: left(),
    });
    let embedding = engine.embed(texts);
    tokio::pin!(kind_ask, embedding);
    let mut vectors: Option<Option<Vec<Vec<f32>>>> = None;
    let kind = loop {
        tokio::select! {
            k = &mut kind_ask => break k?,
            v = &mut embedding, if vectors.is_none() => vectors = Some(v),
        }
    };
    let Some(kind) = kind else {
        return Ok(Answer::none("no-kind"));
    };
    lock(partial).kind = Some(kind.clone());
    let vectors = match vectors {
        Some(v) => v,
        None => match tokio::time::timeout(ms(EMBED_GRACE_MS.min(left())), &mut embedding).await {
            Ok(v) => v,
            // The embedding is still hung: the kind alone is the frame.
            Err(_) => return Ok(Answer::framed(frame_of(&kind, &[], None, None))),
        },
    };
    let vectors = vectors.filter(|v| v.len() == wanted);
    let sim = |i: usize| match (&vectors, vectors.as_ref().and_then(|v| v.first())) {
        (Some(v), Some(q)) => v.get(i).map_or(0.0, |x| cosine(q, x)),
        _ => 0.0,
    };
    let links: Vec<String> = if vectors.is_some() {
        let mut scored: Vec<(f64, usize)> = (0..pool.len())
            .map(|i| (sim(1 + i), i))
            .filter(|(s, _)| *s >= RELATED_MIN)
            .collect();
        scored.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        scored
            .into_iter()
            .take(RELATED_MAX)
            .filter_map(|(_, i)| pool.get(i))
            .filter_map(|c| c.get("id").as_str().map(str::to_owned))
            .collect()
    } else {
        Vec::new()
    };
    lock(partial).links = links.clone();
    let offset = 1 + pool.len();
    let project_options: Vec<(String, String)> = rank(&projects, |i| sim(offset + i))
        .into_iter()
        .map(|p| (p.0.clone(), p.1.clone()))
        .collect();
    let offset = offset + projects.len();
    let tag_options: Vec<(String, String)> = rank(&tags, |i| sim(offset + i))
        .into_iter()
        .map(|t| (t.clone(), format!("#{t}")))
        .collect();
    let with_none = |mut o: Vec<(String, String)>| {
        o.push((NONE.to_owned(), NONE_LABEL.to_owned()));
        o
    };
    let project_ask = async {
        if project_options.is_empty() {
            return Ok(None);
        }
        engine
            .decide(Ask {
                purpose: "chat.frame.project",
                question: PROJECT_QUESTION,
                options: with_none(project_options.clone()),
                state_text: text.clone(),
                deadline_ms: left(),
            })
            .await
    };
    let tag_ask = async {
        if tag_options.is_empty() {
            return Ok(None);
        }
        engine
            .decide(Ask {
                purpose: "chat.frame.tag",
                question: TAG_QUESTION,
                options: with_none(tag_options.clone()),
                state_text: text.clone(),
                deadline_ms: left(),
            })
            .await
    };
    let (project, tag) = tokio::join!(project_ask, tag_ask);
    let (project, tag) = (project?, tag?);
    Ok(Answer::framed(frame_of(
        &kind,
        &links,
        project.as_deref(),
        tag.as_deref(),
    )))
}

/// chat-framing.cjs `suggest({message, projects, chats, chatId})` once `enabled()` and the message
/// were checked: the run under the budget, with core's deadline rules. `Err` defers.
pub async fn suggest(
    engine: &impl Engine,
    message: &str,
    chat_id: Option<&str>,
    lists: &Lists,
    budget: f64,
    clock: &(dyn Fn() -> f64 + Sync),
) -> Result<Answer, &'static str> {
    let started = clock();
    let partial = Mutex::new(Partial::default());
    let timer = if (1.0..=TIMEOUT_MAX).contains(&budget) {
        budget
    } else {
        1.0
    };
    let out = tokio::time::timeout(
        ms(timer),
        run(
            engine, message, chat_id, lists, started, budget, clock, &partial,
        ),
    )
    .await;
    match out {
        Ok(answer) => answer,
        Err(_) => {
            // A deadline after the kind arrived still frames (no project or tag).
            let p = lock(&partial);
            Ok(match &p.kind {
                Some(kind) => Answer::framed(frame_of(kind, &p.links, None, None)),
                None => Answer::none("deadline"),
            })
        }
    }
}

/// The front's engine: the native decide() over the configured backend, and the embedding client.
struct Native<'a> {
    app: &'a Arc<App>,
    backend: crate::decision_state::Backend,
}

impl Engine for Native<'_> {
    async fn decide(&self, ask: Ask) -> Result<Option<String>, &'static str> {
        let deadline = JValue::Num(ask.deadline_ms);
        let request = decision::Request {
            purpose: ask.purpose,
            question: ask.question,
            state_text: &ask.state_text,
            options: &ask.options,
            deadline_ms: &deadline,
            temperature: None,
        };
        match decision::decide(&self.backend, &request).await {
            Ok(Decided::Answered { selected, .. }) => {
                // decide() validates; check again, as core's choose() does.
                Ok(ask
                    .options
                    .iter()
                    .any(|(id, _)| *id == selected)
                    .then_some(selected))
            }
            Ok(Decided::Fallback { .. }) => Ok(None),
            Err(u) => Err(u.0),
        }
    }

    async fn embed(&self, texts: Vec<(Kind, String)>) -> Option<Vec<Vec<f32>>> {
        embed_texts(self.app, texts).await
    }
}

/// `embeddingService.last`, as this process observed it.
static OBSERVED: Mutex<Option<Observation>> = Mutex::new(None);
/// The embedding client: the inference address and key as the embedding passes read them.
static HTTP: OnceLock<Option<Http>> = OnceLock::new();

fn http() -> Option<&'static Http> {
    HTTP.get_or_init(|| {
        let get = |k: &str| std::env::var(k).ok().filter(|s| !s.is_empty());
        let inference = get("INFERENCE_BASE_URL")
            .or_else(|| get("LEMONADE_BASE_URL"))
            .unwrap_or_else(|| "http://host.docker.internal:11434".into());
        let token = get("INFERENCE_API_KEY")
            .or_else(|| get("LEMONADE_API_KEY"))
            .filter(|s| s != "local");
        Http::new("", None, &inference, token).ok()
    })
    .as_ref()
}

/// core `rag.embed(texts, {kind})` for the suggestion: `None` on any failure.
async fn embed_texts(app: &Arc<App>, texts: Vec<(Kind, String)>) -> Option<Vec<Vec<f32>>> {
    if texts.is_empty() {
        return None;
    }
    // Node's inference guard refuses every embedding while the maintenance lease is held.
    if app.config.maint.maintenance_held() {
        return None;
    }
    let _foreground = embedding_worker::foreground::enter();
    let root: PathBuf = app.config.data_dir.clone()?;
    let (target, status) = tokio::task::spawn_blocking(move || {
        let seed =
            runtime::seed(|k| std::env::var(k).ok()).unwrap_or_else(|_| runtime::invalid_seed());
        let config = runtime::load_config(&root, &seed).ok()?;
        let status: Option<serde_json::Value> =
            std::fs::read(root.join("embedding-worker-status.json"))
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok());
        Some((config.active, status))
    })
    .await
    .ok()??;
    if off(app, &target, status.as_ref()) {
        return None;
    }
    let profile = Profile::try_from(target.profile.as_str()).ok()?;
    let framed: Vec<Vec<u16>> = texts
        .iter()
        .map(|(kind, text)| embedding_input::frame(profile, *kind, &js::to_units(text), None))
        .collect();
    let vectors = http()?.embed_framed(&target, &framed).await.ok()?;
    (vectors.len() == texts.len()).then_some(vectors)
}

/// rag.cjs `embeddingOff(target)` over this process's observation of the embedding service.
fn off(app: &App, target: &Target, status: Option<&serde_json::Value>) -> bool {
    let now = crate::identity::now_ms() as f64;
    let start = app.config.start_id.as_deref().unwrap_or_default();
    let mut observed = OBSERVED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let snapshot = status.and_then(|s| current_snapshot(s, start, now));
    *observed = observe(observed.take(), snapshot, now);
    let service_url = std::env::var("EMBEDDING_SERVICE_URL").ok();
    embedding_off(
        observed.as_ref(),
        now,
        service_url.as_deref(),
        target.base_url.as_deref().filter(|b| !b.is_empty()),
    )
}

const FAILED_OPEN: &str = r#"{"frame":null,"reason":"error"}"#;

/// The answer for one bridge body (`{user, message, chatId}`, as chat_framing_suggest.rs builds it),
/// as the JSON text the route sends; `None` defers to the bridge.
pub async fn answer(app: &Arc<App>, user: &str, bridge_body: &str) -> Option<String> {
    let body = wtf16::parse(bridge_body).ok()?;
    let message = body.get("message").as_str()?.to_owned();
    let chat_id = body.get("chatId").as_str().map(str::to_owned);
    let data_dir = app.config.data_dir.clone()?;
    let default = std::env::var("DEFAULT_PROVIDER_ID")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "default".to_owned());
    let uid = user.to_owned();
    let view = tokio::task::spawn_blocking(move || {
        server_projects::workspace_view::load(&data_dir, &uid, &default)
    })
    .await
    .ok()?;
    let Ok(view) = view else {
        return Some(FAILED_OPEN.to_owned());
    };
    let lists = lists(&view.projects, &view.free_chats);
    let flags_app = Arc::clone(app);
    let flags = tokio::task::spawn_blocking(move || {
        crate::chat_prepare_native::read_chat_flags(&flags_app)
    })
    .await
    .ok()??;
    let (backend, timeout) = crate::chat_prepare_native::read_decision(app).await?;
    let (chat_framing, ..) = flags;
    let answer = match (chat_framing, backend) {
        (true, Some(backend)) => {
            if !js::has_text(&message) {
                Answer::none("empty")
            } else {
                let engine = Native { app, backend };
                let clock = || crate::identity::now_ms() as f64;
                let started = clock();
                let a = suggest(
                    &engine,
                    &message,
                    chat_id.as_deref(),
                    &lists,
                    budget_ms(&timeout),
                    &clock,
                )
                .await
                .ok()?;
                log(app.config.data_dir.as_deref(), &a, clock() - started);
                a
            }
        }
        _ => Answer::none("disabled"),
    };
    Some(js::stringify(&answer.to_value()))
}

/// `recordDecision('chat-frame', entry)`: the text-free decision-log line in the data directory.
fn log(dir: Option<&Path>, answer: &Answer, ms: f64) {
    if let Some(dir) = dir {
        crate::chat_framing_native::decision_log(dir, "chat-frame", &answer.log_entry(ms));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests;
