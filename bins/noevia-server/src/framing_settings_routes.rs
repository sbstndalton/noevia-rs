//! `GET` and `PUT /api/admin/framing-settings` (chat framing, core routes/chat-framing.cjs with
//! server/chat-framing.cjs `createFramingSettings`): the two model roles and the brain-context
//! budget, kept in the `framing:roles` settings row, with one audit row per save. Behind
//! `NOEVIA_RUST_FRAMING_SETTINGS=1`, off by default: unset, the path stays Node's and nothing here
//! runs (contracts/http/routes.toml). The gate, the administrator check and the method check run
//! in core's order, and a body is read only for a PUT.
//!
//! Node loads the row once at its start-up and keeps that copy for its chat-time readers, so a save
//! made here reaches them only after Node restarts. Flip the switch with that in mind.
use crate::{
    decision_settings_routes::{js_trim, read_body, BodyError},
    identity, reply, App,
};
use axum::{
    body::Body,
    http::{Method, Request, Response, StatusCode},
    response::IntoResponse,
};
use js_json::JValue;
use server_store::{rusqlite::types::Value, Reader, StoreError, WriteTx};
use std::sync::Arc;

pub const PATH: &str = "/api/admin/framing-settings";
/// The switch: `1` answers the path in the front.
pub const SWITCH: &str = "NOEVIA_RUST_FRAMING_SETTINGS";
/// core `SETTINGS_KEY`; owned by Rust (server-store `OWNED_SETTING_KEYS`).
const KEY: &str = "framing:roles";
const ROLE_MAX: usize = 200;
const BRAIN_MIN: f64 = 0.0;
const BRAIN_MAX: f64 = 200_000.0;
const BRAIN_DEFAULT: f64 = 2_000.0;
const ROLE_MESSAGE: &str =
    "Enter a model id (letters, digits and . _ : / @ + -), or leave it empty for the default.";
const BRAIN_MESSAGE: &str = "brainContextChars must be a whole number from 0 to 200000.";
/// What core answers when its save throws without a status (a body that is not an object).
const INVALID: &str = "Invalid framing settings";
static UNDEFINED: JValue = JValue::Undefined;

pub async fn serve(app: &Arc<App>, req: Request<Body>) -> Response<Body> {
    let (parts, body) = req.into_parts();
    let creds = identity::creds_of(&parts);
    let layer = Arc::clone(&app.identity);
    let now = identity::now_ms();
    let id = match tokio::task::spawn_blocking(move || layer.gate_blocking(&creds, PATH, now)).await
    {
        Ok(Ok(id)) => id,
        Ok(Err(rejection)) => return rejection.into_response(),
        Err(_) => return identity::Rejection::Unavailable.into_response(),
    };
    if id.user.role != server_auth::Role::Admin {
        return reply::error(StatusCode::FORBIDDEN, "Administrator required", true);
    }
    let method = parts.method.clone();
    if method != Method::GET && method != Method::PUT {
        return reply::error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed", true);
    }
    let value = if method == Method::PUT {
        match read_value(body).await {
            Ok(value) => Some(value),
            Err(response) => return *response,
        }
    } else {
        None
    };
    let actor = id.user.id.clone();
    let app = Arc::clone(app);
    let result = tokio::task::spawn_blocking(
        move || -> Result<Result<JValue, &'static str>, StoreError> {
            match value {
                None => app
                    .identity
                    .store_blocking()?
                    .read(|r| Ok(Ok(view(&saved(r)?)))),
                Some(value) => app.writes.writer()?.write(|tx| {
                    let next = match validate(&value, &saved(&tx.reader())?) {
                        Ok(next) => next,
                        Err(message) => return Ok(Err(message)),
                    };
                    tx.set_setting(KEY, &js_json::stringify(&next).unwrap_or_default())?;
                    audit(tx, &actor, &next, now)?;
                    Ok(Ok(view(&next)))
                }),
            }
        },
    )
    .await;
    match result {
        Ok(Ok(Ok(view))) => reply::json_text(
            StatusCode::OK,
            js_json::stringify(&view).unwrap_or_default(),
            true,
        ),
        Ok(Ok(Err(message))) => reply::error(StatusCode::BAD_REQUEST, message, true),
        _ => reply::error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Framing settings unavailable",
            true,
        ),
    }
}

/// core http.cjs `readJson`: `{}` for an empty body, a 413 past 1 MiB, a 400 `invalid JSON` for
/// text that does not parse. A body that cannot be read at all is core's `Invalid framing settings`.
async fn read_value(body: Body) -> Result<JValue, Box<Response<Body>>> {
    match read_body(body).await {
        Ok(bytes) if bytes.is_empty() => Ok(JValue::Obj(Vec::new())),
        Ok(bytes) => js_json::parse(&String::from_utf8_lossy(&bytes))
            .map_err(|_| Box::new(reply::error(StatusCode::BAD_REQUEST, "invalid JSON", true))),
        Err(BodyError::TooLarge) => Err(Box::new(reply::error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Request exceeds size limit",
            true,
        ))),
        Err(BodyError::Failed) => Err(Box::new(reply::error(
            StatusCode::BAD_REQUEST,
            INVALID,
            true,
        ))),
    }
}

/// core `saved`: `JSON.parse(store.get(KEY) || 'null')`; a row that does not parse reads as null.
fn saved(reader: &Reader<'_>) -> Result<JValue, StoreError> {
    let text = reader.row("SELECT value FROM settings WHERE key=?1", [KEY], |row| {
        row.get::<_, Value>(0)
    })?;
    Ok(match text {
        Some(Value::Text(text)) => js_json::parse(&text).unwrap_or(JValue::Null),
        _ => JValue::Null,
    })
}

/// `value[key]` as JS reads a parsed object (the last duplicate wins); anything else is undefined.
fn field<'a>(value: &'a JValue, key: &str) -> &'a JValue {
    match value {
        JValue::Obj(items) => items
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map_or(&UNDEFINED, |(_, v)| v),
        _ => &UNDEFINED,
    }
}

/// `Number.isInteger(n) && n in 0..=200000`.
fn is_brain(n: f64) -> bool {
    n.fract() == 0.0 && (BRAIN_MIN..=BRAIN_MAX).contains(&n)
}

/// core `brainChars(saved?.brainContextChars)`: the saved whole number in range, else 2000.
fn saved_brain(saved: &JValue) -> f64 {
    match field(saved, "brainContextChars").as_num() {
        Some(n) if is_brain(n) => n,
        _ => BRAIN_DEFAULT,
    }
}

/// core `get()`: each role as saved (a falsy one reads as ''), and the saved budget.
fn view(saved: &JValue) -> JValue {
    let saved_role = |key: &str| {
        let v = field(saved, key);
        if v.truthy() {
            v.clone()
        } else {
            JValue::Str(String::new())
        }
    };
    JValue::obj([
        ("framingRouterModel", saved_role("framingRouterModel")),
        ("framingReasonerModel", saved_role("framingReasonerModel")),
        ("brainContextChars", JValue::Num(saved_brain(saved))),
    ])
}

/// One role of core `save`: null or missing is '', anything else must be a string that trims to a
/// model id (ASCII letters, digits and `._:/@+-`, at most 200).
fn role(value: &JValue, key: &str) -> Result<String, &'static str> {
    let raw = match field(value, key) {
        JValue::Undefined | JValue::Null => "",
        JValue::Str(s) => s.as_str(),
        _ => return Err(ROLE_MESSAGE),
    };
    let trimmed = js_trim(raw);
    let allowed = trimmed.len() <= ROLE_MAX
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:/@+-".contains(&b));
    if allowed {
        Ok(trimmed.to_string())
    } else {
        Err(ROLE_MESSAGE)
    }
}

/// core `save`: both roles, then the budget when the body gives one (absent keeps the saved one).
/// A truthy body that is not an object (a string, true, a non-zero number) throws inside core's
/// `in` check, which answers as invalid. The stored object keeps core's key order.
fn validate(value: &JValue, saved: &JValue) -> Result<JValue, &'static str> {
    let router = role(value, "framingRouterModel")?;
    let reasoner = role(value, "framingReasonerModel")?;
    if value.truthy() && !matches!(value, JValue::Obj(_) | JValue::Arr(_)) {
        return Err(INVALID);
    }
    let brain = match field(value, "brainContextChars") {
        JValue::Undefined => saved_brain(saved),
        given => match given.as_num() {
            Some(n) if is_brain(n) => n,
            _ => return Err(BRAIN_MESSAGE),
        },
    };
    Ok(JValue::obj([
        ("framingRouterModel", JValue::Str(router)),
        ("framingReasonerModel", JValue::Str(reasoner)),
        ("brainContextChars", JValue::Num(brain)),
    ]))
}

/// core auth.cjs `audit('framing.roles', actor, actor, next)`.
fn audit(tx: &WriteTx<'_>, actor: &str, detail: &JValue, now: i64) -> Result<(), StoreError> {
    tx.execute(
        "INSERT INTO audit_events(actor_user_id,target_user_id,action,detail,created_at) VALUES(?1,?1,'framing.roles',?2,?3)",
        server_store::rusqlite::params![actor, js_json::stringify(detail).unwrap_or_default(), now],
    )?;
    Ok(())
}
