//! Test support (owner order 2026-12-01): the system-one model is marked by its role in
//! models.roles.json, never by its name or file. The recorded Node scenarios were taken when core
//! still had a name/path rule, so their routing-model rows carried no role. A real install now
//! marks such a model in models.roles.json; this helper does the same for a test: every id, section
//! or model-file name the former rule (`/^laya(?:[_.-]|$)/i` on a name or a path segment) matched
//! gets the persisted legacy role value, merged under any roles the case already sets.
//! The former rule lives here, in test code only, to reproduce those recorded installs.
#![allow(dead_code, clippy::unwrap_used)]

use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

/// The former name rule, on a trimmed value.
pub fn former_token(value: &str) -> bool {
    let v = value
        .trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
        .to_ascii_lowercase();
    v.strip_prefix("laya")
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['_', '.', '-']))
}

/// The former path rule: a segment (without `.gguf`) that the name rule matches.
pub fn former_path(path: &str) -> bool {
    path.split(['/', '\\'])
        .filter(|s| !s.is_empty())
        .any(|seg| {
            let lower = seg.to_ascii_lowercase();
            former_token(match lower.strip_suffix(".gguf") {
                Some(_) => seg.get(..seg.len() - 5).unwrap_or(seg),
                None => seg,
            })
        })
}

const ID_KEYS: [&str; 5] = ["id", "name", "model", "modelId", "model_name"];

fn strings(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.push(s.clone()),
        Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
        Value::Object(o) => o.values().for_each(|x| strings(x, out)),
        _ => {}
    }
}

fn collect(v: &Value, ids: &mut Vec<String>) {
    match v {
        Value::Array(a) => a.iter().for_each(|x| collect(x, ids)),
        Value::Object(o) => {
            let mut inner = Vec::new();
            for (k, x) in o {
                if !ID_KEYS.contains(&k.as_str()) {
                    strings(x, &mut inner);
                }
            }
            let path_hit = inner.iter().any(|s| s.contains('/') && former_path(s));
            for key in ID_KEYS {
                if let Some(Value::String(id)) = o.get(key) {
                    if former_token(id) || path_hit {
                        ids.push(id.clone());
                    }
                }
            }
            o.values().for_each(|x| collect(x, ids));
        }
        Value::String(s) => {
            if former_token(s) {
                ids.push(s.clone());
            }
            // A models.ini text: its sections, by name or by model path.
            if s.contains("\n[") || s.starts_with('[') {
                ini_sections(s, ids);
            }
        }
        _ => {}
    }
}

fn ini_sections(text: &str, ids: &mut Vec<String>) {
    let mut current: Option<String> = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            current = Some(name.to_owned());
            if former_token(name) {
                ids.push(name.to_owned());
            }
        } else if let (Some(name), Some((k, v))) = (&current, line.split_once('=')) {
            if matches!(k.trim(), "model" | "m") && former_path(v.trim()) {
                ids.push(name.clone());
            }
        }
    }
}

/// Writes (or merges into) `dir/models.roles.json`: the legacy role for every id `sources` name as
/// the former rule would have; roles already in the file win.
pub fn mark(dir: &Path, sources: &[&Value]) {
    let mut ids = Vec::new();
    for s in sources {
        collect(s, &mut ids);
    }
    if ids.is_empty() {
        return;
    }
    let file = dir.join("models.roles.json");
    let mut roles: BTreeMap<String, Value> = BTreeMap::new();
    for id in ids {
        roles.insert(id, Value::String("laya".into()));
    }
    if let Ok(text) = std::fs::read_to_string(&file) {
        if let Ok(Value::Object(existing)) = serde_json::from_str::<Value>(&text) {
            for (k, v) in existing {
                roles.insert(k, v);
            }
        }
    }
    std::fs::write(&file, serde_json::to_string(&roles).unwrap()).unwrap();
}

/// [`mark`] for an ini text alone.
pub fn mark_ini(dir: &Path, ini: &str) {
    mark(dir, &[&Value::String(ini.to_owned())]);
}
