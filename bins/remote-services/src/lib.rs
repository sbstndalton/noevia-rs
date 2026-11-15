//! Native port of noevia `deploy/tools/remote-services.sh` (sbstndalton/noevia#1843, #1980, #2005): the services
//! assigned to another inference machine, named by role (decision, sensitivity, embedding, reranker), and their
//! health probe. The shell copy is sourced by `deploy/preflight/up.sh` and `deploy/tools/sidecar-restart-alert.sh`;
//! this crate gives the same answers as a library and as the `remote-services` binary (not wired: nothing calls it).
//!
//! Behaviour is the script's, checked against the script itself (tests/parity.rs runs the verbatim copy in
//! tests/parity/). Named differences, each a choice:
//! - The probe is reqwest (rustls, its bundled web roots), not curl (the system CA store, curl's default
//!   `User-Agent`/`Accept`). A host that only one of the two trusts answers differently; a LAN service with its own
//!   certificate is unreachable for both.
//! - `NOEVIA_REMOTE_PROBE_TIMEOUT` past the shell's integer range: the script's `[ -lt ]` errors, so the value is
//!   kept and handed to curl; here any value outside 1..=30 is 3 (bug filed against the script).
//! - `NOEVIA_REMOTE_SERVICES` items are not pathname-expanded: the script's unquoted `for item in $raw` globs an
//!   item such as `*` against the working directory (bug filed against the script).
//! - An auth file line that is a header by the script's rule but not a valid HTTP header (a control byte in the
//!   value) is refused as "must hold only header lines" before anything is sent; curl would send it raw.
//! - A URL path holding a space or a line break: curl refuses the URL (unreachable); the URL parser here encodes or
//!   drops those bytes and sends the request.
//! - The usage line names this binary; the binary also answers `--probe-one`, `--machine`, `--local-service` and
//!   `--legacy-name` (the script's functions its two callers source), which the script refuses with exit 64.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::Duration;

/// `remote_known_services`, in the script's order.
pub const KNOWN: [&str; 4] = ["decision", "sensitivity", "embedding", "reranker"];

/// The variables the script reads, as bytes (an environment value need not be UTF-8).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Env {
    vars: BTreeMap<String, Vec<u8>>,
}

impl Env {
    /// This process's environment (names that are not UTF-8 cannot be any variable the script reads).
    pub fn from_process() -> Env {
        let mut vars = BTreeMap::new();
        for (k, v) in std::env::vars_os() {
            if let Ok(k) = k.into_string() {
                vars.insert(k, v.into_vec());
            }
        }
        Env { vars }
    }

    pub fn from_pairs<K: Into<String>, V: Into<Vec<u8>>>(pairs: impl IntoIterator<Item = (K, V)>) -> Env {
        Env { vars: pairs.into_iter().map(|(k, v)| (k.into(), v.into())).collect() }
    }

    pub fn get(&self, name: &str) -> Option<&[u8]> {
        self.vars.get(name).map(Vec::as_slice)
    }

    /// `${!name-}` when it is not empty (the script's `[ -n ... ]` / `:-` reads).
    pub fn non_empty(&self, name: &str) -> Option<&[u8]> {
        self.get(name).filter(|v| !v.is_empty())
    }

    pub fn set(&mut self, name: impl Into<String>, value: impl Into<Vec<u8>>) {
        self.vars.insert(name.into(), value.into());
    }
}

/// `[[:space:]]` in the C locale.
fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

// ── names ──────────────────────────────────────────────────────────────────────────────────────

/// `remote_role_of`: a role id or its earlier name -> the role id.
pub fn role_of(name: &[u8]) -> Option<&'static str> {
    match name {
        b"decision" | b"kev" => Some("decision"),
        b"sensitivity" | b"laya" => Some("sensitivity"),
        b"embedding" | b"embed" => Some("embedding"),
        b"reranker" | b"rerank" => Some("reranker"),
        _ => None,
    }
}

/// `remote_legacy_name`: a role id -> its earlier name (also its local Compose service).
pub fn legacy_name(role: &[u8]) -> Option<&'static str> {
    match role {
        b"decision" => Some("kev"),
        b"sensitivity" => Some("laya"),
        b"embedding" => Some("embed"),
        b"reranker" => Some("rerank"),
        _ => None,
    }
}

/// `remote_local_service`: the Compose service that serves a role when it is not remote.
pub fn local_service(name: &[u8]) -> Option<&'static str> {
    role_of(name).and_then(|r| legacy_name(r.as_bytes()))
}

/// `NOEVIA_REMOTE_<UPPER(role)>_<SUFFIX>` (`remote_upper` is ASCII only, as `tr` is per byte).
fn var_for(role: &[u8], suffix: &str) -> Vec<u8> {
    let mut v = b"NOEVIA_REMOTE_".to_vec();
    v.extend(role.to_ascii_uppercase());
    v.push(b'_');
    v.extend_from_slice(suffix.as_bytes());
    v
}

/// `remote_var_name`: the role-named variable, for messages (never its value).
pub fn var_name(svc: &[u8], suffix: &str) -> Vec<u8> {
    let role = role_of(svc).map(str::as_bytes).unwrap_or(svc);
    var_for(role, suffix)
}

fn lookup<'e>(env: &'e Env, name: &[u8]) -> Option<&'e [u8]> {
    // A name that is not a shell identifier is no variable (the script's `${!v-}` fails on it: empty).
    let name = std::str::from_utf8(name).ok()?;
    if !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return None;
    }
    env.get(name)
}

/// `remote_var`: the role-named variable when it is not empty, else the same variable under the earlier name. Every
/// caller reads it through `$(...)`, which drops trailing newlines; so does this.
pub fn var(env: &Env, svc: &[u8], suffix: &str) -> Vec<u8> {
    let role = role_of(svc).map(str::as_bytes).unwrap_or(svc);
    let v = match lookup(env, &var_for(role, suffix)).filter(|v| !v.is_empty()) {
        Some(v) => v,
        None => match legacy_name(role) {
            Some(legacy) => lookup(env, &var_for(legacy.as_bytes(), suffix)).unwrap_or_default(),
            None => &[][..],
        },
    };
    let keep = v.iter().rposition(|b| *b != b'\n').map_or(0, |i| i + 1);
    v.get(..keep).unwrap_or_default().to_vec()
}

/// `remote_machine`: the label safe to print (`tr -cd 'A-Za-z0-9._-' | cut -c1-40`, else `remote`).
pub fn machine(env: &Env, svc: &[u8]) -> Vec<u8> {
    let m: Vec<u8> = var(env, svc, "MACHINE")
        .into_iter()
        .filter(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        .take(40)
        .collect();
    if m.is_empty() {
        b"remote".to_vec()
    } else {
        m
    }
}

/// `remote_services`: the role of each valid configured service, once, in order; plus the stderr warnings.
pub fn services(env: &Env) -> (Vec<&'static str>, Vec<Vec<u8>>) {
    let (mut roles, mut warnings) = (Vec::new(), Vec::new());
    let Some(raw) = env.non_empty("NOEVIA_REMOTE_SERVICES") else { return (roles, warnings) };
    for field in raw.split(|b| *b == b',') {
        let item: Vec<u8> = field.iter().filter(|b| !is_space(**b)).map(u8::to_ascii_lowercase).collect();
        if item.is_empty() {
            continue;
        }
        match role_of(&item) {
            None => {
                let mut w = b"warning: NOEVIA_REMOTE_SERVICES: unknown service '".to_vec();
                w.extend_from_slice(&item);
                w.extend_from_slice(format!("' ignored (known: {})", KNOWN.join(", ")).as_bytes());
                warnings.push(w);
            }
            Some(role) if roles.contains(&role) => {}
            Some(role) => roles.push(role),
        }
    }
    (roles, warnings)
}

// ── the env file ──────────────────────────────────────────────────────────────────────────────

/// `remote_load_env`: the `NOEVIA_REMOTE_*` lines of `$NOEVIA_REMOTE_ENV_FILE` (never executed); a variable that is
/// already set and not empty wins, so the first line for a name wins too.
pub fn load_env(env: &mut Env) {
    let Some(f) = env.non_empty("NOEVIA_REMOTE_ENV_FILE").map(<[u8]>::to_vec) else { return };
    if let Ok(data) = std::fs::read(OsString::from_vec(f)) {
        load_env_text(env, &data);
    }
}

/// The line rules of `remote_load_env` over the file's bytes.
pub fn load_env_text(env: &mut Env, data: &[u8]) {
    for raw in data.split(|b| *b == b'\n') {
        // bash's read drops NUL bytes; one trailing CR goes.
        let mut line: Vec<u8> = raw.iter().copied().filter(|b| *b != 0).collect();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        let Some((key, val)) = env_line(&line) else { continue };
        if env.non_empty(&key).is_some() {
            continue;
        }
        env.set(key, strip_quotes(val));
    }
}

/// `^[[:space:]]*(NOEVIA_REMOTE_[A-Z0-9_]+)=(.*)$`
fn env_line(line: &[u8]) -> Option<(String, &[u8])> {
    let start = line.iter().position(|b| !is_space(*b))?;
    let rest = line.get(start..)?;
    let after = rest.strip_prefix(b"NOEVIA_REMOTE_")?;
    let n = after.iter().take_while(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || **b == b'_').count();
    if n == 0 {
        return None;
    }
    let key = rest.get(..14 + n)?;
    let val = rest.get(14 + n..)?.strip_prefix(b"=")?;
    Some((String::from_utf8(key.to_vec()).ok()?, val))
}

/// `val="${val%\"}"; val="${val#\"}"; val="${val%\'}"; val="${val#\'}"`, in that order.
fn strip_quotes(v: &[u8]) -> Vec<u8> {
    let v = v.strip_suffix(b"\"").unwrap_or(v);
    let v = v.strip_prefix(b"\"").unwrap_or(v);
    let v = v.strip_suffix(b"'").unwrap_or(v);
    let v = v.strip_prefix(b"'").unwrap_or(v);
    v.to_vec()
}

// ── health URL ────────────────────────────────────────────────────────────────────────────────

/// The host of `^https?://([^/@?#:\[]+|\[[0-9a-fA-F:]+\])(:[0-9]{1,5})?([/?#].*)?$` (brackets kept), or None when
/// the URL does not match. bash hands the bracket class `\[` to the regex as `[` only: a backslash is a host byte.
pub fn url_host(url: &[u8]) -> Option<&[u8]> {
    let rest = url.strip_prefix(b"https://").or_else(|| url.strip_prefix(b"http://"))?;
    let (host, after) = if rest.first() == Some(&b'[') {
        let close = rest.iter().position(|b| *b == b']')?;
        let inner = rest.get(1..close)?;
        if inner.is_empty() || !inner.iter().all(|b| b.is_ascii_hexdigit() || *b == b':') {
            return None;
        }
        (rest.get(..=close)?, rest.get(close + 1..)?)
    } else {
        let n = rest.iter().position(|b| matches!(b, b'/' | b'@' | b'?' | b'#' | b':' | b'[')).unwrap_or(rest.len());
        if n == 0 {
            return None;
        }
        (rest.get(..n)?, rest.get(n..)?)
    };
    let after = match after.strip_prefix(b":") {
        Some(p) => {
            let d = p.iter().take_while(|b| b.is_ascii_digit()).count();
            if d == 0 || d > 5 {
                return None;
            }
            p.get(d..)?
        }
        None => after,
    };
    match after.first() {
        None | Some(b'/' | b'?' | b'#') => Some(host),
        _ => None,
    }
}

/// `remote_host_allowed`: LAN, Tailscale or loopback only (a private/CGNAT/link-local IPv4 literal, `[::1]`,
/// `[fd…]`, `[fe80:…]`, a single-label name or a .local/.lan/.home.arpa/.internal/.ts.net name).
pub fn host_allowed(host: &[u8]) -> bool {
    let h = host.to_ascii_lowercase();
    let parts: Vec<&[u8]> = h.split(|b| *b == b'.').collect();
    if parts.len() == 4 && parts.iter().all(|p| (1..=3).contains(&p.len()) && p.iter().all(u8::is_ascii_digit)) {
        let n: Vec<u32> =
            parts.iter().map(|p| p.iter().fold(0u32, |acc, d| acc * 10 + u32::from(d - b'0'))).collect();
        let (a, b, c, d) = match n.as_slice() {
            [a, b, c, d] => (*a, *b, *c, *d),
            _ => return false,
        };
        if a > 255 || b > 255 || c > 255 || d > 255 {
            return false;
        }
        return a == 10
            || a == 127
            || (a == 192 && b == 168)
            || (a == 172 && (16..=31).contains(&b))
            || (a == 169 && b == 254)
            || (a == 100 && (64..=127).contains(&b));
    }
    if h == b"[::1]" || (h.starts_with(b"[fd") && h.ends_with(b"]")) || (h.starts_with(b"[fe80:") && h.ends_with(b"]")) {
        return true;
    }
    if h.starts_with(b"[") {
        return false;
    }
    if h.iter().any(|b| !(b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'.' || *b == b'-'))
        || h.starts_with(b".")
        || h.windows(2).any(|w| w == b"..")
        || h.starts_with(b"-")
    {
        return false;
    }
    const SUFFIXES: [&[u8]; 5] = [b".local", b".lan", b".home.arpa", b".internal", b".ts.net"];
    if SUFFIXES.iter().any(|s| h.ends_with(s)) {
        return true;
    }
    !h.contains(&b'.')
}

// ── auth file (#1980) ─────────────────────────────────────────────────────────────────────────

/// `remote_auth_path_problem`: why the configured path is unsafe, None when it is fine.
pub fn auth_path_problem(f: &[u8]) -> Option<&'static str> {
    if !f.starts_with(b"/") {
        return Some("must be an absolute path");
    }
    let mut g = f.to_vec();
    g.push(b'/');
    if g.windows(3).any(|w| w == b"/./") || g.windows(4).any(|w| w == b"/../") {
        return Some("must be an absolute path without . or .. parts");
    }
    if is_symlink(f) {
        return Some("is a symlink");
    }
    let mut d = parent(f);
    loop {
        if is_symlink(&d) {
            return Some("is in a directory that is a symlink");
        }
        // `stat -c '%a'`: octal without leading zeros, so a mode under 0100 fails the script's {3,4} digits rule.
        let Ok(meta) = std::fs::symlink_metadata(OsStr::from_bytes(&d)) else {
            return Some("is in a directory that cannot be checked");
        };
        let m = meta.mode() & 0o7777;
        if m < 0o100 {
            return Some("is in a directory that cannot be checked");
        }
        if m & 0o022 != 0 && m & 0o1000 == 0 {
            return Some("is in a directory that is group- or world-writable");
        }
        if d == b"/" {
            return None;
        }
        d = parent(&d);
    }
}

/// `${f%/*}`, empty -> `/`.
fn parent(f: &[u8]) -> Vec<u8> {
    let cut = f.iter().rposition(|b| *b == b'/').and_then(|i| f.get(..i)).unwrap_or(f);
    if cut.is_empty() {
        b"/".to_vec()
    } else {
        cut.to_vec()
    }
}

fn is_symlink(p: &[u8]) -> bool {
    std::fs::symlink_metadata(OsStr::from_bytes(p)).is_ok_and(|m| m.file_type().is_symlink())
}

pub const HEADER_LINES: &str = "must hold only header lines such as \"Authorization: Bearer <key>\"";

/// `remote_auth_read`: the validated header lines of the auth file, or why it is unusable. Owner, mode, type and
/// size are read from the opened file, and its content from the same handle.
pub fn auth_read(f: &[u8]) -> Result<Vec<Vec<u8>>, &'static str> {
    const UNREADABLE: &str = "is not a readable regular file";
    let path = Path::new(OsStr::from_bytes(f));
    if !std::fs::metadata(path).is_ok_and(|m| m.is_file()) {
        return Err(UNREADABLE);
    }
    let mut file = std::fs::File::open(path).map_err(|_| UNREADABLE)?;
    let meta = file.metadata().map_err(|_| UNREADABLE)?;
    if !meta.is_file() {
        return Err(UNREADABLE);
    }
    if meta.uid() != nix::unistd::geteuid().as_raw() {
        return Err("is not owned by this user");
    }
    let mode = meta.mode() & 0o7777;
    if mode == 0 || mode & 0o7177 != 0 {
        return Err("must have mode 0600 or stricter (chmod 600)");
    }
    let size = meta.len();
    if !(1..=8192).contains(&size) {
        return Err("must be between 1 byte and 8 KiB");
    }
    let mut content = Vec::new();
    file.read_to_end(&mut content).map_err(|_| UNREADABLE)?;
    // `read -d ''` stops at the first NUL; the length check then refuses it (as a file that grew or shrank).
    if let Some(nul) = content.iter().position(|b| *b == 0) {
        content.truncate(nul);
    }
    if u64::try_from(content.len()).ok() != Some(size) {
        return Err("must hold only text header lines");
    }
    header_lines(&content)
}

/// The line rules of `_remote_auth_read_body` over the content.
pub fn header_lines(content: &[u8]) -> Result<Vec<Vec<u8>>, &'static str> {
    let mut out = Vec::new();
    let mut pieces: Vec<&[u8]> = content.split(|b| *b == b'\n').collect();
    if content.ends_with(b"\n") {
        pieces.pop();
    }
    for raw in pieces {
        let line = raw.strip_suffix(b"\r").unwrap_or(raw);
        if line.contains(&b'\r') {
            return Err("has a carriage return inside a line");
        }
        if line.iter().all(|b| is_space(*b)) {
            continue;
        }
        let name_len = line.iter().take_while(|b| b.is_ascii_alphanumeric() || **b == b'-').count();
        let (name, rest) = (line.get(..name_len).unwrap_or_default(), line.get(name_len..).unwrap_or_default());
        let value = rest.strip_prefix(b":").map(|v| v.iter().position(|b| !is_space(*b)).and_then(|i| v.get(i..)));
        let Some(Some(value)) = (if name_len == 0 { None } else { value }) else { return Err(HEADER_LINES) };
        if name.eq_ignore_ascii_case(b"host") {
            return Err("must not set the Host header");
        }
        // Named difference: what curl would send raw must also be a valid HTTP header here.
        let value = value.iter().rposition(|b| !is_space(*b)).and_then(|i| value.get(..=i)).unwrap_or(value);
        if reqwest::header::HeaderName::from_bytes(name).is_err()
            || reqwest::header::HeaderValue::from_bytes(value).is_err()
        {
            return Err(HEADER_LINES);
        }
        out.push(line.to_vec());
    }
    if out.is_empty() {
        return Err(HEADER_LINES);
    }
    Ok(out)
}

/// `remote_auth_load`: Ok(None) with no auth file configured, Ok(lines), or Err(the stderr warning).
pub fn auth_load(env: &Env, svc: &[u8]) -> Result<Option<Vec<Vec<u8>>>, Vec<u8>> {
    let f = var(env, svc, "AUTH_FILE");
    if f.is_empty() {
        return Ok(None);
    }
    let why = match auth_path_problem(&f) {
        Some(why) => why,
        None => match auth_read(&f) {
            Ok(lines) => return Ok(Some(lines)),
            Err(why) => why,
        },
    };
    let mut w = b"warning: ".to_vec();
    w.extend(var_name(svc, "AUTH_FILE"));
    w.extend_from_slice(format!(" {why}; the service is reported unhealthy until it is fixed").as_bytes());
    Err(w)
}

// ── probe ─────────────────────────────────────────────────────────────────────────────────────

/// One GET with no redirects followed and no proxy, connect and total bounded by `timeout`: the final status, or
/// None when nothing (or not the whole answer) arrived in time.
pub trait Http {
    fn status(&self, url: &[u8], headers: &[Vec<u8>], timeout: Duration) -> Option<u16>;
}

/// The probe over the network (reqwest, rustls).
pub struct Network;

/// `Name: value` -> the pair to send (validated by [`header_lines`]).
pub fn split_header(line: &[u8]) -> Option<(reqwest::header::HeaderName, reqwest::header::HeaderValue)> {
    let colon = line.iter().position(|b| *b == b':')?;
    let name = reqwest::header::HeaderName::from_bytes(line.get(..colon)?).ok()?;
    let v = line.get(colon + 1..)?;
    let start = v.iter().position(|b| !is_space(*b))?;
    let end = v.iter().rposition(|b| !is_space(*b))?;
    let value = reqwest::header::HeaderValue::from_bytes(v.get(start..=end)?).ok()?;
    Some((name, value))
}

impl Http for Network {
    fn status(&self, url: &[u8], headers: &[Vec<u8>], timeout: Duration) -> Option<u16> {
        let url = std::str::from_utf8(url).ok()?;
        let mut pairs = Vec::new();
        for line in headers {
            pairs.push(split_header(line)?);
        }
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?;
        rt.block_on(async move {
            let client = reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(timeout)
                .timeout(timeout)
                .build()
                .ok()?;
            let mut req = client.get(url);
            for (n, v) in pairs {
                req = req.header(n, v);
            }
            let resp = req.send().await.ok()?;
            let code = resp.status().as_u16();
            // curl -o /dev/null reads the whole body within --max-time; a cut answer is no answer.
            resp.bytes().await.ok()?;
            Some(code)
        })
    }
}

/// A probe result: `state|detail` as the script prints it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Probe {
    pub state: &'static str,
    pub detail: Vec<u8>,
}

impl Probe {
    fn new(state: &'static str, detail: impl Into<Vec<u8>>) -> Probe {
        Probe { state, detail: detail.into() }
    }

    pub fn line(&self) -> Vec<u8> {
        let mut l = self.state.as_bytes().to_vec();
        l.push(b'|');
        l.extend_from_slice(&self.detail);
        l
    }
}

/// `NOEVIA_REMOTE_PROBE_TIMEOUT`: the text the messages use and the seconds (digits, 1..=30, else 3).
pub fn probe_timeout(env: &Env) -> (Vec<u8>, u64) {
    let raw = env.non_empty("NOEVIA_REMOTE_PROBE_TIMEOUT").unwrap_or(b"3");
    if !raw.is_empty() && raw.iter().all(u8::is_ascii_digit) {
        let n = std::str::from_utf8(raw).ok().and_then(|s| s.parse::<u64>().ok());
        if let Some(n @ 1..=30) = n {
            return (raw.to_vec(), n);
        }
    }
    (b"3".to_vec(), 3)
}

/// `remote_probe SERVICE`: healthy (2xx, or 401/403 with no key configured), unhealthy (any other answer, a refused
/// key, an unusable auth file), unreachable, unconfigured or refused. Warnings go to `warn` (stderr).
pub fn probe(env: &Env, svc: &[u8], http: &dyn Http, warn: &mut dyn FnMut(Vec<u8>)) -> Probe {
    let url = var(env, svc, "HEALTH_URL");
    if url.is_empty() {
        let mut d = b"no ".to_vec();
        d.extend(var_name(svc, "HEALTH_URL"));
        d.extend_from_slice(b" set");
        return Probe::new("unconfigured", d);
    }
    let Some(host) = url_host(&url) else {
        return Probe::new("refused", "health URL must be http(s)://host[:port]/path without credentials");
    };
    if !host_allowed(host) {
        return Probe::new("refused", "health URL host is not a LAN or Tailscale address");
    }
    let headers = match auth_load(env, svc) {
        Ok(h) => h,
        Err(w) => {
            warn(w);
            let mut d = var_name(svc, "AUTH_FILE");
            d.extend_from_slice(b" unusable");
            return Probe::new("unhealthy", d);
        }
    };
    let (text, secs) = probe_timeout(env);
    let sent = headers.is_some();
    match http.status(&url, headers.as_deref().unwrap_or_default(), Duration::from_secs(secs)) {
        None => {
            let mut d = b"no answer within ".to_vec();
            d.extend(text);
            d.push(b's');
            Probe::new("unreachable", d)
        }
        Some(code @ 200..=299) => Probe::new("healthy", format!("HTTP {code}")),
        Some(code @ (401 | 403)) if sent => Probe::new("unhealthy", format!("HTTP {code} (key refused)")),
        Some(code @ (401 | 403)) => Probe::new("healthy", format!("HTTP {code} (needs auth)")),
        Some(code) => Probe::new("unhealthy", format!("HTTP {code}")),
    }
}

/// `remote_report`: one line per configured remote service (stdout); warnings to `warn`. Advisory, never fails.
pub fn report(env: &Env, http: &dyn Http, warn: &mut dyn FnMut(Vec<u8>)) -> Vec<u8> {
    let (roles, warnings) = services(env);
    warnings.into_iter().for_each(&mut *warn);
    let mut out = Vec::new();
    for svc in roles {
        let p = probe(env, svc.as_bytes(), http, warn);
        let m = String::from_utf8_lossy(&machine(env, svc.as_bytes())).into_owned();
        let detail = String::from_utf8_lossy(&p.detail).into_owned();
        let line = match p.state {
            "healthy" => format!("PASS: {svc} runs on machine {m} ({detail})\n"),
            "unconfigured" => format!(
                "INFO: {svc} is assigned to machine {m}; the local sidecar is not required. Not probed: {detail}\n"
            ),
            state => format!("WARN: {svc} on machine {m} is {state} ({detail})\n"),
        };
        out.extend_from_slice(line.as_bytes());
    }
    out
}
