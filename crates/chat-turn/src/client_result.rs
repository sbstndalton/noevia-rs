//! `server/tool-result-client.cjs` (#3494): the client's copy of a tool result.
//!
//! The client was sent only the first 300 characters of each tool result (about 200 after the compaction note), so a
//! reply that cites a web search could not be checked against what the search returned. The client now gets up to
//! [`PER_RESULT`] units of each result (the client's own limit), with a total per reply of [`PER_TURN`] so a long tool
//! loop cannot grow the stream or the saved chat without bound. Once that total is spent, each further result keeps
//! [`FLOOR`]. The model's own copy is unchanged (`reduce_tool_result` with the tool result cap).
//!
//! Lengths and cuts count UTF-16 code units as `String.prototype.length` and `slice` do, and a cut never leaves half
//! of a surrogate pair.
//!
//! noevia-rs#976: a result that is JSON (as the tool sent it, or after `reduce_tool_result`'s one-line note) is never cut
//! mid-JSON. Over its allowance it is compacted ([`fit`]): long strings shortened, then whole entries dropped from the end
//! of its longest lists, then whole fields other than a link or a title, until the JSON fits. The client parses it (a web
//! search's pages for the Sources row), and the one limit it is held to is the allowance [`ClientResults::take`] gives.
//!
//! noevia-rs#983: a link is never cut (a cut one opens the wrong page): the value of a [`KEEP`] field and any string
//! that is a web address stay whole, and go only as a whole entry or field. A result that is one JSON string is
//! shortened as a string and stays one.

use js_json::{wtf16, JValue};

/// `TOOL_RESULT_CLIENT_CHARS`.
pub const PER_RESULT: usize = 4000;
/// `TOOL_RESULT_CLIENT_TURN_CHARS`.
pub const PER_TURN: usize = 16000;
/// `TOOL_RESULT_CLIENT_FLOOR`.
pub const FLOOR: usize = 300;

/// `headUnits(text, max)`: the first `max` UTF-16 units of `text`, never ending on half of a surrogate pair.
#[must_use]
pub fn head_units(text: &str, max: usize) -> String {
    if wtf16::len(text) <= max {
        return text.to_owned();
    }
    // `slice` keeps the high surrogate of a pair it cuts in half, as JS does; that one goes too.
    let mut out = wtf16::slice(text, max);
    if out
        .chars()
        .next_back()
        .and_then(wtf16::lone_unit)
        .is_some_and(|u| (0xD800..=0xDBFF).contains(&u))
    {
        out.pop();
    }
    out
}

/// A string longer than this is shortened first (about a snippet; a link or a title is shorter).
const SHORT_UNITS: usize = 300;
/// Fields kept to the last, so the entries that stay still say where they came from.
const KEEP: [&str; 6] = ["url", "link", "href", "title", "name", "query"];

/// The client's copy of `text` in at most `max` UTF-16 units: `text` itself when it fits; JSON (an object, an array or a
/// string, alone or after a one-line `[...]` note) compacted to JSON that fits, the note kept when it takes at most half
/// the allowance; anything else [`head_units`].
#[must_use]
pub fn fit(text: &str, max: usize) -> String {
    if wtf16::len(text) <= max {
        return text.to_owned();
    }
    fit_json(text, max).unwrap_or_else(|| head_units(text, max))
}

fn fit_json(text: &str, max: usize) -> Option<String> {
    let (note, body) = match parse_container(text) {
        Some(v) => (None, v),
        None => {
            let (first, rest) = text.split_once('\n')?;
            if !(first.starts_with('[') && first.ends_with(']')) {
                return None;
            }
            (Some(first), parse_container(rest)?)
        }
    };
    // The note is kept when it takes at most half the allowance; the JSON gets the rest.
    let note = note.filter(|n| 2 * (wtf16::len(n) + 1) <= max);
    let room = note.map_or(max, |n| max - wtf16::len(n) - 1);
    let json = compact(body, room)?;
    Some(match note {
        Some(n) => format!("{n}\n{json}"),
        None => json,
    })
}

fn parse_container(text: &str) -> Option<JValue> {
    wtf16::parse(text.trim())
        .ok()
        .filter(|v| matches!(v, JValue::Obj(_) | JValue::Arr(_) | JValue::Str(_)))
}

/// A web address: cut, it would open another page.
fn is_link(s: &str) -> bool {
    let lower = s.get(..8).unwrap_or(s).to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// One JSON string in at most `max` units: `text` shortened with an ellipsis, as long as fits; a link is never cut, so
/// one that does not fit goes whole (the empty string).
fn fit_string(text: &str, max: usize) -> Option<String> {
    let written = |k: usize| {
        let mut short = head_units(text, k);
        short.push('\u{2026}');
        wtf16::stringify(&JValue::Str(short))
    };
    let mut best = wtf16::stringify(&JValue::Str(String::new()))?;
    if !is_link(text) {
        // The longest head that fits (the written length only grows with the head).
        let (mut lo, mut hi) = (0, wtf16::len(text));
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            if wtf16::len(&written(mid)?) <= max {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        let out = written(lo)?;
        if wtf16::len(&out) <= max {
            best = out;
        }
    }
    (wtf16::len(&best) <= max).then_some(best)
}

fn units(v: &JValue) -> Option<usize> {
    wtf16::stringify(v).map(|s| wtf16::len(&s))
}

/// `value` as JSON in at most `max` units, made smaller step by step; `None` only when it cannot be written.
fn compact(mut value: JValue, max: usize) -> Option<String> {
    if let JValue::Str(text) = &value {
        return fit_string(text, max);
    }
    shorten(&mut value);
    // Whole entries from the end of the longest list down to one each, then whole fields (not a link or a title),
    // then the last entries, then nothing.
    while units(&value)? > max && drop_entries(&mut value, max, 1)? {}
    while units(&value)? > max && drop_field(&mut value) {}
    while units(&value)? > max && drop_entries(&mut value, max, 0)? {}
    if units(&value)? > max {
        value = match value {
            JValue::Arr(_) => JValue::Arr(Vec::new()),
            _ => JValue::Obj(Vec::new()),
        };
    }
    wtf16::stringify(&value)
}

/// Every string longer than [`SHORT_UNITS`] cut to it, with an ellipsis; a link (a [`KEEP`] field's value or a web
/// address) is left whole.
fn shorten(v: &mut JValue) {
    match v {
        JValue::Str(s) if wtf16::len(s) > SHORT_UNITS && !is_link(s) => {
            let mut short = head_units(s, SHORT_UNITS - 1);
            short.push('\u{2026}');
            *s = short;
        }
        JValue::Arr(items) => items.iter_mut().for_each(shorten),
        JValue::Obj(fields) => fields
            .iter_mut()
            .filter(|(k, _)| !KEEP.contains(&k.as_str()))
            .for_each(|(_, f)| shorten(f)),
        _ => {}
    }
}

/// The path (indices into arrays and objects) and the written length of every list longer than `keep`.
fn lists(v: &JValue, keep: usize, path: &mut Vec<usize>, out: &mut Vec<(Vec<usize>, usize)>) {
    let children: Vec<&JValue> = match v {
        JValue::Arr(items) => {
            if items.len() > keep {
                if let Some(n) = units(v) {
                    out.push((path.clone(), n));
                }
            }
            items.iter().collect()
        }
        JValue::Obj(fields) => fields.iter().map(|(_, f)| f).collect(),
        _ => return,
    };
    for (i, c) in children.into_iter().enumerate() {
        path.push(i);
        lists(c, keep, path, out);
        path.pop();
    }
}

fn at<'v>(v: &'v mut JValue, path: &[usize]) -> Option<&'v mut JValue> {
    let Some((first, rest)) = path.split_first() else {
        return Some(v);
    };
    let child = match v {
        JValue::Arr(items) => items.get_mut(*first)?,
        JValue::Obj(fields) => &mut fields.get_mut(*first)?.1,
        _ => return None,
    };
    at(child, rest)
}

/// Drops entries from the end of the longest list (keeping `keep`) until the whole fits `max` or that list is down to
/// `keep`. `Some(false)`: no list has more than `keep` entries.
fn drop_entries(value: &mut JValue, max: usize, keep: usize) -> Option<bool> {
    let mut found = Vec::new();
    lists(value, keep, &mut Vec::new(), &mut found);
    let Some((path, _)) = found.into_iter().max_by_key(|(_, n)| *n) else {
        return Some(false);
    };
    let mut over = units(value)?.saturating_sub(max);
    let Some(JValue::Arr(items)) = at(value, &path) else {
        return Some(false);
    };
    while items.len() > keep && over > 0 {
        let last = items.pop()?;
        // The entry and the comma before it (or, for the last one left, none).
        over = over.saturating_sub(units(&last)? + usize::from(!items.is_empty()));
    }
    Some(true)
}

/// Drops the longest field holding no list or object that is not one of [`KEEP`] (anywhere in `value`). False when
/// there is none.
fn drop_field(value: &mut JValue) -> bool {
    fn longest(v: &JValue, path: &mut Vec<usize>, best: &mut Option<(Vec<usize>, usize)>) {
        match v {
            JValue::Arr(items) => {
                for (i, c) in items.iter().enumerate() {
                    path.push(i);
                    longest(c, path, best);
                    path.pop();
                }
            }
            JValue::Obj(fields) => {
                for (i, (k, f)) in fields.iter().enumerate() {
                    path.push(i);
                    if !KEEP.contains(&k.as_str()) && !matches!(f, JValue::Arr(_) | JValue::Obj(_))
                    {
                        let n = units(f).unwrap_or(0) + wtf16::len(k);
                        if best.as_ref().is_none_or(|(_, b)| n > *b) {
                            *best = Some((path.clone(), n));
                        }
                    }
                    longest(f, path, best);
                    path.pop();
                }
            }
            _ => {}
        }
    }
    let mut best = None;
    longest(value, &mut Vec::new(), &mut best);
    let Some((mut path, _)) = best else {
        return false;
    };
    let Some(field) = path.pop() else {
        return false;
    };
    match at(value, &path) {
        Some(JValue::Obj(fields)) if field < fields.len() => {
            fields.remove(field);
            true
        }
        _ => false,
    }
}

/// One reply's budget (`createClientResultBudget`): gives the client's text for each tool result in turn.
#[derive(Debug, Clone)]
pub struct ClientResults {
    per_result: usize,
    floor: usize,
    left: usize,
}

impl Default for ClientResults {
    fn default() -> Self {
        Self::new(PER_RESULT, PER_TURN, FLOOR)
    }
}

impl ClientResults {
    #[must_use]
    pub fn new(per_result: usize, per_turn: usize, floor: usize) -> Self {
        Self {
            per_result,
            floor,
            left: per_turn,
        }
    }

    /// The client's text for one tool result, charged to the reply's total.
    pub fn take(&mut self, result: &str) -> String {
        let out = fit(result, self.floor.max(self.per_result.min(self.left)));
        self.left = self.left.saturating_sub(wtf16::len(&out));
        out
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn a_cut_never_splits_a_pair() {
        assert_eq!(head_units("ab\u{1F600}", 3), "ab");
        assert_eq!(head_units("ab\u{1F600}", 4), "ab\u{1F600}");
        assert_eq!(head_units("short", 3), "sho");
        assert_eq!(head_units("short", 9), "short");
    }

    #[test]
    fn the_reply_budget_is_spent_then_the_floor_applies() {
        let big = "a".repeat(10000);
        let mut take = ClientResults::default();
        let lens: Vec<usize> = (0..5).map(|_| take.take(&big).len()).collect();
        assert_eq!(lens, [4000, 4000, 4000, 4000, 300]);
        let mut part = ClientResults::new(4000, 5000, 300);
        assert_eq!(part.take(&big).len(), 4000);
        assert_eq!(part.take(&big).len(), 1000, "what is left of the total");
        assert_eq!(part.take(&big).len(), 300, "the floor");
    }

    /// A synthetic web search result, `n` pages of `snippet` units each.
    fn search(n: usize, snippet: usize) -> String {
        let results: Vec<String> = (0..n)
            .map(|i| {
                format!(
                    r#"{{"title":"QA page {i}","url":"https://qa.example/{i}","content":"{}","score":0.5,"raw_content":null}}"#,
                    "x".repeat(snippet)
                )
            })
            .collect();
        format!(
            r#"{{"query":"qa synthetic","answer":"{}","results":[{}],"response_time":1.2}}"#,
            "y".repeat(snippet),
            results.join(",")
        )
    }

    #[test]
    fn json_over_the_allowance_stays_json_within_it() {
        for (n, snippet) in [(12, 1200), (40, 250), (3, 9000), (1, 20000)] {
            let raw = search(n, snippet);
            assert!(wtf16::len(&raw) > PER_RESULT);
            let out = ClientResults::default().take(&raw);
            assert!(
                wtf16::len(&out) <= PER_RESULT,
                "{n}x{snippet}: {}",
                out.len()
            );
            let v = wtf16::parse(&out).expect("valid JSON");
            assert_eq!(v.get("query").as_str(), Some("qa synthetic"));
            let JValue::Arr(pages) = v.get("results") else {
                panic!("results kept: {out}")
            };
            assert!(!pages.is_empty(), "{n}x{snippet}");
            for (i, p) in pages.iter().enumerate() {
                assert_eq!(
                    p.get("url").as_str(),
                    Some(format!("https://qa.example/{i}").as_str())
                );
            }
        }
    }

    #[test]
    fn a_reduced_note_is_kept_when_there_is_room_and_never_breaks_the_json() {
        let raw = format!("[compacted: empty fields removed and long values shortened; 14981 → 5218 characters.]\n{}", search(12, 400));
        let out = fit(&raw, PER_RESULT);
        assert!(wtf16::len(&out) <= PER_RESULT);
        let (note, json) = out.split_once('\n').expect("note kept");
        assert!(note.starts_with("[compacted:"));
        assert!(wtf16::parse(json).is_ok(), "{json}");
        // The floor: still JSON after the note; with no room for the note, JSON alone.
        let small = fit(&raw, FLOOR);
        assert!(wtf16::len(&small) <= FLOOR);
        let (_, json) = small.split_once("\n").expect("note kept");
        assert!(wtf16::parse(json).is_ok(), "{small}");
        let tiny = fit(&raw, 150);
        assert!(wtf16::len(&tiny) <= 150);
        assert!(wtf16::parse(&tiny).is_ok(), "{tiny}");
    }

    /// Every string anywhere in `v`.
    fn strings<'v>(v: &'v JValue, out: &mut Vec<&'v str>) {
        match v {
            JValue::Str(s) => out.push(s),
            JValue::Arr(items) => items.iter().for_each(|i| strings(i, out)),
            JValue::Obj(fields) => fields.iter().for_each(|(_, f)| strings(f, out)),
            _ => {}
        }
    }

    /// A long link of page `i`, with non-ASCII in its path.
    fn long_url(i: usize) -> String {
        format!(
            "https://qa.example/{i}/caf\u{e9}-\u{6f22}\u{5b57}/{}",
            "q".repeat(500)
        )
    }

    /// noevia-rs#983 F2: a link is never cut, whatever its length.
    #[test]
    fn long_links_stay_whole() {
        let pages: Vec<String> = (0..20)
            .map(|i| {
                format!(
                    r#"{{"title":"QA page {i}","url":"{}","content":"{}","images":["{}"]}}"#,
                    long_url(i),
                    "x".repeat(800),
                    long_url(100 + i)
                )
            })
            .collect();
        let raw = format!(
            r#"{{"query":"qa synthetic","results":[{}]}}"#,
            pages.join(",")
        );
        let out = fit(&raw, PER_RESULT);
        assert!(wtf16::len(&out) <= PER_RESULT);
        let v = wtf16::parse(&out).expect("valid JSON");
        let JValue::Arr(kept) = v.get("results") else {
            panic!("results kept: {out}")
        };
        assert!(!kept.is_empty(), "{out}");
        let mut all = Vec::new();
        strings(&v, &mut all);
        let links: Vec<&&str> = all.iter().filter(|s| s.starts_with("https://")).collect();
        assert!(!links.is_empty(), "{out}");
        for s in links {
            assert!((0..200).any(|i| **s == long_url(i)), "a cut link: {s}");
        }
        // A link too long for the allowance goes whole: the entry, never a part of it.
        let one = format!(r#"{{"results":[{{"url":"{}"}}]}}"#, long_url(1));
        let out = fit(&one, 300);
        assert!(wtf16::len(&out) <= 300);
        assert!(!out.contains("https://"), "{out}");
        assert!(wtf16::parse(&out).is_ok(), "{out}");
    }

    /// noevia-rs#983 F3: multi-byte text and astral-plane emoji at every cut point stay valid JSON within the allowance.
    #[test]
    fn unicode_at_the_cut_stays_valid_json_within_the_allowance() {
        for filler in [
            "\u{e9}",
            "\u{6f22}",
            "\u{1F600}",
            "a\u{1F468}\u{200D}\u{1F469}",
        ] {
            for shift in 0..4 {
                // The snippet's 299th/300th units land on each part of a multi-unit character in turn.
                let snippet = format!("{}{}", "x".repeat(296 + shift), filler.repeat(400));
                let pages: Vec<String> = (0..20)
                    .map(|i| {
                        format!(
                            r#"{{"title":"QA {filler} {i}","url":"{}","content":"{snippet}"}}"#,
                            long_url(i)
                        )
                    })
                    .collect();
                let raw = format!(
                    r#"{{"query":"qa {filler}","answer":"{snippet}","results":[{}]}}"#,
                    pages.join(",")
                );
                for max in [PER_RESULT, FLOOR, 150] {
                    let out = fit(&raw, max);
                    assert!(wtf16::len(&out) <= max, "{filler} {shift} {max}");
                    let v = wtf16::parse(&out).expect("valid JSON");
                    let mut all = Vec::new();
                    strings(&v, &mut all);
                    for s in all {
                        assert!(!s.contains('\u{FFFD}'), "a split character: {s}");
                        if s.starts_with("https://") {
                            assert!((0..20).any(|i| s == long_url(i)), "a cut link: {s}");
                        }
                    }
                }
                // As one JSON string (F4), cut on the same boundaries.
                let raw = wtf16::stringify(&JValue::Str(snippet.repeat(10))).unwrap();
                for max in [PER_RESULT, FLOOR, 7] {
                    let out = fit(&raw, max);
                    assert!(wtf16::len(&out) <= max, "{filler} {shift} {max}");
                    let JValue::Str(s) = wtf16::parse(&out).expect("valid JSON") else {
                        panic!("a string: {out}")
                    };
                    assert!(!s.contains('\u{FFFD}'), "a split character: {s}");
                }
            }
        }
    }

    /// noevia-rs#983 F4: a result that is one JSON string stays one JSON string, as long as fits; a link goes whole.
    #[test]
    fn a_bare_json_string_stays_a_json_string() {
        let raw =
            wtf16::stringify(&JValue::Str(format!("QA \"quoted\"\n{}", "z".repeat(9000)))).unwrap();
        let out = fit(&raw, PER_RESULT);
        assert!(wtf16::len(&out) <= PER_RESULT);
        assert!(
            wtf16::len(&out) > PER_RESULT - 10,
            "as long as fits: {}",
            out.len()
        );
        let JValue::Str(s) = wtf16::parse(&out).expect("valid JSON") else {
            panic!("a string: {out}")
        };
        assert!(s.starts_with("QA \"quoted\"\n") && s.ends_with('\u{2026}'));
        // After a note too.
        let noted = format!("[compacted: QA.]\n{raw}");
        let out = fit(&noted, PER_RESULT);
        let (note, json) = out.split_once('\n').expect("note kept");
        assert_eq!(note, "[compacted: QA.]");
        assert!(matches!(wtf16::parse(json), Ok(JValue::Str(_))), "{json}");
        // A link is not cut.
        let link = wtf16::stringify(&JValue::Str(long_url(3))).unwrap();
        assert_eq!(fit(&link, 300), "\"\"");
    }

    #[test]
    fn text_that_is_not_json_is_cut_as_before() {
        let text = format!("plain {}", "z".repeat(5000));
        assert_eq!(fit(&text, PER_RESULT), head_units(&text, PER_RESULT));
        let broken = format!("{{\"a\":\"{}", "z".repeat(5000));
        assert_eq!(fit(&broken, PER_RESULT), head_units(&broken, PER_RESULT));
    }
}
