//! The JSON sources: `generation_config.json`, `config.json`, `tokenizer_config.json`.
//! serde_json's own recursion limit bounds nesting; NaN and Infinity are not JSON, so a file
//! carrying them is skipped as invalid.

use crate::{
    prov, CardSettings, Confidence, Field, Knob, Locator, Mode, Provenance, RejectReason, RopeKind,
    RopeScaling, SkipReason, SourceKind, MAX_TEMPLATE_BYTES,
};
use serde_json::{Map, Value};

/// generation_config / front matter key → knob. `repeat_penalty` is the engine's own spelling.
pub(crate) const SAMPLING_KEYS: [(&str, Knob); 8] = [
    ("temperature", Knob::Temperature),
    ("top_p", Knob::TopP),
    ("top_k", Knob::TopK),
    ("min_p", Knob::MinP),
    ("presence_penalty", Knob::PresencePenalty),
    ("repetition_penalty", Knob::RepetitionPenalty),
    ("repeat_penalty", Knob::RepetitionPenalty),
    ("max_new_tokens", Knob::MaxOutputTokens),
];

/// Largest context accepted from a config (16 Mi tokens).
const MAX_CONTEXT: f64 = 16_777_216.0;
/// Keys that count MTP / next-n prediction layers.
const MTP_KEYS: [&str; 4] = [
    "num_nextn_predict_layers",
    "mtp_num_hidden_layers",
    "num_mtp_layers",
    "mtp_num_layers",
];

fn object(out: &mut CardSettings, text: &str, kind: SourceKind) -> Option<Map<String, Value>> {
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(m)) => Some(m),
        Ok(_) => {
            out.skip(kind, SkipReason::NotAnObject);
            None
        }
        Err(_) => {
            out.skip(kind, SkipReason::InvalidJson);
            None
        }
    }
}

pub(crate) fn generation_config(out: &mut CardSettings, text: &str, rev: &str) {
    let kind = SourceKind::GenerationConfig;
    let Some(obj) = object(out, text, kind) else {
        return;
    };
    // transformers ignores the sampling keys when do_sample is false or beams are used.
    let greedy = match obj.get("do_sample") {
        None | Some(Value::Bool(true)) => false,
        Some(_) => true,
    };
    let beams = obj
        .get("num_beams")
        .is_some_and(|v| v.as_f64() != Some(1.0));
    if greedy || beams {
        out.skip(kind, SkipReason::NotSampling);
        return;
    }
    for (key, knob) in SAMPLING_KEYS {
        let Some(v) = obj.get(key) else { continue };
        let p = prov(kind, rev, Locator::Key(key.into()));
        match v.as_f64() {
            Some(n) if v.is_number() => {
                out.offer_knob(Mode::DEFAULT, knob, n, p, Confidence::StructuredKey)
            }
            _ => out.reject(
                &format!("default/{}", knob.name()),
                p,
                RejectReason::WrongType,
            ),
        }
    }
}

/// The value at `key` in the top object or in `text_config` (multimodal configs nest the text model).
fn lookup<'a>(obj: &'a Map<String, Value>, key: &str) -> Option<(&'a Value, String)> {
    if let Some(v) = obj.get(key) {
        return Some((v, key.to_string()));
    }
    obj.get("text_config")
        .and_then(Value::as_object)
        .and_then(|t| t.get(key))
        .map(|v| (v, format!("text_config.{key}")))
}

fn int_in(v: &Value, max: f64) -> Result<u64, RejectReason> {
    let n = v
        .as_f64()
        .filter(|_| v.is_number())
        .ok_or(RejectReason::WrongType)?;
    if !n.is_finite() {
        return Err(RejectReason::NotFinite);
    }
    if n.fract() != 0.0 {
        return Err(RejectReason::NotInteger);
    }
    if !(0.0..=max).contains(&n) {
        return Err(RejectReason::OutOfRange);
    }
    Ok(n as u64)
}

pub(crate) fn config(out: &mut CardSettings, text: &str, rev: &str) {
    let kind = SourceKind::Config;
    let Some(obj) = object(out, text, kind) else {
        return;
    };
    let mut max_pos = None;
    if let Some((v, path)) = lookup(&obj, "max_position_embeddings") {
        let p = prov(kind, rev, Locator::Key(path));
        match int_in(v, MAX_CONTEXT).and_then(|n| {
            if n == 0 {
                Err(RejectReason::OutOfRange)
            } else {
                Ok(n)
            }
        }) {
            Ok(n) => max_pos = Some((n, p)),
            Err(r) => out.reject("native_context", p, r),
        }
    }
    let rope = lookup(&obj, "rope_scaling").or_else(|| lookup(&obj, "rope_parameters"));
    let mut scaling = None;
    if let Some((Value::Object(r), path)) = rope {
        let p = prov(kind, rev, Locator::Key(path));
        let t = r
            .get("rope_type")
            .or_else(|| r.get("type"))
            .and_then(Value::as_str);
        let rk = match t {
            Some("yarn") => Some(RopeKind::Yarn),
            Some("linear") => Some(RopeKind::Linear),
            Some("dynamic") => Some(RopeKind::Dynamic),
            Some("longrope") => Some(RopeKind::Longrope),
            Some("llama3") => Some(RopeKind::Llama3),
            _ => None, // "default", absent or unknown: no scaling claimed
        };
        if let Some(rk) = rk {
            let factor = r
                .get("factor")
                .and_then(|f| f.as_f64().filter(|_| f.is_number()));
            match factor {
                Some(f) if f.is_finite() && f > 1.0 && f <= 64.0 => {
                    let orig = match r.get("original_max_position_embeddings") {
                        None => None,
                        Some(o) => match int_in(o, MAX_CONTEXT) {
                            Ok(n) if n > 0 => Some(n),
                            Ok(_) => {
                                out.reject(
                                    "rope_scaling.original_context",
                                    p.clone(),
                                    RejectReason::OutOfRange,
                                );
                                None
                            }
                            Err(e) => {
                                out.reject("rope_scaling.original_context", p.clone(), e);
                                None
                            }
                        },
                    };
                    scaling = Some((
                        RopeScaling {
                            kind: rk,
                            factor: f,
                            original_context: orig,
                        },
                        p,
                    ));
                }
                Some(f) if !f.is_finite() => {
                    out.reject("rope_scaling.factor", p, RejectReason::NotFinite)
                }
                Some(_) => out.reject("rope_scaling.factor", p, RejectReason::OutOfRange),
                None => out.reject("rope_scaling.factor", p, RejectReason::WrongType),
            }
        }
    }
    match (&scaling, &max_pos) {
        (Some((s, sp)), _) => {
            let native = s.original_context.or(max_pos.as_ref().map(|m| m.0));
            if let Some(native) = native {
                let np = if s.original_context.is_some() {
                    sp.clone()
                } else {
                    max_pos
                        .as_ref()
                        .map(|m| m.1.clone())
                        .unwrap_or_else(|| sp.clone())
                };
                out.offer_field(
                    |c| &mut c.native_context,
                    field(native, np),
                    "native_context",
                );
                let scaled = (native as f64 * s.factor).floor();
                let max = max_pos.as_ref().map_or(0, |m| m.0);
                if scaled <= MAX_CONTEXT {
                    let m = (scaled as u64).max(max);
                    out.offer_field(|c| &mut c.max_context, field(m, sp.clone()), "max_context");
                } else {
                    out.reject("max_context", sp.clone(), RejectReason::OutOfRange);
                }
            }
            out.offer_field(
                |c| &mut c.rope_scaling,
                field(*s, sp.clone()),
                "rope_scaling",
            );
        }
        (None, Some((n, p))) => {
            out.offer_field(
                |c| &mut c.native_context,
                field(*n, p.clone()),
                "native_context",
            );
            out.offer_field(|c| &mut c.max_context, field(*n, p.clone()), "max_context");
        }
        (None, None) => {}
    }
    for key in MTP_KEYS {
        if let Some((v, path)) = lookup(&obj, key) {
            let p = prov(kind, rev, Locator::Key(path));
            match int_in(v, 16.0) {
                Ok(n) => out.offer_field(|c| &mut c.mtp_layers, field(n, p), "mtp_layers"),
                Err(r) => out.reject("mtp_layers", p, r),
            }
        }
    }
}

fn field<T>(value: T, provenance: Provenance) -> Field<T> {
    Field {
        value,
        provenance,
        confidence: Confidence::StructuredKey,
    }
}

pub(crate) fn tokenizer_config(out: &mut CardSettings, text: &str, rev: &str) {
    let kind = SourceKind::TokenizerConfig;
    let Some(obj) = object(out, text, kind) else {
        return;
    };
    let Some(t) = obj.get("chat_template") else {
        return;
    };
    let p = prov(kind, rev, Locator::Key("chat_template".into()));
    // A string, or a list of {name, template}: "default" first, else the first entry.
    let tpl = match t {
        Value::String(s) => Some(s.as_str()),
        Value::Array(list) => {
            let named = |want: Option<&str>| {
                list.iter().find_map(|e| {
                    let e = e.as_object()?;
                    let name = e.get("name").and_then(Value::as_str);
                    if want.is_some() && name != want {
                        return None;
                    }
                    e.get("template").and_then(Value::as_str)
                })
            };
            named(Some("default")).or_else(|| named(None))
        }
        _ => None,
    };
    let Some(tpl) = tpl else {
        out.reject("chat_template", p, RejectReason::WrongType);
        return;
    };
    if tpl.len() > MAX_TEMPLATE_BYTES {
        out.skip(kind, SkipReason::TooLarge);
        return;
    }
    crate::template::scan(out, tpl, kind, rev, Some("chat_template"));
}
