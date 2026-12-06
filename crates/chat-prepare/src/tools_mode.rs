//! noevia-core's `server/tools-mode.cjs` parts a turn's tool list reads (slice P6a):
//! `toolsModeOf`, what Automatic adds for one message (#1550: `wantsWeb`, `automaticBoxesFor`,
//! `automaticEligible`, `automaticAdditions`), what a follow-up carries (#1692:
//! `carriedPublicBoxes`), `orderWithAdditions`, and the private/public rules (#1646/#1592:
//! `isPrivateDataBox`, `isPublicToolName`, `PRIVATE_CORE_TOOLS`). `toolCapableRoute` (the move to
//! a tool-capable role) and `createAutomaticToolsReady` (the account's Nextcloud check, a seam
//! here) are later slices.
//!
//! The patterns are non-Unicode `/i` JS regexes, written here as the JS source they are and
//! translated by [`js_regex`]: ASCII-only case folding (the message is lower-cased in ASCII and
//! the patterns are lower case, so `ſ`, the Kelvin sign and a dotless `ı` never fold to ASCII),
//! ASCII `\b`, `\w` and `\d`, and JS `\s` (U+FEFF is space, U+0085 is not). A lone surrogate
//! (held as a private-use character in `wtf16` text) is neither a word character nor space, in
//! both. One construct the `regex` crate lacks is dropped where it cannot change a match: see
//! `EXPLICIT_WEB`.

use std::sync::OnceLock;

use js_json::{wtf16, JValue};
use regex::Regex;

use crate::history::Entry;
use crate::js;
use crate::toolboxes::Toolbox;

/// `MAX_ADDED`: boxes Automatic adds to one turn at most.
pub const MAX_ADDED: usize = 3;
/// `PUBLIC_BOXES`: boxes holding no user data; Automatic may add them for any provider.
pub const PUBLIC_BOXES: [&str; 2] = [WEB_SEARCH_BOX, "offline-wikipedia"];
/// The web search box: its tools send the user's words off this box, so Automatic adds or carries
/// it only on a turn whose composer Web chip is ON (noevia-rs#912).
pub const WEB_SEARCH_BOX: &str = "web-search";
/// Every box whose tools reach the public web (search and crawl): a turn whose composer Web chip is
/// OFF is offered none of them, whatever the project's or home's saved list says (noevia-rs#924).
/// Search-engine MCP connectors are explicit installs and are not covered by the chip.
pub const WEB_EGRESS_BOXES: [&str; 2] = [WEB_SEARCH_BOX, "web-crawl"];
/// noevia-rs#972 (privacy): whether tool `name`, offered by any box, reaches the public web by the
/// maintained list in `web_egress_tools.json` (data, not code). The name is matched lower-cased with
/// every character but `a-z0-9` dropped, against whole `names` and against `parts` anywhere in it, so a
/// change of case or separator does not escape it. Only the tool's own name is read: never its server's,
/// box's or the model's.
pub fn is_web_egress_tool(name: &str) -> bool {
    static LIST: OnceLock<(Vec<String>, Vec<String>)> = OnceLock::new();
    let (names, parts) = LIST.get_or_init(|| {
        let list = js_json::parse(include_str!("web_egress_tools.json")).unwrap_or(JValue::Null);
        let words = |key: &str| match list.get(key) {
            JValue::Arr(items) => items
                .iter()
                .filter_map(JValue::as_str)
                .map(squash)
                .filter(|w| !w.is_empty())
                .collect(),
            _ => Vec::new(),
        };
        (words("names"), words("parts"))
    });
    let name = squash(name);
    names.contains(&name) || parts.iter().any(|p| name.contains(p.as_str()))
}

/// `name` lower-cased with every character but `a-z0-9` dropped.
fn squash(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}
/// `CLOUD_SAFE_BOXES`, `PRIVATE_CORE_TOOLS`, `HEALTH_PUBLIC_BOXES` and `isPrivateDataBox`: one copy, in
/// chat-egress (the executor's egress gate classifies the runtime catalogue with them, #887 R1).
pub use chat_egress::{
    is_private_data_box, CLOUD_SAFE_BOXES, HEALTH_PUBLIC_BOXES, PRIVATE_CORE_TOOLS,
};
/// `CARRY_USER_TURNS`.
pub const CARRY_USER_TURNS: usize = 3;

/// JS `\s` (WhiteSpace and LineTerminator), as the body of a class.
const SPACE: &str = r"\t\n\x0b\x0c\r \u{00a0}\u{1680}\u{2000}-\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}";
/// Non-Unicode JS `\w`, as the body of a class.
const WORD: &str = "0-9A-Za-z_";

/// A non-Unicode JS regex source in the `regex` crate's syntax: `\s`, `\w`, `\d` spelt out (in a
/// class or as one), `\b` as the ASCII word boundary, `\/` as `/`. `None` for anything else this
/// translation does not know to be the same (another letter escape, a lookaround, a backreference).
pub fn js_regex(src: &str) -> Option<String> {
    let mut out = String::new();
    let mut class = false;
    let mut it = src.chars();
    while let Some(c) = it.next() {
        match c {
            '\\' => {
                let e = it.next()?;
                let set = match e {
                    's' => Some(SPACE),
                    'w' => Some(WORD),
                    'd' => Some("0-9"),
                    _ => None,
                };
                match (e, set) {
                    (_, Some(set)) if class => out.push_str(set),
                    (_, Some(set)) => out.push_str(&format!("[{set}]")),
                    ('b', _) if !class => out.push_str(r"(?-u:\b)"),
                    ('/', _) => out.push('/'),
                    (e, _) if e.is_ascii_punctuation() => {
                        out.push('\\');
                        out.push(e);
                    }
                    _ => return None,
                }
            }
            '[' if class => return None, // a set operation in the regex crate
            '[' => {
                class = true;
                out.push(c);
            }
            ']' if class => {
                class = false;
                out.push(c);
            }
            '(' if !class && it.as_str().starts_with('?') && !it.as_str().starts_with("?:") => {
                return None;
            }
            '&' | '~' if class => return None,
            _ => out.push(c),
        }
    }
    Some(out)
}

/// `URL_RE`.
const URL: &str = r#"\bhttps?:\/\/[^\s<>"')\]]+"#;
/// `EXPLICIT_WEB_RE` without its one lookahead, `google(?!\s+(?:drive|docs?|sheets?|slides|calendar
/// |photos|keep|mail))\s+(?:it|this|that|for)\b`: where `\s+(?:it|this|that|for)` follows, the first
/// character after the spaces is `i`, `t` or `f`, and none of the lookahead's words starts with one
/// of those, so the lookahead always holds there and dropping it changes no match.
const EXPLICIT_WEB: &str = r"\b(?:search(?:\s+(?:the|on\s+the))?\s+(?:web|internet|online)|web\s*search|(?:on|from)\s+the\s+(?:web|internet)|(?:search|look(?:\s+it)?\s*up|find\s+it)\s+online|google\s+(?:it|this|that|for)\b|browse\s+(?:the\s+)?(?:web|internet))\b";
/// `WEB_RE`'s parts, joined with `|`.
const WEB: [&str; 7] = [
    r"\b(?:latest|newest)\b",
    r"\b(?:most\s+)?recent(?:ly)?\s+(?:news|releases?|versions?|updates?|events|changes)\b",
    r"\bcurrent(?:ly)?\s+(?:stable\s+)?(?:versions?|releases?|prices?|rates?|exchange\s+rates?|news|events|weather|status|president|prime\s+minister|ceo|champions?|lts)\b",
    r"\b(?:today|tonight|this\s+(?:week|month|year))'?s\s+(?:top\s+)?(?:news|headlines|weather|forecast|prices?|rates?|exchange\s+rates?|scores?|results|releases?)\b",
    r"\b(?:news|headlines|weather|forecast|exchange\s+rates?|stock\s+prices?|price\s+of)\b",
    r"\b(?:cite\s+(?:your\s+|the\s+)?sources?|with\s+sources?|source\s+urls?)\b",
    r"\blook\s*up\b",
];
const NEXTCLOUD: &str = r"\bnext\s?cloud\b";
/// `NEXTCLOUD_APPS`: the box and the words that name its app.
const NEXTCLOUD_APPS: [(&str, &str); 5] = [
    ("nextcloud-notes", "notes?"),
    (
        "nextcloud-calendar",
        "calendars?|appointments?|meetings?|events?|agenda|schedule",
    ),
    ("nextcloud-tasks", "tasks?|to-?dos?|reminders?"),
    ("nextcloud-contacts", r"contacts?|address\s*books?"),
    ("nextcloud-mail", "e-?mails?|mail|inbox"),
];
const FILES_WORDS: &str = r"files?|folders?|director(?:y|ies)|documents?|docs";
const WIKIPEDIA: &str = r"\bwikipedia\b";
/// noevia-rs#920: also writing the user did at a time ("what did I write yesterday?", "what I wrote last week"),
/// which only a Diary holds.
const DIARY: &str = r"\b(?:in\s+my\s+diary|my\s+(?:diary|dairy|journal)|diary|journal|yesterday\s+i|last\s+(?:week|month)\s+i|(?:did\s+i\s+write|what\s+i\s+wrote)\s+(?:yesterday|today|this\s+morning|last\s+(?:night|week|month)|most\s+recently|recently|on\s+\w+day))\b";
/// The part of [`DIARY`] that says the Diary is the user's own (noevia-rs#933): a request for new
/// writing keeps the Diary only with one of these.
const DIARY_MINE: &str =
    r"\b(?:in\s+my\s+diary|my\s+(?:diary|dairy|journal)|yesterday\s+i|last\s+(?:week|month)\s+i)\b";

/// The JS sources as written here, by the name of the constant in tools-mode.cjs (`WEB_RE` joined
/// as `new RegExp` joins it), for the recording's check against the pinned module;
/// `NEXTCLOUD_APPS` as `box:words` lines.
// `DIARY` is intentionally omitted from `sources()`: Rust narrows bare `dairy` to `my dairy`
// (unlike Node's `DIARY_RE`), so the recording check against the pinned JS module would fail.
pub fn sources() -> [(&'static str, String); 7] {
    let apps: Vec<String> = NEXTCLOUD_APPS
        .iter()
        .map(|(b, w)| format!("{b}:{w}"))
        .collect();
    [
        ("NEXTCLOUD_APPS", apps.join("\n")),
        ("FILES_WORDS", FILES_WORDS.to_string()),
        ("URL_RE", URL.to_string()),
        ("EXPLICIT_WEB_RE", EXPLICIT_WEB.to_string()),
        ("WEB_RE", WEB.join("|")),
        ("NEXTCLOUD_RE", NEXTCLOUD.to_string()),
        ("WIKIPEDIA_RE", WIKIPEDIA.to_string()),
    ]
}

/// `possessive(words)`.
fn possessive(words: &str) -> String {
    format!(r"\b(?:my|our)\s+(?:[\w-]+\s+){{0,2}}(?:{words})\b")
}

/// `bare(words)`.
fn bare(words: &str) -> String {
    format!(r"\b(?:{words})\b")
}

struct Patterns {
    url: Regex,
    explicit_web: Regex,
    web: Regex,
    nextcloud: Regex,
    /// Each app's box with its bare and possessive patterns.
    apps: Vec<(&'static str, Regex, Regex)>,
    files_bare: Regex,
    files_possessive: Regex,
    wikipedia: Regex,
    diary: Regex,
    diary_mine: Regex,
}

/// A JS source compiled as [`js_regex`] translates it.
pub fn compile(src: &str) -> Option<Regex> {
    Regex::new(&js_regex(src)?).ok()
}

fn patterns() -> Option<&'static Patterns> {
    static P: OnceLock<Option<Patterns>> = OnceLock::new();
    P.get_or_init(|| {
        let mut apps = Vec::new();
        for (b, words) in NEXTCLOUD_APPS {
            apps.push((b, compile(&bare(words))?, compile(&possessive(words))?));
        }
        Some(Patterns {
            url: compile(URL)?,
            explicit_web: compile(EXPLICIT_WEB)?,
            web: compile(&WEB.join("|"))?,
            nextcloud: compile(NEXTCLOUD)?,
            apps,
            files_bare: compile(&bare(FILES_WORDS))?,
            files_possessive: compile(&possessive(FILES_WORDS))?,
            wikipedia: compile(WIKIPEDIA)?,
            diary: compile(DIARY)?,
            diary_mine: compile(DIARY_MINE)?,
        })
    })
    .as_ref()
}

/// `toolsModeOf(project)`: true for `'auto'`.
pub fn automatic(project: &JValue) -> bool {
    match project.get("toolsMode").as_str() {
        Some("auto") => true,
        Some("manual") => false,
        _ => !(project.truthy() && matches!(project.get("toolboxes"), JValue::Arr(_))),
    }
}

/// `isPublicToolName(name, boxes)`: offered by a search or Wikipedia box and by no private-data box.
pub fn is_public_tool_name(name: Option<&str>, boxes: &[Toolbox]) -> bool {
    let Some(name) = name.filter(|n| !n.is_empty() && !PRIVATE_CORE_TOOLS.contains(n)) else {
        return false;
    };
    !boxes
        .iter()
        .any(|b| is_private_data_box(&b.id) && b.offers(name))
        && boxes
            .iter()
            .any(|b| HEALTH_PUBLIC_BOXES.contains(&b.id.as_str()) && b.offers(name))
}

/// `tool-gate.cjs` `prefetchableSearch(text)`: the port core's dav-parse.wasm answers (op 4,
/// `toolGateQueries`), and a fault or refusal is `false` as there.
fn prefetchable_search(text: &str) -> bool {
    let body = wtf16::stringify(&JValue::Arr(vec![JValue::Arr(vec![JValue::from(text)])]));
    let mut input = vec![4u8];
    input.extend_from_slice(body.unwrap_or_default().as_bytes());
    let (status, out) = tool_gate::call(&input);
    status == 0 && out.ends_with(br#","prefetchable":[true]}"#)
}

/// `message.slice(0, 4000)`, `None` when it is only JS space.
fn head(message: &str) -> Option<String> {
    let text = js::slice(message, 4000);
    (!js::trim(&text).is_empty()).then_some(text)
}

fn wants_web_in(p: &Patterns, text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let has_url = p.url.is_match(&lower);
    let short = prefetchable_search(text);
    if has_url && !short {
        return p.explicit_web.is_match(&lower);
    }
    p.explicit_web.is_match(&lower) || p.web.is_match(&lower) || (has_url && short)
}

/// `wantsWeb(message)`: the message asks for current information from the web.
pub fn wants_web(message: &str) -> bool {
    match (patterns(), head(message)) {
        (Some(p), Some(text)) => wants_web_in(p, &text),
        _ => false,
    }
}

/// `automaticBoxesFor(message)`: the box ids a message plainly needs, most specific first.
pub fn automatic_boxes_for(message: &str) -> Vec<&'static str> {
    let (Some(p), Some(text)) = (patterns(), head(message)) else {
        return Vec::new();
    };
    let lower = text.to_ascii_lowercase();
    let mut out = Vec::new();
    let named = p.nextcloud.is_match(&lower);
    let mut app = false;
    for (b, bare_re, possessive_re) in &p.apps {
        if (named && bare_re.is_match(&lower)) || possessive_re.is_match(&lower) {
            out.push(*b);
            app = true;
        }
    }
    if (named && (!app || p.files_bare.is_match(&lower))) || p.files_possessive.is_match(&lower) {
        out.push("nextcloud-files");
    }
    // noevia-rs#933: "write a story about a lighthouse keeper (Diary)" names the Diary only as a tag or
    // a topic; a request for new writing keeps the Diary only when it says the Diary is the user's own.
    if p.diary.is_match(&lower)
        && (p.diary_mine.is_match(&lower)
            || !tool_gate::intent::creative_request(&text.encode_utf16().collect::<Vec<_>>()))
    {
        out.push("diary");
    }
    if p.wikipedia.is_match(&lower) {
        out.push("offline-wikipedia");
    }
    let private = out
        .iter()
        .any(|id| id.starts_with("nextcloud-") || *id == "diary");
    let web = if private {
        p.explicit_web.is_match(&lower)
    } else {
        wants_web_in(p, &text)
    };
    if web {
        out.push("web-search");
    }
    out
}

/// What `automaticEligible` and `automaticAdditions` read besides the message.
pub struct Additions<'a> {
    /// `base`: the turn's own box ids.
    pub base: &'a [String],
    /// `allToolboxes()`.
    pub boxes: &'a [Toolbox],
    /// chat.cjs's `isWriteTool`.
    pub is_write: &'a dyn Fn(&str) -> bool,
    /// `ready(box) === true` (a `ready` that throws is `false`): the account can use the box.
    pub ready: &'a dyn Fn(&Toolbox) -> bool,
    /// `privateData`: the answering model is local.
    pub private_data: bool,
    /// `carried`: [`carried_public_boxes`].
    pub carried: &'a [String],
    /// noevia-rs#912/#924: the composer's Web chip is ON for this turn
    /// ([`crate::offer::ToolTurn::web_chip`]). Without it Automatic never adds or carries the web search box, so a
    /// chip-OFF turn is never offered a search the tool gate could prefetch or require.
    pub web_chip: bool,
}

/// `automaticEligible(box, ...)`.
pub fn automatic_eligible(b: &Toolbox, a: &Additions<'_>) -> bool {
    if crate::toolboxes::CONNECTOR_BOXES.contains(&b.id.as_str()) {
        return false;
    }
    if !a.private_data && !PUBLIC_BOXES.contains(&b.id.as_str()) {
        return false;
    }
    b.text_names().any(|n| !(a.is_write)(n)) && (a.ready)(b)
}

/// `automaticAdditions({ message, base, boxes, connectorBoxes, isWriteTool, ready, privateData,
/// carried })` with `max` = [`MAX_ADDED`].
pub fn automatic_additions(message: &str, a: &Additions<'_>) -> Vec<String> {
    let own = automatic_boxes_for(message);
    let private_turn = own
        .iter()
        .any(|id| id.starts_with("nextcloud-") || *id == "diary")
        || a.base
            .iter()
            .any(|id| id.starts_with("nextcloud-") || id == "diary");
    let carry_diary = a.private_data && a.carried.iter().any(|id| id == "diary");
    let keep: Vec<&str> = if private_turn {
        if carry_diary {
            vec!["diary"]
        } else {
            Vec::new()
        }
    } else {
        a.carried
            .iter()
            .map(String::as_str)
            .filter(|id| PUBLIC_BOXES.contains(id) || (a.private_data && *id == "diary"))
            .collect()
    };
    let mut out: Vec<String> = Vec::new();
    for id in own.into_iter().chain(keep) {
        if out.len() >= MAX_ADDED {
            break;
        }
        if a.base.iter().any(|b| b == id) || out.iter().any(|o| o == id) {
            continue;
        }
        if id == WEB_SEARCH_BOX && !a.web_chip {
            continue;
        }
        // `new Map(boxes.map((b) => [b.id, b]))`: the last box of an id is the one checked.
        let Some(b) = a.boxes.iter().rev().find(|b| b.id == id) else {
            continue;
        };
        if automatic_eligible(b, a) {
            out.push(id.to_string());
        }
    }
    out
}

/// `carriedPublicBoxes({ history, boxes })`: the public boxes the chat's recent turns used.
pub fn carried_public_boxes(history: &[Entry], boxes: &[Toolbox]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let add = |id: &str, out: &mut Vec<String>| {
        if PUBLIC_BOXES.contains(&id) && !out.iter().any(|o| o == id) {
            out.push(id.to_string());
        }
    };
    let mut users = 0;
    for h in history.iter().rev() {
        if users >= CARRY_USER_TURNS {
            break;
        }
        if h.role == "user" {
            users += 1;
            let ids = automatic_boxes_for(&h.content);
            if ids
                .iter()
                .any(|id| id.starts_with("nextcloud-") || *id == "diary")
            {
                return Vec::new();
            }
            for id in ids {
                add(id, &mut out);
            }
        } else if h.role == "tool" || h.role == "function" {
            if !is_public_tool_name(h.name.as_deref(), boxes) {
                return Vec::new();
            }
            let name = h.name.as_deref().unwrap_or_default();
            for b in boxes.iter().filter(|b| b.offers(name)) {
                add(&b.id, &mut out);
            }
        }
    }
    out
}

/// Local-only follow-up carry: `true` if, within the last `CARRY_USER_TURNS` user turns, the newest
/// private signal is the Diary: a user turn Automatic gives the Diary (`automatic_boxes_for`), or a
/// `diary_*` tool result. A newer user turn that asks for another private box (Nextcloud) or a newer
/// non-diary private tool result ends the carry. Callers ask only on a local turn (#1702).
///
/// noevia-rs#894: the web client sends a finished reply's text but never its private tool reads
/// (#1700, `finishedReads` is public-only), so a live Diary chat's history has no `diary_*` entry.
/// The user turn that routed the Diary is what the server still sees, so it carries the box.
pub fn carried_local_diary(history: &[Entry], boxes: &[Toolbox]) -> bool {
    let mut users = 0;
    for h in history.iter().rev() {
        if users >= CARRY_USER_TURNS {
            break;
        }
        if h.role == "user" {
            users += 1;
            let ids = automatic_boxes_for(&h.content);
            if ids.contains(&"diary") {
                return true;
            }
            if ids.iter().any(|id| id.starts_with("nextcloud-")) {
                return false;
            }
        } else if h.role == "tool" || h.role == "function" {
            let name = h.name.as_deref().unwrap_or_default();
            if name.starts_with("diary_") {
                return true;
            }
            if !is_public_tool_name(h.name.as_deref(), boxes) {
                return false;
            }
        }
    }
    false
}

/// `orderWithAdditions(ids, added, head)`: the head boxes, then the additions, then the rest.
pub fn order_with_additions(ids: &[String], added: &[String], head: &[&str]) -> Vec<String> {
    let is_added = |id: &String| added.contains(id);
    let is_head = |id: &String| head.contains(&id.as_str()) && !is_added(id);
    let mut out: Vec<String> = ids.iter().filter(|id| is_head(id)).cloned().collect();
    out.extend(added.iter().filter(|id| ids.contains(id)).cloned());
    out.extend(
        ids.iter()
            .filter(|id| !is_head(id) && !is_added(id))
            .cloned(),
    );
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn the_translation_keeps_js_classes_and_refuses_what_it_cannot_keep() {
        assert_eq!(js_regex(r"\bq\/a\b").unwrap(), r"(?-u:\b)q/a(?-u:\b)");
        assert_eq!(js_regex(r"[\w-]").unwrap(), "[0-9A-Za-z_-]");
        assert!(js_regex(r"[^\s]").unwrap().contains(r"\u{feff}"));
        assert!(!js_regex(r"\s").unwrap().contains("85"));
        for refused in [
            r"a(?!b)", r"a(?=b)", r"(?<n>a)", r"(a)\1", r"\S", r"[[a]]", r"[a&&b]",
        ] {
            assert_eq!(js_regex(refused), None, "{refused}");
        }
    }

    #[test]
    fn case_folds_in_ascii_only() {
        // The Kelvin sign and a long s never stand for k or s; U+0085 is no JS space, U+FEFF is.
        assert!(!wants_web("loo\u{212a} up"));
        assert!(!automatic_boxes_for("\u{17f}earch the web").contains(&"web-search"));
        assert!(automatic_boxes_for("LOOK UP qa").contains(&"web-search"));
        assert!(automatic_boxes_for("my\u{feff}notes").contains(&"nextcloud-notes"));
        assert!(!automatic_boxes_for("my\u{85}notes").contains(&"nextcloud-notes"));
    }

    #[test]
    fn diary_automatic_boxes_and_private_guard() {
        assert!(automatic_boxes_for("What happened in my diary in September?").contains(&"diary"));
        assert!(automatic_boxes_for("check my dairy from last month").contains(&"diary"));
        assert!(automatic_boxes_for("read my journal").contains(&"diary"));
        assert!(automatic_boxes_for("what did yesterday I do?").contains(&"diary"));
        assert!(automatic_boxes_for("what did last week I write?").contains(&"diary"));
        assert!(automatic_boxes_for("what did last month I note?").contains(&"diary"));

        let latest_diary = automatic_boxes_for("What is the latest in my diary?");
        assert!(latest_diary.contains(&"diary"));
        assert!(!latest_diary.contains(&"web-search"));
    }

    #[test]
    fn a_request_for_new_writing_does_not_add_the_diary_933() {
        for m in [
            "QA pb43 r5: write a 400-word story about a lighthouse keeper (Diary)",
            "write a poem about keeping a journal",
            "QA pb42 r5: write a 200-word note about Diary",
        ] {
            assert!(!automatic_boxes_for(m).contains(&"diary"), "{m}");
        }
        for m in [
            "What did I write in my diary most recently?",
            "write a poem about what I wrote in my diary",
            "add to my diary that I watered the plant",
            "show my journal",
            "diary",
            "what did I write yesterday?",
        ] {
            assert!(automatic_boxes_for(m).contains(&"diary"), "{m}");
        }
    }

    #[test]
    fn diary_local_carry_respects_turns_and_privacy() {
        let mk_entry = |role: &str, content: &str, name: Option<&str>| Entry {
            role: role.to_string(),
            content: content.to_string(),
            name: name.map(str::to_string),
            applied: false,
            declined: false,
            target: None,
            args: None,
        };
        let boxes = vec![Toolbox {
            id: "diary".to_string(),
            label: "diary".to_string(),
            source: "builtin".to_string(),
            in_app: true,
            server: None,
            tools: vec![JValue::obj([(
                "function",
                JValue::obj([("name", JValue::Str("diary_read_month".to_string()))]),
            )])],
            reads: vec!["diary_read_month".to_string()],
        }];
        let mut history = vec![
            mk_entry("user", "check entries", None),
            mk_entry("tool", "ok", Some("diary_read_month")),
            mk_entry("user", "summarize", None),
            mk_entry("user", "list all the people mentioned", None),
        ];
        // 2 turns after the diary tool call (3 user turns in history total) -> carried.
        assert!(carried_local_diary(&history, &boxes));

        // 4 turns after (add 2 more user turns so the diary call is 4+ turns ago) -> drops.
        history.push(mk_entry("user", "another question", None));
        history.push(mk_entry("user", "yet another question", None));
        assert!(!carried_local_diary(&history, &boxes));

        // Non-private chat never carries or adds diary.
        let is_write = |_: &str| false;
        let ready = |_: &Toolbox| true;
        let carried = vec!["diary".to_string()];
        let cloud_added = automatic_additions(
            "list all the people mentioned",
            &Additions {
                base: &[],
                boxes: &boxes,
                is_write: &is_write,
                ready: &ready,
                private_data: false,
                carried: &carried,
                web_chip: false,
            },
        );
        assert!(!cloud_added.iter().any(|id| id == "diary"));

        let local_added = automatic_additions(
            "list all the people mentioned",
            &Additions {
                base: &[],
                boxes: &boxes,
                is_write: &is_write,
                ready: &ready,
                private_data: true,
                carried: &carried,
                web_chip: false,
            },
        );
        assert!(local_added.iter().any(|id| id == "diary"));
    }

    #[test]
    fn carried_public_boxes_stops_on_diary_user_turn() {
        let mk_entry = |role: &str, content: &str, name: Option<&str>| Entry {
            role: role.to_string(),
            content: content.to_string(),
            name: name.map(str::to_string),
            applied: false,
            declined: false,
            target: None,
            args: None,
        };
        let boxes = vec![Toolbox {
            id: "web-search".to_string(),
            label: "Web search".to_string(),
            source: "builtin".to_string(),
            in_app: true,
            server: None,
            tools: vec![JValue::obj([(
                "function",
                JValue::obj([("name", JValue::Str("web_search".to_string()))]),
            )])],
            reads: vec!["web_search".to_string()],
        }];
        let history = vec![
            mk_entry("user", "search the web for X", None),
            mk_entry("tool", "results", Some("web_search")),
            mk_entry("user", "what's in my diary?", None),
        ];
        assert!(carried_public_boxes(&history, &boxes).is_empty());
    }

    #[test]
    fn carried_local_diary_requires_diary_tool_and_drops_after_private_tool() {
        let mk_entry = |role: &str, content: &str, name: Option<&str>| Entry {
            role: role.to_string(),
            content: content.to_string(),
            name: name.map(str::to_string),
            applied: false,
            declined: false,
            target: None,
            args: None,
        };
        let mk_box = |id: &str, tool_name: &str| Toolbox {
            id: id.to_string(),
            label: id.to_string(),
            source: "builtin".to_string(),
            in_app: true,
            server: None,
            tools: vec![JValue::obj([(
                "function",
                JValue::obj([("name", JValue::Str(tool_name.to_string()))]),
            )])],
            reads: vec![tool_name.to_string()],
        };
        let boxes = vec![
            mk_box("diary", "diary_read_month"),
            mk_box("diary", "read_diary_extra"),
            mk_box("nextcloud-files", "nextcloud_list"),
            mk_box("web-search", "web_search"),
        ];

        // #894: a user turn that Automatic gave the Diary carries it even without a diary_* tool
        // result (the web client never resends private reads, #1700).
        let asked_only = vec![mk_entry("user", "what's in my diary?", None)];
        assert!(carried_local_diary(&asked_only, &boxes));

        // A non-diary_* tool offered by the diary box -> no carry.
        let non_prefix_tool = vec![
            mk_entry("user", "check", None),
            mk_entry("tool", "ok", Some("read_diary_extra")),
        ];
        assert!(!carried_local_diary(&non_prefix_tool, &boxes));

        // A newer non-diary private tool result after diary_* -> no carry.
        let newer_private = vec![
            mk_entry("user", "check diary", None),
            mk_entry("tool", "ok", Some("diary_read_month")),
            mk_entry("user", "check files", None),
            mk_entry("tool", "ok", Some("nextcloud_list")),
        ];
        assert!(!carried_local_diary(&newer_private, &boxes));

        // A newer public tool result after diary_* -> still carries.
        let newer_public = vec![
            mk_entry("user", "check diary", None),
            mk_entry("tool", "ok", Some("diary_read_month")),
            mk_entry("user", "search web", None),
            mk_entry("tool", "ok", Some("web_search")),
        ];
        assert!(carried_local_diary(&newer_public, &boxes));
    }

    #[test]
    fn automatic_boxes_for_diary_before_wikipedia_at_max_added() {
        let msg = "check my notes, my calendar, my diary, and wikipedia";
        let boxes_order = automatic_boxes_for(msg);
        let diary_idx = boxes_order.iter().position(|&b| b == "diary").unwrap();
        let wiki_idx = boxes_order
            .iter()
            .position(|&b| b == "offline-wikipedia")
            .unwrap();
        assert!(
            diary_idx < wiki_idx,
            "expected diary before offline-wikipedia: {boxes_order:?}"
        );

        let mk_box = |id: &str, tool_name: &str| Toolbox {
            id: id.to_string(),
            label: id.to_string(),
            source: "builtin".to_string(),
            in_app: true,
            server: None,
            tools: vec![JValue::obj([(
                "function",
                JValue::obj([("name", JValue::Str(tool_name.to_string()))]),
            )])],
            reads: vec![tool_name.to_string()],
        };
        let boxes = vec![
            mk_box("nextcloud-notes", "nc_notes"),
            mk_box("nextcloud-calendar", "nc_cal"),
            mk_box("diary", "diary_read_month"),
            mk_box("offline-wikipedia", "wiki_search"),
        ];
        let is_write = |_: &str| false;
        let ready = |_: &Toolbox| true;
        let added = automatic_additions(
            msg,
            &Additions {
                base: &[],
                boxes: &boxes,
                is_write: &is_write,
                ready: &ready,
                private_data: true,
                carried: &[],
                web_chip: false,
            },
        );
        assert_eq!(added.len(), MAX_ADDED);
        assert!(added.iter().any(|b| b == "diary"), "got {added:?}");
        assert!(
            !added.iter().any(|b| b == "offline-wikipedia"),
            "got {added:?}"
        );
    }
}
