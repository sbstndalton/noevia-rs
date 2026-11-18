//! Hostile and conflicting input: every bad field fails closed on its own, caps are checked
//! before parsing, and no card text reaches a record.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod common;
use common::{Card, REV};
use model_card_settings::*;

const MARK: &str = "QA-CARD-TEXT-MARKER";

fn card(readme: Option<&str>, gen: Option<&str>, config: Option<&str>) -> Card {
    Card {
        readme: readme.map(|s| s.as_bytes().to_vec()),
        generation_config: gen.map(|s| s.as_bytes().to_vec()),
        config: config.map(|s| s.as_bytes().to_vec()),
        ..Card::default()
    }
}

fn reasons(s: &CardSettings, field: &str) -> Vec<RejectReason> {
    s.rejected
        .iter()
        .filter(|r| r.field == field)
        .map(|r| r.reason)
        .collect()
}

fn no_card_text(s: &CardSettings) {
    let json = serde_json::to_string(s).unwrap();
    assert!(
        !json.contains(MARK),
        "card text leaked into the record: {json}"
    );
}

#[test]
fn json_fields_fail_closed_one_by_one() {
    let gen = format!(
        r#"{{"do_sample": true, "temperature": "{MARK}", "top_p": 0.9, "top_k": 1.5, "min_p": -0.1,
            "presence_penalty": 1e300, "repetition_penalty": 0, "max_new_tokens": -5}}"#
    );
    let s = card(None, Some(&gen), None).parse();
    assert_eq!(
        reasons(&s, "default/temperature"),
        [RejectReason::WrongType]
    );
    assert_eq!(reasons(&s, "default/top_k"), [RejectReason::NotInteger]);
    assert_eq!(reasons(&s, "default/min_p"), [RejectReason::OutOfRange]);
    assert_eq!(
        reasons(&s, "default/presence_penalty"),
        [RejectReason::OutOfRange]
    );
    assert_eq!(
        reasons(&s, "default/repetition_penalty"),
        [RejectReason::OutOfRange]
    );
    assert_eq!(
        reasons(&s, "default/max_output_tokens"),
        [RejectReason::OutOfRange]
    );
    // The one good value is still used.
    assert_eq!(s.modes[&Mode::DEFAULT].get(Knob::TopP), Some(0.9));
    assert_eq!(s.modes[&Mode::DEFAULT].values.len(), 1);
    no_card_text(&s);

    let cfg = r#"{"max_position_embeddings": "big", "num_nextn_predict_layers": -1,
                  "rope_scaling": {"rope_type": "yarn", "factor": 1e9}}"#;
    let s = card(None, None, Some(cfg)).parse();
    assert_eq!(reasons(&s, "native_context"), [RejectReason::WrongType]);
    assert_eq!(reasons(&s, "mtp_layers"), [RejectReason::OutOfRange]);
    assert_eq!(
        reasons(&s, "rope_scaling.factor"),
        [RejectReason::OutOfRange]
    );
    assert!(s.native_context.is_none() && s.mtp_layers.is_none() && s.rope_scaling.is_none());

    let s = card(None, None, Some(r#"{"max_position_embeddings": 1e300}"#)).parse();
    assert_eq!(reasons(&s, "native_context"), [RejectReason::OutOfRange]);
}

#[test]
fn invalid_json_is_skipped_others_still_read() {
    let deep = format!("{}1{}", "[".repeat(10_000), "]".repeat(10_000));
    for bad in [
        "{\"temperature\": NaN}",
        "{\"temperature\": Infinity}",
        "[1, 2]",
        deep.as_str(),
        "{\"a\": ",
    ] {
        let s = card(Some("temperature=0.5\n"), Some(bad), None).parse();
        assert_eq!(s.skipped.len(), 1, "{}", bad.get(..20).unwrap_or(bad));
        assert!(matches!(
            s.skipped[0].reason,
            SkipReason::InvalidJson | SkipReason::NotAnObject
        ));
        assert_eq!(s.modes[&Mode::DEFAULT].get(Knob::Temperature), Some(0.5));
    }
}

#[test]
fn greedy_generation_config_is_not_sampling() {
    let s = card(
        None,
        Some(r#"{"do_sample": false, "temperature": 0.6}"#),
        None,
    )
    .parse();
    assert_eq!(s.skipped[0].reason, SkipReason::NotSampling);
    assert!(s.modes.is_empty());
    let s = card(None, Some(r#"{"num_beams": 4, "temperature": 0.6}"#), None).parse();
    assert_eq!(s.skipped[0].reason, SkipReason::NotSampling);
}

#[test]
fn body_values_fail_closed_one_by_one() {
    let body = format!(
        "{MARK}: temperature=1e999, top_k=99999999999999999999, min_p=-3, top_p=0.9, top_k=2.5\n"
    );
    let s = card(Some(&body), None, None).parse();
    assert_eq!(
        reasons(&s, "default/temperature"),
        [RejectReason::NotFinite]
    );
    assert_eq!(
        reasons(&s, "default/top_k"),
        [RejectReason::OutOfRange, RejectReason::NotInteger]
    );
    assert_eq!(reasons(&s, "default/min_p"), [RejectReason::OutOfRange]);
    assert_eq!(s.modes[&Mode::DEFAULT].get(Knob::TopP), Some(0.9));
    no_card_text(&s);
}

#[test]
fn caps_are_checked_before_parsing() {
    // Over the cap and not UTF-8: refused as too large, so nothing looked inside.
    let mut big = vec![0xffu8; MAX_CARD_BYTES + 1];
    big[0] = b't';
    let c = Card {
        readme: Some(big),
        ..Card::default()
    };
    assert_eq!(c.parse().skipped[0].reason, SkipReason::TooLarge);
    let c = Card {
        generation_config: Some(vec![b' '; MAX_JSON_BYTES + 1]),
        ..Card::default()
    };
    assert_eq!(c.parse().skipped[0].reason, SkipReason::TooLarge);
    let c = Card {
        chat_template: Some(vec![b' '; MAX_TEMPLATE_BYTES + 1]),
        ..Card::default()
    };
    assert_eq!(c.parse().skipped[0].reason, SkipReason::TooLarge);
    // A template inside tokenizer_config.json is capped too.
    let tpl = format!("enable_thinking {}", " ".repeat(MAX_TEMPLATE_BYTES));
    let tc = serde_json::json!({ "chat_template": tpl }).to_string();
    assert!(tc.len() <= MAX_JSON_BYTES);
    let c = Card {
        tokenizer_config: Some(tc.into_bytes()),
        ..Card::default()
    };
    let s = c.parse();
    assert_eq!(s.skipped[0].reason, SkipReason::TooLarge);
    assert!(s.thinking_toggle.is_none());
    // Exactly at the cap is read.
    let mut at = b"temperature=0.3\n".to_vec();
    at.resize(MAX_CARD_BYTES, b' ');
    let s = Card {
        readme: Some(at),
        ..Card::default()
    }
    .parse();
    assert!(s.skipped.is_empty());
    assert_eq!(s.modes[&Mode::DEFAULT].get(Knob::Temperature), Some(0.3));
}

#[test]
fn non_utf8_and_unpinned_sources_are_skipped() {
    let c = Card {
        readme: Some(b"temperature=0.5 \xff\xfe".to_vec()),
        config: Some(br#"{"max_position_embeddings": 4096}"#.to_vec()),
        ..Card::default()
    };
    let s = c.parse();
    assert_eq!(
        s.skipped,
        [Skip {
            source: SourceKind::Readme,
            reason: SkipReason::NotUtf8
        }]
    );
    assert_eq!(s.native_context.as_ref().unwrap().value, 4096);
    for rev in [
        "main",
        "0123456",
        "0123456789abcdef0123456789abcdef0123456z",
        "",
    ] {
        let s = Card::load("four-sets").parse_at(rev);
        assert!(s.modes.is_empty() && s.native_context.is_none(), "{rev}");
        assert!(s
            .skipped
            .iter()
            .all(|k| k.reason == SkipReason::UnpinnedRevision));
    }
    assert!(is_pinned_revision(REV));
}

#[test]
fn deep_or_odd_front_matter_is_dropped_body_still_read() {
    let mut fm = String::from("---\n");
    for i in 0..200 {
        fm.push_str(&" ".repeat(i));
        fm.push_str("k:\n");
    }
    fm.push_str("---\ntemperature=0.4\n");
    let s = card(Some(&fm), None, None).parse();
    assert_eq!(s.skipped[0].reason, SkipReason::FrontMatterTooDeep);
    assert_eq!(s.modes[&Mode::DEFAULT].get(Knob::Temperature), Some(0.4));

    let s = card(Some("---\nlicense: x\ntemperature=0.4\n"), None, None).parse();
    assert_eq!(s.skipped[0].reason, SkipReason::FrontMatterUnterminated);
    assert_eq!(s.modes[&Mode::DEFAULT].get(Knob::Temperature), Some(0.4));

    // Anchors, aliases, flow maps and wrong types are not followed.
    let odd = format!(
        "---\nbase: &a {{temperature: 9}}\ninference:\n  parameters:\n    temperature: *a\n    top_p: {MARK}\n    top_k: .nan\n    min_p: 0.05\n---\n"
    );
    let s = card(Some(&odd), None, None).parse();
    assert_eq!(
        reasons(&s, "default/temperature"),
        [RejectReason::WrongType]
    );
    assert_eq!(reasons(&s, "default/top_p"), [RejectReason::WrongType]);
    assert_eq!(reasons(&s, "default/top_k"), [RejectReason::WrongType]);
    let m = &s.modes[&Mode::DEFAULT].values[&Knob::MinP];
    assert_eq!(
        (m.value, m.confidence, &m.provenance.locator),
        (0.05, Confidence::FrontMatter, &Locator::Line(8))
    );
    no_card_text(&s);
}

#[test]
fn structured_beats_front_matter_beats_body() {
    let readme = "---\ninference:\n  parameters:\n    temperature: 0.7\n    top_k: 30\n---\n# Card\nRecommended: temperature=0.6, top_k=10, top_p=0.9\n";
    let gen = r#"{"temperature": 0.8}"#;
    let s = card(Some(readme), Some(gen), None).parse();
    let d = &s.modes[&Mode::DEFAULT];
    assert_eq!(d.get(Knob::Temperature), Some(0.8));
    assert_eq!(d.get(Knob::TopK), Some(30.0));
    assert_eq!(d.get(Knob::TopP), Some(0.9));
    let t: Vec<_> = s
        .conflicts
        .iter()
        .filter(|c| c.what == "default/temperature")
        .collect();
    assert_eq!(t.len(), 2);
    assert!(t
        .iter()
        .all(|c| c.kept.source == SourceKind::GenerationConfig && c.kept_value == "0.8"));
    assert_eq!(t[0].dropped.locator, Locator::Line(4));
    assert_eq!(
        (t[1].dropped.locator.clone(), t[1].dropped_value.as_str()),
        (Locator::Line(8), "0.6")
    );
    let k: Vec<_> = s
        .conflicts
        .iter()
        .filter(|c| c.what == "default/top_k")
        .collect();
    assert_eq!(
        (
            k.len(),
            k[0].kept_value.as_str(),
            k[0].dropped_value.as_str()
        ),
        (1, "30", "10")
    );

    // config.json beats the body's context sentence.
    let s = card(
        Some("Context: 32K tokens natively.\n"),
        None,
        Some(r#"{"max_position_embeddings": 131072}"#),
    )
    .parse();
    assert_eq!(s.native_context.as_ref().unwrap().value, 131_072);
    assert_eq!(s.conflicts[0].dropped_value, "32768");
}

#[test]
fn rope_scaling_sets_native_and_max_context() {
    let cfg = r#"{"max_position_embeddings": 262144, "rope_scaling": {"rope_type": "yarn", "factor": 4.0, "original_max_position_embeddings": 65536}}"#;
    let s = card(None, None, Some(cfg)).parse();
    assert_eq!(s.native_context.as_ref().unwrap().value, 65_536);
    assert_eq!(s.max_context.as_ref().unwrap().value, 262_144);
    assert_eq!(s.rope_scaling.as_ref().unwrap().value.kind, RopeKind::Yarn);
    let s = card(
        None,
        None,
        Some(r#"{"max_position_embeddings": 8192, "rope_scaling": {"type": "default"}}"#),
    )
    .parse();
    assert_eq!(
        (
            s.native_context.unwrap().value,
            s.max_context.unwrap().value
        ),
        (8192, 8192)
    );
    assert!(s.rope_scaling.is_none());
}

#[test]
fn template_is_scanned_not_run() {
    let tpl = format!(
        "{{{{ raise_exception('{MARK}') }}}}{{% for i in range(999999999) %}}{{% for j in range(999999999) %}}{{% endfor %}}{{% endfor %}}\n{{%- if enable_thinking is defined and enable_thinking is false %}}<think></think>{{% endif %}}"
    );
    let list = serde_json::json!({ "chat_template": [{"name": "tool_use", "template": "x"}, {"name": "default", "template": tpl}] });
    let c = Card {
        tokenizer_config: Some(list.to_string().into_bytes()),
        ..Card::default()
    };
    let s = c.parse();
    assert_eq!(
        s.thinking_toggle.as_ref().unwrap().value,
        ThinkingToggle::EnableThinkingKwarg
    );
    assert_eq!(
        s.thinking_default.as_ref().unwrap().value,
        ThinkingDefault::On
    );
    assert_eq!(
        s.thinking_toggle.as_ref().unwrap().provenance.locator,
        Locator::Key("chat_template".into())
    );
    no_card_text(&s);

    let c = Card {
        tokenizer_config: Some(br#"{"chat_template": 7}"#.to_vec()),
        ..Card::default()
    };
    assert_eq!(
        reasons(&c.parse(), "chat_template"),
        [RejectReason::WrongType]
    );
    let c = Card {
        chat_template: Some(b"{{ messages }}".to_vec()),
        ..Card::default()
    };
    let s = c.parse();
    assert_eq!(
        s.thinking_toggle.as_ref().unwrap().value,
        ThinkingToggle::None
    );
    assert!(!s.can_think());
    assert!(!s.recommended().reasoning);
}

#[test]
fn engine_flags_are_allowlisted_and_checked() {
    let readme = format!("```\nllama-server --{MARK} 1 --top-k -4 -fa maybe --ctx-size=4096 --temp 0.6 --rm-rf / -ngl 99 --flash-attn\n```\n");
    let s = card(Some(&readme), None, None).parse();
    let kept: Vec<_> = s
        .engine_flags
        .iter()
        .map(|f| f.value.describe_for_test())
        .collect();
    assert_eq!(kept, ["--ctx-size 4096", "--temp 0.6", "--n-gpu-layers 99"]);
    assert_eq!(
        reasons(&s, "engine_flag --top-k"),
        [RejectReason::OutOfRange]
    );
    assert_eq!(
        reasons(&s, "engine_flag --flash-attn"),
        [RejectReason::WrongType, RejectReason::MissingValue]
    );
    no_card_text(&s);
}

#[test]
fn records_are_bounded() {
    let mut body = String::new();
    for i in 0..500 {
        body.push_str(&format!("temperature={}.{:03}\n", i % 2, i));
        body.push_str(&format!("`--temp {}.{:03}`\n", i % 2, i));
        body.push_str("temperature=9\n");
    }
    let s = card(Some(&body), None, None).parse();
    assert_eq!(s.conflicts.len(), MAX_RECORDS);
    assert_eq!(s.rejected.len(), MAX_RECORDS);
    assert!(s.truncated);
}

trait DescribeForTest {
    fn describe_for_test(&self) -> String;
}
impl DescribeForTest for EngineFlag {
    fn describe_for_test(&self) -> String {
        match &self.value {
            Some(v) => format!("{} {v}", self.name),
            None => self.name.to_string(),
        }
    }
}
