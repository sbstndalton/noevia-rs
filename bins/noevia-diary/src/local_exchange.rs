//! `POST /api/local-exchange` in this process, in main mode, behind the parent switch
//! DIARY_RUST_LOCAL_EXCHANGE=on (unset: the child answers every local exchange, unchanged).
//!
//! A local exchange (app.py `local_exchange`) is one exchange over the Markdown files the request
//! carries: an in-memory corpus (`MemoryBackend`) and an empty in-memory index. It never reads or
//! writes the tenant's stored corpus; the reply is the exchange's result plus `files`, the
//! in-memory files the save changed. The exchange is `diary_answer::exchange::Exchange::run`, as
//! for exchange.rs; this module is the route around it: the request body and its refusals, the
//! in-memory corpus (the context's day text and memory text, the save and its seed files), the
//! local reference (`reference_text`), and the reply (JSON, or the event stream).
//!
//! Served here only for a writer tenant of this process (DIARY_RUST_WRITES) that is not being
//! deleted, with the request's credentials holding (front.rs), the embedding owner here and this
//! process's own reading of the configuration (`exchange::Setup`). Anything this side does not
//! reproduce is declined (`None`) BEFORE any effect (the first effect is a model call), and the
//! child answers it: a body that is not a JSON object under a JSON media type (FastAPI's 422), a
//! `history` that is not a list, an entry time or day in a form this side does not parse as
//! Python's `fromisoformat` does, a base layout this side does not serve, a month template that
//! cannot be listed, a document or seed path the in-memory backend would refuse, a text beyond
//! the Python lower-casing tables' size cap, and DIARY_CORPUS_WRITE_IMPL other than `rust`. A
//! request without valid credentials is never read here: the child answers its 401.
//!
//! Named differences:
//! - No session is registered: Python registers a throw-away session (and so may evict another
//!   conversation's least recently used session when 256 are held) and removes it again; a
//!   tenant with an upper-case id leaves it behind there. Here the turns live in the request.
//! - A tenant deleted meanwhile (Python's 410 from `_session`) is declined to the child before
//!   the exchange starts; one deleted during the exchange is not noticed (nothing of the tenant
//!   is read or written).
//! - The served chat model is resolved once per exchange, before the context build (Python
//!   resolves at the model call, with a fresh client per local exchange).
//! - Stream frames are JSON-equal to Python's, not byte-equal, and `files` is written in sorted
//!   key order (Python: the request's order, new files last).
//! - Python's `contextUnavailable` reply (the temporal helper process unavailable) has no
//!   counterpart: temporal focus runs in this process.
//! - A failure notice as the content of a successful completion ("Couldn't reach the local
//!   model…", `diary_core::llm::is_failure_notice`) is no answer: the empty-answer refusal,
//!   nothing saved, no `files`. Python would save it as the companion's reply.
//! - A failure Python leaves unhandled (a model error that is no deadline, length cap or empty
//!   answer) is the same plain 500 here, without a traceback in the log.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::Response;
use chrono::{DateTime, FixedOffset, NaiveDate};
use diary_answer::embedder::HttpEmbedder;
use diary_answer::exchange::{Exchange, ExchangeError};
use diary_answer::model::Client;
use diary_answer::search::{IndexSearch, Shared};
use diary_core::assembler::{Assembler, Store, StoreError};
use diary_core::llm::LlmError;
use diary_core::pipeline::{Failed, Journal as ExchangeJournal, Pipeline};
use diary_core::pyconv;
use diary_core::streaming::{self, Failure};
use diary_corpus_write as cw;
use diary_retrieval::index::{Options, Retriever};
use serde::de::{Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::corpus::{self, Layout, Listing};
use crate::exchange::{self, EntryTarget, Setup};
use crate::managed::{self, Entry};
use crate::server::App;
use crate::workspace;

/// The switch.
pub const SWITCH: &str = "DIARY_RUST_LOCAL_EXCHANGE";
/// workspace_files.py `MAX_FILE`, `MAX_TOTAL`, `MAX_FILES`.
const MAX_FILE: usize = 512 * 1024;
const MAX_TOTAL: usize = 12 * 1024 * 1024;
const MAX_FILES: usize = 500;
const MESSAGE_CHARS: usize = 32000;
const HISTORY: usize = 16;
const TOO_MANY_FILES: &str = "Choose a diary folder with at most 500 Markdown files";
const FILE_TOO_LARGE: &str = "Markdown file exceeds 512 KiB";
const TOTAL_TOO_LARGE: &str = "Local diary exceeds 12 MiB; choose a smaller folder";
const MESSAGE_REQUIRED: &str = "message required (maximum 32000 characters)";
/// `memory_text`'s folders ("" is the root), root file names and bounds; `reference_text`'s.
const MEMORY_FOLDERS: [&str; 6] = ["", "AI Memory", "memory", "Memory", "context", "Context"];
const ROOT_FILES: [&str; 3] = ["memory.md", "context.md", "instructions.md"];
const LISTED: usize = 40;
const REFERENCE_FILES: usize = 8;
const PER_FILE_CHARS: i64 = 4000;
const TOTAL_CHARS: i64 = 16000;
/// `CorpusStore._scaffold`'s seed folders after the entries folder, and the texts.
const ENTRIES_SEED: &str = "Diary entries are saved in the configured daily or monthly layout.\n";
const SEEDS: [(&str, &str); 2] = [
    (
        "AI Memory",
        "Keep durable diary memory and context as Markdown files here.\n",
    ),
    (
        "Raw Sources",
        "Keep original reference material for your diary here.\n",
    ),
];

// ------------------------------------------------------------------------------- request

/// `body["files"]` as Python's dict holds it: the keys in the order sent, a repeated key keeping
/// its first place and its last value.
enum FilesField {
    Absent,
    Object(Vec<(String, Value)>),
    /// Anything that is no JSON object.
    Other,
}

impl<'de> Deserialize<'de> for FilesField {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = FilesField;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_bool<E>(self, _: bool) -> Result<FilesField, E> {
                Ok(FilesField::Other)
            }
            fn visit_i64<E>(self, _: i64) -> Result<FilesField, E> {
                Ok(FilesField::Other)
            }
            fn visit_u64<E>(self, _: u64) -> Result<FilesField, E> {
                Ok(FilesField::Other)
            }
            fn visit_f64<E>(self, _: f64) -> Result<FilesField, E> {
                Ok(FilesField::Other)
            }
            fn visit_str<E>(self, _: &str) -> Result<FilesField, E> {
                Ok(FilesField::Other)
            }
            fn visit_unit<E>(self) -> Result<FilesField, E> {
                Ok(FilesField::Other)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<FilesField, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(FilesField::Other)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<FilesField, A::Error> {
                let mut entries: Vec<(String, Value)> = Vec::new();
                let mut at: HashMap<String, usize> = HashMap::new();
                while let Some(key) = map.next_key::<String>()? {
                    let value = map.next_value::<Value>()?;
                    match at.get(&key).and_then(|&i| entries.get_mut(i)) {
                        Some(slot) => slot.1 = value,
                        None => {
                            at.insert(key.clone(), entries.len());
                            entries.push((key, value));
                        }
                    }
                }
                Ok(FilesField::Object(entries))
            }
        }
        d.deserialize_any(V)
    }
}

/// The request body: a JSON object (anything else is FastAPI's 422, the child's), `files` apart.
struct RequestBody {
    fields: Map<String, Value>,
    files: FilesField,
}

impl<'de> Deserialize<'de> for RequestBody {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = RequestBody;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<RequestBody, A::Error> {
                let mut body = RequestBody {
                    fields: Map::new(),
                    files: FilesField::Absent,
                };
                while let Some(key) = map.next_key::<String>()? {
                    if key == "files" {
                        body.files = map.next_value::<FilesField>()?;
                    } else {
                        body.fields.insert(key, map.next_value::<Value>()?);
                    }
                }
                Ok(body)
            }
        }
        d.deserialize_map(V)
    }
}

/// What the route answers before `work()`, or the exchange to run.
pub enum Parsed {
    /// A refusal Python raises before the exchange (400, 413).
    Reply(Response<Body>),
    Run(Box<Request>),
}

/// One local exchange, read and checked as `local_exchange` does before `work()`.
pub struct Request {
    /// `MemoryBackend.files`, in the request's order.
    files: Vec<(String, String)>,
    message: String,
    now: DateTime<FixedOffset>,
    day: NaiveDate,
    /// The session's turns: `_replayable_history` of the request's `history`.
    turns: Vec<Value>,
    /// `optional_reference(body)`.
    extra: String,
    stream: bool,
}

/// `MemoryBackend(files)`: Err is the status and detail of the HTTPException it raises.
fn memory_backend(files: FilesField) -> Result<Vec<(String, String)>, (u16, String)> {
    let FilesField::Object(entries) = files else {
        return Err((413, TOO_MANY_FILES.to_string()));
    };
    if entries.len() > MAX_FILES {
        return Err((413, TOO_MANY_FILES.to_string()));
    }
    let mut total = 0usize;
    let mut out = Vec::with_capacity(entries.len());
    for (path, text) in entries {
        if let Err(message) = workspace::safe_path(&path, false) {
            return Err((400, message.to_string()));
        }
        let Value::String(text) = text else {
            return Err((413, FILE_TOO_LARGE.to_string()));
        };
        if text.len() > MAX_FILE {
            return Err((413, FILE_TOO_LARGE.to_string()));
        }
        total = total.saturating_add(text.len());
        out.push((path, text));
    }
    if total > MAX_TOTAL {
        return Err((413, TOTAL_TOO_LARGE.to_string()));
    }
    Ok(out)
}

/// The request as `local_exchange` reads it, in its order of checks; None: the child's to answer.
/// `tenant`: is `X-Cowork-User-ID` a UUID (the check that follows the credentials)?
pub fn parse(bytes: &[u8], tenant: bool) -> Option<Parsed> {
    let body: RequestBody = serde_json::from_slice(bytes).ok()?;
    if !tenant {
        return Some(Parsed::Reply(exchange::detail(400, "invalid tenant")));
    }
    let files = match memory_backend(body.files) {
        Ok(files) => files,
        Err((status, message)) => {
            return Some(Parsed::Reply(exchange::detail(status, &message)));
        }
    };
    let body = body.fields;
    let message = match body.get("message") {
        Some(Value::String(m))
            if !crate::py::strip(m).is_empty() && m.chars().count() <= MESSAGE_CHARS =>
        {
            m.clone()
        }
        _ => return Some(Parsed::Reply(exchange::detail(400, MESSAGE_REQUIRED))),
    };
    let (now, day) = match exchange::entry_target(&body)? {
        EntryTarget::At(now, day) => (now, day),
        EntryTarget::Invalid => {
            return Some(Parsed::Reply(exchange::detail(
                400,
                exchange::INVALID_ENTRY,
            )))
        }
    };
    // `body.get("history", [])[-16:]`: anything but a list (a null, a string, a number) is the
    // child's.
    let history: &[Value] = match body.get("history") {
        None => &[],
        Some(Value::Array(a)) => a,
        Some(_) => return None,
    };
    let recent: Vec<Value> = history
        .get(history.len().saturating_sub(HISTORY)..)
        .unwrap_or_default()
        .iter()
        .filter_map(|m| {
            let m = m.as_object()?;
            let content = m.get("content")?.as_str()?;
            Some(json!({
                "role": m.get("role").cloned().unwrap_or(Value::Null),
                "content": pyconv::slice(content, None, Some(32000)),
            }))
        })
        .collect();
    Some(Parsed::Run(Box::new(Request {
        files,
        message,
        now,
        day,
        turns: exchange::replayable_history(&recent),
        extra: exchange::optional_reference(&body),
        stream: body.get("stream") == Some(&Value::Bool(true)),
    })))
}

// ------------------------------------------------------------------------------- the corpus

/// `MemoryBackend`: the files of one request, in dict order.
struct Files(Vec<(String, String)>);

impl Files {
    fn get(&self, path: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(p, _)| p == path)
            .map(|(_, t)| t.as_str())
    }

    /// `files[path] = text`: an existing key keeps its place.
    fn put(&mut self, path: &str, text: String) {
        match self.0.iter_mut().find(|(p, _)| p == path) {
            Some(slot) => slot.1 = text,
            None => self.0.push((path.to_owned(), text)),
        }
    }
}

impl Listing for Files {
    /// `MemoryBackend.list_dir`: the direct children in dict order (no sorting), a repeated name
    /// keeping its first place and its last value.
    fn list_dir(&self, path: &str) -> Result<Vec<Entry>, managed::Error> {
        let trimmed = path.trim_matches('/');
        let prefix = if trimmed.is_empty() {
            String::new()
        } else {
            format!("{trimmed}/")
        };
        let mut entries: Vec<Entry> = Vec::new();
        let mut at: HashMap<String, usize> = HashMap::new();
        for (key, _) in &self.0 {
            let Some(rest) = key.strip_prefix(&prefix) else {
                continue;
            };
            let name = rest.split('/').next().unwrap_or("").to_owned();
            let entry = Entry {
                path: format!("{prefix}{name}"),
                is_dir: rest.contains('/'),
                name,
            };
            match at.get(&entry.name).and_then(|&i| entries.get_mut(i)) {
                Some(slot) => *slot = entry,
                None => {
                    at.insert(entry.name.clone(), entries.len());
                    entries.push(entry);
                }
            }
        }
        Ok(entries)
    }
}

/// Python `str.lower()` (its own Unicode tables); None beyond the tables' size cap.
fn lower(s: &str) -> Option<String> {
    diary_entity_focus::python_lower(s).ok()
}

/// `reference_text(files, query)`: the files that hold the most of the query's words first (a
/// stable order), the first eight, bounded.
fn reference_text(files: &[(String, String)], query: &str) -> Option<String> {
    // re.findall(r'\w{3,}', query.lower()): every maximal run of word characters of three or more.
    let lowered = lower(query)?;
    let mut words: Vec<&str> = lowered
        .split(|c: char| !(c == '_' || diary_entity_focus::python_is_alnum(c)))
        .filter(|w| w.chars().count() >= 3)
        .collect();
    words.sort_unstable();
    words.dedup();
    let mut scored: Vec<(usize, &(String, String))> = Vec::with_capacity(files.len());
    for file in files {
        let score = if words.is_empty() {
            0
        } else {
            let text = lower(&file.1)?;
            words.iter().filter(|w| text.contains(**w)).count()
        };
        scored.push((score, file));
    }
    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    let joined = scored
        .iter()
        .take(REFERENCE_FILES)
        .map(|(_, (path, text))| {
            format!(
                "--- {path} ---\n{}",
                pyconv::slice(text, None, Some(PER_FILE_CHARS))
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    Some(pyconv::slice(&joined, None, Some(TOTAL_CHARS)))
}

/// `workspace_files.memory_text(store)` over the in-memory files (remote root ""). None: a name
/// beyond the lower-casing tables' size cap (never, for a path of at most 500 characters).
fn memory_text(files: &Files) -> Option<String> {
    let mut texts: Vec<(String, String)> = Vec::new();
    'folders: for folder in MEMORY_FOLDERS {
        // file_list: the listing, then its name filter (it holds at most MAX_FILES entries).
        let entries = files.list_dir(folder).unwrap_or_default();
        let mut listed: Vec<Entry> = Vec::new();
        for item in entries {
            if item.name.is_empty() || item.name.starts_with('.') {
                continue;
            }
            if item.is_dir || lower(&item.name)?.ends_with(".md") {
                listed.push(item);
            }
        }
        for entry in listed.into_iter().take(LISTED) {
            if entry.is_dir {
                continue;
            }
            if folder.is_empty() && !ROOT_FILES.contains(&lower(&entry.name)?.as_str()) {
                continue;
            }
            // file_read: an unsafe path raises, and Python's outer handler ends the whole scan.
            if workspace::safe_path(&entry.path, false).is_err() {
                break 'folders;
            }
            if let Some(content) = files.get(&entry.path).filter(|c| !c.is_empty()) {
                let kept = pyconv::slice(content, None, Some(PER_FILE_CHARS));
                match texts.iter_mut().find(|(p, _)| *p == entry.path) {
                    Some(slot) => slot.1 = kept,
                    None => texts.push((entry.path.clone(), kept)),
                }
            }
            if texts.len() >= REFERENCE_FILES {
                break 'folders;
            }
        }
    }
    reference_text(&texts, "")
}

/// The request's corpus, shared by the context (reads) and the save (the only writer).
struct Corpus {
    files: Mutex<Files>,
    layout: Layout,
    /// `memory_text` of the files as sent (the context is built before the save).
    memory: String,
}

impl Corpus {
    fn files(&self) -> std::sync::MutexGuard<'_, Files> {
        self.files.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Store for Corpus {
    fn day_text(&self, day: NaiveDate, max_chars: i64) -> Result<String, StoreError> {
        let files = self.files();
        Ok(files
            .get(&corpus::document_path(&self.layout, day))
            .filter(|t| !t.is_empty())
            .map(|t| corpus::render_day_text(t, day, max_chars, false))
            .unwrap_or_default())
    }

    fn standing_sections_text(&self, _max_chars: i64) -> Result<String, StoreError> {
        // `corpus.index_enabled` is forced off for a local exchange.
        Ok(String::new())
    }

    fn memory_text(&self) -> String {
        self.memory.clone()
    }
}

/// `CorpusStore.log_exchange` over the in-memory backend and a fresh in-memory journal: the
/// append, and the seed files when the request's files held no month.
struct MemoryJournal<'a> {
    corpus: &'a Corpus,
    scaffold: bool,
    /// The entry's local time (the saved subsection's header).
    now: chrono::NaiveTime,
}

impl ExchangeJournal for MemoryJournal<'_> {
    fn log_exchange(
        &mut self,
        day: &str,
        sub_header: &str,
        me_text: &str,
        claude_text: &str,
    ) -> Result<String, (bool, String)> {
        let Ok(day) = NaiveDate::parse_from_str(day, "%Y-%m-%d") else {
            return Err((false, format!("invalid day {day:?}")));
        };
        let l = &self.corpus.layout;
        let xid = crate::write::uuid4().map_err(|e| (false, e.into_message()))?;
        let rendered = cw::render_subsection_header(self.now, sub_header);
        // The header TEXT is stored (no "### " prefix): the appender adds the prefix.
        let header = rendered.strip_prefix("### ").unwrap_or(&rendered);
        let body = cw::render_exchange(me_text, claude_text, &xid);
        let document = corpus::document_path(l, day);
        let mut files = self.corpus.files();
        if !files
            .get(&document)
            .is_some_and(|t| cw::has_marker(t, &xid))
        {
            // A transform that fails leaves the journal row pending: NativeWriteUnavailable.
            let text = cw::append_to_month_text(files.get(&document), day, header, &body)
                .ok_or_else(|| (true, crate::writes::PENDING_NATIVE.to_string()))?;
            files.put(&document, text);
        }
        if self.scaffold {
            // `_scaffold`: create-only seed files, inside the same journal row.
            for (path, seed) in seed_paths(l) {
                if files.get(&path).is_none() {
                    files.put(&path, seed.to_owned());
                }
            }
        }
        Ok(xid)
    }

    fn index_enabled(&self) -> bool {
        false
    }

    fn standing_sections_text(&mut self, _max_chars: i64) -> Result<String, Failed> {
        Ok(String::new())
    }

    fn update_standing_sections(
        &mut self,
        _open_questions: &Value,
        _timeline: &Value,
        _today: &str,
    ) -> Result<Option<String>, Failed> {
        Ok(None)
    }
}

/// The seed files' paths and texts, in `_scaffold`'s order.
fn seed_paths(l: &Layout) -> Vec<(String, &'static str)> {
    std::iter::once((l.entries_prefix.as_str(), ENTRIES_SEED))
        .chain(SEEDS)
        .map(|(folder, seed)| (corpus::join(&[folder, "README.md"]), seed))
        .collect()
}

// ------------------------------------------------------------------------------- replies

/// The JSON replies of a failed local exchange (`local_exchange`'s except clauses): 503 with a
/// reason the caller can act on, nothing saved.
fn model_failed(text: &str, reason: &str) -> Response<Body> {
    let body = json!({"error": text, "detail": text, "code": "modelFailed", "reason": reason,
                      "saved": false});
    exchange::json_response(503, serde_json::to_vec(&body).unwrap_or_default())
}

fn failure_response(e: &ExchangeError) -> Response<Body> {
    match e {
        ExchangeError::NativeWriteUnavailable => {
            let body =
                json!({"error": "diary write transform unavailable", "code": "writeUnavailable"});
            exchange::json_response(503, serde_json::to_vec(&body).unwrap_or_default())
        }
        ExchangeError::Timeout {
            nothing_saved: true,
            ..
        } => model_failed(streaming::MODEL_TIMEOUT_TEXT, "chat_timeout"),
        ExchangeError::Model(LlmError::LengthCap) => {
            model_failed(diary_core::llm::LENGTH_CAP_TEXT, "length_cap")
        }
        ExchangeError::Model(LlmError::EmptyAnswer) => {
            model_failed(diary_core::llm::EMPTY_ANSWER_TEXT, "empty_answer")
        }
        // Python leaves these unhandled.
        ExchangeError::Timeout { .. } | ExchangeError::Model(_) | ExchangeError::Context(_) => {
            crate::server::internal_error()
        }
    }
}

/// How one local exchange ended.
enum Outcome {
    /// The result, `files` included.
    Done(Map<String, Value>),
    /// The save failed (`decision == "error"`): HTTPException(503, reason).
    NotSaved(String),
    Failed(ExchangeError),
}

// ------------------------------------------------------------------------------- the exchange

/// Everything one local exchange needs, checked before any effect.
struct Run {
    setup: Arc<Setup>,
    embedder: Arc<HttpEmbedder>,
    main: Client,
    aux: Client,
    corpus: Corpus,
    /// `MemoryBackend.original`.
    original: Vec<(String, String)>,
    scaffold: bool,
    /// `reference_text(backend.files, message)`.
    reference: String,
    message: String,
    now: DateTime<FixedOffset>,
    day: NaiveDate,
    turns: Vec<Value>,
    extra: String,
}

/// What `prepare` works out of the request without any effect.
struct Prepared {
    corpus: Corpus,
    original: Vec<(String, String)>,
    scaffold: bool,
    reference: String,
}

/// The in-memory state `work()` builds (`AppState(cfg, backend=backend)` with the corpus root,
/// the monthly prefix and INDEX.md forced off) and what the save will decide, or None.
fn prepare(app: &App, request: &Request) -> Option<Prepared> {
    let mut base = app.corpus.clone();
    base.monthly_prefix = Value::String(String::new());
    base.index_enabled = Value::Bool(false);
    let layout = corpus::layout(&base, &managed::Settings::new())?;
    // MemoryBackend.put refuses an unsafe path; the save would then stay pending.
    workspace::safe_path(&corpus::document_path(&layout, request.day), false).ok()?;
    for (path, _) in seed_paths(&layout) {
        workspace::safe_path(&path, false).ok()?;
    }
    let files = Files(request.files.clone());
    // `not journal.has_exchange() and not list_months()`: the journal is new, and nothing writes
    // the files before the save.
    let scaffold = corpus::list_months(&files, &layout).ok()?.is_empty();
    let reference = reference_text(&files.0, &request.message)?;
    let memory = memory_text(&files)?;
    Some(Prepared {
        corpus: Corpus {
            files: Mutex::new(files),
            layout,
            memory,
        },
        original: request.files.clone(),
        scaffold,
        reference,
    })
}

/// One local exchange, the request already parsed. None: declined before any effect.
pub async fn serve(app: Arc<App>, setup: Arc<Setup>, request: Request) -> Option<Response<Body>> {
    if app.corpus_write_impl != "rust" {
        return None;
    }
    let embedder = app.save_embedder.get()?.clone();
    let (prepared, request) = {
        let app = app.clone();
        tokio::task::spawn_blocking(move || prepare(&app, &request).map(|p| (p, request)))
            .await
            .ok()??
    };
    let main_model = exchange::served(&app, false).await;
    let aux_model = exchange::served(&app, true).await;
    let main = exchange::client(&app, &setup, false, main_model)?;
    let aux = exchange::client(&app, &setup, true, aux_model)?;
    let stream = request.stream;
    let run = Run {
        setup,
        embedder,
        main,
        aux,
        corpus: prepared.corpus,
        original: prepared.original,
        scaffold: prepared.scaffold,
        reference: prepared.reference,
        message: request.message,
        now: request.now,
        day: request.day,
        turns: request.turns,
        extra: request.extra,
    };
    if stream {
        Some(exchange::stream_of(move |worker, emit| {
            match run.exchange(worker, Some(emit)) {
                Outcome::Done(r) => vec![streaming::result_event(&r), streaming::done_event()],
                // An HTTPException inside the stream is its generic error event.
                Outcome::NotSaved(_) => vec![streaming::error_event(Failure::Other)],
                Outcome::Failed(e) => vec![exchange::failure_event(&e)],
            }
        }))
    } else {
        let handle = tokio::runtime::Handle::current();
        let out = tokio::task::spawn_blocking(move || match run.exchange(&handle, None) {
            Outcome::Done(r) => exchange::json_response(
                200,
                serde_json::to_vec(&Value::Object(r)).unwrap_or_default(),
            ),
            Outcome::NotSaved(reason) => exchange::detail(503, &reason),
            Outcome::Failed(e) => failure_response(&e),
        })
        .await;
        Some(out.unwrap_or_else(|_| crate::server::internal_error()))
    }
}

impl Run {
    /// `work()`: `_run_exchange` over the in-memory state, on a blocking thread (the index is a
    /// SQLite connection; the model calls are driven through the runtime handle).
    fn exchange(
        &self,
        handle: &tokio::runtime::Handle,
        emit: Option<&mut (dyn FnMut(Value) + Send)>,
    ) -> Outcome {
        let failed = |why: &str| Outcome::Failed(ExchangeError::Model(LlmError::Llm(why.into())));
        // `retrieval.db_path` ":memory:": an index of this exchange alone, never filled.
        let Ok(retriever) = Retriever::open(
            Path::new(":memory:"),
            Shared(self.embedder.clone()),
            diary_retrieval::NoGuard,
            Options::default(),
        ) else {
            return failed("index unavailable");
        };
        let search = IndexSearch {
            retriever: Mutex::new(retriever),
        };
        let Some(system_prompt) = self.setup.system_prompt.text() else {
            return failed("system prompt unreadable");
        };
        let assembler = Assembler {
            store: &self.corpus,
            search: Some(&search),
            cfg: &self.setup.settings.cfg,
            system_prompt,
            local_reference: self.reference.clone(),
        };
        let pipeline = Pipeline {
            templates: self.setup.templates.clone(),
        };
        let exchange = Exchange {
            assembler: &assembler,
            main: &self.main,
            aux: &self.aux,
            pipeline: &pipeline,
            max_answer_tokens: self.setup.settings.max_answer_tokens,
        };
        let mut journal = MemoryJournal {
            corpus: &self.corpus,
            scaffold: self.scaffold,
            now: self.now.time(),
        };
        let mut turns = self.turns.clone();
        let result = handle.block_on(exchange.run(
            &mut journal,
            &self.message,
            &mut turns,
            self.day,
            &self.extra,
            emit,
            None,
        ));
        let mut result = match result {
            Ok(r) => r,
            Err(e) => return Outcome::Failed(e),
        };
        if result.get("decision").and_then(Value::as_str) == Some("error") {
            let reason = result.get("reason").and_then(Value::as_str);
            return Outcome::NotSaved(reason.unwrap_or_default().to_owned());
        }
        // `{p: t for p, t in backend.files.items() if backend.original.get(p) != t}`.
        let changed: Map<String, Value> = self
            .corpus
            .files()
            .0
            .iter()
            .filter(|(path, text)| {
                self.original
                    .iter()
                    .find(|(p, _)| p == path)
                    .is_none_or(|(_, t)| t != text)
            })
            .map(|(path, text)| (path.clone(), Value::String(text.clone())))
            .collect();
        result.insert("files".into(), Value::Object(changed));
        Outcome::Done(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(p, t)| ((*p).to_owned(), (*t).to_owned()))
            .collect()
    }

    #[test]
    fn files_keep_the_order_sent_and_the_last_value() {
        let body: RequestBody = serde_json::from_str(
            r#"{"message": "m", "files": {"b.md": "1", "a.md": "2", "b.md": "3"}, "files2": 1}"#,
        )
        .unwrap_or_else(|_| RequestBody {
            fields: Map::new(),
            files: FilesField::Absent,
        });
        let entries = match body.files {
            FilesField::Object(entries) => entries,
            _ => Vec::new(),
        };
        assert_eq!(
            entries,
            vec![
                ("b.md".to_owned(), json!("3")),
                ("a.md".to_owned(), json!("2"))
            ]
        );
        assert!(body.fields.contains_key("files2"));
        // A body that is no object is not read here.
        assert!(parse(b"[1]", true).is_none());
        assert!(parse(b"{\"files\": {}", true).is_none());
    }

    #[test]
    fn listing_is_the_memory_backends() {
        let f = Files(files(&[
            ("Entries/2026/January/January 2, 2026.md", "x"),
            ("memory.md", "m"),
            ("Entries/README.md", "r"),
            ("AI Memory/notes.md", "n"),
        ]));
        let root: Vec<(String, bool)> = f
            .list_dir("")
            .unwrap_or_default()
            .into_iter()
            .map(|e| (e.name, e.is_dir))
            .collect();
        assert_eq!(
            root,
            vec![
                ("Entries".to_owned(), true),
                ("memory.md".to_owned(), false),
                ("AI Memory".to_owned(), true)
            ]
        );
        let entries = f.list_dir("Entries/").unwrap_or_default();
        assert_eq!(entries.len(), 2);
        assert!(entries
            .first()
            .is_some_and(|e| e.path == "Entries/2026" && e.is_dir));
    }

    #[test]
    fn reference_orders_by_the_words_found() {
        let f = files(&[
            ("a.md", "nothing here"),
            ("b.md", "The CANAL and the kite"),
            ("c.md", "a canal"),
        ]);
        let text = reference_text(&f, "Canal kite, by the_way").unwrap_or_default();
        assert_eq!(
            text,
            "--- b.md ---\nThe CANAL and the kite\n\n--- c.md ---\na canal\n\n--- a.md ---\nnothing here"
        );
        // No word of three characters: the order sent.
        let text = reference_text(&f, "a b").unwrap_or_default();
        assert!(text.starts_with("--- a.md ---"));
    }
}
