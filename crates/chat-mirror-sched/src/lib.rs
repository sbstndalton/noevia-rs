//! The chat change-journal consumer and the Diary mirror scheduler (sbstndalton/noevia#2153, #741),
//! ported from noevia-core `chat-change-journal.cjs` and `chat-vault-mirror.cjs` (the scheduling
//! half). The per-chat brain scheduler (#742) was removed with the Logseq chat graph (noevia#3488).
//!
//! What lives here is the *when*: which users are read, how a journal entry becomes a scheduled
//! mirror pass, the debounce, the coalescing, the backoff and the retry. What a mirror pass
//! *does* (the Diary file writes) is the work executor behind [`MirrorExecutor`]; the server
//! binary supplies one that calls the Node process's private loopback endpoint. That executor is
//! the part still to port.
//!
//! No lock is held across an await, every timer is owned by the scheduler that set it (dropping
//! the scheduler stops them), and an executor that fails or panics fails only its own user's pass.

use std::future::Future;
use std::pin::Pin;

pub mod journal;
pub mod mirror;
mod timer;

/// Grep marker for noevia deploy/tools/assemble-release.sh: this build consumes the chat change
/// journal natively and schedules the Diary mirror (the paired Core keeps only the work executor).
pub const MARKER: &str = "noevia-chat-mirror-scheduler/1";

/// A boxed, owned future (the executors' methods return one so a scheduler can spawn it and
/// survive its panic).
pub type BoxFut<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// What one mirror pass came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MirrorOutcome {
    /// Every chat of the pass is in the vault.
    Done,
    /// The mirror is off (or unavailable) for this account: nothing was written, nothing to retry.
    Off,
    /// Some note failed, or the executor could not be reached: retried on the backoff.
    Failed,
}

/// The mirror's work: one pass for one account over the chats that changed since the last one
/// (`dirty`; empty means "look at everything"). Never called twice at once for one account.
pub trait MirrorExecutor: Send + Sync + 'static {
    fn sync(&self, user: &str, dirty: Vec<String>) -> BoxFut<MirrorOutcome>;
}

/// Where the scheduling code writes what Node's `log` callbacks wrote.
pub trait Log: Send + Sync + 'static {
    fn line(&self, text: &str);
}

/// Logs to stderr, as the server's other workers do.
pub struct StderrLog;

impl Log for StderrLog {
    fn line(&self, text: &str) {
        eprintln!("noevia-server: {text}");
    }
}
