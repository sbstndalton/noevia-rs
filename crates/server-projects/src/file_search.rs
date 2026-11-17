//! sbstndalton/noevia#2953: the account's project files whose TEXT holds a query, for the sidebar
//! search (the workspace list names a source without its text, so the client can only match names).
//!
//! Read-only and bounded. Only text this server already holds is read: a source's inline `content`
//! in projects.json, or its extracted text in `users/<id>/project-sources/<project>/<textRef>.txt`
//! (the file [`crate::sources::text`] reads, opened the same way). A source without either (an
//! image, a file still waiting for extraction, one whose text file is gone) is skipped; nothing is
//! fetched from connected storage and no extraction is started. The internal projects (Diary extras,
//! a chat's attachments, a specialist's) are not searched, as the workspace list does not show them,
//! and neither are archived projects.
//!
//! The query follows the chat search (`workspace::search`): trimmed, at most 200 UTF-16 units (400
//! beyond that), fewer than two answers nothing, and the match is a plain substring under
//! `String.prototype.toLowerCase` (never a pattern).
use crate::{free_chats, sources, store, workspace, Ctx, Reply};
use js_json::{wtf16, JValue};
use std::io::Read;
use std::time::{Duration, Instant};

/// The longest query, in UTF-16 units (the chat search's rule).
pub const MAX_QUERY: usize = 200;
/// Characters of an excerpt before the match and from its start on.
const BEFORE: usize = 40;
const AFTER: usize = 120;

/// What ends a scan early; each one sets `truncated`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Files in the answer.
    pub results: usize,
    /// Files whose text is read.
    pub files: usize,
    /// Bytes read of one file's text (its start; the rest is not searched).
    pub file_bytes: usize,
    /// Bytes read in all.
    pub total_bytes: usize,
    /// Checked before each file, so one file's scan may run past it.
    pub time: Duration,
}

impl Limits {
    pub const DEFAULT: Limits = Limits {
        results: 20,
        files: 2000,
        file_bytes: 4 * 1024 * 1024,
        total_bytes: 48 * 1024 * 1024,
        time: Duration::from_secs(2),
    };
}

/// GET /api/workspace/search?q= under [`Limits::DEFAULT`].
pub fn search(ctx: Ctx<'_>, query: &str) -> Reply {
    search_within(ctx, query, &Limits::DEFAULT)
}

fn answer(files: Vec<JValue>, truncated: bool) -> Reply {
    match wtf16::stringify(&JValue::obj([
        ("files", JValue::Arr(files)),
        ("truncated", JValue::Bool(truncated)),
    ])) {
        Some(text) => Reply::json(200, text),
        None => Reply::internal(),
    }
}

/// `{ "files": [{ "projectId", "name", "excerpt" }], "truncated" }`: in the projects' and their files'
/// stored order, one entry per file (its first match).
pub fn search_within(ctx: Ctx<'_>, query: &str, limits: &Limits) -> Reply {
    let query = crate::js::trim(query);
    let len = wtf16::len(query);
    if len > MAX_QUERY {
        return Reply::error(400, "Search for at most 200 characters.");
    }
    if len < 2 {
        return answer(Vec::new(), false);
    }
    let needle = prompt_framing::js::to_lower(&workspace::units(query));
    if needle.is_empty() {
        return answer(Vec::new(), false);
    }
    let started = Instant::now();
    let dir = match store::user_dir(ctx.data_dir, ctx.user_id) {
        Ok(v) => v,
        Err(_) => return Reply::internal(),
    };
    let projects = match free_chats::workspace_projects(&dir) {
        Ok(v) => v,
        Err(reply) => return reply,
    };
    let mut found = Vec::new();
    let mut truncated = false;
    let (mut read, mut scanned) = (0usize, 0usize);
    'projects: for project in &projects {
        let Some(id) = project.get("id").as_str() else {
            continue;
        };
        if store::internal_project_id(id) || project.get("archived").truthy() {
            continue;
        }
        let JValue::Arr(files) = project.get("files") else {
            continue;
        };
        for file in files {
            let Some(name) = file.get("name").as_str().filter(|n| !n.is_empty()) else {
                continue;
            };
            let Some(stored) = Stored::of(file) else {
                continue;
            };
            if read >= limits.files
                || scanned >= limits.total_bytes
                || started.elapsed() >= limits.time
            {
                truncated = true;
                break 'projects;
            }
            read += 1;
            let budget = limits
                .file_bytes
                .min(limits.total_bytes.saturating_sub(scanned));
            let Some((text, cut)) = stored.prefix(&dir, id, budget) else {
                continue;
            };
            scanned = scanned.saturating_add(text.len());
            truncated |= cut;
            let Some(at) = find(&text, &needle) else {
                continue;
            };
            found.push(JValue::obj([
                ("projectId", JValue::from(id)),
                ("name", JValue::from(name)),
                ("excerpt", JValue::from(excerpt(&text, at))),
            ]));
            if found.len() >= limits.results {
                truncated = true;
                break 'projects;
            }
        }
    }
    answer(found, truncated)
}

/// Where a source's text is, as [`crate::sources::text`] decides it: an own `content` first, else a
/// well-formed `textRef`.
enum Stored<'a> {
    Inline(&'a str),
    File(&'a str),
}

impl<'a> Stored<'a> {
    fn of(file: &'a JValue) -> Option<Self> {
        if let JValue::Obj(items) = file {
            if let Some((_, content)) = items.iter().find(|(k, _)| k == "content") {
                return content.as_str().map(Stored::Inline);
            }
        }
        file.get("textRef")
            .as_str()
            .filter(|r| {
                r.len() == 64
                    && r.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
            .map(Stored::File)
    }

    /// At most `budget` bytes from the start of the text, and whether more was left out. `None` for a
    /// text file that cannot be opened or read (the source is skipped).
    fn prefix(
        &self,
        dir: &std::path::Path,
        project: &str,
        budget: usize,
    ) -> Option<(String, bool)> {
        match self {
            Stored::Inline(content) => {
                if content.len() <= budget {
                    return Some(((*content).to_owned(), false));
                }
                let mut end = budget;
                while end > 0 && !content.is_char_boundary(end) {
                    end -= 1;
                }
                Some((content.get(..end).unwrap_or_default().to_owned(), true))
            }
            Stored::File(reference) => {
                let file = sources::open_text(dir, project, reference).ok()?;
                if !file.metadata().ok()?.is_file() {
                    return None;
                }
                let mut bytes = Vec::new();
                let most = u64::try_from(budget).unwrap_or(u64::MAX).saturating_add(1);
                file.take(most).read_to_end(&mut bytes).ok()?;
                let cut = bytes.len() > budget;
                if cut {
                    bytes.truncate(budget);
                    // A character split by the cut is dropped, not shown as a replacement mark.
                    let tail = bytes.iter().rev().take(4).position(|b| b & 0xC0 != 0x80);
                    if let Some(back) = tail {
                        let lead = bytes.len() - back - 1;
                        let whole = match bytes.get(lead) {
                            Some(b) if *b >= 0xF0 => 4,
                            Some(b) if *b >= 0xE0 => 3,
                            Some(b) if *b >= 0xC0 => 2,
                            _ => 1,
                        };
                        if back + 1 < whole {
                            bytes.truncate(lead);
                        }
                    }
                }
                Some((String::from_utf8_lossy(&bytes).into_owned(), cut))
            }
        }
    }
}

/// The byte offset in `text` of the first place its lower-cased form holds `needle` (already
/// lower-cased UTF-16 units, not empty).
fn find(text: &str, needle: &[u16]) -> Option<usize> {
    if text.is_ascii() {
        // Lower-casing ASCII gives ASCII, one unit per byte: no copy of the text is needed.
        let ascii: Vec<u8> = needle
            .iter()
            .map(|&u| u8::try_from(u).ok().filter(u8::is_ascii))
            .collect::<Option<_>>()?;
        return text
            .as_bytes()
            .windows(ascii.len())
            .position(|w| w.eq_ignore_ascii_case(&ascii));
    }
    let lowered = prompt_framing::js::to_lower(&workspace::units(text));
    let at = lowered.windows(needle.len()).position(|w| w == needle)?;
    // Lower-casing can change a character's length in units, so the offset is found by walking the
    // text again: the character whose lower-cased units cover unit `at`.
    let mut passed = 0usize;
    for (offset, c) in text.char_indices() {
        let width = if c.is_ascii() {
            1
        } else {
            prompt_framing::js::to_lower(&workspace::units(c.encode_utf8(&mut [0; 4]))).len()
        };
        if passed + width > at {
            return Some(offset);
        }
        passed += width;
    }
    Some(text.len())
}

/// Characters that take no room or change the direction of a line: left out of an excerpt.
fn hidden(c: char) -> bool {
    wtf16::lone_unit(c).is_some()
        || matches!(
            c,
            '\u{00AD}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{FEFF}'
                | '\u{FFF9}'..='\u{FFFB}'
        )
}

/// One line of plain text around byte offset `at`: up to [`BEFORE`] characters before it and
/// [`AFTER`] from it on, every run of white space and control characters as one space, with `…` where
/// the text goes on.
fn excerpt(text: &str, at: usize) -> String {
    let mut at = at.min(text.len());
    while at > 0 && !text.is_char_boundary(at) {
        at -= 1;
    }
    let (head, tail) = text.split_at_checked(at).unwrap_or((text, ""));
    let start = head
        .char_indices()
        .rev()
        .nth(BEFORE - 1)
        .map_or(0, |(i, _)| i);
    let end = tail
        .char_indices()
        .nth(AFTER)
        .map_or(tail.len(), |(i, _)| i);
    let shown = head
        .get(start..)
        .unwrap_or_default()
        .chars()
        .chain(tail.get(..end).unwrap_or_default().chars());
    let mut body = String::new();
    let mut gap = false;
    for c in shown {
        if hidden(c) {
            continue;
        }
        if c.is_whitespace() || c.is_control() {
            gap = true;
            continue;
        }
        if gap && !body.is_empty() {
            body.push(' ');
        }
        gap = false;
        body.push(c);
    }
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.push_str(&body);
    if end < tail.len() {
        out.push('…');
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]
mod tests {
    use super::*;

    const QA_A: &str = "aaaaaaaa-1111-4aaa-8aaa-aaaaaaaaaaaa";
    const QA_B: &str = "bbbbbbbb-2222-4bbb-8bbb-bbbbbbbbbbbb";

    fn ctx<'a>(root: &'a std::path::Path, user: &'a str) -> Ctx<'a> {
        Ctx {
            data_dir: root,
            user_id: user,
            switch: server_store::RustProjects::owned(),
            now_ms: 1,
        }
    }

    fn seed(root: &std::path::Path, user: &str, projects: &str) -> std::path::PathBuf {
        let dir = root.join("users").join(user);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("projects.json"), projects).unwrap();
        dir
    }

    fn stored_text(dir: &std::path::Path, project: &str, reference: &str, text: &[u8]) {
        let at = dir.join("project-sources").join(project);
        std::fs::create_dir_all(&at).unwrap();
        std::fs::write(at.join(format!("{reference}.txt")), text).unwrap();
    }

    fn body(reply: Reply) -> serde_json::Value {
        assert_eq!(reply.status, 200);
        let crate::Body::Json(text) = reply.body else {
            panic!("not JSON")
        };
        serde_json::from_str(&text).unwrap()
    }

    fn names(value: &serde_json::Value) -> Vec<String> {
        value["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| {
                format!(
                    "{}/{}",
                    f["projectId"].as_str().unwrap(),
                    f["name"].as_str().unwrap()
                )
            })
            .collect()
    }

    #[test]
    fn finds_inline_and_stored_text_and_only_the_callers() {
        let root = tempfile::tempdir().unwrap();
        let (ra, rb) = ("a".repeat(64), "b".repeat(64));
        let a = seed(
            root.path(),
            QA_A,
            &format!(
                r#"{{"projects":[
                {{"id":"qa-one","name":"QA one","files":[
                  {{"name":"qa-inline.md","content":"Synthetic QA note about the Heliotrope plan."}},
                  {{"name":"qa-stored.pdf","textRef":"{ra}","chars":40}},
                  {{"name":"qa-no-text.png"}},
                  {{"name":"qa-missing.pdf","textRef":"{rb}"}},
                  {{"name":"qa-bad-ref.pdf","textRef":"../../secret"}},
                  null, 7]}},
                {{"id":"qa-archived","archived":true,"files":[{{"name":"qa-old.md","content":"heliotrope"}}]}},
                {{"id":"cowork-diary-extras","files":[{{"name":"qa-diary.md","content":"heliotrope"}}]}},
                {{"id":"cowork-chat-context-qa1","files":[{{"name":"qa-att.md","content":"heliotrope"}}]}},
                {{"id":"qa-odd","files":"heliotrope"}}]}}"#
            ),
        );
        stored_text(
            &a,
            "qa-one",
            &ra,
            b"Page 1\n\nThe HELIOTROPE budget (synthetic).",
        );
        // Account B has a file of its own with the same word, and a pointer at A's text file name.
        let b = seed(
            root.path(),
            QA_B,
            &format!(
                r#"{{"projects":[{{"id":"qa-one","files":[{{"name":"qa-b.md","content":"B's own heliotrope line"}},{{"name":"qa-b-ref.pdf","textRef":"{ra}"}}]}}]}}"#
            ),
        );
        let got = body(search(ctx(root.path(), QA_A), "  heliotrope "));
        assert_eq!(names(&got), ["qa-one/qa-inline.md", "qa-one/qa-stored.pdf"]);
        assert_eq!(got["truncated"], false);
        assert_eq!(
            got["files"][0]["excerpt"],
            "Synthetic QA note about the Heliotrope plan."
        );
        assert_eq!(
            got["files"][1]["excerpt"],
            "Page 1 The HELIOTROPE budget (synthetic)."
        );
        // B sees its own file only: A's text is never read for B (B's pointer names a file B's
        // directory does not hold).
        let got = body(search(ctx(root.path(), QA_B), "heliotrope"));
        assert_eq!(names(&got), ["qa-one/qa-b.md"]);
        assert!(!got.to_string().contains("budget"));
        // A symlink in B's directory to A's text is refused, as the source read refuses it.
        let link = b.join("project-sources").join("qa-one");
        std::fs::create_dir_all(&link).unwrap();
        std::os::unix::fs::symlink(
            a.join("project-sources")
                .join("qa-one")
                .join(format!("{ra}.txt")),
            link.join(format!("{ra}.txt")),
        )
        .unwrap();
        let got = body(search(ctx(root.path(), QA_B), "heliotrope"));
        assert_eq!(names(&got), ["qa-one/qa-b.md"]);
        // No account directory: nothing, not an error.
        let got = body(search(
            ctx(root.path(), "cccccccc-3333-4ccc-8ccc-cccccccccccc"),
            "heliotrope",
        ));
        assert_eq!(names(&got), Vec::<String>::new());
    }

    #[test]
    fn the_query_rule_is_the_chat_searchs() {
        let root = tempfile::tempdir().unwrap();
        seed(
            root.path(),
            QA_A,
            r#"{"projects":[{"id":"qa-one","files":[{"name":"qa.md","content":"a.b( STRASSE İstanbul x"}]}]}"#,
        );
        let c = ctx(root.path(), QA_A);
        // Shorter than two units: nothing, and no scan.
        for q in ["", " ", "x", " x "] {
            assert_eq!(
                search(c, q),
                Reply::json(200, r#"{"files":[],"truncated":false}"#.into()),
                "{q:?}"
            );
        }
        // Exactly 200 units is searched; 201 is refused with the chat search's words.
        assert_eq!(search(c, &"q".repeat(200)).status, 200);
        assert_eq!(
            search(c, &"q".repeat(201)),
            Reply::error(400, "Search for at most 200 characters.")
        );
        // An astral character is two units.
        assert_eq!(search(c, &"😀".repeat(100)).status, 200);
        assert_eq!(search(c, &"😀".repeat(101)).status, 400);
        // The query is text, never a pattern.
        assert_eq!(names(&body(search(c, "a.b("))), ["qa-one/qa.md"]);
        assert_eq!(names(&body(search(c, "a.*"))), Vec::<String>::new());
        assert_eq!(names(&body(search(c, "strasse"))), ["qa-one/qa.md"]);
        // toLowerCase, not case folding: U+0130 lower-cases to `i` and a combining dot.
        assert_eq!(names(&body(search(c, "i\u{307}stanbul"))), ["qa-one/qa.md"]);
        let got = body(search(c, "İSTANBUL"));
        assert_eq!(got["files"][0]["excerpt"], "a.b( STRASSE İstanbul x");
    }

    #[test]
    fn an_excerpt_is_one_plain_line_around_the_first_match() {
        let root = tempfile::tempdir().unwrap();
        let long = format!(
            "{}\u{0}\u{1b}[31mqa\tNEEDLE\r\n\u{202e}after\u{feff} \u{7f}{}",
            "é".repeat(100),
            "z".repeat(300)
        );
        let projects = serde_json::json!({"projects":[{"id":"qa-one","files":[
            {"name":"qa-long.md","content":long},
            {"name":"qa-end.md","content":"tail needle"},
        ]}]});
        seed(root.path(), QA_A, &projects.to_string());
        let got = body(search(ctx(root.path(), QA_A), "needle"));
        let first = got["files"][0]["excerpt"].as_str().unwrap();
        assert!(first.starts_with('…') && first.ends_with('…'), "{first}");
        assert!(first.contains("[31mqa NEEDLE after z"), "{first}");
        assert!(first.chars().count() <= BEFORE + AFTER + 2, "{first}");
        for f in got["files"].as_array().unwrap() {
            let e = f["excerpt"].as_str().unwrap();
            assert!(
                !e.chars()
                    .any(|c| c.is_control() || hidden(c) || (c.is_whitespace() && c != ' ')),
                "{e:?}"
            );
            assert!(!e.contains("  "), "{e:?}");
        }
        assert_eq!(got["files"][1]["excerpt"], "tail needle");
    }

    #[test]
    fn every_cap_ends_the_scan_and_says_so() {
        let root = tempfile::tempdir().unwrap();
        let reference = "c".repeat(64);
        let files: Vec<serde_json::Value> = (0..30)
            .map(|i| serde_json::json!({"name":format!("qa-{i:02}.md"),"content":format!("{} qa-marker", "x".repeat(90))}))
            .chain([serde_json::json!({"name":"qa-big.txt","textRef":reference})])
            .collect();
        let dir = seed(
            root.path(),
            QA_A,
            &serde_json::json!({"projects":[{"id":"qa-one","files":files}]}).to_string(),
        );
        // About 3000 bytes, the marker only at the very end; a two-byte character straddles byte 1000.
        let mut big = "y".repeat(999);
        big.push('é');
        big.push_str(&"y".repeat(1989));
        big.push_str("qa-marker");
        stored_text(&dir, "qa-one", &reference, big.as_bytes());
        let c = ctx(root.path(), QA_A);
        let all = Limits {
            results: 100,
            ..Limits::DEFAULT
        };
        let got = body(search_within(c, "qa-marker", &all));
        assert_eq!(got["files"].as_array().unwrap().len(), 31);
        assert_eq!(got["truncated"], false);
        // The default answer holds 20 files.
        let got = body(search(c, "qa-marker"));
        assert_eq!(got["files"].as_array().unwrap().len(), 20);
        assert_eq!(got["files"][19]["name"], "qa-19.md");
        assert_eq!(got["truncated"], true);
        // Files read.
        let got = body(search_within(c, "qa-marker", &Limits { files: 5, ..all }));
        assert_eq!(got["files"].as_array().unwrap().len(), 5);
        assert_eq!(got["truncated"], true);
        // Bytes in all: each inline text is 100 bytes, so 250 bytes reads two whole and half of a third.
        let got = body(search_within(
            c,
            "qa-marker",
            &Limits {
                total_bytes: 250,
                ..all
            },
        ));
        assert_eq!(got["files"].as_array().unwrap().len(), 2);
        assert_eq!(got["truncated"], true);
        // Bytes of one file: the big file's marker lies past the first 1000 bytes (and the cut
        // falls inside a character, which must not break the read).
        let got = body(search_within(
            c,
            "qa-marker",
            &Limits {
                file_bytes: 1000,
                ..all
            },
        ));
        assert_eq!(got["files"].as_array().unwrap().len(), 30);
        assert_eq!(got["truncated"], true);
        // Time.
        let got = body(search_within(
            c,
            "qa-marker",
            &Limits {
                time: Duration::ZERO,
                ..all
            },
        ));
        assert_eq!(got["files"].as_array().unwrap().len(), 0);
        assert_eq!(got["truncated"], true);
        // Nothing to read is not a truncated answer, whatever the caps.
        let empty = tempfile::tempdir().unwrap();
        seed(empty.path(), QA_A, r#"{"projects":[]}"#);
        let got = body(search_within(
            ctx(empty.path(), QA_A),
            "qa-marker",
            &Limits {
                time: Duration::ZERO,
                ..all
            },
        ));
        assert_eq!(got["truncated"], false);
    }

    #[test]
    fn a_cut_inside_a_character_drops_it() {
        let root = tempfile::tempdir().unwrap();
        let reference = "d".repeat(64);
        let dir = seed(
            root.path(),
            QA_A,
            &format!(
                r#"{{"projects":[{{"id":"qa-one","files":[{{"name":"qa.txt","textRef":"{reference}"}}]}}]}}"#
            ),
        );
        stored_text(&dir, "qa-one", &reference, "qa-word €😀".as_bytes());
        let file = JValue::obj([("textRef", JValue::from(reference.as_str()))]);
        let stored = Stored::of(&file).unwrap();
        // "qa-word " is 8 bytes, the euro sign 3, the emoji 4.
        for (budget, want, cut) in [
            (8, "qa-word ", true),
            (9, "qa-word ", true),
            (10, "qa-word ", true),
            (11, "qa-word €", true),
            (14, "qa-word €", true),
            (15, "qa-word €😀", false),
            (99, "qa-word €😀", false),
        ] {
            assert_eq!(
                stored.prefix(&dir, "qa-one", budget),
                Some((want.to_owned(), cut)),
                "{budget}"
            );
        }
        let inline = Stored::Inline("qa-word €😀");
        assert_eq!(
            inline.prefix(&dir, "qa-one", 10),
            Some(("qa-word ".to_owned(), true))
        );
        assert_eq!(
            inline.prefix(&dir, "qa-one", 15),
            Some(("qa-word €😀".to_owned(), false))
        );
    }
}
