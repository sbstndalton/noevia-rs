//! A model hub card's recommended settings, parsed from the repo's files (noevia#3068 part 1).
//!
//! When a model is downloaded, Noevia reads what its makers recommend: sampling per mode
//! (default, thinking, non-thinking and named task modes such as "general" or "math"), how the
//! chat template switches thinking, the native and extended context, whether the checkpoint
//! carries an MTP / next-n head, and the engine flags a quant repo's notes give. This crate is
//! the pure part of that: bytes in, typed [`CardSettings`] out. It does no network or file IO;
//! the fetch at a pinned revision lives in the server (`model_maint/evidence_live.rs`).
//!
//! Sources, each optional ([`Inputs`]): the card README (YAML front matter + body),
//! `generation_config.json`, `config.json`, `tokenizer_config.json`, a `chat_template.jinja`, and
//! the quant repo's README. Each is size-capped *before* it is parsed ([`MAX_CARD_BYTES`],
//! [`MAX_JSON_BYTES`], [`MAX_TEMPLATE_BYTES`]); an oversized, non-UTF-8 or unpinned source is
//! skipped with a [`SkipReason`] and the others are still read.
//!
//! Every value carries [`Provenance`] (source file, revision, key or line) and a [`Confidence`]:
//! a structured key (JSON file, chat template) beats YAML front matter, which beats a pattern in
//! body text. When two sources disagree the higher confidence wins (on a tie, the first source
//! read) and the loser is recorded in [`CardSettings::conflicts`].
//!
//! Body text is read with fixed tables of regular expressions (`temperature=0.6`,
//! `top_p: 0.95`, `Top-p / top-k | 0.95 / 20`, "Thinking mode for general tasks: …"); nothing
//! here calls a model, and the chat template is scanned as text, never executed.
//!
//! Every field fails closed on its own: a NaN, infinite, negative, out-of-range, non-integer or
//! wrongly typed value is dropped and listed in [`CardSettings::rejected`] (by key and reason, not
//! by text), and the rest of the card is still used. Errors and records never carry card text:
//! keys are this crate's own names, values are re-formatted numbers or fixed enum names.
//!
//! Two lessons from the model ladder are built in:
//! 1. `top_k`, `min_p` and the repeat penalty are silently dropped by OpenAI-style client SDKs,
//!    which send only temperature, top_p, the presence/frequency penalties, seed and max tokens.
//!    [`Recommended::native_request_fields`] names them by the request-body keys the engine itself
//!    reads (`top_k`, `min_p`, `repeat_penalty`), and [`Recommended::server_flags`] gives the same
//!    values as engine server flags. Callers must use one of those, never the SDK's own fields,
//!    and check the engine's request log for each applied value.
//! 2. A card's settings (thinking on, temperature near 1.0, long output) are not greedy test
//!    settings, and a too-low output cap made a thinking model look worse.
//!    [`Recommended::max_output_tokens`] is the card's stated budget; example snippets such as
//!    `max_new_tokens=2048` in a quick start are deliberately not read as a recommendation.

mod body;
mod flags;
mod frontmatter;
mod structured;
mod template;

use serde::Serialize;
use std::collections::BTreeMap;

/// Card READMEs (base and quant repos) larger than this are skipped.
pub const MAX_CARD_BYTES: usize = 512 * 1024;
/// `generation_config.json`, `config.json` and `tokenizer_config.json` larger than this are skipped.
pub const MAX_JSON_BYTES: usize = 256 * 1024;
/// A chat template (its own file, or the string inside `tokenizer_config.json`) larger than this is skipped.
pub const MAX_TEMPLATE_BYTES: usize = 128 * 1024;
/// The most entries kept in each of the record lists ([`CardSettings::conflicts`], `rejected`,
/// `skipped`, `engine_flags`) and the most modes; further entries set [`CardSettings::truncated`].
pub const MAX_RECORDS: usize = 64;

/// Which file a value came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SourceKind {
    Readme,
    GenerationConfig,
    Config,
    TokenizerConfig,
    ChatTemplate,
    QuantReadme,
}

impl SourceKind {
    /// The file name the source is read from in a hub repo.
    pub fn file_name(self) -> &'static str {
        match self {
            Self::Readme | Self::QuantReadme => "README.md",
            Self::GenerationConfig => "generation_config.json",
            Self::Config => "config.json",
            Self::TokenizerConfig => "tokenizer_config.json",
            Self::ChatTemplate => "chat_template.jinja",
        }
    }

    /// The size cap checked before the source is parsed.
    pub fn cap(self) -> usize {
        match self {
            Self::Readme | Self::QuantReadme => MAX_CARD_BYTES,
            Self::GenerationConfig | Self::Config | Self::TokenizerConfig => MAX_JSON_BYTES,
            Self::ChatTemplate => MAX_TEMPLATE_BYTES,
        }
    }
}

/// One source file's bytes and the repo revision they were fetched at.
#[derive(Clone, Copy, Debug)]
pub struct Source<'a> {
    pub bytes: &'a [u8],
    /// The full 40-hex commit the bytes were fetched at. Anything else (a branch name such as
    /// `main`, a short hash) is refused: a moving ref cannot be cited as provenance.
    pub revision: &'a str,
}

/// The files read. Each is optional.
#[derive(Clone, Copy, Debug, Default)]
pub struct Inputs<'a> {
    pub readme: Option<Source<'a>>,
    pub generation_config: Option<Source<'a>>,
    pub config: Option<Source<'a>>,
    pub tokenizer_config: Option<Source<'a>>,
    pub chat_template: Option<Source<'a>>,
    pub quant_readme: Option<Source<'a>>,
}

/// How much a value is trusted. Ordered: a later variant beats an earlier one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Confidence {
    /// A pattern rule matched card body text.
    BodyPattern,
    /// A key in the README's YAML front matter.
    FrontMatter,
    /// A key in a JSON file, or the chat template's own text.
    StructuredKey,
}

/// Where in the source a value was found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Locator {
    /// A key path made of this crate's own names (`text_config.max_position_embeddings`).
    Key(String),
    /// A 1-based line in a text source.
    Line(u32),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Provenance {
    pub source: SourceKind,
    pub revision: String,
    pub locator: Locator,
}

/// A value with where it came from and how much it is trusted.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Field<T> {
    pub value: T,
    pub provenance: Provenance,
    pub confidence: Confidence,
}

/// Whether a mode's settings are for thinking on, off, or either.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reasoning {
    Any,
    Thinking,
    NonThinking,
}

/// A named task mode a card gives its own settings for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Task {
    General,
    Coding,
    Math,
    Reasoning,
}

impl Task {
    pub fn name(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Coding => "coding",
            Self::Math => "math",
            Self::Reasoning => "reasoning",
        }
    }
}

/// A settings mode: thinking state plus optional task. `Mode::DEFAULT` is the card's plain set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct Mode {
    pub reasoning: Reasoning,
    pub task: Option<Task>,
}

impl Mode {
    pub const DEFAULT: Mode = Mode {
        reasoning: Reasoning::Any,
        task: None,
    };

    pub const fn new(reasoning: Reasoning, task: Option<Task>) -> Self {
        Self { reasoning, task }
    }

    /// `default`, `thinking`, `non-thinking`, `general`, `thinking/coding`, …
    pub fn name(&self) -> String {
        let r = match self.reasoning {
            Reasoning::Any => None,
            Reasoning::Thinking => Some("thinking"),
            Reasoning::NonThinking => Some("non-thinking"),
        };
        match (r, self.task) {
            (None, None) => "default".into(),
            (Some(r), None) => r.into(),
            (None, Some(t)) => t.name().into(),
            (Some(r), Some(t)) => format!("{r}/{}", t.name()),
        }
    }
}

/// One sampling or output setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Knob {
    Temperature,
    TopP,
    TopK,
    MinP,
    PresencePenalty,
    RepetitionPenalty,
    MaxOutputTokens,
}

impl Knob {
    pub const ALL: [Knob; 7] = [
        Knob::Temperature,
        Knob::TopP,
        Knob::TopK,
        Knob::MinP,
        Knob::PresencePenalty,
        Knob::RepetitionPenalty,
        Knob::MaxOutputTokens,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Temperature => "temperature",
            Self::TopP => "top_p",
            Self::TopK => "top_k",
            Self::MinP => "min_p",
            Self::PresencePenalty => "presence_penalty",
            Self::RepetitionPenalty => "repetition_penalty",
            Self::MaxOutputTokens => "max_output_tokens",
        }
    }

    /// The accepted range of each knob (the ranges `normalize_generation_config` uses, plus the
    /// penalties and output cap). Anything else is rejected, never clamped.
    pub fn check(self, v: f64) -> Result<f64, RejectReason> {
        if !v.is_finite() {
            return Err(RejectReason::NotFinite);
        }
        let integer = matches!(self, Self::TopK | Self::MaxOutputTokens);
        if integer && v.fract() != 0.0 {
            return Err(RejectReason::NotInteger);
        }
        let ok = match self {
            Self::Temperature => (0.0..=2.0).contains(&v),
            Self::TopP => v > 0.0 && v <= 1.0,
            Self::TopK => (0.0..=100_000.0).contains(&v),
            Self::MinP => (0.0..=1.0).contains(&v),
            Self::PresencePenalty => (0.0..=2.0).contains(&v),
            Self::RepetitionPenalty => v > 0.0 && v <= 3.0,
            Self::MaxOutputTokens => (1.0..=1_048_576.0).contains(&v),
        };
        if ok {
            Ok(v)
        } else {
            Err(RejectReason::OutOfRange)
        }
    }
}

/// One mode's settings.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ModeSettings {
    pub values: BTreeMap<Knob, Field<f64>>,
}

impl ModeSettings {
    pub fn get(&self, knob: Knob) -> Option<f64> {
        self.values.get(&knob).map(|f| f.value)
    }
}

/// How the chat template switches thinking.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThinkingToggle {
    /// The template reads the `enable_thinking` kwarg (engine: `chat_template_kwargs`).
    EnableThinkingKwarg,
    /// A tag at the start of the system prompt switches it on; no kwarg.
    SystemTag,
    /// The generation prompt always opens a thinking block: there is no switch.
    AlwaysOn,
    /// The template has no thinking at all.
    None,
}

/// Whether thinking is on when nothing asks for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThinkingDefault {
    On,
    Off,
    Always,
}

/// Template kwargs this crate recognises (allowlisted names only).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TemplateKwarg {
    EnableThinking,
    ReasoningEffort,
    PreserveThinking,
    MediumEffort,
    ThinkingBudget,
}

/// The rope scaling `config.json` declares.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RopeKind {
    Yarn,
    Linear,
    Dynamic,
    Longrope,
    Llama3,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct RopeScaling {
    pub kind: RopeKind,
    pub factor: f64,
    pub original_context: Option<u64>,
}

/// An engine flag a card or quant README recommends, kept as data. `name` is the canonical long
/// name from the allowlist; `value` is re-formatted by this crate (a number or a fixed choice).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EngineFlag {
    pub name: &'static str,
    pub value: Option<String>,
}

/// Two sources disagreed; `kept` won and `dropped` lost.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Conflict {
    /// `mode/knob` (`thinking/top_k`) or a field name (`native_context`).
    pub what: String,
    pub kept: Provenance,
    pub kept_value: String,
    pub dropped: Provenance,
    pub dropped_value: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RejectReason {
    NotFinite,
    NotInteger,
    OutOfRange,
    WrongType,
    MissingValue,
}

/// A value that was present but refused. `field` is this crate's own name for it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Rejection {
    pub field: String,
    pub provenance: Provenance,
    pub reason: RejectReason,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SkipReason {
    /// Larger than the source's cap; not parsed.
    TooLarge,
    NotUtf8,
    /// The revision is not a full 40-hex commit.
    UnpinnedRevision,
    InvalidJson,
    NotAnObject,
    /// `do_sample` false or beam search: the sampling keys do not describe sampling.
    NotSampling,
    /// The README's front matter nests deeper than the reader allows; the body is still read.
    FrontMatterTooDeep,
    /// The README's front matter has no closing `---`; the body is still read.
    FrontMatterUnterminated,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Skip {
    pub source: SourceKind,
    pub reason: SkipReason,
}

/// Everything read from a card.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct CardSettings {
    /// Serialized keyed by [`Mode::name`] (`thinking/general`).
    #[serde(serialize_with = "modes_by_name")]
    pub modes: BTreeMap<Mode, ModeSettings>,
    pub thinking_toggle: Option<Field<ThinkingToggle>>,
    pub thinking_default: Option<Field<ThinkingDefault>>,
    pub template_kwargs: Vec<Field<TemplateKwarg>>,
    /// The context the model was trained for (`original_max_position_embeddings` under rope
    /// scaling, else `max_position_embeddings`).
    pub native_context: Option<Field<u64>>,
    /// The largest context the config declares (native × rope factor when scaled).
    pub max_context: Option<Field<u64>>,
    pub rope_scaling: Option<Field<RopeScaling>>,
    /// MTP / next-n prediction layers in the checkpoint (0: the key is there, no head).
    pub mtp_layers: Option<Field<u64>>,
    pub engine_flags: Vec<Field<EngineFlag>>,
    pub conflicts: Vec<Conflict>,
    pub rejected: Vec<Rejection>,
    pub skipped: Vec<Skip>,
    /// A record list or the mode map hit [`MAX_RECORDS`].
    pub truncated: bool,
}

fn modes_by_name<S: serde::Serializer>(
    modes: &BTreeMap<Mode, ModeSettings>,
    ser: S,
) -> Result<S::Ok, S::Error> {
    ser.collect_map(modes.iter().map(|(m, v)| (m.name(), v)))
}

/// A value that can be shown in a conflict record (typed, never card text).
pub(crate) trait Describe {
    fn describe(&self) -> String;
}

impl Describe for f64 {
    fn describe(&self) -> String {
        format!("{self}")
    }
}
impl Describe for u64 {
    fn describe(&self) -> String {
        format!("{self}")
    }
}
impl Describe for ThinkingToggle {
    fn describe(&self) -> String {
        format!("{self:?}")
    }
}
impl Describe for ThinkingDefault {
    fn describe(&self) -> String {
        format!("{self:?}")
    }
}
impl Describe for RopeScaling {
    fn describe(&self) -> String {
        format!("{:?} x{}", self.kind, self.factor)
    }
}
impl Describe for EngineFlag {
    fn describe(&self) -> String {
        match &self.value {
            Some(v) => format!("{} {v}", self.name),
            None => self.name.to_string(),
        }
    }
}

impl CardSettings {
    pub(crate) fn push_conflict(&mut self, c: Conflict) {
        if self.conflicts.len() < MAX_RECORDS {
            self.conflicts.push(c);
        } else {
            self.truncated = true;
        }
    }

    pub(crate) fn reject(&mut self, field: &str, provenance: Provenance, reason: RejectReason) {
        if self.rejected.len() < MAX_RECORDS {
            self.rejected.push(Rejection {
                field: field.to_string(),
                provenance,
                reason,
            });
        } else {
            self.truncated = true;
        }
    }

    pub(crate) fn skip(&mut self, source: SourceKind, reason: SkipReason) {
        if self.skipped.len() < MAX_RECORDS {
            self.skipped.push(Skip { source, reason });
        } else {
            self.truncated = true;
        }
    }

    /// Offer a value for one slot: keep the better-trusted one, record a disagreement.
    pub(crate) fn offer<T: PartialEq + Describe + Clone>(
        conflicts: &mut Vec<Conflict>,
        truncated: &mut bool,
        slot: &mut Option<Field<T>>,
        new: Field<T>,
        what: &str,
    ) {
        let Some(old) = slot.as_ref() else {
            *slot = Some(new);
            return;
        };
        if old.value == new.value {
            if new.confidence > old.confidence {
                *slot = Some(new);
            }
            return;
        }
        let (kept, dropped, replace) = if new.confidence > old.confidence {
            (&new, old, true)
        } else {
            (old, &new, false)
        };
        let c = Conflict {
            what: what.to_string(),
            kept: kept.provenance.clone(),
            kept_value: kept.value.describe(),
            dropped: dropped.provenance.clone(),
            dropped_value: dropped.value.describe(),
        };
        if conflicts.len() < MAX_RECORDS {
            conflicts.push(c);
        } else {
            *truncated = true;
        }
        if replace {
            *slot = Some(new);
        }
    }

    /// Offer a checked knob value for a mode.
    pub(crate) fn offer_knob(
        &mut self,
        mode: Mode,
        knob: Knob,
        raw: f64,
        prov: Provenance,
        confidence: Confidence,
    ) {
        let value = match knob.check(raw) {
            Ok(v) => v,
            Err(reason) => {
                self.reject(&format!("{}/{}", mode.name(), knob.name()), prov, reason);
                return;
            }
        };
        if !self.modes.contains_key(&mode) && self.modes.len() >= MAX_RECORDS {
            self.truncated = true;
            return;
        }
        let what = format!("{}/{}", mode.name(), knob.name());
        let settings = self.modes.entry(mode).or_default();
        let mut slot = settings.values.remove(&knob);
        Self::offer(
            &mut self.conflicts,
            &mut self.truncated,
            &mut slot,
            Field {
                value,
                provenance: prov,
                confidence,
            },
            &what,
        );
        if let Some(f) = slot {
            settings.values.insert(knob, f);
        }
    }

    pub(crate) fn offer_field<T: PartialEq + Describe + Clone>(
        &mut self,
        pick: fn(&mut CardSettings) -> &mut Option<Field<T>>,
        new: Field<T>,
        what: &str,
    ) {
        let mut slot = pick(self).take();
        Self::offer(
            &mut self.conflicts,
            &mut self.truncated,
            &mut slot,
            new,
            what,
        );
        *pick(self) = slot;
    }

    pub(crate) fn add_kwarg(&mut self, f: Field<TemplateKwarg>) {
        if self.template_kwargs.iter().any(|k| k.value == f.value) {
            return;
        }
        if self.template_kwargs.len() < MAX_RECORDS {
            self.template_kwargs.push(f);
        } else {
            self.truncated = true;
        }
    }

    pub(crate) fn add_flag(&mut self, f: Field<EngineFlag>) {
        // One value per flag name: the first (better-trusted sources are read first) is kept.
        if let Some(old) = self
            .engine_flags
            .iter()
            .find(|o| o.value.name == f.value.name)
        {
            if old.value != f.value {
                let c = Conflict {
                    what: format!("engine_flag {}", f.value.name),
                    kept: old.provenance.clone(),
                    kept_value: old.value.describe(),
                    dropped: f.provenance.clone(),
                    dropped_value: f.value.describe(),
                };
                self.push_conflict(c);
            }
            return;
        }
        if self.engine_flags.len() < MAX_RECORDS {
            self.engine_flags.push(f);
        } else {
            self.truncated = true;
        }
    }

    /// A mode's settings with the less specific modes filled in underneath:
    /// `(r, t)` over `(any, t)` over `(r, none)` over the default.
    pub fn resolved(&self, mode: Mode) -> BTreeMap<Knob, f64> {
        let chain = [
            mode,
            Mode::new(Reasoning::Any, mode.task),
            Mode::new(mode.reasoning, None),
            Mode::DEFAULT,
        ];
        let mut out = BTreeMap::new();
        for m in chain {
            if let Some(s) = self.modes.get(&m) {
                for (k, f) in &s.values {
                    out.entry(*k).or_insert(f.value);
                }
            }
        }
        out
    }

    /// Whether the template (or, failing that, the card text) lets the model think.
    pub fn can_think(&self) -> bool {
        match self.thinking_toggle.as_ref().map(|f| f.value) {
            Some(ThinkingToggle::None) => false,
            Some(_) => true,
            None => self
                .thinking_default
                .as_ref()
                .is_some_and(|f| f.value != ThinkingDefault::Off),
        }
    }

    /// The card's primary quality set, as a scripted rule (no judgement): thinking on wherever
    /// the model can think, the card's "general" set over its plain one, and the engine's
    /// no-filter values for what the card leaves out (top_p 1, top_k 0, min_p 0; 0 also turns off
    /// the engine's own default min_p of 0.05). The penalties are only set when the card gives them.
    pub fn recommended(&self) -> Recommended {
        let think = self.can_think();
        let r = if think {
            Reasoning::Thinking
        } else {
            Reasoning::NonThinking
        };
        let candidates = [
            Mode::new(r, Some(Task::General)),
            Mode::new(r, None),
            Mode::new(Reasoning::Any, Some(Task::General)),
            Mode::DEFAULT,
        ];
        let mode = candidates
            .into_iter()
            .find(|m| self.modes.contains_key(m))
            .unwrap_or(Mode::DEFAULT);
        let v = self.resolved(mode);
        let get = |k: Knob| v.get(&k).copied();
        Recommended {
            mode,
            reasoning: think,
            temperature: get(Knob::Temperature),
            top_p: get(Knob::TopP).unwrap_or(1.0),
            top_k: get(Knob::TopK).unwrap_or(0.0) as u64,
            min_p: get(Knob::MinP).unwrap_or(0.0),
            presence_penalty: get(Knob::PresencePenalty),
            repeat_penalty: get(Knob::RepetitionPenalty),
            max_output_tokens: get(Knob::MaxOutputTokens).map(|n| n as u64),
        }
    }
}

/// The settings a quality step runs a model with, from [`CardSettings::recommended`].
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Recommended {
    /// The card mode the values came from.
    pub mode: Mode,
    /// Run with thinking on.
    pub reasoning: bool,
    pub temperature: Option<f64>,
    pub top_p: f64,
    pub top_k: u64,
    pub min_p: f64,
    pub presence_penalty: Option<f64>,
    pub repeat_penalty: Option<f64>,
    /// The card's output budget. Quality steps use this, not a small default.
    pub max_output_tokens: Option<u64>,
}

impl Recommended {
    /// The values under the request-body keys the engine itself reads (llama.cpp server:
    /// `top_k`, `min_p`, `repeat_penalty`, `n_predict`). Send these in the raw request body;
    /// OpenAI-style client SDKs drop `top_k`, `min_p` and the repeat penalty without an error.
    pub fn native_request_fields(&self) -> Vec<(&'static str, f64)> {
        let mut out = Vec::new();
        if let Some(t) = self.temperature {
            out.push(("temperature", t));
        }
        out.push(("top_p", self.top_p));
        out.push(("top_k", self.top_k as f64));
        out.push(("min_p", self.min_p));
        if let Some(p) = self.presence_penalty {
            out.push(("presence_penalty", p));
        }
        if let Some(r) = self.repeat_penalty {
            out.push(("repeat_penalty", r));
        }
        if let Some(n) = self.max_output_tokens {
            out.push(("n_predict", n as f64));
        }
        out
    }

    /// The same values as engine server flags (the server's defaults for every request), for
    /// clients that cannot set the native body keys.
    pub fn server_flags(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut push = |name: &str, v: String| {
            out.push(name.to_string());
            out.push(v);
        };
        if let Some(t) = self.temperature {
            push("--temp", format!("{t}"));
        }
        push("--top-p", format!("{}", self.top_p));
        push("--top-k", format!("{}", self.top_k));
        push("--min-p", format!("{}", self.min_p));
        if let Some(p) = self.presence_penalty {
            push("--presence-penalty", format!("{p}"));
        }
        if let Some(r) = self.repeat_penalty {
            push("--repeat-penalty", format!("{r}"));
        }
        out
    }
}

/// A full, immutable commit (the server's pinned-revision rule).
pub fn is_pinned_revision(rev: &str) -> bool {
    rev.len() == 40 && rev.bytes().all(|c| c.is_ascii_hexdigit())
}

/// Check a source's revision, size and encoding before anything parses it.
fn admit<'a>(out: &mut CardSettings, kind: SourceKind, src: Source<'a>) -> Option<&'a str> {
    if !is_pinned_revision(src.revision) {
        out.skip(kind, SkipReason::UnpinnedRevision);
        return None;
    }
    if src.bytes.len() > kind.cap() {
        out.skip(kind, SkipReason::TooLarge);
        return None;
    }
    match std::str::from_utf8(src.bytes) {
        Ok(s) => Some(s),
        Err(_) => {
            out.skip(kind, SkipReason::NotUtf8);
            None
        }
    }
}

pub(crate) fn prov(kind: SourceKind, revision: &str, locator: Locator) -> Provenance {
    Provenance {
        source: kind,
        revision: revision.to_ascii_lowercase(),
        locator,
    }
}

/// Parse every given source. Structured files are read first, then the README's front matter,
/// then body text, so on equal confidence the better-founded value is the one kept.
pub fn parse(inputs: &Inputs<'_>) -> CardSettings {
    let mut out = CardSettings::default();
    if let Some(src) = inputs.generation_config {
        if let Some(text) = admit(&mut out, SourceKind::GenerationConfig, src) {
            structured::generation_config(&mut out, text, src.revision);
        }
    }
    if let Some(src) = inputs.config {
        if let Some(text) = admit(&mut out, SourceKind::Config, src) {
            structured::config(&mut out, text, src.revision);
        }
    }
    if let Some(src) = inputs.chat_template {
        if let Some(text) = admit(&mut out, SourceKind::ChatTemplate, src) {
            template::scan(&mut out, text, SourceKind::ChatTemplate, src.revision, None);
        }
    }
    if let Some(src) = inputs.tokenizer_config {
        if let Some(text) = admit(&mut out, SourceKind::TokenizerConfig, src) {
            structured::tokenizer_config(&mut out, text, src.revision);
        }
    }
    let readme = inputs
        .readme
        .and_then(|src| admit(&mut out, SourceKind::Readme, src).map(|t| (t, src.revision)));
    let quant = inputs
        .quant_readme
        .and_then(|src| admit(&mut out, SourceKind::QuantReadme, src).map(|t| (t, src.revision)));
    let mut bodies = Vec::new();
    if let Some((text, rev)) = readme {
        let (body, first_line) = frontmatter::read(&mut out, text, SourceKind::Readme, rev);
        bodies.push((body, first_line, SourceKind::Readme, rev));
    }
    if let Some((text, rev)) = quant {
        let (body, first_line) = frontmatter::read(&mut out, text, SourceKind::QuantReadme, rev);
        bodies.push((body, first_line, SourceKind::QuantReadme, rev));
    }
    for (body, first_line, kind, rev) in bodies {
        body::scan(&mut out, body, first_line, kind, rev);
        flags::scan(&mut out, body, first_line, kind, rev);
    }
    out
}
