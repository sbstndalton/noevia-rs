//! noevia-core's `server/llamacpp-manager.cjs` `keepAlongside` in Rust (port queue 41b): the small
//! models that may stay beside the chat model on a multi-slot engine, the list [`crate::admit_reasoner`]
//! takes as `keep`.
//!
//! A pure function over its inputs, nothing is read here:
//! - the installed embedding configuration, its active and next targets (`embedding-config.cjs`
//!   `current()`); without one, the environment's `EMBEDDING_BASE_URL` / `EMBEDDING_MODEL` /
//!   `EMBED_MODEL`;
//! - the reranker's effective environment (`rerank-settings.cjs` `current().effectiveEnv()`), which
//!   the caller passes only when the reranker settings are installed AND `env` is the process env;
//!   otherwise `env` itself decides, as in Node.
//!
//! Whether the reranker is enabled and on the shared engine is
//! [`project_retrieval::policy::rerank_target`], already checked against `rerank-target.cjs`.
//!
//! Replayed against tests/fixtures/keep-alongside.v1.json, recorded from the Node function by
//! tools/gen-keep-fixtures.cjs (the sha256 of each source in [`KEEP_SOURCES`]).
//!
//! # What row 41w wires
//!
//! Nothing calls this yet. Row 41w gives `admit_reasoner` its three inputs natively: keep =
//! `keep_alongside(env, EmbedConfigState read (active, next), row 09's reranker effective env)`,
//! the loaded answer model = `maint.last_loaded()`
//! (bins/noevia-server/src/model_maint/model_state.rs:45), and the load guard =
//! `model_maint` `load_refusal`.

use std::collections::HashMap;

use chat_turn::js::trim;
use embedding_migration::Target;
use project_retrieval::policy::rerank_target;

/// The sha256 of every noevia-core source the recorded answers come from (core 0e995b5).
pub const KEEP_SOURCES: [(&str, &str); 4] = [
    (
        "llamacpp-manager.cjs",
        "16ae12d8f521f0b2609c635991c4deca1ac935d84f1080c5d874bc2e46c44fec",
    ),
    (
        "embedding-config.cjs",
        "7ece65f0c32f29cb796d301eadf45de432fa125d0e50d3cec539347295d01498",
    ),
    (
        "rerank-settings.cjs",
        "989f43a8181f529406ed1428c421acd6dd10f4ec2e804ed2e5fbe31ef2d2b13e",
    ),
    (
        "rerank-target.cjs",
        "66f4a7f2b60e54737b0af78683ed74dcb2ff1e2e0fce762cf3bc5940bc192084",
    ),
];

/// `keepAlongside(env)`.
///
/// `embedding` is the installed configuration's `(active, next)`, `None` when none is installed:
/// the models of its targets served by the engine (no base URL) are kept and the environment is
/// not read. Without one, `EMBEDDING_BASE_URL` (trimmed) set means a sidecar serves embeddings and
/// nothing is kept, else `EMBEDDING_MODEL || EMBED_MODEL`. The names are split on U+0000 and the
/// empty ones and `default` dropped. Then the reranker model, when `rerank_target` of
/// `rerank_env.unwrap_or(env)` is enabled and on the shared engine.
pub fn keep_alongside(
    env: &HashMap<String, String>,
    embedding: Option<(&Target, Option<&Target>)>,
    rerank_env: Option<&HashMap<String, String>>,
) -> Vec<String> {
    let get = |k: &str| env.get(k).map(String::as_str).filter(|v| !v.is_empty());
    let joined = match embedding {
        Some((active, next)) => std::iter::once(active)
            .chain(next)
            .filter(|t| t.base_url.as_deref().unwrap_or_default().is_empty())
            .map(|t| t.model.as_str())
            .collect::<Vec<_>>()
            .join("\u{0}"),
        None if !trim(get("EMBEDDING_BASE_URL").unwrap_or_default()).is_empty() => String::new(),
        None => get("EMBEDDING_MODEL")
            .or_else(|| get("EMBED_MODEL"))
            .unwrap_or_default()
            .to_owned(),
    };
    let mut keep: Vec<String> = joined
        .split('\u{0}')
        .filter(|m| !m.is_empty() && *m != "default")
        .map(str::to_owned)
        .collect();
    let target = rerank_target(rerank_env.unwrap_or(env));
    if target.enabled && target.shared {
        if let Some(model) = target.model.filter(|m| !m.is_empty()) {
            keep.push(model);
        }
    }
    keep
}
