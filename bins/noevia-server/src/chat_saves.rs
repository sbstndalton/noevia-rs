//! What a native turn saves after its reply, done by this process instead of core's loopback ops
//! (council p31-1, pool 1 "saving the turn"): core rust-chat-native.cjs answers `title-auto-named`,
//! `title-save` and `tool-used` (its `/internal/chat/native/<op>` facts) and `/internal/chat/usage`
//! for chat_native.rs by calling its projects store and usage.cjs, both of which already write through
//! this process (the project store, crates/server-projects `chat_meta`; the usage writer,
//! usage_writes.rs). Here the same checks and the same changes are made directly.
//!
//! Switch `NOEVIA_RUST_CHAT_SAVES=1` (unset, empty or `0`: every call goes to core as today; any other
//! value refuses the start, config.rs). The usage half
//! (`tool-used`, the reply's usage) also needs `NOEVIA_RUST_USAGE_WRITES=1` in this process's own
//! environment: that switch is core's (it makes this process usage.json's only writer), and without
//! it core writes the file itself, so this process must not. The pairing (both processes given the
//! same value) is the supervisor's to check before either is set in production.
//!
//! Each op checks its inputs as core's op does (`text(v, cap)`: a string of at most `cap` UTF-16
//! units; `modelName`; `count`) and runs only for an account core's `asUser` would run it for
//! ([`crate::project_file_read::account_active`]); what core would answer 400 or 404 is "not done".
//!
//! Named differences: a title save failing here is not retried by the client's own save (core's
//! catch says "the client saves it too": the same holds, nothing is reported to the turn either way);
//! `chatAutoNamed` reads the free list from the file (chat_meta.rs).

use chat_turn::title::{is_derived_title, is_js_space, TITLE_MAX};
use js_json::{wtf16, JValue};
use server_projects::chat_meta::{self, List};
use std::path::Path;

pub const SWITCH: &str = "NOEVIA_RUST_CHAT_SAVES";
/// Core's switch that makes this process usage.json's only writer (usage_writes.rs).
pub const USAGE_SWITCH: &str = "NOEVIA_RUST_USAGE_WRITES";

/// rust-chat-native.cjs's caps.
const USER_CAP: usize = 200;
const CHAT_ID_CAP: usize = 400;
const LIST_CAP: usize = 400;
const TITLE_CAP: usize = 400;
const TOOL_NAME_CAP: usize = 200;
const MODEL_CAP: usize = 400;
/// `chatBodyCap` as index.cjs passes it (STORED_HISTORY_BYTES), in UTF-16 units for `text()`.
const FIRST_MESSAGE_CAP: usize = 32 * 1024 * 1024;

/// Both switches as config.rs read them at startup (`Config::chat_saves`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Switch {
    saves: bool,
    usage_writes: bool,
}

impl Switch {
    /// `NOEVIA_RUST_CHAT_SAVES`: unset, empty or `0` is off (the default) and `1` is on; anything else
    /// refuses the start, as the other strict switches do. `NOEVIA_RUST_USAGE_WRITES` is core's switch
    /// and is read as core reads it (exactly `1`).
    pub fn parse(saves: Option<&str>, usage_writes: Option<&str>) -> Result<Switch, String> {
        let saves = match saves.map(str::trim).unwrap_or("") {
            "" | "0" => false,
            "1" => true,
            _ => return Err(format!("{SWITCH} must be 1 or 0 (unset: off)")),
        };
        Ok(Switch {
            saves,
            usage_writes: usage_writes == Some("1"),
        })
    }

    /// The title half: `NOEVIA_RUST_CHAT_SAVES=1`.
    pub fn titles(self) -> bool {
        self.saves
    }

    /// The usage half: [`Switch::titles`] and this process is usage.json's writer.
    pub fn usage(self) -> bool {
        self.saves && self.usage_writes
    }
}

/// One line per op and process the first time the front answers it instead of core (the flip's proof:
/// the call sites in chat_native.rs are either/or, so an op named here made no bridge call).
pub fn answered_here(op: Op) {
    static SEEN: [std::sync::Once; 4] = [
        std::sync::Once::new(),
        std::sync::Once::new(),
        std::sync::Once::new(),
        std::sync::Once::new(),
    ];
    let (slot, name) = match op {
        Op::TitleAutoNamed => (0, "title-auto-named"),
        Op::TitleSave => (1, "title-save"),
        Op::ToolUsed => (2, "tool-used"),
        Op::Usage => (3, "usage"),
    };
    if let Some(once) = SEEN.get(slot) {
        once.call_once(|| {
            eprintln!("noevia-server: chat saves: {name} answered by the front ({SWITCH})");
        });
    }
}

/// The four ops core's bridge answered for a native turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    TitleAutoNamed,
    TitleSave,
    ToolUsed,
    Usage,
}

/// `text(v, cap)`: a string of at most `cap` UTF-16 units (`Some` even when empty, as in core).
fn text(v: &str, cap: usize) -> bool {
    wtf16::len(v) <= cap
}

/// `text(v, cap)` then core's `!v`: non-empty too.
fn named(v: &str, cap: usize) -> bool {
    !v.is_empty() && text(v, cap)
}

/// The inputs every title op checks first (user, chatId, firstMessage, listId).
fn title_inputs(user: &str, list: Option<&str>, chat: &str, first_message: &str) -> bool {
    named(user, USER_CAP)
        && named(chat, CHAT_ID_CAP)
        && text(first_message, FIRST_MESSAGE_CAP)
        // `body.listId != null && !list`: an empty or too long list id is a 400.
        && list.is_none_or(|l| named(l, LIST_CAP))
}

fn ctx<'a>(data_dir: &'a Path, user: &'a str) -> server_projects::Ctx<'a> {
    server_projects::Ctx {
        data_dir,
        user_id: user,
        switch: server_store::RustProjects::owned(),
        now_ms: crate::identity::now_ms(),
    }
}

/// The op `title-auto-named` (`chatTitles.autoNamed(list, chat, first)`, projects.cjs `chatAutoNamed`):
/// whether the chat has no saved meta yet or still carries the title derived from its first message.
/// Anything core answers otherwise than 200 `{ autoNamed: true }` is `false`.
pub fn auto_named(
    data_dir: &Path,
    user: &str,
    list: Option<&str>,
    chat: &str,
    first_message: &str,
    active: impl Fn(&str) -> bool,
) -> bool {
    if !title_inputs(user, list, chat, first_message) || !active(user) {
        return false;
    }
    match chat_meta::meta(ctx(data_dir, user), List::of(list), chat) {
        Ok(None) => true,
        Ok(Some(meta)) => is_derived_title(meta.get("title"), first_message),
        // core's try/catch: autoNamed false.
        Err(()) => false,
    }
}

/// `title.trim().slice(0, TITLE_MAX)` (JS trim, UTF-16 units).
pub fn stored_title(title: &str) -> String {
    wtf16::slice(title.trim_matches(is_js_space), TITLE_MAX)
}

/// The op `title-save` (`chatTitles.save`, projects.cjs `setChatTitle`): the generated title over the
/// derived one, only while the stored title is still derived from the first message (or missing), so a
/// name the person gave wins. Whether it was saved (core answers 204 either way).
pub fn save_title(
    data_dir: &Path,
    user: &str,
    list: Option<&str>,
    chat: &str,
    title: &str,
    first_message: &str,
    active: impl Fn(&str) -> bool,
) -> bool {
    if !title_inputs(user, list, chat, first_message) || !named(title, TITLE_CAP) || !active(user) {
        return false;
    }
    // setChatTitle: `typeof title !== 'string' || !title.trim()`.
    if title.trim_matches(is_js_space).is_empty() {
        return false;
    }
    let value = stored_title(title);
    let change = |meta: &mut JValue| {
        if !is_derived_title(meta.get("title"), first_message) {
            return false;
        }
        server_projects::store::set(meta, "title", JValue::Str(value.clone()));
        true
    };
    chat_meta::apply(
        data_dir,
        user,
        server_store::RustProjects::owned(),
        List::of(list),
        chat,
        &change,
    )
    .unwrap_or(false)
}

/// The op `tool-used` (`recordToolUse(currentWorkspace(), name)`): whether core would have answered
/// 204 (the count itself is best effort, as in usage.cjs).
pub fn tool_used(data_dir: &Path, user: &str, name: &str, active: impl Fn(&str) -> bool) -> bool {
    if !named(user, USER_CAP) || !named(name, TOOL_NAME_CAP) || !active(user) {
        return false;
    }
    let name = JValue::Str(name.to_string());
    let _ = crate::usage_writes::record(
        data_dir,
        user,
        crate::usage_writes::Record::Tool { name: &name },
    );
    true
}

/// `modelName(v)`: non-empty, at most MODEL_CAP units, no control characters (U+0000-U+001F, U+007F).
pub fn model_name(v: &str) -> bool {
    !v.is_empty() && text(v, MODEL_CAP) && !v.chars().any(|c| c < '\u{20}' || c == '\u{7f}')
}

/// `count(v)`: null, or a safe integer at least 0 (`None`: core's undefined, a 400).
fn count(v: &JValue) -> Option<JValue> {
    match v {
        JValue::Null => Some(JValue::Null),
        JValue::Num(n)
            if n.is_finite() && n.fract() == 0.0 && *n >= 0.0 && *n <= 9_007_199_254_740_991.0 =>
        {
            // -0 is a safe integer >= 0 in JS, and JSON.stringify writes it as 0.
            Some(JValue::Num(if *n == 0.0 { 0.0 } else { *n }))
        }
        _ => None,
    }
}

/// The usage bridge's `reported`, as core rebuilds it before `recordUsage` (`None`: its 400).
pub fn reported(r: &JValue) -> Option<JValue> {
    if !r.is_object() {
        return None;
    }
    let tps = match r.get("tokensPerSecond") {
        JValue::Null => JValue::Null,
        JValue::Num(n) if n.is_finite() && *n > 0.0 => JValue::Num(*n),
        _ => return None,
    };
    Some(JValue::obj([
        ("promptTokens", count(r.get("promptTokens"))?),
        ("completionTokens", count(r.get("completionTokens"))?),
        ("totalTokens", count(r.get("totalTokens"))?),
        ("tokensPerSecond", tps),
    ]))
}

/// `/internal/chat/usage` (`recordUsage(currentWorkspace(), model, reported)`): whether core would
/// have answered 204.
pub fn usage(
    data_dir: &Path,
    user: &str,
    model: &str,
    raw: &JValue,
    active: impl Fn(&str) -> bool,
) -> bool {
    let Some(usage) = reported(raw) else {
        return false;
    };
    if !named(user, USER_CAP) || !model_name(model) || !active(user) {
        return false;
    }
    let model = JValue::Str(model.to_string());
    let _ = crate::usage_writes::record(
        data_dir,
        user,
        crate::usage_writes::Record::Reply {
            model: &model,
            usage: &usage,
        },
    );
    true
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_is_strict_and_the_usage_half_needs_both() {
        let off = Switch::parse(None, None).unwrap();
        assert!(!off.titles() && !off.usage());
        assert_eq!(off, Switch::default());
        for v in ["", " ", "0"] {
            assert!(
                !Switch::parse(Some(v), Some("1")).unwrap().titles(),
                "{v:?}"
            );
            assert!(!Switch::parse(Some(v), Some("1")).unwrap().usage(), "{v:?}");
        }
        let titles = Switch::parse(Some("1"), None).unwrap();
        assert!(titles.titles() && !titles.usage());
        assert!(
            !Switch::parse(Some("1"), Some("true")).unwrap().usage(),
            "core reads exactly 1"
        );
        let both = Switch::parse(Some(" 1 "), Some("1")).unwrap();
        assert!(both.titles() && both.usage());
        for bad in ["true", "on", "yes", "2", "native"] {
            let e = Switch::parse(Some(bad), None).unwrap_err();
            assert!(e.contains(SWITCH), "{e}");
        }
    }

    #[test]
    fn stored_titles_are_js_trimmed_and_cut_in_utf16_units() {
        assert_eq!(stored_title("\u{feff} Trains \u{3000}"), "Trains");
        let long = format!("{}😀", "a".repeat(59));
        // 59 units + a surrogate pair: slice(0, 60) keeps the high half, as JS does.
        assert_eq!(wtf16::len(&stored_title(&long)), 60);
        assert_eq!(stored_title(&"b".repeat(80)), "b".repeat(60));
    }

    #[test]
    fn model_names_and_counts_are_cores() {
        assert!(model_name("m-1"));
        assert!(!model_name(""));
        assert!(!model_name("a\u{7f}"));
        assert!(!model_name("a\nb"));
        assert!(!model_name(&"m".repeat(401)));
        let ok = JValue::obj([
            ("promptTokens", JValue::Num(3.0)),
            ("completionTokens", JValue::Null),
            ("totalTokens", JValue::Num(-0.0)),
            ("tokensPerSecond", JValue::Num(2.5)),
        ]);
        let r = reported(&ok).unwrap();
        assert_eq!(r.get("totalTokens"), &JValue::Num(0.0));
        assert_eq!(r.get("completionTokens"), &JValue::Null);
        for bad in [
            ("promptTokens", JValue::Num(1.5)),
            ("promptTokens", JValue::Num(-1.0)),
            ("totalTokens", JValue::Num(9_007_199_254_740_992.0)),
            ("tokensPerSecond", JValue::Num(0.0)),
            ("tokensPerSecond", JValue::Undefined),
            ("completionTokens", JValue::Str("1".into())),
        ] {
            let mut v = ok.clone();
            server_projects::store::set(&mut v, bad.0, bad.1.clone());
            if let JValue::Obj(items) = &mut v {
                items.retain(|(_, x)| !matches!(x, JValue::Undefined));
            }
            assert_eq!(reported(&v), None, "{bad:?}");
        }
        assert_eq!(reported(&JValue::Arr(vec![])), None);
        assert_eq!(reported(&JValue::Null), None);
    }

    #[test]
    fn title_inputs_are_cores_caps() {
        assert!(title_inputs("u", None, "c", ""));
        assert!(title_inputs("u", Some("proj-a"), "c", "hi"));
        assert!(!title_inputs("u", Some(""), "c", "hi"));
        assert!(!title_inputs("", None, "c", "hi"));
        assert!(!title_inputs("u", None, "", "hi"));
        assert!(!title_inputs("u", None, &"c".repeat(401), "hi"));
        assert!(!title_inputs(&"u".repeat(201), None, "c", "hi"));
    }
}
