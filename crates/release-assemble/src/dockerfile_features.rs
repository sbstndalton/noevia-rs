//! noevia `deploy/tools/lib/dockerfile-rs-features.cjs` in Rust (council p23): [`prove_features`] is
//! `proveFeatures(text, cargo)`, the proof of which Cargo features the release image's front binary is built with.
//! [`crate::rs_capability::derive_features`] closes them over the `[features]` graph, so a capability literal
//! under `#[cfg(feature = "F")]` can be read as the shipped binary has it.
//!
//! It is a reader, not an evaluator: it never runs a shell. It proves one narrow shape and refuses all others:
//! - the final stage's chain starts at the runtime base `node:22-bookworm`; no `ONBUILD`/`SHELL` and no `RUN`
//!   naming the binary or `/usr/local` in it; exactly one `COPY`/`ADD` can write `/usr/local/bin/noevia-server`,
//!   and that is `COPY --from=<earlier stage> /out/ /usr/local/bin/` (or the file form);
//! - that stage's whole chain is `FROM rust:<version>-slim-bookworm`, `ENV RUSTUP_TOOLCHAIN=<version>
//!   CARGO_TERM_COLOR=never`, `COPY rs/ /src/`, `WORKDIR /src` and one `RUN`, which is either the literal
//!   `[mkdir -p /out && ]cargo … && cp target/release/noevia-server /out/noevia-server`, or the production program
//!   (`features=LIST;` then `if grep -q[x] … then features="$features,F"; fi;` selectors evaluated against the
//!   same Cargo.toml, then the build, copy and `NOEVIA_LEGACY_UPSTREAM` self-check);
//! - the build is exactly one plain `cargo build|b --release -p noevia-server` with only `--locked`,
//!   `--no-default-features`, `--bin noevia-server` and literal `--features`/`-F` beside it.
//!
//! Heredoc instructions anywhere and a parser directive that changes the escape character refuse the file.
//!
//! Port notes (behaviour, not lines): the helper's regular expressions are read with ECMAScript semantics: `\s`
//! and `trim()` are the ECMAScript white-space set (with U+FEFF, without U+0085), `.` stops at the four line
//! terminators, `/i` matches ASCII letters only (no non-ASCII case folding without the `u` flag), `\d` and `\b`
//! are ASCII. Paths follow `path.posix` (`normalize`, `join`, `basename`). JS strings are UTF-16; every rule here
//! compares or cuts at ASCII characters only, so reading by `char` gives the same words.
//!
//! One difference, stricter (never `Ok` where the helper throws): the production program's `if [ -f
//! bins/noevia-server/Cargo.toml ]` is read with a literal dot. The helper's pattern leaves it unescaped, so it
//! also proves `CargoXtoml`, a file the shell never finds (it then builds no front at all): noevia#2872.
use regex::Regex;
use std::fmt;
use std::sync::LazyLock;

/// Where the runtime image keeps the front binary.
pub const BIN: &str = "/usr/local/bin/noevia-server";
/// The front's package (and binary) name.
pub const PKG: &str = "noevia-server";
const PRODUCING: &[&str] = &["build", "b", "install", "rustc", "run", "r", "test", "t", "bench"];
const NONPRODUCING: &[&str] =
    &["fetch", "metadata", "fmt", "check", "c", "clippy", "doc", "d", "tree", "vendor", "version", "help"];

/// A refusal, with the helper's words (shown as `Dockerfile: <reason>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fail(pub String);

impl fmt::Display for Fail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Dockerfile: {}", self.0)
    }
}

fn fail<T>(m: impl Into<String>) -> Result<T, Fail> {
    Err(Fail(m.into()))
}

/// What the build stage proves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proof {
    /// The `--features` items, `noevia-server/` prefix removed, in command order (duplicates kept).
    pub features: Vec<String>,
    /// `--no-default-features` was given.
    pub no_default: bool,
    /// The (lower-cased) name of the stage the runtime copies the binary from.
    pub build_stage: String,
}

/// One logical Dockerfile instruction: upper-cased keyword and its arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instruction {
    pub kw: String,
    pub args: String,
}

// ---- ECMAScript character classes -------------------------------------------------------------------------

/// ECMAScript `\s` (WhiteSpace and LineTerminator), which is also what `trim()` removes.
pub fn js_ws(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n'
            | '\u{b}'
            | '\u{c}'
            | '\r'
            | ' '
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

/// The same set as a regex class, for the patterns below.
const WS: &str = r"[\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}]";

fn js_trim(s: &str) -> &str {
    s.trim_matches(js_ws)
}

fn ascii_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// `str.split(/\s+/).filter(Boolean)`.
fn js_words(s: &str) -> Vec<&str> {
    s.split(js_ws).filter(|w| !w.is_empty()).collect()
}

/// `[0-9]+(?:\.[0-9]+)*`, whole string.
fn dotted_version(s: &str) -> bool {
    s.split('.').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// `[A-Za-z0-9_-]+`, whole string.
fn feature_name(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

// ---- instructions ------------------------------------------------------------------------------------------

/// `text.split(/\r?\n/)`.
fn physical_lines(text: &str) -> Vec<&str> {
    let parts: Vec<&str> = text.split('\n').collect();
    let last = parts.len().saturating_sub(1);
    parts
        .into_iter()
        .enumerate()
        .map(|(k, p)| if k < last { p.strip_suffix('\r').unwrap_or(p) } else { p })
        .collect()
}

/// `/^\s*#\s*(escape|syntax)\s*=/i`.
fn directive_line(l: &str) -> bool {
    let Some(rest) = l.trim_start_matches(js_ws).strip_prefix('#') else {
        return false;
    };
    let rest = rest.trim_start_matches(js_ws);
    let Some(head) = rest.get(..6) else {
        return false;
    };
    if !head.eq_ignore_ascii_case("escape") && !head.eq_ignore_ascii_case("syntax") {
        return false;
    }
    rest.get(6..).is_some_and(|r| r.trim_start_matches(js_ws).starts_with('='))
}

/// The helper's `instructions(text)`: logical instructions after comment removal and line continuation.
pub fn instructions(text: &str) -> Result<Vec<Instruction>, Fail> {
    let physical = physical_lines(text);
    for l in &physical {
        if directive_line(l) && l.to_ascii_lowercase().contains("escape") {
            return fail("a parser directive changes the escape character");
        }
    }
    let mut out: Vec<String> = Vec::new();
    let mut cur: Option<String> = None;
    for raw in &physical {
        let line = raw.trim_end_matches(js_ws);
        // Comment lines vanish, also inside a continuation.
        if line.trim_start_matches(js_ws).starts_with('#') {
            continue;
        }
        if cur.is_none() && js_trim(line).is_empty() {
            continue;
        }
        let (body, cont) = match line.strip_suffix('\\') {
            Some(b) => (b, true),
            None => (line, false),
        };
        let mut joined = cur.take().unwrap_or_default();
        joined.push_str(body);
        if cont {
            cur = Some(joined);
            continue;
        }
        out.push(js_trim(&joined).to_string());
    }
    if cur.is_some() {
        return fail("the file ends inside a continued instruction");
    }
    Ok(out
        .iter()
        .filter(|s| !s.is_empty())
        .map(|s| {
            let cut = s.find(js_ws).unwrap_or(s.len());
            let (kw, rest) = s.split_at(cut);
            Instruction { kw: kw.to_uppercase(), args: rest.trim_start_matches(js_ws).to_string() }
        })
        .collect())
}

// ---- stages ------------------------------------------------------------------------------------------------

#[derive(Debug)]
struct Stage {
    base: String,
    name: Option<String>,
    ins: Vec<Instruction>,
}

fn stages(text: &str) -> Result<Vec<Stage>, Fail> {
    let mut list: Vec<Stage> = Vec::new();
    for ins in instructions(text)? {
        // Heredoc bodies are data and can contain apparent FROM/COPY instructions: refused file-wide.
        if matches!(ins.kw.as_str(), "RUN" | "COPY" | "ADD") && ins.args.contains("<<") {
            return fail("heredoc instruction data cannot prove the shipped binary");
        }
        if ins.kw == "FROM" {
            if ins.args.starts_with("--") {
                return fail("unsupported FROM options");
            }
            // /^(?:--\S+\s+)*(\S+)(?:\s+AS\s+(\S+))?\s*$/i on arguments that do not start with "--".
            let (base, name) = match js_words(&ins.args).as_slice() {
                [base] => (base.to_string(), None),
                [base, kw, name] if kw.eq_ignore_ascii_case("as") => (base.to_string(), Some(name.to_lowercase())),
                _ => return fail(format!("unreadable FROM {}", ins.args)),
            };
            list.push(Stage { base, name, ins: Vec::new() });
        } else if let Some(last) = list.last_mut() {
            last.ins.push(ins);
        } else if ins.kw != "ARG" {
            return fail(format!("{} before the first FROM", ins.kw));
        }
    }
    if list.is_empty() {
        return fail("no FROM");
    }
    let mut seen: Vec<&str> = Vec::new();
    for s in &list {
        if let Some(n) = s.name.as_deref() {
            if seen.contains(&n) {
                return fail(format!("stage {n} is defined twice"));
            }
            seen.push(n);
        }
    }
    Ok(list)
}

fn stage_label(all: &[Stage], k: usize) -> String {
    all.get(k).and_then(|s| s.name.clone()).unwrap_or_else(|| k.to_string())
}

/// The stage plus the stages it inherits from, root first (indices). A base that is not an earlier stage
/// name is an external image and ends the chain.
fn chain_of(all: &[Stage], stage: usize) -> Result<Vec<usize>, Fail> {
    let mut chain = vec![stage];
    let mut cur = stage;
    loop {
        let Some(s) = all.get(cur) else { return fail("internal: stage index") };
        if s.base.contains('$') {
            return fail(format!("stage {} has an unresolved base image {}", stage_label(all, cur), s.base));
        }
        let want = s.base.to_lowercase();
        let Some(parent) = all.iter().position(|p| p.name.as_deref() == Some(want.as_str())) else {
            break;
        };
        if parent >= cur {
            return fail(format!("stage {} inherits from a stage defined later", stage_label(all, cur)));
        }
        chain.insert(0, parent);
        cur = parent;
    }
    Ok(chain)
}

// ---- shell -------------------------------------------------------------------------------------------------

/// One shell word: its value with quotes removed, its raw text, and whether it holds an expansion or glob.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Word {
    pub v: String,
    pub raw: String,
    pub dollar: bool,
    pub glob: bool,
    /// `$(...)` and backtick bodies.
    pub subst: Vec<String>,
}

#[derive(Debug)]
enum Tok {
    W(Word),
    Op(String),
    Redir { v: String, needs_target: bool },
}

/// A redirection: operator (with fd prefix and `&N` target) and, for a file target, the word.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redir {
    pub v: String,
    pub target: Option<String>,
}

/// A command group between operators.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Segment {
    pub words: Vec<Word>,
    pub redirs: Vec<Redir>,
    pub before: Option<String>,
    pub after: Option<String>,
}

fn sl(s: &[char], a: usize, b: usize) -> String {
    let b = b.min(s.len());
    s.get(a.min(b)..b).map(|x| x.iter().collect()).unwrap_or_default()
}

fn index_of(s: &[char], c: char, from: usize) -> Option<usize> {
    s.iter().enumerate().skip(from).find(|(_, x)| **x == c).map(|(k, _)| k)
}

/// The helper's `shell(src)`: words and operators of one RUN command. Quotes are honoured; `$`, backticks and
/// globs are flagged on the word so callers can refuse them; `$(...)` and backtick bodies are kept.
pub fn shell(src: &str) -> Result<Vec<Segment>, Fail> {
    let s: Vec<char> = src.chars().collect();
    let n = s.len();
    let at = |k: usize| s.get(k).copied();
    let mut toks: Vec<Tok> = Vec::new();
    let mut w: Option<Word> = None;
    let mut i = 0usize;
    fn flush(w: &mut Option<Word>, toks: &mut Vec<Tok>) {
        if let Some(word) = w.take() {
            toks.push(Tok::W(word));
        }
    }
    while let Some(c) = at(i) {
        if c == ' ' || c == '\t' || c == '\n' {
            flush(&mut w, &mut toks);
            i += 1;
            continue;
        }
        if c == '#' && w.is_none() {
            return fail("shell comment inside a RUN command");
        }
        if (c == '&' && at(i + 1) == Some('&')) || (c == '|' && at(i + 1) == Some('|')) {
            flush(&mut w, &mut toks);
            toks.push(Tok::Op(format!("{c}{c}")));
            i += 2;
            continue;
        }
        let prev_redir = i.checked_sub(1).and_then(at).is_some_and(|p| p == '<' || p == '>');
        if matches!(c, '|' | ';' | '(' | ')') || (c == '&' && !prev_redir) {
            flush(&mut w, &mut toks);
            toks.push(Tok::Op(c.to_string()));
            i += 1;
            continue;
        }
        if c == '>' || c == '<' {
            let mut pre = String::new();
            match w.take() {
                Some(word) if !word.v.is_empty() && word.v.bytes().all(|b| b.is_ascii_digit()) => pre = word.v,
                other => {
                    w = other;
                    flush(&mut w, &mut toks);
                }
            }
            let mut j = i + 1;
            if at(j) == Some(c) {
                j += 1;
            }
            let mut target: Option<String> = None;
            if at(j) == Some('&') {
                // /^&(\d+|-)/
                let digits = s.iter().skip(j + 1).take_while(|x| x.is_ascii_digit()).count();
                let len = if digits > 0 {
                    digits
                } else if at(j + 1) == Some('-') {
                    1
                } else {
                    return fail("unreadable redirection");
                };
                target = Some(sl(&s, j, j + 1 + len));
                j += 1 + len;
            }
            // pre + src.slice(i, j).replace(/&.*/, '') + (target || '')
            let op: String = sl(&s, i, j).split('&').next().unwrap_or_default().to_string();
            let needs_target = target.is_none();
            toks.push(Tok::Redir { v: format!("{pre}{op}{}", target.unwrap_or_default()), needs_target });
            i = j;
            continue;
        }
        let word = w.get_or_insert_with(Word::default);
        if c == '\'' {
            let Some(e) = index_of(&s, '\'', i + 1) else {
                return fail("unterminated quote in a RUN command");
            };
            let lit = sl(&s, i + 1, e);
            if lit.contains('$') || lit.contains('`') {
                word.dollar = true;
            }
            word.v.push_str(&lit);
            word.raw.push_str(&sl(&s, i, e + 1));
            i = e + 1;
            continue;
        }
        if c == '"' {
            let mut j = i + 1;
            let mut lit = String::new();
            loop {
                let Some(x) = at(j) else {
                    return fail("unterminated quote in a RUN command");
                };
                if x == '\\' && j + 1 < n {
                    if let Some(y) = at(j + 1) {
                        lit.push(y);
                    }
                    j += 2;
                    continue;
                }
                if x == '"' {
                    break;
                }
                if x == '$' || x == '`' {
                    word.dollar = true;
                }
                lit.push(x);
                j += 1;
            }
            word.v.push_str(&lit);
            word.raw.push_str(&sl(&s, i, j + 1));
            i = j + 1;
            continue;
        }
        if c == '\\' {
            if let Some(y) = at(i + 1) {
                word.v.push(y);
            }
            word.raw.push_str(&sl(&s, i, i + 2));
            i += 2;
            continue;
        }
        if c == '`' {
            let Some(e) = index_of(&s, '`', i + 1) else {
                return fail("unterminated backtick");
            };
            word.dollar = true;
            word.subst.push(sl(&s, i + 1, e));
            let body = sl(&s, i, e + 1);
            word.v.push_str(&body);
            word.raw.push_str(&body);
            i = e + 1;
            continue;
        }
        if c == '$' {
            word.dollar = true;
            if at(i + 1) == Some('(') {
                let mut depth = 0usize;
                let mut j = i + 1;
                while let Some(x) = at(j) {
                    if x == '(' {
                        depth += 1;
                    } else if x == ')' {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            break;
                        }
                    }
                    j += 1;
                }
                if j >= n {
                    return fail("unterminated $(");
                }
                word.subst.push(sl(&s, i + 2, j));
                let body = sl(&s, i, j + 1);
                word.v.push_str(&body);
                word.raw.push_str(&body);
                i = j + 1;
                continue;
            }
            if at(i + 1) == Some('{') {
                let Some(e) = index_of(&s, '}', i) else {
                    return fail("unterminated ${");
                };
                let body = sl(&s, i, e + 1);
                word.v.push_str(&body);
                word.raw.push_str(&body);
                i = e + 1;
                continue;
            }
        }
        if c == '*' || c == '?' || c == '[' {
            word.glob = true;
        }
        word.v.push(c);
        word.raw.push(c);
        i += 1;
    }
    flush(&mut w, &mut toks);
    // Segments: command groups between operators.
    let mut segs: Vec<Segment> = Vec::new();
    let mut cur = Segment::default();
    let mut it = toks.into_iter();
    while let Some(t) = it.next() {
        match t {
            Tok::Op(v) => {
                cur.after = Some(v.clone());
                segs.push(std::mem::take(&mut cur));
                cur.before = Some(v);
            }
            Tok::Redir { v, needs_target: true } => match it.next() {
                Some(Tok::W(tgt)) => cur.redirs.push(Redir { v, target: Some(tgt.v) }),
                _ => return fail("redirection without a target"),
            },
            Tok::Redir { v, needs_target: false } => cur.redirs.push(Redir { v, target: None }),
            Tok::W(word) => cur.words.push(word),
        }
    }
    segs.push(cur);
    Ok(segs
        .into_iter()
        .filter(|s| !s.words.is_empty() || !s.redirs.is_empty() || s.before.is_some() || s.after.is_some())
        .collect())
}

// ---- cargo -------------------------------------------------------------------------------------------------

#[derive(Debug, Default)]
struct CargoBuild {
    sub: String,
    packages: Vec<String>,
    bins: Vec<String>,
    features: Vec<String>,
    no_default: bool,
    options: Vec<String>,
}

/// `parseCargo(seg, 0)`: `None` for a non-producing subcommand.
fn parse_cargo(seg: &Segment) -> Result<Option<CargoBuild>, Fail> {
    for x in &seg.words {
        if x.dollar || x.glob {
            return fail(format!("a cargo command contains an expansion or glob ({}); refusing", x.raw));
        }
    }
    let w: Vec<&str> = seg.words.iter().skip(1).map(|x| x.v.as_str()).collect();
    let mut args = w.into_iter();
    let sub = match args.next() {
        Some(s) if !s.starts_with('-') && !s.starts_with('+') => s,
        other => {
            return fail(format!(
                "cargo is called with an unsupported global option ({})",
                other.unwrap_or("none")
            ))
        }
    };
    if NONPRODUCING.contains(&sub) {
        return Ok(None);
    }
    if !PRODUCING.contains(&sub) {
        return fail(format!("cargo subcommand \"{sub}\" may build the binary and is not understood"));
    }
    let mut info = CargoBuild { sub: sub.to_string(), ..CargoBuild::default() };
    while let Some(a) = args.next() {
        let (name, inline) = match a.find('=') {
            Some(eq) if a.starts_with("--") && eq > 0 => (a.get(..eq).unwrap_or(a), a.get(eq + 1..)),
            _ => (a, None),
        };
        let mut val = |opt: &str| -> Result<String, Fail> {
            if let Some(v) = inline {
                return Ok(v.to_string());
            }
            match args.next() {
                Some(v) if !v.starts_with('-') => Ok(v.to_string()),
                _ => fail(format!("cargo {opt} has no value")),
            }
        };
        match name {
            "--release" | "--locked" | "--no-default-features" if inline.is_some() => {
                return fail("boolean cargo option has a value")
            }
            "--release" | "--locked" => info.options.push(name.to_string()),
            "--no-default-features" => info.no_default = true,
            "-p" | "--package" => {
                let v = val(name)?;
                info.packages.push(v);
            }
            "--bin" => {
                let v = val(name)?;
                info.bins.push(v);
            }
            "--features" | "-F" => {
                let v = val(name)?;
                info.features.extend(v.split(',').map(str::to_string));
            }
            _ => return fail(format!("cargo {sub} uses an option outside the supported set: {a}")),
        }
    }
    if sub != "build" && sub != "b" {
        return fail(format!("cargo {sub} could produce {PKG} and is not a supported build command"));
    }
    Ok(Some(info))
}

// ---- paths (path.posix) ------------------------------------------------------------------------------------

/// `path.posix.normalize`.
pub fn normalize(p: &str) -> String {
    if p.is_empty() {
        return ".".to_string();
    }
    let abs = p.starts_with('/');
    let trailing = p.ends_with('/');
    let mut stack: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if stack.last().is_some_and(|t| *t != "..") {
                    stack.pop();
                } else if !abs {
                    stack.push("..");
                }
            }
            s => stack.push(s),
        }
    }
    let mut out = stack.join("/");
    if out.is_empty() {
        return if abs {
            "/".to_string()
        } else if trailing {
            "./".to_string()
        } else {
            ".".to_string()
        };
    }
    if trailing {
        out.push('/');
    }
    if abs {
        format!("/{out}")
    } else {
        out
    }
}

/// `path.posix.join(a, b)`.
pub fn join(a: &str, b: &str) -> String {
    let joined = [a, b].iter().filter(|x| !x.is_empty()).copied().collect::<Vec<_>>().join("/");
    if joined.is_empty() {
        ".".to_string()
    } else {
        normalize(&joined)
    }
}

/// `path.posix.basename(p)`.
pub fn basename(p: &str) -> &str {
    let t = p.trim_end_matches('/');
    t.rsplit('/').next().unwrap_or_default()
}

fn resolve_dir(workdir: &str, p: &str, what: &str) -> Result<String, Fail> {
    if p.contains('$') {
        return fail(format!("{what} uses an unresolved variable ({p})"));
    }
    Ok(normalize(&if p.starts_with('/') { p.to_string() } else { join(workdir, p) }))
}

/// `writes(srcs, dest, target)`: can a COPY/ADD with these sources and (normalized) destination write
/// `target`?
pub fn writes(srcs: &[String], dest: &str, target: &str) -> bool {
    let dir = dest.ends_with('/')
        || dest == "."
        || dest.ends_with("/.")
        || srcs.len() > 1
        || srcs.iter().any(|s| {
            s.contains(['*', '?', '[']) || s.ends_with('/') || s.ends_with("/.") || s == "."
        });
    let d = match dest.trim_end_matches('/') {
        "" => "/",
        d => d,
    };
    if d == target {
        return true;
    }
    // A directory copy can place it.
    let prefix = if d == "/" { "/".to_string() } else { format!("{d}/") };
    if target.starts_with(&prefix) {
        return true;
    }
    dir && srcs.iter().any(|s| join(d, basename(s)) == target)
}

struct CopyIns {
    from: Option<String>,
    srcs: Vec<String>,
    dest: String,
}

fn copy_of(ins: &Instruction, workdir: &str) -> Result<CopyIns, Fail> {
    if ins.args.trim_start_matches(js_ws).starts_with('[') {
        return fail(format!("{} in JSON form cannot be checked", ins.kw));
    }
    let mut words: Vec<String> = js_words(&ins.args).into_iter().map(str::to_string).collect();
    let mut from = None;
    while words.first().is_some_and(|x| x.starts_with("--")) {
        let first = words.remove(0);
        match first.strip_prefix("--from=") {
            Some(f) if !f.is_empty() && ins.kw == "COPY" => from = Some(f.to_string()),
            _ => return fail(format!("{} uses an option other than --from ({first})", ins.kw)),
        }
    }
    if words.len() < 2 {
        return fail(format!("unreadable {}", ins.kw));
    }
    if let Some(x) = words.iter().find(|x| x.contains('$')) {
        return fail(format!("{} uses an unresolved variable ({x})", ins.kw));
    }
    let Some(dest) = words.pop() else { return fail(format!("unreadable {}", ins.kw)) };
    let mut d = normalize(&if dest.starts_with('/') { dest.clone() } else { join(workdir, &dest) });
    if dest == "." && !d.ends_with('/') {
        d.push('/');
    }
    Ok(CopyIns { from, srcs: words, dest: d })
}

// ---- the front build ---------------------------------------------------------------------------------------

fn pattern(p: &LazyLock<Result<Regex, regex::Error>>) -> Result<&Regex, Fail> {
    p.as_ref().map_err(|e| Fail(format!("internal pattern: {e}")))
}

static PREFIX: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
    Regex::new(&format!(
        r"^set -e;{WS}*mkdir -p /out;{WS}*if \[ -f bins/noevia-server/Cargo\.toml \]; then{WS}*features=([A-Za-z0-9_,-]+);{WS}*"
    ))
});
static SELECTOR: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"^if grep -(qx|q) '([^']+)' bins/noevia-server/Cargo\.toml; then features="\$features,([A-Za-z0-9_-]+)"; fi;{WS}*"#
    ))
});
static PROGRAM_TAIL: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"^(cargo(?s:.)*?);{WS}*cp target/release/noevia-server /out/noevia-server;{WS}*/out/noevia-server 2>&1 \| grep -q NOEVIA_LEGACY_UPSTREAM;{WS}*else{WS}*echo "noevia-rs in this tree has no bins/noevia-server: the image ships without the Rust front";{WS}*fi$"#
    ))
});
static UNCONDITIONAL: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
    Regex::new(r"^(?:mkdir -p /out && )?(cargo(?s:.)*?) && cp target/release/noevia-server /out/noevia-server$")
});

fn group<'t>(c: &regex::Captures<'t>, k: usize) -> &'t str {
    c.get(k).map(|m| m.as_str()).unwrap_or_default()
}

/// `frontRun(text, cargo)`: the complete supported front RUN grammar. The fixed selector language is
/// evaluated against the same Cargo.toml, never by a shell; only its literal result replaces the one
/// `"$features"` argument.
fn front_run(text: &str, cargo: &str) -> Result<(Vec<String>, bool), Fail> {
    let lead = text.trim_start_matches(js_ws);
    if lead.starts_with("--") || lead.starts_with('[') || text.contains("<<") {
        return fail("unsupported RUN form");
    }
    let command = if let Some(prefix) = pattern(&PREFIX)?.captures(text) {
        let mut features: Vec<String> = Vec::new();
        for f in group(&prefix, 1).split(',') {
            if !features.iter().any(|x| x == f) {
                features.push(f.to_string());
            }
        }
        let mut tail = text.get(prefix.get(0).map_or(0, |m| m.end())..).unwrap_or_default();
        while tail.starts_with("if grep ") {
            let Some(m) = pattern(&SELECTOR)?.captures(tail) else {
                return fail("unsupported feature selector");
            };
            let (mode, pat, name) = (group(&m, 1), group(&m, 2), group(&m, 3));
            let exact = pat == format!("{name} = \\[\\]");
            let head = pat == format!("^{name} = ");
            if (mode == "qx" && !exact) || (mode == "q" && !head) {
                return fail("unsupported feature predicate");
            }
            let line_hit = |line: &str| {
                if exact {
                    line == format!("{name} = []")
                } else {
                    line.starts_with(&format!("{name} = "))
                }
            };
            if cargo.split('\n').any(line_hit) && !features.iter().any(|x| x == name) {
                features.push(name.to_string());
            }
            tail = tail.get(m.get(0).map_or(0, |x| x.end())..).unwrap_or_default();
        }
        let Some(m) = pattern(&PROGRAM_TAIL)?.captures(tail) else {
            return fail("unsupported complete front build/output program");
        };
        group(&m, 1).replacen("\"$features\"", &features.join(","), 1)
    } else {
        // Literal unconditional build form, also used for the adversarial probe suite.
        let Some(m) = pattern(&UNCONDITIONAL)?.captures(text) else {
            return fail("unsupported unconditional front build/output program");
        };
        group(&m, 1).to_string()
    };
    let segments = shell(&command)?;
    let seg = match segments.as_slice() {
        [seg]
            if seg.redirs.is_empty()
                && seg.before.is_none()
                && seg.after.is_none()
                && seg.words.first().is_some_and(|w| w.v == "cargo") =>
        {
            seg
        }
        _ => return fail("exactly one plain producing cargo command is required"),
    };
    let build = match parse_cargo(seg)? {
        Some(b)
            if (b.sub == "build" || b.sub == "b")
                && b.packages.len() == 1
                && b.packages.first().is_some_and(|p| p == PKG)
                && b.bins.iter().all(|x| x == PKG)
                && b.options.iter().any(|o| o == "--release") =>
        {
            b
        }
        _ => return fail("unsupported binary/package build"),
    };
    let mut features = Vec::new();
    for item in &build.features {
        let name = item.strip_prefix("noevia-server/").unwrap_or(item);
        if !feature_name(name) {
            return fail("feature must be a literal local/package feature");
        }
        features.push(name.to_string());
    }
    Ok((features, build.no_default))
}

/// `proveBuild(all, source, cargo)`: the whole chain of the build stage, toolchain setup included, so an
/// inherited stage cannot hide a second build or an output overwrite.
fn prove_build(all: &[Stage], source: usize, cargo: &str) -> Result<(Vec<String>, bool), Fail> {
    let chain = chain_of(all, source)?;
    let root_base = chain.first().and_then(|k| all.get(*k)).map(|s| s.base.as_str()).unwrap_or_default();
    let rust_base = root_base
        .strip_prefix("rust:")
        .and_then(|r| r.strip_suffix("-slim-bookworm"))
        .is_some_and(dotted_version);
    if !rust_base {
        return fail("unsupported front base");
    }
    let ins: Vec<&Instruction> = chain.iter().filter_map(|k| all.get(*k)).flat_map(|s| s.ins.iter()).collect();
    let toolchain = |a: &str| {
        a.strip_prefix("RUSTUP_TOOLCHAIN=")
            .and_then(|r| r.strip_suffix(" CARGO_TERM_COLOR=never"))
            .is_some_and(dotted_version)
    };
    match ins.as_slice() {
        [env, copy, workdir, run]
            if env.kw == "ENV"
                && toolchain(env.args.as_str())
                && copy.kw == "COPY"
                && copy.args == "rs/ /src/"
                && workdir.kw == "WORKDIR"
                && workdir.args == "/src"
                && run.kw == "RUN" =>
        {
            front_run(&run.args, cargo)
        }
        _ => fail("unsupported complete front stage chain"),
    }
}

/// `/noevia-server|\/usr\/local\/bin|\/usr\/local\b/` (the second alternative is inside the third).
fn names_binary(args: &str) -> bool {
    args.contains("noevia-server")
        || args.match_indices("/usr/local").any(|(k, m)| {
            args.get(k + m.len()..).and_then(|r| r.chars().next()).is_none_or(|c| !ascii_word(c))
        })
}

/// The helper's `proveFeatures(text, cargo)`.
pub fn prove_features(text: &str, cargo: &str) -> Result<Proof, Fail> {
    let all = stages(text)?;
    let final_stage = all.len().saturating_sub(1);
    let chain = chain_of(&all, final_stage)?;
    let root_base = chain.first().and_then(|k| all.get(*k)).map(|s| s.base.as_str());
    if root_base != Some("node:22-bookworm") {
        return fail("unsupported runtime base");
    }
    let mut workdir = "/".to_string();
    let mut hit: Option<(usize, &Instruction, CopyIns)> = None;
    let mut count = 0usize;
    for &k in &chain {
        let Some(st) = all.get(k) else { continue };
        for ins in &st.ins {
            if ins.kw == "ONBUILD" || ins.kw == "SHELL" {
                return fail(format!("{} in runtime chain", ins.kw));
            }
            if ins.kw == "WORKDIR" {
                workdir = resolve_dir(&workdir, js_trim(&ins.args), "WORKDIR")?;
                continue;
            }
            if ins.kw == "RUN" && names_binary(&ins.args) {
                return fail("runtime RUN may overwrite binary");
            }
            if ins.kw != "COPY" && ins.kw != "ADD" {
                continue;
            }
            let c = copy_of(ins, &workdir)?;
            if writes(&c.srcs, &c.dest, BIN) {
                count += 1;
                hit = Some((k, ins, c));
            }
        }
    }
    let (stage, ins, c) = match hit {
        Some(h) if count == 1 => h,
        _ => return fail("runtime binary must be written exactly once"),
    };
    let one = |want: &str| c.srcs.len() == 1 && c.srcs.first().is_some_and(|s| s == want);
    let output_dir = one("/out/") && c.dest == "/usr/local/bin/";
    let output_file = one("/out/noevia-server") && c.dest == BIN;
    let from = match c.from.as_deref() {
        Some(f) if ins.kw == "COPY" && (output_dir || output_file) => f.to_lowercase(),
        _ => return fail("runtime must COPY the proven output from one stage"),
    };
    let source = match all.iter().position(|s| s.name.as_deref() == Some(from.as_str())) {
        Some(s) if s < stage => s,
        _ => return fail("runtime copy must name an earlier local stage"),
    };
    let (features, no_default) = prove_build(&all, source, cargo)?;
    Ok(Proof { features, no_default, build_stage: from })
}

#[cfg(test)]
mod tests;
