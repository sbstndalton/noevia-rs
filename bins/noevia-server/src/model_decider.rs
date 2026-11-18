//! The model decider beside core's pick, observed only (`crates/model-decider`).
//!
//! Core still names the role that answers an Automatic turn (chat.cjs, auto-router.cjs,
//! system-one-router.cjs). With the switch on, a turn core handed to the native executor
//! (chat_native.rs) is read a second time here: the account's roles, the model the front last saw
//! loaded and the request's shape go to `model_decider::decide`, and one line says what it would
//! pick and whether that is core's role. Nothing uses the pick: the turn runs from core's frame as
//! before, and the reading never delays it (a blocking thread after the turn has started, at most
//! [`MAX_RUNNING`] at a time, the rest skipped).
//!
//! The line holds no text of the turn: `model decider: pick=<role> source=<s> reason=<code>
//! task=<t> difficulty=<d> sure=<0|1> hinted=<0|1> images=<0|1> tools=<0|1> need=<tokens>
//! loaded=<roles> scores=<role:tenths,...> table=<revision> core=<role> agree=<0|1|->`, or
//! `model decider: skip <reason>` (`busy`, `manual`, `compact`, `provider`, `roles`).
//!
//! The turn's own task only takes [`Seen`] from the frame (flags, the text sizes, the start of the
//! new message: one pass, no copy of the history).
//!
//! What the front does not know yet is left to the table: the context each role's model is served
//! with (its native size counts) and whether a projector is loaded. Core's verdict is passed as the
//! decision model's hint, which the rules use only for a message they cannot read.
//!
//! Switch: `NOEVIA_RUST_MODEL_DECIDER` (config.rs): unset, empty or `0` is off (the default); `1`
//! observes. Anything else refuses startup. It only matters for turns `NOEVIA_CHAT_EXECUTOR` sends
//! to the native executor.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use js_json::JValue;
use model_decider::{
    decide, estimate_tokens, Candidate, Hint, Latency, Request, RoleHint, Table, TableError,
    TableState,
};

use crate::App;

pub const SWITCH: &str = "NOEVIA_RUST_MODEL_DECIDER";
/// Readings running at once; one more is skipped (`skip busy`).
pub const MAX_RUNNING: usize = 2;
static RUNNING: AtomicUsize = AtomicUsize::new(0);

/// Whether handed-off Automatic turns are read by the decider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Switch {
    #[default]
    Off,
    Observe,
}

impl Switch {
    /// `NOEVIA_RUST_MODEL_DECIDER`: unset, empty or `0` is off; `1` observes; anything else refuses startup.
    pub fn parse(value: Option<&str>) -> Result<Switch, String> {
        match value.map(str::trim).unwrap_or("") {
            "" | "0" => Ok(Switch::Off),
            "1" => Ok(Switch::Observe),
            _ => Err(format!("{SWITCH} must be unset, 0 or 1")),
        }
    }
}

/// The built-in table, checked once. A table that fails its checks stays refused: no pick.
fn table() -> &'static Result<Table, TableError> {
    static TABLE: OnceLock<Result<Table, TableError>> = OnceLock::new();
    TABLE.get_or_init(Table::built_in)
}

/// The roles a turn may be answered by, in core's order of asking.
const ROLES: [(&str, RoleHint); 4] = [
    ("fast", RoleHint::Fast),
    ("smart", RoleHint::Smart),
    ("code", RoleHint::Code),
    ("creative", RoleHint::Creative),
];

/// What one reading keeps of core's `prepared` frame: flags, sizes and the start of the new message.
/// Taken on the turn's own task (one pass over the frame, no copy of the history), so the reading
/// itself can run later.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    auto: bool,
    /// The turn only compacts the chat: no answer is asked for.
    compact_only: bool,
    local_engine: bool,
    /// Core's role, when it is one of [`ROLES`].
    core: Option<&'static str>,
    /// The new message, cut to what the rules read.
    message: String,
    has_images: bool,
    needs_tools: bool,
    /// The UTF-8 length of every text in `messages`.
    prompt_bytes: usize,
}

/// How deep [`text_bytes`] looks into a message (a content part's nested fields).
const TEXT_DEPTH: usize = 8;

/// The bytes of every string under `v`, down to `depth`.
fn text_bytes(v: &JValue, depth: usize) -> usize {
    match v {
        JValue::Str(s) => s.len(),
        JValue::Arr(list) if depth > 0 => list
            .iter()
            .fold(0usize, |n, v| n.saturating_add(text_bytes(v, depth - 1))),
        JValue::Obj(fields) if depth > 0 => fields.iter().fold(0usize, |n, (_, v)| {
            n.saturating_add(text_bytes(v, depth - 1))
        }),
        _ => 0,
    }
}

impl Seen {
    pub fn of(frame: &JValue) -> Seen {
        let messages = frame.get("messages");
        // An image is a content part whose type names one (`image_url`, `input_image`).
        let has_images = match messages {
            JValue::Arr(list) => list.iter().any(|m| match m.get("content") {
                JValue::Arr(parts) => parts
                    .iter()
                    .any(|p| p.get("type").as_str().is_some_and(|t| t.contains("image"))),
                _ => false,
            }),
            _ => false,
        };
        // rust-chat-native.cjs: the new message is the frame's `turn.message`.
        let text = frame.get("turn").get("message").as_str().unwrap_or("");
        let mut end = text.len().min(model_decider::classify::SCAN_BYTES);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let core = frame.get("role").as_str();
        Seen {
            auto: frame.get("auto") == &JValue::Bool(true),
            compact_only: frame.get("turn").get("compactOnly") == &JValue::Bool(true),
            local_engine: frame.get("provider").get("localEngine") == &JValue::Bool(true),
            core: ROLES
                .iter()
                .map(|(role, _)| *role)
                .find(|role| core == Some(role)),
            message: text.get(..end).unwrap_or("").to_string(),
            has_images,
            needs_tools: frame.get("gate").get("tool").as_str().is_some(),
            prompt_bytes: text_bytes(messages, TEXT_DEPTH),
        }
    }
}

/// The line for one handed-off turn (without the `model decider: ` prefix). `roles` is the
/// account's `auto-roles.json` as core reads it (`null` when none), `last_loaded` the model the
/// front last saw loaded.
pub fn read(
    seen: &Seen,
    roles: &JValue,
    last_loaded: Option<&str>,
    table: TableState<'_>,
) -> String {
    if !seen.auto {
        return "skip manual".into();
    }
    if seen.compact_only {
        return "skip compact".into();
    }
    // Only this machine's engine: a cloud route keeps its own model, and its rules are core's.
    if !seen.local_engine {
        return "skip provider".into();
    }
    let models: Vec<(&str, RoleHint, [&str; 1])> = ROLES
        .iter()
        .filter_map(|(role, hint)| {
            roles
                .get(role)
                .as_str()
                .filter(|m| !m.is_empty())
                .map(|m| (*role, *hint, [m]))
        })
        .collect();
    if models.is_empty() {
        return "skip roles".into();
    }
    let candidates: Vec<Candidate<'_>> = models
        .iter()
        .map(|(role, hint, names)| Candidate {
            id: role,
            names,
            role: Some(*hint),
            // Core answers 409 for a role whose model is gone before it hands a turn off.
            served: true,
            loaded: last_loaded.is_some_and(|l| names.contains(&l)),
            cloud: false,
            context: None,
            vision: None,
            tools: None,
        })
        .collect();
    let request = Request {
        message: &seen.message,
        hint: match seen.core {
            Some("fast") => Some(Hint::Fast),
            Some("smart") => Some(Hint::Smart),
            Some("code") => Some(Hint::Code),
            _ => None,
        },
        has_images: seen.has_images,
        needs_tools: seen.needs_tools,
        prompt_tokens: estimate_tokens(seen.prompt_bytes),
        latency: Latency::Interactive,
        // Every candidate is local; nothing here may send the turn anywhere else.
        private: true,
        pinned: None,
        memory_budget_mb: None,
    };
    let d = decide(table, &request, &candidates);
    let core = seen.core.unwrap_or("-");
    let agree = match d.pick.as_deref() {
        Some(pick) if pick == core => "1",
        Some(_) => "0",
        None => "-",
    };
    format!("{} core={core} agree={agree}", d.line())
}

/// Reads the turn beside core's pick and logs the line, on a blocking thread; returns at once.
pub(crate) fn spawn(app: &Arc<App>, user_dir: PathBuf, frame: &JValue) {
    if app.config.model_decider != Switch::Observe {
        return;
    }
    /// One running reading, counted until it is dropped (also when the blocking task never runs).
    struct Slot;
    impl Drop for Slot {
        fn drop(&mut self) {
            RUNNING.fetch_sub(1, Ordering::AcqRel);
        }
    }
    let slot = Slot;
    if RUNNING.fetch_add(1, Ordering::AcqRel) >= MAX_RUNNING {
        drop(slot);
        eprintln!("model decider: skip busy");
        return;
    }
    let seen = Seen::of(frame);
    let last_loaded = app.config.maint.last_loaded();
    drop(tokio::spawn(async move {
        let _ = tokio::task::spawn_blocking(move || {
            let roles = crate::auto_roles_routes::read_roles(&user_dir);
            let state = match table() {
                Ok(t) => TableState::Ready(t),
                Err(e) => TableState::Malformed(*e),
            };
            let line = read(&seen, &roles, last_loaded.as_deref(), state);
            drop(slot);
            eprintln!("model decider: {line}");
        })
        .await;
    }));
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    const FAST: &str = "gemma-4-E4B-it-qat-UD-Q4_K_XL";
    const SMART: &str = "Qwen3.8-27B-V3.1-UD-Q4_K_XL";

    fn frame(message: &str, role: &str, auto: bool, local: bool) -> JValue {
        JValue::obj([
            ("auto", JValue::Bool(auto)),
            ("role", JValue::from(role)),
            ("turn", JValue::obj([("message", JValue::from(message))])),
            (
                "provider",
                JValue::obj([("localEngine", JValue::Bool(local))]),
            ),
            (
                "messages",
                JValue::Arr(vec![
                    JValue::obj([
                        ("role", JValue::from("system")),
                        ("content", JValue::from("s")),
                    ]),
                    JValue::obj([
                        ("role", JValue::from("user")),
                        ("content", JValue::from(message)),
                    ]),
                ]),
            ),
        ])
    }

    fn roles() -> JValue {
        JValue::obj([("fast", JValue::from(FAST)), ("smart", JValue::from(SMART))])
    }

    fn line(frame: &JValue, roles: &JValue, loaded: Option<&str>) -> String {
        let table = table().as_ref().unwrap();
        read(&Seen::of(frame), roles, loaded, TableState::Ready(table))
    }

    #[test]
    fn the_switch_is_off_unless_it_says_one() {
        assert_eq!(Switch::parse(None), Ok(Switch::Off));
        assert_eq!(Switch::parse(Some("")), Ok(Switch::Off));
        assert_eq!(Switch::parse(Some("0")), Ok(Switch::Off));
        assert_eq!(Switch::parse(Some(" 1 ")), Ok(Switch::Observe));
        for bad in ["true", "on", "shadow", "2"] {
            assert!(Switch::parse(Some(bad)).unwrap_err().contains(SWITCH));
        }
    }

    #[test]
    fn a_manual_turn_a_cloud_route_and_an_account_without_roles_are_skipped() {
        let r = roles();
        assert_eq!(
            line(&frame("hi", "fast", false, true), &r, None),
            "skip manual"
        );
        assert_eq!(
            line(&frame("hi", "fast", true, false), &r, None),
            "skip provider"
        );
        assert_eq!(
            line(&frame("hi", "fast", true, true), &JValue::Null, None),
            "skip roles"
        );
    }

    #[test]
    fn the_line_names_the_pick_and_whether_core_agrees_and_holds_no_text_of_the_turn() {
        let r = roles();
        let hard = "Prove that zebracanary sums are even and derive the general rule step by step.";
        let l = line(&frame(hard, "fast", true, true), &r, Some(FAST));
        assert!(l.starts_with("pick=smart source=fit "), "{l}");
        assert!(l.ends_with(" core=fast agree=0"), "{l}");
        assert!(l.contains(" loaded=fast "), "{l}");
        assert!(!l.contains("zebracanary") && !l.contains("Prove"), "{l}");
        let l = line(
            &frame("Hi, how are you?", "fast", true, true),
            &r,
            Some(FAST),
        );
        assert!(l.starts_with("pick=fast "), "{l}");
        assert!(l.ends_with(" core=fast agree=1"), "{l}");
    }

    /// The frame's fields are read where the native executor reads them: every prepared frame core
    /// recorded for the executor's own tests gives the same message, flags and gate here.
    #[test]
    fn the_frame_is_read_as_the_native_executor_reads_it() {
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../crates/chat-turn/tests/fixtures/node-turns.v1.json"
        ))
        .unwrap();
        let recorded = js_json::wtf16::parse(&text).unwrap();
        let JValue::Arr(cases) = recorded.get("cases") else {
            panic!("no recorded cases");
        };
        let mut frames = 0;
        for case in cases {
            let frame = case.get("handoff").get("prepared");
            let Ok(p) = chat_turn::prepared::Prepared::read(frame) else {
                continue;
            };
            frames += 1;
            let seen = Seen::of(frame);
            assert!(p.message.starts_with(&seen.message));
            assert_eq!(seen.message.len(), p.message.len().min(seen.message.len()));
            assert!(!p.message.is_empty() && !seen.message.is_empty());
            assert_eq!(seen.auto, p.auto);
            assert_eq!(seen.local_engine, p.provider.local_engine);
            assert_eq!(seen.needs_tools, p.gate_tool.is_some());
            assert_eq!(seen.core.map(str::to_string), p.role.filter(|_| p.auto));
        }
        assert!(frames >= 10, "{frames} recorded frames read");
    }

    #[test]
    fn a_compaction_is_skipped() {
        let mut f = frame("hi", "fast", true, true);
        if let JValue::Obj(fields) = &mut f {
            for (k, v) in fields.iter_mut() {
                if k == "turn" {
                    *v = JValue::obj([
                        ("message", JValue::from("hi")),
                        ("compactOnly", JValue::Bool(true)),
                    ]);
                }
            }
        }
        assert_eq!(line(&f, &roles(), None), "skip compact");
    }

    #[test]
    fn a_refused_table_gives_no_pick() {
        let f = frame("Hi, how are you?", "fast", true, true);
        let l = read(
            &Seen::of(&f),
            &roles(),
            None,
            TableState::Malformed(TableError::NotJson),
        );
        assert!(
            l.starts_with("pick=- source=fallback reason=table-malformed "),
            "{l}"
        );
        assert!(l.ends_with(" core=fast agree=-"), "{l}");
    }

    #[test]
    fn an_image_part_and_a_required_tool_are_read_from_the_frame() {
        let mut f = frame("What is in this picture?", "smart", true, true);
        if let JValue::Obj(fields) = &mut f {
            for (k, v) in fields.iter_mut() {
                if k == "messages" {
                    *v = JValue::Arr(vec![JValue::obj([
                        ("role", JValue::from("user")),
                        (
                            "content",
                            JValue::Arr(vec![JValue::obj([("type", JValue::from("image_url"))])]),
                        ),
                    ])]);
                }
            }
            fields.push((
                "gate".to_string(),
                JValue::obj([("tool", JValue::from("calendar_read"))]),
            ));
        }
        let l = line(&f, &roles(), None);
        assert!(l.contains(" images=1 tools=1 "), "{l}");
        assert!(l.contains("reason=no-vision-model"), "{l}");
    }

    #[test]
    fn text_parts_are_not_images_and_only_the_start_of_a_long_message_is_kept() {
        let mut f = frame("hi", "fast", true, true);
        if let JValue::Obj(fields) = &mut f {
            for (k, v) in fields.iter_mut() {
                if k == "messages" {
                    *v = JValue::Arr(vec![JValue::obj([
                        ("role", JValue::from("user")),
                        (
                            "content",
                            JValue::Arr(vec![JValue::obj([
                                ("type", JValue::from("text")),
                                ("text", JValue::from("hello there")),
                            ])]),
                        ),
                    ])]);
                }
            }
        }
        let seen = Seen::of(&f);
        assert!(!seen.has_images);
        // "user" + "text" + "hello there"
        assert_eq!(seen.prompt_bytes, 4 + 4 + 11);
        let long = "é".repeat(model_decider::classify::SCAN_BYTES);
        let seen = Seen::of(&frame(&long, "fast", true, true));
        assert!(seen.message.len() <= model_decider::classify::SCAN_BYTES);
        assert!(seen.message.chars().all(|c| c == 'é'));
        // The whole history still counts towards the prompt's size.
        assert!(seen.prompt_bytes > long.len());
    }
}
