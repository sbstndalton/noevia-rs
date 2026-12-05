//! `POST /api/providers/test` (sbstndalton/noevia#2190 round 4), ported from core
//! routes/providers.cjs: probe an OpenAI-compatible endpoint's `/v1/models` before a provider is
//! saved, for any signed-in account. Permanent, no switch; Node refuses the route (core
//! rust-provider-test.cjs `RUST_PROVIDER_TEST_OWNED`), so the web supervisor pairs this front's
//! `rust-provider-test` capability with that Core. Every other method on the path stays Node's
//! (its `PUT|DELETE /api/providers/{id}` handler reads `test` as a provider id).
//!
//! Order and words follow core: the session gate (401/403/CSRF); the body (1 MiB, `invalid JSON`;
//! an empty body is `{}`); `valid baseUrl required` unless the trimmed address, trailing slashes
//! removed, starts with `http://` or `https://`; `baseUrl is too long` past 2048 UTF-16 units.
//!
//! Who may probe what (noevia-rs#934): a member only a row it may edit (its own private row), at
//! that row's stored origin; anything else is `403 administrator required`. An administrator may
//! probe any address the shared probe allows: a row it may edit at that row's origin as a stored
//! row (a public address included), any other address as typed (loopback, RFC1918 and the
//! registered machines' addresses only). Then the member-origin rule (core ssrf.cjs
//! `createEndpointApproved`: an administrator any http(s) origin without credentials, a member only
//! MEMBER_OUTBOUND_ORIGINS, read per request), then [`crate::provider_probe`].
//!
//! The key: the one typed (`String(body.apiKey || '')`), or, with none typed and a `providerId`,
//! that provider's stored key, only when the caller may edit that row (not the default or its
//! `lemonade` alias, not a sign-in-managed or `external` row, a shared row only for an
//! administrator), the key is real (not empty, not `local`) and the address has the stored row's
//! origin. The rows are read from disk on every request, as Node's workspace view merges them:
//! `shared-providers.json` first, then `users/<id>/providers.json` (a `lemonade` row read as the
//! default, the first of each id, the default and shared rows dropped); keys are `enc:v1`
//! (secrets.cjs `decrypt` without an account), an unreadable key reads as none.
//!
//! Outbound through [`crate::provider_probe`], as Node's `fetchJson(url, { headers, redirect:
//! 'error' }, 8000)`: `GET <baseUrl minus a trailing /v1>/v1/models` with `Content-Type:
//! application/json` and the bearer key, the name resolved once and every address checked, the
//! connection pinned to the checked addresses, no redirect followed (a 3xx is undici's `fetch
//! failed`), no environment proxy, 8 s for the whole exchange (`This operation was aborted`), an
//! 8 MiB reply cap (over it the probe failed: `provider returned <status>`). A 2xx answers `{ ok:
//! true, models }` (core `modelIdsFrom(body, 100)`), an address the policy refuses 400, anything
//! else 502 `{ error }`.
//!
//! One Node bug is fixed on the way: a `null` body answered 500 (`body.baseUrl` of null); here it
//! reads as an object without an address, as an array or a number already did:
//! `valid baseUrl required`.

use crate::provider_probe::{self, Probe, Refusal, Scope};
use crate::{identity, reply, App};
use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode};
use axum::response::IntoResponse;
use http_body_util::BodyExt;
use js_json::{wtf16, JValue};
use server_auth::secrets::SecretKeys;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use zeroize::Zeroizing;

pub const TEST: &str = "/api/providers/test";

const BODY_LIMIT: usize = 1024 * 1024;
const BODY_DEADLINE: Duration = Duration::from_secs(10);
/// #1209: provider addresses are short.
const MAX_BASE_URL: usize = 2048;
pub(crate) const MODELS_MAX: usize = 100;
/// core chatgpt-oauth.cjs `KIND`.
const CHATGPT_KIND: &str = "chatgpt-oauth";
pub(crate) const NOT_APPROVED: &str =
    "Provider origin is not approved for member connections; contact an administrator.";
/// noevia-rs#934: an address the shared probe's policy refuses.
pub(crate) const NOT_ALLOWED: &str = "This address cannot be checked from the server: only loopback, private network and registered machine addresses, or a saved provider's own address.";
/// undici's message, which Node passes on as `e.message`.
const FETCH_FAILED: &str = "fetch failed";

pub(crate) fn answer(status: StatusCode, body: &JValue) -> Response<Body> {
    reply::json_text(status, js_json::stringify(body).unwrap_or_default(), true)
}

pub(crate) fn error(status: u16, message: &str) -> Response<Body> {
    answer(
        StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
        &JValue::obj([("error", JValue::Str(message.into()))]),
    )
}

/// `String(v || '')`.
pub(crate) fn or_empty(v: &JValue) -> String {
    if v.truthy() {
        js_json::to_js_string(v).unwrap_or_default()
    } else {
        String::new()
    }
}

/// `s.trim().replace(/\/+$/, '')` (JavaScript's whitespace set).
pub(crate) fn trimmed_address(s: &str) -> String {
    s3_sign::js_trim(s).trim_end_matches('/').to_string()
}

pub(crate) fn http_prefixed(s: &str) -> bool {
    s.starts_with("http://") || s.starts_with("https://")
}

/// `new URL(url).origin`, or `None` when it does not parse.
pub(crate) fn origin_of(raw: &str) -> Option<String> {
    url::Url::parse(raw)
        .ok()
        .map(|u| u.origin().ascii_serialization())
}

/// core ssrf.cjs `createEndpointApproved()(authn, rawUrl)`.
pub(crate) fn endpoint_approved(admin: bool, raw: &str) -> bool {
    let Ok(u) = url::Url::parse(raw) else {
        return false;
    };
    if !matches!(u.scheme(), "http" | "https") || !u.username().is_empty() || u.password().is_some()
    {
        return false;
    }
    if admin {
        return true;
    }
    let origin = u.origin().ascii_serialization();
    std::env::var("MEMBER_OUTBOUND_ORIGINS")
        .unwrap_or_default()
        .split(',')
        .any(|x| s3_sign::js_trim(x) == origin)
}

/// core index.cjs `DEFAULT_PROVIDER_ID`.
pub(crate) fn default_provider_id() -> String {
    std::env::var("DEFAULT_PROVIDER_ID")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "default".into())
}

/// One stored provider row as the routes read it: its fields and the opened key.
pub(crate) struct Row {
    pub(crate) id: JValue,
    pub(crate) raw: JValue,
    pub(crate) key: Zeroizing<String>,
}

/// workspace.cjs `readJson(file, { providers: [] }).providers || []`, each key opened as
/// `openProviderKey` does (an unreadable key is ''), with the binding of `key_file` and the row's
/// stored id (noevia#2996, [`crate::provider_key`]).
fn read_rows(
    file: &Path,
    keys: Option<&SecretKeys>,
    key_file: crate::provider_key::KeyFile<'_>,
) -> Vec<Row> {
    let Ok(bytes) = std::fs::read(file) else {
        return Vec::new();
    };
    let Ok(doc) = js_json::parse(&String::from_utf8_lossy(&bytes)) else {
        return Vec::new();
    };
    let JValue::Arr(rows) = doc.get("providers").clone() else {
        return Vec::new();
    };
    rows.into_iter()
        .map(|raw| {
            let key = match keys {
                Some(k) => crate::provider_key::open_row_key(k, key_file, &raw)
                    .map(|(plain, _, _)| plain)
                    .unwrap_or_else(|| Zeroizing::new(String::new())),
                None => Zeroizing::new(String::new()),
            };
            Row {
                id: raw.get("id").clone(),
                raw,
                key,
            }
        })
        .collect()
}

fn is_id(v: &JValue, id: &str) -> bool {
    v.as_str() == Some(id)
}

/// The workspace's merged view (workspace.cjs `mergeProviders`), the first row with `id`.
pub(crate) fn find_row(
    data_dir: &Path,
    user: &str,
    id: &str,
    keys: Option<&SecretKeys>,
) -> Option<Row> {
    let default = default_provider_id();
    if id == default {
        // The env-derived default row is first in the view; it is never editable here.
        return Some(Row {
            id: JValue::Str(default),
            raw: JValue::obj([("shared", JValue::Bool(true))]),
            key: Zeroizing::new(String::new()),
        });
    }
    let shared = read_rows(
        &data_dir.join("shared-providers.json"),
        keys,
        crate::provider_key::KeyFile::Shared,
    );
    if let Some(mut row) = shared
        .into_iter()
        .filter(|r| !is_id(&r.id, &default))
        .find(|r| is_id(&r.id, id))
    {
        // A row in the shared file is shared whatever its own flag says (the registry's rule,
        // provider_routes.rs `is_shared`): a member neither edits it nor probes with its key.
        if let JValue::Obj(items) = &mut row.raw {
            wtf16::set(items, "shared", JValue::Bool(true));
        }
        return Some(row);
    }
    let user_ok = user.len() == 36 && user.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
    if !user_ok {
        return None;
    }
    let mut private = read_rows(
        &data_dir.join("users").join(user).join("providers.json"),
        keys,
        crate::provider_key::KeyFile::User(user),
    );
    for row in &mut private {
        if is_id(&row.id, "lemonade") {
            row.id = JValue::Str(default.clone());
        }
    }
    let mut seen: Vec<JValue> = Vec::new();
    private
        .into_iter()
        .filter(|r| {
            let first = !seen.contains(&r.id);
            seen.push(r.id.clone());
            first
        })
        .filter(|r| !is_id(&r.id, &default) && !r.raw.get("shared").truthy())
        .find(|r| is_id(&r.id, id))
}

/// core routes/providers.cjs `editRefusal(id, row, authn)` is null.
fn editable(id: &str, row: &Row, admin: bool) -> bool {
    if id == default_provider_id() || id == "lemonade" {
        return false;
    }
    if row.raw.get("kind").as_str() == Some(CHATGPT_KIND)
        || matches!(row.raw.get("external"), JValue::Bool(true))
    {
        return false;
    }
    !(row.raw.get("shared").truthy() && !admin)
}

/// core routes/providers.cjs `modelIdsFrom(body, max)`.
pub fn model_ids(body: &JValue, max: usize) -> Vec<String> {
    let JValue::Arr(rows) = body.get("data") else {
        return Vec::new();
    };
    let mut ids: Vec<String> = Vec::new();
    for m in rows {
        let id = match m.get("id") {
            JValue::Str(s) => s3_sign::js_trim(s).to_string(),
            _ => String::new(),
        };
        let units = id.encode_utf16().count();
        if !id.is_empty()
            && units <= 200
            && !id.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f)
            && !ids.contains(&id)
        {
            ids.push(id);
        }
        if ids.len() >= max {
            break;
        }
    }
    ids
}

/// Why the probe gave no model list.
pub(crate) enum ProbeModelsError {
    InvalidUrl(&'static str),
    NotApproved,
    /// The shared probe's address policy refused the target (noevia-rs#934).
    NotAllowed,
    ProviderStatus(u16),
    Thrown(&'static str),
}

/// The `/v1/models` probe of `POST /api/providers/test` and the background status poller: the
/// `http(s)://` and length rules, the member-origin rule (`approve_as_admin` vs member), then
/// [`provider_probe::probe_models`] for `scope` (address policy, pinned DNS, no redirects, 8 s,
/// 8 MiB).
pub(crate) async fn probe_models_endpoint(
    app: &Arc<App>,
    approve_as_admin: bool,
    scope: Scope,
    base_url: &str,
    key: &str,
) -> Result<JValue, ProbeModelsError> {
    let base = trimmed_address(base_url);
    if !http_prefixed(&base) {
        return Err(ProbeModelsError::InvalidUrl("valid baseUrl required"));
    }
    if wtf16::len(&base) > MAX_BASE_URL {
        return Err(ProbeModelsError::InvalidUrl("baseUrl is too long"));
    }
    if !endpoint_approved(approve_as_admin, &base) {
        return Err(ProbeModelsError::NotApproved);
    }
    match provider_probe::probe_models(app, &base, key, scope, provider_probe::DEADLINE).await {
        Ok(Probe::Reply { ok: true, body, .. }) => Ok(body),
        Ok(Probe::Reply { status, .. }) => Err(ProbeModelsError::ProviderStatus(status)),
        Ok(Probe::Thrown(message)) => Err(ProbeModelsError::Thrown(message)),
        Err(r) => Err(refusal_error(r.told(approve_as_admin))),
    }
}

/// The answer for a refused probe, told as [`Refusal::told`] gives it (noevia-rs#969: a member gets core's
/// `fetch failed` for an address not allowed as for a name that resolves to nothing; an admin keeps
/// "not allowed").
fn refusal_error(told: Refusal) -> ProbeModelsError {
    match told {
        Refusal::Invalid => ProbeModelsError::InvalidUrl("valid baseUrl required"),
        Refusal::NotAllowed => ProbeModelsError::NotAllowed,
        Refusal::Unresolved | Refusal::Unreachable => ProbeModelsError::Thrown(FETCH_FAILED),
    }
}

pub(crate) enum BodyError {
    TooLarge,
    Failed,
}

pub(crate) async fn read_body(mut body: Body) -> Result<Vec<u8>, BodyError> {
    let read = async {
        let mut out = Vec::new();
        while let Some(frame) = body.frame().await {
            if let Ok(data) = frame.map_err(|_| BodyError::Failed)?.into_data() {
                if out.len() + data.len() > BODY_LIMIT {
                    return Err(BodyError::TooLarge);
                }
                out.extend_from_slice(&data);
            }
        }
        Ok(out)
    };
    tokio::time::timeout(BODY_DEADLINE, read)
        .await
        .map_err(|_| BodyError::Failed)?
}

pub async fn serve(
    app: &Arc<App>,
    conn: crate::serve::Conn,
    req: Request<Body>,
    path: String,
) -> Response<Body> {
    // Node compared the exact pathname, and only POST.
    if path != TEST || req.method() != Method::POST {
        return app.proxy.forward(conn.peer, req).await;
    }
    let (parts, body) = req.into_parts();
    let creds = identity::creds_of(&parts);
    let layer = Arc::clone(&app.identity);
    let now = identity::now_ms();
    let gate_path = path.clone();
    let id = match tokio::task::spawn_blocking(move || layer.gate_blocking(&creds, &gate_path, now))
        .await
    {
        Ok(Ok(id)) => id,
        Ok(Err(rejection)) => return rejection.into_response(),
        Err(_) => return identity::Rejection::Unavailable.into_response(),
    };
    // core http.cjs readJson: an empty body is {}.
    let body = match read_body(body).await {
        Ok(b) if b.is_empty() => JValue::Obj(Vec::new()),
        Ok(b) => match js_json::parse(&String::from_utf8_lossy(&b)) {
            Ok(v) => v,
            Err(_) => return error(400, "invalid JSON"),
        },
        Err(BodyError::TooLarge) => return error(413, "Request exceeds size limit"),
        Err(BodyError::Failed) => return error(400, "invalid JSON"),
    };
    let admin = id.user.role == server_auth::Role::Admin;
    let base_url = trimmed_address(&or_empty(body.get("baseUrl")));
    if !http_prefixed(&base_url) {
        return error(400, "valid baseUrl required");
    }
    if base_url.encode_utf16().count() > MAX_BASE_URL {
        return error(400, "baseUrl is too long");
    }
    let mut key = Zeroizing::new(or_empty(body.get("apiKey")));
    // A row the caller may edit, named by `providerId`, at the origin it is stored for: the only
    // target a member may probe, and the only one probed as a stored row's own address (#934).
    // With no key typed, that row's stored key is used (#535).
    let mut owned = false;
    if let JValue::Str(provider) = body.get("providerId") {
        if !provider.is_empty() {
            let (provider, user, data_dir) = (
                provider.clone(),
                id.user.id.clone(),
                app.config.data_dir.clone(),
            );
            let target = origin_of(&base_url);
            let found = tokio::task::spawn_blocking(move || {
                let data_dir = data_dir?;
                let previous = std::env::var("SECRETS_KEY_PREVIOUS")
                    .ok()
                    .map(Zeroizing::new);
                let keys = server_auth::secrets::load_existing(
                    &data_dir,
                    previous.as_deref().map(String::as_str),
                )
                .ok();
                let row = find_row(&data_dir, &user, &provider, keys.as_ref())?;
                let same_origin = target.is_some()
                    && row
                        .raw
                        .get("baseUrl")
                        .as_str()
                        .and_then(origin_of)
                        .is_some_and(|o| Some(o) == target);
                (editable(&provider, &row, admin) && same_origin).then_some(row.key)
            })
            .await
            .ok()
            .flatten();
            if let Some(stored) = found {
                owned = true;
                let real = !stored.is_empty() && stored.as_str() != "local";
                if key.is_empty() && real {
                    key = stored;
                }
            }
        }
    }
    if !admin && !owned {
        return error(403, "administrator required");
    }
    // The test route must not become a prober for internal addresses on behalf of a member.
    if !endpoint_approved(admin, &base_url) {
        return error(400, NOT_APPROVED);
    }
    let scope = if owned {
        Scope::StoredRow
    } else {
        Scope::Typed
    };
    match probe_models_endpoint(app, admin, scope, &base_url, &key).await {
        Ok(body) => {
            let models = model_ids(&body, MODELS_MAX)
                .into_iter()
                .map(JValue::Str)
                .collect();
            answer(
                StatusCode::OK,
                &JValue::obj([("ok", JValue::Bool(true)), ("models", JValue::Arr(models))]),
            )
        }
        Err(ProbeModelsError::InvalidUrl(msg)) => error(400, msg),
        Err(ProbeModelsError::NotApproved) => error(400, NOT_APPROVED),
        Err(ProbeModelsError::NotAllowed) => error(400, NOT_ALLOWED),
        Err(ProbeModelsError::ProviderStatus(status)) => {
            error(502, &format!("provider returned {status}"))
        }
        Err(ProbeModelsError::Thrown(message)) => error(502, message),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// noevia-rs#969 (rs#961 review): the test route tells a member core's `fetch failed` for an address not
    /// allowed as for a name that resolves to nothing; an admin is told "not allowed" for the first.
    #[test]
    fn the_test_route_tells_a_member_one_answer_for_both_address_refusals() {
        for r in [Refusal::NotAllowed, Refusal::Unresolved] {
            assert!(
                matches!(refusal_error(r.told(false)), ProbeModelsError::Thrown(t) if t == FETCH_FAILED),
                "member: {r:?}"
            );
        }
        assert!(matches!(
            refusal_error(Refusal::NotAllowed.told(true)),
            ProbeModelsError::NotAllowed
        ));
        assert!(matches!(
            refusal_error(Refusal::Unresolved.told(true)),
            ProbeModelsError::Thrown(t) if t == FETCH_FAILED
        ));
    }

    #[test]
    fn a_row_in_the_shared_file_is_shared_whatever_its_flag_and_editable_by_administrators_only() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("shared-providers.json"),
            r#"{"providers":[{"id":"team","label":"Team","baseUrl":"https://x.test","apiKey":""}]}"#,
        )
        .unwrap();
        let row = find_row(
            dir.path(),
            "11111111-2222-4333-8444-555555555555",
            "team",
            None,
        )
        .unwrap();
        assert!(row.raw.get("shared").truthy());
        assert!(!editable("team", &row, false));
        assert!(editable("team", &row, true));
    }

    #[test]
    fn model_ids_are_core_model_ids_from() {
        let body = js_json::parse(
            r#"{"data":[{"id":" a "},{"id":"a"},{"id":""},{"id":7},null,{"id":"b\u0007"},{"id":"c"}]}"#,
        )
        .unwrap();
        assert_eq!(model_ids(&body, 100), ["a", "c"]);
        assert_eq!(model_ids(&body, 1), ["a"]);
        let long = format!(
            r#"{{"data":[{{"id":"{}"}},{{"id":"{}"}}]}}"#,
            "x".repeat(200),
            "y".repeat(201)
        );
        assert_eq!(
            model_ids(&js_json::parse(&long).unwrap(), 100),
            ["x".repeat(200)]
        );
        assert!(model_ids(&JValue::Str("nope".into()), 100).is_empty());
        assert!(model_ids(&js_json::parse(r#"{"data":{}}"#).unwrap(), 100).is_empty());
    }

    #[test]
    fn origins_and_approval_are_core_ssrf() {
        assert_eq!(
            origin_of("https://Example.TEST:443/v1").as_deref(),
            Some("https://example.test")
        );
        assert_eq!(
            origin_of("http://x.test:8080/a").as_deref(),
            Some("http://x.test:8080")
        );
        assert_eq!(origin_of("nope"), None);
        assert!(endpoint_approved(true, "http://10.0.0.1/v1"));
        assert!(!endpoint_approved(true, "http://u:p@10.0.0.1/v1"));
        assert!(!endpoint_approved(true, "ftp://x.test"));
        assert!(!endpoint_approved(false, "http://10.0.0.1/v1"));
        assert_eq!(
            trimmed_address("  https://x.test/v1//  "),
            "https://x.test/v1"
        );
    }
}
