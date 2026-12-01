//! Native model-assignments facts (`NOEVIA_RUST_MODEL_ASSIGNMENTS_FACTS=1`, default OFF;
//! sbstndalton/noevia#3247 Models slice B).
//!
//! Replaces `POST /internal/model-assignments/facts` (`rust-model-assignments-facts.cjs`) for
//! `GET /api/models/assignments` by assembling the exact facts contract in-process from:
//! - [`crate::model_state_routes::installed_cached`]
//! - `embedding_worker::runtime::load_config` + [`crate::model_facts_native::embedding_service_status`]
//! - bounded `/v1/models` served check (`embedding_worker::serves_model`, cached 30 s) for admins
//! - [`crate::reranker_routes::read`]
//! - [`crate::decision_state::DecisionState::describe`]
//! - [`crate::document_workers::read`]

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use js_json::{wtf16, JValue};

use crate::decision_state::{profile_for, DecisionEnv, DecisionState, DECISION_MODELS};
use crate::document_workers::{self, Kind as WorkerKind};
use crate::model_facts_native::embedding_service_status;
use crate::reranker_settings;
use crate::App;

/// Strict opt-in switch: `1` enables native model-assignments facts; unset, empty or `0` keeps
/// Node's `/internal/model-assignments/facts` bridge; any other value refuses startup without
/// echoing the raw value.
pub const SWITCH: &str = "NOEVIA_RUST_MODEL_ASSIGNMENTS_FACTS";

/// Startup line printed once when `NOEVIA_RUST_MODEL_ASSIGNMENTS_FACTS=1` (no secrets).
pub const STARTUP_LOG: &str =
    "noevia-server: Rust owns model assignments facts (NOEVIA_RUST_MODEL_ASSIGNMENTS_FACTS=1)";

const CAP: usize = 8 * 1024 * 1024;
const SERVED_TTL: Duration = Duration::from_secs(30);
const SERVED_TIMEOUT: Duration = Duration::from_secs(4);
const SERVED_CAP: usize = 256 * 1024;

/// Strict opt-in parser for [`SWITCH`]: unset, empty or `0` is off; `1` is on; any other value
/// refuses startup without echoing the invalid value.
pub fn parse_switch(raw: Option<&str>) -> Result<bool, String> {
    match raw {
        None | Some("") | Some("0") => Ok(false),
        Some("1") => Ok(true),
        Some(_) => Err(format!("{SWITCH} must be unset, 0 or 1")),
    }
}

fn configured_flag(value: Option<&str>) -> bool {
    let trimmed = value.map(str::trim).unwrap_or("");
    trimmed.eq_ignore_ascii_case("1")
        || trimmed.eq_ignore_ascii_case("true")
        || trimmed.eq_ignore_ascii_case("on")
}

fn trimmed_non_empty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

type ServedCacheMap = HashMap<String, (Instant, Option<Vec<String>>)>;

fn served_cache() -> &'static Mutex<ServedCacheMap> {
    static CACHE: OnceLock<Mutex<ServedCacheMap>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn parse_model_ids(body: &serde_json::Value) -> Vec<String> {
    let rows = body
        .get("data")
        .and_then(|v| v.as_array())
        .or_else(|| body.get("models").and_then(|v| v.as_array()));
    let Some(rows) = rows else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for r in rows {
        let id = r
            .as_str()
            .or_else(|| r.get("id").and_then(|v| v.as_str()))
            .or_else(|| r.get("model").and_then(|v| v.as_str()))
            .or_else(|| r.get("name").and_then(|v| v.as_str()));
        if let Some(id) = id {
            let trimmed = id.trim();
            if !trimmed.is_empty() && !out.iter().any(|x| x == id) {
                out.push(id.to_owned());
            }
        }
    }
    out
}

/// Bounded, 30 s cached `/v1/models` check on the active embedding target (admin view only),
/// matching Core's `rag.cjs` `servedModelsCached`.
async fn served_embedding_models(base_url: Option<&str>) -> Option<Vec<String>> {
    let raw_base = base_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            std::env::var("INFERENCE_BASE_URL")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .or_else(|| {
            std::env::var("LEMONADE_BASE_URL")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })?;

    let normalized = raw_base
        .trim_end_matches('/')
        .strip_suffix("/v1")
        .unwrap_or(raw_base.trim_end_matches('/'))
        .to_owned();
    let url = format!("{normalized}/v1/models");

    {
        if let Ok(guard) = served_cache().lock() {
            if let Some((at, cached)) = guard.get(&url) {
                if at.elapsed() < SERVED_TTL {
                    return cached.clone();
                }
            }
        }
    }

    let fetched = async {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(SERVED_TIMEOUT)
            .build()
            .ok()?;
        let mut req = client.get(&url);
        if base_url.is_none() {
            let token = ["INFERENCE_API_KEY", "LEMONADE_API_KEY"]
                .iter()
                .find_map(|k| std::env::var(k).ok().filter(|s| !s.trim().is_empty()))
                .filter(|s| s != "local");
            if let Some(tok) = token {
                req = req.header("Authorization", format!("Bearer {tok}"));
            }
        }
        let mut resp = req.send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = resp.chunk().await.ok()? {
            if bytes.len() + chunk.len() > SERVED_CAP {
                return None;
            }
            bytes.extend_from_slice(&chunk);
        }
        let json: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        Some(parse_model_ids(&json))
    }
    .await;

    if let Ok(mut guard) = served_cache().lock() {
        if guard.len() >= 16 {
            guard.clear();
        }
        guard.insert(url, (Instant::now(), fetched.clone()));
    }
    fetched
}

struct BlockingFacts {
    embedding_active: Option<String>,
    embedding_next: Option<String>,
    embedding_ready: bool,
    embedding_configured: bool,
    embedding_base_url: Option<String>,
    reranker_model: Option<String>,
    reranker_tei: bool,
    reranker_enabled: bool,
    reranker_choice: Option<JValue>,
    decision: JValue,
    sensitivity: JValue,
    ocr: bool,
    documents: bool,
}

/// Native equivalent of `POST /internal/model-assignments/facts { admin }`
/// (`rust-model-assignments-facts.cjs`). Returns `None` on fail-closed store/read errors so
/// `model_assignments::serve` answers 503.
pub(crate) async fn facts(app: &Arc<App>, admin: bool) -> Option<JValue> {
    let installed_raw = crate::model_state_routes::installed_cached(app).await.ok();

    let reranker_installed: Option<Vec<reranker_settings::InstalledModel>> =
        installed_raw.as_ref().and_then(|list| {
            let arr = JValue::Arr(list.clone());
            let json_str = wtf16::stringify(&arr)?;
            reranker_settings::parse_installed(json_str.as_bytes())
        });

    let app_clone = Arc::clone(app);
    let blocking = tokio::task::spawn_blocking(move || -> Option<BlockingFacts> {
        let env = |k: &str| std::env::var(k).ok();

        // 1. Embedding config (embedding-config.json) + next coverage readiness
        let emb_cfg = app_clone.config.data_dir.as_deref().and_then(|dir| {
            let seed = embedding_worker::runtime::seed(env).ok()?;
            let cfg = embedding_worker::runtime::load_config(dir, &seed).ok()?;
            let next_ready = if cfg.next.is_some() {
                let from_status = std::fs::read(dir.join("embedding-worker-status.json"))
                    .ok()
                    .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                    .and_then(|v| v.get("coverage")?.get("next")?.get("ready")?.as_bool())
                    .unwrap_or(false);
                let from_cfg = std::fs::read(dir.join("embedding-config.json"))
                    .ok()
                    .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                    .and_then(|v| v.get("coverage")?.get("next")?.get("ready")?.as_bool())
                    .unwrap_or(false);
                from_status || from_cfg
            } else {
                false
            };
            Some((cfg, next_ready))
        });
        let (
            embedding_active,
            embedding_next,
            embedding_ready,
            embedding_configured,
            embedding_base_url,
        ) = match emb_cfg {
            Some((cfg, next_ready)) => (
                trimmed_non_empty(Some(&cfg.active.model))
                    .or_else(|| trimmed_non_empty(env("EMBEDDING_MODEL").as_deref()))
                    .or_else(|| trimmed_non_empty(env("EMBED_MODEL").as_deref())),
                cfg.next
                    .as_ref()
                    .and_then(|n| trimmed_non_empty(Some(&n.model))),
                next_ready,
                true,
                cfg.active.base_url.filter(|s| !s.trim().is_empty()),
            ),
            None => (
                trimmed_non_empty(env("EMBEDDING_MODEL").as_deref())
                    .or_else(|| trimmed_non_empty(env("EMBED_MODEL").as_deref())),
                None,
                false,
                false,
                None,
            ),
        };

        // 2. Reranker settings (SQLite + env)
        let rerank_snap =
            crate::reranker_routes::read(&app_clone, reranker_installed.as_deref()).ok();
        let (reranker_model, reranker_tei, reranker_enabled, reranker_choice) = match rerank_snap {
            Some(snap) => {
                let model = trimmed_non_empty(snap.env.get("RERANK_MODEL").map(String::as_str));
                let tei = snap
                    .env
                    .get("RERANK_BACKEND")
                    .is_some_and(|s| s.trim().eq_ignore_ascii_case("tei"));
                let enabled = configured_flag(
                    snap.env
                        .get("NOEVIA_FEATURE_RAG_RERANK")
                        .map(String::as_str),
                );
                let choice = if admin {
                    wtf16::parse(&snap.view.json()).ok()
                } else {
                    None
                };
                (model, tei, enabled, choice)
            }
            None => {
                let model = trimmed_non_empty(env("RERANK_MODEL").as_deref());
                let tei =
                    env("RERANK_BACKEND").is_some_and(|s| s.trim().eq_ignore_ascii_case("tei"));
                let enabled = configured_flag(env("NOEVIA_FEATURE_RAG_RERANK").as_deref());
                (model, tei, enabled, None)
            }
        };

        // 3. Decision + sensitivity settings (SQLite + env; fail-closed if store unreadable)
        let decision_state = DecisionState::new(DecisionEnv::from_lookup(&env));
        let described = app_clone
            .identity
            .store_blocking()
            .ok()?
            .read(|r| decision_state.describe(r))
            .ok()?;

        let dec = described.get("decision");
        let mut decision_fields = vec![
            ("model", dec.get("model").clone()),
            ("state", dec.get("state").clone()),
        ];
        // Phase 1 of the 2026-12-01 rename: the old id beside the profile id, for one release.
        if let JValue::Str(old) = dec.get("legacyModel") {
            decision_fields.push(("legacyModel", JValue::Str(old.clone())));
        }
        if admin {
            decision_fields.push(("source", dec.get("source").clone()));
            if !matches!(dec.get("modelSource"), JValue::Undefined) {
                decision_fields.push(("modelSource", dec.get("modelSource").clone()));
            }
            decision_fields.push((
                "models",
                JValue::Arr(
                    DECISION_MODELS
                        .iter()
                        .map(|m| JValue::Str((*m).to_owned()))
                        .collect(),
                ),
            ));
            let dep_model = profile_for(&env("COWORK_DECISION_MODEL").unwrap_or_default()).id;
            decision_fields.push(("deploymentModel", JValue::Str(dep_model.to_owned())));
        }
        let decision = JValue::obj(decision_fields);

        let sens = described.get("sensitivity");
        let mut sensitivity_fields = vec![
            ("model", sens.get("model").clone()),
            ("state", sens.get("state").clone()),
            (
                "shared",
                JValue::Bool(sens.get("shared").as_bool() == Some(true)),
            ),
        ];
        if let JValue::Str(old) = sens.get("legacyModel") {
            sensitivity_fields.push(("legacyModel", JValue::Str(old.clone())));
        }
        let sensitivity = JValue::obj(sensitivity_fields);

        // 4. Document workers (OCR + Docling; fail-closed if machines store unreadable)
        let workers = document_workers::read(app_clone.config.data_dir.as_deref()).ok()?;
        let ocr = trimmed_non_empty(env("OCR_BASE_URL").as_deref()).is_some()
            || workers.assigned(WorkerKind::Ocr).is_some();
        let documents = trimmed_non_empty(env("DOCLING_BASE_URL").as_deref()).is_some()
            || workers.assigned(WorkerKind::Documents).is_some();

        Some(BlockingFacts {
            embedding_active,
            embedding_next,
            embedding_ready,
            embedding_configured,
            embedding_base_url,
            reranker_model,
            reranker_tei,
            reranker_enabled,
            reranker_choice,
            decision,
            sensitivity,
            ocr,
            documents,
        })
    })
    .await
    .ok()??;

    // 5. Async reads: managed embedding service status + admin served models check
    let (service, served) = tokio::join!(embedding_service_status(app), async {
        if admin {
            served_embedding_models(blocking.embedding_base_url.as_deref()).await
        } else {
            None
        }
    });

    let installed_val = match installed_raw {
        Some(list) => JValue::Arr(
            list.into_iter()
                .map(|m| {
                    let name = m.get("name").clone();
                    let name_str = m.get("name").as_str().unwrap_or("").to_owned();
                    let labels = match m.get("labels") {
                        JValue::Arr(a) => JValue::Arr(a.clone()),
                        _ => JValue::Arr(Vec::new()),
                    };
                    let mut fields = vec![
                        ("name", name),
                        ("labels", labels),
                        (
                            "missingFile",
                            JValue::Bool(m.get("missingFile").as_bool() == Some(true)),
                        ),
                        (
                            "servedElsewhere",
                            JValue::Bool(m.get("servedElsewhere").as_bool() == Some(true)),
                        ),
                        (
                            "unloaded",
                            JValue::Bool(m.get("loaded").as_bool() == Some(false)),
                        ),
                    ];
                    if admin {
                        let served_val = match served.as_deref() {
                            Some(ids) => {
                                JValue::Bool(embedding_worker::serves_model(ids, &name_str))
                            }
                            None => JValue::Null,
                        };
                        fields.push(("served", served_val));
                    }
                    JValue::obj(fields)
                })
                .collect(),
        ),
        None => JValue::Null,
    };

    let managed = service.as_ref().is_some_and(|s| s.managed);
    let enabled = service.as_ref().is_none_or(|s| s.enabled);

    let mut emb_fields = vec![
        (
            "active",
            blocking.embedding_active.map_or(JValue::Null, JValue::Str),
        ),
        (
            "next",
            blocking.embedding_next.map_or(JValue::Null, JValue::Str),
        ),
        ("ready", JValue::Bool(blocking.embedding_ready)),
        ("configured", JValue::Bool(blocking.embedding_configured)),
        ("managed", JValue::Bool(managed)),
        ("enabled", JValue::Bool(enabled)),
    ];
    if admin {
        emb_fields.push((
            "baseUrl",
            blocking
                .embedding_base_url
                .map_or(JValue::Null, JValue::Str),
        ));
    }
    let embedding = JValue::obj(emb_fields);

    let mut reranker_fields = vec![
        (
            "model",
            blocking.reranker_model.map_or(JValue::Null, JValue::Str),
        ),
        ("tei", JValue::Bool(blocking.reranker_tei)),
        ("enabled", JValue::Bool(blocking.reranker_enabled)),
    ];
    if let Some(choice) = blocking.reranker_choice {
        reranker_fields.push(("choice", choice));
    }
    let reranker = JValue::obj(reranker_fields);

    let result = JValue::obj([
        ("installed", installed_val),
        ("embedding", embedding),
        ("reranker", reranker),
        ("decision", blocking.decision),
        ("sensitivity", blocking.sensitivity),
        ("ocr", JValue::Bool(blocking.ocr)),
        ("documents", JValue::Bool(blocking.documents)),
    ]);

    let encoded_len = wtf16::stringify(&result)?.len();
    if encoded_len > CAP {
        return None;
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_switch_is_strict_and_never_echoes_bad_values() {
        assert_eq!(parse_switch(None), Ok(false));
        assert_eq!(parse_switch(Some("")), Ok(false));
        assert_eq!(parse_switch(Some("0")), Ok(false));
        assert_eq!(parse_switch(Some("1")), Ok(true));
        for bad in ["true", "rust", "yes", "on", "2", "secret-assignments-val"] {
            let res = parse_switch(Some(bad));
            assert!(res.is_err(), "expected error for {bad:?}");
            if let Err(err) = res {
                assert!(err.contains(SWITCH), "{err}");
                assert!(!err.contains(bad), "must not echo raw value: {err}");
            }
        }
    }
}
