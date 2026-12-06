//! Tool-call markup written as answer text (noevia-rs#948).
//!
//! A local engine turns a model's tool call into a structured `tool_calls` entry only when the request
//! offers `tools`: llama.cpp builds the call parser from the chat template for that request alone. A round
//! that offers none (the final-answer round, or the answer round after a gate prefetch) still sends the
//! conversation, and when that conversation holds a call the template renders it in the model's own call
//! markup, which invites the model to write one more. That call then arrives as plain content
//! (`<tool_call><function=web_fetch><parameter=url>…`) and would be shown and saved as the reply.
//!
//! Nothing here is keyed to a model or file name. A call is recognised two ways:
//! - by the template's own markers ([`tool_call_markers`]): the opening text the template writes where it
//!   renders an assistant's `tool_calls`, read lexically from the template text;
//! - by structure, for engines whose template is unknown: a delimiter tag (`<name>`, `<|name|>`,
//!   `[NAME]`) whose body opens a named call (`<tag=…>`, `<tag name=…>`, or a JSON object with `"name"`
//!   and `"arguments"`/`"parameters"`), or a bare `<tag=name>` call tag.
//!
//! A template marker is a call unless prose clearly follows it: punctuation right after it, or blanks and
//! then a word that is not `name(`. So prose that names the marker ("the `<tool_call>` tag wraps…") is no
//! call, while what templates write after one (a name, `[`, `{`, a call tag, a newline, another marker) is.
//! Templates write too many shapes after a marker (`name\n<arg_key>`, `name[ARGS]`, `[name(…)]`,
//! `functions.name:0`, another marker) to list the call shapes; the prose shapes are few. A delimiter
//! followed straight by a marker counts from the delimiter. A bare call tag counts only at the start of a
//! line or when its `>` closes it on that line with no blank inside, so prose or maths like `a<b=c` or
//! `if a<b=c and c>d` is none.
//!
//! Code is never a call: text inside a fenced block (```` ``` ```` or `~~~`) or an inline code span is
//! left alone, so an answer that shows the markup in code keeps it.
//!
//! [`Guard`] applies this to a streamed answer: text goes out as it comes, except a tail that could still
//! become a call (held until the next piece decides it); from the first call on, nothing more of that
//! answer goes out. The input is untrusted; nothing here panics, recurses or allocates per byte, and every
//! shape is read through a fixed window (at most 512 bytes), so nothing is held past it and the
//! work for each piece is bounded by the piece plus that window.

use crate::{tokens, Tok};

/// The longest delimiter tag or template marker recognised.
const MAX_DELIMITER: usize = 64;
/// How far into a JSON body the `"name"` and `"arguments"` keys are looked for.
const JSON_WINDOW: usize = 512;
/// How far after a bare call tag's `<` its closing `>` is looked for.
const BARE_TAG_WINDOW: usize = 128;

/// The opening markers of a tool call as `template` renders one (`<tool_call>`, `[TOOL_CALLS]`, …): the
/// leading delimiter of the first text the template writes inside a `{% for … in ….tool_calls %}` loop,
/// and of the text it writes just before that loop. Only delimiter-shaped text counts (`<…>` or `[…]`, no
/// spaces, at most 64 bytes), so a template that writes a bare JSON object gives none. Sorted, deduplicated.
pub fn tool_call_markers(template: &str) -> Vec<String> {
    if template.len() > crate::MAX_TEMPLATE_BYTES {
        return Vec::new();
    }
    let toks = tokens(template);
    let mut out: Vec<String> = Vec::new();
    // Tags are separated by `;` in the token list.
    let mut tag_start = 0;
    let mut prev_tag: Option<(usize, usize)> = None;
    let mut i = 0;
    while i < toks.len() {
        if matches!(toks.get(i), Some(Tok::Punct(';'))) {
            prev_tag = Some((tag_start, i));
            tag_start = i + 1;
            i += 1;
            continue;
        }
        if i == first_word(&toks, tag_start) && ident_is(toks.get(i), "for") {
            let end = tag_end(&toks, i);
            let over_calls = toks
                .get(i..end)
                .unwrap_or_default()
                .iter()
                .any(|t| matches!(t, Tok::Ident { name, .. } if name == "tool_calls"));
            if over_calls {
                // The text written just before the loop (`'[TOOL_CALLS] ['`).
                if let Some((s, e)) = prev_tag {
                    if let Some(m) = only_literal(&toks, s, e).and_then(leading_delimiter) {
                        out.push(m);
                    }
                }
                // The first non-blank text the loop writes.
                if let Some(m) = first_text_in_loop(&toks, end).and_then(leading_delimiter) {
                    out.push(m);
                }
            }
        }
        i += 1;
    }
    out.sort();
    out.dedup();
    out
}

/// The index of a tag's first token after its whitespace-control marks (`{%-`, `{%+`).
fn first_word(toks: &[Tok], tag_start: usize) -> usize {
    toks.iter()
        .skip(tag_start)
        .position(|t| !matches!(t, Tok::Punct('-' | '+')))
        .map_or(toks.len(), |p| tag_start + p)
}

fn ident_is(t: Option<&Tok>, want: &str) -> bool {
    matches!(t, Some(Tok::Ident { name, attr: false }) if name == want)
}

/// The index of the `;` that ends the tag starting at `from` (or the end).
fn tag_end(toks: &[Tok], from: usize) -> usize {
    toks.iter()
        .skip(from)
        .position(|t| matches!(t, Tok::Punct(';')))
        .map_or(toks.len(), |p| from + p)
}

/// The tag `s..e` when it is one string literal (an output tag `{{ '…' }}`, possibly with `-`).
fn only_literal(toks: &[Tok], s: usize, e: usize) -> Option<&str> {
    let mut lit = None;
    for t in toks.get(s..e)? {
        match t {
            Tok::Lit(l) if lit.is_none() => lit = Some(l.as_str()),
            Tok::Punct('-' | '+') => {}
            _ => return None,
        }
    }
    lit
}

/// The first non-blank literal after the `for` tag ending at `end`, before its `endfor`.
fn first_text_in_loop(toks: &[Tok], end: usize) -> Option<&str> {
    let mut depth = 0usize;
    let mut at_tag_start = true;
    for t in toks.get(end + 1..)? {
        match t {
            Tok::Punct(';') => {
                at_tag_start = true;
                continue;
            }
            Tok::Punct('-' | '+') if at_tag_start => continue,
            Tok::Ident { name, attr: false } if at_tag_start && name == "for" => depth += 1,
            Tok::Ident { name, attr: false } if at_tag_start && name == "endfor" => {
                if depth == 0 {
                    return None;
                }
                depth -= 1;
            }
            Tok::Lit(l) if !l.trim().is_empty() => return Some(l.as_str()),
            _ => {}
        }
        at_tag_start = false;
    }
    None
}

/// The delimiter `text` starts with (after leading whitespace), when it is one.
fn leading_delimiter(text: &str) -> Option<String> {
    let t = text.trim_start();
    match delimiter(t) {
        Shape::Whole(n) => t.get(..n).map(str::to_owned),
        _ => None,
    }
}

/// What a piece of text is, for the scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// A complete delimiter of this many bytes.
    Whole(usize),
    /// The text ends inside what may still become one.
    Open,
    /// Not one.
    No,
}

/// A delimiter tag at the start of `t`: `<name>`, `<|name|>` (any bar-like characters), or `[NAME]`.
fn delimiter(t: &str) -> Shape {
    let b = t.as_bytes();
    let (close, first) = match b.first() {
        Some(b'<') => (b'>', 1),
        Some(b'[') => (b']', 1),
        _ => return Shape::No,
    };
    let mut n = first;
    loop {
        let Some(&c) = b.get(n) else {
            return Shape::Open;
        };
        if c == close {
            // At least one character inside, and the first one not a closing slash.
            return if n > first && b.get(first) != Some(&b'/') {
                Shape::Whole(n + 1)
            } else {
                Shape::No
            };
        }
        let ok = if close == b']' {
            c.is_ascii_uppercase() || c == b'_'
        } else if n == first {
            c.is_ascii_alphabetic() || c == b'_' || c == b'|' || c >= 0x80
        } else {
            !(c.is_ascii_whitespace()
                || matches!(c, b'<' | b'=' | b'"' | b'\'' | b'/' | b'{' | b'}'))
        };
        if !ok || n >= MAX_DELIMITER {
            return Shape::No;
        }
        n += 1;
    }
}

/// `<tag=x…`, or with `named` also `<tag name=…`: a call tag naming its function. Bare (outside a delimiter)
/// only the first counts, so an HTML `<input name=…>` in prose is not a call.
fn call_tag(t: &str, named: bool) -> Shape {
    let b = t.as_bytes();
    if b.first() != Some(&b'<') {
        return Shape::No;
    }
    let mut n = 1;
    while let Some(&c) = b.get(n) {
        if !(c.is_ascii_alphanumeric() || c == b'_' || c == b'-' || c == b':') {
            break;
        }
        if n >= MAX_DELIMITER {
            return Shape::No;
        }
        n += 1;
    }
    if n == 1 {
        return if b.len() == 1 { Shape::Open } else { Shape::No };
    }
    let rest = t.get(n..).unwrap_or_default();
    if rest.is_empty() {
        return Shape::Open;
    }
    if let Some(after) = rest.strip_prefix('=') {
        return match after.as_bytes().first() {
            None => Shape::Open,
            Some(c) if c.is_ascii_alphabetic() || *c == b'_' || *c == b'"' => Shape::Whole(0),
            _ => Shape::No,
        };
    }
    // Blanks are read up to one past the window, as `blanks()` does, so a long run is decided at once.
    let gap = blanks(rest.as_bytes());
    if !named || gap == 0 || gap > MAX_DELIMITER {
        return Shape::No;
    }
    let spaced = rest.get(gap..).unwrap_or_default();
    if spaced.starts_with("name=") {
        Shape::Whole(0)
    } else if "name=".starts_with(spaced) {
        Shape::Open
    } else {
        Shape::No
    }
}

/// A JSON object at the start of `t` that names a call (`"name"`, then `"arguments"` or `"parameters"`).
fn json_call(t: &str) -> Shape {
    if !t.starts_with('{') {
        return Shape::No;
    }
    let window = t.get(..t.len().min(JSON_WINDOW)).unwrap_or(t);
    let named = window.find("\"name\"");
    let args = window
        .find("\"arguments\"")
        .or_else(|| window.find("\"parameters\""));
    match (named, args) {
        (Some(_), Some(_)) => Shape::Whole(0),
        _ if t.len() < JSON_WINDOW && !window.contains('}') => Shape::Open,
        _ => Shape::No,
    }
}

/// The count of leading spaces and tabs in `b`, read up to one past [`MAX_DELIMITER`].
fn blanks(b: &[u8]) -> usize {
    b.iter()
        .take(MAX_DELIMITER + 1)
        .take_while(|c| matches!(c, b' ' | b'\t'))
        .count()
}

/// Whether what follows a template marker makes it a call: yes, unless prose clearly follows it (module
/// docs). Punctuation right after the marker, or blanks and then a word followed by a blank or punctuation,
/// is prose; anything else (a name, `[`, `{`, `<`, a newline, more blanks than prose puts there, or blanks
/// and then `name(` or a name ended by a newline, `[`, `{` or `<`) is a call.
fn after_marker(body: &str) -> Shape {
    let b = body.as_bytes();
    let n = blanks(b);
    if n > MAX_DELIMITER {
        return Shape::Whole(0);
    }
    let Some(&c) = b.get(n) else {
        return Shape::Open;
    };
    if matches!(
        c,
        b'.' | b',' | b';' | b':' | b')' | b']' | b'!' | b'?' | b'"' | b'\''
    ) {
        return Shape::No;
    }
    if n == 0 || !c.is_ascii_alphanumeric() {
        return Shape::Whole(0);
    }
    spaced_name(body.get(n..).unwrap_or_default())
}

/// A name after a marker and blanks: a call when `(` follows it, or when a newline, `[`, `{` or `<` ends it
/// (`<tool_call> lookup\n<arg_key>`), but not a closing `</`; prose when a blank or punctuation does. Read through a window of
/// [`MAX_DELIMITER`] bytes.
fn spaced_name(t: &str) -> Shape {
    let b = t.as_bytes();
    let len = b
        .iter()
        .take(MAX_DELIMITER + 1)
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-' | b':'))
        .count();
    let word_end = len
        .checked_sub(1)
        .and_then(|k| b.get(k))
        .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_');
    match b.get(len) {
        _ if len > MAX_DELIMITER => Shape::No,
        Some(b'(') => Shape::Whole(0),
        Some(b'\n' | b'\r' | b'[' | b'{') if word_end => Shape::Whole(0),
        // A tag that opens (`<arg_key>`), not one that closes (`tag</b>` in prose).
        Some(b'<') if word_end => match b.get(len + 1) {
            None => Shape::Open,
            Some(b'/') => Shape::No,
            Some(_) => Shape::Whole(0),
        },
        Some(_) => Shape::No,
        None => Shape::Open,
    }
}

/// A bare call tag (`<tag=x…`) at `rest`, when it counts as one: at the start of a line, or closed by its `>`
/// on that line with no blank inside (so `a<b=c` or `if a<b=c and c>d` in prose is none).
fn bare_call(rest: &str, line_start: bool) -> Shape {
    match call_tag(rest, false) {
        Shape::Whole(_) if line_start => Shape::Whole(0),
        Shape::Whole(_) => {
            for &c in rest.as_bytes().iter().skip(1).take(BARE_TAG_WINDOW) {
                match c {
                    b'>' => return Shape::Whole(0),
                    b'\n' | b'<' | b' ' | b'\t' => return Shape::No,
                    _ => {}
                }
            }
            if rest.len() <= BARE_TAG_WINDOW {
                Shape::Open
            } else {
                Shape::No
            }
        }
        other => other,
    }
}

/// Whether the text at `rest` starts a call; `line_start`: only blanks precede it on its line. `end`: nothing
/// more will come, so an open shape is not one.
fn call_at(rest: &str, markers: &[String], end: bool, line_start: bool) -> Shape {
    let mut open = false;
    for m in markers {
        if let Some(body) = rest.strip_prefix(m.as_str()) {
            match after_marker(body) {
                Shape::Whole(_) => return Shape::Whole(0),
                Shape::Open => open = true,
                Shape::No => {}
            }
        } else if m.starts_with(rest) {
            open = true;
        }
    }
    match bare_call(rest, line_start) {
        Shape::Whole(_) => return Shape::Whole(0),
        Shape::Open => open = true,
        Shape::No => {}
    }
    match delimiter(rest) {
        Shape::Whole(n) => {
            let after = rest.get(n..).unwrap_or_default();
            // Straight followed by a template marker that opens a call (`<|calls_begin|><|call_begin|>…`):
            // the call starts at the outer delimiter.
            for m in markers {
                let shape = match after.strip_prefix(m.as_str()) {
                    Some(body) => after_marker(body),
                    None if m.starts_with(after) => Shape::Open,
                    None => Shape::No,
                };
                match shape {
                    Shape::Whole(_) => return Shape::Whole(0),
                    Shape::Open => open = true,
                    Shape::No => {}
                }
            }
            // More blanks than a template writes after a delimiter: no call opens here.
            let space = after
                .bytes()
                .take(MAX_DELIMITER + 1)
                .take_while(u8::is_ascii_whitespace)
                .count();
            let body = after.get(space..).unwrap_or_default();
            if space <= MAX_DELIMITER {
                if body.is_empty() {
                    open = true;
                } else {
                    match call_tag(body, true).max_with(json_call(body)) {
                        Shape::Whole(_) => return Shape::Whole(0),
                        Shape::Open => open = true,
                        Shape::No => {}
                    }
                }
            }
        }
        Shape::Open => open = true,
        Shape::No => {}
    }
    if open && !end {
        Shape::Open
    } else {
        Shape::No
    }
}

impl Shape {
    /// The stronger of two answers: a call, else still open, else none.
    fn max_with(self, other: Shape) -> Shape {
        match (self, other) {
            (Shape::Whole(n), _) | (_, Shape::Whole(n)) => Shape::Whole(n),
            (Shape::Open, _) | (_, Shape::Open) => Shape::Open,
            _ => Shape::No,
        }
    }
}

/// Where a scan stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// A call starts here.
    Call(usize),
    /// Undecided from here on: hold the rest.
    Hold(usize),
    /// Everything up to the end is plain text.
    End,
}

/// The scan's position and its code state, kept between pieces of a stream.
#[derive(Debug, Clone, Default)]
struct Scanner {
    pos: usize,
    mid_line: bool,
    prev_newline: bool,
    /// Something other than blanks stands before `pos` on its line.
    line_text: bool,
    /// The open fence's character and length.
    fence: Option<(u8, usize)>,
    /// The open inline code span's backtick count.
    inline: Option<usize>,
    /// A backtick or tilde run longer than [`MAX_DELIMITER`] that reached the end of a piece: its character,
    /// the length counted so far, and whether it stands on a fence line. The next piece goes on counting it,
    /// so a split run reads the same as the whole run without being held.
    carry: Option<(u8, usize, bool)>,
}

impl Scanner {
    /// Scans `text` from where the last scan stopped (all of it was plain or held there).
    fn run(&mut self, text: &str, markers: &[String], end: bool) -> Stop {
        let b = text.as_bytes();
        if let Some((f, counted, fence_line)) = self.carry {
            let more = b.iter().skip(self.pos).take_while(|x| **x == f).count();
            self.pos += more;
            if self.pos == b.len() && !end {
                self.carry = Some((f, counted + more, fence_line));
                return Stop::End;
            }
            self.carry = None;
            self.close_run(b, f, counted + more, fence_line);
        }
        while let Some(&c) = b.get(self.pos) {
            let i = self.pos;
            if !self.mid_line {
                // A fence line: up to three spaces, then three or more backticks or tildes.
                let mut j = i;
                while j < i + 3 && b.get(j) == Some(&b' ') {
                    j += 1;
                }
                if let Some(&f) = b.get(j).filter(|f| **f == b'`' || **f == b'~') {
                    let run = b.iter().skip(j).take_while(|x| **x == f).count();
                    if j + run == b.len() && !end {
                        if run <= MAX_DELIMITER {
                            return Stop::Hold(i);
                        }
                        // Longer than the window: let it out and go on counting it in the next piece.
                        self.carry = Some((f, run, true));
                        self.pos = b.len();
                        return Stop::End;
                    }
                    if run >= 3 {
                        self.pos = j + run;
                        self.close_run(b, f, run, true);
                        continue;
                    }
                }
                self.mid_line = true;
            }
            if c == b'\n' {
                if self.prev_newline {
                    // A blank line ends an unclosed inline span.
                    self.inline = None;
                }
                self.prev_newline = true;
                self.mid_line = false;
                self.line_text = false;
                self.pos += 1;
                continue;
            }
            self.prev_newline = false;
            if self.fence.is_some() {
                self.pos += 1;
                continue;
            }
            if c == b'`' {
                let run = b.iter().skip(i).take_while(|x| **x == b'`').count();
                if i + run == b.len() && !end {
                    if run <= MAX_DELIMITER {
                        return Stop::Hold(i);
                    }
                    self.carry = Some((b'`', run, false));
                    self.pos = b.len();
                    return Stop::End;
                }
                self.pos += run;
                self.close_run(b, b'`', run, false);
                continue;
            }
            if self.inline.is_none() && (c == b'<' || c == b'[') {
                let rest = text.get(i..).unwrap_or_default();
                match call_at(rest, markers, end, !self.line_text) {
                    Shape::Whole(_) => return Stop::Call(i),
                    Shape::Open => return Stop::Hold(i),
                    Shape::No => {}
                }
            }
            if c != b' ' && c != b'\t' {
                self.line_text = true;
            }
            self.pos += 1;
        }
        Stop::End
    }

    /// Applies a whole backtick or tilde run of `run` characters `f` that ends at `self.pos`: on a fence line
    /// it opens or closes a fence and the scan skips the rest of that line; elsewhere it opens or closes an
    /// inline code span.
    fn close_run(&mut self, b: &[u8], f: u8, run: usize, fence_line: bool) {
        if fence_line {
            match self.fence {
                None if self.inline.is_none() => self.fence = Some((f, run)),
                Some((open, len)) if open == f && run >= len => self.fence = None,
                _ => {}
            }
            let from = self.pos;
            self.pos = b
                .iter()
                .skip(from)
                .position(|x| *x == b'\n')
                .map_or(b.len(), |p| from + p);
        } else {
            match self.inline {
                None => self.inline = Some(run),
                Some(open) if open == run => self.inline = None,
                _ => {}
            }
        }
        self.mid_line = true;
        self.line_text = true;
    }
}

/// Whether `text`, read whole, holds a tool call outside code.
pub fn has_call(text: &str, markers: &[String]) -> bool {
    matches!(Scanner::default().run(text, markers, true), Stop::Call(_))
}

/// One streamed answer through the check (module docs).
#[derive(Debug, Clone, Default)]
pub struct Guard {
    markers: Vec<String>,
    text: String,
    shown: usize,
    cut: bool,
    scan: Scanner,
}

impl Guard {
    /// A guard that knows the template's `markers` (empty: by structure only).
    pub fn new(markers: Vec<String>) -> Guard {
        Guard {
            markers,
            ..Guard::default()
        }
    }

    /// The next piece of the answer; returns what of it may go out now.
    pub fn push(&mut self, piece: &str) -> String {
        if self.cut {
            return String::new();
        }
        self.text.push_str(piece);
        self.advance(false)
    }

    /// The answer ended: what was held and is not a call.
    pub fn finish(&mut self) -> String {
        if self.cut {
            return String::new();
        }
        self.advance(true)
    }

    fn advance(&mut self, end: bool) -> String {
        let upto = match self.scan.run(&self.text, &self.markers, end) {
            Stop::Call(at) => {
                self.cut = true;
                at
            }
            Stop::Hold(at) => at,
            Stop::End => self.text.len(),
        }
        .max(self.shown);
        let out = self
            .text
            .get(self.shown..upto)
            .unwrap_or_default()
            .to_owned();
        self.shown = upto;
        if self.cut {
            self.text.truncate(upto);
        }
        out
    }

    /// Lets out what is held now, for a line the check does not read to go out after it in order (noevia-rs#981).
    /// The scan still goes on from where the held text starts, so a call shape that text began counts when
    /// later text completes it, and then nothing more goes out. What lay between the two pieces is not
    /// read, so the shape is joined across it: a call is cut, never let out, at the cost of a rare cut of
    /// prose split around such a line.
    pub fn release(&mut self) -> String {
        if self.cut {
            return String::new();
        }
        let out = self.text.get(self.shown..).unwrap_or_default().to_owned();
        self.shown = self.text.len();
        out
    }

    /// A call was found: the rest of the answer was not let out.
    pub fn cut(&self) -> bool {
        self.cut
    }

    /// Everything let out so far.
    pub fn shown(&self) -> &str {
        self.text.get(..self.shown).unwrap_or_default()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    fn through(markers: &[&str], pieces: &[&str]) -> (String, bool) {
        let mut g = Guard::new(markers.iter().map(|s| (*s).to_owned()).collect());
        let mut out = String::new();
        for p in pieces {
            out.push_str(&g.push(p));
        }
        out.push_str(&g.finish());
        assert_eq!(out, g.shown());
        (out, g.cut())
    }

    #[test]
    fn delimiters() {
        assert_eq!(delimiter("<tool_call>x"), Shape::Whole(11));
        assert_eq!(delimiter("<|act_start|>"), Shape::Whole(13));
        assert_eq!(delimiter("[TOOL_CALLS] ["), Shape::Whole(12));
        assert_eq!(delimiter("<tool_"), Shape::Open);
        assert_eq!(delimiter("</tool_call>"), Shape::No);
        assert_eq!(delimiter("<a href=\"x\">"), Shape::No);
        assert_eq!(delimiter("[link](x)"), Shape::No);
        assert_eq!(delimiter("<>"), Shape::No);
    }

    #[test]
    fn plain_text_streams_unchanged() {
        let pieces = [
            "Go 1.25",
            " is out. See [the notes](https://go.dev/doc).",
            " a < b",
            " and x[0].",
        ];
        let (out, cut) = through(&[], &pieces);
        assert_eq!(out, pieces.concat());
        assert!(!cut);
        let html = ["<div>\n<p>hi</p>\n</div>", " <br/>"];
        assert_eq!(through(&[], &html), (html.concat(), false));
    }

    #[test]
    fn a_call_split_across_pieces_is_cut() {
        let (out, cut) = through(
            &[],
            &["Checking.\n<", "tool_ca", "ll>\n<func", "tion=web_fetch>\n<parameter=url>\nhttps://x\n</parameter>\n</function>\n</tool_call>"],
        );
        assert_eq!(out, "Checking.\n");
        assert!(cut);
        let (out, cut) = through(
            &[],
            &["<tool_call>\n{\"name\": \"search\", \"arguments\": {\"q\": \"x\"}}\n</tool_call>"],
        );
        assert_eq!((out.as_str(), cut), ("", true));
        assert_eq!(
            through(&[], &["<function=web_fetch>"]),
            (String::new(), true)
        );
        assert!(
            !through(&[], &["<input name=\"q\">"]).1,
            "bare, only `<tag=` is a call"
        );
        assert_eq!(
            through(&[], &["<call>\n<invoke name=\"x\">"]),
            (String::new(), true)
        );
    }

    #[test]
    fn code_is_never_a_call() {
        let fenced =
            "Example:\n```xml\n<tool_call>\n<function=web_fetch>\n</tool_call>\n```\nDone.";
        let pieces: Vec<String> = fenced.chars().map(String::from).collect();
        let refs: Vec<&str> = pieces.iter().map(String::as_str).collect();
        assert_eq!(through(&["<tool_call>"], &refs), (fenced.to_owned(), false));
        let inline = "Write `<tool_call><function=x>` to call.";
        assert_eq!(
            through(&["<tool_call>"], &[inline]),
            (inline.to_owned(), false)
        );
        let tilde = "~~~\n<function=x>\n~~~\n";
        assert_eq!(through(&[], &[tilde]), (tilde.to_owned(), false));
    }

    #[test]
    fn an_unfinished_shape_is_let_out_at_the_end() {
        assert_eq!(through(&[], &["a <tool_"]), ("a <tool_".to_owned(), false));
        assert_eq!(through(&[], &["x ``"]), ("x ``".to_owned(), false));
    }

    #[test]
    fn template_markers_catch_what_structure_does_not() {
        // `<|act|>` followed by free text is no call by structure; the template says it opens one.
        assert!(!through(&[], &["<|act|>lookup(x)"]).1);
        assert_eq!(
            through(&["<|act|>"], &["ok <|a", "ct|>lookup(x)"]),
            ("ok ".to_owned(), true)
        );
    }

    #[test]
    fn markers_from_a_synthetic_template() {
        let t = "{%- for message in messages %}{%- if message.tool_calls %}\
                 {%- for tool_call in message.tool_calls %}\
                 {%- if tool_call.function is defined %}{%- set tool_call = tool_call.function %}{%- endif %}\
                 {{- '\\n<tool_call>\\n<function=' + tool_call.name + '>\\n' }}\
                 {%- for k, v in tool_call.arguments.items() %}{{- '<parameter=' + k + '>\\n' + v + '\\n</parameter>\\n' }}{%- endfor %}\
                 {{- '</function>\\n</tool_call>' }}{%- endfor %}{%- endif %}{%- endfor %}";
        assert_eq!(tool_call_markers(t), ["<tool_call>"]);
        let before = "{%- if message.tool_calls %}{{- '[CALLS] [' }}{%- for c in message.tool_calls %}{{- c | tojson }}{%- endfor %}{{- ']' }}{%- endif %}";
        assert_eq!(tool_call_markers(before), ["[CALLS]"]);
        // A bare JSON call gives no marker; a template with no calls gives none.
        let json = "{%- for c in message.tool_calls %}{{- '{\"name\": \"' + c.name + '\"}' }}{%- endfor %}";
        assert!(tool_call_markers(json).is_empty());
        assert!(tool_call_markers("{{ messages[0].content }}").is_empty());
        assert!(has_call(
            "x\n<tool_call>\n{\"name\": \"lookup\", \"arguments\": {}}",
            &tool_call_markers(t)
        ));
        assert!(!has_call("x\n```\n<tool_call>\n```", &tool_call_markers(t)));
    }

    /// noevia-rs#981 item 1: a marker named in prose is no call; a marker followed by a call still is.
    #[test]
    fn a_marker_in_prose_is_no_call() {
        let m = &["<tool_call>", "[TOOL_CALLS]"];
        for prose in [
            "The <tool_call> tag wraps each call the model makes.",
            "Wrap it in <tool_call> and close it.",
            "Models write [TOOL_CALLS] before their calls.",
        ] {
            let pieces: Vec<String> = prose.chars().map(String::from).collect();
            let refs: Vec<&str> = pieces.iter().map(String::as_str).collect();
            assert_eq!(through(m, &refs), (prose.to_owned(), false), "{prose}");
        }
        // r1: at every split too, and before a delimiter that is followed by a marker named in prose.
        for prose in [
            "The <tool_call> tag wraps each call.",
            "Use <tool_call>, then the JSON.",
            "See <b><tool_call> tag</b> here.",
            "a <tool_call> tag",
        ] {
            at_every_split(m, prose, prose, false);
        }
        assert_eq!(
            through(
                m,
                &[
                    "Now:\n<tool_",
                    "call>\n{\"name\": \"search\", \"arguments\": {}}"
                ]
            ),
            ("Now:\n".to_owned(), true)
        );
        assert_eq!(
            through(
                m,
                &["ok [TOOL_CALLS] [", "{\"name\": \"s\", \"arguments\": {}}]"]
            ),
            ("ok ".to_owned(), true)
        );
        assert_eq!(
            through(m, &["ok <tool_call>lookup(", "x)"]),
            ("ok ".to_owned(), true)
        );
    }

    /// noevia-rs#981 item 2: a bare `<word=letter` in prose or maths is no call; one at a line's start, or closed by
    /// its `>`, still is.
    #[test]
    fn a_bare_tag_in_prose_is_no_call() {
        for prose in ["a<b=c", "if 0<x=y then", "so a<b=c,\nand d<e=f"] {
            let pieces: Vec<String> = prose.chars().map(String::from).collect();
            let refs: Vec<&str> = pieces.iter().map(String::as_str).collect();
            assert_eq!(through(&[], &refs), (prose.to_owned(), false), "{prose}");
            assert!(!has_call(prose, &[]), "{prose}");
        }
        assert_eq!(
            through(&[], &["Checking.\n  <func", "tion=web_fetch\n"]),
            ("Checking.\n  ".to_owned(), true)
        );
        assert_eq!(
            through(&[], &["Checking <function=web", "_fetch> now"]),
            ("Checking ".to_owned(), true)
        );
    }

    /// `text` streamed in two pieces at every split point, and in equal pieces of every size, always gives
    /// `want` and the cut.
    fn at_every_split(markers: &[&str], text: &str, want: &str, cut: bool) {
        for k in (0..=text.len()).filter(|k| text.is_char_boundary(*k)) {
            assert_eq!(
                through(markers, &[&text[..k], &text[k..]]),
                (want.to_owned(), cut),
                "split at {k}: {text:?}"
            );
        }
        for size in 1..=text.len() {
            let mut pieces = Vec::new();
            let mut i = 0;
            while i < text.len() {
                let mut j = (i + size).min(text.len());
                while !text.is_char_boundary(j) {
                    j += 1;
                }
                pieces.push(&text[i..j]);
                i = j;
            }
            assert_eq!(
                through(markers, &pieces),
                (want.to_owned(), cut),
                "pieces of {size}: {text:?}"
            );
        }
    }

    /// noevia-rs#981 r1: a marker, a bare name, then argument tags is a call.
    #[test]
    fn a_marker_then_a_name_and_arg_tags_is_cut() {
        at_every_split(
            &["<tool_call>"],
            "Sure.\n<tool_call>lookup\n<arg_key>city</arg_key>\n<arg_value>Paris</arg_value>\n</tool_call>",
            "Sure.\n",
            true,
        );
    }

    /// noevia-rs#981 r1: a marker, a name, then a bracket tag and JSON arguments is a call.
    #[test]
    fn a_marker_then_a_name_and_bracket_args_is_cut() {
        at_every_split(
            &["[TOOL_CALLS]"],
            "Sure.[TOOL_CALLS]lookup[ARGS]{\"city\": \"Paris\"}",
            "Sure.",
            true,
        );
    }

    /// noevia-rs#981 r1: a marker straight followed by another marker is a call.
    #[test]
    fn a_marker_then_another_marker_is_cut() {
        at_every_split(
            &["<|calls_begin|>", "<|call_begin|>"],
            "Sure.<|calls_begin|><|call_begin|>functions.lookup:0<|call_args|>{\"city\": \"Paris\"}<|call_end|><|calls_end|>",
            "Sure.",
            true,
        );
    }

    /// noevia-rs#981 r1: a marker, then a list of calls written as functions, is a call.
    #[test]
    fn a_marker_then_a_list_of_function_calls_is_cut() {
        at_every_split(
            &["<|call_start|>"],
            "Sure.<|call_start|>[lookup(city=\"Paris\")]<|call_end|>",
            "Sure.",
            true,
        );
    }

    /// noevia-rs#981 r1: fullwidth-bar markers (U+FF5C, U+2581), where only the inner one is the template's
    /// marker: the call starts at the outer delimiter.
    #[test]
    fn fullwidth_bar_markers_are_cut() {
        let inner = "<\u{ff5c}call\u{2581}begin\u{ff5c}>";
        let text = format!(
            "Sure.<\u{ff5c}calls\u{2581}begin\u{ff5c}>{inner}function<\u{ff5c}call\u{2581}sep\u{ff5c}>lookup\n```json\n{{\"city\": \"Paris\"}}\n```<\u{ff5c}call\u{2581}end\u{ff5c}>"
        );
        at_every_split(&[inner], &text, "Sure.", true);
    }

    /// noevia-rs#981 r1 item 2: a `>` later on the line does not close a bare tag with a blank inside it.
    #[test]
    fn a_bare_tag_with_a_blank_before_its_close_is_no_call() {
        let prose = "if a<b=c and c>d then";
        at_every_split(&[], prose, prose, false);
        assert!(!has_call(prose, &[]));
        at_every_split(&[], "ok <fn=x> done", "ok ", true);
        at_every_split(&[], "ok\n<function=x\n", "ok\n", true);
    }

    /// noevia-rs#981 r1 item 3: a long run after an open shape is decided within a fixed window, so 1 MB of
    /// it streams in well under a second (it used to take minutes: every piece re-read the whole run).
    #[test]
    fn a_long_run_after_an_open_shape_is_decided_quickly() {
        let mb = 1 << 20;
        let cases: Vec<(String, bool)> = vec![
            (format!("<tool_call>{}", " ".repeat(mb)), true),
            (format!("x <tool_call> {}", "a".repeat(mb)), false),
            (format!("x <{}", "a".repeat(mb)), false),
            (format!("x <b>{}", " ".repeat(mb)), false),
            (format!("x {}", "`".repeat(mb)), false),
            (format!("\n{}", "`".repeat(mb)), false),
            // r2: a delimiter, then a call-tag name and a long run of blanks.
            (format!("x <b><a{}", " ".repeat(mb)), false),
            (format!("x <b><a{}", "\t".repeat(mb)), false),
            (format!("x [A]<a{}", " ".repeat(mb)), false),
        ];
        for (text, cut) in cases {
            let (tx, rx) = std::sync::mpsc::channel();
            let head: String = text.chars().take(14).collect();
            std::thread::spawn(move || {
                let mut g = Guard::new(vec!["<tool_call>".to_owned()]);
                let mut shown = 0;
                for piece in text.as_bytes().chunks(16) {
                    shown += g.push(std::str::from_utf8(piece).unwrap()).len();
                }
                shown += g.finish().len();
                let _ = tx.send((shown == text.len(), g.cut()));
            });
            let got = rx.recv_timeout(std::time::Duration::from_secs(1));
            assert_eq!(got, Ok((!cut, cut)), "{head:?}…");
        }
    }

    /// noevia-rs#981 r1 item 4: text let out early (for a line the check does not read) still counts as the
    /// start of a call that later text completes, so the rest is cut.
    #[test]
    fn a_call_begun_in_released_text_is_still_cut() {
        let mut g = Guard::new(Vec::new());
        assert_eq!(g.push("ok <tool_"), "ok ");
        assert_eq!(g.release(), "<tool_");
        assert_eq!(g.push("call>\n{\"name\": \"s\", \"arguments\": {}}"), "");
        assert!(g.cut());
        assert_eq!(g.finish(), "");
        let mut g = Guard::new(Vec::new());
        assert_eq!(g.push("a <"), "a ");
        assert_eq!(g.release(), "<");
        assert_eq!(g.push(" b"), " b");
        assert_eq!(g.finish(), "");
        assert!(!g.cut());
    }

    /// noevia-rs#986 r2 item 2: a backtick run longer than the window reads the same at every split, so a
    /// long closing fence split across pieces still closes the fence and a call after it is cut.
    #[test]
    fn a_long_fence_split_across_pieces_reads_as_whole() {
        let m = &["<tool_call>"];
        let fence = "`".repeat(70);
        let text =
            format!("{fence}\ncode\n{fence}\n<tool_call>\n{{\"name\":\"x\",\"arguments\":{{}}}}");
        let want = format!("{fence}\ncode\n{fence}\n");
        assert!(has_call(&text, &["<tool_call>".to_owned()]));
        at_every_split(m, &text, &want, true);
        // A shorter closing run does not close it, at any split.
        let short = format!("{fence}\ncode\n{}\n<tool_call>\n{{}}", "`".repeat(66));
        at_every_split(m, &short, &short, false);
        // An inline span of 70 backticks, closed by 70, then a call; and one left open by 66.
        let span = format!("x {fence}<tool_call>a{fence} <tool_call>\n{{}}");
        at_every_split(m, &span, &format!("x {fence}<tool_call>a{fence} "), true);
        let open = format!("x {fence}a{} <tool_call>\n{{}}", "`".repeat(66));
        at_every_split(m, &open, &open, false);
    }

    /// noevia-rs#986 r2 item 3: a marker, a blank, then a name ended by a newline or another tag is a call;
    /// a marker, a blank and ordinary words is still prose.
    #[test]
    fn a_marker_a_blank_and_a_name_is_cut() {
        at_every_split(
            &["<tool_call>"],
            "Sure.<tool_call> lookup\n<arg_key>city</arg_key>\n<arg_value>Paris</arg_value>\n</tool_call>",
            "Sure.",
            true,
        );
        at_every_split(
            &["[TOOL_CALLS]"],
            "Sure.[TOOL_CALLS] lookup[ARGS]{\"city\": \"Paris\"}",
            "Sure.",
            true,
        );
        at_every_split(
            &["<tool_call>"],
            "Sure.<tool_call> lookup<arg_key>c</arg_key>",
            "Sure.",
            true,
        );
        for prose in [
            "The <tool_call> tag wraps each call.",
            "Use <tool_call> tags.\nThen stop.",
            "Write <tool_call> first, then the JSON.",
            "[TOOL_CALLS] goes first.",
            "A <tool_call> marker: see below.",
        ] {
            at_every_split(&["<tool_call>", "[TOOL_CALLS]"], prose, prose, false);
        }
    }
}
