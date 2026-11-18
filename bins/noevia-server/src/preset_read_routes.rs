//! Preset GET uses the same parsed snapshot and revision as Node's conditional writer.
use std::path::Path;
use std::time::Duration;

use axum::{body::Body, http::StatusCode, response::Response};
use tokio::sync::Semaphore;
use js_json::JValue;

use crate::model_sizing::{read_presets, Presets};
use crate::{reply, App};

pub const PATH: &str = "/api/models/preset";
const FACTS: &str = "/internal/preset-read/facts";
const MAX_FACTS_BYTES: usize = 8 * 1024 * 1024;
/// Native reads in flight at once (held until the read ends, also past its deadline).
const NATIVE_PERMITS: usize = 4;
/// The bridge's own `node_call` deadline.
const NATIVE_DEADLINE: Duration = Duration::from_secs(5);
static NATIVE_ADMISSION: Semaphore = Semaphore::const_new(NATIVE_PERMITS);

fn unavailable() -> Response<Body> {
    reply::error(
        StatusCode::SERVICE_UNAVAILABLE,
        "Preset state is unavailable. Try again shortly.",
        true,
    )
}

/// `NOEVIA_RUST_PRESET_MACHINE_FACTS=1`, read once: preset facts are computed here, not by core's
/// `/internal/preset-read/facts` bridge. Unset keeps that bridge.
pub fn native() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("NOEVIA_RUST_PRESET_MACHINE_FACTS").is_ok_and(|v| v == "1"))
}

fn pairs(list: Vec<(&'static str, String)>) -> JValue {
    JValue::obj(list.into_iter().map(|(k, v)| (k, JValue::Str(v))))
}

/// core server/rust-preset-read-bridge.cjs `handle` over llamacpp-presets.cjs `get`, answer for answer.
/// Blocking: reads the preset file.
pub fn native_facts(kind: server_stats::Kind, file: Option<&Path>, model: &str) -> JValue {
    let kind_only = |k: &str| JValue::obj([("kind", JValue::Str(k.into()))]);
    if kind != server_stats::Kind::LlamaCpp {
        return kind_only("unavailable");
    }
    let Some(file) = file else {
        return kind_only("unconfigured");
    };
    let presets = match read_presets(file) {
        Ok(p) => p,
        Err(e) => {
            return kind_only(match (e.status, e.message.as_str()) {
                (Some(409), "Preset path must be a regular file") => "nonregular",
                (Some(409), "Duplicate preset sections require operator repair") => "duplicate",
                (Some(413), "Preset file exceeds the editor limit") => "oversized",
                _ => "read-failed",
            })
        }
    };
    let (exists, options, defaults) = presets.profile(model);
    let answer = JValue::obj([
        ("kind", JValue::Str("preset".into())),
        ("revision", JValue::Str(presets.revision.clone())),
        ("exists", JValue::Bool(exists)),
        ("options", pairs(options)),
        ("defaults", pairs(defaults)),
        (
            "fields",
            JValue::Arr(
                Presets::field_names()
                    .into_iter()
                    .map(|f| JValue::Str(f.into()))
                    .collect(),
            ),
        ),
    ]);
    match js_json::stringify(&answer) {
        Some(text) if text.len() <= MAX_FACTS_BYTES => answer,
        _ => kind_only("read-failed"),
    }
}

/// `work` on the blocking pool with a permit of `admission` held until it ends: `None` when every
/// permit is taken (no queue), when `deadline` passes first, or when the work panics.
pub async fn bounded_blocking<T: Send + 'static>(
    admission: &'static Semaphore,
    deadline: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let permit = admission.try_acquire().ok()?;
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    });
    tokio::time::timeout(deadline, task).await.ok()?.ok()
}

async fn facts_of(app: &App, model: &str) -> Option<JValue> {
    if native() {
        let (kind, file, model) = (
            app.config.sizing.kind(),
            app.config.sizing.presets_path().map(Path::to_path_buf),
            model.to_owned(),
        );
        return bounded_blocking(&NATIVE_ADMISSION, NATIVE_DEADLINE, move || {
            native_facts(kind, file.as_deref(), &model)
        })
        .await;
    }
    let (200, bytes) = app
        .config
        .research
        .node_call(
            FACTS,
            &serde_json::json!({ "model": model }),
            Duration::from_secs(5),
        )
        .await?
    else {
        return None;
    };
    if bytes.len() > MAX_FACTS_BYTES {
        return None;
    }
    std::str::from_utf8(&bytes)
        .ok()
        .and_then(|s| js_json::parse(s).ok())
}

pub async fn serve(app: &App, admin: bool, model: Option<String>) -> Response<Body> {
    if !admin {
        return reply::error(
            StatusCode::FORBIDDEN,
            "Administrator required for shared model profiles",
            true,
        );
    }
    let model = model.unwrap_or_default();
    let Some(facts) = facts_of(app, &model).await else {
        return unavailable();
    };
    let (status, reason) = match facts.get("kind").as_str() {
        Some("preset") => {
            let revision = facts.get("revision");
            let exists = facts.get("exists");
            let options = facts.get("options");
            let defaults = facts.get("defaults");
            let fields = facts.get("fields");
            if !revision.as_str().is_some_and(|s| {
                s.len() == 64
                    && s.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            }) || exists.as_bool().is_none()
                || !options.is_object()
                || !defaults.is_object()
                || !matches!(fields, JValue::Arr(values) if values.iter().all(|v| v.as_str().is_some()))
            {
                return unavailable();
            }
            let view = JValue::obj([
                ("model", JValue::Str(model)),
                ("revision", revision.clone()),
                ("exists", exists.clone()),
                ("options", options.clone()),
                ("defaults", defaults.clone()),
                ("fields", fields.clone()),
            ]);
            return match js_json::stringify(&view) {
                Some(body) => reply::json_text(StatusCode::OK, body, true),
                None => unavailable(),
            };
        }
        Some("unavailable") => (StatusCode::NOT_FOUND, "Native presets are unavailable"),
        Some("unconfigured") => (
            StatusCode::NOT_IMPLEMENTED,
            "Native preset editing is not exposed by this llama.cpp adapter",
        ),
        Some("nonregular") => (StatusCode::CONFLICT, "Preset path must be a regular file"),
        Some("duplicate") => (
            StatusCode::CONFLICT,
            "Duplicate preset sections require operator repair",
        ),
        Some("oversized") => (
            StatusCode::PAYLOAD_TOO_LARGE,
            "Preset file exceeds the editor limit",
        ),
        Some("read-failed") => (StatusCode::INTERNAL_SERVER_ERROR, "Internal error"),
        _ => return unavailable(),
    };
    reply::error(status, reason, true)
}
