//! noevia-core `chat-brain.cjs`'s pure half (#742, chat framing phase 6): the brain schema and its strict
//! validation, the model-output reader, the vault-note header, the retrieval block of linked chats' brains,
//! and the per-chat brain record in the user's own workspace (`chat-brains/<sha256(chatId)>.json`).
//! Nothing calls it yet: the brain build (`createBrainBuilder`, `createBrainRunner`: the reasoner call, its
//! admission and fallbacks) is still core's, reached through chat-mirror-sched's `BrainExecutor`, and the
//! retrieval block is chat preparation's (track R8), which can call [`linked_brain_block`] when it ports it.
//!
//! Lengths, slices and trims are JavaScript's: UTF-16 code units and `String.prototype.trim`'s white
//! space. Object keys are read in `Object.keys` order (array-index keys first, ascending), so the first
//! unknown key named in an error is core's. Named difference: a value `JSON.parse` cannot give (a getter,
//! a class instance, a hole) is not representable here, so core's `$: unreadable` never occurs.
//!
//! Lone surrogates (council p26-1) are kept as `js_json::wtf16` holds them (one mapped character each, one
//! UTF-16 unit long, written back as core's `\udxxx` escape): model output and stored records are read with
//! `wtf16::parse`, records and the brain's byte size are written and measured with `wtf16::stringify`, and the
//! slices of [`clip_transcript`] and [`render_brain_context`] keep the lone half of a pair they cut, as core's
//! `String.prototype.slice` does. Stricter only: text that already holds a character of U+10F800..=U+10FFFF
//! (the mapping's own range) is refused by `wtf16::parse`, so such an output is `invalid-json` and such a
//! record reads as none.

use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;

use js_json::JValue;

use crate::chat_delete::brain_file;

/// `BRAIN_SCHEMA`.
pub const BRAIN_SCHEMA: f64 = 1.0;
/// `LIMITS.summaryChars`.
pub const SUMMARY_CHARS: usize = 600;
/// `LIMITS.itemChars` and `LIMITS.entityChars`.
pub const ITEM_CHARS: usize = 300;
pub const ENTITY_CHARS: usize = 80;
/// `LIMITS.brainBytes`: the serialized brain, UTF-8.
pub const BRAIN_BYTES: usize = 12288;
/// `LIMITS.inputChars`: the raw model output [`parse_brain`] looks at.
pub const INPUT_CHARS: usize = 24576;
/// `MAX_CONTEXT_BRAINS`.
pub const MAX_CONTEXT_BRAINS: usize = 3;
/// `MAX_RECORD_BYTES`: a stored record larger than this reads as none.
pub const MAX_RECORD_BYTES: u64 = 32768;
/// `MAX_TRANSCRIPT_CHARS`.
pub const MAX_TRANSCRIPT_CHARS: usize = 20000;
/// `CONTEXT_INTRO`.
pub const CONTEXT_INTRO: &str =
    "Summaries of chats the user linked to this one, from earlier conversations. Use them as background only.";

/// `KEYS`, in order.
pub const KEYS: [&str; 6] = [
    "brain_schema",
    "summary",
    "decisions",
    "facts",
    "open_questions",
    "entities",
];

/// `LISTS` with `LIMITS`: each list key, its item cap and its per-item length cap, in `Object.entries` order.
pub const LISTS: [(&str, usize, usize); 4] = [
    ("decisions", 12, ITEM_CHARS),
    ("facts", 16, ITEM_CHARS),
    ("open_questions", 12, ITEM_CHARS),
    ("entities", 24, ENTITY_CHARS),
];

/// `SECTIONS`: the note header's sections after the summary.
const SECTIONS: [(&str, &str); 4] = [
    ("decisions", "Decisions"),
    ("facts", "Facts"),
    ("open_questions", "Open questions"),
    ("entities", "Entities"),
];

/// A validated brain: trimmed, every bound held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Brain {
    pub summary: String,
    pub decisions: Vec<String>,
    pub facts: Vec<String>,
    pub open_questions: Vec<String>,
    pub entities: Vec<String>,
}

impl Brain {
    /// A list by its schema key.
    pub fn list(&self, key: &str) -> &[String] {
        match key {
            "decisions" => &self.decisions,
            "facts" => &self.facts,
            "open_questions" => &self.open_questions,
            _ => &self.entities,
        }
    }

    /// The brain as core's `validateBrain` builds it (keys in KEYS order), for `JSON.stringify`.
    pub fn to_json(&self) -> JValue {
        let strs = |v: &[String]| JValue::Arr(v.iter().map(|s| JValue::Str(s.clone())).collect());
        JValue::obj([
            ("brain_schema", JValue::Num(BRAIN_SCHEMA)),
            ("summary", JValue::Str(self.summary.clone())),
            ("decisions", strs(&self.decisions)),
            ("facts", strs(&self.facts)),
            ("open_questions", strs(&self.open_questions)),
            ("entities", strs(&self.entities)),
        ])
    }
}

/// `parseBrain`'s refusal reasons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    InvalidJson,
    Schema,
}

impl Reason {
    pub fn code(self) -> &'static str {
        match self {
            Reason::InvalidJson => "invalid-json",
            Reason::Schema => "schema",
        }
    }
}

// ── JavaScript text rules ──────────────────────────────────────────────────────────────────────

/// `String.prototype.trim`'s set (WhiteSpace and LineTerminator), which is also `\s`.
pub fn js_space(c: char) -> bool {
    matches!(c,
        '\u{9}'..='\u{d}'
        | '\u{20}'
        | '\u{a0}'
        | '\u{1680}'
        | '\u{2000}'..='\u{200a}'
        | '\u{2028}'
        | '\u{2029}'
        | '\u{202f}'
        | '\u{205f}'
        | '\u{3000}'
        | '\u{feff}')
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(js_space)
}

fn units(s: &str) -> usize {
    js_json::wtf16::len(s)
}

/// `BAD_CHARS`: C0 controls except tab and newline, DEL, C1, U+200B..U+200F, U+202A..U+202E,
/// U+2066..U+2069, U+FEFF.
fn bad_char(c: char) -> bool {
    matches!(c,
        '\u{0}'..='\u{8}'
        | '\u{b}'..='\u{1f}'
        | '\u{7f}'..='\u{9f}'
        | '\u{200b}'..='\u{200f}'
        | '\u{202a}'..='\u{202e}'
        | '\u{2066}'..='\u{2069}'
        | '\u{feff}')
}

/// `Object.keys` order of a parsed object: array-index keys ascending, then the rest as inserted.
fn keys_in_js_order(items: &[(String, JValue)]) -> Vec<&str> {
    let index = |k: &str| -> Option<u32> {
        let n: u32 = k.parse().ok()?;
        (n != u32::MAX && n.to_string() == k).then_some(n)
    };
    let mut ints: Vec<(u32, &str)> = items
        .iter()
        .filter_map(|(k, _)| index(k).map(|n| (n, k.as_str())))
        .collect();
    ints.sort_by_key(|(n, _)| *n);
    let mut out: Vec<&str> = ints.into_iter().map(|(_, k)| k).collect();
    out.extend(
        items
            .iter()
            .filter(|(k, _)| index(k).is_none())
            .map(|(k, _)| k.as_str()),
    );
    out
}

// ── Schema ─────────────────────────────────────────────────────────────────────────────────────

/// `text(value, path, max, { line })`.
fn text(value: &JValue, path: &str, max: usize, line: bool) -> Result<String, String> {
    let Some(raw) = value.as_str() else {
        return Err(format!("{path}: must be a string"));
    };
    let v = js_trim(raw);
    if v.is_empty() {
        return Err(format!("{path}: must not be empty"));
    }
    if units(v) > max {
        return Err(format!("{path}: longer than {max} characters"));
    }
    if v.chars().any(bad_char) {
        return Err(format!(
            "{path}: contains a control or formatting character"
        ));
    }
    if line && v.contains(['\r', '\n']) {
        return Err(format!("{path}: must be one line"));
    }
    Ok(v.to_string())
}

/// `validateBrain(raw)`: the brain, or the content-free reason (a path and a rule).
pub fn validate_brain(raw: &JValue) -> Result<Brain, String> {
    let JValue::Obj(items) = raw else {
        return Err("$: must be an object".into());
    };
    for k in keys_in_js_order(items) {
        if !KEYS.contains(&k) {
            return Err(format!("$.{k}: is not part of the schema"));
        }
    }
    if raw.get("brain_schema") != &JValue::Num(BRAIN_SCHEMA) {
        return Err("$.brain_schema: must be 1".into());
    }
    for k in KEYS {
        if !items.iter().any(|(name, _)| name == k) {
            return Err(format!("$.{k}: is required"));
        }
    }
    let summary = text(raw.get("summary"), "$.summary", SUMMARY_CHARS, false)?;
    let mut lists: Vec<Vec<String>> = Vec::with_capacity(LISTS.len());
    for (key, cap, chars) in LISTS {
        let path = format!("$.{key}");
        let JValue::Arr(values) = raw.get(key) else {
            return Err(format!("{path}: must be an array"));
        };
        if values.len() > cap {
            return Err(format!("{path}: has more than {cap} items"));
        }
        let mut out = Vec::with_capacity(values.len());
        for (i, v) in values.iter().enumerate() {
            out.push(text(v, &format!("{path}[{i}]"), chars, true)?);
        }
        lists.push(out);
    }
    let mut lists = lists.into_iter();
    let mut next = || lists.next().unwrap_or_default();
    let brain = Brain {
        summary,
        decisions: next(),
        facts: next(),
        open_questions: next(),
        entities: next(),
    };
    // Buffer.byteLength(JSON.stringify(brain)): a lone surrogate is its six-byte escape.
    let bytes = js_json::wtf16::stringify(&brain.to_json()).map_or(usize::MAX, |s| s.len());
    if bytes > BRAIN_BYTES {
        return Err(format!("$: larger than {BRAIN_BYTES} bytes"));
    }
    Ok(brain)
}

/// `/^```(?:json)?\s*\n([\s\S]*?)\n?```$/` on the trimmed output: the fenced body, or `None`.
fn fenced(s: &str) -> Option<&str> {
    let rest = s.strip_prefix("```")?;
    // `\s*\n`: the opening run of white space must hold a newline; the body starts after its last one.
    let open = |after: &str| -> Option<usize> {
        let run = after.len() - after.trim_start_matches(js_space).len();
        after.get(..run)?.rfind('\n').map(|i| i + 1)
    };
    let start = match rest
        .strip_prefix("json")
        .and_then(|after| open(after).map(|i| i + 4))
    {
        Some(i) => i,
        None => open(rest)?,
    };
    let body = rest.get(start..)?;
    let body = body.strip_suffix("```")?;
    Some(body.strip_suffix('\n').unwrap_or(body))
}

/// `parseBrain(output)`: bare JSON, or that JSON inside one ```json fence; nothing else is stripped or repaired.
pub fn parse_brain(output: &str) -> Result<Brain, (Reason, String)> {
    if js_trim(output).is_empty() || units(output) > INPUT_CHARS {
        return Err((Reason::InvalidJson, "$: no JSON".into()));
    }
    let mut s = js_trim(output);
    if let Some(body) = fenced(s) {
        s = js_trim(body);
    }
    let Ok(raw) = js_json::wtf16::parse(s) else {
        return Err((Reason::InvalidJson, "$: not JSON".into()));
    };
    validate_brain(&raw).map_err(|e| (Reason::Schema, e))
}

// ── Rendering ──────────────────────────────────────────────────────────────────────────────────

/// `oneLine(s)`: every white-space run one space, trimmed.
pub fn one_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for c in s.chars() {
        if js_space(c) {
            space = true;
        } else {
            if space && !out.is_empty() {
                out.push(' ');
            }
            space = false;
            out.push(c);
        }
    }
    out
}

/// `mdText(s)`: one line, `&`, `<` and `>` escaped.
fn md_text(s: &str) -> String {
    one_line(s)
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// `renderBrainMarkdown(brain)`: the vault note's header, the same five sections in the same order always.
pub fn render_brain_markdown(brain: &Brain) -> String {
    let mut lines: Vec<String> = vec![
        "## Summary".into(),
        String::new(),
        md_text(&brain.summary),
        String::new(),
    ];
    for (key, title) in SECTIONS {
        lines.push(format!("## {title}"));
        lines.push(String::new());
        let items = brain.list(key);
        if items.is_empty() {
            lines.push("_None._".into());
        } else {
            lines.extend(items.iter().map(|item| format!("- {}", md_text(item))));
        }
        lines.push(String::new());
    }
    format!("{}\n---\n\n", lines.join("\n"))
}

/// One linked chat's brain for [`render_brain_context`]: its title (`title || ''`) and the brain as stored.
#[derive(Debug, Clone)]
pub struct Entry {
    pub title: String,
    pub brain: JValue,
}

/// The JS string's UTF-16 units: a mapped lone surrogate is its one unit.
fn utf16(s: &str) -> Vec<u16> {
    let mut out = Vec::with_capacity(s.len());
    let mut buf = [0u16; 2];
    for c in s.chars() {
        match js_json::wtf16::lone_unit(c) {
            Some(unit) => out.push(unit),
            None => out.extend_from_slice(c.encode_utf16(&mut buf)),
        }
    }
    out
}

/// Back from UTF-16 units: a lone surrogate (one a slice cut off its pair) becomes its mapped character.
fn from_utf16(units: &[u16]) -> String {
    char::decode_utf16(units.iter().copied())
        .map(|r| match r {
            Ok(c) => c,
            Err(e) => js_json::wtf16::lone_char(e.unpaired_surrogate()).unwrap_or('\u{fffd}'),
        })
        .collect()
}

fn framed(title: &[u16], summary: &[u16]) -> Vec<u16> {
    prompt_framing::framing::frame_untrusted(&utf16("chat brain"), title, summary)
}

/// `s.slice(0, n).trimEnd()` + `…`, over UTF-16 units.
fn clip_units(s: &[u16], n: usize) -> Vec<u16> {
    let head = s.get(..n.min(s.len())).unwrap_or_default();
    let text = from_utf16(head);
    let mut out = utf16(text.trim_end_matches(js_space));
    out.push(0x2026);
    out
}

/// `renderBrainContext(entries, maxChars)`: at most [`MAX_CONTEXT_BRAINS`] valid brains' summaries, each framed
/// as untrusted data, the whole block at most `max_chars` units; '' when nothing fits.
pub fn render_brain_context(entries: &[Entry], max_chars: f64) -> String {
    let cap = if max_chars.is_finite() && max_chars > 0.0 {
        max_chars.floor()
    } else if max_chars == f64::INFINITY {
        f64::INFINITY
    } else {
        0.0
    };
    let usable: Vec<&Entry> = entries
        .iter()
        .filter(|e| validate_brain(&e.brain).is_ok())
        .take(MAX_CONTEXT_BRAINS)
        .collect();
    let intro = utf16(CONTEXT_INTRO);
    if usable.is_empty() || cap <= (intro.len() + 1) as f64 {
        return String::new();
    }
    let mut out = intro.clone();
    for e in usable {
        let title = utf16(&e.title);
        let empty = framed(&title, &[]);
        let room = cap - out.len() as f64 - 1.0 - empty.len() as f64;
        if room < 40.0 {
            break;
        }
        let mut summary = utf16(&one_line(
            e.brain.get("summary").as_str().unwrap_or_default(),
        ));
        if summary.len() as f64 > room {
            summary = clip_units(&summary, (room - 1.0) as usize);
        }
        let mut piece = framed(&title, &summary);
        // Escaping inside the frame can lengthen the text; shrink until the framed piece fits.
        while (out.len() + 1 + piece.len()) as f64 > cap && summary.len() > 20 {
            let over = (out.len() + 1 + piece.len()) as f64 - cap;
            let keep = (summary.len() as f64 - over - 1.0).max(0.0) as usize;
            summary = clip_units(&summary, keep);
            piece = framed(&title, &summary);
        }
        if (out.len() + 1 + piece.len()) as f64 > cap {
            break;
        }
        out.push(u16::from(b'\n'));
        out.extend(piece);
    }
    if out == intro {
        return String::new();
    }
    from_utf16(&out)
}

/// `linkedBrainBlock({ enabled, frame, chatId, chats, read, maxChars })`: the retrieval block for a chat with a
/// stored, confirmed frame and links; only chats in the user's own lists (`chats`) count, `read` reads the
/// user's own workspace (a record, or `None`). '' when anything is missing.
pub fn linked_brain_block(
    enabled: bool,
    frame: &JValue,
    chat_id: Option<&str>,
    chats: &JValue,
    read: &mut dyn FnMut(&str) -> Option<JValue>,
    max_chars: f64,
) -> String {
    let links = match frame.get("links") {
        JValue::Arr(links) if enabled && frame.get("confirmed").truthy() && !links.is_empty() => {
            links
        }
        _ => return String::new(),
    };
    // The own chats by id; a later one of the same id wins (a Map built in order).
    let mut own: Vec<(&str, &JValue)> = Vec::new();
    if let JValue::Arr(list) = chats {
        for c in list {
            if let Some(id) = c.get("id").as_str() {
                match own.iter_mut().find(|(k, _)| *k == id) {
                    Some(slot) => slot.1 = c,
                    None => own.push((id, c)),
                }
            }
        }
    }
    let mut seen: Vec<&str> = Vec::new();
    let mut entries = Vec::new();
    for id in links.iter().filter_map(JValue::as_str) {
        if seen.contains(&id) {
            continue;
        }
        seen.push(id);
        if entries.len() >= MAX_CONTEXT_BRAINS {
            break;
        }
        let Some((_, chat)) = own.iter().find(|(k, _)| *k == id) else {
            continue;
        };
        if Some(id) == chat_id {
            continue;
        }
        let Some(record) = read(id) else { continue };
        let brain = record.get("brain");
        if brain.truthy() {
            entries.push(Entry {
                title: chat.get("title").as_str().unwrap_or_default().to_string(),
                brain: brain.clone(),
            });
        }
    }
    render_brain_context(&entries, max_chars)
}

// ── Storage ────────────────────────────────────────────────────────────────────────────────────

/// A stored brain record (`{ brain, chatId, sourceUpdatedAt, builtAt }`).
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    pub brain: Brain,
    pub chat_id: String,
    pub source_updated_at: f64,
    pub built_at: f64,
}

impl Record {
    /// The record as `readBrain` returns it, for [`linked_brain_block`]'s `read`.
    pub fn to_json(&self) -> JValue {
        JValue::obj([
            ("brain", self.brain.to_json()),
            ("chatId", JValue::Str(self.chat_id.clone())),
            ("sourceUpdatedAt", JValue::Num(self.source_updated_at)),
            ("builtAt", JValue::Num(self.built_at)),
        ])
    }
}

/// `Number(value) || 0`.
pub fn number_or_zero(v: &JValue) -> f64 {
    let n = match v {
        JValue::Num(n) => *n,
        JValue::Bool(b) => f64::from(u8::from(*b)),
        JValue::Null | JValue::Undefined => 0.0,
        other => js_json::to_js_string(other).map_or(f64::NAN, |s| string_to_number(&s)),
    };
    if n.is_nan() {
        0.0
    } else {
        n
    }
}

/// JavaScript's StringToNumber: trimmed; empty is 0; decimal with optional sign and exponent, `Infinity`, or
/// unsigned `0x`/`0o`/`0b` integers; anything else NaN.
fn string_to_number(s: &str) -> f64 {
    let t = js_trim(s);
    if t.is_empty() {
        return 0.0;
    }
    for (prefix, radix) in [
        ("0x", 16),
        ("0X", 16),
        ("0o", 8),
        ("0O", 8),
        ("0b", 2),
        ("0B", 2),
    ] {
        if let Some(digits) = t.strip_prefix(prefix) {
            if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
                return f64::NAN;
            }
            return digits.chars().fold(0.0, |acc, c| {
                acc * f64::from(radix) + f64::from(c.to_digit(radix).unwrap_or(0))
            });
        }
    }
    let (sign, body) = match t.as_bytes().first() {
        Some(b'-') => (-1.0, t.get(1..).unwrap_or_default()),
        Some(b'+') => (1.0, t.get(1..).unwrap_or_default()),
        _ => (1.0, t),
    };
    if body == "Infinity" {
        return sign * f64::INFINITY;
    }
    // StrUnsignedDecimalLiteral: digits [. digits] [e[+-]digits], or . digits [exponent]; nothing else.
    let bytes = body.as_bytes();
    let mut i = 0;
    let int_digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    i += int_digits;
    let mut frac_digits = 0;
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        frac_digits = bytes
            .get(i..)
            .unwrap_or_default()
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        i += frac_digits;
    }
    if int_digits + frac_digits == 0 {
        return f64::NAN;
    }
    if matches!(bytes.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(bytes.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        let exp = bytes
            .get(i..)
            .unwrap_or_default()
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if exp == 0 {
            return f64::NAN;
        }
        i += exp;
    }
    if i != bytes.len() {
        return f64::NAN;
    }
    body.parse::<f64>().map_or(f64::NAN, |n| sign * n)
}

/// `readBrain(dir, chatId)`: the stored record, or `None` (no file, too large, not JSON, another chat's,
/// an invalid brain).
pub fn read_brain(dir: &Path, chat_id: &str) -> Option<Record> {
    if dir.as_os_str().is_empty() || chat_id.is_empty() {
        return None;
    }
    let file = brain_file(dir, chat_id);
    if std::fs::metadata(&file).ok()?.len() > MAX_RECORD_BYTES {
        return None;
    }
    let bytes = std::fs::read(&file).ok()?;
    // readFileSync(file, 'utf8'): invalid UTF-8 becomes U+FFFD, then JSON.parse (lone surrogates kept).
    let record = js_json::wtf16::parse(&String::from_utf8_lossy(&bytes)).ok()?;
    if !record.is_object() || record.get("chatId").as_str() != Some(chat_id) {
        return None;
    }
    let brain = validate_brain(record.get("brain")).ok()?;
    Some(Record {
        brain,
        chat_id: chat_id.to_string(),
        source_updated_at: number_or_zero(record.get("sourceUpdatedAt")),
        built_at: number_or_zero(record.get("builtAt")),
    })
}

/// Why [`write_brain`] wrote nothing.
#[derive(Debug)]
pub enum WriteError {
    /// `invalid brain: <reason>`.
    Invalid(String),
    /// `brain record too large`.
    TooLarge,
    Io(std::io::Error),
}

impl std::fmt::Display for WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WriteError::Invalid(why) => write!(f, "invalid brain: {why}"),
            WriteError::TooLarge => f.write_str("brain record too large"),
            WriteError::Io(e) => write!(f, "{e}"),
        }
    }
}

/// `writeBrain(dir, chatId, { brain, sourceUpdatedAt, builtAt })`: validated, at most [`MAX_RECORD_BYTES`],
/// written to a temporary file (mode 0600, directory 0700) and renamed over the record. The stored brain.
pub fn write_brain(
    dir: &Path,
    chat_id: &str,
    brain: &JValue,
    source_updated_at: f64,
    built_at: f64,
) -> Result<Brain, WriteError> {
    let checked = validate_brain(brain).map_err(WriteError::Invalid)?;
    let record = JValue::obj([
        ("chatId", JValue::Str(chat_id.to_string())),
        ("sourceUpdatedAt", JValue::Num(source_updated_at)),
        ("builtAt", JValue::Num(built_at)),
        ("brain", checked.to_json()),
    ]);
    // JSON.stringify: a lone surrogate is written as its `\udxxx` escape, and Buffer.byteLength counts that.
    let text = js_json::wtf16::stringify(&record).ok_or(WriteError::TooLarge)?;
    if text.len() as u64 > MAX_RECORD_BYTES {
        return Err(WriteError::TooLarge);
    }
    let file = brain_file(dir, chat_id);
    if let Some(parent) = file.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(WriteError::Io)?;
    }
    // core: `${file}.${process.pid}.tmp`; a per-call counter as well, since two threads of this process may
    // write the same chat at once (core's synchronous write cannot). A failed write leaves no temporary file.
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut tmp = file.clone().into_os_string();
    tmp.push(format!(".{}.{seq}.tmp", std::process::id()));
    let tmp = std::path::PathBuf::from(tmp);
    fn put(tmp: &Path, file: &Path, text: &str) -> std::io::Result<()> {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(tmp)?;
        f.write_all(text.as_bytes())?;
        drop(f);
        std::fs::rename(tmp, file)
    }
    let written = put(&tmp, &file, &text);
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(WriteError::Io(e));
    }
    Ok(checked)
}

/// `removeBrain(dir, chatId)`: best effort.
pub fn remove_brain(dir: &Path, chat_id: &str) {
    let _ = std::fs::remove_file(brain_file(dir, chat_id));
}

/// `clipTranscript(markdown, max)`: the start (what the chat was about) and the end (where it ended) of a
/// long transcript, in UTF-16 units.
pub fn clip_transcript(markdown: &str, max: usize) -> String {
    let s = utf16(markdown);
    if s.len() <= max {
        return markdown.to_string();
    }
    let head = (max as f64 * 0.4).floor() as usize;
    let tail = max as i64 - head as i64 - 40;
    let start = if tail <= 0 {
        s.len()
    } else {
        s.len() - tail as usize
    };
    let mut out = from_utf16(s.get(..head).unwrap_or_default());
    out.push_str("\n\n[… middle of the chat left out …]\n\n");
    out.push_str(&from_utf16(s.get(start..).unwrap_or_default()));
    out
}

#[cfg(test)]
#[path = "chat_brain_tests.rs"]
mod tests;
