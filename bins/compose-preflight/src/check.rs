//! The four checks of check.php, function for function. Messages are byte strings (service names come
//! from the JSON, link targets from the file system) and are never built from a value, only from names.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use crate::php::{dirname, empty, int_from_str, trim, Arr, Key, Val};

/// A PHP exception or TypeError that check.php lets reach preflightMain's catch (the generic BLOCKED line).
#[derive(Debug, PartialEq)]
pub struct Thrown;

fn os(p: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(p))
}

fn is_link(p: &[u8]) -> bool {
    std::fs::symlink_metadata(os(p)).is_ok_and(|m| m.file_type().is_symlink())
}

fn dev(p: &[u8]) -> Option<u64> {
    std::fs::metadata(os(p)).ok().map(|m| m.dev())
}

fn join(parts: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    for part in parts {
        out.push(b'/');
        out.extend_from_slice(part);
    }
    if out.is_empty() {
        out.push(b'/');
    }
    out
}

/// resolveHostPath: follow every symlink component (at most 40), apply `..` after resolving, keep
/// components that do not exist yet.
pub fn resolve_host_path(input: &[u8]) -> Result<Vec<u8>, Thrown> {
    if input.first() != Some(&b'/') || input.contains(&0) {
        return Err(Thrown);
    }
    let mut todo: std::collections::VecDeque<Vec<u8>> = input.split(|c| *c == b'/').map(<[u8]>::to_vec).collect();
    let mut parts: Vec<Vec<u8>> = Vec::new();
    let mut links = 0;
    while let Some(part) = todo.pop_front() {
        if part.is_empty() || part == b"." {
            continue;
        }
        if part == b".." {
            parts.pop();
            continue;
        }
        let mut probe_parts = parts.clone();
        probe_parts.push(part.clone());
        let probe = join(&probe_parts);
        if is_link(&probe) {
            links += 1;
            if links > 40 {
                return Err(Thrown);
            }
            let target = std::fs::read_link(os(&probe)).map_err(|_| Thrown)?;
            let target = target.as_os_str().as_bytes();
            if target.first() == Some(&b'/') {
                parts.clear();
            }
            for (i, piece) in target.split(|c| *c == b'/').enumerate() {
                todo.insert(i, piece.to_vec());
            }
        } else {
            parts.push(part);
        }
    }
    Ok(join(&parts))
}

/// insidePath.
pub fn inside_path(path: &[u8], parent: &[u8]) -> bool {
    if path == parent {
        return true;
    }
    let mut prefix = parent.to_vec();
    while prefix.last() == Some(&b'/') {
        prefix.pop();
    }
    prefix.push(b'/');
    path.starts_with(&prefix)
}

fn msg(service: &Key, text: &str) -> Vec<u8> {
    let mut m = service.to_bytes();
    m.extend_from_slice(b": ");
    m.extend_from_slice(text.as_bytes());
    m
}

/// `foreach ($v ?? [] as …)`: a non-array is skipped (PHP warns).
fn each(v: Option<&Val>) -> impl Iterator<Item = &(Key, Val)> {
    v.and_then(Val::as_arr).into_iter().flat_map(Arr::iter)
}

/// validateMounts.
pub fn validate_mounts(config: &Val, protected: &[u8]) -> Result<Vec<Vec<u8>>, Thrown> {
    let protected = resolve_host_path(protected)?;
    let mut errors = Vec::new();
    for (service, settings) in each(config.idx("services")) {
        for (_, mount) in each(settings.idx("volumes")) {
            if mount.as_arr().is_none() {
                errors.push(msg(service, "unresolved mount; use Compose config JSON."));
                continue;
            }
            if mount.idx("type").and_then(Val::as_str) != Some(&b"bind"[..]) || mount.idx("read_only") == Some(&Val::Bool(true)) {
                continue;
            }
            match one_mount(mount, &protected) {
                Ok(Some(e)) => errors.push(msg(service, e)),
                Ok(None) => {}
                Err(Thrown) => errors.push(msg(service, "could not resolve a writable bind safely.")),
            }
        }
    }
    for (name, volume) in each(config.idx("volumes")) {
        if !empty(volume.idx("driver_opts")) {
            errors.push(msg(name, "volume driver options need separate host verification; use a normal bind for local paths."));
        }
    }
    Ok(errors)
}

fn one_mount(mount: &Val, protected: &[u8]) -> Result<Option<&'static str>, Thrown> {
    let source = mount.idx("source").and_then(Val::as_str).ok_or(Thrown)?;
    let resolved = resolve_host_path(source)?;
    if inside_path(&resolved, protected) || inside_path(protected, &resolved) {
        return Ok(Some("writable bind exposes the protected boot directory."));
    }
    // Device identity catches an alias mount of a boot device that is its own file system; an ordinary
    // Linux /boot may be part of the root file system.
    if let (Some(boot), Some(parent)) = (dev(protected), dev(&dirname(protected))) {
        if boot != parent {
            let mut ancestor = resolved;
            while dev(&ancestor).is_none() && ancestor != dirname(&ancestor) {
                ancestor = dirname(&ancestor);
            }
            let source_dev = dev(&ancestor).ok_or(Thrown)?;
            if source_dev == boot {
                return Ok(Some("writable bind resides on the protected boot device."));
            }
        }
    }
    Ok(None)
}

/// envKeyDrift (advisory): names only.
pub fn env_key_drift(config: &Val, expected_file: &[u8], service: &str) -> Vec<Vec<u8>> {
    let Ok(raw) = std::fs::read(os(expected_file)) else {
        return Vec::new();
    };
    let expected: Vec<&[u8]> = raw.split(|c| *c == b'\n').map(trim).filter(|k| !k.is_empty()).collect();
    if expected.is_empty() {
        return Vec::new();
    }
    let Some(settings) = config.idx("services").and_then(|s| s.idx(service)).filter(|s| s.as_arr().is_some()) else {
        return vec![format!("{service}: service not present in the resolved configuration.").into_bytes()];
    };
    let mut present: Vec<Vec<u8>> = Vec::new();
    for (key, value) in each(settings.idx("environment")) {
        if let Key::Str(k) = key {
            present.push(k.clone());
        } else if let Some(v) = value.as_str() {
            present.push(v.split(|c| *c == b'=').next().unwrap_or_default().to_vec());
        }
    }
    let missing: Vec<&[u8]> = expected.into_iter().filter(|k| !present.iter().any(|p| p.as_slice() == *k)).collect();
    if missing.is_empty() {
        return Vec::new();
    }
    let mut m = format!("{service}: missing env keys versus the repository: ").into_bytes();
    m.extend_from_slice(&missing.join(&b", "[..]));
    vec![m]
}

/// serviceEnv: the map form keeps scalars as strings (anything else is ''), the list form splits at the
/// first '='. Keys are PHP keys (an entry "12=x" lands under the integer 12, as in PHP).
pub fn service_env(settings: &Val) -> Arr {
    let mut env = Arr::new();
    for (key, value) in each(settings.idx("environment")) {
        if key.is_str() {
            let v = if value.is_scalar() { value.to_php_string() } else { Vec::new() };
            env.set(key.clone(), Val::Str(v));
            continue;
        }
        if let Some(v) = value.as_str() {
            let mut pair = v.splitn(2, |c| *c == b'=');
            let name = pair.next().unwrap_or_default();
            let rest = pair.next().unwrap_or_default();
            env.set(Key::from_bytes(name), Val::Str(rest.to_vec()));
        }
    }
    env
}

/// `$env['NAME'] ?? ''` over a service_env map.
fn env_str<'a>(env: &'a Arr, name: &str) -> Option<&'a [u8]> {
    env.get(name).and_then(Val::as_str)
}

/// serviceNetworks; a networks value that is neither null, [] nor an array is array_is_list()'s TypeError.
pub fn service_networks(settings: &Val) -> Result<Vec<Vec<u8>>, Thrown> {
    if let Some(mode) = settings.idx("network_mode").and_then(Val::as_str) {
        if !mode.is_empty() {
            let mut m = b"mode:".to_vec();
            m.extend_from_slice(mode);
            return Ok(vec![m]);
        }
    }
    let networks = match settings.idx("networks") {
        None => return Ok(vec![b"default".to_vec()]),
        Some(Val::Arr(a)) if a.is_empty() => return Ok(vec![b"default".to_vec()]),
        Some(Val::Arr(a)) => a,
        Some(_) => return Err(Thrown),
    };
    Ok(if networks.is_list() {
        networks.values().map(Val::to_php_string).collect()
    } else {
        networks.keys().map(Key::to_bytes).collect()
    })
}

/// modelLoaderBoundary.
pub fn model_loader_boundary(config: &Val) -> Result<Vec<Vec<u8>>, Thrown> {
    const MANAGER: &str = "model-loader";
    const DIARY: &str = "diary";
    let services = config.idx("services");
    let Some(manager) = services.and_then(|s| s.idx(MANAGER)).filter(|m| m.as_arr().is_some()) else {
        return Ok(Vec::new());
    };
    let mut errors = Vec::new();
    let manager_env = service_env(manager);
    let token = env_str(&manager_env, "MODEL_LOADER_TOKEN").unwrap_or_default();
    if trim(token).len() < 32 {
        errors.push(format!("{MANAGER}: MODEL_LOADER_TOKEN is unset or shorter than 32 characters (openssl rand -hex 32).").into_bytes());
    }
    if let Some(web) = services.and_then(|s| s.idx("web")).filter(|w| w.as_arr().is_some()) {
        if !token.is_empty() {
            let web_env = service_env(web);
            if env_str(&web_env, "MODEL_LOADER_TOKEN").unwrap_or_default() != token {
                errors.push(format!("web: MODEL_LOADER_TOKEN is missing or differs from {MANAGER}'s.").into_bytes());
            }
        }
    }
    let manager_nets = service_networks(manager)?;
    if manager_nets.iter().any(|n| n == b"mode:host") {
        errors.push(format!("{MANAGER}: host networking exposes the socket-backed API.").into_bytes());
    }
    if let Some(diary) = services.and_then(|s| s.idx(DIARY)).filter(|d| d.as_arr().is_some()) {
        let diary_nets = service_networks(diary)?;
        let mut shared: Vec<Vec<u8>> = manager_nets.iter().filter(|n| diary_nets.contains(n)).cloned().collect();
        let via_service = format!("mode:service:{MANAGER}").into_bytes();
        for net in &diary_nets {
            if net == b"mode:host" || *net == via_service {
                shared.push(net.clone());
            }
        }
        if !shared.is_empty() {
            let mut unique: Vec<Vec<u8>> = Vec::new();
            for n in shared {
                if !unique.contains(&n) {
                    unique.push(n);
                }
            }
            let mut m = format!("{DIARY}: shares a network with {MANAGER} and could resolve it (").into_bytes();
            m.extend_from_slice(&unique.join(&b", "[..]));
            m.extend_from_slice(b").");
            errors.push(m);
        }
    }
    Ok(errors)
}

/// `preg_match('/^(…)$/', $s)`: PCRE's `$` also matches before one final "\n".
fn without_final_newline(s: &[u8]) -> &[u8] {
    s.strip_suffix(b"\n").unwrap_or(s)
}

/// `/^[1-9][0-9]{0,4}$/` on an already trimmed port.
fn port_shape(s: &[u8]) -> bool {
    let s = without_final_newline(s);
    matches!(s.first(), Some(b'1'..=b'9')) && s.len() <= 5 && s.iter().all(u8::is_ascii_digit)
}

/// `/^(0|[1-9][0-9]{0,9})$/`.
fn id_shape(s: &[u8]) -> bool {
    let s = without_final_newline(s);
    s == b"0" || (matches!(s.first(), Some(b'1'..=b'9')) && s.len() <= 10 && s.iter().all(u8::is_ascii_digit))
}

fn err(errors: &mut Vec<Vec<u8>>, text: &str) {
    errors.push(text.as_bytes().to_vec());
}

/// The volume of a service whose target is the key directory (the `$mount` closure).
fn key_mount<'a>(service: &'a Val, dir: &[u8]) -> Option<&'a Val> {
    each(service.idx("volumes")).map(|(_, v)| v).find(|v| v.as_arr().is_some() && v.idx("target").and_then(Val::as_str) == Some(dir))
}

/// `$a === $b` between two looked-up values (None = null): same type and value, arrays with the same
/// pairs in the same order; NAN is never identical to itself.
fn same(a: Option<&Val>, b: Option<&Val>) -> bool {
    a == b
}

/// nativeEgressProfile (noevia#2226).
pub fn native_egress_profile(config: &Val) -> Vec<Vec<u8>> {
    let services = config.idx("services");
    let Some(web) = services.and_then(|s| s.idx("web")).filter(|w| w.as_arr().is_some()) else {
        return Vec::new();
    };
    let we = service_env(web);
    let port = trim(env_str(&we, "CODE_EGRESS_PORT").unwrap_or_default());
    if port.is_empty() || port == b"0" {
        return Vec::new();
    }
    let mut errors = Vec::new();
    let native = services.and_then(|s| s.idx("egress-rs"));
    if !port_shape(port) || int_from_str(port) > 65535 {
        return vec![b"CODE_EGRESS_PORT is not a valid port.".to_vec()];
    }
    let Some(native) = native.filter(|n| n.as_arr().is_some()) else {
        return vec![b"CODE_EGRESS_PORT is set but the egress-rs service is missing (noevia#2226): see deploy/examples/code-egress-rust.override.yml.".to_vec()];
    };
    let ne = service_env(native);
    // As Core reads them: an empty value takes the default, then the value is trimmed.
    let read = |key: &str, default: &'static [u8]| -> Vec<u8> {
        let v = env_str(&we, key).unwrap_or_default();
        trim(if v.is_empty() { default } else { v }).to_vec()
    };
    let imp = read("CODE_EGRESS_IMPL", b"rust");
    let host = read("CODE_EGRESS_RUST_HOST", b"egress-rs-code");
    if imp != b"rust" {
        err(&mut errors, "CODE_EGRESS_IMPL must be rust.");
    }
    if env_str(&ne, "CODE_EGRESS_PORT").unwrap_or_default() != port {
        err(&mut errors, "web and egress-rs CODE_EGRESS_PORT differ.");
    }
    let bind = env_str(&ne, "CODE_EGRESS_BIND").unwrap_or_default();
    if bind.is_empty() || host != bind {
        err(&mut errors, "CODE_EGRESS_RUST_HOST does not name the egress-rs CODE_EGRESS_BIND.");
    }
    let aliases = native.idx("networks").and_then(|n| n.idx("code")).and_then(|c| c.idx("aliases"));
    let alias_hit = aliases.and_then(Val::as_arr).is_some_and(|a| a.values().any(|v| v.as_str() == Some(bind)));
    if !bind.is_empty() && !alias_hit {
        err(&mut errors, "egress-rs CODE_EGRESS_BIND is not its alias on the code network.");
    }
    // `(array)$x`: only an array can hold the key 'code'.
    if !web.idx("networks").and_then(Val::as_arr).is_some_and(|n| n.get("code").is_some()) {
        err(&mut errors, "web must be on the code network to reach egress-rs.");
    }
    if !empty(native.idx("ports")) {
        err(&mut errors, "egress-rs must not publish ports.");
    }
    for key in ["CODE_EGRESS_KEY_UID", "CODE_EGRESS_KEY_GID"] {
        if !id_shape(env_str(&we, key).unwrap_or_default()) {
            errors.push(format!("{key} must be set on web.").into_bytes());
        }
    }
    let gid = env_str(&we, "CODE_EGRESS_KEY_GID");
    let uid = env_str(&we, "CODE_EGRESS_KEY_UID");
    if gid == Some(&b"0"[..]) {
        err(&mut errors, "CODE_EGRESS_KEY_GID must not be 0.");
    }
    for (key, v) in [("CODE_EGRESS_KEY_UID", uid), ("CODE_EGRESS_KEY_GID", gid)] {
        if v.map_or(0, int_from_str) >= 0xffff_ffff {
            errors.push(format!("{key} is out of range.").into_bytes());
        }
    }
    let group_add: Vec<Vec<u8>> = match native.idx("group_add") {
        None => Vec::new(),
        Some(Val::Arr(a)) => a.values().map(Val::to_php_string).collect(),
        Some(scalar) => vec![scalar.to_php_string()],
    };
    if !group_add.iter().any(|g| g.as_slice() == gid.unwrap_or_default()) {
        err(&mut errors, "egress-rs group_add must include CODE_EGRESS_KEY_GID, or it cannot read the key.");
    }
    // `($we[K] ?? '') !== ($ne[K'] ?? null)`: a missing native value never equals.
    let owner_differs = |w: Option<&[u8]>, n: Option<&[u8]>| n.is_none_or(|n| n != w.unwrap_or_default());
    if owner_differs(uid, env_str(&ne, "CODE_EGRESS_CONTROL_KEY_UID")) || owner_differs(gid, env_str(&ne, "CODE_EGRESS_CONTROL_KEY_GID")) {
        err(&mut errors, "web and egress-rs key owner settings differ.");
    }
    let file = env_str(&we, "CODE_EGRESS_CONTROL_KEY_FILE").unwrap_or_default();
    if file.is_empty() || file != env_str(&ne, "CODE_EGRESS_CONTROL_KEY_FILE").unwrap_or_default() {
        err(&mut errors, "CODE_EGRESS_CONTROL_KEY_FILE must be set and equal on web and egress-rs.");
        return errors;
    }
    let dir = dirname(file);
    let wm = key_mount(web, &dir);
    let nm = key_mount(native, &dir);
    let bind_type = |m: &Val| m.idx("type").and_then(Val::as_str) == Some(&b"bind"[..]);
    let empty_source = |m: &Val| same(Some(m.idx("source").unwrap_or(&EMPTY)), Some(&EMPTY));
    match (wm, nm) {
        (Some(w), Some(n)) if bind_type(w) && bind_type(n) && !empty_source(w) && same_source(w.idx("source"), n.idx("source")) => {
            if !empty(w.idx("read_only")) || empty(n.idx("read_only")) {
                err(&mut errors, "the control key directory must be writable on web and read-only on egress-rs.");
            } else if create_host_path(w) || create_host_path(n) {
                err(&mut errors, "the control key directory must be prepared in advance (create_host_path: false).");
            }
        }
        _ => err(&mut errors, "web and egress-rs must bind the same control key directory."),
    }
    if let Some(w) = wm {
        let w_source = w.idx("source");
        for (name, service) in each(services) {
            if name.is("web") || name.is("egress-rs") || service.as_arr().is_none() {
                continue;
            }
            for (_, v) in each(service.idx("volumes")) {
                if v.as_arr().is_some() && (same(Some(v.idx("source").unwrap_or(&EMPTY)), w_source) || v.idx("target").and_then(Val::as_str) == Some(dir.as_slice())) {
                    let mut m = b"the control key directory must not be mounted into ".to_vec();
                    m.extend_from_slice(&name.to_bytes());
                    m.push(b'.');
                    errors.push(m);
                }
            }
        }
    }
    errors
}

static EMPTY: Val = Val::Str(Vec::new());

/// `($wm['source'] ?? '') !== ($nm['source'] ?? '')` negated.
fn same_source(a: Option<&Val>, b: Option<&Val>) -> bool {
    same(Some(a.unwrap_or(&EMPTY)), Some(b.unwrap_or(&EMPTY)))
}

/// `($m['bind']['create_host_path'] ?? false) === true`.
fn create_host_path(m: &Val) -> bool {
    m.idx("bind").and_then(|b| b.idx("create_host_path")) == Some(&Val::Bool(true))
}
