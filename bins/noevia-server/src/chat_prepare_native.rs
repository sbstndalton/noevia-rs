//! Native chat turn preparation (`NOEVIA_RUST_CHAT_PREPARE=1`, port worker 6): prepares covered
//! `POST /api/chat` turns directly in the Rust front and hands the resulting `Prepared` frame and
//! pre-handoff NDJSON events straight to [`crate::chat_native::serve_prepared`] without calling
//! Node's `/internal/chat/turn`.
//!
//! Strict opt-in, default OFF:
//! - unset, `""`, or `"0"` => OFF (100% unchanged Node hand-off);
//! - `"1"` => ON (requires `NOEVIA_CHAT_EXECUTOR` to be `native` or `native:<account id>,...`;
//!   refuses startup if `NOEVIA_CHAT_EXECUTOR` is `node`);
//! - any other value => refuses startup without echoing the value.
//!
//! Fail-closed scope boundary:
//! - Covers local default-provider turns (`DEFAULT_PROVIDER_ID`, no bearer key), and (port-18) the
//!   Compact action (`compactOnly: true` on a chat id, no knowledge files), when `spaceId` does not start with `diary`, no external/ChatGPT/machine provider is
//!   active, `routingModes`/`stepSupervision`/`toolGate` are off, `systemOneRouting` is off (or
//!   unavailable), no `brainContext` block is owed on a framed chat, no attached images or
//!   instruction skills exist on the project, no write/once-only tools are offered (write tools
//!   defer to Core so chat-wide grant checks and rs#566 held-approval turn fences remain on Core),
//!   and the tool list is not narrowed (`more_tools`).
//! - Handles free-chat turns (Automatic & Manual, including Manual-default via engine `/v1/models`
//!   adoption and confirmed `chatFrame`), project turns (no files, readable text files via native
//!   `filesContext`, `sharedContext` Code tasks, `Context: High` long-profile pick, and free-chat
//!   attachments context projects), pre-stream JSON refusals (404 missing project, 400 missing
//!   auto roles / no model, 409 stale roles / non-chat model), and `CODE_ROUTE_NOTE`.
//! - Any uncovered feature or unreadable required store returns [`Outcome::Defer`] so `chat_turn`
//!   falls back cleanly to Core's `/internal/chat/turn`.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Response, StatusCode};
use chat_prepare::offer::{self, OfferInput, ToolTurn};
use chat_prepare::retrieval::{self, Answer as RetrievalAnswer, Loaded};
use chat_prepare::roles::{
    chat_model_fallback_why, creative_move_is_free, fall_back_stale_roles, fallbacks_note,
    fallbacks_note_with_chat, is_chat_generation_model, missing_roles, model_text,
    stale_roles_error, Fallback, Role,
};
use chat_prepare::shadow::{ShadowRetrieval, CODE_ROUTE_NOTE};
use chat_prepare::toolboxes::{Toolbox, Writes};
use chat_prepare::tools_mode::{is_public_tool_name, PRIVATE_CORE_TOOLS};
use chat_prepare::{account, effort, frame, history, memory, prepare, router, sampling, sources};
use chat_prepare::{PartKind, ProjectTurn, Turn};
use js_json::{wtf16, JValue};
use project_retrieval::context::{self as ret_ctx, FileIn};
use server_auth::Identity;
use server_features::Feature;
use sha2::{Digest, Sha256};

use crate::chat_model::{self, Choice};
use crate::{reply, App};

/// Environment switch for native chat turn preparation (strict opt-in, default OFF).
pub const SWITCH: &str = "NOEVIA_RUST_CHAT_PREPARE";
/// `NOEVIA_RUST_CHAT_PREPARE_IMAGES`: native prepare searches a multimodal project's images itself.
pub const IMAGES_SWITCH: &str = "NOEVIA_RUST_CHAT_PREPARE_IMAGES";
/// Secret-free static startup log emitted once when native chat prepare is enabled.
pub const STARTUP_LOG: &str = "chat prepare: native (NOEVIA_RUST_CHAT_PREPARE=1)";

/// Core `index.cjs` `HISTORY_CAP`.
const HISTORY_CAP: usize = 1000;
/// Core `chat.cjs` `createChatHandler` default `streamIdleMs`.
const STREAM_IDLE_MS: f64 = 120_000.0;
/// Core `rust-chat-native.cjs` `PREPARED_VERSION`.
const PREPARED_VERSION: f64 = 1.0;
/// Core `llamacpp-manager.cjs` `load()` launch/readiness bounds.
const LOAD_START_TIMEOUT: Duration = Duration::from_secs(120);
const LOAD_READY_TIMEOUT: Duration = Duration::from_secs(120);
const LOAD_POLL_INTERVAL: Duration = Duration::from_millis(200);
/// Core `llamacpp-manager.cjs` `health()` `/props` request timeout and concurrency bound.
const PROPS_TIMEOUT: Duration = Duration::from_secs(8);
const PROPS_CONCURRENCY: usize = 4;
/// Bound on the in-process unsupported-tools model set (CRIT bounded state).
const MAX_UNSUPPORTED_MODELS: usize = 256;

/// Strict parser for [`SWITCH`]: unset, empty or `0` is off; `1` is on; anything else refuses
/// startup without echoing the invalid value.
pub fn parse_switch(raw: Option<&str>) -> Result<bool, String> {
    match raw.map(str::trim) {
        None | Some("") | Some("0") => Ok(false),
        Some("1") => Ok(true),
        Some(_) => Err(format!("{SWITCH} must be unset, 0 or 1")),
    }
}

/// Strict parser for [`IMAGES_SWITCH`]: unset, empty or `0` is off; `1` is on; anything else refuses
/// startup without echoing the invalid value.
pub fn parse_images_switch(raw: Option<&str>) -> Result<bool, String> {
    match raw.map(str::trim) {
        None | Some("") | Some("0") => Ok(false),
        Some("1") => Ok(true),
        Some(_) => Err(format!("{IMAGES_SWITCH} must be unset, 0 or 1")),
    }
}

/// port-22: whether a multimodal project's image search is proven empty for this turn
/// (core's `searchProjectWithImages` finding no image). One search per turn: the answer is kept for
/// the files step and the images step. An unset probe proves nothing, so every project that may
/// have a RAG index stays core's (the switch off).
pub struct ImageProbe<'a> {
    search: Option<&'a dyn Fn(&str) -> bool>,
    proven: std::cell::Cell<Option<bool>>,
}

impl<'a> ImageProbe<'a> {
    /// No search: the answer is always "not proven".
    pub fn off() -> ImageProbe<'static> {
        ImageProbe {
            search: None,
            proven: std::cell::Cell::new(None),
        }
    }
    /// `search(project id)` is `true` only when the project's image hits are certainly none.
    pub fn new(search: &'a dyn Fn(&str) -> bool) -> ImageProbe<'a> {
        ImageProbe {
            search: Some(search),
            proven: std::cell::Cell::new(None),
        }
    }
    fn no_images(&self, project_id: &str) -> bool {
        if let Some(done) = self.proven.get() {
            return done;
        }
        let done = self.search.is_some_and(|f| f(project_id));
        self.proven.set(Some(done));
        done
    }
    /// Whether a search ran and found no image.
    pub fn proven(&self) -> bool {
        self.proven.get() == Some(true)
    }
}

/// What [`try_serve`] decided.
pub enum Outcome {
    /// Answered natively (200 NDJSON stream or 400/404/409 JSON refusal).
    Response(Response<Body>),
    /// Uncovered feature or unreadable input: fall back to Node `/internal/chat/turn`.
    Defer(&'static str),
}

/// Reason logged when the switch is on but the account is not one the native executor runs
/// (`NOEVIA_CHAT_EXECUTOR`): preparation is never tried, the turn goes to Core.
pub const NOT_EXECUTOR: &str = "not-executor-account";

impl Outcome {
    /// The secret-free per-turn proof line (noevia-rs#681): only the outcome, the HTTP status of a
    /// native answer, or the fixed defer reason code. Never message text, ids or settings values.
    pub fn log_line(&self) -> String {
        match self {
            Outcome::Response(res) => native_line(res.status().as_u16()),
            Outcome::Defer(reason) => deferred_line(reason),
        }
    }
}

/// `chat_prepare: native status=<code>`.
pub fn native_line(status: u16) -> String {
    format!("chat_prepare: native status={status}")
}

/// `chat_prepare: deferred reason=<code>`.
pub fn deferred_line(reason: &str) -> String {
    format!("chat_prepare: deferred reason={reason}")
}

/// One row of the local engine's served catalogue (`servedCatalogue()`), built without Node.
#[derive(Debug, Clone)]
pub struct CatalogueRow {
    pub name: String,
    pub labels: Vec<String>,
    pub loaded: bool,
    /// The router reports the model failed to load (#3505: never a stand-in for a gone role).
    pub failed: bool,
    /// The folder scan holds no file for this preset (core `missingFile`): it serves nothing, so a
    /// chat that named it falls back to Auto like one that named an unserved model.
    pub missing_file: bool,
    /// The row is a preset (its file is the model manager's to scan).
    pub preset: bool,
    /// The model path the row's args name (a system model is told apart by it).
    pub model_path: Option<String>,
    pub long_variant: Option<String>,
    pub long_loaded: bool,
    /// False when the model's GGUF header or cached installed `kind` says it cannot chat
    /// (e.g. an unlabelled drafter, embedding, reranker, projector or control vector).
    pub chat_capable: bool,
}

/// Marks `missing_file` on the row of `model` when it is an unloaded preset the cached folder scan
/// holds no file for (core `missingFile`, the same rule as auto-roles). Never waits: no cached scan (a
/// cold cache fills in the background) means nothing is missing, as before. `true` when a row changed.
fn mark_missing_file(app: &App, cat: Option<&mut EngineCatalogue>, model: &str) -> bool {
    let Some(cat) = cat else {
        return false;
    };
    let Some(row) = cat
        .rows
        .iter_mut()
        .find(|r| r.name == model && r.preset && !r.loaded)
    else {
        return false;
    };
    let Some(scan) = crate::model_manager_scan::cached_models(app) else {
        return false;
    };
    let Some(dir) = app.config.data_dir.as_deref() else {
        return false;
    };
    let Ok(sidecars) = crate::auto_roles_routes::sidecar_names_native(app, dir) else {
        return false;
    };
    let section_roles = crate::model_kind::roles_beside(app.config.sizing.presets_path());
    row.missing_file = crate::model_state_routes::row_missing_file(
        true,
        row.model_path.as_deref(),
        model,
        Some(&scan),
        &section_roles,
        &sidecars,
    );
    row.missing_file
}

/// Native served catalogue snapshot plus the first loaded chat model (for `last_loaded` adoption).
#[derive(Debug, Clone)]
pub struct EngineCatalogue {
    pub rows: Vec<CatalogueRow>,
    pub first_loaded: Option<String>,
}

impl EngineCatalogue {
    pub fn as_jvalue(&self) -> JValue {
        JValue::Arr(
            self.rows
                .iter()
                .map(|r| {
                    let mut fields = vec![
                        ("name".to_string(), JValue::Str(r.name.clone())),
                        (
                            "labels".to_string(),
                            JValue::Arr(r.labels.iter().map(|l| JValue::Str(l.clone())).collect()),
                        ),
                        ("loaded".to_string(), JValue::Bool(r.loaded)),
                    ];
                    if r.failed && !r.loaded {
                        fields.push(("failed".to_string(), JValue::Bool(true)));
                    }
                    if r.missing_file {
                        fields.push(("missingFile".to_string(), JValue::Bool(true)));
                    }
                    if let Some(lv) = &r.long_variant {
                        fields.push(("longVariant".to_string(), JValue::Str(lv.clone())));
                        fields.push(("longLoaded".to_string(), JValue::Bool(r.long_loaded)));
                    }
                    JValue::Obj(fields)
                })
                .collect(),
        )
    }

    pub fn long_pairs(&self) -> Vec<(String, String)> {
        self.rows
            .iter()
            .filter_map(|r| {
                r.long_variant
                    .as_ref()
                    .map(|lv| (r.name.clone(), lv.clone()))
            })
            .collect()
    }
}

/// Builds the local engine's served catalogue directly from `app.config.sizing.listing()` (no Node
/// call) and adopts the first loaded chat model into `app.config.maint` if none is recorded yet.
pub async fn served_catalogue_and_loaded(app: &App) -> Option<EngineCatalogue> {
    let sizing = Arc::clone(&app.config.sizing);
    if sizing.kind() != server_stats::Kind::LlamaCpp {
        return None;
    }
    let listing = sizing.listing().await;
    crate::model_state_routes::data_rows(&listing)?;
    let verdicts = Arc::clone(&app.config.maint.architectures);
    let cat = tokio::task::spawn_blocking(move || {
        let raw = crate::model_state_routes::data_rows(&listing)?;
        let rows: Vec<_> = raw
            .iter()
            .filter(|r| crate::model_state_routes::id_of(r).is_some())
            .collect();
        let presets = sizing
            .presets_path()
            .and_then(|p| crate::model_sizing::read_presets(p).ok());
        let pairs = crate::model_state_routes::long_pairs(raw, presets.as_ref());
        let long_of: HashSet<&str> = pairs.iter().map(|(l, _)| l.as_str()).collect();
        let long_for: HashMap<&str, &str> = pairs
            .iter()
            .map(|(l, b)| (b.as_str(), l.as_str()))
            .collect();
        let router_loaded: HashSet<String> = rows
            .iter()
            .filter(|r| crate::model_state_routes::available(r))
            .filter_map(|r| crate::model_state_routes::id_of(r))
            .collect();
        let mut out = Vec::new();
        let mut first_loaded: Option<String> = None;
        for row in rows {
            let Some(id) = crate::model_state_routes::id_of(row) else {
                continue;
            };
            if crate::model_state_routes::hash_id(&id) || long_of.contains(id.as_str()) {
                continue;
            }
            let labels: Vec<String> = crate::model_state_routes::native_labels(row)
                .into_iter()
                .map(str::to_owned)
                .collect();
            let loaded = router_loaded.contains(&id);
            let serving = labels.iter().any(|l| l == "embeddings" || l == "reranking");
            let model_path =
                crate::model_state_routes::model_path(&crate::model_state_routes::args_of(row))
                    .map(str::to_owned);
            let file_path = model_path
                .clone()
                .or_else(|| presets.as_ref().and_then(|p| p.files(&id).0));
            let header_kind = file_path
                .as_deref()
                .and_then(|p| crate::model_header_kind::cached_header_kind(&sizing, p));
            let preset_flags = presets
                .as_ref()
                .map(|p| p.kind_flags(&id))
                .unwrap_or_default();
            let header_or_cached_non_chat = header_kind.is_some_and(|k| !k.is_chat_capable())
                || preset_flags.embedding
                || preset_flags.reranker
                || crate::model_header_kind::cached_row_kind(&id)
                    .is_some_and(|k| !k.is_chat_capable());
            let chat_capable = !serving && !header_or_cached_non_chat;
            if loaded && chat_capable && first_loaded.is_none() {
                first_loaded = Some(id.clone());
            }
            let long_variant = long_for.get(id.as_str()).map(|s| (*s).to_owned());
            let long_loaded = long_variant
                .as_deref()
                .is_some_and(|lv| router_loaded.contains(lv));
            // noevia#3551: a row whose projector does not fit its text model can only fail to load. The
            // list request's cached answer (a map lookup, no file read) makes Auto and a chat's saved
            // choice fall back with the existing "model gone" note instead of failing the turn.
            let failed = crate::model_state_routes::router_failed(row)
                || crate::model_files_fit::cached_mismatch(&id)
                // noevia#3575: the model type is one the engine cannot run: Auto and a chat's saved
                // choice fall back with the same note instead of failing the turn (and evicting).
                || crate::model_files_fit::cached_architecture(&id)
                    .is_some_and(|a| verdicts.unsupported(&a));
            let preset =
                crate::model_state_routes::string_at(row, "source").as_deref() == Some("preset");
            out.push(CatalogueRow {
                failed,
                // Set by `mark_missing_file`, and only for a model a turn names: the scan is never
                // on the hot path of a turn.
                missing_file: false,
                preset,
                model_path,
                name: id,
                labels,
                loaded,
                long_variant,
                long_loaded,
                chat_capable,
            });
        }
        Some(EngineCatalogue {
            rows: out,
            first_loaded,
        })
    })
    .await
    .ok()
    .flatten()?;
    if let Some(first) = &cat.first_loaded {
        app.config.maint.adopt_last_loaded(first);
    }
    Some(cat)
}

/// Returns the front's `last_loaded` model, adopting the first loaded chat model from the local
/// engine's `/v1/models` if none has been recorded yet (fixes `skip manual-default` on fresh boot).
pub async fn resolve_last_loaded(app: &App) -> Option<String> {
    if let Some(existing) = app.config.maint.last_loaded() {
        return Some(existing);
    }
    let cat = served_catalogue_and_loaded(app).await?;
    app.config.maint.last_loaded().or(cat.first_loaded)
}

/// Native port of core `llamacpp-manager.cjs` `health()`: queries the local llama.cpp router's
/// `/models` and per-loaded-model `/props?model=<id>&autoload=false` (bounded concurrency 4) and
/// returns `{ manager: "llamacpp", version: null, all_models_loaded: [...] }`.
pub async fn engine_health(app: &App) -> Option<JValue> {
    let router = app.config.maint.router.as_ref()?;
    let reply = router.models(None).await.ok()?;
    if !reply.ok {
        return None;
    }
    let data = crate::model_maint::router::rows(&reply.body)?;
    let loaded: Vec<(
        String,
        bool,
        Option<serde_json::Value>,
        Option<serde_json::Value>,
    )> = data
        .iter()
        .filter(|m| {
            matches!(
                m.get("status")
                    .and_then(|s| s.get("value"))
                    .and_then(serde_json::Value::as_str),
                Some("loaded" | "sleeping")
            )
        })
        .filter_map(|m| {
            let id = m.get("id").and_then(serde_json::Value::as_str)?.to_owned();
            let sleeping = m
                .get("status")
                .and_then(|s| s.get("value"))
                .and_then(serde_json::Value::as_str)
                == Some("sleeping");
            let args = m.get("status").and_then(|s| s.get("args")).cloned();
            let meta = m.get("meta").cloned();
            Some((id, sleeping, args, meta))
        })
        .collect();

    let mut entries = Vec::with_capacity(loaded.len());
    for chunk in loaded.chunks(PROPS_CONCURRENCY) {
        let futs = chunk.iter().map(|(id, sleeping, args, meta)| async move {
            let q = format!(
                "/props?model={}&autoload=false",
                crate::gdrive::encode_uri_component(id)
            );
            let props = router.get(&q, None, PROPS_TIMEOUT).await.ok();
            let props_ok = props.as_ref().is_some_and(|p| p.ok);
            let body = props.and_then(|p| p.body);
            let ctx = if props_ok {
                body.as_ref()
                    .and_then(|b| b.pointer("/default_generation_settings/n_ctx"))
                    .and_then(serde_json::Value::as_i64)
                    .filter(|n| *n > 0)
            } else {
                None
            };
            let slots = if props_ok {
                body.as_ref()
                    .and_then(|b| b.get("total_slots"))
                    .and_then(serde_json::Value::as_i64)
                    .filter(|n| *n > 0)
            } else {
                None
            };
            let build_info = if props_ok {
                body.as_ref()
                    .and_then(|b| b.get("build_info"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            } else {
                None
            };
            let profile_json = serde_json::json!([id, args, meta]).to_string();
            let profile_hash = sha256_hex(profile_json.as_bytes());
            let mut recipe = vec![("native_profile".to_string(), JValue::Str(profile_hash))];
            if let Some(c) = ctx {
                #[allow(clippy::cast_precision_loss)]
                recipe.push(("ctx_size".to_string(), JValue::Num(c as f64)));
            }
            let mut row = vec![
                ("model_name".to_string(), JValue::Str(id.clone())),
                ("loaded".to_string(), JValue::Bool(true)),
            ];
            if *sleeping {
                row.push(("sleeping".to_string(), JValue::Bool(true)));
            }
            row.push(("backend_alive".to_string(), JValue::Bool(props_ok)));
            row.push(("recipe_options".to_string(), JValue::Obj(recipe)));
            #[allow(clippy::cast_precision_loss)]
            row.push((
                "slots".to_string(),
                slots.map_or(JValue::Null, |s| JValue::Num(s as f64)),
            ));
            row.push((
                "engineVersion".to_string(),
                build_info.map_or(JValue::Null, JValue::Str),
            ));
            JValue::Obj(row)
        });
        let chunk_out = futures_util::future::join_all(futs).await;
        entries.extend(chunk_out);
    }

    Some(JValue::obj([
        ("manager", JValue::Str("llamacpp".into())),
        ("version", JValue::Null),
        ("all_models_loaded", JValue::Arr(entries)),
    ]))
}

/// Native port of core `llamacpp-manager.cjs` `load(model, {}, signal, { lease })` for a turn
/// that already holds its admission lease.
pub async fn engine_load(app: &App, model: &str, lease_token: Option<&str>) -> bool {
    let Some(router) = app.config.maint.router.as_ref() else {
        return false;
    };
    if let Ok(before) = router.models(None).await {
        if before.ok {
            if let Some(rows) = crate::model_maint::router::rows(&before.body) {
                let sleeping = rows.iter().any(|m| {
                    m.get("id").and_then(serde_json::Value::as_str) == Some(model)
                        && m.get("status")
                            .and_then(|s| s.get("value"))
                            .and_then(serde_json::Value::as_str)
                            == Some("sleeping")
                });
                if sleeping {
                    app.config.maint.adopt_last_loaded(model);
                    return true;
                }
            }
        }
    }
    let payload = serde_json::json!({ "model": model });
    let mut headers: Vec<(axum::http::header::HeaderName, axum::http::HeaderValue)> = Vec::new();
    if let Some(token) = lease_token {
        if let Ok(val) = axum::http::HeaderValue::from_str(token) {
            headers.push((
                axum::http::header::HeaderName::from_static("x-noevia-lease"),
                val,
            ));
        }
    }
    let Ok(started) = router
        .request_with(
            reqwest::Method::POST,
            "/models/load",
            Some(&payload),
            None,
            &headers,
            LOAD_START_TIMEOUT,
        )
        .await
    else {
        return false;
    };
    let already_running = started.status == 400
        && started.body.as_ref().is_some_and(|b| {
            b.to_string()
                .to_ascii_lowercase()
                .contains("already running")
        });
    if !started.ok && !already_running {
        return false;
    }
    let deadline = Instant::now() + LOAD_READY_TIMEOUT;
    while Instant::now() < deadline {
        let Ok(listing) = router.models(None).await else {
            return false;
        };
        if !listing.ok {
            return false;
        }
        let Some(rows) = crate::model_maint::router::rows(&listing.body) else {
            return false;
        };
        let entry = rows
            .iter()
            .find(|m| m.get("id").and_then(serde_json::Value::as_str) == Some(model));
        let Some(entry) = entry else {
            return false;
        };
        let val = entry
            .get("status")
            .and_then(|s| s.get("value"))
            .and_then(serde_json::Value::as_str);
        if matches!(val, Some("loaded" | "sleeping")) {
            app.config.maint.adopt_last_loaded(model);
            return true;
        }
        let failed = entry
            .get("status")
            .and_then(|s| s.get("failed"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        if failed || val == Some("unloaded") {
            return false;
        }
        tokio::time::sleep(LOAD_POLL_INTERVAL).await;
    }
    false
}

/// In-process set of models whose chat template was observed to reject tools (bounded to
/// [`MAX_UNSUPPORTED_MODELS`]), replacing `/internal/chat/native/tools-allowed` and
/// `/internal/chat/native/tools-unsupported` under native chat prepare.
fn unsupported_tools_set() -> &'static RwLock<HashSet<String>> {
    static SET: OnceLock<RwLock<HashSet<String>>> = OnceLock::new();
    SET.get_or_init(|| RwLock::new(HashSet::new()))
}

pub fn template_allows_tools(model: &str) -> bool {
    unsupported_tools_set()
        .read()
        .ok()
        .is_none_or(|s| !s.contains(model))
}

pub fn mark_tools_unsupported(model: &str) {
    // core's reactive retry marks its tools gate (markUnsupported); the #1550 move reads that gate.
    crate::chat_tool_move_native::gate().mark_unsupported(model);
    if model.is_empty() || model.len() > 256 {
        return;
    }
    if let Ok(mut s) = unsupported_tools_set().write() {
        if s.len() < MAX_UNSUPPORTED_MODELS {
            s.insert(model.to_owned());
        }
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    let digest = h.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Full toolbox catalogue with complete OpenAI tool schemas for [`chat_prepare::offer`].
pub struct FullCatalogue {
    pub boxes: Vec<Toolbox>,
    pub writes: HashSet<String>,
    pub oauth_ids: Vec<String>,
    /// `MCP_NEXTCLOUD_ORIGINS` as the operator declared them: a Nextcloud credential goes only to one of them (#3492).
    pub nextcloud_origins: Vec<String>,
}

/// chat.cjs `automaticToolsReady(chatUser)(box)` (tools-mode.cjs `createAutomaticToolsReady`) and the sign-in rule
/// for a box on an OAuth server: whether a turn may be offered this box. A box on the Nextcloud MCP server needs the
/// account's own Nextcloud connection to be usable (`nextcloud_usable`, #3492); the box's tools could only fail
/// otherwise, whichever way the box was chosen.
/// Difference from Node (rs#769 review F3): this also applies to every hand-picked box, so a hand-picked box on a
/// non-directory OAuth server whose box id differs from its server id is dropped here; Node keeps it. Conservative.
pub fn toolbox_ready(b: &Toolbox, oauth_ids: &[String], nextcloud_usable: bool) -> bool {
    let server = b.server.as_deref();
    (b.source == "builtin" || server.is_none_or(|s| !oauth_ids.iter().any(|o| o == s)))
        && (server != Some("nextcloud") || nextcloud_usable)
}

/// How many times a turn has opened the account's stored Nextcloud credential (a blocking key-file, database and
/// decrypt read). A test reads it to prove that a turn which cannot offer a Nextcloud box never pays for the check.
pub static NEXTCLOUD_READS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Whether this turn could be offered a Nextcloud box at all, so the credential check is worth making (Node tests it
/// only when a Nextcloud box is actually a candidate): never on a Compact turn (no tools, no additions), never when the
/// catalogue holds no box on the Nextcloud server, and otherwise only when Automatic may add one, the project's own
/// list names one, or the composer's per-turn pick names one.
pub fn nextcloud_wanted(
    cat: &FullCatalogue,
    project: &JValue,
    turn_toolboxes: &JValue,
    compact: bool,
) -> bool {
    if compact {
        return false;
    }
    if !cat
        .boxes
        .iter()
        .any(|b| b.server.as_deref() == Some("nextcloud"))
    {
        return false;
    }
    let is_nextcloud = |id: &str| {
        cat.boxes
            .iter()
            .any(|b| b.id == id && b.server.as_deref() == Some("nextcloud"))
    };
    let names = |v: &JValue| match v {
        JValue::Arr(ids) => ids.iter().filter_map(JValue::as_str).any(is_nextcloud),
        _ => false,
    };
    chat_prepare::tools_mode::automatic(project)
        || names(project.get("toolboxes"))
        || names(turn_toolboxes)
}

/// Whether the account's Nextcloud connection is usable now (`false`, reading nothing, when `wanted` is false: see
/// [`nextcloud_wanted`]; the read opens the account's stored credential, a blocking read).
#[cfg(feature = "rust-storage-reads")]
pub async fn nextcloud_usable_for(
    app: &Arc<App>,
    authn: &Identity,
    cat: &FullCatalogue,
    wanted: bool,
) -> bool {
    if !wanted {
        return false;
    }
    NEXTCLOUD_READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let (app, identity, origins) = (
        Arc::clone(app),
        authn.clone(),
        cat.nextcloud_origins.clone(),
    );
    tokio::task::spawn_blocking(move || {
        crate::nextcloud_routes::nextcloud_usable(&app, &identity, &origins)
    })
    .await
    .unwrap_or(false)
}

#[cfg(not(feature = "rust-storage-reads"))]
pub async fn nextcloud_usable_for(
    _app: &Arc<App>,
    _authn: &Identity,
    _cat: &FullCatalogue,
    _wanted: bool,
) -> bool {
    false
}

#[cfg(feature = "rust-storage-reads")]
fn mcp_configured_in_env() -> bool {
    ["MCP_SERVERS", "MCP_SERVER_URL"]
        .iter()
        .any(|k| std::env::var(k).ok().is_some_and(|v| !v.trim().is_empty()))
}

#[cfg(feature = "rust-storage-reads")]
async fn load_full_catalogue(app: &Arc<App>) -> Option<FullCatalogue> {
    let handle = crate::mcp_discovery_backend::handle(app);
    let facts = if crate::chat_facts_native::native() || app.config.chat_prepare_native {
        match crate::chat_facts_native::facts(app).await {
            Some(f) => f,
            None if handle.is_none() && !mcp_configured_in_env() => {
                let a = Arc::clone(app);
                tokio::task::spawn_blocking(move || {
                    let harness_enabled = crate::code_routes::feature(&a, Feature::CodeHarness);
                    let has_repositories =
                        !code_harness::service::parse_repos(&a.config.code.repos).is_empty();
                    Arc::new(crate::chat_facts_native::build(
                        &crate::chat_facts_native::Inputs {
                            kiwix: false,
                            offered: &|_| true,
                            harness_enabled,
                            has_repositories,
                        },
                    ))
                })
                .await
                .ok()?
            }
            None => return None,
        }
    } else {
        let dir = app.config.data_dir.clone()?;
        let file = dir.join(crate::mcp_discovery::FACTS_FILE);
        let snap = tokio::task::spawn_blocking(move || {
            crate::snapshot::read(
                &file,
                crate::mcp_discovery::FACTS_KIND,
                crate::identity::now_ms(),
            )
            .ok()
        })
        .await
        .ok()
        .flatten()?;
        let parsed = wtf16::parse(std::str::from_utf8(&snap.raw).ok()?).ok()?;
        Arc::new(parsed)
    };
    let snap = match handle {
        Some(h) => Some((h, crate::mcp_discovery::discovered(h).await?)),
        None if !mcp_configured_in_env() => None,
        None => return None,
    };
    let mut boxes: Vec<Toolbox> = Vec::new();
    let mut writes: HashSet<String> = HashSet::new();
    let mut oauth_ids: Vec<String> = Vec::new();

    if let JValue::Arr(builtin) = facts.get("builtin") {
        for b in builtin {
            let Some(tb) = parse_toolbox(b, false) else {
                continue;
            };
            collect_writes(&tb, &mut writes);
            boxes.push(tb);
        }
    }
    // Collect MCP boxes from discovery snapshot (complete OpenAI tool schemas).
    if let Some((handle, snap)) = snap {
        let internal_id = snap
            .servers
            .iter()
            .find(|s| s.spec.auth == "internal")
            .map(|s| s.spec.id.as_str());
        for s in &snap.servers {
            if s.spec.auth == "oauth" {
                oauth_ids.push(s.spec.id.clone());
            }
        }
        for b in &snap.boxes {
            let Some(id) = b.get("id").as_str() else {
                continue;
            };
            if !handle.offered(id) {
                continue;
            }
            let Some(mut tb) = parse_toolbox(b, true) else {
                continue;
            };
            if internal_id.is_some() && tb.server.as_deref() == internal_id {
                tb.in_app = true;
            }
            collect_writes(&tb, &mut writes);
            boxes.push(tb);
        }
    }

    Some(FullCatalogue {
        boxes,
        writes,
        oauth_ids,
        nextcloud_origins: handle
            .map(|h| h.nextcloud_origins.clone())
            .unwrap_or_default(),
    })
}

/// #844 PR-B (#887 R1): the runtime tool catalogue (core `allToolboxes()`) as native prepare reads it: each box's
/// id and the names its tools carry, for the egress gate's classification. `None`: not ready (the turn is refused).
#[cfg(feature = "rust-storage-reads")]
pub(crate) async fn egress_catalogue(app: &Arc<App>) -> Option<Vec<(String, Vec<String>)>> {
    let cat = load_full_catalogue(app).await?;
    Some(
        cat.boxes
            .iter()
            .map(|b| (b.id.clone(), b.text_names().map(str::to_string).collect()))
            .collect(),
    )
}

#[cfg(not(feature = "rust-storage-reads"))]
async fn load_full_catalogue(_app: &Arc<App>) -> Option<FullCatalogue> {
    None
}

#[cfg(feature = "rust-storage-reads")]
fn parse_toolbox(v: &JValue, mcp_default_source: bool) -> Option<Toolbox> {
    let id = v.get("id").as_str()?.to_owned();
    let label = v.get("label").as_str().unwrap_or(&id).to_owned();
    let source = v
        .get("source")
        .as_str()
        .unwrap_or(if mcp_default_source { "mcp" } else { "builtin" })
        .to_owned();
    let in_app = v.get("inApp") == &JValue::Bool(true)
        || v.get("in_app") == &JValue::Bool(true)
        || source == "builtin";
    let server = v.get("server").as_str().map(str::to_owned);
    let tools = match v.get("tools") {
        JValue::Arr(list) => list.clone(),
        _ => Vec::new(),
    };
    let reads = match v.get("reads") {
        JValue::Arr(list) => list
            .iter()
            .filter_map(|x| x.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    };
    Some(Toolbox {
        id,
        label,
        source,
        in_app,
        server,
        tools,
        reads,
    })
}

#[cfg(feature = "rust-storage-reads")]
fn collect_writes(tb: &Toolbox, out: &mut HashSet<String>) {
    for tool in &tb.tools {
        let Some(name) = tool.get("function").get("name").as_str() else {
            continue;
        };
        let is_read = tb.reads.iter().any(|r| r == name);
        if !is_read || chat_prepare::toolboxes::never_standing(name) {
            out.insert(name.to_owned());
        }
    }
}

/// Prepared native project retrieval output (owned, for both native prepare and shadow compare).
pub struct PreparedRetrieval {
    pub loaded: Loaded,
    pub files_block: Option<String>,
    pub not_ready: Vec<sources::NotReady>,
    pub partial_reads: Vec<sources::Partial>,
    pub reply_sources: Vec<JValue>,
    pub injected_sources: Vec<JValue>,
    pub coverage_warning: String,
}

impl PreparedRetrieval {
    pub fn as_shadow(&self) -> ShadowRetrieval<'_> {
        ShadowRetrieval {
            files_block: self.files_block.as_deref(),
            not_ready: &self.not_ready,
            partial_reads: &self.partial_reads,
            reply_sources: &self.reply_sources,
            injected_sources: &self.injected_sources,
        }
    }
}

/// port-21: whether `<user dir>/rag/<project id>.db` (rag.cjs `indexExists`, `indexDir(userId)`) is
/// certainly absent. Conservative: an id that is not a plain file name, any entry there (a dangling
/// symlink included, which core's `existsSync` reads as absent) or a failed look is "maybe present".
pub fn no_rag_index(user_dir: &Path, project_id: &str) -> bool {
    if project_id.is_empty()
        || project_id.starts_with('.')
        || project_id.contains(['/', '\\', '\0'])
    {
        return false;
    }
    match std::fs::symlink_metadata(user_dir.join("rag").join(format!("{project_id}.db"))) {
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        Ok(_) => false,
    }
}

/// Runs native verbatim/non-indexed `filesContext` for a project's readable text files.
/// Returns `Err(reason)` (fail closed to Node) if any file is waiting/processing, has document
/// notices, has an active RAG vector index (multi-file large RAG stays on Node unless small/verbatim),
/// or cannot be read cleanly.
pub fn prepare_project_files(
    user_dir: &Path,
    project: &JValue,
    message: &str,
    user_id: &str,
    multimodal_enabled: bool,
) -> Result<Option<PreparedRetrieval>, &'static str> {
    prepare_project_files_with(
        user_dir,
        project,
        message,
        user_id,
        multimodal_enabled,
        &ImageProbe::off(),
    )
}

/// [`prepare_project_files`] with the image search of a multimodal project that has a RAG index
/// (port-22): the turn is native when the search finds no image, because core's `filesContext`
/// then reports no image and a turn with a `turnImageIds` list uses none (see
/// [`unattached_images_probed`]); text retrieval for a large file stays core's (`files-rag-index`).
pub fn prepare_project_files_with(
    user_dir: &Path,
    project: &JValue,
    message: &str,
    user_id: &str,
    multimodal_enabled: bool,
    probe: &ImageProbe<'_>,
) -> Result<Option<PreparedRetrieval>, &'static str> {
    let files = retrieval::items(project.get("files"));
    if files.is_empty() {
        return Ok(None);
    }
    let project_id = project.get("id").as_str().ok_or("files")?;
    // Fail closed if any file is waiting/processing (source jobs live in Core) or has
    // document-specific extraction notices (document-sources.cjs).
    for f in files {
        if sources::is_waiting(f).map_err(|_| "files")? {
            return Err("files-waiting");
        }
        if f.get("document").is_object() || f.get("pdf").is_object() {
            return Err("files-document");
        }
    }
    // port-21: with multimodal RAG on, core's filesContext also searches the project's image vectors
    // (rag.cjs searchProjectWithImages). Without an index entry that search is empty (#1776: a read
    // never creates one) and the text half is the non-multimodal one, so the turn is native; any
    // entry at core's index path (or one that cannot be ruled out) stays on core.
    if multimodal_enabled && !no_rag_index(user_dir, project_id) && !probe.no_images(project_id) {
        return Err("files-multimodal");
    }
    // Load external source texts via symlink-safe bounded reader (`server_projects::sources::text`).
    let mut external_texts: HashMap<String, String> = HashMap::new();
    for f in files {
        if let Some(r) = f.get("textRef").as_str() {
            if r.len() == 64 && r.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                if let Ok(t) = server_projects::sources::text(user_dir, project_id, f) {
                    external_texts.insert(r.to_owned(), t);
                }
            }
        }
    }
    let loaded =
        retrieval::load(project, &|r| external_texts.get(r).cloned()).map_err(|_| "files")?;
    // If the project has any instruction-skill candidate, defer to Core's skills router.
    if !chat_prepare::skills::list(&loaded.stored)
        .map_err(|_| "skills")?
        .is_empty()
    {
        return Err("skills");
    }
    let Some(req) = retrieval::request(&loaded, message, user_id, false).map_err(|_| "files")?
    else {
        return Ok(None);
    };
    // If any readable file is larger than DIRECT_INJECT_MAX AND a RAG vector index exists for
    // this project, defer to Core so vector retrieval runs instead of verbatim head truncation.
    let has_large = req.files.iter().any(|s| {
        let len = s
            .file
            .get("content")
            .as_str()
            .map_or(0, |c| c.encode_utf16().count());
        len > ret_ctx::DIRECT_INJECT_MAX
    });
    if has_large {
        // rag.cjs indexExists: `<user dir>/rag/<project id>.db` (port-21: this read a path core
        // never writes, so a large file of an indexed project was answered from its head).
        if !no_rag_index(user_dir, project_id) {
            return Err("files-rag-index");
        }
    }
    let file_ins: Vec<FileIn> = req
        .files
        .iter()
        .map(|s| FileIn {
            name: s.file.get("name").as_str().unwrap_or_default().to_owned(),
            content: s
                .file
                .get("content")
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            notice: None,
            attachment_reason: s
                .file
                .get("attachment")
                .get("reason")
                .as_str()
                .map(str::to_owned),
        })
        .collect();
    let max_chars = ret_ctx::max_chars(std::env::var("FILES_CONTEXT_MAX_CHARS").ok().as_deref());
    let answer = match ret_ctx::files_context(&ret_ctx::Input {
        query: message,
        files: &file_ins,
        excerpts: &[],
        attached: req.attached,
        max_chars,
    }) {
        Some(ctx) => {
            let to_jv = |list: &[ret_ctx::Source]| {
                JValue::Arr(
                    list.iter()
                        .map(|s| {
                            let mut fields = vec![
                                ("file".to_string(), JValue::Str(s.file.clone())),
                                ("body".to_string(), JValue::Str(s.body.clone())),
                                ("kind".to_string(), JValue::Str(s.kind.to_owned())),
                            ];
                            if let Some(sc) = s.score {
                                fields.push(("score".to_string(), JValue::Num(sc)));
                            }
                            JValue::Obj(fields)
                        })
                        .collect(),
                )
            };
            RetrievalAnswer::Answered {
                block: Some(ctx.text),
                reported: Some((to_jv(&ctx.placed), to_jv(&ctx.injected))),
            }
        }
        None => RetrievalAnswer::Answered {
            block: None,
            reported: None,
        },
    };
    let ret = retrieval::retrieved(Some(&req), answer).map_err(|_| "files")?;
    let sources_obj = retrieval::injected_sources(
        &ret.injected,
        &ret.placed,
        &ret.readable,
        &ret.reply_sources,
    )
    .map_err(|_| "files")?;
    let reply_sources = match sources_obj.get("reply") {
        JValue::Arr(a) => a.clone(),
        _ => Vec::new(),
    };
    let injected_sources = match sources_obj.get("injected") {
        JValue::Arr(a) => a.clone(),
        _ => Vec::new(),
    };
    let coverage_warning = retrieval::coverage_warning(&ret.partial_reads);
    Ok(Some(PreparedRetrieval {
        loaded,
        files_block: ret.files_block,
        not_ready: Vec::new(),
        partial_reads: ret.partial_reads,
        reply_sources,
        injected_sources,
        coverage_warning,
    }))
}

/// Reads SQLite settings rows `reasoning_effort_default` and `auto_sampling_presets_enabled` fresh.
fn settings_rows(app: &App) -> Option<(JValue, JValue)> {
    let read = |key: &str| -> Option<JValue> {
        let row = app
            .writes
            .writer()
            .ok()?
            .read(|r| {
                r.row(
                    "SELECT typeof(value), CAST(value AS TEXT) FROM settings WHERE key=?1",
                    [key],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
                )
            })
            .ok()?;
        match row {
            None => Some(JValue::Undefined),
            Some((kind, text)) => match (kind.as_str(), text) {
                ("null", _) => Some(JValue::Null),
                ("text", Some(t)) => Some(JValue::from(t)),
                ("integer" | "real", Some(t)) => t.parse::<f64>().ok().map(JValue::Num),
                _ => None,
            },
        }
    };
    Some((
        read("reasoning_effort_default")?,
        read("auto_sampling_presets_enabled")?,
    ))
}

/// What routing modes decided for a turn served here: the route kept local, routing-modes' codes-only log entry
/// (`routingModes.log`, core's `recordDecision('routing', entry)`) and the `[routing]` line.
struct Routed {
    target: chat_prepare::modes::RouteTarget,
    log: JValue,
    line: String,
}

/// Why [`route_modes`] did not route the turn here.
enum RouteExit {
    /// Core's: the reason code.
    Defer(&'static str),
    /// chat.cjs's refusal, and the log entry and line it writes first (the cancelled route), if any.
    Refused(chat_prepare::roles::Refusal, Option<(JValue, String)>),
}

/// What [`route_modes`] answers its seams with, read before it runs.
struct ModesSeams<'a> {
    /// `routingModes.settings(project)`, see [`routing_settings`].
    settings: JValue,
    /// `getProject(listProjectId)?.chats`.
    project_chats: &'a JValue,
    /// `freeChats()`.
    free_chats: &'a JValue,
    /// `getProvider(settings.cloud.providerId)`; `None` when this build cannot read provider rows.
    row: Option<&'a JValue>,
    /// `autoRoles()`.
    roles: &'a JValue,
}

/// chat.cjs's routing modes for one turn (chat-prepare `Modes`). `Ok(None)`: no mode applies.
fn route_modes(
    turn: chat_prepare::modes::ModesTurn<'_>,
    seams: &ModesSeams<'_>,
) -> Result<Option<Routed>, RouteExit> {
    use chat_prepare::modes::{Modes, PreText, Reply, Seam, Step};
    use chat_prepare::roles::Halt;
    let mut modes = Modes::new(turn);
    let mut reply = Reply::Start;
    let mut log: Option<JValue> = None;
    let mut line: Option<String> = None;
    loop {
        let seam = match modes.step(reply) {
            Step::Ask(seam) => seam,
            Step::Done(Ok(decided)) => {
                return match (decided.target, decided.aborted, log, line) {
                    (None, false, None, None) => Ok(None),
                    (Some(target), false, Some(log), Some(line)) if target.route == "local" => {
                        Ok(Some(Routed { target, log, line }))
                    }
                    _ => Err(RouteExit::Defer("routing-modes")),
                };
            }
            Step::Done(Err(Halt::Refused(r))) => {
                return Err(RouteExit::Refused(r, log.zip(line)));
            }
            Step::Done(Err(_)) => return Err(RouteExit::Defer("routing-modes")),
        };
        let value = |v: &JValue| Reply::Value(Ok(v.clone()));
        reply = match seam {
            Seam::Enabled => Reply::Value(Ok(JValue::Bool(true))),
            Seam::Settings => value(&seams.settings),
            Seam::ChatList(Some(_)) => value(seams.project_chats),
            Seam::ChatList(None) => value(seams.free_chats),
            Seam::Provider(_) => match seams.row {
                Some(row) => value(row),
                None => return Err(RouteExit::Defer("routing-cloud-row")),
            },
            Seam::AutoRoles => value(seams.roles),
            Seam::PreRule(PreText::Message(text) | PreText::Attachments(text)) => {
                Reply::Value(Ok(chat_prepare::pre_rules::pre_rule(&text, true)
                    .map_or(JValue::Null, JValue::from)))
            }
            // The text sent (the system message and the replay) is built later here. Its rule is asked last, and
            // only a turn the earlier rules let through reads it: answered "no flag", a turn whose route then needs
            // it (that goes on to the sensitivity check) goes to core below; any other route is the same whatever
            // the rule says (hard local, force local, no cloud provider, cloud mode).
            Seam::PreRule(PreText::Sent) => Reply::Value(Ok(JValue::Null)),
            Seam::Sensitivity => return Err(RouteExit::Defer("routing-check")),
            Seam::Log(entry) => {
                if entry.get("route").as_str() == Some("cloud") {
                    return Err(RouteExit::Defer("routing-cloud"));
                }
                log = Some(entry);
                Reply::Done
            }
            Seam::Line(l) => {
                line = Some(l);
                Reply::Done
            }
            // Nothing has aborted the turn while it is prepared.
            Seam::Aborted => Reply::Value(Ok(JValue::Bool(false))),
            // The routing question (its card, the choice and a remembered answer) is core's.
            Seam::OpenStream
            | Seam::ChoiceId
            | Seam::OpenChoice(_)
            | Seam::Send(_)
            | Seam::AwaitChoice(_)
            | Seam::SetChatFlags { .. } => return Err(RouteExit::Defer("routing-ask")),
        };
    }
}

/// index.cjs `routingModes.settings(project)`: the account's setting with the project's override
/// (routing-modes.cjs `withProjectOverride`), its mode then the one in force (`effectiveMode`: one an
/// administrator no longer allows reads as local).
fn routing_settings(
    setting: &server_routing_mode::Setting,
    project: Option<&JValue>,
    allowed: &[String],
) -> JValue {
    let (mode, when) = match project.and_then(|p| project_override(p.get("routingMode"))) {
        Some((mode, when)) => (Some(mode.to_owned()), when.to_owned()),
        None => (setting.mode.clone(), setting.sensitive.clone()),
    };
    let mode = mode.map_or(JValue::Null, |m| {
        JValue::from(if allowed.contains(&m) {
            m.as_str()
        } else {
            "local"
        })
    });
    let [fast, smart, code] = &setting.models;
    JValue::obj([
        ("mode", mode),
        ("whenSensitive", JValue::from(when.as_str())),
        (
            "cloud",
            JValue::obj([
                ("providerId", JValue::from(setting.provider.as_str())),
                ("fast", JValue::from(fast.as_str())),
                ("smart", JValue::from(smart.as_str())),
                ("code", JValue::from(code.as_str())),
            ]),
        ),
    ])
}

/// routing-modes.cjs `projectOverride(raw)` (not strict): the project's mode and sensitive handling, or `None`
/// for a missing or malformed one (as the account).
fn project_override(raw: &JValue) -> Option<(&str, &str)> {
    if !matches!(raw, JValue::Obj(_)) {
        return None;
    }
    let mode = raw
        .get("mode")
        .as_str()
        .filter(|m| ["local", "cloud", "hybrid"].contains(m))?;
    let when = match raw.get("whenSensitive") {
        JValue::Undefined => "ask",
        w => w.as_str().filter(|w| ["ask", "local"].contains(w))?,
    };
    Some((mode, when))
}

/// `mappedHistory` as routing modes reads it (`hasDiaryContent`: each entry's role and tool name).
fn modes_history(mapped: &[chat_prepare::Entry]) -> JValue {
    JValue::Arr(
        mapped
            .iter()
            .map(|e| {
                let mut o = vec![("role".to_owned(), JValue::from(e.role.as_str()))];
                if let Some(n) = &e.name {
                    o.push(("name".to_owned(), JValue::from(n.as_str())));
                }
                JValue::Obj(o)
            })
            .collect(),
    )
}

/// `getProvider(id)` for the routing setting's cloud provider: the row (`null` when there is none), or
/// `None` when this build cannot read provider rows. Only read for a provider other than the default.
#[cfg(feature = "rust-storage-reads")]
fn cloud_row(app: &App, data_dir: &Path, user: &str, id: &str, default_id: &str) -> Option<JValue> {
    if id.is_empty() || id == default_id {
        return Some(JValue::Null);
    }
    Some(
        crate::chat_provider::row_of(data_dir, user, id, default_id, app.config.ai_providers)
            .unwrap_or(JValue::Null),
    )
}

/// A build without provider-row reads: a routing setting that names a cloud provider goes to core.
#[cfg(not(feature = "rust-storage-reads"))]
fn cloud_row(
    _app: &App,
    _data_dir: &Path,
    _user: &str,
    id: &str,
    default_id: &str,
) -> Option<JValue> {
    (id.is_empty() || id == default_id).then_some(JValue::Null)
}

fn json_error(status: StatusCode, error: &str) -> Response<Body> {
    let body = wtf16::stringify(&JValue::obj([("error", JValue::Str(error.to_owned()))]))
        .unwrap_or_else(|| "{\"error\":\"Request failed\"}".to_owned());
    reply::json_text(status, body, true)
}

/// chat-mode.cjs's `turnImageIds` check (its 400 stays core's): a list of at most 12 ids, each a
/// string of 1..=80 UTF-16 units.
pub fn valid_turn_image_ids(v: &JValue) -> bool {
    match v {
        JValue::Arr(ids) => {
            ids.len() <= 12
                && ids.iter().all(|id| {
                    id.as_str()
                        .is_some_and(|s| !s.is_empty() && s.encode_utf16().count() <= 80)
                })
        }
        _ => false,
    }
}

/// port-11: chat.cjs's `projectImages` (#1512) for a native turn. `Ok(None)`: the project holds no
/// images. `Ok(Some(images))`: it holds some and the turn's `turnImageIds` attaches none of them,
/// so core reads no asset file and only names them (the unattached note); the native turn reads
/// none either (the read seam is never answered). Every other case is core's, each with its reason:
/// - `assets-shape`: `assets` is not a list, or an entry core would throw on (no id/name to read);
/// - `assets-multimodal`: multimodal retrieval is on and the project may have a RAG index (core's
///   asset plan and retrieved images). port-21: without one, core's image search is empty
///   (`{ hits: [], indexed: [] }`), so with a `turnImageIds` list no asset plan is made, nothing is
///   retrieved and the turn is the non-multimodal one;
/// - `assets-unnamed`: no `turnImageIds` list (an older client): every image rides along;
/// - `assets-attached`: the turn attaches an image (read, or missing): core's vision step needs the
///   inference budget's admission (`prepareLoad`) before its probe or the Vision role's lease, which
///   is core's decision, and reads the user's files.
pub fn unattached_images(
    project: &JValue,
    body: &JValue,
    multimodal: bool,
    user_dir: &Path,
) -> Result<Option<chat_prepare::vision::Images>, &'static str> {
    unattached_images_probed(project, body, multimodal, user_dir, false)
}

/// [`unattached_images`] where `no_images` says the files step's image search found none (port-22):
/// with a `turnImageIds` list core then makes no asset plan and retrieves no image, as without an index.
pub fn unattached_images_probed(
    project: &JValue,
    body: &JValue,
    multimodal: bool,
    user_dir: &Path,
    no_images: bool,
) -> Result<Option<chat_prepare::vision::Images>, &'static str> {
    match project.get("assets") {
        JValue::Undefined | JValue::Null => return Ok(None),
        JValue::Arr(a) if a.is_empty() => return Ok(None),
        JValue::Arr(_) => {}
        _ => return Err("assets-shape"),
    }
    if multimodal
        && !no_images
        && !project
            .get("id")
            .as_str()
            .is_some_and(|id| no_rag_index(user_dir, id))
    {
        return Err("assets-multimodal");
    }
    if !matches!(body.get("turnImageIds"), JValue::Arr(_)) {
        return Err("assets-unnamed");
    }
    let mut asked = false;
    let images = chat_prepare::vision::images(project, body, &mut |_| {
        asked = true;
        None
    })
    .map_err(|_| "assets-shape")?;
    if asked || !images.attached.is_empty() || !images.missing_names.is_empty() {
        return Err("assets-attached");
    }
    Ok(Some(images))
}

/// chat.cjs's vision step for a turn without attached images: the unattached note, then the Code
/// route note (#1604), on the wire `prepare` built. `None` (defer) on anything else (a throw, a
/// warning, a seam).
pub fn unattached_pass(
    images: chat_prepare::vision::Images,
    wire: Vec<JValue>,
    code_route: bool,
    message: &str,
) -> Option<Vec<JValue>> {
    use chat_prepare::vision::{Descriptions, Pass, PassTurn, Reply, Step};
    let null = JValue::Null;
    let mut cache = Descriptions::default();
    let mut pass = Pass::new(
        PassTurn {
            images,
            wire,
            sys: true,
            compact_only: false,
            external: false,
            off_box: false,
            code_route,
            provider: &null,
            default_provider_id: "",
            model: &null,
            upstream_headers: &null,
            message,
            user_id: "",
            project_id: &null,
            stage_timeout_ms: 120_000.0, // vision::STAGE_TIMEOUT_MS (no seam is asked)
            lease_hook: false,
            evidence_hook: false,
            now_ms: 0.0,
        },
        &mut cache,
    );
    match pass.step(Reply::Start) {
        Step::Done { seen: Ok(seen), .. } if seen.image_warning.is_empty() => Some(seen.wire),
        _ => None,
    }
}

fn non_nullish_str(v: &JValue) -> Option<&str> {
    v.as_str().filter(|s| !s.is_empty())
}

fn or_val<'v>(a: &'v JValue, b: &'v JValue) -> &'v JValue {
    if a.truthy() {
        a
    } else {
        b
    }
}

/// Attempts to prepare and serve a `POST /api/chat` turn entirely in the Rust front.
/// Returns [`Outcome::Response`] if handled (200 NDJSON stream or 400/404/409 JSON refusal),
/// or [`Outcome::Defer`] if the turn uses a feature not yet ported natively.
/// Evaluate a feature flag with runtime availability matching core `index.cjs`
/// `createReadOnlyFeatures` (`DecisionChoice` via `decision_settings_routes`, `SystemOne` via
/// decision service or `COWORK_SYSTEM_ONE_URL`, `Static` always available). Returns `None` if the
/// settings DB cannot be read (callers must fail closed and defer).
fn read_chat_flags(app: &App) -> Option<(bool, bool, bool, bool, bool, bool, bool)> {
    use crate::decision_settings_routes::{machine_url_for, parse_service_url, saved, view};
    use server_features::{Availability, AvailabilityKind};

    let writer = app.writes.writer().ok()?;
    let decision_available = writer
        .read(|r| {
            let machine = machine_url_for(r, "decision")?;
            let row = saved(r)?;
            let v = view(&row, machine.as_deref(), &app.config.decision);
            let url = v.get("url").as_str().unwrap_or("");
            Ok(parse_service_url(url, true).is_some())
        })
        .ok()?;
    let sys1_url_set = std::env::var("COWORK_SYSTEM_ONE_URL")
        .ok()
        .is_some_and(|v| !v.trim().is_empty());
    let system_one_available = decision_available || sys1_url_set;

    let eval = |feature: Feature| -> Option<bool> {
        let env = Feature::ALL
            .iter()
            .position(|&f| f == feature)
            .and_then(|i| app.config.feature_context_env.get(i).copied().flatten());
        let stored = if env.is_some() {
            None
        } else {
            writer
                .read(|r| server_account::feature_context::startup::selected(r, feature))
                .ok()?
                .map(|on| if on { "true" } else { "false" })
        };
        let availability = match server_features::spec(feature).availability {
            AvailabilityKind::Static => Availability::Available,
            AvailabilityKind::DecisionChoice => {
                if decision_available {
                    Availability::Available
                } else {
                    Availability::Unavailable
                }
            }
            AvailabilityKind::SystemOne => {
                if system_one_available {
                    Availability::Available
                } else {
                    Availability::Unavailable
                }
            }
            _ => Availability::Unknown,
        };
        Some(
            server_features::evaluate_with_context(feature, env, stored, availability, None)
                .enabled,
        )
    };

    let chat_framing = eval(Feature::ChatFraming)?;
    let brain_context = chat_framing && eval(Feature::BrainContext)?;
    let step_supervision = eval(Feature::StepSupervision)?;
    let tool_gate = eval(Feature::ToolGate)?;
    let routing_modes = eval(Feature::RoutingModes)?;
    let system_one = eval(Feature::SystemOneRouting)?;
    let provenance = eval(Feature::ProvenancePolicy)?;
    Some((
        chat_framing,
        brain_context,
        step_supervision,
        tool_gate,
        routing_modes,
        system_one,
        provenance,
    ))
}

/// `detach`: the turn outlives its client (chat_detach.rs, noevia-rs#918).
pub async fn try_serve(
    app: &Arc<App>,
    authn: &Identity,
    bytes: &[u8],
    detach: Option<Arc<crate::chat_detach::Detach>>,
) -> Outcome {
    // port-10: a project turn with no chat id is prepared natively and its chat-list entry written
    // last (see `NEW_PROJECT_CHAT`). Where such a turn would answer anything but the served stream
    // (a refusal: core may make the chat before refusing), it goes to core instead, which then makes
    // the chat (or not) itself: the entry is made once, by one of the two, and only core refuses.
    let mut new_chat = false;
    match serve(app, authn, bytes, &mut new_chat, detach).await {
        Outcome::Response(res) if new_chat && res.status() != StatusCode::OK => {
            Outcome::Defer(NEW_PROJECT_CHAT)
        }
        outcome => outcome,
    }
}

/// Defer reason for a new project chat this front does not make because the answer would not be the
/// served stream (a refusal, above). Benign: core makes (or refuses) the chat itself.
const NEW_PROJECT_CHAT: &str = "new-project-chat";

/// Defer reason for a new project chat whose chat-list entry could not be written (a failed or
/// panicked save, or a missing project id). A store fault, kept apart from [`NEW_PROJECT_CHAT`] so
/// the flip samplers can tell a write failure from the benign refusal. Same fallback: core makes
/// the chat itself and nothing was written here.
const NEW_PROJECT_CHAT_SAVE: &str = "new-project-chat-save";

/// True when the chat-list save did not complete: the blocking task panicked or was cancelled, or
/// the store refused or failed the write.
fn chat_list_save_failed<E, J>(saved: &Result<Result<(), E>, J>) -> bool {
    !matches!(saved, Ok(Ok(())))
}

async fn serve(
    app: &Arc<App>,
    authn: &Identity,
    bytes: &[u8],
    new_chat: &mut bool,
    detach: Option<Arc<crate::chat_detach::Detach>>,
) -> Outcome {
    let started_at = crate::identity::now_ms();
    let Some(data_dir) = app.config.data_dir.clone() else {
        return Outcome::Defer("no-data-dir");
    };
    let Ok(user_dir) = server_projects::store::user_dir(&data_dir, &authn.user.id) else {
        return Outcome::Defer("user-dir");
    };
    // Core makes the workspace (and runs the legacy claim) on a first turn; the native turn only
    // runs in one that is already there (the turn state is saved into it).
    if !user_dir.is_dir() {
        return Outcome::Defer("user-dir-absent");
    }
    let Ok(raw_str) = std::str::from_utf8(bytes) else {
        return Outcome::Defer("body-utf8");
    };
    let Ok(body) = wtf16::parse(raw_str) else {
        return Outcome::Defer("body-json");
    };
    if !body.is_object() {
        return Outcome::Defer("body-shape");
    }
    // Per-chat model choice (`perChatModel`, chat_model.rs): the body's `routing` / `model` outrank the
    // project's. Off, the fields are not read at all (today's behaviour).
    let choice = if app.config.per_chat_model {
        match chat_model::parse(&body) {
            Ok(choice) => choice,
            Err(chat_model::Invalid) => return Outcome::Response(chat_model::invalid_response()),
        }
    } else {
        Choice::Inherit
    };
    // port-18: the Compact action (chat.cjs `body.compactOnly`). Prepared here as core prepares it:
    // the replay gets no new user turn, no source wait, no stored frame, no Automatic tool additions,
    // no tool gate, no Code route note, no `sources` event and no record; the executor then forces the
    // context fit and ends with `done` (chat_turn::native, as for a turn core hands off). Core's
    // refusals (no chat id, a Diary space, a pinned Skill) and a `compactOnly` that is truthy but not
    // `true` (core gates on truthiness but hands off `=== true`) stay core's.
    let compact = body.get("compactOnly").truthy();
    if compact && body.get("compactOnly") != &JValue::Bool(true) {
        return Outcome::Defer("compact-shape");
    }
    if compact && !body.get("chatId").truthy() {
        return Outcome::Defer("compact-refusal");
    }
    if body.get("skillId").truthy() {
        return Outcome::Defer("skills");
    }
    // chatId must be nullish or string (rust-chat-native.cjs `chat-id` refusal).
    let raw_chat_id = body.get("chatId");
    if !raw_chat_id.is_nullish() && raw_chat_id.as_str().is_none() {
        return Outcome::Defer("chat-id");
    }
    let space = body.get("spaceId");
    if !space.is_nullish() && space.as_str().is_none() {
        return Outcome::Defer("space");
    }
    if space.as_str().is_some_and(|s| s.starts_with("diary")) {
        return Outcome::Defer("diary");
    }
    // chat.cjs: `(!message && !body.compactOnly) || typeof message !== 'string'` refuses; a compaction
    // may carry an empty message.
    let Some(message) = body
        .get("message")
        .as_str()
        .filter(|m| compact || !m.is_empty())
    else {
        return Outcome::Defer("message");
    };

    // 1. Check feature flags & deployment settings.
    let a = Arc::clone(app);
    let flags_and_settings = tokio::task::spawn_blocking(move || {
        let flags = read_chat_flags(&a)?;
        // multimodal-rag.cjs `enabled`: /^(1|true|on|yes)$/i on the trimmed value. port-21: any set
        // value counts as on here, since the native multimodal path only adds deferrals (a
        // project that may have a RAG index stays core's), so a value core reads as off is safe.
        let multimodal = std::env::var_os("NOEVIA_MULTIMODAL_RAG").is_some();
        let settings = settings_rows(&a)?;
        Some((flags, multimodal, settings))
    })
    .await;
    let Ok(Some((
        (
            chat_framing,
            brain_context,
            step_supervision,
            tool_gate,
            routing_modes,
            system_one,
            provenance,
        ),
        multimodal_enabled,
        (effort_default, sampling_presets),
    ))) = flags_and_settings
    else {
        return Outcome::Defer("flags");
    };
    // Step supervision is not a defer (noevia-rs#681 PB13). Core asks its supervisor after a tool round
    // through the stateless `supervise` op, which the executor already names and asks for a turn core hands
    // off (rust-chat-native.cjs: `supervise: true` when features.stepSupervision is on). So the frame says
    // `supervise: true` below, as core's does. A Diary space (never supervised in core) is deferred above;
    // a flag read that fails defers as `flags`.
    // Tool gate, routing modes and System One routing (noevia-rs#684, port-6d) are not blanket defers
    // any more: each is checked where core runs it (routing modes after the project, System One in the
    // Automatic classification, the tool gate on the resolved tools), and only the parts that need a
    // decision-service call (or a route card) still defer, each with its own reason.

    // Check inference machines: if any chat role is assigned to a remote machine, defer to Core.
    let Ok(machines_state) = crate::machine_service::read(app).await else {
        return Outcome::Defer("machines");
    };
    for role in ["fast", "smart", "code", "creative", "vision"] {
        if !crate::inference_machines::target(&machines_state, role).is_null() {
            return Outcome::Defer("machines");
        }
    }

    // Check default provider deployment (must be local default without bearer auth key, matching
    // rust-chat-native.cjs `provider-key` refusal, unless this front serves the key: R2 below).
    let mut dep = crate::provider_deployment::deployment_from(|k| std::env::var(k).ok());
    if let Some(router) = app.config.maint.router.as_ref() {
        dep.base_url = router.base().to_owned();
        if app.config.sizing.kind() == server_stats::Kind::LlamaCpp {
            dep.kind = "llamacpp".to_owned();
            dep.manager_enabled = true;
        }
    }
    // noevia#2996 R2: with NOEVIA_RUST_CHAT_PROVIDERS on, a deployment that has a key is this front's
    // when it is not external and the engine address is its own (chat_provider.rs `default_key_served`);
    // the executor then sends the key (chat_provider.rs `DefaultKey`). Otherwise core keeps it, as before.
    #[cfg(feature = "rust-storage-reads")]
    let key_served = crate::chat_provider::default_key_served(
        app.config.chat_providers == crate::chat_native::ChatProviders::On,
        &dep.base_url,
        |k| std::env::var(k).ok(),
    );
    #[cfg(not(feature = "rust-storage-reads"))]
    let key_served = false;
    if !dep.key.is_empty() && dep.key.as_str() != "local" && !key_served {
        return Outcome::Defer("provider-key");
    }

    // 2. Read account workspace files fresh (fail closed on I/O errors).
    let explicit_project_id = body.get("projectId").as_str().map(str::to_owned);
    if body.get("projectId").truthy() && explicit_project_id.is_none() {
        return Outcome::Defer("project-id");
    }
    let chat_id_str = raw_chat_id.as_str().map(str::to_owned);
    let space_str = space.as_str().map(str::to_owned);
    let ud = user_dir.clone();
    let uid = authn.user.id.clone();
    let msg_owned = message.to_owned();
    // port-22: the project-image search native prepare asks itself (NOEVIA_RUST_CHAT_PREPARE_IMAGES=1).
    let image_search = app
        .config
        .chat_prepare_images
        .clone()
        .map(|r| (r, Arc::clone(app), tokio::runtime::Handle::current()));
    let no_images_proven = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let proven_out = Arc::clone(&no_images_proven);
    let ws_loaded = tokio::task::spawn_blocking(move || {
        let read_opt = |name: &str| -> Result<Option<Vec<u8>>, &'static str> {
            match std::fs::read(ud.join(name)) {
                Ok(b) => Ok(Some(b)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(_) => Err("workspace-io"),
            }
        };
        let instructions = read_opt("account-instructions.json")?;
        let memory = read_opt("account-memory.json")?;
        let free_chats = match std::fs::read(ud.join(server_projects::chats::FREE_CHATS_FILE)) {
            Ok(b) => chat_prepare::js::parse_file(&b),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(JValue::Arr(Vec::new())),
            Err(_) => None,
        };
        if free_chats.is_none() && chat_framing {
            return Err("free-list");
        }
        let projects_doc =
            server_projects::store::read_json(&ud.join(server_projects::store::PROJECTS_FILE))
                .map_err(|_| "project-store")?;
        let find_project = |pid: &str| -> Option<JValue> {
            let JValue::Arr(list) = projects_doc.as_ref()?.get("projects") else {
                return None;
            };
            list.iter()
                .find(|p| p.get("id").as_str() == Some(pid))
                .cloned()
        };
        let mut new_project_chat = false;
        let (project, explicit_project) = if let Some(pid) = explicit_project_id.as_deref() {
            match find_project(pid) {
                Some(p) => (Some(p), true),
                None => return Ok(WorkspaceLoad::ProjectNotFound),
            }
        } else if space_str.as_deref() == Some("free") {
            let ctx_id = chat_id_str
                .as_deref()
                .and_then(|c| retrieval::chat_project_id(&JValue::Str(c.to_owned())));
            match ctx_id.as_deref().and_then(find_project) {
                Some(p) => (Some(p), false),
                None => (None, false),
            }
        } else {
            (None, false)
        };
        if let Some(p) = &project {
            if p.get("id").as_str() == Some(retrieval::DIARY_EXTRAS_PROJECT) {
                return Err("diary");
            }
            // chat.cjs `if (project && !chatId)` (chatId = body.chatId || null): an id-less project
            // chat gets a new chat-list entry (`saveChats`), made at the end, once the turn is staged.
            new_project_chat = explicit_project && chat_id_str.as_deref().is_none_or(str::is_empty);
            // port-21: a compaction in a project holding images stays core's (its vision step runs
            // with compactOnly, which the native images step does not cover).
            if compact && matches!(p.get("assets"), JValue::Arr(a) if !a.is_empty()) {
                return Err("compact-assets");
            }
            // port-18: a compaction's knowledge files are read for its empty message and placed in the
            // system message (chat.cjs `filesBlock && (!chatAttachments || body.compactOnly)`): core's.
            if compact && matches!(p.get("files"), JValue::Arr(f) if !f.is_empty()) {
                return Err("compact-files");
            }
        }
        // Check retrieval if project has files.
        let search = |pid: &str| -> bool {
            image_search.as_ref().is_some_and(|(r, a, handle)| {
                handle.block_on(r.no_images(a, &uid, pid, &msg_owned))
            })
        };
        let probe = ImageProbe::new(&search);
        let retrieval = match &project {
            Some(p) => {
                prepare_project_files_with(&ud, p, &msg_owned, &uid, multimodal_enabled, &probe)?
            }
            None => None,
        };
        proven_out.store(probe.proven(), std::sync::atomic::Ordering::SeqCst);
        // Check tombstones: a tombstoned chat id stays on Core.
        if let Some(cid) = chat_id_str.as_deref().filter(|c| !c.is_empty()) {
            let safe = chat_turn::after::safe_chat_id(cid);
            if !safe.is_empty()
                && server_projects::transcript::tombstoned(&ud, &safe).unwrap_or(false)
            {
                return Err("deleted");
            }
        }
        let roles = crate::auto_roles_routes::read_roles(&ud);
        Ok(WorkspaceLoad::Loaded {
            instructions,
            memory,
            free_chats: free_chats.unwrap_or_else(|| JValue::Arr(Vec::new())),
            project,
            explicit_project,
            retrieval: retrieval.map(Box::new),
            roles,
            new_project_chat,
        })
    })
    .await;

    enum WorkspaceLoad {
        ProjectNotFound,
        Loaded {
            instructions: Option<Vec<u8>>,
            memory: Option<Vec<u8>>,
            free_chats: JValue,
            project: Option<JValue>,
            explicit_project: bool,
            retrieval: Option<Box<PreparedRetrieval>>,
            roles: JValue,
            new_project_chat: bool,
        },
    }

    let (
        instructions_bytes,
        memory_bytes,
        free_chats,
        project,
        explicit_project,
        ret_opt,
        roles,
        new_project_chat,
    ) = match ws_loaded {
        Ok(Ok(WorkspaceLoad::ProjectNotFound)) => {
            return Outcome::Response(json_error(StatusCode::NOT_FOUND, "no such project"));
        }
        Ok(Ok(WorkspaceLoad::Loaded {
            instructions,
            memory,
            free_chats,
            project,
            explicit_project,
            retrieval,
            roles,
            new_project_chat,
        })) => (
            instructions,
            memory,
            free_chats,
            project,
            explicit_project,
            retrieval,
            roles,
            new_project_chat,
        ),
        Ok(Err(reason)) => return Outcome::Defer(reason),
        Err(_) => return Outcome::Defer("workspace-task"),
    };
    *new_chat = new_project_chat;
    // The new chat's id, as chat.cjs makes it right after the project is known; the frame's chat id,
    // context id, chat key and the meta event carry it (chat.cjs `chatId`), while what core reads from
    // `body.chatId` (title, record, the turn fence, the write-tools check) still sees none.
    let new_chat_id = new_project_chat
        .then(|| server_projects::chats::new_project_chat_id(crate::identity::now_ms()));

    // port-11: a project's image assets. Only a turn that attaches none of them is native (it reads
    // no asset file); every other case stays on core with its own reason (see `unattached_images`).
    if body.get("turnImageIds") != &JValue::Undefined
        && !valid_turn_image_ids(body.get("turnImageIds"))
    {
        return Outcome::Defer("turn-images");
    }
    if let Some(p) = &project {
        let proven = no_images_proven.load(std::sync::atomic::Ordering::SeqCst);
        if let Err(reason) =
            unattached_images_probed(p, &body, multimodal_enabled, &user_dir, proven)
        {
            return Outcome::Defer(reason);
        }
    }

    // Check project provider: only default provider is covered natively.
    if let Some(p) = &project {
        if let Some(pid) = non_nullish_str(p.get("providerId")) {
            if pid != dep.id {
                return Outcome::Defer("provider");
            }
        }
    }

    // Shared Code context tasks (if project enables sharedContext).
    let code_tasks: Vec<JValue> = if let Some(p) = &project {
        if chat_prepare::shared::read(p).0 {
            match load_project_code_tasks(app, &user_dir, p).await {
                Some(tasks) => tasks,
                None => return Outcome::Defer("shared-context"),
            }
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    // Check confirmed chat frame.
    let project_for_prep = ret_opt
        .as_ref()
        .map(|r| &r.loaded.project)
        .or(project.as_ref());
    if project_for_prep.is_some() && user_dir.join("skill-history.json").exists() {
        return Outcome::Defer("skills-ledger");
    }
    if ret_opt
        .as_ref()
        .is_some_and(|r| !r.coverage_warning.is_empty())
    {
        return Outcome::Defer("files-partial");
    }
    let stored_frame = frame::chat_frame(&frame::FrameTurn {
        compact_only: compact,
        diary_space: false,
        lookup: Some(frame::Lookup {
            enabled: chat_framing,
            chat_id: raw_chat_id.as_str(),
            project_id: project_for_prep.and_then(|p| p.get("id").as_str()),
            project: project_for_prep.unwrap_or(&JValue::Null),
            free_chats: &free_chats,
        }),
    });
    if stored_frame.is_some() && brain_context {
        return Outcome::Defer("brain-context");
    }

    // 3. Model & role selection (Automatic vs Manual).
    let mut catalogue = served_catalogue_and_loaded(app).await;
    let mut cat_jvalue = catalogue
        .as_ref()
        .map_or(JValue::Null, EngineCatalogue::as_jvalue);
    // Precedence: the chat's own choice, then the project's, then the account default (Auto for a
    // free chat). `chat_manual` is the model the chat chose and the catalogue serves; `chat_gone` one
    // it chose that is no longer served: Auto answers for it, with a visible note, never a 409.
    let mut chat_manual: Option<String> = None;
    let mut chat_gone: Option<(String, &'static str)> = None;
    let wants_auto = match &choice {
        Choice::Inherit => {
            project_for_prep.is_none_or(|p| p.get("routing").as_str() == Some("auto"))
                && roles.truthy()
        }
        // Auto chosen on the chat is true Auto, even where the project holds a manual model. With Auto
        // not set up (no roles saved) it is an inherited Auto's turn: the manual default answers (the
        // project's own model is not what the chat chose), never a 400.
        Choice::Auto => roles.truthy(),
        Choice::Manual(m) => {
            // The same guard, and the same 409, as a project's manual model.
            if let Some(refusal) = non_chat_model_refusal(app, catalogue.as_ref(), m) {
                return Outcome::Response(refusal);
            }
            // Only a chat that names an unloaded preset asks whether its file is there, and only the
            // cached scan answers (never a wait on the model manager).
            if mark_missing_file(app, catalogue.as_mut(), m) {
                cat_jvalue = catalogue
                    .as_ref()
                    .map_or(JValue::Null, EngineCatalogue::as_jvalue);
            }
            if let Some(why) = chat_model_fallback_why(&cat_jvalue, m) {
                chat_gone = Some((m.clone(), why));
                // With Auto not set up, the manual default below answers instead.
                roles.truthy()
            } else {
                chat_manual = Some(m.clone());
                false
            }
        }
    };
    // #778 routing modes (chat.cjs:957-1027, noevia-web#337): an Automatic turn with a mode in force is routed by
    // chat-prepare's `Modes` (resolveRoute in chat.cjs's order, every seam answered below in [`route_modes`]). A
    // route kept local is served here, with core's codes-only `routing` decision-log entry, its `[routing]` line
    // and the meta event's `routing`; core's refusals (a cloud mode with no cloud provider, nothing local to keep
    // it on) are answered here. A cloud route, the sensitivity check (a decision call core would make again) and
    // the routing question still go to core, each with its own reason; a setting that cannot be read defers
    // (`routing-modes-read`, fail closed: core would read it as "not chosen").
    let mut routed: Option<Routed> = None;
    if routing_modes && wants_auto {
        let dd = data_dir.clone();
        let uid = authn.user.id.clone();
        let a = Arc::clone(app);
        let default_id = dep.id.clone();
        let read = tokio::task::spawn_blocking(move || {
            let root = server_routing_mode::storage::Root::open(&dd).ok()?;
            let setting = root
                .read(&uid, &std::sync::atomic::AtomicBool::new(false))
                .ok()?;
            let allowed = a
                .writes
                .writer()
                .ok()?
                .read(server_routing_mode::allowed)
                .ok()?;
            let row = cloud_row(&a, &dd, &uid, &setting.provider, &default_id);
            Some((setting, allowed, row))
        })
        .await;
        let Ok(Some((setting, allowed, row))) = read else {
            return Outcome::Defer("routing-modes-read");
        };
        let project_json = project_for_prep.unwrap_or(&JValue::Null);
        let attachments = chat_prepare::modes::attachment_names(project_json).ok();
        let history_json = modes_history(&history::map_history(body.get("history"), HISTORY_CAP));
        let turn = chat_prepare::modes::ModesTurn {
            wants_auto,
            project: project_json,
            list_project: explicit_project,
            chat_id: raw_chat_id,
            space_id: space,
            message,
            attachments: attachments.as_deref(),
            history: &history_json,
            compact_only: compact,
            default_provider_id: &dep.id,
            diary_project_id: retrieval::DIARY_EXTRAS_PROJECT,
            user: true,
            open_choice: true,
        };
        let seams = ModesSeams {
            settings: routing_settings(&setting, project_for_prep, &allowed),
            project_chats: project_json.get("chats"),
            free_chats: &free_chats,
            row: row.as_ref(),
            roles: &roles,
        };
        match route_modes(turn, &seams) {
            Ok(r) => routed = r,
            Err(RouteExit::Defer(reason)) => return Outcome::Defer(reason),
            Err(RouteExit::Refused(refusal, logged)) => {
                // chat.cjs logs the cancelled route before its 409; a new project chat's refusal is core's
                // (try_serve), which logs it itself.
                if let (Some((entry, line)), false) = (logged, new_project_chat) {
                    println!("{line}");
                    crate::chat_framing_native::decision_log(&data_dir, "routing", &entry);
                }
                let status = StatusCode::from_u16(refusal.status).unwrap_or(StatusCode::CONFLICT);
                return Outcome::Response(json_error(status, &refusal.error));
            }
        }
    }
    let mut routed_role: Option<Role> = None;
    let mut routing_decision: Option<JValue> = None;
    // Text-free decision-log entries core writes for this turn (decision-log.cjs record), written once the
    // turn is served natively (a later defer leaves them to core, which writes its own).
    let mut decision_logs: Vec<(&'static str, JValue)> = Vec::new();
    let mut model: String;
    let mut route_source: &'static str;
    // port-20: what core's routeSource reads, kept so the #1550 move can work it out again for the
    // moved role: the decision service's routingDecision (or none), whether the precheck answered,
    // the classified role.
    let mut source_inputs: Option<(Option<JValue>, bool, Role)> = None;
    // Lines core writes to stdout on this turn's path ([tools] move), written once the turn is served.
    let mut pending_lines: Vec<String> = Vec::new();
    // chat.cjs writes the routing entry and its `[routing]` line before the route is classified.
    let route_target = routed.map(|r| {
        decision_logs.push(("routing", r.log));
        pending_lines.push(r.line);
        r.target
    });

    // #3505: the roles that fell back to a served model this turn (the stored roles stay as saved).
    let mut fallbacks: Vec<Fallback> = Vec::new();
    // The roles the turn really routes with when some fell back, handed to the model decider in the
    // frame (`autoRoles`) so it never picks a role whose saved model is gone.
    let mut frame_roles: Option<JValue> = None;
    if wants_auto {
        if !roles.truthy() {
            return Outcome::Response(json_error(
                StatusCode::BAD_REQUEST,
                "Auto routing is not configured yet — pick Fast and Smart models in the model popup first.",
            ));
        }
        // #3505: a role whose model is gone answers with a served chat model (the stored roles stay
        // as they are); only when no served chat model exists does the 409 stand.
        let (creative_gone, roles) = match substitute_gone_roles(app, &roles, &cat_jvalue).await {
            Err(reason) => return Outcome::Defer(reason),
            Ok(Substitution::Stale(gone)) => {
                if let Ok(Some(err_msg)) = stale_roles_error(&gone) {
                    return Outcome::Response(stale_roles_response(&err_msg, &gone));
                }
                (false, roles.clone())
            }
            Ok(Substitution::Roles {
                roles: r,
                fallbacks: done,
                creative_gone,
            }) => {
                // The model decider chooses among these, never among a model that is gone.
                if !done.is_empty() || creative_gone {
                    let mut effective = r.clone();
                    if creative_gone {
                        effective = without_creative(effective);
                    }
                    frame_roles = Some(effective);
                }
                fallbacks = done;
                (creative_gone, r)
            }
        };
        // System One (system-one-router.cjs classifyWithDetails, features.systemOneRouting): with a
        // backend and Fast + Smart set, a plainly simple ask goes Fast with no call (precheck); any other
        // message asks the decision service (chat_decision_native, port-6e) with core's sealed deadline, and a
        // service that does not answer falls back to the auto router, as core does.
        let decision_cfg = if system_one {
            match read_decision(app).await {
                Some((Some(b), t)) => Some((b, t)),
                // No shared decision backend (only COWORK_SYSTEM_ONE_URL's own, or none) or a read error.
                _ => return Outcome::Defer("system-one"),
            }
        } else {
            None
        };
        let s1_wording = decision_cfg.as_ref().map(|(b, _)| JValue::from(b.wording));
        let backend_id = JValue::from("decision-service");
        let s1 = chat_prepare::system_one::Router {
            roles: &roles,
            enabled: system_one,
            backend: s1_wording
                .as_ref()
                .map(|w| chat_prepare::system_one::Backend {
                    id: &backend_id,
                    wording: w,
                }),
            precheck: true,
            // noevia-rs#687: core main's sealed deadline (env-only, read at startup), not the
            // decision settings' timeoutMs (that one is still the tool gate's).
            deadline_ms: app.config.system_one_deadline_ms,
            service_model: crate::chat_decision_native::REPORTED_MODEL,
        };
        let mut decided: Option<(chat_prepare::roles::Classification, JValue)> = None;
        // A skipped classifier's text-free entry (core records it after System One's route entry).
        let mut classifier_log: Option<JValue> = None;
        let (fallback_reason, simple) = match s1.start(message) {
            chat_prepare::system_one::Start::Fallback(r) => (r, None),
            chat_prepare::system_one::Start::Simple(c) => ("", Some(c)),
            chat_prepare::system_one::Start::Decide(request) => {
                let Some((backend, _)) = &decision_cfg else {
                    return Outcome::Defer("system-one");
                };
                let result =
                    match crate::chat_decision_native::system_one_decide(backend, &request).await {
                        Ok(r) => r,
                        Err(u) => return Outcome::Defer(u.0),
                    };
                // An answer the service did not give falls back to the auto router; its Ask is the
                // classifier model call (port-22, chat_classify_native), asked here once as core does.
                let role = match s1.accepted(&result) {
                    Some(r) => r,
                    None => match router::rules(&roles, message) {
                        router::Rules::Role(r) => r,
                        router::Rules::Ask { with_code } => {
                            match crate::chat_classify_native::classify(
                                app,
                                &dep.base_url,
                                &roles,
                                message,
                                with_code,
                            )
                            .await
                            {
                                Ok((r, entry)) => {
                                    classifier_log = entry;
                                    r
                                }
                                Err(u) => return Outcome::Defer(u.0),
                            }
                        }
                    },
                };
                decided = Some((s1.decided(&result, role), result));
                ("", None)
            }
        };
        // Rules::Ask: core asks the Fast model to classify the turn (port-22, chat_classify_native).
        let mut role = if let Some(c) = &simple {
            c.role
        } else if let Some((c, _)) = &decided {
            c.role
        } else {
            match router::rules(&roles, message) {
                router::Rules::Role(r) => r,
                router::Rules::Ask { with_code } => {
                    match crate::chat_classify_native::classify(
                        app,
                        &dep.base_url,
                        &roles,
                        message,
                        with_code,
                    )
                    .await
                    {
                        Ok((r, entry)) => {
                            classifier_log = entry;
                            r
                        }
                        Err(u) => return Outcome::Defer(u.0),
                    }
                }
            }
        };
        let classified_role = role;
        if !roles.get(role.as_str()).truthy() {
            role = if roles.get("smart").truthy() {
                Role::Smart
            } else {
                Role::Fast
            };
        }
        if !creative_gone
            && sampling::creative_route(Some(role.as_str()), message, &roles)
            && creative_move_is_free(&roles, role, &cat_jvalue).unwrap_or(false)
        {
            role = Role::Creative;
        }
        let Some(chosen) = roles.get(role.as_str()).as_str().filter(|s| !s.is_empty()) else {
            return Outcome::Response(json_error(
                StatusCode::BAD_REQUEST,
                "Auto routing is not configured yet — pick Fast and Smart models in the model popup first.",
            ));
        };
        routed_role = Some(role);
        // routingDecision with effectiveRole the routed role (chat.cjs after the creative move), and
        // core's routeSource (system-one-router.cjs): a moved role is `default`; an accepted legacy
        // answer (the precheck) is `default`; disabled / no-backend / missing-roles is
        // `decision_model_unavailable`.
        let was_simple = simple.is_some();
        source_inputs = Some((
            decided.as_ref().map(|(c, _)| c.decision.clone()),
            was_simple,
            classified_role,
        ));
        if let Some((c, result)) = decided {
            decision_logs.push((
                "route",
                crate::chat_decision_native::system_one_log(&c.decision, &result),
            ));
            route_source =
                crate::chat_decision_native::route_source(&c.decision, classified_role == role);
            routing_decision = Some(with_effective_role(c.decision, role));
        } else {
            routing_decision = Some(match simple {
                Some(c) => {
                    decision_logs.push((
                        "route",
                        JValue::obj([
                            ("selected", JValue::from("fast")),
                            ("options", JValue::Num(js_len(c.decision.get("offered")))),
                            ("margin", JValue::Null),
                            ("ms", JValue::Num(0.0)),
                            ("fellBack", JValue::Null),
                            ("cause", JValue::Null),
                            ("precheck", JValue::Bool(true)),
                        ]),
                    ));
                    with_effective_role(c.decision, role)
                }
                None => s1.fallback(fallback_reason, role).decision,
            });
            route_source = route_source_for(classified_role == role, was_simple);
        }
        if let Some(entry) = classifier_log {
            decision_logs.push(("route", entry));
        }
        set_fallbacks(&mut routing_decision, &fallbacks);
        // core main chat.cjs (969e51d): each Automatic turn logs who chose the route and the decision
        // call's milliseconds, nothing else (no content), so the live proof can measure its p95.
        println!("{}", route_line(route_source, routing_decision.as_ref()));
        model = chosen.to_owned();
    } else {
        route_source = "manual";
        let project_model = chat_manual.clone().or_else(|| {
            // A chat on Auto (with Auto not set up) does not take the project's model, and a project on
            // Auto holds no manual pick: the model its picker left behind is not used.
            if matches!(choice, Choice::Auto) {
                return None;
            }
            project_for_prep
                .and_then(server_projects::config::manual_model)
                .map(str::to_owned)
        });
        if let Some(pm) = project_model {
            if let Some(refusal) = non_chat_model_refusal(app, catalogue.as_ref(), &pm) {
                return Outcome::Response(refusal);
            }
            model = pm;
        } else {
            let Some(loaded) = app
                .config
                .maint
                .last_loaded()
                .or_else(|| catalogue.as_ref().and_then(|c| c.first_loaded.clone()))
            else {
                return Outcome::Response(json_error(
                    StatusCode::BAD_REQUEST,
                    "no model selected and none loaded — pick one in the model popup",
                ));
            };
            model = loaded;
        }
    }

    // Context: High long-profile pick (#1079).
    let mut context_switch = false;
    let mut context_profile: Option<&'static str> = None;
    if project_for_prep.is_some_and(chat_prepare::reroute::context_high) {
        let pairs_owned = catalogue
            .as_ref()
            .map(EngineCatalogue::long_pairs)
            .unwrap_or_default();
        let pairs: Vec<long_profile::Pair> = pairs_owned
            .iter()
            .map(|(b, l)| long_profile::Pair {
                base: b.clone(),
                long: l.clone(),
            })
            .collect();
        let picked = long_profile::pick(&model, long_profile::Profile::High, &pairs);
        context_profile = Some(if picked.long { "high" } else { "low" });
        if picked.long && picked.model != model {
            let long_loaded = catalogue
                .as_ref()
                .and_then(|c| c.rows.iter().find(|r| r.name == model))
                .is_some_and(|r| r.long_loaded);
            context_switch = !long_loaded;
            model = picked.model;
        }
    }

    // 4. Toolbox catalogue & offer (must be ready; write tools defer to Core for fence/grant safety).
    let Some(cat) = load_full_catalogue(app).await else {
        return Outcome::Defer("catalogue");
    };
    // The Nextcloud credential check runs beside the connected-boxes read, and only when a Nextcloud box could be
    // offered (#3492; Node tests it only when one is a candidate).
    let wanted = nextcloud_wanted(
        &cat,
        project_for_prep.unwrap_or(&JValue::Null),
        body.get("turnToolboxes"),
        compact,
    );
    let (connected, nextcloud_usable) = tokio::join!(
        connected_boxes(app, authn),
        nextcloud_usable_for(app, authn, &cat, wanted)
    );
    let mapped_history = history::map_history(body.get("history"), HISTORY_CAP);
    let known_tool =
        |name: &str| PRIVATE_CORE_TOOLS.contains(&name) || cat.boxes.iter().any(|b| b.offers(name));
    let carry_orphan = |name: &str| is_public_tool_name(Some(name), &cat.boxes);
    let is_write = |name: &str| {
        chat_prepare::toolboxes::never_standing(name)
            || cat.writes.contains(name)
            || !cat.boxes.iter().any(|b| b.offers(name))
    };
    // The turn's tool closures (ToolTurn, Writes) are not Send: they live only in this block, so the
    // decision call below holds none of them.
    // As a closure so the #1550 move can offer again for the moved model (chat.cjs `resolveFor(model)`).
    let offer_for = |model: &str| {
        let writes_ctx = Writes::new(&cat.boxes, &is_write);
        let account_ready = |_id: &str| false;
        let automatic_ready = |b: &Toolbox| toolbox_ready(b, &cat.oauth_ids, nextcloud_usable);
        let tool_turn = ToolTurn {
            project: project_for_prep.unwrap_or(&JValue::Null),
            diary_extras_id: Some(retrieval::DIARY_EXTRAS_PROJECT),
            message,
            history: &mapped_history,
            turn_toolboxes: body.get("turnToolboxes"),
            // noevia-rs#924: the composer's Web chip (`webChip`, a boolean the web client sends on every
            // turn). OFF removes every web box, even a saved one; missing or not a boolean = an older client.
            web_chip: body.get("webChip").as_bool(),
            compact_only: compact,
            boxes: &cat.boxes,
            connected: &connected,
            diary_enabled: authn.user.diary_enabled,
            oauth_ids: &cat.oauth_ids,
            account_ready: &account_ready,
            automatic_ready: &automatic_ready,
            writes: &writes_ctx,
            local: true,
            strip_private: false,
            cloud_ungranted: false,
        };
        let sel = offer::select(&tool_turn);
        let app_for_policy = Arc::clone(app);
        let user_for_policy = authn.user.id.clone();
        let policy_blocks = move |name: &str, write: bool| {
            crate::connector_routes::mode_of(&app_for_policy, &user_for_policy, name, write)
                == "block"
        };
        let no_prefill = |_m: &str, _s: Option<&str>| -> Option<f64> { None };
        let offered = match offer::offer(
            &tool_turn,
            &sel,
            OfferInput {
                ranked: None,
                model,
                prefill: &no_prefill,
                machine_scope: None,
                policy_blocks: &policy_blocks,
                template_gate: dep.manager_enabled && dep.kind == "llamacpp",
            },
        ) {
            Ok(o) => o,
            Err(_) => return Err("offer"),
        };

        // SECURITY/APPROVAL GUARD (port-6g): a turn offering a write or once-only tool runs natively only
        // with the turn fence core would have taken for it (rs#566, `turnFence` below, from core's own
        // registry); without a chat to fence it stays with core. Core keeps the grant registry and checks
        // every write against both at its execute bridge.
        let write_turn = !offered.writes.is_empty()
            || offered.active_tools.iter().any(|t| {
                t.get("function")
                    .get("name")
                    .as_str()
                    .is_some_and(chat_prepare::toolboxes::never_standing)
            });
        if write_turn && safe_chat_id(raw_chat_id.as_str().unwrap_or("")).is_empty() {
            return Err("write-tools");
        }
        if offered.routing.narrowed {
            return Err("narrowed");
        }
        // Tool gate (tool-gate.cjs evaluate, features.toolGate) on the tools this request resolves: with none
        // it answers 'none' at once and logs `no-tools`. With tools it runs its rules and then the decision
        // service (chat_decision_native, port-6e); a read it decides on goes to the executor in the frame's
        // `gate` (tool_choice, or the prefetch before the model), as rust-chat-native.cjs preparedTurn
        // carries it. A decision on an Automatic turn with Tools: Automatic runs the #1550 move to a
        // tool-capable role (chat_tool_move_native, port-20) and offers again for the moved model; a
        // prefetch on a framed chat (the framing reasoner's condense) stays with core.
        // The route note either way (#1786 gateNone), so nothing that borrows the turn's tool closures is
        // held across the decision call below.
        let route_note_none = offered.route_note(&tool_turn, &sel, true);
        let route_note_some = offered.route_note(&tool_turn, &sel, false);
        // noevia-rs#920: the Diary grounding line, kept unless the gate runs a Diary tool on this turn.
        let grounding = offered.diary_grounding(&tool_turn);
        Ok::<_, &'static str>((
            offered,
            route_note_none,
            route_note_some,
            write_turn,
            grounding,
        ))
    };
    let (mut offered, mut route_note_none, mut route_note_some, mut write_turn, mut grounding) =
        match offer_for(&model) {
            Ok(o) => o,
            Err(r) => return Outcome::Defer(r),
        };
    let mut gate_frame: Option<JValue> = None;
    let mut gate_none = false;
    // The tool the gate prefetches or requires (noevia-rs#920: a Diary one drops the grounding line).
    let mut gate_tool: Option<String> = None;
    // chat.cjs: `toolGate && !body.compactOnly ? evaluate(...) : null` (no gate, no gate log).
    if tool_gate && !compact {
        if offered.resolved.tools.is_empty() {
            gate_none = true;
            decision_logs.push((
                "tool-gate",
                JValue::obj([
                    ("event", JValue::from("decision")),
                    ("source", JValue::from("none")),
                    ("tool", JValue::from("none")),
                    ("mode", JValue::Null),
                    ("confidence", JValue::Null),
                    ("offered", JValue::Num(0.0)),
                    ("ms", JValue::Num(0.0)),
                    ("reason", JValue::from("no-tools")),
                ]),
            ));
        } else {
            let Some((backend, timeout)) = read_decision(app).await else {
                return Outcome::Defer("decision-read");
            };
            let read_only = |n: &str| !is_write(n) && !offered.writes.iter().any(|w| w == n);
            let cfg = crate::chat_decision_native::GateConfig {
                backend: backend.as_ref(),
                timeout_ms: &timeout,
                bias: frame::gate_bias(stored_frame.as_ref()),
            };
            let gate = match crate::chat_decision_native::gate_evaluate(
                message,
                &offered.resolved.tools,
                &read_only,
                &cfg,
            )
            .await
            {
                Ok(g) => g,
                Err(u) => return Outcome::Defer(u.0),
            };
            match &gate.decision {
                None => gate_none = true,
                Some(d) => {
                    let null = JValue::Null;
                    if chat_prepare::reroute::tool_move_applies(&chat_prepare::reroute::MoveTurn {
                        project: project_for_prep.unwrap_or(&null),
                        wants_auto,
                        // Never true here: a compaction skips the whole gate block (port-18).
                        compact_only: compact,
                        route_row: false,
                        default_provider: true,
                        // `typeof modelManager?.props === 'function'`: the llama.cpp manager only.
                        local_tools_gate: dep.manager_enabled && dep.kind == "llamacpp",
                        gate_needs_tool: true,
                    }) {
                        // Context: High: core moves first and picks the long profile for the moved
                        // model; native picked it before the offer, so that order stays with core.
                        if context_profile.is_some() {
                            return Outcome::Defer("tool-move-long");
                        }
                        let (Some(from), Some(inputs)) = (routed_role, source_inputs.as_ref())
                        else {
                            return Outcome::Defer("tool-move");
                        };
                        let Some(fresh) =
                            crate::chat_tool_move_native::fresh_roles(&user_dir).await
                        else {
                            return Outcome::Defer("tool-move-roles");
                        };
                        // #3505: the same substitutes as the pick, so the move never lands on a
                        // model that is gone (a gone Creative is left gone, never filled). What
                        // fell back joins the route's notes.
                        let sub = substitute_gone_roles(app, &fresh, &cat_jvalue).await;
                        // A substitution that cannot be computed (or no served chat model) never
                        // lets the raw roles reach the move: the turn goes to core instead.
                        let (fresh, effective) = match tool_move_roles(sub, &mut fallbacks) {
                            Ok(r) => r,
                            Err(reason) => return Outcome::Defer(reason),
                        };
                        if effective.is_some() {
                            frame_roles = effective;
                        }
                        let moved = match crate::chat_tool_move_native::route(
                            crate::chat_tool_move_native::gate(),
                            app.config.maint.router.as_ref(),
                            &model,
                            from,
                            &fresh,
                        )
                        .await
                        {
                            Ok(m) => m,
                            Err(u) => return Outcome::Defer(u.0),
                        };
                        if moved.rerouted {
                            let (Some(to), Ok(Some(line))) =
                                (moved.model.as_str(), moved.log_line())
                            else {
                                return Outcome::Defer("tool-move-input");
                            };
                            pending_lines.push(line);
                            model = to.to_owned();
                            routed_role = Some(moved.role);
                            routing_decision = routing_decision.map(|d| moved.decision(&d));
                            set_fallbacks(&mut routing_decision, &fallbacks);
                            route_source = source_after_move(inputs, moved.role);
                            (
                                offered,
                                route_note_none,
                                route_note_some,
                                write_turn,
                                grounding,
                            ) = match offer_for(&model) {
                                Ok(o) => o,
                                Err(r) => return Outcome::Defer(r),
                            };
                        }
                    }
                    let prefetch = d.get("mode").as_str() == Some("prefetch");
                    if prefetch && stored_frame.is_some() {
                        return Outcome::Defer("gate-reasoner");
                    }
                    let tool = d.get("tool").as_str().unwrap_or("");
                    gate_tool = Some(tool.to_owned());
                    let active = offered
                        .active_tools
                        .iter()
                        .any(|t| t.get("function").get("name").as_str() == Some(tool));
                    if active && !is_write(tool) && !offered.writes.iter().any(|w| w == tool) {
                        let mut g = vec![("tool".to_string(), JValue::from(tool))];
                        if prefetch && d.get("args").truthy() {
                            g.push(("prefetch".to_string(), d.get("args").clone()));
                        }
                        gate_frame = Some(JValue::Obj(g));
                    }
                }
            }
            decision_logs.push(("tool-gate", gate.log));
        }
    }

    // 5. Build system message and wire messages via `chat_prepare::prepare`.
    let zone = crate::chat_prepare_shadow::server_time_zone();
    let instructions = account::read(instructions_bytes.as_deref());
    let mem = memory::read(memory_bytes.as_deref());
    let mut trailing: Vec<(PartKind, String)> = Vec::new();
    if let Some(f) = &stored_frame {
        if let Some(p) = frame::frame_part(Some(f)) {
            trailing.push(p);
        }
    }
    // The project's (unattached) images, from the project the turn is prepared with.
    let asset_images = match project_for_prep
        .map(|p| unattached_images(p, &body, multimodal_enabled, &user_dir))
    {
        Some(Ok(images)) => images,
        Some(Err(reason)) => return Outcome::Defer(reason),
        None => None,
    };
    // With images, chat.cjs's vision step writes the Code route note after its own (below).
    if routed_role == Some(Role::Code) && !compact && asset_images.is_none() {
        trailing.push((PartKind::Other("codeRoute"), CODE_ROUTE_NOTE.to_string()));
    }
    let prepared_msgs = match prepare(&Turn {
        instructions: &instructions,
        memory: &mem,
        now_ms: started_at,
        time_zone: &zone,
        history: body.get("history"),
        history_cap: HISTORY_CAP,
        // A compaction's replay gets no new user turn.
        message: (!compact).then_some(message),
        carry_orphan_tool: &carry_orphan,
        known_tool: &known_tool,
        project: project_for_prep.map(|p| ProjectTurn {
            project: p,
            code_tasks: &code_tasks,
            files_block: ret_opt.as_ref().and_then(|r| r.files_block.as_deref()),
            not_ready: ret_opt.as_ref().map_or(&[], |r| r.not_ready.as_slice()),
            partial_reads: ret_opt.as_ref().map_or(&[], |r| r.partial_reads.as_slice()),
            skills: &[],
        }),
        trailing: &trailing,
    }) {
        Ok(p) => p,
        Err(_) => return Outcome::Defer("prepare-error"),
    };
    let mut wire_messages = prepared_msgs.messages;
    if let Some(images) = asset_images {
        match unattached_pass(
            images,
            wire_messages,
            routed_role == Some(Role::Code),
            message,
        ) {
            Some(wire) => wire_messages = wire,
            None => return Outcome::Defer("assets-pass"),
        }
    }

    // 6. Effort, thinkingOff, sampling, upstreamUrl, limitScope, chat & turn metadata.
    let project_ref = project_for_prep.unwrap_or(&JValue::Null);
    let project_effort = project_ref.get("reasoningEffort");
    let resolved_effort = effort::resolve_effort(project_ref, &effort_default);
    let role_str = routed_role.map(Role::as_str);
    let chosen_effort = if effort::valid_effort(project_effort) {
        resolved_effort
    } else {
        effort::effort_for_route(resolved_effort, role_str.filter(|_| wants_auto))
    };
    let kind_env = std::env::var("MODEL_MANAGER_KIND")
        .ok()
        .or_else(|| dep.manager_enabled.then(|| dep.kind.clone()));
    let base_env = std::env::var("INFERENCE_BASE_URL").ok().or_else(|| {
        app.config
            .maint
            .router
            .as_ref()
            .map(|r| r.base().to_owned())
    });
    // reasoning-effort.cjs localEngine(provider) reads core's default row, whose baseUrl is the
    // deployment's INFERENCE_BASE_URL (or LEMONADE_BASE_URL). The router base `dep` carries for the
    // engine calls can differ from it (no `/v1`), which kept a native Automatic Fast turn's thinking on
    // where core turns it off (port-6d sandbox). Only without that environment (tests) is `dep`'s own
    // row the one core would read.
    let core_row = if std::env::var("INFERENCE_BASE_URL")
        .ok()
        .or_else(|| std::env::var("LEMONADE_BASE_URL").ok())
        .is_some_and(|v| !v.is_empty())
    {
        crate::provider_deployment::deployment_from(|k| std::env::var(k).ok()).row()
    } else {
        dep.row()
    };
    let local_engine = effort::local_engine(
        &core_row,
        &effort::Engine {
            kind: kind_env.as_deref(),
            inference_base_url: base_env.as_deref(),
        },
    );
    let thinking_off =
        effort::fast_route_thinking_off(wants_auto, role_str, project_effort) && local_engine;
    let sampling_res = sampling::select(
        role_str,
        message,
        project_ref.get("sampling"),
        chat_prepare::route::sampling_auto_enabled(&sampling_presets),
    );
    let base_trimmed = dep
        .base_url
        .trim_end_matches('/')
        .strip_suffix("/v1")
        .unwrap_or_else(|| dep.base_url.trim_end_matches('/'));
    let upstream_url = format!("{base_trimmed}/v1/chat/completions");
    let manager_base = app
        .config
        .maint
        .router
        .as_ref()
        .map(|r| r.base().to_owned())
        .unwrap_or_else(|| dep.base_url.clone());
    let limit_scope = {
        let scope_json =
            serde_json::json!([dep.base_url, dep.key.as_str(), manager_base]).to_string();
        sha256_hex(scope_json.as_bytes())
    };
    let route_note = if gate_none {
        route_note_none
    } else {
        route_note_some
    };
    let route_note = offer::grounded_route_note(route_note, grounding, gate_tool.as_deref());

    // Recent writes fingerprints from history.
    let mut recent_writes: Vec<JValue> = Vec::new();
    for h in &mapped_history {
        if h.applied {
            let fp = JValue::from(chat_turn::gate::fingerprint(
                h.name.as_deref().unwrap_or(""),
                h.target.as_deref(),
                h.args.as_deref().unwrap_or(""),
            ));
            if !recent_writes.contains(&fp) {
                recent_writes.push(fp);
            }
        }
    }

    let null = JValue::Null;
    let new_chat_val = new_chat_id.clone().map(JValue::Str);
    let chat_id_val = new_chat_val.as_ref().unwrap_or(or_val(raw_chat_id, &null));
    let project_id_val = project_for_prep.map_or(&null, |p| p.get("id"));
    let project_id_owned = project_id_val.as_str().map(str::to_owned);
    let space_text = space.as_str().filter(|s| !s.is_empty());
    let grant_scope = match project_id_val.as_str() {
        Some(id) if explicit_project => format!("project:{id}"),
        Some(id) => format!("context:{id}"),
        None => format!("space:{}", space_text.unwrap_or("free")),
    };
    let grant_holder = if explicit_project {
        JValue::obj([
            ("kind", JValue::Str("project".into())),
            ("id", project_id_val.clone()),
        ])
    } else {
        JValue::obj([("kind", JValue::Str("free".into()))])
    };
    let title_list_id = if explicit_project {
        project_id_val.clone()
    } else {
        JValue::Null
    };
    let record = raw_chat_id.as_str().is_some_and(|c| !c.is_empty()) && !compact;
    let (reply_sources, injected_sources) = match &ret_opt {
        Some(r) => (r.reply_sources.clone(), r.injected_sources.clone()),
        None => (Vec::new(), Vec::new()),
    };

    // 7. Build pre-handoff NDJSON events (exact Core `chat.cjs` order & fields).
    let mut pre_events: Vec<JValue> = Vec::with_capacity(6);
    {
        let chat_fallback = chat_gone
            .as_ref()
            .map(|(was, why)| (was.as_str(), model.as_str(), *why));
        let fallbacks_out = fallbacks_note_with_chat(&fallbacks, chat_fallback);
        if let (Some(note), Some(_), Some(JValue::Obj(items))) =
            (&fallbacks_out, chat_fallback, routing_decision.as_mut())
        {
            wtf16::set(items, "fallbacks", note.clone());
        }
        let mut meta = vec![
            ("type".to_string(), JValue::Str("meta".into())),
            ("model".to_string(), JValue::Str(model.clone())),
        ];
        if let Some(cid) = chat_id_val.as_str().filter(|c| !c.is_empty()) {
            meta.push(("chatId".to_string(), JValue::Str(cid.to_owned())));
        }
        if let Some(r) = role_str {
            meta.push(("route".to_string(), JValue::Str(r.to_owned())));
        }
        // chat.cjs: `routing: { route, reason, detail? }` (a route kept local; a cloud route is core's).
        if let Some(t) = &route_target {
            meta.push(("routing".to_string(), t.meta_routing()));
        }
        if let Some(d) = &routing_decision {
            meta.push(("routingDecision".to_string(), d.clone()));
        }
        // Also beside the decision, so a turn without one still says it fell back. A chat's own model
        // that is gone leads the list (`role: "chat"`), `now` the model that answered.
        if let Some(note) = fallbacks_out {
            meta.push(("fallbacks".to_string(), note));
        }
        if let Some(cp) = context_profile {
            meta.push(("contextProfile".to_string(), JValue::Str(cp.to_owned())));
        }
        if sampling_res.source != sampling::Source::None {
            let mut sm = Vec::new();
            if let Some(preset) = sampling_res.preset {
                sm.push((
                    "preset".to_string(),
                    JValue::Str(preset.as_str().to_owned()),
                ));
            }
            sm.push((
                "source".to_string(),
                JValue::Str(sampling_res.source.as_str().to_owned()),
            ));
            sm.push(("values".to_string(), sampling_res.params_value()));
            meta.push(("sampling".to_string(), JValue::Obj(sm)));
        }
        pre_events.push(JValue::Obj(meta));
    }
    if !reply_sources.is_empty() && !compact {
        pre_events.push(JValue::obj([
            ("type", JValue::Str("sources".into())),
            ("sources", JValue::Arr(reply_sources.clone())),
        ]));
    }
    pre_events.push(JValue::obj([
        ("type", JValue::Str("telemetry".into())),
        ("phase", JValue::Str("waiting".into())),
        ("model", JValue::Str(model.clone())),
    ]));
    if context_switch {
        pre_events.push(JValue::obj([
            ("type", JValue::Str("status".into())),
            ("id", JValue::Str("loadingLongContext".into())),
            (
                "text",
                JValue::Str(
                    "Loading the high-context profile — switching models may take a moment…".into(),
                ),
            ),
        ]));
    } else {
        pre_events.push(JValue::obj([
            ("type", JValue::Str("status".into())),
            ("id", JValue::Str("preparing".into())),
            ("text", JValue::Str("Preparing response…".into())),
        ]));
    }
    pre_events.push(JValue::obj([
        ("type", JValue::Str("status".into())),
        ("id", JValue::Str("generating".into())),
        ("text", JValue::Str("Generating response…".into())),
    ]));
    if let Some(warn) = ret_opt
        .as_ref()
        .map(|r| r.coverage_warning.as_str())
        .filter(|w| !w.is_empty())
    {
        pre_events.push(JValue::obj([
            ("type", JValue::Str("warning".into())),
            ("text", JValue::Str(warn.to_owned())),
        ]));
    }
    pre_events.push(offered.scope.clone());

    // 8. Build the `prepared` frame (matching rust-chat-native.cjs `preparedTurn`).
    let mut frame_fields = vec![
        ("type".to_string(), JValue::Str("prepared".into())),
        ("v".to_string(), JValue::Num(PREPARED_VERSION)),
        #[allow(clippy::cast_precision_loss)]
        ("startedAt".to_string(), JValue::Num(started_at as f64)),
        ("model".to_string(), JValue::Str(model)),
        (
            "role".to_string(),
            role_str.map_or(JValue::Null, |r| JValue::Str(r.to_owned())),
        ),
        ("auto".to_string(), JValue::Bool(wants_auto)),
        (
            "route".to_string(),
            JValue::obj([("source", JValue::Str(route_source.into()))]),
        ),
        (
            "effort".to_string(),
            JValue::Str(chosen_effort.as_str().to_owned()),
        ),
        ("thinkingOff".to_string(), JValue::Bool(thinking_off)),
        ("sampling".to_string(), sampling_res.params_value()),
        (
            "provider".to_string(),
            JValue::obj([
                ("id", JValue::Str(dep.id.clone())),
                ("label", JValue::Str(dep.label.clone())),
                ("localEngine", JValue::Bool(local_engine)),
                (
                    "capabilities",
                    if dep.kind == "llamacpp" {
                        JValue::obj([("jsonSchemaParam", JValue::Bool(true))])
                    } else {
                        JValue::Null
                    },
                ),
            ]),
        ),
        ("upstreamUrl".to_string(), JValue::Str(upstream_url)),
        ("limitScope".to_string(), JValue::Str(limit_scope)),
        ("messages".to_string(), JValue::Arr(wire_messages)),
    ];
    for (k, v) in offered.frame_fields(route_note) {
        if k == "onceTools" && matches!(&v, JValue::Arr(a) if a.is_empty()) {
            continue;
        }
        frame_fields.push((k.to_string(), v));
    }
    if provenance {
        frame_fields.push(("provenance".to_string(), JValue::Bool(true)));
    }
    // rust-chat-native.cjs preparedTurn: `supervise: true` right after `provenance`, only when on.
    if step_supervision {
        frame_fields.push(("supervise".to_string(), JValue::Bool(true)));
    }
    // preparedTurn: `gate: {tool, prefetch?}` right after `supervise`, only when the gate decided.
    if let Some(r) = frame_roles.filter(|_| wants_auto) {
        frame_fields.push(("autoRoles".to_string(), r));
    }
    if let Some(g) = gate_frame {
        frame_fields.push(("gate".to_string(), g));
    }
    frame_fields.push((
        "managerEnabled".to_string(),
        JValue::Bool(dep.manager_enabled),
    ));
    frame_fields.push(("modelLease".to_string(), JValue::Bool(dep.manager_enabled)));
    frame_fields.push((
        "chat".to_string(),
        JValue::obj([
            ("id", chat_id_val.clone()),
            (
                "contextId",
                or_val(or_val(chat_id_val, space), &null).clone(),
            ),
            ("key", or_val(or_val(chat_id_val, space), &null).clone()),
            ("grantScope", JValue::Str(grant_scope)),
            ("grantHolder", grant_holder),
            ("recentWrites", JValue::Arr(recent_writes)),
            ("turnFence", JValue::Null),
            (
                "title",
                JValue::obj([
                    (
                        "chatId",
                        JValue::Str(raw_chat_id.as_str().unwrap_or("").to_owned()),
                    ),
                    ("listId", title_list_id),
                    (
                        "firstMessage",
                        JValue::Str(chat_turn::title::first_user_message(
                            body.get("history"),
                            message,
                        )),
                    ),
                    (
                        "firstReply",
                        JValue::Bool(chat_turn::title::first_reply(body.get("history"))),
                    ),
                    ("enabled", JValue::Bool(true)),
                ]),
            ),
        ]),
    ));
    frame_fields.push((
        "turn".to_string(),
        JValue::obj([
            ("message", JValue::Str(message.to_owned())),
            ("spaceId", or_val(space, &null).clone()),
            ("projectId", project_id_val.clone()),
            ("declineEndsReply", JValue::Bool(true)),
            ("record", JValue::Bool(record)),
            ("streamIdleMs", JValue::Num(STREAM_IDLE_MS)),
            ("compactOnly", JValue::Bool(compact)),
            (
                "sources",
                JValue::obj([
                    ("reply", JValue::Arr(reply_sources)),
                    ("injected", JValue::Arr(injected_sources)),
                ]),
            ),
        ]),
    ));

    // port-6g (noevia-rs#566): the turn's fence, taken last (no defer above it may follow a started
    // fence) from core's registry exactly as chat.cjs takes its own turn's (op `turn-fence`). A write
    // turn whose fence cannot be had goes to core; a turn without writes keeps serving without one, as
    // before this op existed (it has no write for a fence to hold). noevia-rs#969: nor does an egress turn
    // (every tool call of one is refused without a fence, chat_native.rs `unfenced`): it goes to core too.
    // This front's frame names the default row, which runs ungated (chat_provider.rs `setup`), so its turn is
    // an egress turn exactly when the frame carries egress facts (chat_native.rs `turn_egress`).
    let egress_turn = egress_turn(
        app.config.chat_egress == crate::chat_native::ChatEgress::On,
        &frame_fields,
    );
    let fence = turn_fence(app, &authn.user.id, raw_chat_id.as_str().unwrap_or("")).await;
    match fence_outcome(write_turn, egress_turn, fence) {
        Ok(Some(token)) => set_turn_fence(&mut frame_fields, token),
        Ok(None) => {}
        Err(reason) => return Outcome::Defer(reason),
    }
    let frame = JValue::Obj(frame_fields);

    let log_dir = data_dir.clone();
    let Some(staged) = crate::chat_native::stage_prepared(
        app,
        authn.clone(),
        user_dir,
        data_dir.clone(),
        pre_events,
        frame,
        detach,
    ) else {
        return Outcome::Defer("serve-prepared");
    };
    // port-10: the new project chat's list entry, the last step: the turn is staged (nothing below can
    // defer), so the entry is written once and the turn then runs. A failed or refused save writes
    // nothing and the turn goes to core, which makes the chat itself.
    if let Some(chat_id) = new_chat_id {
        let Some(project_id) = project_id_owned else {
            return Outcome::Defer(NEW_PROJECT_CHAT_SAVE);
        };
        let uid = authn.user.id.clone();
        let saved = tokio::task::spawn_blocking(move || {
            server_projects::chats::create_project_chat(
                server_projects::Ctx {
                    data_dir: &data_dir,
                    user_id: &uid,
                    switch: server_store::RustProjects::owned(),
                    now_ms: crate::identity::now_ms(),
                },
                &project_id,
                &chat_id,
            )
        })
        .await;
        if chat_list_save_failed(&saved) {
            return Outcome::Defer(NEW_PROJECT_CHAT_SAVE);
        }
    }
    let res = staged.start();
    for line in &pending_lines {
        println!("{line}");
    }
    if compact {
        // Text-free proof that the Compact action was prepared here (noevia-rs#681 style).
        eprintln!("chat_prepare: native kind=compact");
    }
    // A few small appends, as chat_framing_native writes them on its own path.
    for (kind, entry) in &decision_logs {
        crate::chat_framing_native::decision_log(&log_dir, kind, entry);
    }
    Outcome::Response(res)
}

/// chat-lists.cjs safeChatId: the chat id as core keys its turn fences.
fn safe_chat_id(id: &str) -> String {
    id.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect()
}

/// Bounded wait for core's fence op (a loopback call answered from memory).
const TURN_FENCE_TIMEOUT: Duration = Duration::from_secs(5);

/// Core's turn-fence op (rust-chat-native.cjs `turn-fence`): the token chat.cjs's turn-fence.cjs
/// `start` mints for a turn starting now in this chat, or `None` (no chat; core answered anything
/// but 200 with a 32-hex token; unreachable; an older core without the op). Never logs.
async fn turn_fence(app: &Arc<App>, user: &str, chat: &str) -> Option<String> {
    let chat = safe_chat_id(chat);
    if chat.is_empty() || user.is_empty() {
        return None;
    }
    let mut id = [0u8; 16];
    rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut id);
    let turn: String = id.iter().map(|b| format!("{b:02x}")).collect();
    // NOEVIA_RUST_CHAT_FENCE=1 (slice 2, step D): this front's own fence owner mints the token; Node's op,
    // which asked this same owner over HTTP, is not called. The owner did not answer in time: `None`, as for
    // an unreachable Node (a write turn then defers `turn-fence`). Without the owner (NOEVIA_RUST_TURN_FENCE
    // off) the switch is inert and Node's op is asked as before.
    if let (true, Some(owner)) = (app.config.chat_fence, app.turn_fences.as_ref()) {
        return owner.mint(user, &chat, &turn).await;
    }
    let body = JValue::obj([
        ("user", JValue::Str(user.to_owned())),
        ("chat", JValue::Str(chat)),
        ("turn", JValue::Str(turn)),
    ]);
    let (status, bytes) = app
        .config
        .research
        .node_call_text(
            "/internal/chat/native/turn-fence",
            wtf16::stringify(&body)?,
            TURN_FENCE_TIMEOUT,
        )
        .await?;
    if status != 200 {
        return None;
    }
    let v = wtf16::parse(std::str::from_utf8(&bytes).ok()?).ok()?;
    let token = v.get("token").as_str()?;
    is_turn_fence_token(token).then(|| token.to_owned())
}

/// What a turn does with core's answer: a token goes in the frame; without one a write turn defers
/// (`turn-fence`), an egress turn defers (`turn-fence-egress`, noevia-rs#969: served, its every tool call would
/// be refused) and any other turn is served unfenced, as before the op.
fn fence_outcome(
    write_turn: bool,
    egress_turn: bool,
    token: Option<String>,
) -> Result<Option<String>, &'static str> {
    match token {
        Some(t) => Ok(Some(t)),
        None if write_turn => Err("turn-fence"),
        None if egress_turn => Err("turn-fence-egress"),
        None => Ok(None),
    }
}

/// noevia-rs#969: whether this front's frame is an egress turn's: the egress switch is on and the frame carries
/// egress facts (its row is the default one, never gated).
fn egress_turn(switch_on: bool, frame_fields: &[(String, JValue)]) -> bool {
    switch_on && frame_fields.iter().any(|(k, _)| k == "egress")
}

/// turn-fence.cjs TOKEN: 32 lowercase hex.
fn is_turn_fence_token(t: &str) -> bool {
    t.len() == 32 && t.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The frame's `chat.turnFence`, where chat.cjs puts it.
fn set_turn_fence(frame_fields: &mut [(String, JValue)], token: String) {
    if let Some((_, JValue::Obj(chat))) = frame_fields.iter_mut().find(|(k, _)| k == "chat") {
        if let Some((_, v)) = chat.iter_mut().find(|(k, _)| k == "turnFence") {
            *v = JValue::Str(token);
        }
    }
}

/// core decision-settings `backend()` and `get().timeoutMs`, read once from the store with the
/// deployment URL the front read at start; `None` on a read error.
pub(crate) async fn read_decision(
    app: &Arc<App>,
) -> Option<(Option<crate::decision_state::Backend>, JValue)> {
    let a = Arc::clone(app);
    tokio::task::spawn_blocking(move || {
        let url = a.config.decision.url.clone();
        let state = crate::decision_state::DecisionState::new(
            crate::decision_state::DecisionEnv::from_lookup(&|k| {
                if k == "COWORK_DECISION_URL" {
                    Some(url.clone()).filter(|u| !u.is_empty())
                } else {
                    std::env::var(k).ok()
                }
            }),
        );
        let writer = a.writes.writer().ok()?;
        writer
            .read(|r| {
                let b = state.backend(r)?;
                let t = state.timeout_ms(r)?;
                Ok((b, t))
            })
            .ok()
    })
    .await
    .ok()
    .flatten()
}

/// `options.length` of a routingDecision's `offered` list.
#[allow(clippy::cast_precision_loss)]
fn js_len(v: &JValue) -> f64 {
    match v {
        JValue::Arr(a) => a.len() as f64,
        _ => 0.0,
    }
}

/// chat.cjs `routingDecision = { ...routingDecision, effectiveRole: routedRole }`.
fn with_effective_role(decision: JValue, role: Role) -> JValue {
    match decision {
        JValue::Obj(items) => JValue::Obj(
            items
                .into_iter()
                .map(|(k, v)| {
                    if k == "effectiveRole" {
                        (k, JValue::from(role.as_str()))
                    } else {
                        (k, v)
                    }
                })
                .collect(),
        ),
        other => other,
    }
}

/// The 409 for Automatic roles that name models no longer installed when no served chat model can
/// stand in: the error text plus a fixed code and the gone roles (`model` always text), so a client
/// needs no sentence parsing.
fn stale_roles_response(error: &str, missing: &[(Role, JValue)]) -> Response<Body> {
    reply::json_text(StatusCode::CONFLICT, stale_roles_body(error, missing), true)
}

/// The body of [`stale_roles_response`]: `{error, code: "auto_roles_stale", missing: [{role, model}]}`.
fn stale_roles_body(error: &str, missing: &[(Role, JValue)]) -> String {
    let gone = JValue::Arr(
        missing
            .iter()
            .map(|(r, m)| {
                JValue::obj([
                    ("role", JValue::from(r.as_str())),
                    ("model", JValue::Str(model_text(m))),
                ])
            })
            .collect(),
    );
    wtf16::stringify(&JValue::obj([
        ("error", JValue::Str(error.to_owned())),
        ("code", JValue::from("auto_roles_stale")),
        ("missing", gone),
    ]))
    .unwrap_or_else(|| "{\"error\":\"Request failed\"}".to_owned())
}

/// The 409 for a model that is an embedding, reranking or routing model (or the roles file's system
/// model) and so cannot answer chat messages: a project's manual model and a chat's own model are
/// held to the same rule, with the same text. `None` when it may answer.
fn non_chat_model_refusal(
    app: &App,
    catalogue: Option<&EngineCatalogue>,
    model: &str,
) -> Option<Response<Body>> {
    let row = catalogue.and_then(|c| c.rows.iter().find(|r| r.name == model));
    let labels = row
        .map(|r| JValue::Arr(r.labels.iter().map(|l| JValue::Str(l.clone())).collect()))
        .unwrap_or(JValue::Undefined);
    let sys_roles = crate::model_kind::roles_beside(app.config.sizing.presets_path());
    let row_allows_chat = row.is_none_or(|r| r.chat_capable);
    if row_allows_chat
        && is_chat_generation_model(&JValue::Str(model.to_owned()), &labels, &sys_roles)
            .unwrap_or(true)
    {
        return None;
    }
    // Same body shape as core's 409 `{ error, code }` (the Node path and #3553 carry the code).
    let body = wtf16::stringify(&JValue::obj([
        (
            "error",
            JValue::Str(format!(
                "{model} is an embedding, reranking or routing model and cannot answer chat messages — pick a chat model in the model popup."
            )),
        ),
        ("code", JValue::from(chat_model::NOT_CHAT_CODE)),
    ]))
    .unwrap_or_else(|| "{\"error\":\"Request failed\"}".to_owned());
    Some(reply::json_text(StatusCode::CONFLICT, body, true))
}

/// What [`substitute_gone_roles`] found.
pub(crate) enum Substitution {
    /// The roles to route with (a gone model replaced by a served one; the stored roles are not
    /// touched), what was replaced, and whether the Creative role's model is gone (it is never
    /// filled in: Creative is a taste, not a need).
    Roles {
        roles: JValue,
        fallbacks: Vec<Fallback>,
        creative_gone: bool,
    },
    /// No served chat model exists: the roles that name a gone model (Creative left out), the 409.
    Stale(Vec<(Role, JValue)>),
}

/// #3505: the roles with a served chat model in place of each gone model. The roles file beside the
/// presets is read on a blocking thread, and only when some role is gone. `Err` is the defer reason.
pub(crate) async fn substitute_gone_roles(
    app: &App,
    roles: &JValue,
    catalogue: &JValue,
) -> Result<Substitution, &'static str> {
    let missing = missing_roles(roles, catalogue).map_err(|_| "roles-check")?;
    let creative_gone = missing.iter().any(|(r, _)| *r == Role::Creative);
    let gone: Vec<_> = missing
        .into_iter()
        .filter(|(r, _)| *r != Role::Creative)
        .collect();
    if gone.is_empty() {
        return Ok(Substitution::Roles {
            roles: roles.clone(),
            fallbacks: Vec::new(),
            creative_gone,
        });
    }
    let presets = app.config.sizing.presets_path().map(Path::to_path_buf);
    let sys =
        tokio::task::spawn_blocking(move || crate::model_kind::roles_beside(presets.as_deref()))
            .await
            .map_err(|_| "roles-check")?;
    Ok(match fall_back_stale_roles(roles, &gone, catalogue, &sys) {
        Some((roles, fallbacks)) => Substitution::Roles {
            roles,
            fallbacks,
            creative_gone,
        },
        None => Substitution::Stale(gone),
    })
}

/// The roles the #1550 tool move chooses among, from the freshly read file and what
/// [`substitute_gone_roles`] made of it: a gone model is replaced by a served one and the
/// replacement joins the route's `fallbacks` (a role already noted is replaced), a gone Creative is
/// left out (never filled). The second value is what the model decider must see instead of the
/// file's roles; `None` when nothing differs. `Err` is the defer reason: when the substitution
/// could not be computed, or no served chat model exists (the 409's case), the file's raw roles
/// are never used, since a gone model would be moved to.
fn tool_move_roles(
    sub: Result<Substitution, &'static str>,
    fallbacks: &mut Vec<Fallback>,
) -> Result<(JValue, Option<JValue>), &'static str> {
    let Substitution::Roles {
        roles,
        fallbacks: done,
        creative_gone,
    } = sub?
    else {
        return Err("tool-move-roles-stale");
    };
    let changed = !done.is_empty() || creative_gone;
    for f in done {
        fallbacks.retain(|old| old.role != f.role);
        fallbacks.push(f);
    }
    let roles = if creative_gone {
        without_creative(roles)
    } else {
        roles
    };
    let effective = changed.then(|| roles.clone());
    Ok((roles, effective))
}

/// `roles` without the Creative role.
fn without_creative(mut roles: JValue) -> JValue {
    if let JValue::Obj(items) = &mut roles {
        wtf16::set(items, "creative", JValue::Null);
    }
    roles
}

/// The decision's `fallbacks` (what fell back and why); nothing when nothing did.
fn set_fallbacks(decision: &mut Option<JValue>, fallbacks: &[Fallback]) {
    if fallbacks.is_empty() {
        return;
    }
    if let Some(JValue::Obj(items)) = decision.as_mut() {
        wtf16::set(items, "fallbacks", fallbacks_note(fallbacks));
    }
}

/// core main chat.cjs's per-Automatic-turn line: `[route] source=<source> decisionMs=<n|none>`,
/// `n` being `Math.round(routingDecision.latencyMs)` when that is a finite number.
fn route_line(source: &str, decision: Option<&JValue>) -> String {
    match decision.map(|d| d.get("latencyMs")) {
        Some(JValue::Num(n)) if n.is_finite() => {
            // Math.round: halves go up (toward +infinity), also below zero.
            let r = (n + 0.5).floor() + 0.0; // + 0.0: -0 prints as 0, as in JS
            format!("[route] source={source} decisionMs={r}")
        }
        _ => format!("[route] source={source} decisionMs=none"),
    }
}

/// core system-one-router.cjs `routeSource` for an Automatic turn with no routing-mode row (the only
/// kind served here): `same` = the classification's role is the routed one, `simple` = the precheck
/// answered (accepted, backend legacy). Every other classification here is a fallback whose reason is
/// disabled, no-backend or missing-roles.
/// port-20: core's routeSource after the #1550 move (`effectiveRole` the moved role).
fn source_after_move(inputs: &(Option<JValue>, bool, Role), role: Role) -> &'static str {
    let (decision, simple, classified) = inputs;
    match decision {
        Some(d) => crate::chat_decision_native::route_source(d, *classified == role),
        None => route_source_for(*classified == role, *simple),
    }
}

pub(crate) fn route_source_for(same: bool, simple: bool) -> &'static str {
    if !same || simple {
        "default"
    } else {
        "decision_model_unavailable"
    }
}

/// Returns connected connector toolbox ids for `authn` (`["gdrive"]` when Google Drive is
/// connected for this account, else empty).
async fn connected_boxes(app: &App, authn: &Identity) -> Vec<String> {
    let Some(drive) = crate::gdrive::of(app) else {
        return Vec::new();
    };
    let user = authn.user.id.clone();
    let admin = authn.user.role == server_auth::Role::Admin;
    let connected = tokio::task::spawn_blocking(move || {
        let Ok(slot) = drive.slot_for(&user, admin) else {
            return false;
        };
        drive.state(&slot).state == "connected"
    })
    .await
    .unwrap_or(false);
    if connected {
        vec!["gdrive".to_owned()]
    } else {
        Vec::new()
    }
}

/// Reads recent Code tasks for a project that has `sharedContext` enabled.
pub(crate) async fn load_project_code_tasks(
    app: &Arc<App>,
    user_dir: &Path,
    project: &JValue,
) -> Option<Vec<JValue>> {
    let project_id = project.get("id").as_str()?.to_owned();
    let svc = crate::code_routes::service(app);
    let dir = user_dir.to_str()?.to_owned();
    let facts = tokio::task::spawn_blocking(move || svc.facts(&dir).ok())
        .await
        .ok()
        .flatten()?;
    let JValue::Arr(tasks) = facts.get("tasks") else {
        return Some(Vec::new());
    };
    Some(
        tasks
            .iter()
            .filter(|t| t.get("projectId").as_str() == Some(project_id.as_str()))
            .cloned()
            .collect(),
    )
}

#[cfg(test)]
mod log_line_tests {
    use super::*;

    #[test]
    fn lines_carry_only_outcome_status_and_reason() {
        let res = Response::new(Body::empty());
        assert_eq!(
            Outcome::Response(res).log_line(),
            "chat_prepare: native status=200"
        );
        let mut res = Response::new(Body::empty());
        *res.status_mut() = StatusCode::CONFLICT;
        assert_eq!(
            Outcome::Response(res).log_line(),
            "chat_prepare: native status=409"
        );
        assert_eq!(
            Outcome::Defer("classify-ask").log_line(),
            "chat_prepare: deferred reason=classify-ask"
        );
        assert_eq!(
            deferred_line(NOT_EXECUTOR),
            "chat_prepare: deferred reason=not-executor-account"
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod fallback_3505_tests {
    use super::*;

    fn fb(role: Role, was: &str, now: &str) -> Fallback {
        Fallback {
            role,
            was: was.into(),
            now: now.into(),
        }
    }

    /// The 409's body: the fixed code, the gone roles with their model as text, the error line.
    #[test]
    fn the_409_body_carries_the_code_and_the_gone_roles_as_text() {
        let gone = vec![
            (Role::Fast, JValue::from("old-a")),
            (Role::Vision, JValue::Num(7.0)),
        ];
        let err = stale_roles_error(&gone).unwrap().unwrap();
        let v: serde_json::Value = serde_json::from_str(&stale_roles_body(&err, &gone)).unwrap();
        assert_eq!(v["code"], "auto_roles_stale");
        assert_eq!(v["error"], err.as_str());
        assert_eq!(
            v["missing"],
            serde_json::json!([
                {"role": "fast", "model": "old-a"},
                {"role": "vision", "model": "7"}
            ])
        );
        let res = stale_roles_response(&err, &gone);
        assert_eq!(res.status(), StatusCode::CONFLICT);
    }

    /// The tool move's fresh roles: a gone model is replaced, the replacement joins the notes
    /// (replacing an older note of the same role), and a gone Creative stays gone.
    #[test]
    fn the_tool_move_keeps_its_notes_and_never_fills_a_gone_creative() {
        let cat = JValue::Arr(vec![JValue::obj([
            ("name", JValue::from("good")),
            ("loaded", JValue::Bool(true)),
            ("labels", JValue::Arr(Vec::new())),
        ])]);
        let fresh = JValue::obj([
            ("fast", JValue::from("gone-f")),
            ("smart", JValue::from("good")),
            ("creative", JValue::from("gone-c")),
        ]);
        let missing = missing_roles(&fresh, &cat).unwrap();
        let creative_gone = missing.iter().any(|(r, _)| *r == Role::Creative);
        assert!(creative_gone);
        let gone: Vec<_> = missing
            .into_iter()
            .filter(|(r, _)| *r != Role::Creative)
            .collect();
        let (roles, done) = fall_back_stale_roles(&fresh, &gone, &cat, &HashMap::new()).unwrap();
        let mut notes = vec![
            fb(Role::Fast, "gone-f", "stale-older"),
            fb(Role::Smart, "gone-s", "good"),
        ];
        let sub = Ok(Substitution::Roles {
            roles,
            fallbacks: done,
            creative_gone,
        });
        let (out, effective) = tool_move_roles(sub, &mut notes).unwrap();
        assert_eq!(out.get("fast").as_str(), Some("good"));
        assert!(
            !out.get("creative").truthy(),
            "a gone Creative is not filled"
        );
        // The decider sees the same roles.
        assert_eq!(effective.unwrap().get("fast").as_str(), Some("good"));
        // The older Smart note is kept, the Fast note is the new one.
        assert_eq!(notes.len(), 2);
        assert!(notes.contains(&fb(Role::Smart, "gone-s", "good")));
        assert!(notes.contains(&fb(Role::Fast, "gone-f", "good")));
        // Nothing gone: the fresh roles go through untouched, and the decider reads its own.
        let ok = JValue::obj([("fast", JValue::from("good"))]);
        let sub = Ok(Substitution::Roles {
            roles: ok.clone(),
            fallbacks: Vec::new(),
            creative_gone: false,
        });
        let mut none = Vec::new();
        let (out, effective) = tool_move_roles(sub, &mut none).unwrap();
        assert_eq!(out, ok);
        assert!(effective.is_none() && none.is_empty());
    }

    /// #3505 follow-up: when the substitution cannot be computed, or no served chat model exists,
    /// the tool move defers (core answers); the file's raw roles never reach the move.
    #[test]
    fn the_tool_move_defers_when_the_substitution_cannot_be_computed() {
        let mut notes = vec![fb(Role::Smart, "gone-s", "good")];
        assert_eq!(
            tool_move_roles(Err("roles-check"), &mut notes).unwrap_err(),
            "roles-check"
        );
        let stale = Ok(Substitution::Stale(vec![(
            Role::Fast,
            JValue::from("gone-f"),
        )]));
        assert_eq!(
            tool_move_roles(stale, &mut notes).unwrap_err(),
            "tool-move-roles-stale"
        );
        // The notes are untouched by a refusal.
        assert_eq!(notes, vec![fb(Role::Smart, "gone-s", "good")]);
    }

    #[test]
    fn the_decision_names_the_fallbacks_only_when_there_are_some() {
        let mut d = Some(JValue::obj([("source", JValue::from("x"))]));
        set_fallbacks(&mut d, &[]);
        assert!(!d.as_ref().unwrap().get("fallbacks").truthy());
        set_fallbacks(&mut d, &[fb(Role::Fast, "a", "b")]);
        let note = d.unwrap().get("fallbacks").clone();
        assert_eq!(
            wtf16::stringify(&note).unwrap(),
            r#"[{"role":"fast","was":"a","now":"b","why":"model_gone"}]"#
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    #[test]
    fn an_egress_turn_without_a_fence_defers_and_with_one_stays_native() {
        // noevia-rs#969 (rs#968 review finding 1): an egress turn with no chat id gets no token from the fence
        // step (`turn_fence` answers None for an empty chat, as for an unreachable or older core): it goes to
        // core, as a write turn does, instead of running with every tool call refused.
        let tok = "0123456789abcdef0123456789abcdef".to_owned();
        let facts = vec![
            ("x".to_owned(), JValue::Null),
            ("egress".to_owned(), JValue::Obj(Vec::new())),
        ];
        let plain = vec![("x".to_owned(), JValue::Null)];
        assert!(egress_turn(true, &facts));
        assert!(
            !egress_turn(false, &facts),
            "switch off: never an egress turn"
        );
        assert!(!egress_turn(true, &plain), "no egress facts");
        for write_turn in [false, true] {
            let none = fence_outcome(write_turn, true, None);
            assert!(none.is_err(), "no token defers (write {write_turn})");
            assert_eq!(
                fence_outcome(write_turn, true, Some(tok.clone())),
                Ok(Some(tok.clone())),
                "a token stays native (write {write_turn})"
            );
        }
        assert_eq!(fence_outcome(false, true, None), Err("turn-fence-egress"));
        assert_eq!(
            fence_outcome(false, egress_turn(true, &facts), None),
            Err("turn-fence-egress")
        );
        // A local turn without writes is still served unfenced, as before.
        assert_eq!(
            fence_outcome(false, egress_turn(true, &plain), None),
            Ok(None)
        );
    }

    #[test]
    fn port6g_turn_fence_helpers_fail_closed() {
        let tok = "0123456789abcdef0123456789abcdef".to_owned();
        assert_eq!(
            fence_outcome(true, false, Some(tok.clone())),
            Ok(Some(tok.clone()))
        );
        assert_eq!(fence_outcome(true, false, None), Err("turn-fence"));
        assert_eq!(fence_outcome(false, false, None), Ok(None));
        assert!(is_turn_fence_token(&tok));
        for bad in [
            "",
            "0123456789ABCDEF0123456789abcdef",
            "0123456789abcdef0123456789abcde",
            "g123456789abcdef0123456789abcdef",
        ] {
            assert!(!is_turn_fence_token(bad), "{bad}");
        }
        assert_eq!(safe_chat_id("qa/chat.1-_x\u{e9}"), "qachat1-_x");
        assert_eq!(safe_chat_id("///"), "");
        let mut fields = vec![
            ("x".to_owned(), js_json::JValue::Null),
            (
                "chat".to_owned(),
                js_json::JValue::obj([
                    ("id", js_json::JValue::Null),
                    ("turnFence", js_json::JValue::Null),
                ]),
            ),
        ];
        set_turn_fence(&mut fields, tok.clone());
        assert_eq!(
            fields
                .get(1)
                .map(|f| &f.1)
                .unwrap()
                .get("turnFence")
                .as_str(),
            Some(tok.as_str())
        );
        assert!(fields.first().unwrap().1.is_nullish());
    }

    #[test]
    fn chat_list_write_failure_has_its_own_defer_token() {
        // The benign refusal and the write failure must be told apart in the logs.
        assert_ne!(NEW_PROJECT_CHAT, NEW_PROJECT_CHAT_SAVE);
        assert_eq!(NEW_PROJECT_CHAT, "new-project-chat");
        assert_eq!(NEW_PROJECT_CHAT_SAVE, "new-project-chat-save");
        assert_eq!(
            Outcome::Defer(NEW_PROJECT_CHAT_SAVE).log_line(),
            "chat_prepare: deferred reason=new-project-chat-save"
        );
        assert_eq!(
            Outcome::Defer(NEW_PROJECT_CHAT).log_line(),
            "chat_prepare: deferred reason=new-project-chat"
        );
        // A save counts as done only when the task finished and the store accepted the write.
        let ok: Result<Result<(), &str>, &str> = Ok(Ok(()));
        let store_refused: Result<Result<(), &str>, &str> = Ok(Err("refused"));
        let task_failed: Result<Result<(), &str>, &str> = Err("panicked");
        assert!(!chat_list_save_failed(&ok));
        assert!(chat_list_save_failed(&store_refused));
        assert!(chat_list_save_failed(&task_failed));
    }

    #[test]
    fn switch_is_strict_opt_in_and_never_echoes_invalid_value() {
        assert_eq!(parse_switch(None), Ok(false));
        assert_eq!(parse_switch(Some("")), Ok(false));
        assert_eq!(parse_switch(Some("0")), Ok(false));
        assert_eq!(parse_switch(Some(" 0 ")), Ok(false));
        assert_eq!(parse_switch(Some("1")), Ok(true));
        assert_eq!(parse_switch(Some(" 1 ")), Ok(true));
        for bad in ["true", "on", "native", "yes", "2", "secret-token-xyz"] {
            let err = parse_switch(Some(bad)).unwrap_err();
            assert!(err.contains(SWITCH), "{err}");
            assert!(!err.contains(bad), "must not echo invalid value: {err}");
        }
    }

    #[test]
    fn startup_log_is_static_and_secret_free() {
        assert_eq!(
            STARTUP_LOG,
            "chat prepare: native (NOEVIA_RUST_CHAT_PREPARE=1)"
        );
    }

    #[test]
    fn route_line_is_cores() {
        let d = |v: JValue| JValue::obj([("latencyMs", v)]);
        assert_eq!(
            route_line("decision_model", Some(&d(JValue::Num(14.4)))),
            "[route] source=decision_model decisionMs=14"
        );
        assert_eq!(
            route_line("decision_model_timeout", Some(&d(JValue::Num(250.5)))),
            "[route] source=decision_model_timeout decisionMs=251"
        );
        assert_eq!(
            route_line("default", Some(&d(JValue::Num(0.0)))),
            "[route] source=default decisionMs=0"
        );
        assert_eq!(
            route_line("default", Some(&d(JValue::Num(-0.4)))),
            "[route] source=default decisionMs=0"
        );
        assert_eq!(
            route_line("default", Some(&d(JValue::Null))),
            "[route] source=default decisionMs=none"
        );
        assert_eq!(
            route_line("default", Some(&d(JValue::Num(f64::NAN)))),
            "[route] source=default decisionMs=none"
        );
        assert_eq!(
            route_line("decision_model_unavailable", None),
            "[route] source=decision_model_unavailable decisionMs=none"
        );
    }

    #[test]
    fn route_source_follows_core_route_source() {
        // system-one-router.cjs routeSource: a moved role and the precheck are `default`; a fallback
        // (disabled, no-backend, missing-roles) that kept its role is `decision_model_unavailable`.
        assert_eq!(route_source_for(true, false), "decision_model_unavailable");
        assert_eq!(route_source_for(false, false), "default");
        assert_eq!(route_source_for(true, true), "default");
        assert_eq!(route_source_for(false, true), "default");
    }

    #[test]
    fn template_tools_cache_tracks_unsupported_models() {
        let name = format!("qa-unsupported-{}", std::process::id());
        assert!(template_allows_tools(&name));
        mark_tools_unsupported(&name);
        assert!(!template_allows_tools(&name));
    }
}

#[cfg(test)]
mod toolbox_ready_tests {
    use super::*;

    fn tb(source: &str, server: Option<&str>) -> Toolbox {
        Toolbox {
            id: "qa-box".into(),
            label: "qa-box".into(),
            source: source.into(),
            in_app: false,
            server: server.map(Into::into),
            tools: Vec::new(),
            reads: Vec::new(),
        }
    }

    /// #3492: the rule the native prepare's `automatic_ready` applies (core's `automaticToolsReady` + the sign-in rule).
    #[test]
    fn a_nextcloud_box_needs_a_usable_nextcloud_connection() {
        let nc = tb("mcp", Some("nextcloud"));
        assert!(!toolbox_ready(&nc, &[], false));
        assert!(toolbox_ready(&nc, &[], true));
    }

    #[test]
    fn other_boxes_do_not_depend_on_the_nextcloud_connection() {
        for usable in [false, true] {
            assert!(toolbox_ready(&tb("builtin", None), &[], usable));
            assert!(toolbox_ready(&tb("mcp", Some("web")), &[], usable));
        }
    }

    #[test]
    fn a_box_on_an_oauth_server_is_not_ready_without_a_sign_in_rule_pass() {
        let oauth = vec!["files-oauth".to_string()];
        assert!(!toolbox_ready(
            &tb("mcp", Some("files-oauth")),
            &oauth,
            true
        ));
        assert!(toolbox_ready(&tb("builtin", None), &oauth, false));
    }
}
