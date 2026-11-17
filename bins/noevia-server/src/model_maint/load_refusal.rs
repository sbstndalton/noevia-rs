//! Council p29-3: the load decision in the front. Core llamacpp-manager.cjs `overBudget(model)`
//! (with `sizeKnobProblem`, `footprint`, `quarantine`/`quarantineRefusal`) and
//! budget-watch-pending.cjs `pendingRefusal`, ported as Node's behaviour, not its lines.
//!
//! Today every load the front asks the engine for (calibration, auto-tune, POST /api/models/load,
//! the model-manager proxy's load guard, the Code role) is first decided by Core over loopback:
//! `POST /internal/model-maintenance/load-refusal` (core model-load-refusal.cjs, node_lease.rs
//! [`super::node_lease::NodeLeases::load_refusal`]). This module is the same decision made here,
//! over a [`LoadFacts`] host, so a front without Core can decide its own loads.
//!
//! **Off by default.** Every front load path asks [`super::Maint::load_decision`] (council p32-1);
//! with the switch [`SWITCH`] unset (anything but exactly `rust`, read once at start by [`Loads`])
//! it calls Core's route exactly as before, reads no budget and records nothing. Switched on, the
//! decision is [`decide`] here, with Core's budget figure and the quarantine the watchdog's
//! acknowledgements fill ([`Loads::acknowledged`]).
//!
//! The answer is a [`Decision`]: `Proceed` (Node's `null`), `Refused(body)` (exactly the body
//! Node's request closure answers its 409 with: `invalid_size`, `inference_budget_pending`,
//! `inference_budget_unloaded`, `autoconfig_impl`, `inference_budget`), or `Thrown` (where
//! `overBudget` itself rejects: core's route answers 503 and the front refuses the load, as
//! [`super::node_lease::LoadDecision::Unavailable`] does).
//!
//! Node's order, step by step:
//! 1. The effective options (`{...defaults, ...options}` of `presets.get(model)`; none when there
//!    are no presets or the read throws) are checked for their size knobs (`invalid_size`).
//! 2. The budget (`Number(budgetGib())`); not above zero: `Proceed`.
//! 3. The preset revision; a read that throws: `inference_budget_pending` "Preset state is unavailable.".
//! 4. The memory safety net's durable fence for this model ([`pending_refusal`]).
//! 5. The in-process quarantine ([`Quarantine`]).
//! 6. The footprint estimate ([`Footprints`], cached per model and preset revision for 60 s; an
//!    unreadable model is cached as "no estimate"); an estimator fault of kind `autoconfig_impl`
//!    refuses, any other fault or no estimate is `Proceed` (the runtime watchdog covers it).
//! 7. Unbounded prompt cache, a total that is not a finite number, or a total over the budget refuse
//!    (`inference_budget`, with the estimate).
//!
//! Named differences (each tested below):
//! - **One preset read.** Node calls `presets.get(model)` up to five times in one decision; the
//!   port reads one [`Profiled`] snapshot, so a file changing in the middle of a decision cannot
//!   mix two revisions. With an unchanged file the answers are the same.
//! - **`unloadedAt` from a string.** A fence whose `at` is a string, array or object goes through
//!   `new Date(...)`'s date parser in Node. The port does not guess: such a fence answers
//!   `inference_budget_pending` at once, before any context sidecar is consulted (council p29
//!   review F2: a stale sidecar must not release it). Where Node's parser gives a date, both refuse
//!   and only the code differs; where it gives none, Node may release on a stale sidecar and the
//!   port still refuses (fails closed). The front's journal writes `at` as a number
//!   (budget_watch/journal.rs), so its own fences never hit this.
//! - **A number past `f64` in a fence file** (`1e400`): `JSON.parse` gives `Infinity`, js-json refuses
//!   the text, so the port reads the file as damaged. A stale payload holding one is released by
//!   Node and refused (pending) by the port: fails closed.
//! - **The footprint cache time.** Node stamps an estimate with `Date.now()` after `await readModel`;
//!   the port stamps it with the decision's clock, read before the listing. An entry expires up to one
//!   listing's duration early (one extra estimate, never a stale one).
//! - **A non-integer context in the message.** `ctx.toLocaleString('en-US')` of a fraction rounds
//!   to three digits; the port writes the JS number text. Estimates give whole contexts.
//! - **A context that is not a number** when the total is finite: Node's `toLocaleString` call on
//!   `null`/`undefined` throws (the decision rejects); the port answers [`Decision::Thrown`] too.

use js_json::{wtf16, JValue};
use server_stats::compose::Read as Read2;
use std::path::Path;

/// The switch [`Loads`] reads at start (exactly `rust`); unset = Core decides every load.
pub const SWITCH: &str = "NOEVIA_RUST_LOAD_REFUSAL";

/// Whether the front decides its loads itself (the value is exactly `rust`).
pub fn selected(value: Option<&str>) -> bool {
    value == Some("rust")
}

/// Node's caps on its two in-process maps (`if (map.size > 64) map.delete(first key)`).
const MAP_CAP: usize = 64;
/// `Date.now() - hit.at < 60000`.
const FOOTPRINT_TTL_MS: f64 = 60_000.0;
/// `new Date(x)`: TimeClip's range.
const MAX_TIME_MS: f64 = 8.64e15;

const PRESET_STATE: &str = "Preset state is unavailable.";
const FENCE_UNLOADED: &str =
    "This model stays unloaded until its settings or inference budget change.";
const FENCE_PENDING: &str = "The memory safety net admission state is unavailable.";

/// One load decision.
#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    /// Node's `null`: the load may go ahead.
    Proceed,
    /// The 409 body Node's request closure answers.
    Refused(JValue),
    /// `overBudget` rejects (core's route answers 503; the front refuses the load).
    Thrown,
}

/// `presets.get(model)` as one snapshot.
#[derive(Debug, Clone, PartialEq)]
pub enum Profiled {
    /// `presets` is null (no preset file configured).
    NoPresets,
    /// `presets.get(model)` throws.
    Thrown,
    /// The profile.
    Profile(Profile),
}

/// The parts of a preset profile the decision reads.
#[derive(Debug, Clone, PartialEq)]
pub struct Profile {
    /// `profile.revision`: the sha-256 hex of the whole preset file, or `null`.
    pub revision: Option<String>,
    /// `profile.defaults` (the global section), in order.
    pub defaults: Vec<(String, String)>,
    /// `profile.options` (the model's own section), in order.
    pub options: Vec<(String, String)>,
}

impl Profile {
    /// `{ ...defaults, ...options }`: a key the options repeat keeps its place and takes the
    /// options' value; new keys follow in the options' order.
    pub fn effective(&self) -> Vec<(String, String)> {
        let mut out = self.defaults.clone();
        for (k, v) in &self.options {
            match out.iter_mut().find(|(have, _)| have == k) {
                Some(slot) => slot.1 = v.clone(),
                None => out.push((k.clone(), v.clone())),
            }
        }
        out
    }
}

/// Why the estimator gave no figure.
#[derive(Debug, Clone, PartialEq)]
pub enum EstimateFault {
    /// `err.code === 'autoconfig_impl'` (the Rust-owned estimator's fail-closed fault), with its
    /// message.
    Impl(String),
    /// Any other throw: no estimate.
    Other,
}

/// What the decision asks its host. Every method is one fact Node reads in `overBudget`.
pub trait LoadFacts {
    /// What `readModel(model)` gives (the GGUF facts and file sizes).
    type Read;
    /// `presets.get(model)`, read once per decision.
    fn profile(&mut self, model: &str) -> Profiled;
    /// `Number(inferenceBudget?.budgetGib?.())` (`NaN` when there is none).
    fn budget_gib(&mut self) -> f64;
    /// The memory safety net's fence directory (`budgetWatchDir`), if any.
    fn watch_dir(&self) -> Option<&Path>;
    /// `autoconfig.modelsPath` is set (a read-only model mount).
    fn models_mount(&self) -> bool;
    /// `readModel(model)`; `None` when it rejects or answers `{error}`.
    fn read_model(&mut self, model: &str) -> Option<Self::Read>;
    /// `estimateFootprint({meta, modelBytes, mmprojBytes, options, model})`.
    fn estimate(
        &mut self,
        read: &Self::Read,
        options: &[(String, String)],
        model: &str,
    ) -> Result<JValue, EstimateFault>;
    /// `Date.now()`.
    fn now_ms(&self) -> f64;
}

/// llamacpp-manager.cjs `quarantined` (#697): models the runtime watchdog unloaded, with the preset
/// revision and budget they ran under. Insertion order is kept as a JS `Map` keeps it (setting a
/// key that is there keeps its place); above 64 entries the oldest goes.
#[derive(Debug, Default, Clone)]
pub struct Quarantine {
    entries: Vec<(String, Held)>,
}

#[derive(Debug, Clone, PartialEq)]
struct Held {
    revision: Option<String>,
    budget_gib: f64,
    at: f64,
}

impl Quarantine {
    /// `quarantine(model, budgetGib)`; `revision` is `presets.get(model).revision`, `null` when
    /// there are no presets or the read throws.
    pub fn quarantine(&mut self, model: &str, revision: Option<String>, budget_gib: f64, now: f64) {
        let held = Held {
            revision,
            budget_gib,
            at: now,
        };
        match self.entries.iter_mut().find(|(m, _)| m == model) {
            Some(slot) => slot.1 = held,
            None => self.entries.push((model.to_owned(), held)),
        }
        if self.entries.len() > MAP_CAP {
            self.entries.remove(0);
        }
    }

    /// llamacpp-manager.cjs `acknowledgeQuarantine` after Core kept the obligation (not
    /// invalidated): an entry for this exact revision and budget keeps its time; any other (or none)
    /// is replaced by a fresh `quarantine(model, budgetGib)` (`at` = now, as Node's `Date.now()`).
    pub fn acknowledge(
        &mut self,
        model: &str,
        revision: Option<String>,
        budget_gib: f64,
        now: f64,
    ) {
        // `previous.budgetGib !== budgetGib`: a NaN budget is never the same, so it re-quarantines.
        #[allow(clippy::float_cmp)]
        let same = self
            .entries
            .iter()
            .find(|(m, _)| m == model)
            .is_some_and(|(_, h)| h.revision == revision && h.budget_gib == budget_gib);
        if !same {
            self.quarantine(model, revision, budget_gib, now);
        }
    }

    /// `quarantineRefusal(model, budgetGib)`: the refusal while the revision and budget are those
    /// it was unloaded under; a changed one forgets the entry and answers `None`.
    pub fn refusal(
        &mut self,
        model: &str,
        revision: Option<&str>,
        budget_gib: f64,
    ) -> Option<Decision> {
        let i = self.entries.iter().position(|(m, _)| m == model)?;
        let held = self.entries.get(i).map(|(_, h)| h.clone())?;
        // `q.budgetGib !== budgetGib`: NaN is never equal, so a NaN entry is always stale.
        #[allow(clippy::float_cmp)]
        let stale = held.revision.as_deref() != revision || held.budget_gib != budget_gib;
        if stale {
            self.entries.remove(i);
            return None;
        }
        let b = plain(budget_gib);
        let error = format!("{model} was unloaded by the memory safety net because measured inference memory ran more than the allowed margin over the {b} GiB budget. It stays unloaded until its settings or the budget change: lower its context or prompt cache, or raise the budget, in Settings → Models & routing.");
        // `new Date(q.at).toISOString()` (the clock's own figure, always valid in practice).
        let Some(at) = iso_of_ms(held.at) else {
            return Some(Decision::Thrown);
        };
        Some(Decision::Refused(JValue::obj([
            ("error", JValue::Str(error)),
            ("code", JValue::from("inference_budget_unloaded")),
            ("budgetGib", JValue::Num(budget_gib)),
            ("unloadedAt", JValue::Str(at)),
        ])))
    }

    /// How many models are held (tests, status).
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether nothing is held.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// llamacpp-manager.cjs `footprints`: one estimate per model, for its preset revision, for 60 s.
#[derive(Debug, Default, Clone)]
pub struct Footprints {
    entries: Vec<(String, Cached)>,
}

#[derive(Debug, Clone)]
struct Cached {
    revision: Option<String>,
    at: f64,
    value: Option<JValue>,
}

impl Footprints {
    /// The cached estimate for `model` at `revision` younger than 60 s: `Some(value)` (a value of
    /// `None` = cached "no estimate"), `None` = not cached.
    fn hit(&self, model: &str, revision: Option<&str>, now: f64) -> Option<Option<JValue>> {
        let (_, hit) = self.entries.iter().find(|(m, _)| m == model)?;
        (hit.revision.as_deref() == revision && now - hit.at < FOOTPRINT_TTL_MS)
            .then(|| hit.value.clone())
    }

    /// `footprints.set(model, …)` and the 64 cap.
    fn store(&mut self, model: &str, revision: Option<String>, at: f64, value: Option<JValue>) {
        let cached = Cached {
            revision,
            at,
            value,
        };
        match self.entries.iter_mut().find(|(m, _)| m == model) {
            Some(slot) => slot.1 = cached,
            None => self.entries.push((model.to_owned(), cached)),
        }
        if self.entries.len() > MAP_CAP {
            self.entries.remove(0);
        }
    }

    /// How many estimates are cached (tests).
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether nothing is cached.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// `footprint(model)` over a profile already read: `Ok(None)` = no estimate (no presets, no
/// mount, unreadable model), `Err` = the estimator threw (never cached). The state is taken only
/// for the cache look-up and the store, never across the listing and the estimate (noevia#2912:
/// Node awaits `readModel` too, so other decisions run meanwhile; a second decision for the same
/// model may estimate again and the last store wins, as in Node).
fn footprint<H: LoadFacts, S: StateAccess + ?Sized>(
    host: &mut H,
    state: &mut S,
    model: &str,
    profiled: &Profiled,
) -> Result<Option<JValue>, EstimateFault> {
    let profile = match profiled {
        Profiled::NoPresets => return Ok(None),
        _ if !host.models_mount() => return Ok(None),
        Profiled::Thrown => return Ok(None),
        Profiled::Profile(p) => p,
    };
    let now = host.now_ms();
    let revision = profile.revision.as_deref();
    if let Some(hit) = state.with(|s| s.footprints.hit(model, revision, now)) {
        return Ok(hit);
    }
    let value = match host.read_model(model) {
        None => None,
        Some(read) => Some(host.estimate(&read, &profile.effective(), model)?),
    };
    state.with(|s| {
        s.footprints
            .store(model, profile.revision.clone(), now, value.clone())
    });
    Ok(value)
}

/// How a decision reaches the process's [`LoadState`]: a short closure each time, so a lock is
/// never held across the router listing or the estimate. A plain `LoadState` (tests) and a
/// `Mutex` (the front; a poisoned lock keeps its caches, nothing here panics) both do.
pub trait StateAccess {
    fn with<R>(&mut self, f: impl FnOnce(&mut LoadState) -> R) -> R;
}

impl StateAccess for LoadState {
    fn with<R>(&mut self, f: impl FnOnce(&mut LoadState) -> R) -> R {
        f(self)
    }
}

impl StateAccess for &std::sync::Mutex<LoadState> {
    fn with<R>(&mut self, f: impl FnOnce(&mut LoadState) -> R) -> R {
        let mut held = self
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut held)
    }
}

/// The decision's in-process state (Node keeps both maps inside `createLlamaCppManager`).
#[derive(Debug, Default, Clone)]
pub struct LoadState {
    pub quarantine: Quarantine,
    pub footprints: Footprints,
}

/// `overBudget(model)`.
pub fn over_budget<H: LoadFacts, S: StateAccess + ?Sized>(
    host: &mut H,
    state: &mut S,
    model: &str,
) -> Decision {
    let profiled = host.profile(model);
    // noevia#1132: a context or batch size that is not a positive integer never loads.
    if let Profiled::Profile(p) = &profiled {
        if let Some(problem) = super::preset::size_knob_problem(&p.effective()) {
            return Decision::Refused(JValue::obj([
                (
                    "error",
                    JValue::Str(format!("{model} was not loaded: {problem}")),
                ),
                ("code", JValue::from("invalid_size")),
            ]));
        }
    }
    let budget_gib = host.budget_gib();
    // `!(budgetGib > 0)`: NaN, zero and below have no budget.
    if budget_gib.is_nan() || budget_gib <= 0.0 {
        return Decision::Proceed;
    }
    let live_revision = match &profiled {
        Profiled::NoPresets => None,
        Profiled::Thrown => {
            return Decision::Refused(JValue::obj([
                ("error", JValue::from(PRESET_STATE)),
                ("code", JValue::from("inference_budget_pending")),
            ]))
        }
        Profiled::Profile(p) => p.revision.clone(),
    };
    if let Some(body) = pending_refusal(
        host.watch_dir(),
        model,
        live_revision.as_deref(),
        budget_gib,
    ) {
        return Decision::Refused(body);
    }
    if let Some(held) = state.with(|s| {
        s.quarantine
            .refusal(model, live_revision.as_deref(), budget_gib)
    }) {
        return held;
    }
    let est = match footprint(host, state, model, &profiled) {
        Ok(Some(est)) => est,
        Ok(None) | Err(EstimateFault::Other) => return Decision::Proceed,
        Err(EstimateFault::Impl(message)) => {
            return Decision::Refused(JValue::obj([
                (
                    "error",
                    JValue::Str(format!("{model} was not loaded: {message}")),
                ),
                ("code", JValue::from("autoconfig_impl")),
                ("budgetGib", JValue::Num(budget_gib)),
            ]))
        }
    };
    // `if (!est) return null`: an estimate that is not an object-like truthy value.
    if !est.truthy() {
        return Decision::Proceed;
    }
    estimate_verdict(model, budget_gib, est)
}

/// Step 7: the estimate against the budget.
fn estimate_verdict(model: &str, budget_gib: f64, est: JValue) -> Decision {
    let b = plain(budget_gib);
    let refuse = |error: String, est: JValue| {
        Decision::Refused(JValue::obj([
            ("error", JValue::Str(error)),
            ("code", JValue::from("inference_budget")),
            ("budgetGib", JValue::Num(budget_gib)),
            ("estimate", est),
        ]))
    };
    if est.get("cacheRamUnbounded").truthy() {
        let error = format!("{model} has an unbounded prompt cache (cache-ram = -1), so it cannot be loaded within the {b} GiB inference memory budget. Set its prompt cache in Settings → Models & routing.");
        return refuse(error, est);
    }
    let total = est.get("totalGib").as_num().filter(|n| n.is_finite());
    let Some(total) = total else {
        let ctx = match est.get("ctx") {
            JValue::Null => "unbounded".to_owned(),
            other => match interp(other) {
                Some(t) => t,
                None => return Decision::Thrown,
            },
        };
        let error = format!("{model} was not loaded: its memory need cannot be estimated as a finite figure (context {ctx} tokens), so it cannot be checked against the {b} GiB inference memory budget. Set a whole-number context in Settings → Models & routing.");
        return refuse(error, est);
    };
    if total <= budget_gib {
        return Decision::Proceed;
    }
    // `est.ctx.toLocaleString('en-US')`: a number groups its digits; `null`/`undefined` throw.
    let ctx = match est.get("ctx") {
        JValue::Num(n) => super::calibration::grouped(*n),
        JValue::Null | JValue::Undefined => return Decision::Thrown,
        other => match interp(other) {
            Some(t) => t,
            None => return Decision::Thrown,
        },
    };
    let parts =
        ["totalGib", "modelGib", "kvGib", "cacheRamGib", "extraGib"].map(|k| interp(est.get(k)));
    let [Some(t), Some(w), Some(kv), Some(cache), Some(extra)] = parts else {
        return Decision::Thrown;
    };
    let error = format!("{model} needs about {t} GiB to load (weights {w}, context {kv} at {ctx} tokens, prompt cache {cache}, runtime {extra}), above the {b} GiB inference memory budget. Lower its context or prompt cache, use a smaller quantization, or raise the budget in Settings → Models & routing.");
    refuse(error, est)
}

/// budget-watch-pending.cjs `pendingRefusal(dir, model, revision, budgetGib)`: the body of the
/// durable fence the native memory watchdog wrote for `model`, or `None`.
pub fn pending_refusal(
    dir: Option<&Path>,
    model: &str,
    revision: Option<&str>,
    budget_gib: f64,
) -> Option<JValue> {
    let dir = dir?;
    let hash = super::ini::sha(model);
    let context = read_json(&dir.join(format!("{hash}.context")))
        .ok()
        .filter(valid_context);
    let pending = || {
        Some(JValue::obj([
            ("error", JValue::from(FENCE_PENDING)),
            ("code", JValue::from("inference_budget_pending")),
        ]))
    };
    let fence = read_json(&dir.join(format!("{hash}.json")))
        .and_then(|q| fence_body(&q, model, revision, budget_gib));
    match fence {
        Ok(None) => None,
        Ok(Some(body)) => Some(body),
        // A date the port does not parse refuses at once (see the module's named differences).
        Err(Read::Date) => pending(),
        Err(e) => {
            // A renamed damaged payload (or the context-only pre-write after a crash) still
            // fences its own hash; a stale context releases admission at once.
            if context
                .as_ref()
                .is_some_and(|c| stale(c, revision, budget_gib))
            {
                return None;
            }
            if e == Read::Missing {
                match std::fs::read_dir(dir) {
                    Ok(list) => {
                        let fenced = list.filter_map(Result::ok).any(|entry| {
                            let name = entry.file_name();
                            let name = name.to_string_lossy();
                            name == format!("{hash}.context")
                                || name.starts_with(&format!("{hash}.json.damaged-"))
                        });
                        if !fenced {
                            return None;
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
                    Err(_) => {}
                }
            }
            pending()
        }
    }
}

/// Why a fence file gave no value (`e.code === 'ENOENT'` is the one Node tells apart).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Read {
    Missing,
    Bad,
    /// A valid, current payload whose `at` the port does not parse (a string, array or object).
    Date,
}

/// `JSON.parse(fs.readFileSync(file, 'utf8'))`.
fn read_json(file: &Path) -> Result<JValue, Read> {
    let bytes = match std::fs::read(file) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(Read::Missing),
        Err(_) => return Err(Read::Bad),
    };
    // utf8 decoding replaces bad sequences; a leading BOM is kept (and JSON.parse refuses it).
    let text = String::from_utf8_lossy(&bytes);
    wtf16::parse(&text).map_err(|_| Read::Bad)
}

/// `r === null || (typeof r === 'string' && /^[a-f0-9]{64}$/.test(r))`.
fn valid_revision(r: &JValue) -> bool {
    match r {
        JValue::Null => true,
        JValue::Str(s) => {
            s.len() == 64
                && s.bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        }
        _ => false,
    }
}

/// The context sidecar's shape check.
fn valid_context(c: &JValue) -> bool {
    if !c.truthy() || c.get("revisionKnown").as_bool().is_none() {
        return false;
    }
    if !valid_revision(c.get("revision")) {
        return false;
    }
    match c.get("budgetGib") {
        JValue::Null => true,
        JValue::Num(n) => n.is_finite(),
        _ => false,
    }
}

/// `stale(q)`: the identity it was written under differs from the live one.
#[allow(clippy::float_cmp)]
fn stale(q: &JValue, revision: Option<&str>, budget_gib: f64) -> bool {
    let has_revision = match q {
        JValue::Obj(items) => items.iter().any(|(k, _)| k == "revision"),
        _ => false,
    };
    let live = revision.map_or(JValue::Null, |r| JValue::Str(r.to_owned()));
    let revision_changed = q.get("revisionKnown") != &JValue::Bool(false)
        && has_revision
        && !strict_equal(q.get("revision"), &live);
    let budget_changed = q.get("budgetGib").as_num().is_some_and(|n| n != budget_gib);
    revision_changed || budget_changed
}

/// `a === b` for the values a fence holds.
#[allow(clippy::float_cmp)]
fn strict_equal(a: &JValue, b: &JValue) -> bool {
    match (a, b) {
        (JValue::Num(x), JValue::Num(y)) => x == y,
        (JValue::Str(x), JValue::Str(y)) => x == y,
        (JValue::Bool(x), JValue::Bool(y)) => x == y,
        (JValue::Null, JValue::Null) | (JValue::Undefined, JValue::Undefined) => true,
        // Objects and arrays are equal only to themselves: two parsed values never are.
        _ => false,
    }
}

/// The payload's verdict: `Ok(Some)` = still fenced, `Ok(None)` = stale, `Err` = Node's throw.
fn fence_body(
    q: &JValue,
    model: &str,
    revision: Option<&str>,
    budget_gib: f64,
) -> Result<Option<JValue>, Read> {
    // `q.model` of null/undefined throws a TypeError (not ENOENT).
    if q.is_nullish() {
        return Err(Read::Bad);
    }
    let valid = q.get("model").as_str() == Some(model)
        && valid_revision(q.get("revision"))
        && q.get("budgetGib")
            .as_num()
            .is_some_and(|n| n.is_finite() && n > 0.0);
    if !valid {
        return Err(Read::Bad);
    }
    if stale(q, revision, budget_gib) {
        return Ok(None);
    }
    // `new Date(q.at).toISOString()` throws a RangeError for an invalid date.
    let at = match q.get("at") {
        JValue::Str(_) | JValue::Arr(_) | JValue::Obj(_) => return Err(Read::Date),
        other => date_of(other).ok_or(Read::Bad)?,
    };
    Ok(Some(JValue::obj([
        ("error", JValue::from(FENCE_UNLOADED)),
        ("code", JValue::from("inference_budget_unloaded")),
        ("budgetGib", JValue::Num(budget_gib)),
        ("unloadedAt", JValue::Str(at)),
    ])))
}

/// `new Date(v).toISOString()` for the values a parsed fence can hold, `None` where it throws (or,
/// for a string, where the port does not parse dates: see the module's named differences).
fn date_of(v: &JValue) -> Option<String> {
    match v {
        JValue::Num(n) => iso_of_ms(*n),
        JValue::Null => iso_of_ms(0.0),
        JValue::Bool(b) => iso_of_ms(if *b { 1.0 } else { 0.0 }),
        // undefined -> NaN; a string -> the date parser (not ported); an object/array -> its
        // primitive text through the parser (not ported).
        _ => None,
    }
}

/// `new Date(ms).toISOString()`: TimeClip, then `YYYY-MM-DDTHH:mm:ss.sssZ` (years outside
/// 0..=9999 as a sign and six digits).
pub fn iso_of_ms(ms: f64) -> Option<String> {
    if !ms.is_finite() || ms.abs() > MAX_TIME_MS {
        return None;
    }
    let t = ms.trunc() as i64;
    let day = t.div_euclid(86_400_000);
    let in_day = t.rem_euclid(86_400_000);
    let (y, m, d) = civil_from_days(day);
    let (h, min, s, milli) = (
        in_day / 3_600_000,
        in_day / 60_000 % 60,
        in_day / 1000 % 60,
        in_day % 1000,
    );
    let year = if (0..=9999).contains(&y) {
        format!("{y:04}")
    } else if y < 0 {
        format!("-{:06}", -y)
    } else {
        format!("+{y:06}")
    };
    Some(format!(
        "{year}-{m:02}-{d:02}T{h:02}:{min:02}:{s:02}.{milli:03}Z"
    ))
}

/// Days since 1970-01-01 to a proleptic Gregorian (year, month, day) (H. Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// `String(n)` for a number.
fn plain(n: f64) -> String {
    super::calibration::plain(n)
}

/// `${value}` in a template literal; `None` where String() throws.
fn interp(v: &JValue) -> Option<String> {
    match v {
        JValue::Num(n) => Some(plain(*n)),
        other => js_json::to_js_string(other).ok(),
    }
}

// ---- The front's host ----

/// The router's listing, as `readModel` reads it (the bytes the engine answered).
fn listing_of(reply: Result<super::router::RawReply, super::router::Fault>) -> Read2 {
    match reply {
        Ok(r) => match r.bytes {
            Some(bytes) => Read2::Done {
                ok: r.ok,
                body: server_stats::js::body_of(&bytes),
            },
            None => Read2::Done {
                ok: false,
                body: prompt_framing::json::Value::Null,
            },
        },
        Err(_) => Read2::Rejected,
    }
}

/// [`LoadFacts`] over what the front has: its own preset file (`LLAMACPP_PRESET_PATH`, read once
/// per decision), the fence directory its memory watchdog writes (`<UI_DATA_DIR>/budget-watch-
/// <suffix>`, core index.cjs `budgetWatchDir`), the router's listing (asked for only when an
/// estimate is needed, as `readModel` does) and crates/llamacpp-autoconfig's strict estimate
/// (operation 3, `estimateFootprint`). Runs on a blocking thread: the listing is awaited with the
/// runtime's handle.
pub struct FrontFacts<L: FnMut() -> Read2> {
    sizing: std::sync::Arc<crate::model_sizing::Sizing>,
    presets: Option<Result<crate::model_sizing::Presets, crate::model_sizing::Thrown>>,
    budget_gib: f64,
    dir: Option<std::path::PathBuf>,
    listing: L,
    now: f64,
}

impl<L: FnMut() -> Read2> FrontFacts<L> {
    /// The facts for one decision. `presets` is the file read now (`None`: no preset path).
    pub fn new(
        sizing: std::sync::Arc<crate::model_sizing::Sizing>,
        budget_gib: f64,
        dir: Option<std::path::PathBuf>,
        listing: L,
        now: f64,
    ) -> Self {
        let presets = sizing.presets_path().map(crate::model_sizing::read_presets);
        FrontFacts {
            sizing,
            presets,
            budget_gib,
            dir,
            listing,
            now,
        }
    }
}

fn owned(opts: &[(&'static str, String)]) -> Vec<(String, String)> {
    opts.iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect()
}

impl<L: FnMut() -> Read2> LoadFacts for FrontFacts<L> {
    /// `"meta":…,"modelBytes":…,"mmprojBytes":…`, the estimate's leading members.
    type Read = String;
    fn profile(&mut self, model: &str) -> Profiled {
        match &self.presets {
            None => Profiled::NoPresets,
            Some(Err(_)) => Profiled::Thrown,
            Some(Ok(p)) => Profiled::Profile(Profile {
                revision: Some(p.revision.clone()),
                defaults: p.span("*").map(|(_, _, o)| owned(o)).unwrap_or_default(),
                options: p.span(model).map(|(_, _, o)| owned(o)).unwrap_or_default(),
            }),
        }
    }
    fn budget_gib(&mut self) -> f64 {
        self.budget_gib
    }
    fn watch_dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }
    fn models_mount(&self) -> bool {
        self.sizing.has_models_mount()
    }
    fn read_model(&mut self, model: &str) -> Option<String> {
        let listing = (self.listing)();
        self.sizing.read_facts(model, &listing)
    }
    fn estimate(
        &mut self,
        read: &String,
        options: &[(String, String)],
        model: &str,
    ) -> Result<JValue, EstimateFault> {
        let opts = JValue::Obj(
            options
                .iter()
                .map(|(k, v)| (k.clone(), JValue::Str(v.clone())))
                .collect(),
        );
        let (Some(opts), Some(name)) = (
            wtf16::stringify(&opts),
            wtf16::stringify(&JValue::from(model)),
        ) else {
            return Err(EstimateFault::Other);
        };
        let args = format!("{{{read},\"options\":{opts},\"model\":{name}}}");
        crate::model_sizing::strict(3, &args)
            .and_then(|t| wtf16::parse(&t).ok())
            .ok_or_else(|| EstimateFault::Impl(super::preset::impl_error("load footprint")))
    }
    fn now_ms(&self) -> f64 {
        self.now
    }
}

/// The front's own load decision (what `NOEVIA_RUST_LOAD_REFUSAL=rust` will answer in place of
/// [`super::node_lease::NodeLeases::load_refusal`]). `budget_gib` is the inference budget the
/// caller read; `None` (it could not be read) refuses, as the preset save does with no budget:
/// a named difference (Core always has one). `state` is the process's quarantine and footprint
/// cache. A decision that throws is `Unavailable`, as core's route answers 503.
/// `hold` is the caller's maintenance hold token, sent with the router listing as Node's request
/// closure sends its hold headers (council p29 review F3); `None` for an unheld caller.
pub async fn decide(
    maint: &super::Maint,
    state: std::sync::Arc<std::sync::Mutex<LoadState>>,
    model: &str,
    budget_gib: Option<f64>,
    hold: Option<&str>,
) -> super::node_lease::LoadDecision {
    use super::node_lease::LoadDecision;
    let Some(budget_gib) = budget_gib else {
        return LoadDecision::Unavailable;
    };
    let sizing = std::sync::Arc::clone(&maint.sizing);
    let dir = maint
        .data_dir
        .as_ref()
        .map(|d| d.join(format!("budget-watch-{}", maint.suffix)));
    let router = maint.router.clone();
    let rt = tokio::runtime::Handle::current();
    let model = model.to_owned();
    let hold = hold.map(str::to_owned);
    let decided = tokio::task::spawn_blocking(move || {
        let listing = move || match &router {
            Some(r) => listing_of(rt.block_on(r.models_raw(hold.as_deref()))),
            None => Read2::Rejected,
        };
        let mut facts = FrontFacts::new(sizing, budget_gib, dir, listing, now_ms());
        // noevia#2912: the lock is taken per look-up, never across the listing.
        over_budget(&mut facts, &mut &*state, &model)
    })
    .await;
    match decided {
        Ok(Decision::Proceed) => LoadDecision::Proceed,
        Ok(Decision::Refused(body)) => wtf16::stringify(&body)
            .and_then(|t| serde_json::from_str(&t).ok())
            .map_or(LoadDecision::Unavailable, LoadDecision::Refused),
        Ok(Decision::Thrown) | Err(_) => LoadDecision::Unavailable,
    }
}

/// The front's load decisions (council p32-1, the wiring step of noevia#2908/#2912): which side
/// decides, read once at start from [`SWITCH`]; the process's [`LoadState`]; and where the budget
/// is read. Unset (today), every load is decided by Core over loopback exactly as before and this
/// holds no bridge and records nothing.
///
/// With `NOEVIA_RUST_LOAD_REFUSAL=rust` the decision is [`decide`], here; the budget is still Core's
/// figure (`/internal/model-manager/budget-watch-facts` `want: budget`, the watchdog's own source),
/// until a native budget source replaces it (council p24-4). Named difference: Core unreachable for
/// the budget refuses the load as unchecked (503), as Core unreachable for the whole decision does
/// today; Node in-process always has its budget.
///
/// The quarantine is filled where Node's is: when the memory watchdog's unload obligation is
/// acknowledged (core `acknowledgeQuarantine`, budget_watch.rs `NativeIo::acknowledge`), Core
/// having kept it (not invalidated). The durable fence (`pending_refusal`) is read first in any
/// case, so a restart that forgets the in-memory entry still refuses.
pub struct Loads {
    rust: bool,
    state: std::sync::Arc<std::sync::Mutex<LoadState>>,
    budget: Option<super::budget_watch::NodeBridge>,
}

impl std::fmt::Debug for Loads {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Loads")
            .field("rust", &self.rust)
            .field("budget", &self.budget)
            .finish_non_exhaustive()
    }
}

impl Loads {
    /// The switch and, only when it is on, the budget bridge (the same loopback and per-start
    /// secret as the watchdog's).
    pub fn from_lookup(get: &impl Fn(&str) -> Option<String>) -> Result<Loads, String> {
        let rust = selected(get(SWITCH).as_deref());
        let budget = if rust {
            Some(super::budget_watch::NodeBridge::new(
                get("NOEVIA_LEGACY_UPSTREAM")
                    .filter(|v| !v.is_empty())
                    .as_deref(),
                get("NOEVIA_PROJECT_STORE_TOKEN").as_deref(),
            )?)
        } else {
            None
        };
        Ok(Loads {
            rust,
            state: std::sync::Arc::default(),
            budget,
        })
    }

    /// Whether this front decides its own loads.
    pub fn rust(&self) -> bool {
        self.rust
    }

    /// The watchdog's unload obligation for `model` was kept by Core: hold it here too (only when
    /// this front decides; unset, nothing is recorded).
    pub fn acknowledged(&self, model: &str, revision: Option<String>, budget_gib: f64) {
        if !self.rust {
            return;
        }
        let now = now_ms();
        let mut state: &std::sync::Mutex<LoadState> = &self.state;
        state.with(|s| s.quarantine.acknowledge(model, revision, budget_gib, now));
    }

    /// The process's state (tests, status).
    pub fn state(&self) -> &std::sync::Mutex<LoadState> {
        &self.state
    }
}

impl super::Maint {
    /// The decision every front load path asks for before it loads `model` (calibration, auto-tune,
    /// POST /api/models/load, the model-manager proxy's guard, the Code role): Core's
    /// ([`super::node_lease::NodeLeases::load_refusal`]) unless [`Loads::rust`], then [`decide`]
    /// with Core's budget. `hold` is the caller's gate hold token, sent with the router listing.
    pub async fn load_decision(
        &self,
        model: &str,
        hold: Option<&str>,
    ) -> super::node_lease::LoadDecision {
        if !self.loads.rust {
            return self.node.load_refusal(model).await;
        }
        let budget = match &self.loads.budget {
            Some(bridge) => bridge.budget().await,
            None => None,
        };
        decide(
            self,
            std::sync::Arc::clone(&self.loads.state),
            model,
            budget,
            hold,
        )
        .await
    }
}

/// `Date.now()`.
fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_millis() as f64)
}

#[cfg(test)]
#[path = "load_refusal_tests.rs"]
mod tests;
