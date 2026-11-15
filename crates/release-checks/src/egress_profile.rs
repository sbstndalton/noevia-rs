//! noevia `deploy/tools/check-egress-native-profile.py [--project-root DIR] < rendered.json`: the rendered Compose
//! (`docker compose config --format json`) native-egress profile: isolation, web/native pairing and key ownership.
//! A source/profile check only, never a runtime qualification.
//!
//! Each rule is the Python one in its order, with Python's value semantics where they decide a verdict: `==`
//! across numbers and booleans (`True == 1`), `in` over a list (equality), an object (its keys) or a string (a
//! substring), `str()` of a value, `is True` / `is False` (JSON booleans only), truthiness, `Path.resolve()`
//! (symlinks followed, missing parts kept). A rule's refusal is the script's text after
//! `native egress profile rejected: `; a missing key is Python's `KeyError` text (`'key'`).
//!
//! Where Python would raise something else (`AttributeError`, `TypeError`: a value of the wrong shape) the script
//! exits 1 with a traceback or Python's own message; this exits 1 with its own message ([`Fail::Shape`]): the same
//! verdict, other words. Stricter, by design: JSON that Python's `json` reads but RFC 8259 does not (`NaN`,
//! `Infinity`) is refused as unreadable input.

use serde_json::{Map, Value};
use std::collections::VecDeque;
use std::path::{Component, Path, PathBuf};

/// The key directory both containers mount.
pub const TARGET: &str = "/run/noevia-egress-control";
/// The script's pass line.
pub const PASS: &str =
    "native egress profile pairing/isolation PASS (runtime readiness not tested)";

/// Why a profile is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fail {
    /// A rule's `ValueError(reason)`.
    Rule(&'static str),
    /// A `KeyError`: the missing key.
    Key(String),
    /// A value of a shape Python would raise on (`TypeError`, `AttributeError`), described.
    Shape(String),
    /// The input is not JSON.
    Input(String),
}

impl Fail {
    /// The line the script prints on stderr (exit 1).
    pub fn line(&self) -> String {
        match self {
            Fail::Rule(r) => format!("native egress profile rejected: {r}"),
            Fail::Key(k) => format!("native egress profile rejected: {}", py_repr_str(k)),
            Fail::Shape(s) | Fail::Input(s) => format!("native egress profile rejected: {s}"),
        }
    }
}

type R<T> = Result<T, Fail>;

fn require(ok: bool, reason: &'static str) -> R<()> {
    if ok {
        Ok(())
    } else {
        Err(Fail::Rule(reason))
    }
}

/// Python `repr()` of a str key, as `KeyError` prints it (keys here are ASCII literals).
fn py_repr_str(s: &str) -> String {
    if s.contains('\'') && !s.contains('"') {
        format!("\"{s}\"")
    } else {
        format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
    }
}

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// `v[key]` on a JSON value.
fn idx<'a>(v: &'a Value, key: &str) -> R<&'a Value> {
    match v {
        Value::Object(m) => m.get(key).ok_or_else(|| Fail::Key(key.to_owned())),
        other => Err(Fail::Shape(format!(
            "{} indices: cannot read [{}]",
            kind(other),
            py_repr_str(key)
        ))),
    }
}

/// `v.get(key)` (`None` = Python's default); only a dict has `.get`.
fn get<'a>(v: &'a Value, key: &str) -> R<Option<&'a Value>> {
    match v {
        Value::Object(m) => Ok(m.get(key)),
        other => Err(Fail::Shape(format!(
            "'{}' object has no attribute 'get'",
            kind(other)
        ))),
    }
}

fn obj<'a>(v: &'a Value, what: &str) -> R<&'a Map<String, Value>> {
    match v {
        Value::Object(m) => Ok(m),
        other => Err(Fail::Shape(format!(
            "{what}: '{}' object has no attribute 'items'",
            kind(other)
        ))),
    }
}

/// A number as Python sees it: an exact integer, or a float.
enum Num {
    Int(i128),
    Float(f64),
}

fn num(v: &Value) -> Option<Num> {
    match v {
        Value::Bool(b) => Some(Num::Int(i128::from(*b))),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Some(Num::Int(i128::from(i)))
            } else if let Some(u) = n.as_u64() {
                Some(Num::Int(i128::from(u)))
            } else {
                n.as_f64().map(Num::Float)
            }
        }
        _ => None,
    }
}

/// Python `a == b` for JSON values: numbers (and booleans, an `int` subclass) by value across int and float,
/// strings exactly, lists and dicts element-wise; values of other kinds are never equal.
pub fn py_eq(a: &Value, b: &Value) -> bool {
    if let (Some(x), Some(y)) = (num(a), num(b)) {
        return match (x, y) {
            (Num::Int(i), Num::Int(j)) => i == j,
            (Num::Int(i), Num::Float(f)) | (Num::Float(f), Num::Int(i)) => int_of(f) == Some(i),
            (Num::Float(f), Num::Float(g)) => f == g,
        };
    }
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| py_eq(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| py_eq(v, w)))
        }
        _ => false,
    }
}

/// The integer a whole float stands for, when it fits.
fn int_of(f: f64) -> Option<i128> {
    if !(f.is_finite() && f.fract() == 0.0 && f.abs() < 1.0e38) {
        return None;
    }
    Some(f as i128)
}

fn eq_str(v: &Value, s: &str) -> bool {
    matches!(v, Value::String(x) if x == s)
}

/// Python truthiness.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(_) => match num(v) {
            Some(Num::Int(i)) => i != 0,
            Some(Num::Float(f)) => f != 0.0,
            None => true,
        },
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}

/// Python `needle in container`.
fn py_in(needle: &Value, container: &Value) -> R<bool> {
    match container {
        Value::Array(items) => Ok(items.iter().any(|i| py_eq(needle, i))),
        Value::Object(m) => match needle {
            Value::Array(_) | Value::Object(_) => {
                Err(Fail::Shape(format!("unhashable type: '{}'", kind(needle))))
            }
            Value::String(s) => Ok(m.contains_key(s)),
            // A dict from JSON has str keys only; a number or None equals none of them.
            _ => Ok(false),
        },
        Value::String(hay) => match needle {
            Value::String(n) => Ok(hay.contains(n.as_str())),
            other => Err(Fail::Shape(format!(
                "'in <string>' requires string as left operand, not {}",
                kind(other)
            ))),
        },
        other => Err(Fail::Shape(format!(
            "argument of type '{}' is not iterable",
            kind(other)
        ))),
    }
}

/// Python iteration (`for x in v`, `[... for g in v]`): a list's items, a dict's keys, a string's characters.
fn py_iter(v: &Value) -> R<Vec<Value>> {
    match v {
        Value::Array(items) => Ok(items.clone()),
        Value::Object(m) => Ok(m.keys().map(|k| Value::String(k.clone())).collect()),
        Value::String(s) => Ok(s.chars().map(|c| Value::String(c.to_string())).collect()),
        other => Err(Fail::Shape(format!(
            "'{}' object is not iterable",
            kind(other)
        ))),
    }
}

/// Python `str(v)` where it can decide a verdict: a str itself, an int's digits, `True`/`False`/`None`. A float's
/// text always has a `.`, an `e`, `inf` or `nan`, and a list's or dict's a bracket, so neither can ever pass the
/// decimal checks or equal a decimal text; they get a stand-in of that kind.
pub fn py_str(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::String(s) => s.clone(),
        Value::Number(_) => match num(v) {
            Some(Num::Int(i)) => i.to_string(),
            Some(Num::Float(f)) => format!("{f:?}"),
            None => "nan".into(),
        },
        Value::Array(_) => "[…]".into(),
        Value::Object(_) => "{…}".into(),
    }
}

/// Python `s.isascii() and s.isdecimal()` then `int(s)`; `None` when it is not ASCII decimal (or too long to
/// matter: such a number is above every bound the rules check).
fn ascii_decimal(s: &str) -> Option<u128> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let trimmed = s.trim_start_matches('0');
    if trimmed.len() > 30 {
        return Some(u128::MAX);
    }
    Some(trimmed.parse::<u128>().unwrap_or(0))
}

/// pathlib `Path(p).resolve()` (non-strict, as `os.path.realpath`): relative to the working directory, `.` and
/// empty parts dropped, `..` taken after the symlinks before it are followed, missing parts kept as written.
/// `None` on a symlink loop (Python would then keep the rest unresolved; the check refuses instead).
pub fn resolve(p: &Path, cwd: &Path) -> Option<PathBuf> {
    let full = if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    };
    let mut todo: VecDeque<std::ffi::OsString> = VecDeque::new();
    for c in full.components() {
        match c {
            Component::Normal(n) => todo.push_back(n.to_os_string()),
            Component::ParentDir => todo.push_back("..".into()),
            Component::RootDir | Component::CurDir | Component::Prefix(_) => {}
        }
    }
    let mut out = PathBuf::from("/");
    let mut links = 0u32;
    while let Some(name) = todo.pop_front() {
        if name == ".." {
            out.pop();
            continue;
        }
        let cand = out.join(&name);
        match std::fs::symlink_metadata(&cand) {
            Ok(m) if m.file_type().is_symlink() => {
                links += 1;
                if links > 40 {
                    return None;
                }
                let target = std::fs::read_link(&cand).ok()?;
                if target.is_absolute() {
                    out = PathBuf::from("/");
                }
                let mut front: Vec<std::ffi::OsString> = Vec::new();
                for c in target.components() {
                    match c {
                        Component::Normal(n) => front.push(n.to_os_string()),
                        Component::ParentDir => front.push("..".into()),
                        Component::RootDir | Component::CurDir | Component::Prefix(_) => {}
                    }
                }
                for n in front.into_iter().rev() {
                    todo.push_front(n);
                }
            }
            _ => out = cand,
        }
    }
    Some(out)
}

/// `validate(config, project_root)`; `cwd` is the directory relative paths resolve against.
pub fn validate(config: &Value, project_root: &Path, cwd: &Path) -> R<()> {
    let services = idx(config, "services")?;
    let native = idx(services, "egress-rs")?;
    let web = idx(services, "web")?;
    let ne = idx(native, "environment")?;
    let we = idx(web, "environment")?;
    let bind = idx(ne, "CODE_EGRESS_BIND")?;
    require(
        !eq_str(bind, "egress-rs") && truthy(bind),
        "bind must be a code-only alias",
    )?;
    let code = idx(idx(native, "networks")?, "code")?;
    let empty = Value::Array(Vec::new());
    let aliases = get(code, "aliases")?.unwrap_or(&empty);
    require(py_in(bind, aliases)?, "missing native code alias")?;
    for service in obj(services, "services")?.values() {
        let empty_obj = Value::Object(Map::new());
        let networks = get(service, "networks")?.unwrap_or(&empty_obj);
        for (network, settings) in obj(networks, "networks")? {
            if network == "code" {
                continue;
            }
            let settings = if truthy(settings) {
                settings
            } else {
                &empty_obj
            };
            let aliases = get(settings, "aliases")?.unwrap_or(&empty);
            require(!py_in(bind, aliases)?, "alias exposed outside code")?;
        }
    }
    let internal = idx(idx(idx(config, "networks")?, "code")?, "internal")?;
    require(
        matches!(internal, Value::Bool(true)),
        "code network must be internal",
    )?;
    require(
        !get(native, "ports")?.is_some_and(truthy),
        "native ports must not be published",
    )?;
    let build = idx(native, "build")?;
    require(
        eq_str(idx(build, "target")?, "native-control"),
        "native image capability gate required",
    )?;
    let context = match idx(build, "context")? {
        Value::String(s) => PathBuf::from(s),
        other => {
            return Err(Fail::Shape(format!(
                "expected str, bytes or os.PathLike object, not {}",
                kind(other)
            )))
        }
    };
    // `Path.resolve()` of a path with a NUL raises ValueError("embedded null byte"), which the script catches.
    if context.is_absolute() && context.as_os_str().to_string_lossy().contains('\0') {
        return Err(Fail::Shape("embedded null byte".into()));
    }
    let resolved = if context.is_absolute() {
        resolve(&context, cwd)
    } else {
        None
    };
    let root = resolve(project_root, cwd).map(|r| r.join("deploy/egress-proxy"));
    require(
        context.is_absolute() && resolved.is_some() && resolved == root,
        "native build context must select this project recipe",
    )?;
    let dockerfile_ok = match get(build, "dockerfile")? {
        None => true,
        Some(v) => eq_str(v, "Dockerfile"),
    };
    let dockerfile = context.join("Dockerfile");
    require(
        dockerfile_ok
            && std::fs::metadata(&dockerfile)
                .map(|m| m.is_file())
                .unwrap_or(false),
        "native recipe is missing or replaced",
    )?;
    let want_cmd = Value::Array(vec![Value::String("--native-control-v1".into())]);
    require(
        py_eq(idx(native, "command")?, &want_cmd),
        "explicit native mode required",
    )?;
    require(
        eq_str(idx(we, "CODE_EGRESS_IMPL")?, "rust"),
        "Node fallback is retired",
    )?;
    require(
        py_eq(idx(we, "CODE_EGRESS_RUST_HOST")?, bind),
        "web/native endpoint mismatch",
    )?;
    let port = py_str(idx(ne, "CODE_EGRESS_PORT")?);
    require(
        ascii_decimal(&port).is_some_and(|p| p > 0 && p <= 65535),
        "invalid native port",
    )?;
    require(
        py_str(idx(we, "CODE_EGRESS_PORT")?) == port,
        "web/native port mismatch",
    )?;
    let key_file = Value::String(format!("{TARGET}/current.key"));
    let (nk, wk) = (
        idx(ne, "CODE_EGRESS_CONTROL_KEY_FILE")?,
        idx(we, "CODE_EGRESS_CONTROL_KEY_FILE")?,
    );
    require(
        py_eq(nk, wk) && py_eq(wk, &key_file),
        "current key path mismatch",
    )?;
    for suffix in ["UID", "GID"] {
        let value = py_str(idx(we, &format!("CODE_EGRESS_KEY_{suffix}"))?);
        let n = ascii_decimal(&value);
        require(
            n.is_some_and(|n| n < 0xffff_ffff && (suffix == "UID" || n > 0)),
            "invalid key identity",
        )?;
        require(
            py_str(idx(ne, &format!("CODE_EGRESS_CONTROL_KEY_{suffix}"))?) == value,
            "key identity mismatch",
        )?;
    }
    let gid = py_str(idx(we, "CODE_EGRESS_KEY_GID")?);
    let groups = py_iter(idx(native, "group_add")?)?;
    require(
        groups.iter().any(|g| py_str(g) == gid),
        "native supplementary key group missing",
    )?;
    let mut keys = py_iter(ne)?;
    keys.extend(py_iter(we)?);
    let mut grant = false;
    for k in &keys {
        if py_in(&Value::String("GRANT_KEY".into()), k)? {
            grant = true;
            break;
        }
    }
    require(!grant, "legacy key mode must not coexist")?;
    let state = get(we, "CODE_EGRESS_ISSUER_STATE_FILE")?;
    let state_ok = match state {
        None | Some(Value::Null) => true,
        Some(v) if eq_str(v, "") => true,
        Some(v) => {
            let s = py_str(v);
            s.starts_with(&format!("{TARGET}/")) && !s.contains("/../") && !s.contains("/./")
        }
    };
    require(
        state_ok,
        "issuer private state must live inside the key directory, not in UI_DATA_DIR",
    )?;
    require(
        !py_in(&Value::String("CODE_EGRESS_ISSUER_STATE_FILE".into()), ne)?,
        "the native proxy has no issuer state",
    )?;
    let mut mounts: Vec<Value> = Vec::new();
    for (service, readonly) in [(native, true), (web, false)] {
        let mut matches: Vec<Value> = Vec::new();
        for v in py_iter(idx(service, "volumes")?)? {
            if get(&v, "target")?.is_some_and(|t| eq_str(t, TARGET)) {
                matches.push(v);
            }
        }
        let (Some(mount), 1) = (matches.first(), matches.len()) else {
            return Err(Fail::Rule("exactly one current-key mount required"));
        };
        // `mount['type'] == 'bind' and mount.get('read_only', False) is readonly`: `is` holds for a JSON
        // boolean of that value, or for an absent key when the default False is wanted.
        let access_ok = eq_str(idx(mount, "type")?, "bind")
            && match get(mount, "read_only")? {
                None => !readonly,
                Some(Value::Bool(b)) => *b == readonly,
                Some(_) => false,
            };
        require(access_ok, "key mount access mismatch")?;
        let empty_obj = Value::Object(Map::new());
        let bind_opts = get(mount, "bind")?.unwrap_or(&empty_obj);
        require(
            matches!(
                get(bind_opts, "create_host_path")?,
                Some(Value::Bool(false))
            ),
            "key directory must be explicitly prepared",
        )?;
        let source = idx(mount, "source")?;
        require(
            py_str(source).starts_with('/'),
            "key source must be absolute",
        )?;
        mounts.push(source.clone());
    }
    let (Some(m0), Some(m1)) = (mounts.first(), mounts.get(1)) else {
        return Err(Fail::Rule("web/native key source mismatch"));
    };
    require(py_eq(m0, m1), "web/native key source mismatch")?;
    for (name, service) in obj(services, "services")? {
        if name == "web" || name == "egress-rs" {
            continue;
        }
        let volumes = match get(service, "volumes")? {
            Some(v) => py_iter(v)?,
            None => Vec::new(),
        };
        for v in &volumes {
            let source_hit = get(v, "source")?.is_some_and(|s| py_eq(s, m0));
            if source_hit {
                return Err(Fail::Rule("key mounted into another service"));
            }
            if get(v, "target")?.is_some_and(|t| eq_str(t, TARGET)) {
                return Err(Fail::Rule("key mounted into another service"));
            }
        }
    }
    Ok(())
}

/// The whole script: parse stdin's JSON, validate, the line and exit code.
pub fn run(input: &[u8], project_root: &Path, cwd: &Path) -> (u8, String) {
    let config: Value = match serde_json::from_slice(input) {
        Ok(v) => v,
        Err(e) => return (1, Fail::Input(e.to_string()).line()),
    };
    match validate(&config, project_root, cwd) {
        Ok(()) => (0, PASS.to_owned()),
        Err(f) => (1, f.line()),
    }
}
