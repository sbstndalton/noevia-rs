//! noevia `deploy/tools/lib/rs-capability.cjs` and its POSIX adapter `rs-capability.sh` in Rust (council p22):
//! `rs_capability_version FILE NAME LITERAL`, the front-side reader of the reranker settings and inference
//! machines pairings (and any later pairing that asks "does the front's FEATURES name this literal").
//!
//! [`detect`] is `detect(source, declaration, capability, enabledFeatures)`: a conservative token-tree reader,
//! not a Rust evaluator. It answers `v1` when exactly one crate-root `pub const`/`pub static NAME: &[&str] =
//! &[...]` holds the queried ordinary string literal (escapes decoded) and, if that element carries one exact
//! `#[cfg(feature = "F")]`, F is enabled; `legacy` when the declaration is absent or the literal is not in it
//! (or its feature is off); `invalid(<reason>)` for every shape it does not prove, with the helper's reason
//! words. Paths and aliases never satisfy a query.
//!
//! [`version`] is the adapter: a missing file is `legacy`, an unreadable one `invalid(read)`, and the enabled
//! features come from [`derive_features`] over the build file and the source's sibling `../Cargo.toml`.
//!
//! Differences from the helper, each one stricter (never `v1` where the helper says otherwise):
//! - [`derive_features`] reads the Cargo `[features]` table as the helper does, but the Dockerfile proof
//!   (`dockerfile-rs-features.cjs` `proveFeatures`, which names the features the release build turns on) is
//!   not ported: it answers `None`, so a queried literal under `#[cfg(feature = …)]` is
//!   `invalid(production-features-underivable)` here where the helper may prove it. Both literals read today
//!   (`reranker-settings-v1`, `rust-inference-machines`) are unconditional.
//! - Item nesting deeper than [`MAX_DEPTH`] braces is `invalid(depth)` (the helper's own recursion would
//!   end in a stack overflow, `invalid(Maximum call stack size exceeded)`, far deeper; 256 keeps a debug
//!   test thread inside its stack, and no real front nests past a handful).
//! - No node and no timeout: a source the helper would not finish reading in 10 s is read to its end.
use std::collections::BTreeSet;
use std::path::Path;

/// The helper's `source.length` bound (UTF-16 code units).
pub const MAX_SOURCE_UNITS: usize = 8 * 1024 * 1024;
/// The helper's token bound (checked, as there, after each punctuation token).
pub const MAX_TOKENS: usize = 1_000_000;
/// How deep the item scopes may nest (see the module notes).
pub const MAX_DEPTH: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Str,
    Byte,
    Raw,
    Char,
    Lifetime,
    Id,
    Punct,
}

#[derive(Clone, Debug)]
struct Token {
    kind: Kind,
    value: String,
}

struct Fail(&'static str);

/// JavaScript's `\s` (ECMAScript WhiteSpace and LineTerminator).
fn js_space(c: char) -> bool {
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

fn ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

fn ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn starts_with(s: &[char], at: usize, lit: &str) -> bool {
    let mut k = at;
    for c in lit.chars() {
        if s.get(k) != Some(&c) {
            return false;
        }
        k += 1;
    }
    true
}

/// The character at `i`, if any.
fn at(s: &[char], i: usize) -> Option<char> {
    s.get(i).copied()
}

/// `s[a..b]` as text (empty when out of range; every caller has checked the range).
fn span(s: &[char], a: usize, b: usize) -> String {
    s.get(a..b).map(|x| x.iter().collect()).unwrap_or_default()
}

/// `s[k..]` (empty when out of range).
fn from(s: &str, k: usize) -> &str {
    s.get(k..).unwrap_or("")
}

fn index_of(s: &[char], from: usize, lit: &[char]) -> Option<usize> {
    if lit.is_empty() {
        return Some(from.min(s.len()));
    }
    (from..s.len()).find(|&k| s.get(k..).is_some_and(|r| r.starts_with(lit)))
}

/// The helper's `quoted(quote, kind)`: `i` stands on the opening quote.
fn quoted(s: &[char], i: &mut usize, quote: char, kind: Kind, out: &mut Vec<Token>) -> Result<(), Fail> {
    *i += 1;
    let mut value = String::new();
    while let Some(ch) = at(s, *i).filter(|c| *c != quote) {
        if ch != '\\' {
            if ch == '\r' && at(s, *i + 1) == Some('\n') {
                value.push('\n');
                *i += 2;
            } else {
                if ch == '\r' {
                    return Err(Fail("bare-carriage-return"));
                }
                value.push(ch);
                *i += 1;
            }
            continue;
        }
        *i += 1;
        let e = s.get(*i).copied();
        *i += 1;
        match e {
            Some('n') => value.push('\n'),
            Some('r') => value.push('\r'),
            Some('t') => value.push('\t'),
            Some('0') => value.push('\0'),
            Some('\\') => value.push('\\'),
            Some('"') => value.push('"'),
            Some('\'') => value.push('\''),
            Some('x') => {
                let hex: String = s.iter().skip(*i).take(2).collect();
                if hex.chars().count() != 2 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err(Fail("escape"));
                }
                let n = u32::from_str_radix(&hex, 16).map_err(|_| Fail("escape"))?;
                if kind == Kind::Str && n > 127 {
                    return Err(Fail("escape"));
                }
                value.push(char::from_u32(n).ok_or(Fail("escape"))?);
                *i += 2;
            }
            Some('u') if s.get(*i) == Some(&'{') && kind != Kind::Byte => {
                *i += 1;
                let Some(end) = index_of(s, *i, &['}']) else {
                    return Err(Fail("escape"));
                };
                let hex: String = span(s, *i, end).chars().filter(|c| *c != '_').collect();
                if hex.is_empty() || hex.chars().count() > 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err(Fail("escape"));
                }
                let cp = u32::from_str_radix(&hex, 16).map_err(|_| Fail("escape"))?;
                if cp > 0x10ffff || (0xd800..=0xdfff).contains(&cp) {
                    return Err(Fail("escape"));
                }
                value.push(char::from_u32(cp).ok_or(Fail("escape"))?);
                *i = end + 1;
            }
            Some(c) if quote == '"' && (c == '\n' || (c == '\r' && s.get(*i) == Some(&'\n'))) => {
                if c == '\r' {
                    *i += 1;
                }
                while matches!(at(s, *i), Some(' ' | '\t' | '\r' | '\n')) {
                    *i += 1;
                }
            }
            _ => return Err(Fail("escape")),
        }
    }
    if s.get(*i) != Some(&quote) {
        return Err(Fail("unterminated-literal"));
    }
    *i += 1;
    if quote == '\'' && value.chars().count() != 1 {
        return Err(Fail("character"));
    }
    out.push(Token { kind, value });
    Ok(())
}

fn tokenize(s: &[char]) -> Result<Vec<Token>, Fail> {
    let mut tokens = Vec::new();
    let mut i = 0;
    let push = |tokens: &mut Vec<Token>, kind: Kind, value: String| tokens.push(Token { kind, value });
    while let Some(c) = at(s, i) {
        if js_space(c) {
            i += 1;
            continue;
        }
        if starts_with(s, i, "//") {
            i = index_of(s, i, &['\n']).unwrap_or(s.len());
            continue;
        }
        if starts_with(s, i, "/*") {
            i += 2;
            let mut depth = 1usize;
            while i < s.len() && depth > 0 {
                if starts_with(s, i, "/*") {
                    depth += 1;
                    i += 2;
                } else if starts_with(s, i, "*/") {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if depth > 0 {
                return Err(Fail("unterminated-comment"));
            }
            continue;
        }
        // /^(?:br|cr|r)(#{0,255})"/
        let prefix = if starts_with(s, i, "br") || starts_with(s, i, "cr") {
            2
        } else if c == 'r' {
            1
        } else {
            0
        };
        if prefix > 0 {
            let mut hashes = 0;
            while s.get(i + prefix + hashes) == Some(&'#') {
                hashes += 1;
            }
            if hashes <= 255 && s.get(i + prefix + hashes) == Some(&'"') {
                let start = i + prefix + hashes + 1;
                let mut close = vec!['"'];
                close.extend(std::iter::repeat_n('#', hashes));
                let Some(end) = index_of(s, start, &close) else {
                    return Err(Fail("unterminated-raw"));
                };
                push(&mut tokens, Kind::Raw, span(s, start, end));
                i = end + close.len();
                continue;
            }
        }
        if (c == 'b' || c == 'c') && s.get(i + 1) == Some(&'"') {
            i += 1;
            quoted(s, &mut i, '"', Kind::Byte, &mut tokens)?;
            continue;
        }
        if c == '"' {
            quoted(s, &mut i, '"', Kind::Str, &mut tokens)?;
            continue;
        }
        if c == 'b' && s.get(i + 1) == Some(&'\'') {
            i += 1;
            quoted(s, &mut i, '\'', Kind::Byte, &mut tokens)?;
            continue;
        }
        if c == '\'' {
            // An identifier after an apostrophe with no closing apostrophe is a lifetime or label.
            if s.get(i + 1).is_some_and(|c| ident_start(*c)) {
                let mut end = i + 2;
                while s.get(end).is_some_and(|c| ident_char(*c)) {
                    end += 1;
                }
                if s.get(end) != Some(&'\'') {
                    push(&mut tokens, Kind::Lifetime, span(s, i, end));
                    i = end;
                    continue;
                }
            }
            quoted(s, &mut i, '\'', Kind::Char, &mut tokens)?;
            continue;
        }
        // /^(?:r#)?[A-Za-z_][A-Za-z0-9_]*/, the r# dropped from the value.
        let raw_id = starts_with(s, i, "r#") && s.get(i + 2).is_some_and(|c| ident_start(*c));
        if raw_id || ident_start(c) {
            let start = if raw_id { i + 2 } else { i };
            let mut end = start + 1;
            while s.get(end).is_some_and(|c| ident_char(*c)) {
                end += 1;
            }
            push(&mut tokens, Kind::Id, span(s, start, end));
            i = end;
            continue;
        }
        // /[\x00-\x1f\x7f-\uffff]/ on one UTF-16 unit: every control and every non-ASCII character (an
        // astral character's first surrogate is in the range too).
        if (c as u32) < 0x20 || (c as u32) >= 0x7f {
            return Err(Fail("unsupported-token"));
        }
        push(&mut tokens, Kind::Punct, c.to_string());
        i += 1;
        if tokens.len() > MAX_TOKENS {
            return Err(Fail("token-limit"));
        }
    }
    Ok(tokens)
}

struct Reader<'a> {
    tokens: Vec<Token>,
    /// Opening bracket index → its closing index.
    pairs: Vec<Option<usize>>,
    declaration: &'a str,
    capability: &'a str,
    features: Option<&'a BTreeSet<String>>,
    /// `found`: the target was read; `Some(present)`.
    found: Option<bool>,
}

const HARMLESS: &[&str] = &["allow", "warn", "deny", "forbid", "doc", "deprecated", "must_use"];

impl Reader<'_> {
    /// `v(k)`: the value of an identifier, punctuation or lifetime token.
    fn v(&self, k: usize) -> Option<&str> {
        match self.tokens.get(k) {
            Some(t) if matches!(t.kind, Kind::Id | Kind::Punct | Kind::Lifetime) => Some(&t.value),
            _ => None,
        }
    }

    fn is(&self, k: usize, s: &str) -> bool {
        self.v(k) == Some(s)
    }

    fn kind(&self, k: usize) -> Option<Kind> {
        self.tokens.get(k).map(|t| t.kind)
    }

    fn pair(&self, k: usize) -> Option<usize> {
        self.pairs.get(k).copied().flatten()
    }

    fn scope(&mut self, start: usize, end: usize, root: bool, depth: usize) -> Result<(), Fail> {
        if depth > MAX_DEPTH {
            return Err(Fail("depth"));
        }
        let mut attrs: Vec<bool> = Vec::new();
        let mut crate_unsafe = false;
        let mut k = start;
        while k < end {
            if self.is(k, "#") {
                let inner = self.is(k + 1, "!");
                let open = k + if inner { 2 } else { 1 };
                let Some(close) = self.pair(open).filter(|_| self.is(open, "[")) else {
                    return Err(Fail("attribute"));
                };
                let unsafe_ = !self.v(open + 1).is_some_and(|n| HARMLESS.contains(&n));
                if inner {
                    if unsafe_ {
                        crate_unsafe = true;
                    }
                } else {
                    attrs.push(unsafe_);
                }
                k = close + 1;
                continue;
            }
            let begin = k;
            // An item ends at its semicolon or its first top-level braced body.
            let mut stop = k;
            let mut body: Option<usize> = None;
            while stop < end && !self.is(stop, ";") {
                if self.is(stop, "{") {
                    body = Some(stop);
                    break;
                }
                stop = match self.pair(stop) {
                    Some(c) => c + 1,
                    None => stop + 1,
                };
            }
            let mut target: Option<usize> = None;
            for j in begin..stop {
                if (self.is(j, "const") || self.is(j, "static"))
                    && (self.is(j + 1, self.declaration)
                        || (self.is(j + 1, "mut") && self.is(j + 2, self.declaration)))
                {
                    target = Some(j);
                }
            }
            if let Some(target) = target {
                if self.found.is_some() {
                    return Err(Fail("multiple-declarations"));
                }
                if !root || crate_unsafe || attrs.iter().any(|a| *a) {
                    return Err(Fail("conditional-or-nested-declaration"));
                }
                if target != begin + 1 || !self.is(begin, "pub") {
                    return Err(Fail("visibility"));
                }
                let present = self.declaration_value(target + 2, stop)?;
                self.found = Some(present);
            }
            match body {
                Some(b) => {
                    let close = self.pair(b).ok_or(Fail("unbalanced"))?;
                    self.scope(b + 1, close, false, depth + 1)?;
                    k = close + 1;
                }
                None => k = stop + 1,
            }
            attrs.clear();
        }
        if root && self.found.is_some() && crate_unsafe {
            return Err(Fail("conditional-crate"));
        }
        Ok(())
    }

    /// `: &['static] [&['static] str] = &[ ... ];` from `p`, the token after the name.
    fn declaration_value(&self, mut p: usize, stop: usize) -> Result<bool, Fail> {
        let take = |p: &mut usize, x: &str| {
            let ok = self.is(*p, x);
            *p += 1;
            if ok {
                Ok(())
            } else {
                Err(Fail("declaration-shape"))
            }
        };
        take(&mut p, ":")?;
        take(&mut p, "&")?;
        if self.kind(p) == Some(Kind::Lifetime) && self.is(p, "'static") {
            p += 1;
        }
        take(&mut p, "[")?;
        take(&mut p, "&")?;
        if self.kind(p) == Some(Kind::Lifetime) && self.is(p, "'static") {
            p += 1;
        }
        take(&mut p, "str")?;
        take(&mut p, "]")?;
        take(&mut p, "=")?;
        take(&mut p, "&")?;
        take(&mut p, "[")?;
        let mut matches = 0usize;
        let mut present = false;
        while !self.is(p, "]") {
            if p >= stop {
                return Err(Fail("array"));
            }
            let mut attributes: Vec<(usize, usize)> = Vec::new();
            while self.is(p, "#") {
                let open = p + 1;
                let Some(close) = self.pair(open).filter(|_| self.is(open, "[")) else {
                    return Err(Fail("element-attribute"));
                };
                attributes.push((open + 1, close));
                p = close + 1;
            }
            if let Some(value) = self.tokens.get(p).filter(|t| t.kind == Kind::Str).map(|t| &t.value) {
                p += 1;
                if value == self.capability {
                    matches += 1;
                    if matches > 1 {
                        return Err(Fail("duplicate-queried-literal"));
                    }
                    let mut cfg_feature: Option<&str> = None;
                    for &(a, b) in &attributes {
                        let attr = self.tokens.get(a..b).unwrap_or_default();
                        let first = attr.first();
                        if first.is_some_and(|t| t.kind == Kind::Id && HARMLESS.contains(&t.value.as_str())) {
                            continue;
                        }
                        let is = |k: usize, kind: Kind, v: Option<&str>| {
                            attr.get(k).is_some_and(|t| t.kind == kind && v.is_none_or(|v| t.value == v))
                        };
                        let ok = is(0, Kind::Id, Some("cfg"))
                            && cfg_feature.is_none()
                            && attr.len() == 6
                            && is(1, Kind::Punct, Some("("))
                            && is(2, Kind::Id, Some("feature"))
                            && is(3, Kind::Punct, Some("="))
                            && is(4, Kind::Str, None)
                            && is(5, Kind::Punct, Some(")"));
                        match attr.get(4) {
                            Some(t) if ok => cfg_feature = Some(t.value.as_str()),
                            _ => return Err(Fail("queried-element-cfg")),
                        }
                    }
                    present = match cfg_feature {
                        None => true,
                        Some(f) => match self.features {
                            None => return Err(Fail("production-features-underivable")),
                            Some(set) => set.contains(f),
                        },
                    };
                }
            } else {
                // Unresolved paths cannot satisfy a literal query; their values are never read.
                if self.is(p, ":") && self.is(p + 1, ":") {
                    p += 2;
                }
                if self.kind(p) != Some(Kind::Id) {
                    return Err(Fail("nonliteral-element"));
                }
                p += 1;
                while self.is(p, ":") && self.is(p + 1, ":") {
                    p += 2;
                    if self.kind(p) != Some(Kind::Id) {
                        return Err(Fail("nonliteral-element"));
                    }
                    p += 1;
                }
            }
            if self.is(p, ",") {
                p += 1;
                if self.is(p, "]") {
                    break;
                }
            } else if !self.is(p, "]") {
                return Err(Fail("element-shape"));
            }
        }
        p += 1;
        if p != stop || !self.is(stop, ";") {
            return Err(Fail("declaration-tail"));
        }
        Ok(present)
    }
}

fn valid_declaration(name: &str) -> bool {
    let mut cs = name.chars();
    cs.next().is_some_and(ident_start) && cs.all(ident_char)
}

/// The helper's `detect(source, declaration, capability, enabledFeatures)`: `v1`, `legacy` or
/// `invalid(<reason>)`.
pub fn detect(source: &str, declaration: &str, capability: &str, features: Option<&BTreeSet<String>>) -> String {
    match detect_inner(source, declaration, capability, features) {
        Ok(true) => "v1".to_string(),
        Ok(false) => "legacy".to_string(),
        Err(Fail(reason)) => format!("invalid({reason})"),
    }
}

fn detect_inner(
    source: &str,
    declaration: &str,
    capability: &str,
    features: Option<&BTreeSet<String>>,
) -> Result<bool, Fail> {
    if !valid_declaration(declaration) || capability.is_empty() || source.encode_utf16().count() > MAX_SOURCE_UNITS {
        return Err(Fail("input"));
    }
    let chars: Vec<char> = source.chars().collect();
    let tokens = tokenize(&chars)?;
    // Balance every token tree first, including unrelated function and macro bodies.
    let mut pairs = vec![None; tokens.len()];
    let mut stack: Vec<usize> = Vec::new();
    for (k, t) in tokens.iter().enumerate() {
        if t.kind != Kind::Punct {
            continue;
        }
        let want = match t.value.as_str() {
            "(" | "[" | "{" => {
                stack.push(k);
                continue;
            }
            ")" => "(",
            "]" => "[",
            "}" => "{",
            _ => continue,
        };
        match stack.pop() {
            Some(open) if tokens.get(open).is_some_and(|t| t.value == want) => {
                if let Some(slot) = pairs.get_mut(open) {
                    *slot = Some(k);
                }
            }
            _ => return Err(Fail("unbalanced")),
        }
    }
    if !stack.is_empty() {
        return Err(Fail("unbalanced"));
    }
    let n = tokens.len();
    let mut r = Reader {
        tokens,
        pairs,
        declaration,
        capability,
        features,
        found: None,
    };
    r.scope(0, n, true, 0)?;
    Ok(r.found == Some(true))
}

/// The local feature graph of a Cargo manifest's single `[features]` table (`name = ["dep", ...]`), as the
/// helper's `deriveFeatures` reads it; `None` for any other shape.
pub fn feature_graph(cargo: &str) -> Option<Vec<(String, Vec<String>)>> {
    // cargo.matchAll(/^\[features\]\s*$/gm): `\s*` greedy, then `$` (end of input or before a line
    // terminator), so a match ends at the end of input or before the last terminator of the space run.
    let mut found: Vec<usize> = Vec::new();
    let mut from_byte = 0;
    for at in line_starts(cargo) {
        if at < from_byte || !from(cargo, at).starts_with("[features]") {
            continue;
        }
        let after = at + "[features]".len();
        let rest = from(cargo, after);
        let ws = rest.len() - rest.trim_start_matches(js_space).len();
        let end = if ws == rest.len() {
            after + ws
        } else {
            match rest.get(..ws).and_then(|run| run.rfind(terminator)) {
                Some(t) => after + t,
                None => continue,
            }
        };
        found.push(end);
        from_byte = end;
    }
    let [only] = found.as_slice() else {
        return None;
    };
    let tail = from(cargo, *only);
    // tail.split(/^\[/m)[0]: up to the first line that starts with '['.
    let table = match line_starts(tail).find(|&at| from(tail, at).starts_with('[')) {
        Some(at) => tail.get(..at).unwrap_or(""),
        None => tail,
    };
    let clean = strip_toml_comments(table);
    let mut graph: Vec<(String, Vec<String>)> = Vec::new();
    let mut rest = clean.as_str();
    while !rest.trim_matches(js_space).is_empty() {
        let (name, values, used) = feature_line(rest)?;
        if graph.iter().any(|(n, _)| *n == name) {
            return None;
        }
        graph.push((name, values));
        rest = from(rest, used);
    }
    Some(graph)
}

/// A JavaScript line terminator (`$` and `^` under /m).
fn terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// Byte offsets where a line starts (`^` under /m: after \n, \r, U+2028, U+2029).
fn line_starts(s: &str) -> impl Iterator<Item = usize> + '_ {
    std::iter::once(0).chain(
        s.char_indices()
            .filter(|(_, c)| terminator(*c))
            .map(|(k, c)| k + c.len_utf8()),
    )
}

/// `/"(?:\\.|[^"\\])*"|#[^\n]*/g` with the comments removed.
fn strip_toml_comments(s: &str) -> String {
    let c: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while let Some(ch) = at(&c, i) {
        if ch == '"' {
            // A basic string, if it closes; otherwise the quote is plain text.
            let mut j = i + 1;
            let mut closed = None;
            while let Some(cj) = at(&c, j) {
                match cj {
                    '\\' if at(&c, j + 1).is_some_and(|n| !terminator(n)) => j += 2,
                    '\\' => break,
                    '"' => {
                        closed = Some(j);
                        break;
                    }
                    _ => j += 1,
                }
            }
            match closed {
                Some(end) => {
                    out.push_str(&span(&c, i, end + 1));
                    i = end + 1;
                }
                None => {
                    out.push('"');
                    i += 1;
                }
            }
        } else if ch == '#' {
            while at(&c, i).is_some_and(|n| n != '\n') {
                i += 1;
            }
        } else {
            out.push(ch);
            i += 1;
        }
    }
    out
}

/// `/^\s*([A-Za-z0-9_-]+)\s*=\s*\[([^\]]*)\]\s*/` and the JSON array of strings inside.
fn feature_line(s: &str) -> Option<(String, Vec<String>, usize)> {
    let spaces = |r: &str| r.len() - r.trim_start_matches(js_space).len();
    let mut k = spaces(s);
    let name_len = from(s, k)
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .unwrap_or(from(s, k).len());
    if name_len == 0 {
        return None;
    }
    let name = s.get(k..k + name_len)?.to_string();
    k += name_len;
    k += spaces(from(s, k));
    k += from(s, k).strip_prefix('=').map(|_| 1)?;
    k += spaces(from(s, k));
    k += from(s, k).strip_prefix('[').map(|_| 1)?;
    let inner_len = from(s, k).find(']')?;
    let inner = s.get(k..k + inner_len)?;
    k += inner_len + 1;
    k += spaces(from(s, k));
    Some((name, json_strings(inner)?, k))
}

/// `JSON.parse('[' + inner.replace(/,\s*$/, '') + ']')` that must give only strings.
fn json_strings(inner: &str) -> Option<Vec<String>> {
    let mut body = inner.trim_end_matches(js_space);
    if let Some(b) = body.strip_suffix(',') {
        body = b;
    } else {
        body = inner;
    }
    let c: Vec<char> = body.chars().collect();
    let json_ws = |ch: char| matches!(ch, ' ' | '\t' | '\n' | '\r');
    let mut out = Vec::new();
    let mut i = 0;
    let skip = |i: &mut usize| {
        while at(&c, *i).is_some_and(json_ws) {
            *i += 1;
        }
    };
    skip(&mut i);
    if i == c.len() {
        return Some(out);
    }
    loop {
        skip(&mut i);
        if c.get(i) != Some(&'"') {
            return None;
        }
        i += 1;
        let mut v = String::new();
        loop {
            let ch = *c.get(i)?;
            i += 1;
            match ch {
                '"' => break,
                '\\' => {
                    let e = *c.get(i)?;
                    i += 1;
                    match e {
                        '"' => v.push('"'),
                        '\\' => v.push('\\'),
                        '/' => v.push('/'),
                        'b' => v.push('\u{8}'),
                        'f' => v.push('\u{c}'),
                        'n' => v.push('\n'),
                        'r' => v.push('\r'),
                        't' => v.push('\t'),
                        'u' => {
                            let hex: String = c.get(i..i + 4)?.iter().collect();
                            if !hex.chars().all(|h| h.is_ascii_hexdigit()) {
                                return None;
                            }
                            // A lone surrogate is still a string in JSON; it can name no feature.
                            v.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?).unwrap_or('\u{fffd}'));
                            i += 4;
                        }
                        _ => return None,
                    }
                }
                ch if (ch as u32) < 0x20 => return None,
                ch => v.push(ch),
            }
        }
        out.push(v);
        skip(&mut i);
        match c.get(i) {
            None => return Some(out),
            Some(',') => i += 1,
            Some(_) => return None,
        }
    }
}

/// What the release build of the front enables (`proveFeatures` over the Dockerfile): not ported, so never
/// proven (see the module notes).
pub fn prove_build_features(_build: &str, _cargo: &str) -> Option<(Vec<String>, bool)> {
    None
}

/// The helper's `deriveFeatures(build, cargo)`: the enabled feature set, or `None`.
pub fn derive_features(build: &str, cargo: &str) -> Option<BTreeSet<String>> {
    let graph = feature_graph(cargo)?;
    let (features, no_default) = prove_build_features(build, cargo)?;
    closure(&graph, &features, no_default)
}

/// The enabled set from the build's explicit features: plus `default` (when declared and not
/// `--no-default-features`), closed over the local feature graph; an undeclared feature on the way is `None`.
pub fn closure(
    graph: &[(String, Vec<String>)],
    features: &[String],
    no_default: bool,
) -> Option<BTreeSet<String>> {
    let get = |n: &str| graph.iter().find(|(k, _)| k == n).map(|(_, v)| v);
    let mut enabled: BTreeSet<String> = features.iter().cloned().collect();
    if !no_default && get("default").is_some() {
        enabled.insert("default".to_string());
    }
    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut work: Vec<String> = enabled.iter().cloned().collect();
    while let Some(name) = work.pop() {
        if !visited.insert(name.clone()) {
            continue;
        }
        let deps = get(&name)?;
        enabled.insert(name);
        for d in deps {
            if !d.starts_with("dep:") && !d.contains('/') {
                work.push(d.clone());
            }
        }
    }
    Some(enabled)
}

/// `rs_capability_version FILE NAME LITERAL` with `rs_capability_build=BUILD` (the assembler's
/// `$tree/noevia/build/web.Dockerfile`) and no `rs_capability_cargo` (the source's `../Cargo.toml`).
pub fn version(file: &Path, declaration: &str, capability: &str, build: &Path) -> String {
    // `[ ! -e FILE ]` (a dangling link is missing too).
    if !file.exists() {
        return "legacy".to_string();
    }
    // path.join(path.dirname(file), '../Cargo.toml'), lexically.
    let cargo = file.parent().and_then(Path::parent).map(|d| d.join("Cargo.toml"));
    let features = match (std::fs::read(build), cargo.map(std::fs::read)) {
        (Ok(b), Some(Ok(c))) => {
            derive_features(&String::from_utf8_lossy(&b), &String::from_utf8_lossy(&c))
        }
        _ => None,
    };
    match std::fs::read(file) {
        Ok(src) => detect(&String::from_utf8_lossy(&src), declaration, capability, features.as_ref()),
        Err(_) => "invalid(read)".to_string(),
    }
}

/// The tree's front lib.rs, read as the assembler reads it.
pub fn tree_version(tree: &Path, declaration: &str, capability: &str) -> String {
    version(
        &tree.join("rs/bins/noevia-server/src/lib.rs"),
        declaration,
        capability,
        &tree.join("noevia/build/web.Dockerfile"),
    )
}

#[cfg(test)]
mod tests;
