//! The capability table: what was measured per model and quant, and the policy the fit score
//! weighs it with. One versioned JSON file (`table/capabilities.v1.json` is the built-in copy, taken
//! from the model scorecard); a refreshed file is read with [`Table::parse`].
//!
//! Every field is checked before the table is used ([`TableError`]): unknown fields, a number out
//! of its range, a duplicate id or a table past [`MAX_TABLE_BYTES`] refuses the whole table, and the
//! caller then keeps its current default. Nothing here reads a file: the caller hands the bytes in.
//!
//! Numbers are held as integers: scores and points in tenths (`70.5` is `705`), times in
//! milliseconds, so two runs over the same table and request give the same pick on every machine.

use serde::Deserialize;

/// The largest table [`Table::parse`] reads.
pub const MAX_TABLE_BYTES: usize = 256 * 1024;
/// The schema this crate reads.
pub const SCHEMA: u32 = 1;
const MAX_MODELS: usize = 256;
const MAX_TOKENS: usize = 6;
const MAX_SPEED_POINTS: usize = 8;
const MAX_CONTEXT: u32 = 4 * 1024 * 1024;

/// Why a table is refused. Codes only: nothing of the table's text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableError {
    TooLarge,
    NotJson,
    Schema,
    Revision,
    Policy,
    TooManyModels,
    ModelId,
    DuplicateId,
    Match,
    Suites,
    Speed,
    Context,
    Weights,
    Text,
}

impl TableError {
    pub fn code(self) -> &'static str {
        match self {
            TableError::TooLarge => "too-large",
            TableError::NotJson => "not-json",
            TableError::Schema => "schema",
            TableError::Revision => "revision",
            TableError::Policy => "policy",
            TableError::TooManyModels => "too-many-models",
            TableError::ModelId => "model-id",
            TableError::DuplicateId => "duplicate-id",
            TableError::Match => "match",
            TableError::Suites => "suites",
            TableError::Speed => "speed",
            TableError::Context => "context",
            TableError::Weights => "weights",
            TableError::Text => "text",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTable {
    schema: u32,
    revision: String,
    measured: String,
    policy: RawPolicy,
    models: Vec<RawModel>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawByDifficulty {
    simple: f64,
    standard: f64,
    hard: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawByLatency {
    interactive: f64,
    background: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAnswerTokens {
    chat: f64,
    knowledge: f64,
    reasoning: f64,
    coding: f64,
    creative: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPolicy {
    noise_points: f64,
    sufficient: RawByDifficulty,
    quality_weight_tenths: RawByDifficulty,
    hard_role_prior_points: f64,
    latency_tenths_per_second: RawByLatency,
    latency_cap_points: f64,
    answer_tokens: RawAnswerTokens,
    thinking_tokens: f64,
    answer_reserve_tokens: f64,
    unproven_context_points: f64,
    loaded_margin_points: f64,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawSuites {
    mmlu_pro: Option<f64>,
    gpqa: Option<f64>,
    math: Option<f64>,
    math_tools: Option<f64>,
    humaneval: Option<f64>,
    humaneval_tools: Option<f64>,
    mbpp: Option<f64>,
    ifeval: Option<f64>,
    svg: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSpeed {
    prompt_tokens: f64,
    decode_tps: f64,
    first_token_ms: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawContext {
    native: f64,
    proven: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawModel {
    id: String,
    #[serde(rename = "match")]
    matches: Vec<String>,
    #[serde(default)]
    not: Vec<String>,
    quant: String,
    suites: RawSuites,
    speed: Vec<RawSpeed>,
    context: RawContext,
    weights_mb: Option<f64>,
    vision: Option<bool>,
    thinking: String,
    jobs: String,
    notes: Option<String>,
}

/// A request's difficulty, as [`crate::classify`] reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Difficulty {
    Simple,
    Standard,
    Hard,
}

impl Difficulty {
    pub fn as_str(self) -> &'static str {
        match self {
            Difficulty::Simple => "simple",
            Difficulty::Standard => "standard",
            Difficulty::Hard => "hard",
        }
    }
}

/// What kind of answer a request asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Task {
    Chat,
    Knowledge,
    Reasoning,
    Coding,
    Creative,
}

impl Task {
    pub fn as_str(self) -> &'static str {
        match self {
            Task::Chat => "chat",
            Task::Knowledge => "knowledge",
            Task::Reasoning => "reasoning",
            Task::Coding => "coding",
            Task::Creative => "creative",
        }
    }
}

/// How much the person waits on the answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Latency {
    Interactive,
    Background,
}

/// One value per [`Difficulty`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByDifficulty {
    pub simple: i32,
    pub standard: i32,
    pub hard: i32,
}

impl ByDifficulty {
    pub fn of(&self, d: Difficulty) -> i32 {
        match d {
            Difficulty::Simple => self.simple,
            Difficulty::Standard => self.standard,
            Difficulty::Hard => self.hard,
        }
    }
}

/// The weights of the fit score. Points are in tenths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    /// A quality gap under this is a tie: the suites have 8 to 15 items per task.
    pub noise: i32,
    /// Quality past this adds nothing for a request of that difficulty.
    pub sufficient: ByDifficulty,
    /// What a point of quality is worth, in tenths (`15` is one and a half).
    pub quality_weight: ByDifficulty,
    /// What the person's Smart label is worth on a hard request, and the Fast label loses.
    pub hard_role_prior: i32,
    /// Points (tenths) a second of waiting costs.
    pub latency_interactive: i32,
    pub latency_background: i32,
    pub latency_cap: i32,
    pub answer_tokens: [u32; 5],
    /// Extra tokens a model that always thinks writes before its answer.
    pub thinking_tokens: u32,
    /// Room kept for the answer when the prompt is fitted into a context.
    pub answer_reserve_tokens: u32,
    /// What a prompt longer than the model's proven context costs.
    pub unproven_context: i32,
    /// A model that is not loaded has to win by more than this over the best loaded one.
    pub loaded_margin: i32,
}

impl Policy {
    pub fn answer_tokens(&self, task: Task) -> u32 {
        let [chat, knowledge, reasoning, coding, creative] = self.answer_tokens;
        match task {
            Task::Chat => chat,
            Task::Knowledge => knowledge,
            Task::Reasoning => reasoning,
            Task::Coding => coding,
            Task::Creative => creative,
        }
    }
}

/// The measured suite scores of one row, in tenths of a percent point; `None`: not measured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Suites {
    pub mmlu_pro: Option<i32>,
    pub gpqa: Option<i32>,
    pub math: Option<i32>,
    pub math_tools: Option<i32>,
    pub humaneval: Option<i32>,
    pub humaneval_tools: Option<i32>,
    pub mbpp: Option<i32>,
    pub ifeval: Option<i32>,
    pub svg: Option<i32>,
}

/// The weighted mean of the suites that were measured; `None` when none of them was.
fn blend(parts: &[(Option<i32>, i32)]) -> Option<i32> {
    let (mut sum, mut weight) = (0i64, 0i64);
    for (score, w) in parts {
        if let Some(s) = score {
            sum += i64::from(*s) * i64::from(*w);
            weight += i64::from(*w);
        }
    }
    (weight > 0).then(|| i32::try_from(sum / weight).unwrap_or(0))
}

impl Suites {
    fn fields(&self) -> [Option<i32>; 9] {
        [
            self.mmlu_pro,
            self.gpqa,
            self.math,
            self.math_tools,
            self.humaneval,
            self.humaneval_tools,
            self.mbpp,
            self.ifeval,
            self.svg,
        ]
    }

    /// These scores without the suites `other` did not measure. Candidates are compared like with
    /// like: over the suites every one of them ran.
    #[must_use]
    pub fn shared_with(&self, other: &Suites) -> Suites {
        let [mmlu_pro, gpqa, math, math_tools, humaneval, humaneval_tools, mbpp, ifeval, svg] =
            self.fields();
        let o = other.fields().map(|f| f.is_some());
        let [a, b, c, d, e, f, g, h, i] = o;
        let keep = |v: Option<i32>, on: bool| v.filter(|_| on);
        Suites {
            mmlu_pro: keep(mmlu_pro, a),
            gpqa: keep(gpqa, b),
            math: keep(math, c),
            math_tools: keep(math_tools, d),
            humaneval: keep(humaneval, e),
            humaneval_tools: keep(humaneval_tools, f),
            mbpp: keep(mbpp, g),
            ifeval: keep(ifeval, h),
            svg: keep(svg, i),
        }
    }

    /// The quality for a task, in tenths, from the suites that speak to it. The eight-item
    /// graduate suite weighs least: one item of it is 12.5 points.
    pub fn quality(&self, task: Task) -> Option<i32> {
        match task {
            Task::Chat => blend(&[(self.ifeval, 7), (self.mmlu_pro, 3)]),
            Task::Knowledge => blend(&[(self.mmlu_pro, 8), (self.gpqa, 2)]),
            Task::Reasoning => blend(&[(self.math, 6), (self.mmlu_pro, 2), (self.gpqa, 2)]),
            Task::Coding => blend(&[(self.humaneval, 6), (self.mbpp, 4)]),
            Task::Creative => blend(&[(self.ifeval, 6), (self.svg, 4)]),
        }
    }

    /// Quality with tools in hand: the two suites run with tools.
    pub fn tools(&self) -> Option<i32> {
        blend(&[(self.math_tools, 5), (self.humaneval_tools, 5)])
    }
}

/// One timing: at this prompt size, the decode speed and the wait for the first token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpeedPoint {
    pub prompt_tokens: u32,
    /// Tokens per second, in tenths.
    pub decode_tps: u32,
    pub first_token_ms: u32,
}

/// Whether the model writes reasoning before its answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Thinking {
    None,
    Optional,
    Always,
}

/// One measured model and quant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub id: String,
    /// Every one of these is in the model's name (lower case).
    pub matches: Vec<String>,
    /// None of these is.
    pub not: Vec<String>,
    pub suites: Suites,
    /// By rising prompt size, at least one.
    pub speed: Vec<SpeedPoint>,
    pub native_context: u32,
    /// The largest context that passed the recall test; without one, the largest prompt timed.
    pub proven_context: u32,
    pub weights_mb: Option<u32>,
    pub vision: Option<bool>,
    pub thinking: Thinking,
}

impl Row {
    /// How specific the row's match is: the longer its tokens, the narrower.
    fn specificity(&self) -> usize {
        self.matches.iter().map(String::len).sum()
    }

    fn names(&self, lower: &str) -> bool {
        self.matches.iter().all(|t| lower.contains(t.as_str()))
            && !self.not.iter().any(|t| lower.contains(t.as_str()))
    }

    /// Milliseconds to the first token of a prompt of `tokens`: through the origin up to the first
    /// timing, straight lines between timings, the last slope beyond.
    pub fn first_token_ms(&self, tokens: u32) -> u64 {
        let at = |p: &SpeedPoint| (u64::from(p.prompt_tokens), u64::from(p.first_token_ms));
        let t = u64::from(tokens);
        let mut prev = (0u64, 0u64);
        let mut slope_from = (0u64, 0u64);
        for p in &self.speed {
            let cur = at(p);
            if t <= cur.0 {
                return line(prev, cur, t);
            }
            slope_from = prev;
            prev = cur;
        }
        line(slope_from, prev, t)
    }

    /// Decode speed (tenths of a token per second) at a prompt of `tokens`: the nearest timing at
    /// or above it, the last one beyond.
    pub fn decode_tps(&self, tokens: u32) -> u32 {
        self.speed
            .iter()
            .find(|p| tokens <= p.prompt_tokens)
            .or(self.speed.last())
            .map_or(1, |p| p.decode_tps.max(1))
    }
}

/// The line through `a` and `b` at `x` (`a.0 < b.0`), never below zero.
fn line(a: (u64, u64), b: (u64, u64), x: u64) -> u64 {
    let (x0, y0) = (i128::from(a.0), i128::from(a.1));
    let (x1, y1) = (i128::from(b.0), i128::from(b.1));
    if x1 <= x0 {
        return b.1;
    }
    let y = y0 + (y1 - y0) * (i128::from(x) - x0) / (x1 - x0);
    u64::try_from(y.max(0)).unwrap_or(u64::MAX)
}

/// A checked table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    pub revision: String,
    pub policy: Policy,
    pub rows: Vec<Row>,
}

/// A whole number in `lo..=hi`.
fn whole(v: f64, lo: u32, hi: u32) -> Option<u32> {
    (v.is_finite() && v.fract() == 0.0 && v >= f64::from(lo) && v <= f64::from(hi)).then(|| {
        // In range and whole, so the cast is exact.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let n = v as u32;
        n
    })
}

/// `v` in tenths, for a value in `lo..=hi` with at most one decimal's worth kept.
fn tenths(v: f64, lo: f64, hi: f64) -> Option<i32> {
    (v.is_finite() && v >= lo && v <= hi).then(|| {
        // Bounded by the callers to at most 100,000, so the cast is exact.
        #[allow(clippy::cast_possible_truncation)]
        let n = (v * 10.0).round() as i32;
        n
    })
}

fn token_ok(t: &str) -> bool {
    (1..=40).contains(&t.len())
        && t.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'_')
        })
}

fn text_ok(t: &str, max: usize) -> bool {
    t.len() <= max && !t.chars().any(char::is_control)
}

impl Table {
    /// The table built into this crate.
    pub fn built_in() -> Result<Table, TableError> {
        Table::parse(include_bytes!("../table/capabilities.v1.json"))
    }

    /// Reads and checks a table. Any fault refuses all of it.
    pub fn parse(bytes: &[u8]) -> Result<Table, TableError> {
        if bytes.len() > MAX_TABLE_BYTES {
            return Err(TableError::TooLarge);
        }
        let raw: RawTable = serde_json::from_slice(bytes).map_err(|_| TableError::NotJson)?;
        if raw.schema != SCHEMA {
            return Err(TableError::Schema);
        }
        if !(1..=40).contains(&raw.revision.len())
            || !raw
                .revision
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        {
            return Err(TableError::Revision);
        }
        if !text_ok(&raw.measured, 400) {
            return Err(TableError::Text);
        }
        let policy = policy(&raw.policy).ok_or(TableError::Policy)?;
        if raw.models.len() > MAX_MODELS {
            return Err(TableError::TooManyModels);
        }
        let mut rows: Vec<Row> = Vec::with_capacity(raw.models.len());
        for m in &raw.models {
            let row = row(m)?;
            if rows.iter().any(|r| r.id == row.id) {
                return Err(TableError::DuplicateId);
            }
            rows.push(row);
        }
        Ok(Table {
            revision: raw.revision,
            policy,
            rows,
        })
    }

    /// The row that names one of `names` most narrowly. Two rows that name it equally narrowly are
    /// no answer: the model then counts as not measured.
    pub fn row(&self, names: &[&str]) -> Option<&Row> {
        let lower: Vec<String> = names
            .iter()
            .map(|n| n.chars().take(400).collect::<String>().to_ascii_lowercase())
            .collect();
        let mut best: Option<&Row> = None;
        let mut tie = false;
        for row in &self.rows {
            if !lower.iter().any(|n| row.names(n)) {
                continue;
            }
            match best {
                Some(b) if b.specificity() > row.specificity() => {}
                Some(b) if b.specificity() == row.specificity() => tie = true,
                _ => {
                    best = Some(row);
                    tie = false;
                }
            }
        }
        best.filter(|_| !tie)
    }
}

fn policy(p: &RawPolicy) -> Option<Policy> {
    let points = |v: f64| tenths(v, 0.0, 100.0);
    let by = |b: &RawByDifficulty, read: &dyn Fn(f64) -> Option<i32>| -> Option<ByDifficulty> {
        Some(ByDifficulty {
            simple: read(b.simple)?,
            standard: read(b.standard)?,
            hard: read(b.hard)?,
        })
    };
    let small = |v: f64, hi: u32| whole(v, 0, hi).and_then(|n| i32::try_from(n).ok());
    let a = &p.answer_tokens;
    Some(Policy {
        noise: points(p.noise_points)?,
        sufficient: by(&p.sufficient, &|v| tenths(v, 1.0, 100.0))?,
        // Tenths in the file already: whole numbers up to 100 (ten points a point).
        quality_weight: by(&p.quality_weight_tenths, &|v| {
            small(v, 100).filter(|n| *n >= 1)
        })?,
        hard_role_prior: points(p.hard_role_prior_points)?,
        latency_interactive: small(p.latency_tenths_per_second.interactive, 100)?,
        latency_background: small(p.latency_tenths_per_second.background, 100)?,
        latency_cap: points(p.latency_cap_points)?,
        answer_tokens: [
            whole(a.chat, 1, 16_384)?,
            whole(a.knowledge, 1, 16_384)?,
            whole(a.reasoning, 1, 16_384)?,
            whole(a.coding, 1, 16_384)?,
            whole(a.creative, 1, 16_384)?,
        ],
        thinking_tokens: whole(p.thinking_tokens, 0, 16_384)?,
        answer_reserve_tokens: whole(p.answer_reserve_tokens, 0, 65_536)?,
        unproven_context: points(p.unproven_context_points)?,
        loaded_margin: points(p.loaded_margin_points)?,
    })
}

fn row(m: &RawModel) -> Result<Row, TableError> {
    if !(1..=64).contains(&m.id.len())
        || !m.id.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'_')
        })
    {
        return Err(TableError::ModelId);
    }
    if m.matches.is_empty()
        || m.matches.len() > MAX_TOKENS
        || m.not.len() > MAX_TOKENS
        || !m.matches.iter().chain(&m.not).all(|t| token_ok(t))
    {
        return Err(TableError::Match);
    }
    if !text_ok(&m.quant, 64)
        || !text_ok(&m.jobs, 200)
        || !m.notes.as_deref().is_none_or(|n| text_ok(n, 400))
    {
        return Err(TableError::Text);
    }
    let score = |v: Option<f64>| -> Result<Option<i32>, TableError> {
        v.map(|v| tenths(v, 0.0, 100.0).ok_or(TableError::Suites))
            .transpose()
    };
    let s = &m.suites;
    let suites = Suites {
        mmlu_pro: score(s.mmlu_pro)?,
        gpqa: score(s.gpqa)?,
        math: score(s.math)?,
        math_tools: score(s.math_tools)?,
        humaneval: score(s.humaneval)?,
        humaneval_tools: score(s.humaneval_tools)?,
        mbpp: score(s.mbpp)?,
        ifeval: score(s.ifeval)?,
        svg: score(s.svg)?,
    };
    if m.speed.is_empty() || m.speed.len() > MAX_SPEED_POINTS {
        return Err(TableError::Speed);
    }
    let mut speed: Vec<SpeedPoint> = Vec::with_capacity(m.speed.len());
    for p in &m.speed {
        let point = SpeedPoint {
            prompt_tokens: whole(p.prompt_tokens, 1, MAX_CONTEXT).ok_or(TableError::Speed)?,
            decode_tps: tenths(p.decode_tps, 0.1, 10_000.0)
                .and_then(|t| u32::try_from(t).ok())
                .ok_or(TableError::Speed)?,
            first_token_ms: whole(p.first_token_ms, 0, 3_600_000).ok_or(TableError::Speed)?,
        };
        if speed
            .last()
            .is_some_and(|l| l.prompt_tokens >= point.prompt_tokens)
        {
            return Err(TableError::Speed);
        }
        speed.push(point);
    }
    let native_context = whole(m.context.native, 1024, MAX_CONTEXT).ok_or(TableError::Context)?;
    let proven_context = match m.context.proven {
        Some(p) => whole(p, 1, native_context).ok_or(TableError::Context)?,
        None => speed
            .last()
            .map_or(0, |p| p.prompt_tokens.min(native_context)),
    };
    let weights_mb = m
        .weights_mb
        .map(|w| whole(w, 1, 4 * 1024 * 1024).ok_or(TableError::Weights))
        .transpose()?;
    let thinking = match m.thinking.as_str() {
        "none" => Thinking::None,
        "optional" => Thinking::Optional,
        "always" => Thinking::Always,
        _ => return Err(TableError::Text),
    };
    Ok(Row {
        id: m.id.clone(),
        matches: m.matches.clone(),
        not: m.not.clone(),
        suites,
        speed,
        native_context,
        proven_context,
        weights_mb,
        vision: m.vision,
        thinking,
    })
}
