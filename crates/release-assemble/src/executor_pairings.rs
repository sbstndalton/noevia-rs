//! The executor pairings of assemble-release.sh (council p26): script lines 1892-2034 (Rust port R7/R8,
//! noevia#2596; noevia main 02a649bc). The native chat executor (`chat_native.rs`, `NOEVIA_CHAT_EXECUTOR`)
//! and the Code executor (`code_routes.rs`, `NOEVIA_CODE_EXECUTOR`) each call loopback bridges that only Core
//! serves, read as "what the front calls, Core serves": a front without the executor assembles beside any
//! Core, a front with it beside a Core serving everything it calls assembles, and a front with it beside a
//! Core lacking a bridge is refused, naming both sides. A front whose source names the switch but has no
//! executor module is refused (the markers moved).
//!
//! The script's helpers are ported here: `ex_front_files` ([`front_files`]), `ex_front_named`
//! ([`front_named`]), `ex_front_grep` ([`front_grep`]), `ex_core_serves` ([`core_serves`]) and `ex_set_has`
//! ([`set_has`]), with the `HANDOFF_HEADER`, `VERSION`, `PREPARED_VERSION` and `ENGINE_PATH` sed captures
//! ([`sed_capture`]) and the `grep -oE '"/internal/(chat|code)/[^"]*"'` literal scan ([`bridge_literals`]).
//! `code_body` is [`crate::model_pairings::code_body`].
//!
//! Shell semantics kept: a sed capture prints every matching line, so two declarations give a two-line value
//! and the `code_has` built from it is two patterns (grep reads a newline in `-e` as a pattern list; a
//! fail-open filed as noevia#2885, kept here for parity until the script changes); the
//! literal lists are `sort -u` in byte order (the oracle pins `LC_ALL=C`); `find` does not follow a link, the
//! glob `crates/*/src` does; `[ -f ]` follows one. A front file the script's `awk` cannot read is read as
//! empty (its process substitution's status is lost), but `chat_native.rs` and `code_routes.rs` themselves
//! are read in a `set -e` assignment, so an unreadable one stops the script silently
//! ([`crate::source_pairings::sed_abort`]).
//!
//! Refusal texts are the script's `die` arguments, without the `assemble-release: ` prefix. Inert: nothing in
//! the release path calls it.
use crate::bridged::code_has;
use crate::core_requires::{core_requires_file, Requires};
use crate::guard::{contains, read_file};
use crate::model_pairings::{code_body, text_has, text_has_fixed};
use crate::source_pairings::sed_abort;
use std::fs;
use std::path::{Path, PathBuf};

pub const CHAT: &str = "native chat executor pairing";
pub const CODE: &str = "Code executor pairing";

const CHAT_NATIVE: &str = "rs/bins/noevia-server/src/chat_native.rs";
const CODE_ROUTES: &str = "rs/bins/noevia-server/src/code_routes.rs";
const PREPARED: &str = "rs/crates/chat-turn/src/prepared.rs";

fn core(tree: &Path, file: &str) -> PathBuf {
    tree.join("core/server").join(file)
}

/// The bytes of a path as the script prints them.
fn bytes(p: &Path) -> &[u8] {
    p.as_os_str().as_encoded_bytes()
}

/// `ex_front_files`: `find "$tree"/rs/bins/noevia-server/src "$tree"/rs/crates/*/src -type f -name '*.rs'
/// ! -name tests.rs ! -path "$tree/rs/*/src/*tests/*" | LC_ALL=C sort`. `find` (no `-L`) does not follow a
/// link, a starting point included; the glob does follow `crates/<link>`; a missing starting point is
/// skipped (`|| true`). The `-path` pattern's `*` crosses `/`, so any path with a `tests/` after a `/src/`
/// is left out (`src/contests/a.rs` too, as in the script).
pub fn front_files(tree: &Path) -> Vec<PathBuf> {
    let mut starts = vec![tree.join("rs/bins/noevia-server/src")];
    if let Ok(entries) = fs::read_dir(tree.join("rs/crates")) {
        let mut names: Vec<_> = entries
            .filter_map(|e| e.ok().map(|e| e.file_name()))
            .filter(|n| !n.as_encoded_bytes().starts_with(b"."))
            .collect();
        names.sort();
        for n in names {
            let src = tree.join("rs/crates").join(n).join("src");
            // The glob matches only a `src` that exists (through links).
            if src.exists() {
                starts.push(src);
            }
        }
    }
    let mut out = Vec::new();
    for s in starts {
        walk(&s, &mut out);
    }
    let rs = tree.join("rs");
    let rs = bytes(&rs);
    out.retain(|p| !excluded(bytes(p), rs));
    out.sort_by(|a, b| bytes(a).cmp(bytes(b)));
    out
}

fn walk(p: &Path, out: &mut Vec<PathBuf>) {
    let Ok(meta) = fs::symlink_metadata(p) else {
        return;
    };
    if meta.is_file() {
        let name = p.file_name().map(|n| n.as_encoded_bytes()).unwrap_or_default();
        if name.ends_with(b".rs") && name != b"tests.rs" {
            out.push(p.to_path_buf());
        }
        return;
    }
    if !meta.is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(p) else {
        return;
    };
    for e in entries.flatten() {
        walk(&e.path(), out);
    }
}

/// `-path "$tree/rs/*/src/*tests/*"`: the prefix, then (any text) `/src/` (any text) `tests/` (any text).
fn excluded(path: &[u8], rs: &[u8]) -> bool {
    let Some(rest) = path.strip_prefix(rs).and_then(|r| r.strip_prefix(b"/")) else {
        return false;
    };
    // `*` before `/src/` may be empty only if the path is `rs//src/...`; find prints no doubled slash, so
    // the first `/src/` with at least one byte before it.
    let mut i = 1usize;
    while i + 5 <= rest.len() {
        if rest.get(i..i + 5) == Some(b"/src/".as_slice()) {
            let after = rest.get(i + 5..).unwrap_or_default();
            if after.windows(6).any(|w| w == b"tests/") {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// `ex_front_named NEEDLE`: some front file holds the needle (`grep -qsF`; an unreadable file is skipped).
pub fn front_named(tree: &Path, needle: &str) -> bool {
    front_files(tree)
        .iter()
        .any(|f| fs::read(f).is_ok_and(|b| contains(&b, needle.as_bytes())))
}

/// `"$(code_body FILE)"` over a path; an unreadable file gives nothing (a missing one too).
fn body(path: &Path) -> Vec<u8> {
    if !path.is_file() {
        return Vec::new();
    }
    fs::read(path).map(|b| code_body(Some(&b))).unwrap_or_default()
}

/// `code_body` of a file the script reads in a `set -e` assignment: `Err` = the silent stop.
fn body_or_abort(tree: &Path, rel: &str) -> Result<Vec<u8>, String> {
    let path = tree.join(rel);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    fs::read(&path)
        .map(|b| code_body(Some(&b)))
        .map_err(|_| sed_abort(rel))
}

/// `ex_front_grep ERE`: some front file's `code_body` has a line matching the extended regex.
pub fn front_grep(tree: &Path, pattern: &str) -> bool {
    front_files(tree).iter().any(|f| text_has(&body(f), pattern))
}

/// `ex_core_serves PATH`: some `core/server/*.cjs` or `core/server/*/*.cjs` (no `.test.cjs`, nothing under
/// `fixtures/`; `[ -f ]` follows links; the glob skips dot names) names `'PATH'` or `"PATH"` in its code.
pub fn core_serves(tree: &Path, path: &str) -> bool {
    let dir = tree.join("core/server");
    let quoted = [format!("'{path}'"), format!("\"{path}\"")];
    let serves = |f: &Path| {
        let name = f.file_name().map(|n| n.as_encoded_bytes()).unwrap_or_default();
        if !name.ends_with(b".cjs") || name.ends_with(b".test.cjs") || name.starts_with(b".") || !f.is_file() {
            return false;
        }
        let code = body(f);
        quoted.iter().any(|q| text_has_fixed(&code, q))
    };
    let Ok(entries) = fs::read_dir(&dir) else {
        return false;
    };
    let mut top: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    top.sort();
    for p in &top {
        if serves(p) {
            return true;
        }
    }
    for d in &top {
        let name = d.file_name().map(|n| n.as_encoded_bytes()).unwrap_or_default();
        if name.starts_with(b".") || name == b"fixtures" || !d.is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(d) else {
            continue;
        };
        if entries.flatten().any(|e| serves(&e.path())) {
            return true;
        }
    }
    false
}

/// `ex_set_has CODE NAME OP`: the first line starting with `const NAME = new Set([` opens a list that runs
/// to the first line holding `]` (the lines joined without separators); true when it names `'OP'`. A list
/// that never closes is false.
pub fn set_has(code: &[u8], name: &str, op: &str) -> bool {
    let head = format!("const {name} = new Set([");
    let op = format!("'{op}'");
    let mut on = false;
    let mut buf: Vec<u8> = Vec::new();
    for line in code.split(|c| *c == b'\n') {
        if !on && line.starts_with(head.as_bytes()) {
            on = true;
            buf.clear();
        }
        if on {
            buf.extend_from_slice(line);
            if contains(line, b"]") {
                return contains(&buf, op.as_bytes());
            }
        }
    }
    false
}

/// `sed -n 's/^PREFIX\(CAPTURE\)SUFFIX$/\1/p'` over `text`, where CAPTURE is `[a-z0-9-][a-z0-9-]*`-like:
/// every line that is `prefix`, then a run of bytes `ok` accepts (at least `min`), then `suffix`. The
/// captures are joined with newlines (the command substitution keeps the inner ones).
pub fn sed_capture(text: &[u8], prefix: &str, min: usize, ok: fn(u8) -> bool, suffix: &[&str]) -> Vec<u8> {
    let mut out: Vec<Vec<u8>> = Vec::new();
    for line in text.split(|c| *c == b'\n') {
        let Some(rest) = line.strip_prefix(prefix.as_bytes()) else {
            continue;
        };
        let n = rest.iter().take_while(|c| ok(**c)).count();
        if n < min {
            continue;
        }
        let Some((cap, tail)) = rest.split_at_checked(n) else {
            continue;
        };
        if suffix.iter().any(|s| tail == s.as_bytes()) {
            out.push(cap.to_vec());
        }
    }
    out.join(&b'\n')
}

fn header_byte(c: u8) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-'
}

fn digit(c: u8) -> bool {
    c.is_ascii_digit()
}

/// `code_body F | { grep -oE '"/internal/NS/[^"]*"' || true; } | tr -d '"' | sort -u` (byte order).
pub fn bridge_literals(code: &[u8], ns: &str) -> Vec<Vec<u8>> {
    let open = format!("\"/internal/{ns}/");
    let open = open.as_bytes();
    let mut found: Vec<Vec<u8>> = Vec::new();
    for line in code.split(|c| *c == b'\n') {
        let mut i = 0usize;
        while i < line.len() {
            let at = line.get(i..).unwrap_or_default();
            if at.starts_with(open) {
                if let Some(end) = at.iter().skip(open.len()).position(|c| *c == b'"') {
                    let close = open.len() + end;
                    found.push(at.get(1..close).unwrap_or_default().to_vec());
                    i += close + 1;
                    continue;
                }
            }
            i += 1;
        }
    }
    found.sort();
    found.dedup();
    found
}

/// `code_has FILE "^…$value…"` where the value came from a sed capture: each line of a multi-line value is
/// its own pattern (`grep -e` reads a newline as a pattern list).
fn code_has_value(src: Option<&[u8]>, head: &str, value: &[u8], tail: &str) -> bool {
    let pattern = format!("{head}{}{tail}", String::from_utf8_lossy(value));
    pattern.split('\n').any(|p| code_has(src, p))
}

fn text(v: &[u8]) -> String {
    String::from_utf8_lossy(v).into_owned()
}

/// `[[ "$ce_path" =~ ^/internal/chat/[a-z0-9-]+(/[a-z0-9-]+)?$ ]]` (C locale).
fn readable_chat_path(p: &[u8]) -> bool {
    let Some(rest) = p.strip_prefix(b"/internal/chat/") else {
        return false;
    };
    let mut parts = rest.split(|c| *c == b'/');
    let first = parts.next().unwrap_or_default();
    let second = parts.next();
    parts.next().is_none()
        && !first.is_empty()
        && first.iter().all(|c| header_byte(*c))
        && second.is_none_or(|s| !s.is_empty() && s.iter().all(|c| header_byte(*c)))
}

/// The relative name the script prints (`${f#"$tree"/rs/}`).
fn rel_rs(tree: &Path, f: &Path) -> String {
    let rs = tree.join("rs");
    let b = bytes(f);
    let r = b
        .strip_prefix(bytes(&rs))
        .and_then(|r| r.strip_prefix(b"/"))
        .unwrap_or(b);
    text(r)
}

/// The native chat executor pairing on an assembled tree.
pub fn chat_executor_pairing(tree: &Path) -> Result<(), String> {
    if !tree.join(CHAT_NATIVE).is_file() {
        if front_named(tree, "NOEVIA_CHAT_EXECUTOR") {
            return Err(format!("{CHAT}: the Rust front names NOEVIA_CHAT_EXECUTOR but has no bins/noevia-server/src/chat_native.rs (the executor moved: update this guard)"));
        }
        return Ok(());
    }
    let front = body_or_abort(tree, CHAT_NATIVE)?;
    let header = sed_capture(&front, "pub const HANDOFF_HEADER: &str = \"", 1, header_byte, &["\";"]);
    if header.is_empty() {
        return Err(format!("{CHAT}: the Rust front's chat_native.rs names no HANDOFF_HEADER"));
    }
    let module = core(tree, "rust-chat-native.cjs");
    match core_requires_file(&core(tree, "index.cjs"), "./rust-chat-native.cjs") {
        Requires::Invalid => return Err(format!("{CHAT}: Core's index.cjs could not be read")),
        Requires::Yes if module.is_file() => {}
        _ => return Err(format!("{CHAT}: the Rust front carries the native executor (chat_native.rs, NOEVIA_CHAT_EXECUTOR) but Core does not load server/rust-chat-native.cjs (no turn would ever be handed off)")),
    }
    let module_src = read_file(&module);
    if !code_has_value(module_src.as_deref(), "^const HANDOFF_HEADER = '", &header, "';") {
        return Err(format!("{CHAT}: the Rust front asks for the hand-off with {} but Core's rust-chat-native.cjs reads another header (no turn would ever be handed off)", text(&header)));
    }
    let prepared = body_or_abort(tree, PREPARED)?;
    let front_v = sed_capture(&prepared, "pub const VERSION: f64 = ", 1, digit, &[";", ".0;"]);
    let core_code = body(&module);
    let core_v = sed_capture(&core_code, "const PREPARED_VERSION = ", 1, digit, &[";"]);
    if front_v.is_empty() || front_v != core_v {
        let or = |v: &[u8]| if v.is_empty() { "unreadable".to_string() } else { text(v) };
        return Err(format!("{CHAT}: the Rust front reads prepared frames of version '{}' but Core's rust-chat-native.cjs writes version '{}'", or(&front_v), or(&core_v)));
    }
    let paths = bridge_literals(&front, "chat");
    if paths.is_empty() {
        return Err(format!("{CHAT}: the Rust front's chat_native.rs names no /internal/chat bridge path"));
    }
    for p in &paths {
        if !readable_chat_path(p) {
            return Err(format!("{CHAT}: the Rust front's chat_native.rs names a bridge path this guard cannot read: {}", text(p)));
        }
        let path = text(p);
        if text_has_fixed(&core_code, &format!("'{path}'")) {
            continue;
        }
        let cut = path.rfind('/').unwrap_or(0);
        let (prefix, op) = (path.get(..=cut).unwrap_or_default(), path.get(cut + 1..).unwrap_or_default());
        let ops = match prefix {
            "/internal/chat/native/" => "NATIVE_OPS",
            "/internal/chat/skills/" => "SKILL_OPS",
            _ => "",
        };
        let served = !ops.is_empty()
            && text_has_fixed(&core_code, &format!("'{prefix}'"))
            && set_has(&core_code, ops, op);
        if !served {
            return Err(format!("{CHAT}: the Rust front's executor calls {path} but Core's rust-chat-native.cjs does not serve it (a Core from before the bridge: the call would answer 404)"));
        }
    }
    let own = tree.join("rs/bins/noevia-server/src/chat_native.rs");
    for f in front_files(tree) {
        if bytes(&f) == bytes(&own) {
            continue;
        }
        for p in bridge_literals(&body(&f), "chat") {
            if p.is_empty() {
                continue;
            }
            let path = text(&p);
            if !core_serves(tree, &path) {
                return Err(format!("{CHAT}: the Rust front calls {path} ({}) but no Core server module serves it (a Core from before the bridge: the call would answer 404)", rel_rs(tree, &f)));
            }
        }
    }
    Ok(())
}

/// `ENGINE_PATH`'s capture `\(\/internal\/code\/[a-z0-9-]*\)` (the name may be empty), every matching
/// line, joined with newlines.
fn engine_path(front: &[u8]) -> Vec<u8> {
    engine_lines(front).join(&b'\n')
}

fn engine_lines(front: &[u8]) -> Vec<Vec<u8>> {
    let prefix = b"const ENGINE_PATH: &str = \"";
    front
        .split(|c| *c == b'\n')
        .filter_map(|l| {
            let rest = l.strip_prefix(prefix.as_slice())?;
            let name = rest.strip_prefix(b"/internal/code/".as_slice())?;
            let n = name.iter().take_while(|c| header_byte(**c)).count();
            (name.get(n..) == Some(b"\";".as_slice())).then(|| rest.get(..15 + n).unwrap_or_default().to_vec())
        })
        .collect()
}

/// The Code executor pairing on an assembled tree.
pub fn code_executor_pairing(tree: &Path) -> Result<(), String> {
    if !tree.join(CODE_ROUTES).is_file() {
        if front_named(tree, "NOEVIA_CODE_EXECUTOR") {
            return Err(format!("{CODE}: the Rust front names NOEVIA_CODE_EXECUTOR but has no bins/noevia-server/src/code_routes.rs (the executor moved: update this guard)"));
        }
        return Ok(());
    }
    let front = body_or_abort(tree, CODE_ROUTES)?;
    let path = engine_path(&front);
    if path.is_empty() {
        return Err(format!("{CODE}: the Rust front's code_routes.rs names no ENGINE_PATH"));
    }
    let module = core(tree, "rust-code-executor.cjs");
    let index = read_file(&core(tree, "index.cjs"));
    match core_requires_file(&core(tree, "index.cjs"), "./rust-code-executor.cjs") {
        Requires::Invalid => return Err(format!("{CODE}: Core's index.cjs could not be read")),
        Requires::Yes if module.is_file() => {}
        _ => return Err(format!("{CODE}: the Rust front runs Code tasks (code_routes.rs, NOEVIA_CODE_EXECUTOR=rust) but Core does not load server/rust-code-executor.cjs (no engine facts: every start would fail)")),
    }
    let module_src = read_file(&module);
    if !code_has_value(module_src.as_deref(), "^const PATH = '", &path, "';") {
        return Err(format!("{CODE}: the Rust front asks for engine facts at {} but Core's rust-code-executor.cjs serves another path", text(&path)));
    }
    if !code_has(index.as_deref(), "codeEngineBridge[(]req, res[)]") {
        return Err(format!("{CODE}: Core's index.cjs does not mount the engine facts bridge the Rust front asks"));
    }
    let switch = text_has_fixed(&front, "pub const SWITCH: &str = \"NOEVIA_CODE_EXECUTOR\";")
        && text_has_fixed(&front, "get(SWITCH).as_deref() == Some(\"rust\")")
        && code_has(module_src.as_deref(), "NOEVIA_CODE_EXECUTOR[[:space:]]*===[[:space:]]*'rust'");
    if !switch {
        return Err(format!("{CODE}: the Rust front's NOEVIA_CODE_EXECUTOR=rust and Core's frontOwnsCode do not read the same switch value (Code tasks would run in both, or in neither)"));
    }
    let files = front_files(tree);
    let bodies: Vec<(PathBuf, Vec<u8>)> = files.into_iter().map(|f| {
        let b = body(&f);
        (f, b)
    }).collect();
    for (f, b) in &bodies {
        for p in bridge_literals(b, "code") {
            if p.is_empty() || p == path {
                continue;
            }
            let lit = text(&p);
            if !core_serves(tree, &lit) {
                return Err(format!("{CODE}: the Rust front calls {lit} ({}) but no Core server module serves it (a Core from before the bridge: the call would answer 404)", rel_rs(tree, f)));
            }
        }
    }
    let role = bodies
        .iter()
        .any(|(_, b)| text_has(b, r"^[[:space:]]*(pub(\([a-z]+\))? )?fn role_endpoint\b"));
    if role
        && !(code_has(module_src.as_deref(), "^function roleFacts[(]")
            && code_has(index.as_deref(), "role:[[:space:]]*codeRoleEndpoint"))
    {
        return Err(format!("{CODE}: the Rust front's Planner pipeline and review gate (role_endpoint) need the role engine's endpoint in Core's engine facts but Core has no roleFacts (a Core from before noevia-core#378: every Planner start is refused)"));
    }
    Ok(())
}
