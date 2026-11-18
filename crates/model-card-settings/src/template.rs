//! The chat template, scanned as text (never rendered): how thinking is switched, whether it is
//! on by default, and which allowlisted kwargs the template reads.

use crate::{
    prov, CardSettings, Confidence, Field, Locator, SourceKind, TemplateKwarg, ThinkingDefault,
    ThinkingToggle,
};
use regex::Regex;
use std::sync::OnceLock;

struct Rules {
    /// Thinking stays on unless the kwarg is explicitly false.
    default_on: Regex,
    /// `enable_thinking | default(true|false)`.
    default_filter: Regex,
    /// Thinking only when the kwarg is set and truthy.
    default_off: Regex,
    kwarg: Regex,
}

fn rules() -> Option<&'static Rules> {
    static R: OnceLock<Option<Rules>> = OnceLock::new();
    R.get_or_init(|| {
        Some(Rules {
            default_on: Regex::new(r"enable_thinking\s+is\s+(?:sameas\s+)?false|enable_thinking\s*==\s*(?:false|False)\b").ok()?,
            default_filter: Regex::new(r"enable_thinking\s*\|\s*default\(\s*(true|false|True|False)\s*\)").ok()?,
            default_off: Regex::new(r"enable_thinking\s+is\s+defined\s+and\s+enable_thinking\b(?:\s*(?:%|-|\)|and|or|==\s*true))").ok()?,
            kwarg: Regex::new(r"\b(enable_thinking|reasoning_effort|preserve_thinking|medium_effort|thinking_budget)\b").ok()?,
        })
    })
    .as_ref()
}

/// The 1-based line of a byte offset (bounded: the text is at most the template cap).
fn line_of(text: &str, at: usize) -> u32 {
    let n = text
        .get(..at)
        .map_or(0, |s| s.bytes().filter(|&b| b == b'\n').count());
    u32::try_from(n + 1).unwrap_or(u32::MAX)
}

pub(crate) fn scan(
    out: &mut CardSettings,
    text: &str,
    kind: SourceKind,
    rev: &str,
    key: Option<&str>,
) {
    let Some(r) = rules() else { return };
    // Inside tokenizer_config.json the template is one JSON string: cite the key, not a line.
    let loc = |at: usize| match key {
        Some(k) => Locator::Key(k.to_string()),
        None => Locator::Line(line_of(text, at)),
    };
    fn field<T>(value: T, provenance: crate::Provenance) -> Field<T> {
        Field {
            value,
            provenance,
            confidence: Confidence::StructuredKey,
        }
    }
    let at_prov = |at: usize| prov(kind, rev, loc(at));

    for m in r.kwarg.find_iter(text) {
        let k = match m.as_str() {
            "enable_thinking" => TemplateKwarg::EnableThinking,
            "reasoning_effort" => TemplateKwarg::ReasoningEffort,
            "preserve_thinking" => TemplateKwarg::PreserveThinking,
            "medium_effort" => TemplateKwarg::MediumEffort,
            _ => TemplateKwarg::ThinkingBudget,
        };
        out.add_kwarg(field(k, at_prov(m.start())));
    }

    let (toggle, at) = if let Some(at) = text.find("enable_thinking") {
        (ThinkingToggle::EnableThinkingKwarg, at)
    } else if let Some(at) = text.find("<|think|>") {
        (ThinkingToggle::SystemTag, at)
    } else if let (Some(_), Some(at)) = (text.find("add_generation_prompt"), text.rfind("<think>"))
    {
        (ThinkingToggle::AlwaysOn, at)
    } else {
        (ThinkingToggle::None, 0)
    };
    out.offer_field(
        |c| &mut c.thinking_toggle,
        field(toggle, at_prov(at)),
        "thinking_toggle",
    );

    let default = match toggle {
        ThinkingToggle::AlwaysOn => Some((ThinkingDefault::Always, at)),
        ThinkingToggle::SystemTag => Some((ThinkingDefault::Off, at)),
        ThinkingToggle::None => None,
        ThinkingToggle::EnableThinkingKwarg => {
            if let Some(c) = r.default_filter.captures(text) {
                let on = c
                    .get(1)
                    .is_some_and(|v| v.as_str().eq_ignore_ascii_case("true"));
                let at = c.get(0).map_or(at, |m| m.start());
                Some((
                    if on {
                        ThinkingDefault::On
                    } else {
                        ThinkingDefault::Off
                    },
                    at,
                ))
            } else if let Some(m) = r.default_on.find(text) {
                Some((ThinkingDefault::On, m.start()))
            } else {
                r.default_off
                    .find(text)
                    .map(|m| (ThinkingDefault::Off, m.start()))
            }
        }
    };
    if let Some((d, at)) = default {
        out.offer_field(
            |c| &mut c.thinking_default,
            field(d, at_prov(at)),
            "thinking_default",
        );
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn rules_compile() {
        assert!(super::rules().is_some());
    }
}
