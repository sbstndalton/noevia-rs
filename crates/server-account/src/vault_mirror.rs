//! `GET|PUT /api/chat-vault-mirror/preferences` (sbstndalton/noevia#2190 round 3), ported from core
//! routes/chat-vault-mirror.cjs and chat-vault-mirror.cjs `readPreferences`/`writePreferences`:
//! "Mirror chats to Diary", the signed-in account's own setting. Rust is the only writer of
//! `users/<id>/chat-vault-mirror.json`; Node's mirror reads it on every use (`readPreferences`).
//!
//! Node answered a PUT that turned the mirror on (while it is available) by scheduling the
//! account's mirror at once. The mirror's schedule is this process's now (`chat-mirror-sched`,
//! wired in bins/noevia-server chat_mirror.rs), so a save here that turns it on calls the nudge
//! hook the server installs, which runs that account's mirror pass immediately. The pass's work
//! (still Node's) applies its own `enabled(userId)` gate before it writes anything, as before.
//!
//! Order follows core: the session gate, 405 for other methods, the body (PUT only: 1 MiB 413,
//! `invalid JSON` 400), the validation (`enabled must be true or false`), then the save with its
//! `chat-vault-mirror.preferences` audit row (actor = target, `{"enabled":…}`) under the same
//! IMMEDIATE writer fence as the account routes. `available` is Node's `vaultMirrorAvailable`:
//! the chatFraming feature as Node's `features.enabled` answers it, and the account's Diary add-on.
use crate::{files, Account, Fault, Outcome, Reply, Request, BODY_LIMIT};
use js_json::JValue;
use server_auth::Identity;
use server_features::Feature;
use server_store::{json, Reader, StoreError};
use std::path::Path;
use std::sync::OnceLock;

pub const PATH: &str = "/api/chat-vault-mirror/preferences";
const FILE: &str = "chat-vault-mirror.json";
const INVALID: &str = "enabled must be true or false";

/// `readPreferences(dir)`: `{enabled: data?.enabled === true}`; a missing or unreadable file is off.
fn read(dir: &Path) -> bool {
    std::fs::read(dir.join(FILE))
        .ok()
        .and_then(|bytes| {
            crate::framing_preferences::project_booleans(
                &String::from_utf8_lossy(&bytes),
                &["enabled"],
            )
            .ok()
        })
        .is_some_and(|v| v.get("enabled") == &JValue::Bool(true))
}

/// The PUT body as Node's `readJson` gives it to `writePreferences`: only a literal boolean
/// `enabled` counts; `{}` for an empty body.
fn body(req: &Request) -> Result<JValue, Outcome> {
    if req.body.over || req.body.bytes.len() > BODY_LIMIT {
        return Err(Reply::error(413, "Request exceeds size limit").into());
    }
    let raw = String::from_utf8_lossy(&req.body.bytes);
    let text = if raw.is_empty() { "{}" } else { raw.as_ref() };
    crate::framing_preferences::project_booleans(text, &["enabled"])
        .map_err(|()| Reply::error(400, "invalid JSON").into())
}

/// Node's `vaultMirrorAvailable(userId)`: `features.enabled('chatFraming') && diaryEnabled(userId)`,
/// in that order. `Err` is Node's throw from `features.enabled` while the feature runtime context
/// is unavailable (its 503, answered by the route's catch with the message only).
fn available(acct: &Account, reader: &Reader<'_>, user: &str) -> Result<bool, StoreError> {
    let Some(controller) = acct.feature_context.as_ref() else {
        return Err(StoreError::NotReady("feature context".into()));
    };
    let view = controller.view(reader)?;
    if !crate::features::evaluate(reader, &view, Feature::ChatFraming)?.enabled {
        return Ok(false);
    }
    Ok(reader
        .row(
            "SELECT diary_enabled FROM user_features WHERE user_id=?1",
            [user],
            |r| r.get::<_, Option<i64>>(0),
        )?
        .flatten()
        .is_some_and(|v| v != 0))
}

/// `features.enabled(name)` as Node's read-only features answer it; `Err` is its throw while the
/// feature runtime context is unavailable.
fn feature_on(acct: &Account, reader: &Reader<'_>, feature: Feature) -> Result<bool, StoreError> {
    let Some(controller) = acct.feature_context.as_ref() else {
        return Err(StoreError::NotReady("feature context".into()));
    };
    let view = controller.view(reader)?;
    Ok(crate::features::evaluate(reader, &view, feature)?.enabled)
}

/// The chat brain's gates (#742) as core's index.cjs composes them for `createBrainRunner` and
/// `createBrainBuilder`, for the brain build the front runs (bins/noevia-server chat_brain_front.rs,
/// council p26-1). Each is one read transaction; `Err` is core's throw from `features.enabled`.
impl Account {
    /// The runner's `enabled(userId)`: `features.enabled('framingReasoner') &&
    /// vaultMirrorAvailable(userId) && readPreferences(dir).enabled`, in that order (each `&&` stops
    /// at the first false, as in core).
    pub fn brain_runner_enabled(&self, user: &str) -> Result<bool, StoreError> {
        self.writer.read(|reader| {
            if !feature_on(self, reader, Feature::FramingReasoner)? {
                return Ok(false);
            }
            if !available(self, reader, user)? {
                return Ok(false);
            }
            let dir = files::user_dir(self, user)
                .map_err(|_| StoreError::NotReady("account directory".into()))?;
            Ok(read(&dir))
        })
    }

    /// The builder's `enabled()`: `features.enabled('framingReasoner') && features.enabled('chatFraming')`.
    pub fn brain_builder_enabled(&self) -> Result<bool, StoreError> {
        self.writer.read(|reader| {
            Ok(feature_on(self, reader, Feature::FramingReasoner)?
                && feature_on(self, reader, Feature::ChatFraming)?)
        })
    }
}

fn context_unavailable() -> Outcome {
    Reply::error(503, "Feature runtime context is unavailable.").into()
}

/// Called with the data directory and the account when a save turns the mirror on, so the
/// process's chat mirror scheduler runs that account's mirror at once.
pub type NudgeHook = Box<dyn Fn(&Path, &str) + Send + Sync>;

static NUDGE_HOOK: OnceLock<NudgeHook> = OnceLock::new();

/// Installs the hook once at start (the chat mirror scheduler); a second call is ignored.
pub fn set_nudge_hook(hook: NudgeHook) {
    let _ = NUDGE_HOOK.set(hook);
}

/// Tells the mirror scheduler that `user` turned the mirror on. In process and best effort: with
/// no scheduler installed nothing happens (the mirror still runs on its next scheduled pass).
fn nudge(data_dir: &Path, user: &str) {
    if let Some(hook) = NUDGE_HOOK.get() {
        hook(data_dir, user);
    }
}

fn view(enabled: bool, available: bool) -> JValue {
    JValue::obj([
        ("enabled", JValue::Bool(enabled)),
        ("available", JValue::Bool(available)),
    ])
}

pub(crate) fn handle(
    acct: &Account,
    req: &Request,
    authn: &Identity,
    current_time: &dyn Fn() -> i64,
) -> Result<Option<Outcome>, Fault> {
    if req.path != PATH {
        return Ok(None);
    }
    if !matches!(req.method.as_str(), "GET" | "PUT") {
        return Ok(Some(Reply::error(405, "method not allowed").into()));
    }
    let dir = files::user_dir(acct, &authn.user.id)?;
    let put = if req.method == "PUT" {
        match body(req) {
            Ok(b) => Some(b),
            Err(o) => return Ok(Some(o)),
        }
    } else {
        None
    };
    let mut turned_on = false;
    let result = acct.writer.write(|tx| {
        let reader = tx.reader();
        let current = match acct
            .auth
            .gate_in(&reader, &req.creds, &req.path, current_time())?
        {
            Ok(current) if current.user.id == authn.user.id => current,
            Ok(_) => {
                return Ok(Ok(crate::framing_preferences::refusal(
                    server_auth::identity::Refusal::Unauthorized,
                )))
            }
            Err(why) => return Ok(Ok(crate::framing_preferences::refusal(why))),
        };
        if let Err(error) = crate::framing_preferences::ensure_workspace(acct, &current, &dir) {
            return Ok(Err(error));
        }
        if let Err(why) = acct
            .auth
            .gate_in(&reader, &req.creds, &req.path, current_time())?
        {
            return Ok(Ok(crate::framing_preferences::refusal(why)));
        }
        let user = current.user.id.as_str();
        let Some(put) = put.as_ref() else {
            let on = read(&dir);
            return Ok(Ok(match available(acct, &reader, user) {
                Ok(open) => Reply::json(200, &view(on, open)).into(),
                Err(_) => context_unavailable(),
            }));
        };
        let JValue::Bool(enabled) = put.get("enabled") else {
            return Ok(Ok(Reply::error(400, INVALID).into()));
        };
        let record = JValue::obj([("enabled", JValue::Bool(*enabled))]);
        let text =
            js_json::stringify(&record).ok_or_else(|| StoreError::NotReady("json".into()))?;
        if json::write_owned_text(&dir, FILE, &text, acct.switch).is_err() {
            return Ok(Ok(Reply::error(400, "Invalid mirror preferences").into()));
        }
        crate::users::audit(
            tx,
            "chat-vault-mirror.preferences",
            Some(user),
            Some(user),
            &record,
            current_time(),
        )?;
        // Node saved and audited before it asked for `available`: a refusal there still commits.
        let Ok(open) = available(acct, &reader, user) else {
            return Ok(Ok(context_unavailable()));
        };
        turned_on = *enabled && open;
        Ok(Ok(Reply::json(200, &view(*enabled, open)).into()))
    })?;
    if turned_on {
        nudge(&acct.settings.data_dir, &authn.user.id);
    }
    result.map(Some)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn read_is_core_read_preferences() {
        let d = tempfile::tempdir().unwrap();
        assert!(!read(d.path()));
        for (text, on) in [
            (r#"{"enabled":true}"#, true),
            (r#"{"enabled":false}"#, false),
            (r#"{"enabled":"true"}"#, false),
            (r#"{"enabled":1}"#, false),
            ("not json", false),
            ("[true]", false),
            (r#"{"x":{"enabled":true}}"#, false),
        ] {
            std::fs::write(d.path().join(FILE), text).unwrap();
            assert_eq!(read(d.path()), on, "{text}");
        }
    }

    #[test]
    fn the_nudge_hook_is_called_with_the_data_dir_and_account() {
        use std::sync::Mutex;
        static SEEN: Mutex<Vec<(std::path::PathBuf, String)>> = Mutex::new(Vec::new());
        set_nudge_hook(Box::new(|dir, user| {
            SEEN.lock()
                .unwrap_or_else(|p| p.into_inner())
                .push((dir.to_path_buf(), user.to_string()));
        }));
        // A second install is ignored: the first hook stays.
        set_nudge_hook(Box::new(|_, _| {}));
        nudge(Path::new("/data"), "a");
        let seen = SEEN.lock().unwrap_or_else(|p| p.into_inner()).clone();
        assert_eq!(
            seen,
            vec![(std::path::PathBuf::from("/data"), "a".to_string())]
        );
    }
}
