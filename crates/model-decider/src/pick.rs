//! The pick: hard filters, then a fit score per candidate, then the loaded-model margin.
//!
//! Order (the first that applies ends it):
//! 1. A pin of the caller's (a manual pick, an administrator's override) is the answer, unread.
//! 2. No usable table: no pick ([`Source::Fallback`]); the caller keeps its current default.
//! 3. Candidates that cannot answer are dropped: not served, a cloud model on a private turn, a
//!    Code or Creative role's model on a request that is not theirs (Creative only when it costs no
//!    model swap), a prompt longer than the context, images without vision, tools the model cannot
//!    take or failed every measured task with, weights over the memory budget.
//! 4. A candidate the table has no row for, or no measured suite for this task: no pick. A guess
//!    is never mixed with a measurement.
//! 5. One candidate left: it answers. A Code role on a coding request, a Creative role on a
//!    creative one: the person assigned it that job, it answers.
//! 6. The fit score, in tenths of a point:
//!    `quality x weight + role prior - latency - unproven context`, where quality is the measured
//!    task quality (over the suites every remaining candidate ran) capped at what the difficulty can use, lifted to the best candidate's when the
//!    gap is under the suites' noise; the role prior backs the person's Smart label on a hard
//!    request; latency is the estimated wait for a typical answer of this task at this prompt size.
//! 7. A candidate that is not loaded answers only if it beats the best loaded one by more than the
//!    margin: a small gain never pays for a model swap.

use crate::classify::{classify, Class, Hint};
use crate::table::{Difficulty, Latency, Row, Table, TableError, Task, Thinking};

/// The job the person assigned a candidate's model to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoleHint {
    Fast,
    Smart,
    Code,
    Creative,
}

/// One model that may answer.
#[derive(Debug, Clone, Copy)]
pub struct Candidate<'a> {
    /// The caller's name for it in the pick and the log line (a role name; never a secret).
    pub id: &'a str,
    /// What the table's rows are matched against: the model's name, its file name.
    pub names: &'a [&'a str],
    pub role: Option<RoleHint>,
    /// The engine serves it (its file is there).
    pub served: bool,
    pub loaded: bool,
    /// It runs off this machine's network trust: a cloud provider.
    pub cloud: bool,
    /// The context it is served with, when the caller knows; else the table's native size.
    pub context: Option<u32>,
    /// What the caller knows of the served model (a loaded projector, a template that takes
    /// tools); `None`: the table's row decides.
    pub vision: Option<bool>,
    pub tools: Option<bool>,
}

/// What is asked.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    /// The new message. Read by the rules, never kept.
    pub message: &'a str,
    /// The decision model's verdict, if one was asked; used only when the rules cannot tell.
    pub hint: Option<Hint>,
    pub has_images: bool,
    /// The turn has to call a tool (the tool gate requires one).
    pub needs_tools: bool,
    /// The whole prompt: system text, history, attachments and the message ([`estimate_tokens`]).
    pub prompt_tokens: u32,
    pub latency: Latency,
    /// The turn holds private data: no cloud candidate may answer.
    pub private: bool,
    /// A manual pick or an override: it wins, and nothing else is read.
    pub pinned: Option<&'a str>,
    /// Memory the weights may take, when the caller enforces one.
    pub memory_budget_mb: Option<u32>,
}

/// The table as the caller holds it.
#[derive(Debug, Clone, Copy)]
pub enum TableState<'a> {
    Ready(&'a Table),
    Missing,
    Malformed(TableError),
}

/// Where the pick comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The caller's pin.
    Override,
    /// The filters and the fit score.
    Fit,
    /// No pick: the caller's current default answers.
    Fallback,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Override => "override",
            Source::Fit => "fit",
            Source::Fallback => "fallback",
        }
    }
}

/// One candidate's score and its parts, in tenths of a point.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Score {
    pub id: String,
    pub total: i32,
    pub quality: i32,
    pub prior: i32,
    pub latency: i32,
    pub context: i32,
    pub loaded: bool,
}

/// The answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    /// The picked candidate's id; `None`: keep the current default.
    pub pick: Option<String>,
    pub source: Source,
    /// Why, as a fixed code.
    pub reason: &'static str,
    /// The rules' reading (`None` when nothing was read: an override, no table).
    pub class: Option<Class>,
    pub scores: Vec<Score>,
    pub revision: Option<String>,
    /// Prompt plus answer reserve, in tokens.
    pub need_tokens: u32,
    images: bool,
    tools: bool,
}

/// An id as the line prints it: lower-case letters, digits and `-`, at most 24; else `?`.
fn printable(id: &str) -> &str {
    if (1..=24).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        id
    } else {
        "?"
    }
}

impl Decision {
    /// One line for the log. It holds codes, ids the caller chose, numbers and the table's
    /// revision: nothing of the message.
    pub fn line(&self) -> String {
        let class = self.class.map_or_else(
            || "task=- difficulty=- sure=- hinted=-".to_string(),
            |c| {
                format!(
                    "task={} difficulty={} sure={} hinted={}",
                    c.task.as_str(),
                    c.difficulty.as_str(),
                    u8::from(c.sure),
                    u8::from(c.hinted)
                )
            },
        );
        let loaded: Vec<&str> = self
            .scores
            .iter()
            .filter(|s| s.loaded)
            .map(|s| printable(&s.id))
            .collect();
        let scores: Vec<String> = self
            .scores
            .iter()
            .map(|s| format!("{}:{}", printable(&s.id), s.total))
            .collect();
        let dash = |v: Vec<String>| {
            if v.is_empty() {
                "-".to_string()
            } else {
                v.join(",")
            }
        };
        format!(
            "pick={} source={} reason={} {class} images={} tools={} need={} loaded={} scores={} table={}",
            self.pick.as_deref().map_or("-", printable),
            self.source.as_str(),
            self.reason,
            u8::from(self.images),
            u8::from(self.tools),
            self.need_tokens,
            dash(loaded.into_iter().map(str::to_string).collect()),
            dash(scores),
            self.revision.as_deref().unwrap_or("-"),
        )
    }
}

/// A prompt's size in tokens from its UTF-8 length: three bytes a token, rounded up. Measured
/// prompts of mixed text run nearer four; the estimate errs towards "longer".
pub fn estimate_tokens(bytes: usize) -> u32 {
    u32::try_from(bytes.div_ceil(3)).unwrap_or(u32::MAX)
}

struct Fit<'a> {
    cand: &'a Candidate<'a>,
    row: &'a Row,
}

/// Picks the candidate that fits the request best. See the module docs for the order.
pub fn decide(table: TableState<'_>, req: &Request<'_>, candidates: &[Candidate<'_>]) -> Decision {
    let mut d = Decision {
        pick: None,
        source: Source::Fallback,
        reason: "no-candidate",
        class: None,
        scores: Vec::new(),
        revision: None,
        need_tokens: 0,
        images: req.has_images,
        tools: req.needs_tools,
    };
    if let Some(pin) = req.pinned {
        d.pick = Some(pin.to_string());
        d.source = Source::Override;
        d.reason = "override";
        return d;
    }
    let table = match table {
        TableState::Ready(t) => t,
        TableState::Missing => {
            d.reason = "table-missing";
            return d;
        }
        TableState::Malformed(_) => {
            d.reason = "table-malformed";
            return d;
        }
    };
    let policy = &table.policy;
    d.revision = Some(table.revision.clone());
    let class = classify(req.message, req.hint);
    d.class = Some(class);
    let need = req
        .prompt_tokens
        .saturating_add(policy.answer_reserve_tokens);
    d.need_tokens = need;

    // 3. Who may answer at all.
    let any_loaded = candidates.iter().any(|c| c.served && c.loaded);
    let mut pool: Vec<&Candidate<'_>> = Vec::new();
    let mut private_dropped = false;
    for c in candidates {
        if !c.served {
            continue;
        }
        if req.private && c.cloud {
            private_dropped = true;
            continue;
        }
        let scoped = match c.role {
            Some(RoleHint::Code) => class.task == Task::Coding,
            Some(RoleHint::Creative) => class.task == Task::Creative && (c.loaded || !any_loaded),
            _ => true,
        };
        if scoped {
            pool.push(c);
        }
    }
    if pool.is_empty() {
        d.reason = if private_dropped {
            "no-local-candidate"
        } else {
            "no-candidate"
        };
        return d;
    }
    // 4. Every one of them has to be measured.
    let mut fits: Vec<Fit<'_>> = Vec::with_capacity(pool.len());
    for cand in &pool {
        match table.row(cand.names) {
            Some(row) => fits.push(Fit { cand, row }),
            None => {
                d.reason = "unmeasured-model";
                return d;
            }
        }
    }
    let (mut short, mut blind, mut toolless) = (false, false, false);
    fits.retain(|f| {
        let limit = f
            .cand
            .context
            .map_or(f.row.native_context, |c| c.min(f.row.native_context));
        if need > limit {
            short = true;
            return false;
        }
        if req.has_images && f.cand.vision.or(f.row.vision) != Some(true) {
            blind = true;
            return false;
        }
        if req.needs_tools && (f.cand.tools == Some(false) || f.row.suites.tools() == Some(0)) {
            toolless = true;
            return false;
        }
        !matches!((req.memory_budget_mb, f.row.weights_mb), (Some(b), Some(w)) if w > b)
    });
    if fits.is_empty() {
        d.reason = if blind {
            "no-vision-model"
        } else if short {
            "too-long-for-context"
        } else if toolless {
            "no-tool-model"
        } else {
            "over-memory-budget"
        };
        return d;
    }

    // 6. The scores (also when rule 5 answers: the line shows them).
    let cap = policy.sufficient.of(class.difficulty);
    // Like with like: only the suites every remaining candidate ran.
    let shared: Vec<_> = fits
        .iter()
        .map(|f| {
            fits.iter()
                .fold(f.row.suites, |s, other| s.shared_with(&other.row.suites))
        })
        .collect();
    let mut quality: Vec<i32> = Vec::with_capacity(fits.len());
    for suites in &shared {
        let Some(q) = suites.quality(class.task) else {
            d.reason = "unmeasured-model";
            return d;
        };
        let mut q = q.min(cap);
        if req.needs_tools {
            if let Some(t) = suites.tools() {
                q = (2 * q + t.min(cap)) / 3;
            }
        }
        quality.push(q);
    }
    let best_quality = quality.iter().copied().max().unwrap_or(0);
    let weight = policy.quality_weight.of(class.difficulty);
    let per_second = match req.latency {
        Latency::Interactive => policy.latency_interactive,
        Latency::Background => policy.latency_background,
    };
    for (f, q) in fits.iter().zip(&quality) {
        let q = if best_quality - q < policy.noise {
            best_quality
        } else {
            *q
        };
        let quality_points = q * weight / 10;
        let prior = match (class.difficulty, f.cand.role) {
            (Difficulty::Hard, Some(RoleHint::Smart)) => policy.hard_role_prior,
            _ => 0,
        };
        let out = policy.answer_tokens(class.task)
            + if f.row.thinking == Thinking::Always {
                policy.thinking_tokens
            } else {
                0
            };
        let wait_ms = f.row.first_token_ms(req.prompt_tokens)
            + u64::from(out) * 10_000 / u64::from(f.row.decode_tps(req.prompt_tokens));
        let latency = i32::try_from(u64::try_from(per_second).unwrap_or(0) * wait_ms / 1000)
            .unwrap_or(i32::MAX)
            .min(policy.latency_cap);
        let context = if need > f.row.proven_context {
            policy.unproven_context
        } else {
            0
        };
        d.scores.push(Score {
            id: f.cand.id.to_string(),
            total: quality_points + prior - latency - context,
            quality: quality_points,
            prior,
            latency,
            context,
            loaded: f.cand.loaded,
        });
    }
    d.source = Source::Fit;

    // 5. One left, or the person's own assignment for this job.
    if let [only] = fits.as_slice() {
        d.pick = Some(only.cand.id.to_string());
        d.reason = if candidates.len() > 1 {
            "only-fit"
        } else {
            "only-candidate"
        };
        return d;
    }
    let assigned = fits.iter().find(|f| {
        matches!(
            (class.task, f.cand.role),
            (Task::Coding, Some(RoleHint::Code)) | (Task::Creative, Some(RoleHint::Creative))
        )
    });
    if let Some(f) = assigned {
        d.pick = Some(f.cand.id.to_string());
        d.reason = "role-pin";
        return d;
    }

    // 6 and 7. The best score; a loaded candidate within the margin keeps the turn.
    let mut best: Option<&Score> = None;
    let mut best_loaded: Option<&Score> = None;
    for s in &d.scores {
        if best.is_none_or(|b| s.total > b.total || (s.total == b.total && s.loaded && !b.loaded)) {
            best = Some(s);
        }
        if s.loaded && best_loaded.is_none_or(|b| s.total > b.total) {
            best_loaded = Some(s);
        }
    }
    let Some(best) = best else {
        d.source = Source::Fallback;
        return d;
    };
    let (winner, kept) = match best_loaded {
        Some(l) if !best.loaded && best.total - l.total <= policy.loaded_margin => (l, true),
        _ => (best, false),
    };
    let runner = d
        .scores
        .iter()
        .filter(|s| s.id != winner.id)
        .max_by_key(|s| s.total);
    d.reason = match (kept, runner) {
        (true, _) => "kept-loaded",
        (false, None) => "only-candidate",
        (false, Some(r)) => {
            let parts = [
                (winner.quality - r.quality, "quality"),
                (winner.prior - r.prior, "role-prior"),
                (r.latency - winner.latency, "latency"),
                (r.context - winner.context, "proven-context"),
            ];
            parts
                .iter()
                .filter(|(gain, _)| *gain > 0)
                .max_by_key(|(gain, _)| *gain)
                .map_or("first-listed", |(_, name)| name)
        }
    };
    d.pick = Some(winner.id.clone());
    d
}
