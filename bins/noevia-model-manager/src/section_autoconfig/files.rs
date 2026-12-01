//! The file part of the route, before the child is asked anything: the system routing role check
//! (the services ini module's role check), the section's model file (`helpers._resolve_section_gguf`), its header
//! summary (`gguf_meta.summarize_path`) and its size (the folder's model parts when it sits in one).
use super::render;
use crate::draft_heads::{normal, stat, stat_file};
use crate::model_detail::{hit_read_bound, is_file, stems_present, Watched};
use crate::model_updates::{companion, exists, inside, listing, read_ini, Stop};
use crate::sections::role::{is_system_routing_role, LEGACY_SYSTEM_ROUTING_ROLE};
use crate::sections::{access::Root, ini, Budget, Error as WalkError};
use std::path::{Path, PathBuf};

/// The error code of the route's answer for a system-one section: an API contract that predates the
/// rename (renamed with the API-field aliases, not here). It is built from the persisted legacy role
/// value, never matched against a model name.
fn routing_code() -> String {
    format!("{LEGACY_SYSTEM_ROUTING_ROLE}_section")
}
/// Largest roles file read (Python reads any size; a larger one refuses).
const ROLES_CAP: u64 = 1024 * 1024;

/// What the file part found.
pub(super) enum Part {
    /// The route's answer already (200): the routing role, no model file, an unreadable header.
    Answer(Vec<u8>),
    Located(Box<Located>),
}

/// The section's model file, read.
pub(super) struct Located {
    /// The canonical models folder the file was found in.
    pub base: PathBuf,
    /// `model_rel`: the container path the backend server is given, or "" for a flat layout.
    pub model_rel: String,
    /// `rel`: `ini.section_file_rel(name)`.
    pub rel: Option<String>,
    pub file_size: u128,
    pub summary: gguf::Json,
}

fn error_body(message: &str, code: Option<&str>) -> Vec<u8> {
    let mut out = String::from("{\"error\":");
    render::string(&mut out, message);
    if let Some(code) = code {
        out.push_str(",\"code\":");
        render::string(&mut out, code);
    }
    out.push('}');
    out.into_bytes()
}

/// The answer for a section with the system routing role (the wording is the route's own; it names
/// the role, never a model).
fn routing_answer(name: &str) -> Vec<u8> {
    error_body(
        &format!(
            "'{name}' is the system-one model. It runs as its own service, so llama.cpp \
             auto-configuration does not apply to it."
        ),
        Some(&routing_code()),
    )
}

/// A small file read without blocking on a FIFO: `None` when missing; the error kind otherwise.
fn read_small(path: &Path, cap: u64) -> Result<Option<Vec<u8>>, Stop> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        // Any other OSError reading the file: `read_roles` logs it and uses no roles.
        Err(_) => return Ok(Some(Vec::new())),
    };
    let meta = file.metadata().map_err(|_| Stop::Refused)?;
    if meta.is_dir() {
        return Ok(Some(Vec::new()));
    }
    if !meta.is_file() {
        return Err(Stop::Refused);
    }
    let mut bytes = Vec::new();
    file.take(cap + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Stop::Refused)?;
    if bytes.len() as u64 > cap {
        return Err(Stop::Refused);
    }
    Ok(Some(bytes))
}

/// `ini.read_roles()`: section id -> lower-cased role (a missing or unusable file is no roles;
/// text that is not UTF-8 raises, as `read_text` does).
fn read_roles(path: &Path) -> Result<Vec<(String, String)>, Stop> {
    use model_files::json::Value;
    let Some(bytes) = read_small(path, ROLES_CAP)? else {
        return Ok(Vec::new());
    };
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    let text = String::from_utf8(bytes).map_err(|_| Stop::Failed)?;
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let Ok(Value::Obj(pairs)) = model_files::json::parse(&text) else {
        return Ok(Vec::new());
    };
    let mut out: Vec<(String, String)> = Vec::new();
    for (k, v) in pairs {
        // dict(): a repeated key keeps its first place and its last value.
        let value = match &v {
            Value::Str(s) if !ini::strip(s).is_empty() => Some(ini::strip(s).to_lowercase()),
            _ => None,
        };
        let pos = out.iter().position(|(key, _)| *key == k);
        match (pos, value) {
            (Some(i), Some(val)) => {
                if let Some(slot) = out.get_mut(i) {
                    slot.1 = val;
                }
            }
            (Some(i), None) => {
                out.remove(i);
            }
            (None, Some(val)) => out.push((k, val)),
            (None, None) => {}
        }
    }
    Ok(out)
}

/// The role check: the system routing role from `models.roles.json` (the role name or the persisted
/// legacy value, until phase 3 of noevia#2093). A section without a role is not a system-one section,
/// whatever its name or model path (owner order 2026-12-01: no model names in logic).
fn routing_section(parsed: &ini::Ini, ini_path: &Path, name: &str) -> Result<bool, Stop> {
    if name == "*" || !parsed.names().any(|n| n == name) {
        return Ok(false);
    }
    let roles = read_roles(&ini_path.with_file_name("models.roles.json"))?;
    Ok(roles
        .iter()
        .find(|(k, _)| k == name)
        .is_some_and(|(_, role)| is_system_routing_role(role)))
}

/// `PurePosixPath(name).suffix` (Python 3.12).
fn suffix(name: &str) -> &str {
    match name.rfind('.') {
        Some(i) if 0 < i && i + 1 < name.len() => name.get(i..).unwrap_or_default(),
        _ => "",
    }
}

/// Opens `rel` inside the models folder, following an absolute link only when its target stays
/// inside; `None` when it does not exist.
pub(super) fn open_file(
    root: &Root,
    base: &Path,
    rel: &str,
) -> Result<Option<std::fs::File>, Stop> {
    let rel = normal(rel)?;
    let mut budget = Budget::default();
    match root.file(&rel, false, &mut budget) {
        Ok(found) => Ok(found),
        Err(_) => {
            if inside(base, &rel)?.is_none() {
                return Ok(None);
            }
            let target = std::fs::canonicalize(base.join(&rel)).map_err(|_| Stop::Refused)?;
            if !target.starts_with(base) {
                return Err(Stop::Refused);
            }
            match std::fs::File::open(&target) {
                Ok(file) if file.metadata().is_ok_and(|m| m.is_file()) => Ok(Some(file)),
                _ => Err(Stop::Refused),
            }
        }
    }
}

fn finite(value: &gguf::Value) -> bool {
    match value {
        gguf::Value::Float(f) => f.is_finite(),
        gguf::Value::List(values) => values.iter().all(finite),
        gguf::Value::ArraySummary { sample, .. } => sample.iter().all(finite),
        _ => true,
    }
}

/// The file part for section `name`.
pub(super) fn locate(
    models: &Path,
    ini_path: &Path,
    name: &str,
    open: fn(&Path) -> Result<Root, WalkError>,
) -> Result<Part, Stop> {
    locate_mode(models, ini_path, name, open, true)
}

/// Chart estimates resolve the same file, without the route's role refusal or folder sum.
#[cfg(feature = "native-backends")]
pub(super) fn locate_prediction(
    models: &Path,
    ini_path: &Path,
    name: &str,
    open: fn(&Path) -> Result<Root, WalkError>,
) -> Result<Part, Stop> {
    locate_mode(models, ini_path, name, open, false)
}

fn locate_mode(
    models: &Path,
    ini_path: &Path,
    name: &str,
    open: fn(&Path) -> Result<Root, WalkError>,
    route: bool,
) -> Result<Part, Stop> {
    let parsed = read_ini(ini_path)?;
    if let Some((_, parsed)) = &parsed {
        if route && routing_section(parsed, ini_path, name)? {
            return Ok(Part::Answer(routing_answer(name)));
        }
    }
    let no_file = || {
        Part::Answer(error_body(
            &format!("No model file found for '{name}'."),
            None,
        ))
    };
    let explicit = match &parsed {
        Some((_, parsed)) => parsed
            .items(name, &mut Budget::default())
            .map_err(|_| Stop::Refused)?
            .unwrap_or_default()
            .iter()
            .rev()
            .find(|(k, _)| k == "model")
            .map(|(_, v)| ini::strip(v).to_owned())
            .unwrap_or_default(),
        None => String::new(),
    };
    // A missing models folder (or a file in its place) holds no model file for any section.
    let Some(true) = exists(models)? else {
        return Ok(no_file());
    };
    let base = std::fs::canonicalize(models).map_err(|_| Stop::Refused)?;
    let root = open(&base).map_err(|_| Stop::Refused)?;
    let checked = |rel: &str| -> Result<bool, Stop> {
        if rel.contains('\0') {
            return Ok(false); // pathlib's is_file() is False for an embedded NUL
        }
        is_file(&root, &base, rel).ok_or(Stop::Refused)
    };
    // `ini.section_file_rel(name)`.
    let mut rel: Option<String> = None;
    if !explicit.is_empty() {
        let candidate = explicit.replacen("/models/", "", 1);
        let candidate = candidate.trim_start_matches('/');
        if checked(candidate)? {
            rel = Some(candidate.to_owned());
        }
    }
    if rel.is_none() {
        let found = listing(&root, &base)?;
        rel = stems_present(&found)?.get(name).cloned();
    }
    // `helpers._resolve_section_gguf(name)`.
    let mut model_rel = String::new();
    let gguf_rel = match &rel {
        Some(r) if !explicit.is_empty() && !r.is_empty() && checked(r)? => {
            if r.contains('/') {
                model_rel.clone_from(&explicit);
            }
            r.clone()
        }
        Some(r) if r.contains('/') => {
            let folder = r.rsplit_once('/').map_or("", |(d, _)| d);
            if !crate::draft_heads::is_dir(&root, &base, folder)? {
                return Ok(no_file());
            }
            let entries = root
                .entries_unless_denied(&normal(folder)?, &mut Budget::default())
                .map_err(|_| Stop::Refused)?
                .ok_or(Stop::Failed)?; // iterdir() raises PermissionError: unhandled
            let mut ggufs: Vec<String> = Vec::new();
            for entry in entries {
                let path = format!("{}/{}", normal(folder)?, entry.name);
                if suffix(&entry.name).to_lowercase() == ".gguf" && stat_file(&root, &base, &path)?
                {
                    ggufs.push(entry.name);
                }
            }
            ggufs.sort();
            let main = ggufs
                .iter()
                .find(|n| !n.to_lowercase().contains("mmproj"))
                .or(ggufs.first());
            let Some(file) = main else {
                return Ok(no_file());
            };
            model_rel = format!("/models/{folder}/{file}");
            format!("{}/{file}", normal(folder)?)
        }
        Some(r) => r.clone(),
        None => format!("{name}.gguf"),
    };
    if !checked(&gguf_rel)? {
        return Ok(no_file());
    }
    let Some(file) = open_file(&root, &base, &gguf_rel)? else {
        return Err(Stop::Refused); // vanished: Python's FileNotFoundError text is not reproduced
    };
    let mut reader = Watched {
        inner: file,
        failed: false,
    };
    let parsed_header = gguf::read_raw_stream(&mut reader);
    if reader.failed {
        return Err(Stop::Refused); // an OSError's text is not reproduced
    }
    let raw = match parsed_header {
        Ok(raw) => raw,
        Err(e) => {
            return Ok(Part::Answer(error_body(
                &format!("Could not read the model file: {}", e.0),
                None,
            )))
        }
    };
    if hit_read_bound(&raw) || !raw.values().all(finite) {
        return Err(Stop::Refused);
    }
    // Which Python exception a summarize() failure would be is unknown here.
    let summary = gguf::summarize(&raw).map_err(|_| Stop::Refused)?;
    drop(raw);
    let mut file_size = u128::from(stat(&root, &base, &gguf_rel)?.ok_or(Stop::Refused)?.len());
    if route && rel.as_deref().is_some_and(|r| r.contains('/')) {
        if let Some(sum) = folder_parts(&root, &base, &gguf_rel)? {
            file_size = sum;
        }
    }
    Ok(Part::Located(Box::new(Located {
        base,
        model_rel,
        rel,
        file_size,
        summary,
    })))
}

/// The sizes of the model parts beside `gguf_rel` (every `.gguf` that is not a companion), or
/// `None` where Python's `OSError` keeps the single file's size.
fn folder_parts(root: &Root, base: &Path, gguf_rel: &str) -> Result<Option<u128>, Stop> {
    let rel = normal(gguf_rel)?;
    let folder = rel.rsplit_once('/').map_or(".", |(d, _)| d);
    let Some(entries) = root
        .entries_unless_denied(folder, &mut Budget::default())
        .map_err(|_| Stop::Refused)?
    else {
        return Ok(None);
    };
    let mut sum: u128 = 0;
    for entry in entries {
        let path = if folder == "." {
            entry.name.clone()
        } else {
            format!("{folder}/{}", entry.name)
        };
        let Some(meta) = stat(root, base, &path)? else {
            continue;
        };
        if meta.is_file()
            && suffix(&entry.name).to_lowercase() == ".gguf"
            && !companion(&entry.name)
        {
            sum = sum.saturating_add(u128::from(meta.len()));
        }
    }
    Ok(Some(sum))
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing
    )]
    use super::*;

    /// `routing_section` for `name` in a models folder built from `ini_text` and `roles`.
    fn routing(ini_text: &str, roles: Option<&str>, name: &str) -> bool {
        let dir = tempfile::tempdir().unwrap();
        let ini_path = dir.path().join("models.ini");
        std::fs::write(&ini_path, ini_text).unwrap();
        if let Some(roles) = roles {
            std::fs::write(dir.path().join("models.roles.json"), roles).unwrap();
        }
        let parsed = ini::Ini::parse(ini_text, &mut Budget::default()).unwrap();
        matches!(routing_section(&parsed, &ini_path, name), Ok(true))
    }

    const PLAIN: &str = "[a]\nctx-size = 1\n";

    #[test]
    fn the_role_name_is_the_system_routing_role() {
        assert!(routing(PLAIN, Some(r#"{"a": "system-routing"}"#), "a"));
        // The reader strips and lower-cases the value, as for the legacy key.
        assert!(routing(PLAIN, Some(r#"{"a": " System-Routing "}"#), "a"));
    }

    #[test]
    fn the_legacy_key_is_still_the_system_routing_role() {
        let legacy = format!(r#"{{"a": "{LEGACY_SYSTEM_ROUTING_ROLE}"}}"#);
        assert!(routing(PLAIN, Some(&legacy), "a"));
    }

    #[test]
    fn an_unrelated_role_is_not_the_system_routing_role() {
        for role in ["chat", "system-routing-x", "routing", "system_routing"] {
            let roles = format!(r#"{{"a": "{role}"}}"#);
            assert!(!routing(PLAIN, Some(&roles), "a"), "{role}");
        }
        // Another section's role does not carry over, and no roles file is no role.
        assert!(!routing(
            "[a]\n\n[b]\n",
            Some(r#"{"b": "system-routing"}"#),
            "a"
        ));
        assert!(!routing(PLAIN, None, "a"));
    }

    #[test]
    fn only_a_role_marks_a_section_never_its_name_or_model_path() {
        // Without a role no name or path is a system-one section (owner order 2026-12-01).
        for (ini_text, name) in [
            ("[laya-x]\nctx-size = 1\n", "laya-x"),
            (
                "[laya_multilingual_f16]\nctx-size = 1\n",
                "laya_multilingual_f16",
            ),
            ("[syn]\nmodel = /models/laya_x.gguf\n", "syn"),
        ] {
            assert!(!routing(ini_text, None, name), "{name}");
            let chat = format!(r#"{{"{name}": "chat"}}"#);
            assert!(!routing(ini_text, Some(&chat), name), "{name}");
            let routed = format!(r#"{{"{name}": "system-routing"}}"#);
            assert!(routing(ini_text, Some(&routed), name), "{name}");
        }
        // Any section can be the system-one model through its role.
        assert!(routing(
            "[syn-any]\nctx-size = 1\n",
            Some(r#"{"syn-any": "system-routing"}"#),
            "syn-any"
        ));
    }

    #[test]
    fn the_answer_keeps_the_error_code_and_names_no_model() {
        // The error code is the route's own contract, whichever key the roles file uses.
        let body = String::from_utf8(routing_answer("a")).unwrap();
        assert!(body.contains(r#""code":"laya_section""#), "{body}");
        let text = body.replace(r#""code":"laya_section""#, "");
        assert!(!text.to_ascii_lowercase().contains("laya"), "{body}");
        assert!(text.contains("system-one model"), "{body}");
    }
}
