//! The [`Embedder`] of the tool and skill pickers' host (`tool_select.rs`): core `rag.cjs` `embed(texts,
//! { kind })` and `embeddingIdentity()` over the active embedding target, with the rules native
//! retrieval follows (`native_retrieval.rs`): the saved embedding configuration (the environment's
//! seed while none is saved), the embedding service as this process last observed it
//! (`embedding-worker-status.json` of this start), and only a target with its own address.
//!
//! Followed rule by rule:
//! - `embeddingIdentity()`: `` `${profile}\0${model}` `` of the active target (read by
//!   [`TargetEmbedder::refresh`] before each selection);
//! - `embed([])` answers `[]` before anything else is checked;
//! - `embeddingOff(target)`: `Embedding is turned off.` (the router reads it back as
//!   `embeddings unavailable: Embedding is turned off.`);
//! - each text is framed for the target's profile and kind (`frame(profile, texts, { kind, titles:
//!   null })`: a document has no title) and the texts are embedded on the target's own address in one
//!   batch, falling back to one request per text when the batch answer is incomplete (`embedFramed`).
//!
//! Named differences:
//! - a target without its own address embeds on the shared inference engine in Node, under Node's
//!   admission; here the call fails (`shared engine target`) and the selection is kept whole;
//! - an empty vector counts as no vector (JS: `[]` is truthy, so Node would hand it to the router);
//! - the batch's own request deadline is the worker client's 60 s; the router's 5 s deadline is the one
//!   that counts, as in Node;
//! - an unreadable configuration fails the call (`embedding configuration unavailable`); Node's
//!   `embeddingConfig.active()` keeps its last good one;
//! - the vectors come back as 32-bit floats widened to 64 (the client reads them as `f32`); Node
//!   keeps JSON's 64-bit numbers. Cosine scores can differ in the last digits, never past the
//!   router's 2-decimal reasons in practice.
use crate::tool_select::{EmbedFuture, Embedder};
use embedding_worker::{http::Http, runtime, Config as EmbeddingConfig, Target};
use project_retrieval::policy::{current_snapshot, embedding_off, observe, Observation};
use prompt_framing::embedding_input::{self, Kind, Profile};
use prompt_framing::js::units;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};
use tool_router::EmbedKind;

/// The refusal texts, as the router's reason carries them after `embeddings unavailable: `.
pub const OFF: &str = "Embedding is turned off.";
pub const SHARED_ENGINE: &str = "shared engine target";
pub const NO_CONFIG: &str = "embedding configuration unavailable";
pub const NO_CLIENT: &str = "embedding client unavailable";
pub const BAD_PROFILE: &str = "unknown embedding profile";

/// The active target and the service as last observed, read together by [`TargetEmbedder::refresh`].
#[derive(Clone, Debug, Default)]
struct Seen {
    active: Option<Target>,
    observed: Option<Observation>,
    at_ms: f64,
}

pub struct TargetEmbedder {
    http: Option<Http>,
    seed: Option<EmbeddingConfig>,
    service_url: Option<String>,
    data_dir: Option<PathBuf>,
    start: String,
    seen: Mutex<Seen>,
}

impl TargetEmbedder {
    /// From this process's environment (`INFERENCE_BASE_URL`, `EMBEDDING_SERVICE_URL`, the embedding
    /// seed), its data directory and its start id.
    pub fn from_lookup(
        get: &impl Fn(&str) -> Option<String>,
        data_dir: Option<PathBuf>,
        start: Option<String>,
    ) -> TargetEmbedder {
        let inference = get("INFERENCE_BASE_URL")
            .filter(|s| !s.is_empty())
            .or_else(|| get("LEMONADE_BASE_URL").filter(|s| !s.is_empty()))
            .unwrap_or_else(|| "http://host.docker.internal:11434".into());
        // Only targets with their own address are embedded here, so no inference key.
        TargetEmbedder {
            http: Http::new("", None, &inference, None).ok(),
            seed: runtime::seed(get).ok(),
            service_url: get("EMBEDDING_SERVICE_URL"),
            data_dir,
            start: start.unwrap_or_default(),
            seen: Mutex::new(Seen::default()),
        }
    }

    /// Reads the active target and the service's state (`observeNative()`), off the async threads.
    pub async fn refresh(&self, now_ms: f64) {
        let Some(dir) = self.data_dir.clone() else {
            self.set(None, None, now_ms);
            return;
        };
        let seed = self.seed.clone().unwrap_or_else(runtime::invalid_seed);
        let read = tokio::task::spawn_blocking(move || {
            let config = runtime::load_config(&dir, &seed).ok();
            let status: Option<serde_json::Value> =
                std::fs::read(dir.join("embedding-worker-status.json"))
                    .ok()
                    .and_then(|b| serde_json::from_slice(&b).ok());
            (config, status)
        })
        .await;
        let (config, status) = read.unwrap_or((None, None));
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        let snapshot = status
            .as_ref()
            .and_then(|s| current_snapshot(s, &self.start, now_ms));
        seen.observed = observe(seen.observed.take(), snapshot, now_ms);
        seen.active = config.map(|c| c.active);
        seen.at_ms = now_ms;
    }

    fn set(&self, active: Option<Target>, observed: Option<Observation>, now_ms: f64) {
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        *seen = Seen {
            active,
            observed,
            at_ms: now_ms,
        };
    }

    fn seen(&self) -> Seen {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// `embeddingIdentity()` of a target; `''` without one.
pub fn identity(active: Option<&Target>) -> String {
    active.map_or_else(String::new, |t| format!("{}\u{0}{}", t.profile, t.model))
}

/// The router's kind as the framing reads it.
pub fn kind(kind: EmbedKind) -> Kind {
    match kind {
        EmbedKind::Document => Kind::Document,
        EmbedKind::Query => Kind::Query,
    }
}

/// Whether (and where) one embed call may go: the target and its framing, or the failure text.
pub fn plan(
    active: Option<&Target>,
    observed: Option<&Observation>,
    now_ms: f64,
    service_url: Option<&str>,
) -> Result<(Target, Profile), &'static str> {
    let target = active.ok_or(NO_CONFIG)?;
    let base = target
        .base_url
        .as_deref()
        .filter(|b| !b.is_empty())
        .ok_or(SHARED_ENGINE)?;
    if embedding_off(observed, now_ms, service_url, Some(base)) {
        return Err(OFF);
    }
    let profile = Profile::try_from(target.profile.as_str()).map_err(|_| BAD_PROFILE)?;
    Ok((target.clone(), profile))
}

/// The texts framed for `profile` and `kind`, no titles.
pub fn framed(profile: Profile, kind: EmbedKind, texts: &[String]) -> Vec<Vec<u16>> {
    let kind = self::kind(kind);
    texts
        .iter()
        .map(|t| embedding_input::frame(profile, kind, &units(t), None))
        .collect()
}

impl Embedder for TargetEmbedder {
    fn identity(&self) -> String {
        identity(self.seen().active.as_ref())
    }

    fn embed(&self, texts: Vec<String>, kind: EmbedKind) -> EmbedFuture<'_> {
        Box::pin(async move {
            if texts.is_empty() {
                return Ok(vec![]);
            }
            let seen = self.seen();
            let (target, profile) = plan(
                seen.active.as_ref(),
                seen.observed.as_ref(),
                seen.at_ms,
                self.service_url.as_deref(),
            )
            .map_err(str::to_owned)?;
            let http = self.http.as_ref().ok_or_else(|| NO_CLIENT.to_owned())?;
            // One batch (one request inside the router's deadline), one request per text as Node's fallback.
            let vectors = http
                .embed_framed(&target, &framed(profile, kind, &texts))
                .await?;
            let out: Vec<Vec<f64>> = vectors
                .into_iter()
                .map(|v| v.into_iter().map(f64::from).collect())
                .collect();
            // Named, so the `?`s above convert into a known error type.
            Ok::<Vec<Vec<f64>>, String>(out)
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic, clippy::indexing_slicing)]
mod tests {
    use super::*;

    fn target(profile: &str, base: Option<&str>) -> Target {
        Target {
            profile: profile.to_owned(),
            model: "m".to_owned(),
            base_url: base.map(str::to_owned),
        }
    }

    #[test]
    fn identity_is_profile_nul_model() {
        assert_eq!(identity(None), "");
        assert_eq!(identity(Some(&target("p", Some("http://e")))), "p\u{0}m");
    }

    #[test]
    fn a_call_needs_a_configuration_and_an_own_address() {
        assert_eq!(plan(None, None, 0.0, None).err(), Some(NO_CONFIG));
        assert_eq!(
            plan(Some(&target("p", None)), None, 0.0, None).err(),
            Some(SHARED_ENGINE)
        );
        assert_eq!(
            plan(Some(&target("p", Some(""))), None, 0.0, None).err(),
            Some(SHARED_ENGINE)
        );
        // An address but a profile the framing does not know: refused, never sent unframed.
        assert_eq!(
            plan(
                Some(&target("no-such-profile", Some("http://e"))),
                None,
                0.0,
                None
            )
            .err(),
            Some(BAD_PROFILE)
        );
    }

    #[test]
    fn the_seed_profile_plans_and_frames_one_text_per_input() {
        // The environment's default target names a profile the framing knows.
        let seed = runtime::seed(|_| None).unwrap();
        let t = Target {
            base_url: Some("http://e".to_owned()),
            ..seed.active
        };
        let (planned, profile) = plan(Some(&t), None, 0.0, None).unwrap();
        assert_eq!(planned, t);
        let texts = vec!["a".to_owned(), "bc".to_owned()];
        let out = framed(profile, EmbedKind::Query, &texts);
        assert_eq!(out.len(), 2);
        // Framing only ever adds a prefix: each framed text ends with its own units.
        for (f, t) in out.iter().zip(&texts) {
            assert!(f.ends_with(&units(t)), "{f:?}");
        }
        assert_eq!(kind(EmbedKind::Document), Kind::Document);
        assert_eq!(kind(EmbedKind::Query), Kind::Query);
    }

    #[tokio::test]
    async fn empty_input_answers_empty_before_anything_is_checked() {
        let e = TargetEmbedder::from_lookup(&|_| None, None, None);
        assert_eq!(e.embed(vec![], EmbedKind::Query).await, Ok(vec![]));
        // No data directory: no configuration, so a real call fails open with the reason.
        e.refresh(1.0).await;
        assert_eq!(e.identity(), "");
        assert_eq!(
            e.embed(vec!["x".to_owned()], EmbedKind::Query).await,
            Err(NO_CONFIG.to_owned())
        );
    }

    #[tokio::test]
    async fn refresh_reads_the_saved_or_seeded_configuration_of_the_data_directory() {
        let dir = tempfile::tempdir().unwrap();
        let e = TargetEmbedder::from_lookup(&|_| None, Some(dir.path().to_path_buf()), None);
        e.refresh(1.0).await;
        let seed = runtime::seed(|_| None).unwrap();
        // With nothing saved, the configuration is the environment's seed (`load_config`).
        match runtime::load_config(dir.path(), &seed) {
            Ok(c) => assert_eq!(e.identity(), identity(Some(&c.active))),
            Err(_) => assert_eq!(e.identity(), ""),
        }
    }
}
