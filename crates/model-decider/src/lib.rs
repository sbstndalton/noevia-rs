//! Which of an Automatic turn's models fits the request best.
//!
//! Today's choice (noevia-core `auto-router.cjs` and `system-one-router.cjs`, ported in
//! `chat-prepare`) reads the message and names a role: Fast, Smart or Code. It never looks at
//! what the role's model measurably does well, how fast it is, how much context it holds or which
//! model is loaded. This crate adds that, from measurements:
//!
//! - [`table`]: the capability table, one versioned JSON file of what the model scorecard holds per
//!   model and quant (the suite scores, timings at three prompt sizes, native and proven context,
//!   weights size) and the policy the score weighs it with. A scripted tune can write a new file;
//!   [`Table::parse`] checks every field and refuses the whole table on any fault.
//! - [`classify`](mod@classify): the request read with fixed rules (task type, difficulty), with the
//!   decision model's verdict used only where the rules cannot tell.
//! - [`pick`]: hard filters (served, private data stays local, context, vision, tools, memory), a
//!   fit score (measured quality for the task against the wait), a margin that keeps a loaded
//!   model unless another is clearly better, and one line that explains the pick with codes only.
//!
//! What stays as it is: a pin of the caller's always wins; a Code or Creative role still gets its
//! own kind of request; a cloud candidate never answers a private turn; and without a usable table
//! or with a model the table has not measured there is no pick ([`Source::Fallback`]): the caller
//! keeps its current default.
//!
//! Pure: no file, clock, network or process is touched; the same table and request give the same
//! pick. The message is read and dropped: no part of it is in a [`Decision`] or its line.

#![forbid(unsafe_code)]

pub mod classify;
pub mod pick;
pub mod table;

pub use classify::{classify, Class, Hint};
pub use pick::{
    decide, estimate_tokens, Candidate, Decision, Request, RoleHint, Score, Source, TableState,
};
pub use table::{Difficulty, Latency, Table, TableError, Task};
