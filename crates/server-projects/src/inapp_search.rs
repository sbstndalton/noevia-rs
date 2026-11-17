//! The in-app MCP server's `project_search` tool (core `mcp-internal-tools.cjs` `project_search`,
//! run by `mcp-internal.cjs`'s `tools/call`), less the search itself: the caller runs the account's
//! search between [`begin`] and [`finish`] (the front's native search, `rag.cjs` `searchProject`).
//!
//! In core's order:
//! 1. `requireProject`: no project in the call, or none of that id, is the thrown
//!    "this chat is not in a project, so there are no project files" (an `ERROR: ` text, `isError`).
//! 2. `String(args.query || '').trim()`, empty: the thrown "a query is required".
//! 3. `ports.ragAvailable()`: the index support is loaded. Always so in the front (its index reader
//!    is compiled in); core's "Retrieval is not available ..." answer is a deployment whose
//!    better-sqlite3/sqlite-vec failed to load, which a front never is. Named difference.
//! 4. The search's hits, kept where `hit.file` is the name of one of the project's files as stored
//!    now (a stale index row outlives its file); none: `Nothing in this project matched "<query>".`;
//!    else `[from <file>] <body>` joined by a blank line, clipped to 8 000 UTF-16 units.
//!
//! With `NOEVIA_INAPP_CLIP_SAFE=1` (noevia#2853/#2854, off by default; core reads the same
//! switch) the cut never halves a surrogate pair and the no-match answer, which quotes the query,
//! is clipped as well ([`finish_with`]). Core then also reads the file list before it searches,
//! which [`begin`] does in both modes (a list it would throw on is core's before any search).
//!
//! [`Step::Core`] / `None` is every call whose answer core words from a JavaScript error the port
//! does not copy (a TypeError on a `files` that is not an array, or a file record that is `null`),
//! or that the front could not hand on as core's server would ([`crate::file_read`]'s rules: a lone
//! surrogate, the reply cap, a reserved character in the arguments). The caller then leaves the
//! call to core's server, so the answer stays core's.
use crate::file_read::{clip_safe, clip_with, deliverable, reserved_in, text_result, NO_PROJECT};
use js_json::{number_to_string, JValue};

/// The tool this module answers.
pub const NAME: &str = "project_search";

/// mcp-internal-tools.cjs `project_search`'s own thrown message for an empty query, as
/// mcp-internal.cjs words a thrown error (`ERROR: ` + message, `isError`).
pub const NO_QUERY: &str = "ERROR: a query is required";

/// What [`begin`] decided.
#[derive(Debug, PartialEq)]
pub enum Step {
    /// The tool's result without a search (no project, no query).
    Answer(JValue),
    /// Search the project for `query` (already trimmed), then [`finish`].
    Search { query: String },
    /// Core's server answers this call.
    Core,
}

/// JS `String(v)` for a JSON value (no `undefined` here: [`truthy`] has taken it). Arrays are
/// `Array.prototype.join(',')`, whose `null` and `undefined` elements are empty; an object is
/// `[object Object]`. `None` where `String()` throws: an object with an own `toString` key (JSON
/// cannot make it callable, so ToPrimitive skips it, `valueOf` gives the object back, and core
/// answers "Cannot convert object to primitive value"), also inside an array.
fn js_string(v: &JValue) -> Option<String> {
    Some(match v {
        JValue::Undefined => "undefined".into(),
        JValue::Null => "null".into(),
        JValue::Bool(b) => b.to_string(),
        JValue::Num(n) => number_to_string(*n),
        JValue::Str(s) => s.clone(),
        JValue::Arr(items) => {
            let mut parts = Vec::with_capacity(items.len());
            for e in items {
                parts.push(match e {
                    JValue::Undefined | JValue::Null => String::new(),
                    other => js_string(other)?,
                });
            }
            parts.join(",")
        }
        JValue::Obj(pairs) if pairs.iter().any(|(k, _)| k == "toString") => return None,
        JValue::Obj(_) => "[object Object]".into(),
    })
}

/// JS truthiness of a JSON value.
fn truthy(v: &JValue) -> bool {
    match v {
        JValue::Undefined | JValue::Null => false,
        JValue::Bool(b) => *b,
        JValue::Num(n) => *n != 0.0 && !n.is_nan(),
        JValue::Str(s) => !s.is_empty(),
        JValue::Arr(_) | JValue::Obj(_) => true,
    }
}

/// `String(args.query || '').trim()`, or `None` where `String()` throws (core's TypeError). `args`
/// is what mcp-internal.cjs hands the handler: the call's `params.arguments` when it is a plain
/// object, else `{}`.
pub fn query_of(arguments: &JValue) -> Option<String> {
    let q = if arguments.is_object() {
        arguments.get("query")
    } else {
        &JValue::Undefined
    };
    if truthy(q) {
        Some(crate::js::trim(&js_string(q)?).to_string())
    } else {
        Some(String::new())
    }
}

/// The project's file names as `new Set((project.files || []).map((f) => f.name))` holds the string
/// ones, or `None` where that line throws (a truthy `files` that is not an array, or a `null` file):
/// core's TypeError text is core's.
fn present(project: &JValue) -> Option<Vec<&str>> {
    let files = project.get("files");
    if !truthy(files) {
        return Some(Vec::new());
    }
    let JValue::Arr(items) = files else {
        return None;
    };
    let mut names = Vec::with_capacity(items.len());
    for f in items {
        match f {
            JValue::Undefined | JValue::Null => return None,
            JValue::Obj(_) => {
                if let JValue::Str(n) = f.get("name") {
                    names.push(n.as_str());
                }
            }
            // A primitive's `.name` is undefined (strings and numbers have none of their own).
            _ => {}
        }
    }
    Some(names)
}

/// The steps before the search: `project` is the call's project as stored now (`None`: the call
/// has none, or no project of that id).
pub fn begin(project: Option<&JValue>, arguments: &JValue) -> Step {
    if reserved_in(arguments) {
        return Step::Core;
    }
    let Some(project) = project else {
        return Step::Answer(text_result(NO_PROJECT.into(), true));
    };
    // A project the filter would throw on is core's before anything is searched.
    if present(project).is_none() {
        return Step::Core;
    }
    let Some(query) = query_of(arguments) else {
        return Step::Core;
    };
    if query.is_empty() {
        return Step::Answer(text_result(NO_QUERY.into(), true));
    }
    Step::Search { query }
}

/// The tool's result for the search's hits (`(file, body)`, in the search's order), or `None` for
/// core's server.
pub fn finish(project: &JValue, query: &str, hits: &[(String, String)]) -> Option<JValue> {
    finish_with(project, query, hits, clip_safe())
}

/// [`finish`] with the clip switch given (`safe`: `NOEVIA_INAPP_CLIP_SAFE=1`).
pub fn finish_with(
    project: &JValue,
    query: &str,
    hits: &[(String, String)],
    safe: bool,
) -> Option<JValue> {
    let names = present(project)?;
    let usable: Vec<String> = hits
        .iter()
        .filter(|(file, _)| names.contains(&file.as_str()))
        .map(|(file, body)| format!("[from {file}] {body}"))
        .collect();
    let text = if usable.is_empty() {
        let none = format!("Nothing in this project matched \"{query}\".");
        if safe {
            clip_with(&none, true)
        } else {
            none
        }
    } else {
        clip_with(&usable.join("\n\n"), safe)
    };
    deliverable(text_result(text, false))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]
mod tests {
    use super::*;

    fn args(json: &str) -> JValue {
        js_json::parse(json).unwrap()
    }

    fn project(files: &str) -> JValue {
        args(&format!(
            r#"{{"id":"qa-proj","name":"QA","files":{files}}}"#
        ))
    }

    fn text(v: &JValue) -> (String, bool) {
        let t = match v.get("content") {
            JValue::Arr(items) => items[0].get("text").as_str().unwrap().to_string(),
            _ => panic!("no content"),
        };
        (t, matches!(v.get("isError"), JValue::Bool(true)))
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(a, b)| ((*a).to_string(), (*b).to_string()))
            .collect()
    }

    #[test]
    fn query_follows_js_string_coercion_and_trim() {
        assert_eq!(
            query_of(&args(r#"{"query":"  qa budget \n"}"#)).as_deref(),
            Some("qa budget")
        );
        assert_eq!(
            query_of(&args(r#"{"query":"\ufeffqa\u00a0"}"#)).as_deref(),
            Some("qa")
        );
        // NEL is not JS white space.
        assert_eq!(
            query_of(&args(r#"{"query":"\u0085qa"}"#)).as_deref(),
            Some("\u{85}qa")
        );
        assert_eq!(query_of(&args(r#"{"query":0}"#)).as_deref(), Some(""));
        assert_eq!(query_of(&args(r#"{"query":false}"#)).as_deref(), Some(""));
        assert_eq!(query_of(&args(r#"{"query":null}"#)).as_deref(), Some(""));
        assert_eq!(query_of(&args(r#"{}"#)).as_deref(), Some(""));
        assert_eq!(
            query_of(&args(r#"{"query":12.5}"#)).as_deref(),
            Some("12.5")
        );
        assert_eq!(
            query_of(&args(r#"{"query":1e21}"#)).as_deref(),
            Some("1e+21")
        );
        assert_eq!(
            query_of(&args(r#"{"query":true}"#)).as_deref(),
            Some("true")
        );
        assert_eq!(
            query_of(&args(r#"{"query":{"a":1}}"#)).as_deref(),
            Some("[object Object]")
        );
        assert_eq!(
            query_of(&args(r#"{"query":[" a",null,[1,[2]],{},"b "]}"#)).as_deref(),
            Some("a,,1,2,[object Object],b")
        );
        assert_eq!(query_of(&args(r#"{"query":[]}"#)).as_deref(), Some(""));
        // An own toString key: String() throws in JS (core's TypeError text), also inside an array.
        assert_eq!(query_of(&args(r#"{"query":{"toString":1}}"#)), None);
        assert_eq!(query_of(&args(r#"{"query":["a",{"toString":"x"}]}"#)), None);
        assert_eq!(
            query_of(&args(r#"{"query":{"valueOf":1}}"#)).as_deref(),
            Some("[object Object]")
        );
        // Not a plain object: mcp-internal.cjs hands the handler `{}`.
        assert_eq!(query_of(&args(r#"["qa"]"#)).as_deref(), Some(""));
        assert_eq!(query_of(&args(r#""qa""#)).as_deref(), Some(""));
    }

    #[test]
    fn begin_answers_what_core_throws_before_the_search() {
        let p = project(r#"[{"name":"QA-notes.md","content":"x"}]"#);
        let (t, e) = match begin(None, &args(r#"{"query":"qa"}"#)) {
            Step::Answer(v) => text(&v),
            other => panic!("{other:?}"),
        };
        assert_eq!(
            t,
            "ERROR: this chat is not in a project, so there are no project files"
        );
        assert!(e);
        // The project is checked first: no project and no query is still the project error.
        assert!(matches!(begin(None, &args("{}")), Step::Answer(_)));
        for empty in [r#"{}"#, r#"{"query":"   "}"#, r#"{"query":0}"#, r#"[]"#] {
            match begin(Some(&p), &args(empty)) {
                Step::Answer(v) => assert_eq!(text(&v), (NO_QUERY.to_string(), true)),
                other => panic!("{empty}: {other:?}"),
            }
        }
        assert_eq!(
            begin(Some(&p), &args(r#"{"query":" qa "}"#)),
            Step::Search { query: "qa".into() }
        );
        // A reserved character in the arguments, a files value the filter throws on: core's.
        assert_eq!(begin(Some(&p), &args(r#"{"query":"􏠀"}"#)), Step::Core);
        assert_eq!(
            begin(
                Some(&project(r#""QA-notes.md""#)),
                &args(r#"{"query":"qa"}"#)
            ),
            Step::Core
        );
        assert_eq!(
            begin(Some(&project(r#"{"a":1}"#)), &args(r#"{"query":"qa"}"#)),
            Step::Core
        );
        assert_eq!(
            begin(Some(&project(r#"[null]"#)), &args(r#"{"query":"qa"}"#)),
            Step::Core
        );
        assert_eq!(
            begin(Some(&p), &args(r#"{"query":{"toString":1}}"#)),
            Step::Core
        );
        // Falsy files: `[]`, so the search runs and finds nothing usable.
        for files in ["null", "0", "\"\"", "false", "[]"] {
            assert_eq!(
                begin(Some(&project(files)), &args(r#"{"query":"qa"}"#)),
                Step::Search { query: "qa".into() },
                "{files}"
            );
        }
    }

    #[test]
    fn finish_keeps_hits_of_present_files_in_search_order() {
        let p = project(
            r#"[{"name":"QA-a.md"},{"name":"QA-b.md"},{"name":7},"QA-c.md",{"title":"QA-d.md"}]"#,
        );
        let hits = pairs(&[
            ("QA-b.md", "second file"),
            ("QA-gone.md", "a stale row"),
            ("QA-a.md", "first file"),
            ("7", "numeric name never matches"),
            ("QA-c.md", "a string file has no name"),
            ("QA-d.md", "no name key"),
            ("QA-b.md", "again"),
        ]);
        let (t, e) = text(&finish(&p, "qa", &hits).unwrap());
        assert_eq!(
            t,
            "[from QA-b.md] second file\n\n[from QA-a.md] first file\n\n[from QA-b.md] again"
        );
        assert!(!e);
        let (t, e) = text(&finish(&p, "qa \"x\"", &pairs(&[("QA-gone.md", "x")])).unwrap());
        assert_eq!(t, "Nothing in this project matched \"qa \"x\"\".");
        assert!(!e);
        let (t, _) = text(&finish(&project("null"), "qa", &pairs(&[("QA-a.md", "x")])).unwrap());
        assert_eq!(t, "Nothing in this project matched \"qa\".");
        assert_eq!(finish(&project("[null]"), "qa", &[]), None);
    }

    #[test]
    fn finish_clips_in_utf16_units_and_leaves_a_cut_surrogate_to_core() {
        let p = project(r#"[{"name":"QA.md"}]"#);
        // "[from QA.md] " is 13 units; 7 987 more fill the cap exactly.
        let exact = "a".repeat(8000 - 13);
        let (t, _) = text(&finish(&p, "qa", &pairs(&[("QA.md", &exact)])).unwrap());
        assert_eq!(t.encode_utf16().count(), 8000);
        assert!(!t.ends_with("[truncated]"));
        let over = "a".repeat(8000);
        let (t, _) = text(&finish(&p, "qa", &pairs(&[("QA.md", &over)])).unwrap());
        assert!(t.ends_with("\n…[truncated]"));
        assert_eq!(
            t.encode_utf16().count(),
            8000 + "\n…[truncated]".encode_utf16().count()
        );
        // An astral character counted as two units, cut whole when it ends before the cap.
        let astral = format!("{}{}", "a".repeat(8000 - 13 - 2), "\u{1F600}");
        let (t, _) = text(&finish(&p, "qa", &pairs(&[("QA.md", &astral)])).unwrap());
        assert!(t.ends_with('\u{1F600}'));
        // The cap through the middle of one: JS leaves a lone surrogate, which core's server sends
        // and the front's client refuses: core's.
        let cut = format!("{}{}b", "a".repeat(8000 - 13 - 1), "\u{1F600}");
        assert_eq!(
            finish_with(&p, "qa", &pairs(&[("QA.md", &cut)]), false),
            None
        );
    }

    // Core mcp-internal-clip-2853-2854.test.cjs, the same cases.
    #[test]
    fn the_safe_clip_keeps_pairs_whole_and_clips_the_no_match_answer() {
        const MARK: &str = "\n…[truncated]";
        let p = project(r#"[{"name":"QA.md"}]"#);
        let cut = format!("{}{}b", "a".repeat(8000 - 13 - 1), "\u{1F600}");
        let (t, e) = text(&finish_with(&p, "qa", &pairs(&[("QA.md", &cut)]), true).unwrap());
        assert_eq!(
            t,
            format!("[from QA.md] {}{MARK}", "a".repeat(8000 - 13 - 1))
        );
        assert!(!e);
        // A pair ending exactly at the cap stays whole; an exact fit is not marked.
        let whole = format!("{}{}", "a".repeat(8000 - 13 - 2), "\u{1F600}");
        let (t, _) = text(&finish_with(&p, "qa", &pairs(&[("QA.md", &whole)]), true).unwrap());
        assert_eq!(t, format!("[from QA.md] {whole}"));
        let over = format!("{whole}c");
        let (t, _) = text(&finish_with(&p, "qa", &pairs(&[("QA.md", &over)]), true).unwrap());
        assert_eq!(t, format!("[from QA.md] {whole}{MARK}"));
        // The no-match answer: short ones as before, long ones clipped (#2853 item 1).
        let (t, _) = text(&finish_with(&p, "qa \"x\"", &[], true).unwrap());
        assert_eq!(t, "Nothing in this project matched \"qa \"x\"\".");
        let long = "q".repeat(9000);
        let full = format!("Nothing in this project matched \"{long}\".");
        let (t, _) = text(&finish_with(&p, &long, &[], true).unwrap());
        assert_eq!(t, format!("{}{MARK}", &full[..8000]));
        // Off: today's unclipped echo.
        let (t, _) = text(&finish_with(&p, &long, &[], false).unwrap());
        assert_eq!(t, full);
        // A query whose clip would halve a pair: the safe cut ends before it.
        let astral = format!("{}{}", "q".repeat(8000 - 33 - 1), "\u{1F600}");
        let (t, _) = text(&finish_with(&p, &astral, &[], true).unwrap());
        assert_eq!(
            t,
            format!(
                "Nothing in this project matched \"{}{MARK}",
                "q".repeat(8000 - 33 - 1)
            )
        );
        // A lone surrogate already in a hit (not made by the cut) stays core's with the switch on.
        let lone = format!("x{}", js_json::wtf16::lone_char(0xD83D).unwrap());
        assert_eq!(
            finish_with(&p, "qa", &pairs(&[("QA.md", &lone)]), true),
            None
        );
    }

    #[test]
    fn the_clip_switch_is_exactly_one() {
        use crate::file_read::clip_safe_from;
        assert!(clip_safe_from(Some("1")));
        for off in [
            None,
            Some(""),
            Some("0"),
            Some("true"),
            Some("on"),
            Some(" 1"),
            Some("1 "),
        ] {
            assert!(!clip_safe_from(off), "{off:?}");
        }
    }
}
