//! Every model row of the ladder's card-settings.tsv is reproduced from a synthetic fixture card
//! written in that card's format (CARD-SETTINGS.md quotes; nothing downloaded).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod common;
use common::Card;
use model_card_settings::{Mode, Reasoning, Task, ThinkingDefault, ThinkingToggle};
use std::collections::BTreeMap;

/// tsv conf prefix → fixture dir.
const ROWS: [(&str, &str); 8] = [
    ("ladder-lfm3-1.7b-", "general-math-sets"),
    ("ladder-qwen35-", "four-sets"),
    ("ladder-qwen36-", "three-sets"),
    ("ladder-qwen38-", "thinking-presence0"),
    ("ladder-flashnext-", "thinking-presence0-quant"),
    ("ladder-gemma4-", "one-set-system-tag"),
    ("ladder-bolt74b-", "table-two-knobs"),
    ("ladder-flint-", "always-thinks"),
];

/// `--flag value` pairs of one tsv column, by flag.
fn flags(col: &str) -> BTreeMap<String, f64> {
    let toks: Vec<&str> = col.split_whitespace().collect();
    assert!(toks.len().is_multiple_of(2), "pairs in {col:?}");
    toks.chunks(2)
        .map(|p| (p[0].to_string(), p[1].parse::<f64>().unwrap()))
        .collect()
}

fn tsv_rows() -> Vec<(String, String, String, String)> {
    let text = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/card-settings.tsv"
    ))
    .unwrap();
    text.lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let c: Vec<&str> = l.split('|').map(str::trim).collect();
            assert_eq!(c.len(), 4, "row {l:?}");
            (c[0].into(), c[1].into(), c[2].into(), c[3].into())
        })
        .collect()
}

#[test]
fn every_tsv_row_is_reproduced() {
    let rows = tsv_rows();
    assert_eq!(
        rows.len(),
        ROWS.len(),
        "a tsv row has no fixture (or a fixture no row)"
    );
    for (prefix, sample, extra, reasoning) in rows {
        let dir = ROWS
            .iter()
            .find(|(p, _)| *p == prefix)
            .map(|(_, d)| *d)
            .unwrap_or_else(|| panic!("no fixture for {prefix}"));
        let s = Card::load(dir).parse();
        assert!(s.rejected.is_empty(), "{dir}: {:?}", s.rejected);
        assert!(s.skipped.is_empty(), "{dir}: {:?}", s.skipped);
        let r = s.recommended();

        let mut got_sample = BTreeMap::new();
        got_sample.insert("--temperature".to_string(), r.temperature.unwrap());
        got_sample.insert("--top-p".to_string(), r.top_p);
        if let Some(p) = r.presence_penalty {
            got_sample.insert("--presence-penalty".to_string(), p);
        }
        assert_eq!(
            got_sample,
            flags(&sample),
            "{prefix} SAMPLE ({dir}, mode {})",
            r.mode.name()
        );

        let mut got_extra = BTreeMap::new();
        got_extra.insert("--top-k".to_string(), r.top_k as f64);
        got_extra.insert("--min-p".to_string(), r.min_p);
        if let Some(p) = r.repeat_penalty {
            got_extra.insert("--repeat-penalty".to_string(), p);
        }
        assert_eq!(got_extra, flags(&extra), "{prefix} EXTRA_SERVER ({dir})");
        assert_eq!(
            if r.reasoning { "on" } else { "off" },
            reasoning,
            "{prefix} REASONING ({dir})"
        );
    }
}

#[test]
fn modes_and_thinking_per_card() {
    let s = Card::load("four-sets").parse();
    let names: Vec<String> = s.modes.keys().map(Mode::name).collect();
    assert_eq!(
        names,
        [
            "default",
            "thinking/general",
            "thinking/coding",
            "non-thinking/general",
            "non-thinking/reasoning"
        ]
    );
    let nt = s.resolved(Mode::new(Reasoning::NonThinking, Some(Task::Reasoning)));
    assert_eq!(nt[&model_card_settings::Knob::TopK], 40.0);
    assert_eq!(nt[&model_card_settings::Knob::PresencePenalty], 2.0);
    assert_eq!(
        s.thinking_toggle.as_ref().unwrap().value,
        ThinkingToggle::EnableThinkingKwarg
    );
    assert_eq!(
        s.thinking_default.as_ref().unwrap().value,
        ThinkingDefault::On
    );
    assert_eq!(s.native_context.as_ref().unwrap().value, 262_144);
    assert_eq!(s.mtp_layers.as_ref().unwrap().value, 1);

    let s = Card::load("general-math-sets").parse();
    let math = s.resolved(Mode::new(Reasoning::Any, Some(Task::Math)));
    assert_eq!(math[&model_card_settings::Knob::Temperature], 1.0);
    assert_eq!(math[&model_card_settings::Knob::TopK], 20.0);

    let s = Card::load("one-set-system-tag").parse();
    assert_eq!(
        s.thinking_default.as_ref().unwrap().value,
        ThinkingDefault::Off
    );
    assert_eq!(s.native_context.as_ref().unwrap().value, 262_144);

    let s = Card::load("always-thinks").parse();
    assert_eq!(
        s.thinking_toggle.as_ref().unwrap().value,
        ThinkingToggle::AlwaysOn
    );
    assert_eq!(
        s.thinking_default.as_ref().unwrap().value,
        ThinkingDefault::Always
    );
    let names: Vec<(&str, Option<String>)> = s
        .engine_flags
        .iter()
        .map(|f| (f.value.name, f.value.value.clone()))
        .collect();
    for want in [
        ("--ctx-size", Some("262144")),
        ("--parallel", Some("1")),
        ("--flash-attn", Some("on")),
        ("--cache-type-k", Some("f16")),
        ("--jinja", None),
        ("--min-p", Some("0")),
    ] {
        assert!(
            names.contains(&(want.0, want.1.map(String::from))),
            "flag {want:?} in {names:?}"
        );
    }

    let s = Card::load("thinking-presence0-quant").parse();
    let lazy = s
        .engine_flags
        .iter()
        .find(|f| f.value.name == "--lazy-mode")
        .unwrap();
    assert_eq!(lazy.value.value.as_deref(), Some("on"));
    assert_eq!(
        lazy.provenance.source,
        model_card_settings::SourceKind::QuantReadme
    );
    assert!(
        !s.engine_flags.iter().any(|f| f.value.name == "-lm"),
        "unlisted flags are not kept"
    );
    let kw: Vec<_> = s.template_kwargs.iter().map(|k| k.value).collect();
    assert!(kw.contains(&model_card_settings::TemplateKwarg::ReasoningEffort));
    assert!(kw.contains(&model_card_settings::TemplateKwarg::PreserveThinking));
}

/// LESSON 2: quality steps use the card's output budget, never a quick-start example.
#[test]
fn output_budget_is_the_card_figure_not_an_example() {
    assert_eq!(
        Card::load("four-sets")
            .parse()
            .recommended()
            .max_output_tokens,
        Some(32_768)
    );
    assert_eq!(
        Card::load("thinking-presence0")
            .parse()
            .recommended()
            .max_output_tokens,
        Some(131_072)
    );
    assert_eq!(
        Card::load("always-thinks")
            .parse()
            .recommended()
            .max_output_tokens,
        Some(32_768)
    );
    // Quick-start `max_new_tokens=2048` / `max_new_tokens=1024` / `max_tokens=16384` are examples.
    for dir in ["general-math-sets", "one-set-system-tag", "table-two-knobs"] {
        assert_eq!(
            Card::load(dir).parse().recommended().max_output_tokens,
            None,
            "{dir}"
        );
    }
}

/// LESSON 1: top_k, min_p and the repeat penalty go under the engine's own request keys and
/// server flags; OpenAI-style client SDKs drop them silently.
#[test]
fn native_fields_carry_top_k_min_p_repeat_penalty() {
    let r = Card::load("general-math-sets").parse().recommended();
    let body: BTreeMap<&str, f64> = r.native_request_fields().into_iter().collect();
    assert_eq!(body["top_k"], 50.0);
    assert_eq!(body["min_p"], 0.0);
    assert_eq!(body["repeat_penalty"], 1.1);
    assert!(
        !body.contains_key("repetition_penalty"),
        "the engine reads repeat_penalty"
    );
    let flags = r.server_flags();
    for (f, v) in [
        ("--top-k", "50"),
        ("--min-p", "0"),
        ("--repeat-penalty", "1.1"),
        ("--temp", "0.1"),
    ] {
        let at = flags
            .iter()
            .position(|x| x == f)
            .unwrap_or_else(|| panic!("{f} in {flags:?}"));
        assert_eq!(flags[at + 1], v);
    }
    let r = Card::load("four-sets").parse().recommended();
    let body: BTreeMap<&str, f64> = r.native_request_fields().into_iter().collect();
    assert_eq!(body["n_predict"], 32_768.0);
    assert_eq!(body["presence_penalty"], 1.5);
}

#[test]
fn provenance_is_recorded() {
    let s = Card::load("general-math-sets").parse();
    let d = &s.modes[&Mode::DEFAULT].values[&model_card_settings::Knob::Temperature];
    assert_eq!(
        d.provenance.source,
        model_card_settings::SourceKind::GenerationConfig
    );
    assert_eq!(d.provenance.revision, common::REV);
    assert_eq!(
        d.provenance.locator,
        model_card_settings::Locator::Key("temperature".into())
    );
    assert_eq!(d.confidence, model_card_settings::Confidence::StructuredKey);
    let g = &s.modes[&Mode::new(Reasoning::Any, Some(Task::General))].values
        [&model_card_settings::Knob::TopK];
    assert_eq!(g.provenance.source, model_card_settings::SourceKind::Readme);
    assert_eq!(g.provenance.locator, model_card_settings::Locator::Line(11));
    assert_eq!(g.confidence, model_card_settings::Confidence::BodyPattern);
}
