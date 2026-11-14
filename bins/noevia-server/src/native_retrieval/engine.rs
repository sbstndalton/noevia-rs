//! `NOEVIA_RUST_RETRIEVAL_ENGINE`: the native search's query embedding under the front's embedding
//! admission lease, which is what lifts its "shared engine target" deferral.
//!
//! Node embeds every query (`rag.cjs` `embedOnce`) inside `enterInference()`, the model manager's
//! maintenance-gate inference count (`index.cjs` `rag.init` `inferenceGuard`), and a target with no
//! address of its own goes to the shared inference engine with the inference key
//! (`inferenceHeaders()`). The front holds that same count through its admission authority: a
//! `{model, embedding: true}` lease (core `inference-admission-lease.cjs`), which takes exactly
//! `modelManager.enterInference()` and nothing else (no text-model load, no gate queue). So with
//! this switch at `lease`:
//! - every native query embed takes that lease first and gives it back when the embed ends, as
//!   Node's count is held around `embedOnce` (which lifts the named difference "a lease taken while
//!   the embed is in flight does not wait for it");
//! - a target with no address of its own is embedded natively on the shared engine, with the
//!   inference key as Node's `inferenceHeaders()` sends it (`INFERENCE_API_KEY`, else
//!   `LEMONADE_API_KEY`, never `local`), instead of deferring to Node.
//!
//! Values: `off` (the default; unset or empty too) keeps today's behaviour byte for byte: no lease,
//! no inference key, and a shared-engine target defers to Node. `lease`: as above. Case does not
//! count; anything else refuses the start, as the other switches do. It only matters while
//! `NOEVIA_RUST_RETRIEVAL` is `shadow` or `on`, and without the front's pairing (the store listener
//! and its secret) `lease` acts as `off`, with one line at start.
//!
//! A refused lease (maintenance holds the gate, Core has no admission session yet, Core did not
//! answer) defers to Node, which then meets its own gate: the answer is Node's either way. A lease
//! lost while the embed runs stops the embed and answers no hits: Node's count is never lost, and
//! the embed already went out, so asking Node to embed again would send a second request.
//!
//! PAIRING: [`Ask::Embedding`] must reach only a Core whose admission route knows
//! `embedding: true`; an older Core treats it as a text-engine load (engine-admission's "PAIRED
//! ONLY"). So the lease is asked only while `embedding-worker-status.json` is this start's
//! current snapshot ([`paired`]) AND says `ownershipStatus: "confirmed"`: the worker writes that only
//! after Core answered its boot-bound `embedding-background-v1` ownership proof, the same pairing
//! its own leases rely on (it keeps republishing the snapshot while unconfirmed, so a current
//! snapshot alone proves nothing). Without it (the worker idle or unconfirmed, another owner, a
//! stale file) the search behaves as `off`: no lease, and a shared-engine target defers. The
//! release assembler should still refuse `lease` without such a Core (see the council p16 report).

use std::future::Future;
use std::sync::Arc;

use engine_admission::{Admission, Ask, Lease};
use model_stream::Cancel;

/// `NOEVIA_RUST_RETRIEVAL_ENGINE`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Engine {
    #[default]
    Off,
    Lease,
}

impl Engine {
    pub fn parse(value: Option<&str>) -> Result<Engine, String> {
        match value
            .map(str::trim)
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "" | "off" => Ok(Engine::Off),
            "lease" => Ok(Engine::Lease),
            _ => Err("NOEVIA_RUST_RETRIEVAL_ENGINE must be off or lease".to_owned()),
        }
    }
}

/// The error an embed answers when its lease was refused; the search defers to Node on it.
pub const REFUSED: &str = "embedding admission refused";
/// The error an embed answers when its lease ended while it ran; the search answers no hits.
pub const LOST: &str = "embedding admission lost";

/// The key Node's `inferenceHeaders()` sends (`INFERENCE_API_KEY || LEMONADE_API_KEY`, none for
/// `local`). Never logged.
pub fn inference_key(get: &impl Fn(&str) -> Option<String>) -> Option<String> {
    ["INFERENCE_API_KEY", "LEMONADE_API_KEY"]
        .iter()
        .find_map(|key| get(key).filter(|s| !s.is_empty()))
        .filter(|s| s != "local")
}

/// Whether `status` (the worker's `embedding-worker-status.json`) is this start's current snapshot
/// (`project_retrieval::policy::current_snapshot`: this protocol, this start, at most 15 s old) with
/// Core's ownership proof confirmed (`ownershipStatus: "confirmed"`, `runtime.rs`).
pub fn paired(status: Option<&serde_json::Value>, start: &str, now_ms: f64) -> bool {
    !start.is_empty()
        && status.is_some_and(|s| {
            project_retrieval::policy::current_snapshot(s, start, now_ms).is_some()
                && s.get("ownershipStatus").and_then(serde_json::Value::as_str) == Some("confirmed")
        })
}

/// [`paired`] over the file in `data_dir`, read on the blocking pool; unreadable = not paired.
pub async fn paired_now(data_dir: &std::path::Path, start: &str, now_ms: f64) -> bool {
    let file = data_dir.join("embedding-worker-status.json");
    let status = tokio::task::spawn_blocking(move || {
        std::fs::read(file)
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
    })
    .await
    .ok()
    .flatten();
    paired(status.as_ref(), start, now_ms)
}

/// One held lease as [`admitted`] uses it: the front's [`Lease`], or a test's.
pub trait Held: Send {
    /// Resolves once the lease no longer holds.
    fn until_lost(&self) -> impl Future<Output = ()> + Send + '_;
    /// Gives it back (bounded).
    fn give_back(self) -> impl Future<Output = ()> + Send;
}

/// Who issues the lease: the front's [`Admission`], or a test's.
pub trait Gate: Sync {
    type Held: Held;
    /// The embedding lease for `model`, or `None` when it was refused or not answered.
    fn admit<'a>(&'a self, model: &'a str) -> impl Future<Output = Option<Self::Held>> + Send + 'a;
}

impl Held for Lease {
    fn until_lost(&self) -> impl Future<Output = ()> + Send + '_ {
        Lease::lost(self).cancelled()
    }
    fn give_back(self) -> impl Future<Output = ()> + Send {
        Lease::release(self)
    }
}

impl Gate for Arc<Admission> {
    type Held = Lease;
    fn admit<'a>(&'a self, model: &'a str) -> impl Future<Output = Option<Lease>> + Send + 'a {
        // Dropping this future (the search's caller left) gives an issued ticket back.
        let cancel = Cancel::new();
        async move {
            Admission::enter(self, Ask::Embedding { model }, &cancel)
                .await
                .ok()
        }
    }
}

/// `embed` inside the embedding lease for `model`: not started unless the lease is granted
/// ([`REFUSED`]), stopped when the lease is lost ([`LOST`]), and the lease is given back once it
/// ends, whatever its result.
pub async fn admitted<G: Gate, T>(
    gate: &G,
    model: &str,
    embed: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    let Some(held) = gate.admit(model).await else {
        return Err(REFUSED.to_owned());
    };
    let result = {
        let lost = held.until_lost();
        tokio::pin!(lost);
        tokio::select! {
            biased;
            () = &mut lost => Err(LOST.to_owned()),
            r = embed => r,
        }
    };
    held.give_back().await;
    result
}

#[cfg(test)]
mod tests;
