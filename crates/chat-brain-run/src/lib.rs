//! One chat's brain build (sbstndalton/noevia#742), ported from noevia-core `chat-brain.cjs`
//! `createBrainBuilder` (the reasoner call: admission, deadline, fallbacks, `brain.*` decision lines) and
//! `createBrainRunner` (opt-out, gone chat, up-to-date check, deleted while building #811, failed replies left
//! out #2116), as a [`chat_mirror_sched::BrainExecutor`].
//!
//! Unused on main: the server still hands every brain build to core over the loopback bridge. Wiring this in
//! (behind an off switch) is a later step.
