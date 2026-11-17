//! Port 07: the embedding service's state, as core's `server/embedding-service.cjs` keeps it in
//! memory when the Rust worker owns the snapshot (`nativeOwner`), as one plain in-process handle
//! that the routes of the front read directly (no HTTP route). Behind
//! `NOEVIA_RUST_EMBED_SERVICE_STATE=rust`, off by default: unset, nothing here is consulted and
//! core's own object stays the owner.
//!
//! What is ported: `status()`, `managed()`, `enabled()`, `protectionKnown()`, `protectedNames()`,
//! `fileOf()`, `isAt()`, the bookkeeping around a model manager PUT (`serve()`: `generation`,
//! `mutations`, `mutationAt`, the protection set), the bookkeeping of a direct GET
//! (`refresh({ direct: true })`: `lastError`), `observeNative()` with the intent file re-read
//! (`rust-embedding-service-intent-v1`, only an intent of this start counts), and
//! `resolveModelFile()`'s matching. The network calls stay with the caller, who reports what came
//! back. `tests/embedding_service_state.rs` replays a recording of core's real module.
//!
//! Not ported (named differences): a `model`/`file` that is not a JSON string is not added to the
//! protection set (core would add its JS value; no service answers so); the single-flight of
//! concurrent GETs belongs to the caller.

use project_retrieval::policy::same_address;
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

pub const SWITCH: &str = "NOEVIA_RUST_EMBED_SERVICE_STATE";
/// embedding-service.cjs `STALE_MS`.
pub const STALE_MS: f64 = 15_000.0;
pub const INTENT_PROTOCOL: &str = "rust-embedding-service-intent-v1";
const INTENT_PENDING_MS: f64 = 120_000.0;
const INTENT_MAX_BYTES: u64 = 65_536;
/// The bound of the worker's GET that started before a PUT.
const FENCE_MS: f64 = 6_000.0;

/// True when the switch says `rust`.
pub fn switch_on(get: &impl Fn(&str) -> Option<String>) -> bool {
    get(SWITCH).as_deref().map(str::trim) == Some("rust")
}

/// What the state reads on every call: the worker's snapshot (`nativeOwner.snapshot()`) and the clock.
pub type Source = Box<dyn Fn() -> (Option<Value>, f64) + Send + Sync>;

/// What a direct GET of the model manager came back with.
pub enum Direct {
    Reply {
        ok: bool,
        status: Option<u16>,
        body: Value,
    },
    Error(String),
}

#[derive(Default)]
struct Inner {
    last: Option<(f64, Value)>,
    last_error: Option<String>,
    generation: u64,
    mutation_at: f64,
    mutations: u32,
    protection: BTreeSet<String>,
    intent_pending: bool,
}

pub struct EmbeddingServiceState {
    base_url: Option<String>,
    start: String,
    intent_file: Option<PathBuf>,
    source: Source,
    inner: Mutex<Inner>,
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

fn finite(v: &Value) -> Option<f64> {
    v.as_f64().filter(|f| f.is_finite())
}

/// `remember(body)`: every model, file (and its stem) and loaded name.
fn remember(set: &mut BTreeSet<String>, body: &Value) {
    let list = |key: &str| {
        body.get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    for e in list("models").iter().chain(list("previous").iter()) {
        if let Some(m) = e
            .get("model")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            set.insert(m.to_owned());
        }
        if let Some(f) = e
            .get("file")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            set.insert(f.to_owned());
            set.insert(stem(f));
        }
    }
    let loaded = body.get("running").and_then(|r| r.get("loaded"));
    for n in loaded.and_then(Value::as_array).into_iter().flatten() {
        if let Some(n) = n.as_str().filter(|s| !s.is_empty()) {
            set.insert(n.to_owned());
        }
    }
}

/// `String(file).split('/').pop().replace(/\.gguf$/i, '')`.
fn stem(file: &str) -> String {
    let last = file.rsplit('/').next().unwrap_or(file);
    let cut = last.len().saturating_sub(5);
    match (last.get(cut..), last.get(..cut)) {
        (Some(tail), Some(head)) if last.len() >= 5 && tail.eq_ignore_ascii_case(".gguf") => {
            head.to_owned()
        }
        _ => last.to_owned(),
    }
}

/// `readIntent()`: the front's intent of this start, or none (unreadable, foreign, oversized, from the future).
fn read_intent(path: &PathBuf, start: &str, now: f64) -> Option<Value> {
    if start.is_empty() || std::fs::metadata(path).ok()?.len() > INTENT_MAX_BYTES {
        return None;
    }
    let i: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let ok = i.get("protocol").and_then(Value::as_str) == Some(INTENT_PROTOCOL)
        && i.get("start").and_then(Value::as_str) == Some(start)
        && finite(i.get("at")?).is_some_and(|at| at <= now + 1000.0)
        && i.get("models").is_some_and(Value::is_array)
        && i.get("done").is_some_and(Value::is_boolean);
    ok.then_some(i)
}

/// `resolveModelFile()`'s match over the model manager's list (an array, or `{ models: [...] }`):
/// the models-dir-relative GGUF of a non-companion row by model id, alias, name or stem.
pub fn resolve_model_file(body: &Value, model: &str) -> Option<String> {
    let want = model.trim();
    if want.is_empty() {
        return None;
    }
    let rows = body.as_array().or_else(|| body.get("models")?.as_array())?;
    rows.iter().find_map(|m| {
        let file = m.get("file")?.as_str()?;
        let is_gguf = file.len() >= 5 && file.get(file.len() - 5..)?.eq_ignore_ascii_case(".gguf");
        let named = m.get("modelId").and_then(Value::as_str) == Some(want)
            || m.get("sections")
                .and_then(Value::as_array)
                .is_some_and(|s| s.iter().any(|v| v.as_str() == Some(want)))
            || m.get("name").and_then(Value::as_str) == Some(want)
            || m.get("stem").and_then(Value::as_str) == Some(want);
        (!m.get("companion").is_some_and(truthy) && is_gguf && named).then(|| file.to_owned())
    })
}

impl EmbeddingServiceState {
    pub fn new(
        base_url: Option<&str>,
        start: &str,
        intent_file: Option<PathBuf>,
        source: Source,
    ) -> Self {
        let base_url = base_url
            .map(|u| u.trim().trim_end_matches('/').to_owned())
            .filter(|u| !u.is_empty());
        Self {
            base_url,
            start: start.to_owned(),
            intent_file,
            source,
            inner: Mutex::new(Inner::default()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// `observeNative()`, with `observeIntent()` first.
    fn observe(&self) -> MutexGuard<'_, Inner> {
        let (snapshot, now) = (self.source)();
        let mut g = self.lock();
        let service = snapshot
            .as_ref()
            .and_then(|s| s.get("service"))
            .filter(|s| truthy(s));
        let service_at = snapshot
            .as_ref()
            .and_then(|s| s.get("serviceAt"))
            .and_then(finite);
        let intent = self
            .intent_file
            .as_ref()
            .and_then(|p| read_intent(p, &self.start, now));
        g.intent_pending = false;
        if let Some(i) = &intent {
            let at = i.get("at").and_then(Value::as_f64).unwrap_or(0.0);
            let done = i.get("done") == Some(&Value::Bool(true));
            g.intent_pending = !done && now - at <= INTENT_PENDING_MS;
            let models: Vec<Value> = i
                .get("models")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|e| e.is_object() || e.is_array())
                .cloned()
                .collect();
            let held = Value::Object(Map::from_iter([(
                "models".to_owned(),
                Value::Array(models),
            )]));
            if g.intent_pending {
                remember(&mut g.protection, &held);
            } else if done {
                if at > g.mutation_at {
                    g.mutation_at = at;
                }
                let adopted = service.is_some()
                    && service_at.is_some_and(|sa| sa <= now && sa > at + FENCE_MS);
                if !adopted {
                    remember(&mut g.protection, &held);
                }
            }
        }
        let (Some(service), Some(at)) = (service, service_at.filter(|a| *a <= now)) else {
            return g;
        };
        if g.mutations > 0
            || g.intent_pending
            || at <= g.mutation_at + FENCE_MS
            || g.last.as_ref().is_some_and(|(l, _)| at < *l)
        {
            remember(&mut g.protection, service);
            return g;
        }
        g.last = Some((at, service.clone()));
        if !truthy(service.get("stale").unwrap_or(&Value::Null)) && now - at <= STALE_MS {
            g.protection.clear();
            remember(&mut g.protection, service);
        }
        g
    }

    /// `baseUrl`.
    pub fn base_url(&self) -> Option<&str> {
        self.base_url.as_deref()
    }

    /// `isAt(address)`.
    pub fn is_at(&self, address: Option<&str>) -> bool {
        self.base_url
            .as_deref()
            .is_some_and(|b| same_address(address, Some(b)))
    }

    /// `managed()`: sticky once the model manager has said it manages the service.
    pub fn managed(&self) -> bool {
        self.observe().last.is_some()
    }

    /// `status()`: the last answer with `stale` and `lastError`, or null.
    pub fn status(&self) -> Value {
        let (_, now) = (self.source)();
        let g = self.observe();
        let Some((at, body)) = &g.last else {
            return Value::Null;
        };
        let mut items = body.as_object().cloned().unwrap_or_default();
        let stale = body.get("stale").is_some_and(truthy)
            || now - at > STALE_MS
            || g.mutations > 0
            || g.intent_pending;
        items.insert("stale".into(), Value::Bool(stale));
        if let Some(e) = g.last_error.as_ref().filter(|e| !e.is_empty()) {
            items.insert("lastError".into(), Value::String(e.clone()));
        }
        Value::Object(items)
    }

    /// `enabled()`: null (None) while unknown or stale.
    pub fn enabled(&self) -> Option<bool> {
        match self.status() {
            Value::Null => None,
            s if s.get("stale").is_some_and(truthy) => None,
            s => Some(s.get("enabled") == Some(&Value::Bool(true))),
        }
    }

    /// `protectionKnown()`.
    pub fn protection_known(&self) -> bool {
        self.status().get("stale").is_some_and(|s| !truthy(s))
    }

    /// `protectedNames()`: what a delete must refuse.
    pub fn protected_names(&self) -> BTreeSet<String> {
        let g = self.observe();
        let mut names = g.protection.clone();
        if let Some((_, body)) = &g.last {
            remember(&mut names, body);
        }
        names
    }

    /// `fileOf(model)`.
    pub fn file_of(&self, model: &str) -> Option<String> {
        let g = self.observe();
        let (_, body) = g.last.as_ref()?;
        ["models", "previous"]
            .iter()
            .filter_map(|k| body.get(*k).and_then(Value::as_array))
            .flatten()
            .find(|e| e.get("model").and_then(Value::as_str) == Some(model))
            .and_then(|e| {
                e.get("file")?
                    .as_str()
                    .filter(|f| !f.is_empty())
                    .map(str::to_owned)
            })
    }

    /// `serve()` before its PUT: protect what is held and asked for; the status is stale until `serve_done`.
    pub fn serve_begin(&self, models: &[Value]) {
        let mut g = self.observe();
        if let Some((_, body)) = g.last.clone() {
            remember(&mut g.protection, &body);
        }
        let asked = Value::Object(Map::from_iter([(
            "models".to_owned(),
            Value::Array(models.to_vec()),
        )]));
        remember(&mut g.protection, &asked);
        g.generation += 1;
        g.mutations += 1;
    }

    /// `serve()` after its PUT, whatever it answered. `accepted` is the body of an ok answer.
    pub fn serve_done(&self, accepted: Option<&Value>) {
        let (_, now) = (self.source)();
        let mut g = self.lock();
        g.mutations = g.mutations.saturating_sub(1);
        g.mutation_at = now;
        g.generation += 1;
        if let Some(body) = accepted.filter(|b| b.get("managed").is_some_and(truthy)) {
            remember(&mut g.protection, body);
            g.last = Some((now, body.clone()));
        }
    }

    /// `refresh({ direct: true })` before its GET: the generation it observed.
    pub fn direct_begin(&self) -> u64 {
        self.lock().generation
    }

    /// `refresh({ direct: true })` after its GET; the answer's body when there is one.
    pub fn direct_done(&self, observed: u64, reply: Direct) -> Option<Value> {
        let (_, now) = (self.source)();
        let mut g = self.lock();
        match reply {
            Direct::Reply { ok: true, body, .. }
                if body.get("managed") == Some(&Value::Bool(true)) =>
            {
                if observed == g.generation && g.mutations == 0 {
                    g.last = Some((now, body.clone()));
                    g.last_error = None;
                    g.protection.clear();
                }
                remember(&mut g.protection, &body);
            }
            Direct::Reply {
                status: Some(404), ..
            } if g.last.is_none() => {
                g.last_error = Some("notManaged".into());
            }
            Direct::Reply { status, .. } => {
                g.last_error = Some(match status {
                    Some(s) => format!("HTTP {s}"),
                    None => "HTTP error".into(),
                });
            }
            Direct::Error(m) => g.last_error = Some(js_json::wtf16::slice(&m, 200)),
        }
        g.last.as_ref().map(|(_, b)| b.clone())
    }
}
