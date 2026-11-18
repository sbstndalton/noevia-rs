//! Engine flags in a card's or quant README's commands (fenced code blocks and inline code
//! spans). Only allowlisted flag names are kept, under their canonical long name, with values
//! checked and re-formatted here; any other flag is ignored. They are kept as data: nothing is
//! run, and a caller decides which (if any) to apply.

use crate::{
    prov, CardSettings, Confidence, EngineFlag, Field, Knob, Locator, RejectReason, SourceKind,
};

#[derive(Clone, Copy)]
enum Kind {
    Switch,
    Knob(Knob),
    Int(u64, u64),
    Choice(&'static [&'static str]),
}

const ON_OFF: &[&str] = &["on", "off"];
const CACHE_TYPES: &[&str] = &[
    "f32", "f16", "bf16", "q8_0", "q4_0", "q4_1", "q5_0", "q5_1", "iq4_nl",
];

/// (spellings, canonical name, value kind).
const ALLOW: &[(&[&str], &str, Kind)] = &[
    (
        &["--temp", "--temperature"],
        "--temp",
        Kind::Knob(Knob::Temperature),
    ),
    (&["--top-p"], "--top-p", Kind::Knob(Knob::TopP)),
    (&["--top-k"], "--top-k", Kind::Knob(Knob::TopK)),
    (&["--min-p"], "--min-p", Kind::Knob(Knob::MinP)),
    (
        &["--presence-penalty"],
        "--presence-penalty",
        Kind::Knob(Knob::PresencePenalty),
    ),
    (
        &["--repeat-penalty"],
        "--repeat-penalty",
        Kind::Knob(Knob::RepetitionPenalty),
    ),
    (
        &["-c", "--ctx-size"],
        "--ctx-size",
        Kind::Int(1, 16_777_216),
    ),
    (
        &["-n", "--n-predict"],
        "--n-predict",
        Kind::Int(1, 1_048_576),
    ),
    (&["-np", "--parallel"], "--parallel", Kind::Int(1, 256)),
    (
        &["-ngl", "--n-gpu-layers"],
        "--n-gpu-layers",
        Kind::Int(0, 10_000),
    ),
    (
        &["-fa", "--flash-attn"],
        "--flash-attn",
        Kind::Choice(&["on", "off", "auto"]),
    ),
    (
        &["-ctk", "--cache-type-k"],
        "--cache-type-k",
        Kind::Choice(CACHE_TYPES),
    ),
    (
        &["-ctv", "--cache-type-v"],
        "--cache-type-v",
        Kind::Choice(CACHE_TYPES),
    ),
    (&["--fit"], "--fit", Kind::Choice(ON_OFF)),
    (&["--lazy-mode"], "--lazy-mode", Kind::Choice(ON_OFF)),
    (&["--jinja"], "--jinja", Kind::Switch),
    (&["--no-mmap"], "--no-mmap", Kind::Switch),
    (&["--mlock"], "--mlock", Kind::Switch),
];

/// The code text of each line: whole lines inside fenced blocks, else the inline code spans.
fn code_lines(body: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut fenced = false;
    for (i, line) in body.lines().enumerate() {
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            out.push((i, line.to_string()));
            continue;
        }
        let spans: Vec<&str> = line.split('`').skip(1).step_by(2).collect();
        if !spans.is_empty() {
            out.push((i, spans.join(" ")));
        }
    }
    out
}

fn value_of(kind: Kind, raw: Option<&str>) -> Result<Option<String>, RejectReason> {
    let raw = match (kind, raw) {
        (Kind::Switch, _) => return Ok(None),
        (_, None) => return Err(RejectReason::MissingValue),
        (_, Some(r)) => r.trim_matches(['"', '\'', ',', ';']),
    };
    match kind {
        Kind::Switch => Ok(None),
        Kind::Knob(k) => {
            if !raw
                .bytes()
                .all(|b| b.is_ascii_digit() || b"+-.eE".contains(&b))
            {
                return Err(RejectReason::WrongType);
            }
            let v: f64 = raw.parse().map_err(|_| RejectReason::WrongType)?;
            Ok(Some(format!("{}", k.check(v)?)))
        }
        Kind::Int(lo, hi) => {
            let v: u64 = raw.parse().map_err(|_| {
                if raw.starts_with('-') {
                    RejectReason::OutOfRange
                } else {
                    RejectReason::WrongType
                }
            })?;
            if (lo..=hi).contains(&v) {
                Ok(Some(format!("{v}")))
            } else {
                Err(RejectReason::OutOfRange)
            }
        }
        Kind::Choice(list) => list
            .iter()
            .find(|c| c.eq_ignore_ascii_case(raw))
            .map(|c| Some((*c).to_string()))
            .ok_or(RejectReason::WrongType),
    }
}

pub(crate) fn scan(
    out: &mut CardSettings,
    body: &str,
    first_line: u32,
    kind: SourceKind,
    rev: &str,
) {
    for (i, text) in code_lines(body) {
        let n = first_line.saturating_add(u32::try_from(i).unwrap_or(u32::MAX));
        let toks: Vec<&str> = text
            .split_whitespace()
            .map(|t| t.trim_matches(['"', '\'']))
            .collect();
        let mut j = 0;
        while let Some(tok) = toks.get(j) {
            j += 1;
            if !tok.starts_with('-') {
                continue;
            }
            let (name, inline) = match tok.split_once('=') {
                Some((a, b)) => (a, Some(b)),
                None => (*tok, None),
            };
            let Some((_, canon, vk)) = ALLOW.iter().find(|(names, _, _)| names.contains(&name))
            else {
                continue;
            };
            let raw = match (vk, inline) {
                (Kind::Switch, _) => None,
                (_, Some(v)) => Some(v),
                (_, None) => {
                    // A value is the next token unless that is another flag (a negative number is a value).
                    let next = toks.get(j).copied().filter(|t| {
                        !t.is_empty()
                            && (!t.starts_with('-')
                                || t.as_bytes().get(1).is_some_and(u8::is_ascii_digit))
                    });
                    if next.is_some() {
                        j += 1;
                    }
                    next
                }
            };
            let p = prov(kind, rev, Locator::Line(n));
            match value_of(*vk, raw) {
                Ok(value) => out.add_flag(Field {
                    value: EngineFlag { name: canon, value },
                    provenance: p,
                    confidence: Confidence::BodyPattern,
                }),
                Err(reason) => out.reject(&format!("engine_flag {canon}"), p, reason),
            }
        }
    }
}
