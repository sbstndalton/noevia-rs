//! The model decider for handed-off Automatic turns (`crates/model-decider`).
//!
//! Core prepares the turn and names who chose its role in `route.source` (chat.cjs, auto-router.cjs,
//! system-one-router.cjs). When core's decision model chose in time (`decision_model`) or another
//! path kept core's pick, the decider reads the turn beside core's pick on a blocking thread (at
//! most [`MAX_RUNNING`] at a time, the rest skipped) and logs whether it agrees without delaying
//! the turn. When core's decision model did not choose (`decision_model_unavailable` or
//! `decision_model_timeout`), [`apply`] runs the decider and uses its pick for the turn.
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
//! Row 53: the decider's pick is USED, not only observed, when core says the decision model did not
//! choose: the prepared frame's `route.source` is `decision_model_unavailable` (not configured, not
//! loaded, unreachable) or `decision_model_timeout` (it missed core's sealed deadline). A manual pick
//! or a role pin (`manual`, `role_pin`) and every other source keep core's role; `decision_model`
//! keeps it too, with the verdict passed as the hint (as before). No table, no roles or no pick:
//! core's role stands. One line says what was chosen and why (`model decider: use|keep ...`, no text).
//!
//! Switch: `NOEVIA_RUST_MODEL_DECIDER` (config.rs): unset or `1` is on (the default); `0` is off
//! (core's pick runs, nothing is read or logged). Any other value, an empty one too, fails closed to
//! off with one log line that does not repeat the value. It only matters for turns
//! `NOEVIA_CHAT_EXECUTOR` sends to the native executor.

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

/// Whether handed-off Automatic turns are read by the decider, and its pick used when core's decision model did not choose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Switch {
    Off,
    #[default]
    On,
}

impl Switch {
    /// `NOEVIA_RUST_MODEL_DECIDER`: unset or `1` is on, `0` is off. Anything else is off, and `false` says the value
    /// was not one of those (the caller logs one line; the value itself is never logged).
    pub fn parse(value: Option<&str>) -> (Switch, bool) {
        match value {
            None | Some("1") => (Switch::On, true),
            Some("0") => (Switch::Off, true),
            Some(_) => (Switch::Off, false),
        }
    }
}

/// Who chose the role of a turn (`route.source` of core's prepared frame, system-one-router.cjs `routeSource`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    DecisionModel,
    Unavailable,
    Timeout,
    Manual,
    RolePin,
    /// Anything else, a frame without the field included (core's role stands).
    Default,
}

impl Source {
    fn of(frame: &JValue) -> Source {
        match frame.get("route").get("source").as_str() {
            Some("decision_model") => Source::DecisionModel,
            Some("decision_model_unavailable") => Source::Unavailable,
            Some("decision_model_timeout") => Source::Timeout,
            Some("manual") => Source::Manual,
            Some("role_pin") => Source::RolePin,
            _ => Source::Default,
        }
    }
    /// Only these two hand the choice to the decider.
    fn falls_back(self) -> bool {
        matches!(self, Source::Unavailable | Source::Timeout)
    }
    fn code(self) -> &'static str {
        match self {
            Source::DecisionModel => "decision_model",
            Source::Unavailable => "decision_model_unavailable",
            Source::Timeout => "decision_model_timeout",
            Source::Manual => "manual",
            Source::RolePin => "role_pin",
            Source::Default => "default",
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
    /// Who chose core's role.
    source: Source,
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
            source: Source::of(frame),
        }
    }
}

/// The roles the decider chooses among: the ones the turn was prepared with when some role fell back to a
/// served model (the frame's `autoRoles`, #3505), else the account's file. A role whose saved model is gone
/// is never a candidate, so the pick is never a model the engine does not serve.
fn turn_roles(auto_roles: &JValue, file: impl FnOnce() -> JValue) -> JValue {
    match auto_roles {
        JValue::Obj(_) => auto_roles.clone(),
        _ => file(),
    }
}

/// The decision for one handed-off turn, or why none is read. `roles` is the account's `auto-roles.json` as core
/// reads it (`null` when none), `last_loaded` the model the front last saw loaded.
fn evaluate(
    seen: &Seen,
    roles: &JValue,
    last_loaded: Option<&str>,
    table: TableState<'_>,
) -> Result<model_decider::Decision, &'static str> {
    if !seen.auto {
        return Err("skip manual");
    }
    if seen.compact_only {
        return Err("skip compact");
    }
    // Only this machine's engine: a cloud route keeps its own model, and its rules are core's.
    if !seen.local_engine {
        return Err("skip provider");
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
        return Err("skip roles");
    }
    let candidates: Vec<Candidate<'_>> = models
        .iter()
        .map(|(role, hint, names)| Candidate {
            id: role,
            names,
            role: Some(*hint),
            // The roles are the turn's own (see [`turn_roles`]): a role whose model is gone has a served
            // model in its place, or core answered 409 before the hand-off.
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
        // Only pass core's role as a decision-model hint when core did not fall back;
        // on unavailable/timeout, core's role came from the legacy fallback, not the decision model.
        hint: if seen.source.falls_back() {
            None
        } else {
            match seen.core {
                Some("fast") => Some(Hint::Fast),
                Some("smart") => Some(Hint::Smart),
                Some("code") => Some(Hint::Code),
                _ => None,
            }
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
    Ok(decide(table, &request, &candidates))
}

/// The line for one handed-off turn (without the `model decider: ` prefix).
pub fn read(
    seen: &Seen,
    roles: &JValue,
    last_loaded: Option<&str>,
    table: TableState<'_>,
) -> String {
    let d = match evaluate(seen, roles, last_loaded, table) {
        Ok(d) => d,
        Err(skip) => return skip.into(),
    };
    let core = seen.core.unwrap_or("-");
    let agree = match d.pick.as_deref() {
        Some(pick) if pick == core => "1",
        Some(_) => "0",
        None => "-",
    };
    format!("{} core={core} agree={agree}", d.line())
}

/// What the decider chooses for a turn whose decision model did not choose: the role and its model, and the line.
/// `None` for the role keeps core's (a manual pick, a role pin, the decision model's own verdict, no table, no
/// roles, no pick, or the pick is core's role already).
pub fn choose(
    seen: &Seen,
    roles: &JValue,
    last_loaded: Option<&str>,
    table: TableState<'_>,
) -> (Option<(&'static str, String)>, String) {
    let src = seen.source.code();
    if !seen.source.falls_back() {
        return (None, format!("keep source={src}"));
    }
    let d = match evaluate(seen, roles, last_loaded, table) {
        Ok(d) => d,
        Err(skip) => return (None, format!("keep source={src} {skip}")),
    };
    let core = seen.core.unwrap_or("-");
    let line = d.line();
    let picked = d.pick.as_deref().and_then(|pick| {
        ROLES
            .iter()
            .map(|(role, _)| *role)
            .find(|role| *role == pick)
            .and_then(|role| {
                roles
                    .get(role)
                    .as_str()
                    .filter(|m| !m.is_empty())
                    .map(|m| (role, m.to_string()))
            })
    });
    match picked {
        Some((role, model)) if Some(role) != seen.core => (
            Some((role, model)),
            format!("use source={src} core={core} {line}"),
        ),
        _ => (None, format!("keep source={src} core={core} {line}")),
    }
}

/// Row 53: when core's decision model did not choose this turn, the decider's pick replaces core's role and model in
/// the prepared turn. Logs one line. Reads the account's roles file on a blocking thread; returns the turn unchanged
/// when the switch is off or nothing is picked.
pub(crate) async fn apply(
    app: &Arc<App>,
    user_dir: PathBuf,
    frame: &JValue,
    p: &mut chat_turn::prepared::Prepared,
) {
    if app.config.model_decider != Switch::On {
        return;
    }
    let seen = Seen::of(frame);
    if !seen.source.falls_back() {
        return;
    }
    let last_loaded = app.config.maint.last_loaded();
    let auto_roles = frame.get("autoRoles").clone();
    let done = tokio::task::spawn_blocking(move || {
        // noevia-rs#991: the server default fills the roles the account does not set.
        let roles = crate::auto_roles_routes::with_default(
            &user_dir,
            turn_roles(&auto_roles, || {
                crate::auto_roles_routes::read_roles(&user_dir)
            }),
        );
        let state = match table() {
            Ok(t) => TableState::Ready(t),
            Err(e) => TableState::Malformed(*e),
        };
        choose(&seen, &roles, last_loaded.as_deref(), state)
    })
    .await;
    let Ok((picked, line)) = done else {
        eprintln!("model decider: keep source=? failed");
        return;
    };
    eprintln!("model decider: {line}");
    if let Some((role, model)) = picked {
        p.role = Some(role.to_string());
        p.model = model;
    }
}

/// Reads the turn beside core's pick and logs the line, on a blocking thread; returns at once.
pub(crate) fn spawn(app: &Arc<App>, user_dir: PathBuf, frame: &JValue) {
    if app.config.model_decider != Switch::On || Source::of(frame).falls_back() {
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
    let auto_roles = frame.get("autoRoles").clone();
    drop(tokio::spawn(async move {
        let _ = tokio::task::spawn_blocking(move || {
            let roles = crate::auto_roles_routes::with_default(
                &user_dir,
                turn_roles(&auto_roles, || {
                    crate::auto_roles_routes::read_roles(&user_dir)
                }),
            );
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
    fn the_switch_is_on_when_unset_or_one_off_for_zero_and_off_for_anything_else() {
        assert_eq!(Switch::parse(None), (Switch::On, true));
        assert_eq!(Switch::parse(Some("1")), (Switch::On, true));
        assert_eq!(Switch::parse(Some("0")), (Switch::Off, true));
        for bad in ["", " 1 ", "true", "on", "shadow", "2"] {
            assert_eq!(Switch::parse(Some(bad)), (Switch::Off, false), "{bad:?}");
        }
    }

    fn with_source(mut f: JValue, source: &str) -> JValue {
        if let JValue::Obj(fields) = &mut f {
            fields.push((
                "route".to_string(),
                JValue::obj([("source", JValue::from(source))]),
            ));
        }
        f
    }

    fn choice(
        f: &JValue,
        roles: &JValue,
        state: TableState<'_>,
    ) -> (Option<(&'static str, String)>, String) {
        choose(&Seen::of(f), roles, Some(FAST), state)
    }

    const HARD: &str =
        "Prove that zebracanary sums are even and derive the general rule step by step.";

    #[test]
    fn the_pick_is_used_when_the_decision_model_is_unavailable_or_late() {
        let table = table().as_ref().unwrap();
        for src in ["decision_model_unavailable", "decision_model_timeout"] {
            let f = with_source(frame(HARD, "fast", true, true), src);
            let (picked, line) = choice(&f, &roles(), TableState::Ready(table));
            assert_eq!(picked, Some(("smart", SMART.to_string())), "{src}");
            assert!(
                line.starts_with(&format!("use source={src} core=fast pick=smart ")),
                "{line}"
            );
            assert!(
                !line.contains("zebracanary") && !line.contains("Prove"),
                "{line}"
            );
        }
    }

    #[test]
    fn the_decision_models_verdict_a_manual_pick_and_a_role_pin_keep_core_s_role() {
        let table = table().as_ref().unwrap();
        for src in [
            "decision_model",
            "manual",
            "role_pin",
            "default",
            "nonsense",
        ] {
            let f = with_source(frame(HARD, "fast", true, true), src);
            let (picked, line) = choice(&f, &roles(), TableState::Ready(table));
            assert_eq!(picked, None, "{src}");
            assert!(line.starts_with("keep source="), "{line}");
        }
        // A frame without the field is core's, too.
        let (picked, _) = choice(
            &frame(HARD, "fast", true, true),
            &roles(),
            TableState::Ready(table),
        );
        assert_eq!(picked, None);
    }

    #[test]
    fn fallback_does_not_pass_cores_role_as_a_decision_model_hint() {
        let table = table().as_ref().unwrap();
        let unsure = "Yesterday evening the copper lantern beside the wooden pier swayed gently.";
        let fb = with_source(
            frame(unsure, "fast", true, true),
            "decision_model_unavailable",
        );
        let (_, fb_line) = choice(&fb, &roles(), TableState::Ready(table));
        assert!(fb_line.contains(" hinted=0 "), "{fb_line}");
        let dm = with_source(frame(unsure, "fast", true, true), "decision_model");
        let dm_line = line(&dm, &roles(), Some(FAST));
        assert!(dm_line.contains(" hinted=1 "), "{dm_line}");
    }

    #[test]
    fn no_table_no_roles_no_local_engine_or_the_same_role_keep_core_s_role() {
        let table = table().as_ref().unwrap();
        let src = "decision_model_unavailable";
        let hard = with_source(frame(HARD, "fast", true, true), src);
        let (picked, line) = choice(&hard, &roles(), TableState::Malformed(TableError::NotJson));
        assert_eq!(picked, None);
        assert!(
            line.starts_with("keep source=decision_model_unavailable core=fast pick=-"),
            "{line}"
        );
        let (picked, line) = choice(&hard, &JValue::Null, TableState::Ready(table));
        assert_eq!(
            (picked, line.as_str()),
            (None, "keep source=decision_model_unavailable skip roles")
        );
        let cloud = with_source(frame(HARD, "fast", true, false), src);
        assert_eq!(choice(&cloud, &roles(), TableState::Ready(table)).0, None);
        let easy = with_source(frame("Hi, how are you?", "fast", true, true), src);
        let (picked, line) = choice(&easy, &roles(), TableState::Ready(table));
        assert_eq!(picked, None, "{line}");
        assert!(line.starts_with("keep source="), "{line}");
        let manual_turn = with_source(frame(HARD, "fast", false, true), src);
        assert_eq!(
            choice(&manual_turn, &roles(), TableState::Ready(table)).0,
            None
        );
    }

    /// #3505: the file still names a model the engine no longer serves (Smart's), and the table has measured it.
    /// The turn was prepared with the served model (Fast's) in its place; the decider chooses among those, so its
    /// pick is never the model that is gone. Both names are measured, as the table only picks measured models.
    #[test]
    fn a_role_that_fell_back_never_puts_the_gone_model_back() {
        let table = table().as_ref().unwrap();
        let file = roles(); // fast = FAST (served), smart = SMART (gone)
        let turn = JValue::obj([("fast", JValue::from(FAST)), ("smart", JValue::from(FAST))]);
        let f = with_source(
            frame(HARD, "fast", true, true),
            "decision_model_unavailable",
        );
        // Without the turn's roles the decider reads the file: its pick is the gone model.
        let from_file = turn_roles(&JValue::Null, || file.clone());
        assert_eq!(from_file, file);
        let (picked, _) = choice(&f, &from_file, TableState::Ready(table));
        assert_eq!(picked, Some(("smart", SMART.to_string())));
        // With them it picks the same role, on the served model.
        let from_turn = turn_roles(&turn, || file.clone());
        assert_eq!(from_turn, turn);
        let (picked, line) = choice(&f, &from_turn, TableState::Ready(table));
        assert_eq!(picked, Some(("smart", FAST.to_string())), "{line}");
        // A gone Creative the turn left out is not a candidate either.
        let no_creative = JValue::obj([
            ("fast", JValue::from(FAST)),
            ("smart", JValue::from(FAST)),
            ("creative", JValue::Null),
        ]);
        let (picked, line) = choice(&f, &no_creative, TableState::Ready(table));
        assert_eq!(picked.map(|(_, m)| m), Some(FAST.to_string()), "{line}");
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
