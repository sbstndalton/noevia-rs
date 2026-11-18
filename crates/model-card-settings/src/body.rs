//! Card body text: fixed pattern rules, line by line.
//!
//! A line with sampling pairs (`temperature=0.6`, `top_p: 0.95`, `Temperature | 1.0`,
//! `Top-p / top-k | 0.95 / 20`) is assigned to a mode by the words before its first pair
//! ("Thinking mode for general tasks:"), or, when those name no mode, by the nearest heading or
//! label line above it ("### Non-thinking mode"). The output budget, the thinking default and
//! the context come from their own sentence rules. Every value found here has
//! [`Confidence::BodyPattern`] and loses to front matter and structured files.

use crate::{
    prov, CardSettings, Confidence, Field, Knob, Locator, Mode, Reasoning, SourceKind, Task,
    ThinkingDefault,
};
use regex::Regex;
use std::sync::OnceLock;

const KEY: &str = r"temperature|temp|top[_ -]?p|top[_ -]?k|min[_ -]?p|presence[_ -]penalty|repetition[_ -]penalty|repeat[_ -]penalty";
const NUM: &str = r"-?(?:\d+(?:\.\d+)?|\.\d+)(?:[eE][+-]?\d+)?";
/// Token counts: `32768`, `32,768`, `128K`.
const TOKENS: &str = r"(\d{1,3}(?:,\d{3})+|\d+)\s*([kK]\b)?";

struct Rules {
    pair: Regex,
    slash_pair: Regex,
    max_output: Regex,
    default_on: Regex,
    default_off: Regex,
    always: Regex,
    context: Regex,
}

fn rules() -> Option<&'static Rules> {
    static R: OnceLock<Option<Rules>> = OnceLock::new();
    R.get_or_init(|| {
        let sep = r#"[`*"']*\s*(?:=|:|\|)?\s*[`*"']*\s*"#;
        Some(Rules {
            pair: Regex::new(&format!(r"(?i)\b({KEY})\b{sep}({NUM})")).ok()?,
            slash_pair: Regex::new(&format!(r"(?i)\b({KEY})\s*/\s*({KEY})\b{sep}({NUM})\s*/\s*({NUM})")).ok()?,
            max_output: Regex::new(&format!(
                r"(?i)\b(?:output length|output budget|max(?:imum)? output(?: length| tokens)?|final response)\b[^\n]{{0,80}}?\b{TOKENS}\s*tokens"
            ))
            .ok()?,
            default_on: Regex::new(
                r"(?i)\b(?:thinking|reasoning)(?: mode)?\s+(?:is\s+)?(?:enabled|on)\s+by\s+default|\boperates?\s+in\s+thinking\s+mode\s+by\s+default",
            )
            .ok()?,
            default_off: Regex::new(r"(?i)\b(?:thinking|reasoning)(?: mode)?\s+(?:is\s+)?(?:disabled|off)\s+by\s+default").ok()?,
            always: Regex::new(r"(?i)\balways\s+(?:reasons|thinks)\b|\bno\s+(?:thinking\s+)?switch\s+exists\b").ok()?,
            context: Regex::new(&format!(r"(?i)\bcontext\b[^\n]{{0,60}}?\b{TOKENS}\s*(?:tokens|natively)")).ok()?,
        })
    })
    .as_ref()
}

fn knob_of(key: &str) -> Option<Knob> {
    let k: String = key
        .chars()
        .filter(|c| c.is_ascii_alphabetic())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    Some(match k.as_str() {
        "temperature" | "temp" => Knob::Temperature,
        "topp" => Knob::TopP,
        "topk" => Knob::TopK,
        "minp" => Knob::MinP,
        "presencepenalty" => Knob::PresencePenalty,
        "repetitionpenalty" | "repeatpenalty" => Knob::RepetitionPenalty,
        _ => return None,
    })
}

/// The mode words in a label. Non-thinking is checked first ("non-thinking" contains "thinking").
/// The task is the earliest task word, so "General (chat, tool use, agents, coding)" is general.
fn classify(label: &str) -> (Option<Reasoning>, Option<Task>) {
    let l = label.to_ascii_lowercase();
    let reasoning = if [
        "non-thinking",
        "non thinking",
        "nothink",
        "instruct mode",
        "instruct (",
        "thinking off",
        "reasoning off",
        "without thinking",
    ]
    .iter()
    .any(|w| l.contains(w))
    {
        Some(Reasoning::NonThinking)
    } else if ["thinking", "reasoning mode", "reasoning on"]
        .iter()
        .any(|w| l.contains(w))
    {
        Some(Reasoning::Thinking)
    } else {
        None
    };
    let words: [(&str, Task); 6] = [
        ("general", Task::General),
        ("coding", Task::Coding),
        ("webdev", Task::Coding),
        ("math", Task::Math),
        ("stem", Task::Math),
        ("reasoning task", Task::Reasoning),
    ];
    let task = words
        .iter()
        .filter_map(|(w, t)| l.find(w).map(|at| (at, *t)))
        .min_by_key(|(at, _)| *at)
        .map(|(_, t)| t);
    (reasoning, task)
}

fn is_label_line(line: &str) -> bool {
    let t = line.trim();
    t.starts_with('#')
        || (t.ends_with(':') && t.len() <= 120)
        || (t.starts_with("**") && t.ends_with("**"))
}

fn tokens(digits: &str, k: bool) -> Option<f64> {
    let n: f64 = digits.replace(',', "").parse().ok()?;
    Some(if k { n * 1024.0 } else { n })
}

pub(crate) fn scan(
    out: &mut CardSettings,
    body: &str,
    first_line: u32,
    kind: SourceKind,
    rev: &str,
) {
    let Some(r) = rules() else { return };
    let mut section = (None, None);
    for (i, line) in body.lines().enumerate() {
        let n = first_line.saturating_add(u32::try_from(i).unwrap_or(u32::MAX));
        let p = || prov(kind, rev, Locator::Line(n));

        // Sampling pairs. The slash pairs are read first and blanked, so `top-k | 0.95` inside
        // `Top-p / top-k | 0.95 / 20` is not also read as a single pair.
        let mut found: Vec<(usize, Knob, f64)> = Vec::new();
        let mut masked = line.to_string();
        for c in r.slash_pair.captures_iter(line) {
            let (Some(all), Some(k1), Some(k2), Some(v1), Some(v2)) =
                (c.get(0), c.get(1), c.get(2), c.get(3), c.get(4))
            else {
                continue;
            };
            for (k, v) in [(k1, v1), (k2, v2)] {
                if let (Some(knob), Ok(val)) = (knob_of(k.as_str()), v.as_str().parse::<f64>()) {
                    found.push((all.start(), knob, val));
                }
            }
            masked.replace_range(all.range(), &" ".repeat(all.len()));
        }
        for c in r.pair.captures_iter(&masked) {
            let (Some(all), Some(k), Some(v)) = (c.get(0), c.get(1), c.get(2)) else {
                continue;
            };
            if let (Some(knob), Ok(val)) = (knob_of(k.as_str()), v.as_str().parse::<f64>()) {
                found.push((all.start(), knob, val));
            }
        }
        if found.is_empty() {
            if is_label_line(line) {
                let (lr, lt) = classify(line);
                if line.trim_start().starts_with('#') {
                    section = (lr, lt);
                } else if lr.is_some() || lt.is_some() {
                    section = (lr.or(section.0), lt.or(section.1));
                }
            }
        } else {
            let first = found.iter().map(|f| f.0).min().unwrap_or(0);
            let (lr, lt) = classify(line.get(..first).unwrap_or(""));
            let mode = Mode::new(lr.or(section.0).unwrap_or(Reasoning::Any), lt.or(section.1));
            found.sort_by_key(|f| f.0);
            for (_, knob, val) in found {
                out.offer_knob(mode, knob, val, p(), Confidence::BodyPattern);
            }
        }

        if let Some(c) = r.max_output.captures(line) {
            if let Some(v) = c
                .get(1)
                .and_then(|d| tokens(d.as_str(), c.get(2).is_some()))
            {
                out.offer_knob(
                    Mode::DEFAULT,
                    Knob::MaxOutputTokens,
                    v,
                    p(),
                    Confidence::BodyPattern,
                );
            }
        }

        let default = if r.always.is_match(line) {
            Some(ThinkingDefault::Always)
        } else if r.default_on.is_match(line) {
            Some(ThinkingDefault::On)
        } else if r.default_off.is_match(line) {
            Some(ThinkingDefault::Off)
        } else {
            None
        };
        if let Some(d) = default {
            let f = Field {
                value: d,
                provenance: p(),
                confidence: Confidence::BodyPattern,
            };
            out.offer_field(|c| &mut c.thinking_default, f, "thinking_default");
        }

        if !line.to_ascii_lowercase().contains("at least") {
            if let Some(c) = r.context.captures(line) {
                let v = c
                    .get(1)
                    .and_then(|d| tokens(d.as_str(), c.get(2).is_some()));
                match v {
                    Some(v) if (1.0..=16_777_216.0).contains(&v) => {
                        let f = Field {
                            value: v as u64,
                            provenance: p(),
                            confidence: Confidence::BodyPattern,
                        };
                        out.offer_field(|c| &mut c.native_context, f, "native_context");
                    }
                    _ => out.reject("native_context", p(), crate::RejectReason::OutOfRange),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_compile() {
        assert!(rules().is_some());
    }

    #[test]
    fn labels() {
        assert_eq!(
            classify("Thinking mode for general tasks: "),
            (Some(Reasoning::Thinking), Some(Task::General))
        );
        assert_eq!(
            classify("Instruct (or non-thinking) mode for reasoning tasks: "),
            (Some(Reasoning::NonThinking), Some(Task::Reasoning))
        );
        assert_eq!(
            classify("**General** (chat, tool use, agents, coding): "),
            (None, Some(Task::General))
        );
        assert_eq!(
            classify(
                "Use the following standardized sampling configuration across all use cases: "
            ),
            (None, None)
        );
    }
}
