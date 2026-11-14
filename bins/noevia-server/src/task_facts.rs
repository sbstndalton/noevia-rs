//! The front's own answer to core's task facts bridge (`POST /internal/tasks/facts`,
//! core server/rust-task-facts.cjs) for a surface the front already runs, behind
//! `NOEVIA_RUST_TASK_FACTS`, which is off by default: unset (or any value but `shadow` and `rust`),
//! every Code and Browser read and action asks core exactly as before.
//!
//! **What the bridge still answers once the front runs the tasks.** With `NOEVIA_CODE_EXECUTOR=rust`
//! (Code) or `NOEVIA_RUST_BROWSER=1` (Browser), core's bridge opens no store and keeps no approvals for
//! that surface: its answer is only the flag (`{enabled: false}`), the role (`{enabled: true}` for a
//! member) and, for an administrator, `{enabled: true, owner: 'front'}`. All three come from facts the
//! front can read itself:
//!
//! - the flag is core features.cjs `enabled(name)` for `codeHarness` / `browserExecutor`: the env value
//!   (read once at start, as features.cjs reads it at its construction), else the typed admin setting
//!   (`feature:<name>`, then the declared legacy row), else the catalog default; neither flag needs a
//!   restart, so the current value is the one that counts;
//! - `browserExecutor`'s availability, which features.cjs fixes at its construction: while the front runs
//!   Browser tasks it is rust-browser-executor.cjs `nativeBrowserReason`, i.e. `NOEVIA_BROWSER_ENGINE` is
//!   set and not blank after ECMAScript `trim` (that exact rule, not Rust's `str::trim`: U+FEFF counts as
//!   blank in both places); `codeHarness` has no runtime availability;
//! - the role is the caller's own administrator bit, which the front already sends to core.
//!
//! **What stays core's.** A surface the front does not run (its executor switch off) always asks core:
//! the facts then hold core's in-memory approval cards and its journal recovery, which only core has.
//!
//! **Failure.** core answers 503 ("Task facts are unavailable.") when its settings read throws, and the
//! front turns any answer but a well-formed 200 into its own 503. The native read keeps that: a settings
//! store that cannot be opened or read is [`Decision::Unavailable`] (the reads' 503), never "off", even
//! when the env sets the flag (features.cjs `enabled` needs its store context in every case).
//! (The start path's code_routes.rs `feature` reads an unreadable setting as off; the facts do not.)
//!
//! **Both processes must agree on who runs the surface.** `rust` trusts the front's own executor
//! switches (`NOEVIA_CODE_EXECUTOR`, `NOEVIA_RUST_BROWSER`); core's answer used to confirm them
//! (`owner: 'front'`). The web supervisor hands both processes the same environment; a front that
//! claims a surface core still runs would open journals beside a live core writer, so set `rust`
//! only on such a pairing (`shadow` shows a disagreement first: core then answers with its facts).
//!
//! **Modes.** `shadow` asks core as before, also works out the front's answer, and logs one
//! `tasks.facts_shadow` line when they differ (core's answer is used); `rust` answers from the front
//! and does not call core at all for an owned surface.
use crate::App;
use js_json::{wtf16, JValue};
use server_projects::task_journals::Surface;
use std::sync::Arc;

/// The switch.
pub const SWITCH: &str = "NOEVIA_RUST_TASK_FACTS";

/// Where the facts of a surface the front runs come from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// core's bridge, as before.
    #[default]
    Core,
    /// core's bridge, compared with the front's own answer (core's is used).
    Shadow,
    /// the front's own answer.
    Rust,
}

impl Mode {
    pub fn parse(raw: Option<&str>) -> Mode {
        match raw {
            Some("shadow") => Mode::Shadow,
            Some("rust") => Mode::Rust,
            _ => Mode::Core,
        }
    }
}

/// The switch and the one environment fact the answer needs (read once at start).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub mode: Mode,
    /// rust-browser-executor.cjs `nativeBrowserReason(env) === null`: `NOEVIA_BROWSER_ENGINE` is set
    /// and not blank after ECMAScript `String.prototype.trim`.
    pub browser_engine: bool,
}

impl Settings {
    pub fn from_lookup(get: &impl Fn(&str) -> Option<String>) -> Settings {
        Settings {
            mode: Mode::parse(get(SWITCH).as_deref()),
            browser_engine: get(crate::browser_routes::ENGINE).is_some_and(|raw| !js_blank(&raw)),
        }
    }
}

/// `String(raw).trim() === ''` in JS: blank after ECMAScript trim (WhiteSpace and LineTerminator,
/// U+FEFF included).
pub fn js_blank(raw: &str) -> bool {
    let units: Vec<u16> = raw.encode_utf16().collect();
    policy_leaves::js_trim(&units).is_empty()
}

/// The facts bridge's answer for one owned surface, as the reads and actions use it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// `{enabled: false}`: the reads' 404.
    Off,
    /// `{enabled: true}` for a member: the reads' 403.
    Member,
    /// `{enabled: true, owner: 'front'}` for an administrator.
    Front,
    /// core's 503: the flag could not be read.
    Unavailable,
}

/// What one decision reads: the surface, the caller's role, and the flag's selected value
/// (`Err` when the settings store could not be read; `Ok(None)`: no typed row, the default).
#[derive(Clone, Copy, Debug)]
pub struct Inputs {
    pub surface: Surface,
    pub admin: bool,
    /// The flag's env value (features.cjs `parseEnv` at the front's start).
    pub env: Option<bool>,
    /// The typed admin setting (canonical row, then the legacy one).
    pub stored: Result<Option<bool>, ()>,
    /// [`Settings::browser_engine`].
    pub browser_engine: bool,
}

/// The catalog flag behind a surface.
pub fn flag_of(surface: Surface) -> server_features::Feature {
    match surface {
        Surface::Code => server_features::Feature::CodeHarness,
        Surface::Browser => server_features::Feature::BrowserExecutor,
    }
}

/// core rust-task-facts.cjs `handle` for an owned surface, after its body checks: the flag first
/// (`features.enabled`), then the role, then `owner: 'front'`.
pub fn decide(i: Inputs) -> Decision {
    let feature = flag_of(i.surface);
    // features.cjs `enabled` runs inside `live()`, which throws (core's 503) when the settings store
    // is not there, whatever the env says; with it there, `selected` lets the env value win.
    let Ok(stored) = i.stored else {
        return Decision::Unavailable;
    };
    let stored = if i.env.is_some() { None } else { stored };
    let availability = match i.surface {
        // rust-browser-executor.cjs: the front's engine decides while the front runs Browser tasks.
        Surface::Browser if i.browser_engine => server_features::Availability::Available,
        Surface::Browser => server_features::Availability::Unavailable,
        // codeHarness is a static flag: no runtime availability.
        Surface::Code => server_features::Availability::Unknown,
    };
    let text = stored.map(|on| if on { "true" } else { "false" });
    let enabled =
        server_features::evaluate_with_context(feature, i.env, text, availability, None).enabled;
    match (enabled, i.admin) {
        (false, _) => Decision::Off,
        (true, false) => Decision::Member,
        (true, true) => Decision::Front,
    }
}

/// core's answer as the front reads it (task_routes.rs `facts`), reduced to a [`Decision`] for an
/// owned surface; `None` for an answer that is not one of the three owned shapes.
pub fn core_decision(status: u16, body: &[u8], admin: bool) -> Option<Decision> {
    if status == 503 {
        return Some(Decision::Unavailable);
    }
    if status != 200 {
        return None;
    }
    let parsed = wtf16::parse(&String::from_utf8_lossy(body)).ok()?;
    match parsed.get("enabled") {
        JValue::Bool(false) => Some(Decision::Off),
        JValue::Bool(true) if admin && parsed.get("owner").as_str() == Some("front") => {
            Some(Decision::Front)
        }
        JValue::Bool(true) if !admin => Some(Decision::Member),
        _ => None,
    }
}

/// The `tasks.facts_shadow` line: only names, the surface and the two answers (never a user id).
pub fn shadow_line(surface: Surface, core: Option<&Decision>, front: &Decision) -> String {
    let name = |d: Option<&Decision>| match d {
        Some(Decision::Off) => "off",
        Some(Decision::Member) => "member",
        Some(Decision::Front) => "front",
        Some(Decision::Unavailable) => "unavailable",
        None => "other",
    };
    let entry = JValue::obj([
        ("event", JValue::from("tasks.facts_shadow")),
        ("surface", JValue::from(surface.kind())),
        ("core", JValue::from(name(core))),
        ("front", JValue::from(name(Some(front)))),
    ]);
    format!("[tasks] {}", wtf16::stringify(&entry).unwrap_or_default())
}

/// Whether the front runs this surface's tasks itself (`NOEVIA_CODE_EXECUTOR=rust`,
/// `NOEVIA_RUST_BROWSER=1`): only then does core's bridge answer with the flag alone.
pub fn owned(app: &App, surface: Surface) -> bool {
    match surface {
        Surface::Code => app.config.code.executor,
        Surface::Browser => app.config.browser.executor,
    }
}

/// The flag's env value and its typed setting read now (blocking: the settings store). The store not
/// opening or not reading is `Err`. The setting is read even with an env value, as features.cjs's
/// `live()` needs its store for every `enabled`.
pub fn read_flag(app: &App, surface: Surface) -> (Option<bool>, Result<Option<bool>, ()>) {
    let feature = flag_of(surface);
    let env = server_features::Feature::ALL
        .iter()
        .position(|f| *f == feature)
        .and_then(|i| app.config.feature_context_env.get(i).copied().flatten());
    let stored = app.writes.writer().map_err(|_| ()).and_then(|w| {
        w.read(|r| server_account::feature_context::startup::selected(r, feature))
            .map_err(|_| ())
    });
    (env, stored)
}

/// The front's own decision for an owned surface.
pub async fn native(app: &Arc<App>, surface: Surface, admin: bool) -> Decision {
    let reader = Arc::clone(app);
    let (env, stored) = tokio::task::spawn_blocking(move || read_flag(&reader, surface))
        .await
        .unwrap_or((None, Err(())));
    decide(Inputs {
        surface,
        admin,
        env,
        stored,
        browser_engine: app.config.task_facts.browser_engine,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn inputs(surface: Surface, admin: bool) -> Inputs {
        Inputs {
            surface,
            admin,
            env: None,
            stored: Ok(None),
            browser_engine: true,
        }
    }

    #[test]
    fn switch_values() {
        assert_eq!(Mode::parse(None), Mode::Core);
        assert_eq!(Mode::parse(Some("")), Mode::Core);
        assert_eq!(Mode::parse(Some("1")), Mode::Core);
        assert_eq!(Mode::parse(Some("RUST")), Mode::Core);
        assert_eq!(Mode::parse(Some(" rust")), Mode::Core);
        assert_eq!(Mode::parse(Some("shadow")), Mode::Shadow);
        assert_eq!(Mode::parse(Some("rust")), Mode::Rust);
    }

    #[test]
    fn browser_engine_uses_the_ecmascript_trim() {
        for (raw, set) in [
            ("http://127.0.0.1:9222", true),
            ("  ws://x ", true),
            ("", false),
            ("   ", false),
            ("\t\n\r\u{b}\u{c}", false),
            ("\u{feff}", false),
            ("\u{a0}\u{2028}\u{2029}\u{3000}", false),
            // U+0085 is not ECMAScript whitespace (Rust's trim removes it).
            ("\u{85}", true),
            ("\u{200b}", true),
        ] {
            let s = Settings::from_lookup(&|k: &str| {
                (k == crate::browser_routes::ENGINE).then(|| raw.to_string())
            });
            assert_eq!(s.browser_engine, set, "{raw:?}");
        }
        assert!(!Settings::from_lookup(&|_: &str| None).browser_engine);
    }

    #[test]
    fn default_is_off_for_both() {
        for surface in [Surface::Code, Surface::Browser] {
            for admin in [false, true] {
                assert_eq!(decide(inputs(surface, admin)), Decision::Off);
            }
        }
    }

    #[test]
    fn stored_on_then_role() {
        for surface in [Surface::Code, Surface::Browser] {
            let mut i = inputs(surface, false);
            i.stored = Ok(Some(true));
            assert_eq!(decide(i), Decision::Member);
            i.admin = true;
            assert_eq!(decide(i), Decision::Front);
            i.stored = Ok(Some(false));
            assert_eq!(decide(i), Decision::Off);
        }
    }

    #[test]
    fn env_wins_over_the_setting_but_not_over_a_missing_store() {
        for surface in [Surface::Code, Surface::Browser] {
            let mut i = inputs(surface, true);
            i.env = Some(true);
            i.stored = Err(());
            assert_eq!(decide(i), Decision::Unavailable, "env on, store broken");
            i.stored = Ok(Some(false));
            assert_eq!(decide(i), Decision::Front, "env on beats a saved off");
            i.env = Some(false);
            i.stored = Ok(Some(true));
            assert_eq!(decide(i), Decision::Off, "env off beats a saved on");
        }
    }

    #[test]
    fn unreadable_settings_are_core_503_not_off() {
        for surface in [Surface::Code, Surface::Browser] {
            for admin in [false, true] {
                let mut i = inputs(surface, admin);
                i.stored = Err(());
                assert_eq!(decide(i), Decision::Unavailable);
            }
        }
    }

    #[test]
    fn browser_without_engine_is_off_even_when_on() {
        let mut i = inputs(Surface::Browser, true);
        i.stored = Ok(Some(true));
        i.browser_engine = false;
        assert_eq!(decide(i), Decision::Off);
        i.env = Some(true);
        assert_eq!(decide(i), Decision::Off);
        // Code has no such check.
        let mut c = inputs(Surface::Code, true);
        c.stored = Ok(Some(true));
        c.browser_engine = false;
        assert_eq!(decide(c), Decision::Front);
    }

    #[test]
    fn core_answers_reduce_to_decisions() {
        assert_eq!(
            core_decision(200, br#"{"enabled":false}"#, true),
            Some(Decision::Off)
        );
        assert_eq!(
            core_decision(200, br#"{"enabled":false}"#, false),
            Some(Decision::Off)
        );
        assert_eq!(
            core_decision(200, br#"{"enabled":true}"#, false),
            Some(Decision::Member)
        );
        assert_eq!(
            core_decision(200, br#"{"enabled":true,"owner":"front"}"#, true),
            Some(Decision::Front)
        );
        assert_eq!(
            core_decision(503, br#"{"error":"Task facts are unavailable."}"#, true),
            Some(Decision::Unavailable)
        );
        // core's own facts (not owned) or an odd shape: not one of the owned answers.
        assert_eq!(core_decision(200, br#"{"enabled":true,"facts":{}}"#, true), None);
        assert_eq!(core_decision(200, br#"{"enabled":true}"#, true), None);
        assert_eq!(core_decision(200, b"nope", true), None);
        assert_eq!(core_decision(400, br#"{"enabled":false}"#, true), None);
    }

    #[test]
    fn shadow_line_names_only() {
        let line = shadow_line(Surface::Browser, Some(&Decision::Off), &Decision::Front);
        assert_eq!(
            line,
            r#"[tasks] {"event":"tasks.facts_shadow","surface":"browser","core":"off","front":"front"}"#
        );
        let line = shadow_line(Surface::Code, None, &Decision::Unavailable);
        assert!(line.contains(r#""core":"other""#), "{line}");
    }
}
