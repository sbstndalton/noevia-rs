//! Which served models may answer a chat (sbstndalton/noevia#3516, ported from the monorepo's
//! #3544): decided by what each model is assigned to and by what the model itself says, never by
//! the model's name or its file's name.
//!
//! A served model is not a chat model when
//! - `models.roles.json` beside `models.ini` gives its section an explicit role other than `chat`
//!   (`system-routing` is the system-one / decision role);
//! - it is the model a non-chat service is assigned: the embedding service (its environment and
//!   `embedding-config.json`), the reranker (the deployment's environment and the saved reranker
//!   settings), or the decision and sensitivity services (their saved settings and environment);
//! - the router started it with an embedding or reranking flag (`--embedding(s)`, `--rerank(ing)`:
//!   its labels);
//! - its GGUF header says so: an encoder or embedding architecture, or a `<arch>.pooling_type`
//!   (mean, cls, last: vectors; rank: scores). Read only where the models directory is mounted
//!   beside the front, once per file: the answer is cached by path, modification time and size, so
//!   a turn never reads a header.
//!
//! Every source is read on its own and the names are united: one that cannot be read never drops
//! what the others gave.

use crate::decision_state::{DecisionEnv, DecisionState};
use crate::model_sizing::Sizing;
use crate::App;
use prompt_framing::json::Value;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The explicit section role that marks a chat model; every other explicit role is not one.
pub const CHAT_ROLE: &str = "chat";

/// The model names that are not chat models by assignment or by their own header (trimmed).
#[derive(Debug, Clone, Default)]
pub struct Assigned {
    non_chat: HashSet<String>,
}

impl Assigned {
    /// The given names (trimmed; empty ones are skipped).
    pub fn of<I, S>(names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Assigned {
            non_chat: names
                .into_iter()
                .map(|n| n.as_ref().trim().to_owned())
                .filter(|n| !n.is_empty())
                .collect(),
        }
    }

    /// Whether `name` is the model of a non-chat service (or its header says it returns vectors
    /// or scores).
    pub fn is_non_chat(&self, name: &str) -> bool {
        self.non_chat.contains(name.trim())
    }

    /// The current assignments, each source read on its own. Blocking (a settings file and one
    /// store read): run it on the blocking pool.
    ///
    /// `DecisionState::describe` always names a model (the profile's when the service is off), so
    /// that name counts as assigned even then; it is never a chat model's name in practice.
    pub fn read(app: &App) -> Self {
        let (mut names, _complete) =
            crate::auto_roles_routes::sidecar_names_partial(app, app.config.data_dir.as_deref());
        let env = DecisionEnv::from_lookup(&|k| std::env::var(k).ok());
        names.extend(env.model.iter().cloned());
        names.extend(env.sensitivity_model.iter().cloned());
        if let Ok(store) = app.identity.store_blocking() {
            let state = DecisionState::new(env);
            if let Ok(described) = store.read(|r| state.describe(r)) {
                for service in ["decision", "sensitivity"] {
                    if let Some(model) = described.get(service).get("model").as_str() {
                        names.insert(model.to_owned());
                    }
                }
            }
        }
        Assigned::of(names)
    }

    /// Adds every listed model whose cached GGUF header says it is an embedding or reranking
    /// model. A file that is not mounted or cannot be read adds nothing.
    #[must_use]
    pub fn with_header_kinds<'a>(
        mut self,
        sizing: &Sizing,
        rows: impl IntoIterator<Item = &'a Value>,
    ) -> Self {
        for row in rows {
            let Some(id) = crate::model_state_routes::id_of(row) else {
                continue;
            };
            let args = crate::model_state_routes::args_of(row);
            let path = crate::model_state_routes::model_path(&args);
            self = self.with_header_of(sizing, &id, path);
        }
        self
    }

    /// [`Assigned::with_header_kinds`] for one model's file path.
    #[must_use]
    pub fn with_header_of(mut self, sizing: &Sizing, name: &str, path: Option<&str>) -> Self {
        if path.is_some_and(|p| header_kind(sizing, p).is_some_and(|k| k != HeaderKind::Other)) {
            self.non_chat.insert(name.trim().to_owned());
        }
        self
    }
}

/// [`Assigned::read`] on the blocking pool (none when the task fails).
pub async fn assigned(app: &Arc<App>) -> Assigned {
    let app = Arc::clone(app);
    tokio::task::spawn_blocking(move || Assigned::read(&app))
        .await
        .unwrap_or_default()
}

/// A label the router's launch flags give a model that returns vectors or scores.
pub fn is_non_chat_label(label: &str) -> bool {
    matches!(
        label.to_ascii_lowercase().as_str(),
        "embedding" | "embeddings" | "rerank" | "reranking" | "reranker"
    )
}

/// Whether the served model `name` can answer a chat prompt: no explicit non-chat section role, not
/// a non-chat service's model (or a model whose header says so), and no embedding or reranking
/// launch label. The name itself decides nothing.
pub fn is_chat_model(
    section_roles: &HashMap<String, String>,
    assigned: &Assigned,
    name: &str,
    labels: &[String],
) -> bool {
    let key = name.trim();
    if key.is_empty() {
        return false;
    }
    if section_roles
        .get(key)
        .is_some_and(|role| role.as_str() != CHAT_ROLE)
    {
        return false;
    }
    !assigned.is_non_chat(key) && !labels.iter().any(|l| is_non_chat_label(l))
}

// ── The GGUF header's word (cached) ──────────────────────────────────────────────────────────

/// What a model file's header says it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderKind {
    /// Returns vectors.
    Embedding,
    /// Returns relevance scores.
    Rerank,
    /// Neither: it generates text (or the header says nothing).
    Other,
}

/// llama.cpp `llama_pooling_type`: none 0, mean 1, cls 2, last 3, rank 4.
const POOLING_RANK: i128 = 4;
/// A cached answer is trusted this long before the file's size and time are looked at again.
const FRESH: Duration = Duration::from_secs(30);
/// Bound on the cache (cleared when full).
const MAX_CACHED: usize = 512;

struct Cached {
    checked: Instant,
    stamp: (i128, u64),
    kind: HeaderKind,
}

fn cache() -> &'static Mutex<HashMap<String, Cached>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Cached>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The header's word on the model file at the router's container path `container` (`/models/…`),
/// `None` when the file is not mounted here or its header cannot be read (never cached, so a file
/// that appears later is read then). A read happens once per file version, not per turn.
pub(crate) fn header_kind(sizing: &Sizing, container: &str) -> Option<HeaderKind> {
    let now = Instant::now();
    if let Ok(map) = cache().lock() {
        if let Some(hit) = map.get(container) {
            if now.duration_since(hit.checked) < FRESH {
                return Some(hit.kind);
            }
        }
    }
    let (real, _) = sizing.local_file_path(container)?;
    let stamp = stamp_of(&real)?;
    if let Ok(mut map) = cache().lock() {
        if let Some(hit) = map.get_mut(container) {
            if hit.stamp == stamp {
                hit.checked = now;
                return Some(hit.kind);
            }
        }
    }
    let kind = read_kind(&real)?;
    if let Ok(mut map) = cache().lock() {
        if map.len() >= MAX_CACHED {
            map.clear();
        }
        map.insert(
            container.to_owned(),
            Cached {
                checked: now,
                stamp,
                kind,
            },
        );
    }
    Some(kind)
}

fn stamp_of(file: &Path) -> Option<(i128, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(file).ok()?;
    Some((
        i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec()),
        meta.len(),
    ))
}

fn read_kind(file: &Path) -> Option<HeaderKind> {
    let raw = gguf::read_raw_stream(std::fs::File::open(file).ok()?).ok()?;
    Some(kind_of(&raw))
}

/// The header's word: a pooling type (rank = scores, any other = vectors; a text generator sets
/// none), else an encoder or embedding architecture.
fn kind_of(raw: &gguf::Raw) -> HeaderKind {
    let Some(gguf::Value::Str(arch)) = raw.get("general.architecture") else {
        return HeaderKind::Other;
    };
    let pooling = match raw.get(&format!("{arch}.pooling_type")) {
        Some(gguf::Value::Int(n)) => *n,
        _ => 0,
    };
    if pooling == POOLING_RANK {
        return HeaderKind::Rerank;
    }
    let lower = arch.trim().to_ascii_lowercase();
    if pooling > 0 || lower.ends_with("bert") || lower == "t5encoder" || lower.contains("embedding")
    {
        return HeaderKind::Embedding;
    }
    HeaderKind::Other
}

/// The model path `--model` / `-m` names in the router's `status.args` of `model` in a parsed
/// listing (`None` when the listing does not name it).
pub fn path_of(listing: &Value, model: &str) -> Option<String> {
    let Some(Value::Arr(rows)) = listing.get("data") else {
        return None;
    };
    let same = |s: &[u16]| s.iter().copied().eq(model.encode_utf16());
    let entry = rows
        .iter()
        .find(|m| matches!(m.get("id"), Some(Value::Str(id)) if same(id)))?;
    let Some(Value::Arr(args)) = entry.get("status").and_then(|s| s.get("args")) else {
        return None;
    };
    let at = args.iter().position(|a| {
        matches!(a, Value::Str(s) if s.iter().copied().eq("--model".encode_utf16())
            || s.iter().copied().eq("-m".encode_utf16()))
    })?;
    match args.get(at + 1) {
        Some(Value::Str(p)) => String::from_utf16(p).ok(),
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// A minimal GGUF v3 header: string and u32 metadata, no tensors.
    fn gguf_bytes(strings: &[(&str, &str)], ints: &[(&str, u32)]) -> Vec<u8> {
        let mut out = b"GGUF".to_vec();
        out.extend(3u32.to_le_bytes());
        out.extend(0u64.to_le_bytes());
        out.extend(((strings.len() + ints.len()) as u64).to_le_bytes());
        let key = |out: &mut Vec<u8>, k: &str| {
            out.extend((k.len() as u64).to_le_bytes());
            out.extend(k.as_bytes());
        };
        for (k, v) in strings {
            key(&mut out, k);
            out.extend(8u32.to_le_bytes());
            out.extend((v.len() as u64).to_le_bytes());
            out.extend(v.as_bytes());
        }
        for (k, v) in ints {
            key(&mut out, k);
            out.extend(4u32.to_le_bytes());
            out.extend(v.to_le_bytes());
        }
        out
    }

    fn kind(strings: &[(&str, &str)], ints: &[(&str, u32)]) -> HeaderKind {
        let raw = gguf::read_raw_bytes(&gguf_bytes(strings, ints)).unwrap();
        kind_of(&raw)
    }

    #[test]
    fn the_header_says_vectors_scores_or_text() {
        let arch = |a| [("general.architecture", a)];
        assert_eq!(kind(&arch("llama"), &[]), HeaderKind::Other);
        assert_eq!(
            kind(&arch("qwen3"), &[("qwen3.pooling_type", 0)]),
            HeaderKind::Other
        );
        // Decoder architectures mark an embedding model by pooling, not by name.
        assert_eq!(
            kind(&arch("qwen3"), &[("qwen3.pooling_type", 3)]),
            HeaderKind::Embedding
        );
        assert_eq!(
            kind(&arch("qwen3"), &[("qwen3.pooling_type", 4)]),
            HeaderKind::Rerank
        );
        assert_eq!(kind(&arch("nomic-bert"), &[]), HeaderKind::Embedding);
        assert_eq!(kind(&arch("gemma-embedding"), &[]), HeaderKind::Embedding);
        assert_eq!(
            kind(&arch("bert"), &[("bert.pooling_type", 4)]),
            HeaderKind::Rerank
        );
        assert_eq!(kind(&[], &[]), HeaderKind::Other);
    }

    #[test]
    fn roles_and_assignments_decide_never_the_name() {
        let none = HashMap::new();
        let nobody = Assigned::default();
        let no_labels: [String; 0] = [];
        // A name says nothing: these are chat models until something assigns them otherwise.
        for name in [
            "syn-chat",
            "syn-embeddinggemma",
            "syn-bge-reranker",
            "syn-router",
        ] {
            assert!(is_chat_model(&none, &nobody, name, &no_labels), "{name}");
        }
        assert!(!is_chat_model(&none, &nobody, "", &no_labels));
        assert!(!is_chat_model(&none, &nobody, "  ", &no_labels));
        // The embedding/reranker/decision services' models.
        let assigned = Assigned::of([
            " syn-embeddinggemma ",
            "syn-bge-reranker",
            "",
            "syn-decider",
        ]);
        for name in [
            "syn-embeddinggemma",
            "syn-bge-reranker",
            "syn-decider",
            " syn-decider ",
        ] {
            assert!(!is_chat_model(&none, &assigned, name, &no_labels), "{name}");
        }
        assert!(is_chat_model(&none, &assigned, "syn-chat", &no_labels));
        // The router's launch labels.
        for label in ["embeddings", "Embedding", "reranking", "RERANK", "reranker"] {
            assert!(
                !is_chat_model(&none, &nobody, "syn-chat", &[label.to_owned()]),
                "{label}"
            );
        }
        assert!(is_chat_model(
            &none,
            &nobody,
            "syn-chat",
            &["vision".to_owned()]
        ));
        // Explicit section roles: any role but chat is not a chat model; chat does not override a
        // non-chat assignment.
        let roles = crate::model_kind::roles_of(
            r#"{"syn-router":" System-Routing ","syn-chat":"chat","syn-embeddinggemma":"chat","syn-other":"vectors"}"#,
        );
        assert!(!is_chat_model(&roles, &nobody, "syn-router", &no_labels));
        assert!(!is_chat_model(&roles, &nobody, "syn-other", &no_labels));
        assert!(is_chat_model(&roles, &nobody, "syn-chat", &no_labels));
        assert!(!is_chat_model(
            &roles,
            &assigned,
            "syn-embeddinggemma",
            &no_labels
        ));
    }

    #[test]
    fn the_path_of_a_listed_model_is_its_model_argument() {
        let parse = |t: &str| prompt_framing::json::parse_utf8(t.as_bytes(), 64).unwrap();
        let listing = parse(
            r#"{"data":[{"id":"a","status":{"args":["--x","--model","/models/a.gguf"]}},{"id":"b","status":{"args":["-m","/models/b.gguf"]}},{"id":"c"}]}"#,
        );
        assert_eq!(path_of(&listing, "a").as_deref(), Some("/models/a.gguf"));
        assert_eq!(path_of(&listing, "b").as_deref(), Some("/models/b.gguf"));
        assert_eq!(path_of(&listing, "c"), None);
        assert_eq!(path_of(&listing, "zzz"), None);
    }

    /// Finding 1 of the monorepo review: the strict reader fails closed when the reranker store
    /// cannot be read, the partial one reports that and still returns every name it could read.
    #[test]
    fn the_partial_reader_keeps_what_it_read_when_the_store_fails() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("embedding-config.json"),
            r#"{"active":{"model":"syn-cfg-active"}}"#,
        )
        .unwrap();
        let env: HashMap<String, String> =
            [("UI_DATA_DIR".to_owned(), d.path().display().to_string())]
                .into_iter()
                .collect();
        let app = App::new(crate::config::Config::from_lookup(|k| env.get(k).cloned()).unwrap());
        assert!(crate::auto_roles_routes::sidecar_names_native(&app, d.path()).is_err());
        let (names, complete) =
            crate::auto_roles_routes::sidecar_names_partial(&app, Some(d.path()));
        assert!(!complete);
        assert!(names.contains("syn-cfg-active"));
    }
}
