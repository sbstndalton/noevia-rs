//! One chat's brain build (sbstndalton/noevia#742), ported from noevia-core `chat-brain.cjs`
//! `createBrainBuilder` (the reasoner call: admission, deadline, fallbacks, `brain.*` decision lines) and
//! `createBrainRunner` (opt-out, gone chat, up-to-date check, deleted while building #811, failed replies left
//! out #2116), plus `framing-reasoner.cjs` `admitReasoner`, as a [`chat_mirror_sched::BrainExecutor`].
//!
//! The pure half (schema, parser, record storage, clip) is `server_projects::chat_brain`; the transcript is
//! `server_export::markdown::render_as_node` (core's `chatMarkdown`) and the failed-reply rule
//! `chat_prepare::history::is_failed_turn` (core's `isFailedTurn`).
//!
//! The server runs it only under `NOEVIA_RUST_CHAT_BRAIN=1` (bins/noevia-server `chat_brain_front.rs`); unset,
//! every brain build still goes to core over the loopback bridge (`/internal/chat-mirror/brain`).

pub mod admit;
pub mod builder;
pub mod decision_log;
pub mod engine;
pub mod runner;
pub mod wired;

pub use builder::{Build, Builder, BuilderDeps, Completion, Fallback, Message};
pub use runner::{BrainStore, DirStore, Runner, Source};

/// A boxed, owned future (as chat-mirror-sched's executors return).
pub use chat_mirror_sched::BoxFut;
