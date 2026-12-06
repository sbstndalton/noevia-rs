//! `GET /api/auto-roles` (sbstndalton/noevia#2190 close-out, capability `rust-auto-roles`), ported
//! from core routes/models.cjs: the Fast/Smart/Vision/Code/Creative role to model configuration, which
//! of its models the engine no longer serves, and the models chat roles' other machines serve.
//!
//! Rust owns persistence for PUT and deletion cleanup. Node reads the file fresh and
//! keeps the existing engine warming trigger behind a private authenticated bridge.
//! Reads and mutations share a per-user generation fence. Slow RPCs, reads, serialization and
//! staged writes run without holding the commit mutex; only CAS plus atomic rename is serialized.
//! No roles cache exists, and a read concurrent with a slow save can return the current file.
//!
//! What only Node knows is published as `auto-roles-snapshot.json` (snapshot.rs; core
//! `rust-auto-roles.cjs`): the served catalogue (each model's `name` and `missingFile`, or null when
//! the engine could not be read), the roles other machines serve (`machineRoles`, which are not checked
//! against this machine's catalogue, #1840) and the models those machines serve that this catalogue
//! does not list (`machineModels`, #1849/#1855). An unusable or stale snapshot reads as core reads an
//! engine it cannot reach: the catalogue is unknown, so nothing is reported missing and no machine
//! models are listed (`machineModels` is left out of the answer). Nothing old is ever shown as
//! current. Node publishes only while someone asks: this route touches the demand marker, and when
//! Node was idle it waits up to two seconds for a fresh file before answering without one.
//!
//! Order follows core: the session gate (401/403), then the answer. Like every route that reads the
//! account's directory, the first request of an account makes it (project_routes::ensure_account).
//!
//! noevia-rs#991, server-wide default chat roles: `GET|PUT|DELETE /api/admin/default-roles`
//! ([`DEFAULT_PATH`], administrators only) keeps one roles object, the same shape as an account's,
//! in `UI_DATA_DIR/shared-default-roles.json` ([`server_store::ROOT_DEFAULT_ROLES_FILE`]). A chat
//! turn resolves each role as the account's own, else the default's, else today's fallback (the
//! last-loaded model) ([`merge_roles`]); nothing is ever written into an account's file. With a
//! default set, the account's `GET` adds `effective`: each role's model and where it came from.

use crate::{identity, project_routes, reply, snapshot, App};
use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode};
use axum::response::IntoResponse;
use js_json::{wtf16, JValue};
use std::path::Path;
use std::sync::Arc;

pub const PATH: &str = "/api/auto-roles";
/// noevia-rs#991: the administrators' server-wide default roles (every method answers here).
pub const DEFAULT_PATH: &str = "/api/admin/default-roles";
/// Switch enabling the native Node-free path for `GET`/`PUT /api/auto-roles` and role cleanup
/// (`unset`/`""`/`0` = off, `1` = on; any other value refuses startup).
pub const NATIVE_SWITCH: &str = "NOEVIA_RUST_AUTO_ROLES_NATIVE";
pub const SNAPSHOT_FILE: &str = "auto-roles-snapshot.json";
pub const SNAPSHOT_KIND: &str = "auto-roles";
const FILE: &str = "auto-roles.json";
/// core auto-roles-check.cjs `LABELS`, in its key order.
const ROLES: [&str; 5] = ["fast", "smart", "vision", "code", "creative"];
/// core chat-machines.cjs `CHAT_ROLES`, in its key order (differs from `ROLES`: `vision` is last).
const CHAT_ROLES: [&str; 5] = ["fast", "smart", "code", "creative", "vision"];
/// core models.cjs `folderScanFiles` bounded scan wait.
const NATIVE_SCAN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);

/// Strict parser for [`NATIVE_SWITCH`]: unset, empty or `0` is off; `1` is on; anything else
/// refuses startup.
pub fn parse_native_switch(raw: Option<&str>) -> Result<bool, String> {
    match raw {
        None | Some("") | Some("0") => Ok(false),
        Some("1") => Ok(true),
        Some(_) => Err(format!("{NATIVE_SWITCH} must be unset, 0 or 1")),
    }
}

/// noevia-rs#675: the one startup line for [`NATIVE_SWITCH`], printed once by main, so a flip is
/// provable from the log: on (`1`), or set but not exactly `1` (empty or `0`, which the strict parser
/// reads as off) as a warning. Unset prints nothing. The value itself is never printed.
pub fn startup_note(raw: Option<&str>) -> Option<String> {
    match raw {
        None => None,
        Some("1") => Some(format!(
            "noevia-server: native auto roles on ({NATIVE_SWITCH}=1): GET/PUT /api/auto-roles and role cleanup run here, not through Node's /internal/auto-roles bridge"
        )),
        Some(_) => Some(format!(
            "noevia-server: warning: {NATIVE_SWITCH} is set but is not 1; native auto roles stay off (Node's bridge)"
        )),
    }
}

/// In-process state of the single native writer. Lookups never hold the map across I/O;
/// distinct users have distinct commit mutexes. Generations are checked after file reads
/// and again at publication, so a late prepared write cannot restore an older snapshot.
#[derive(Default)]
pub struct Writer(std::sync::Mutex<std::collections::HashMap<String, Arc<User>>>);
#[derive(Default)]
struct User {
    generation: std::sync::atomic::AtomicU64,
    commit: std::sync::Mutex<()>,
}
impl Writer {
    fn user(&self, id: &str) -> Arc<User> {
        let mut users = self.0.lock().unwrap_or_else(|p| p.into_inner());
        // Lookups and reclamation share this mutex. A count of one means there
        // is no caller that can still read, stage, or publish with this fence.
        // Cloning the requested state before unlocking also prevents a racing
        // lookup from replacing it while the new operation is starting.
        users.retain(|_, state| Arc::strong_count(state) > 1);
        Arc::clone(users.entry(id.to_owned()).or_default())
    }
}
impl User {
    fn read(&self, dir: &Path) -> Result<(u64, JValue), ()> {
        use std::sync::atomic::Ordering;
        for _ in 0..32 {
            let generation = self.generation.load(Ordering::Acquire);
            let roles = read_roles(dir);
            if generation == self.generation.load(Ordering::Acquire) {
                return Ok((generation, roles));
            }
        }
        Err(())
    }
    fn publish(
        &self,
        generation: u64,
        staged: &server_store::json::PreparedAutoRoles,
    ) -> Result<bool, ()> {
        use std::sync::atomic::Ordering;
        let _held = self.commit.lock().unwrap_or_else(|p| p.into_inner());
        if self.generation.load(Ordering::Acquire) != generation {
            return Ok(false);
        }
        let next = generation.checked_add(1).ok_or(())?;
        // Bytes and fsync are already complete. No await, read, or staging I/O is
        // performed here: just the atomic namespace replacement and generation.
        staged.publish().map_err(|_| ())?;
        self.generation.store(next, Ordering::Release);
        Ok(true)
    }
}

/// What the snapshot says: the served catalogue (None: unknown), the roles on other machines and the
/// machine models to list.
#[derive(Debug, Default, PartialEq)]
pub struct Published {
    pub catalogue: Option<Vec<String>>,
    pub machine_roles: Vec<String>,
    pub machine_models: Vec<JValue>,
}

/// The published state at `now_ms`; the default (catalogue unknown, nothing on machines) when the
/// snapshot is unusable or its shape is not the one Node writes.
pub fn published(data_dir: &Path, now_ms: i64) -> Published {
    published_checked(data_dir, now_ms).unwrap_or_default()
}

/// [`published`], `None` when the snapshot is unusable or its shape is not the one Node writes.
pub fn published_checked(data_dir: &Path, now_ms: i64) -> Option<Published> {
    let Ok(snap) = snapshot::read(&data_dir.join(SNAPSHOT_FILE), SNAPSHOT_KIND, now_ms) else {
        return None;
    };
    // Order matters for `machineModels` (core's `{ model, machine, roles }`), so the checked bytes
    // are read again with the key-order-keeping parser.
    let Ok(text) = String::from_utf8(snap.raw) else {
        return None;
    };
    let Ok(doc) = wtf16::parse(&text) else {
        return None;
    };
    let strings = |v: &JValue| -> Option<Vec<String>> {
        match v {
            JValue::Arr(items) => items
                .iter()
                .map(|i| i.as_str().map(str::to_owned))
                .collect(),
            _ => None,
        }
    };
    // `missingFile` rows are not served ("a preset whose model file is gone is listed but cannot be
    // served", #545): only the names that are served are published as such.
    let catalogue = match doc.get("catalogue") {
        JValue::Null => None,
        JValue::Arr(rows) => {
            let mut names = Vec::new();
            for row in rows {
                let name = row.get("name").as_str()?;
                match row.get("missingFile") {
                    JValue::Bool(false) | JValue::Null | JValue::Undefined => {
                        names.push(name.to_owned())
                    }
                    JValue::Bool(true) => {}
                    _ => return None,
                }
            }
            Some(names)
        }
        _ => return None,
    };
    let (Some(machine_roles), JValue::Arr(machine_models)) =
        (strings(doc.get("machineRoles")), doc.get("machineModels"))
    else {
        return None;
    };
    Some(Published {
        catalogue,
        machine_roles,
        machine_models: machine_models.clone(),
    })
}

/// core auto-roles-check.cjs `missingRoles(localRoles(roles), catalogue)`.
pub fn missing(roles: &JValue, published: &Published) -> Vec<JValue> {
    let (true, Some(names)) = (roles.truthy(), published.catalogue.as_ref()) else {
        return Vec::new();
    };
    ROLES
        .iter()
        .filter(|role| !published.machine_roles.iter().any(|m| m == **role))
        .filter_map(|role| {
            let model = roles.get(role);
            let served = model.as_str().is_some_and(|m| names.iter().any(|n| n == m));
            (model.truthy() && !served)
                .then(|| JValue::obj([("role", JValue::from(*role)), ("model", model.clone())]))
        })
        .collect()
}

/// The roles file as core's `readJson(file, null)` reads it.
pub(crate) fn read_roles(dir: &Path) -> JValue {
    std::fs::read(dir.join(FILE))
        .ok()
        .and_then(|bytes| wtf16::parse(&String::from_utf8_lossy(&bytes)).ok())
        .unwrap_or(JValue::Null)
}

/// noevia-rs#991: the server-wide default roles, read as the account's file is (`null` when it does
/// not read).
pub fn read_default(data_dir: &Path) -> JValue {
    std::fs::read(data_dir.join(server_store::ROOT_DEFAULT_ROLES_FILE))
        .ok()
        .and_then(|bytes| wtf16::parse(&String::from_utf8_lossy(&bytes)).ok())
        .unwrap_or(JValue::Null)
}

/// A role's model when the roles name one (a non-empty string); anything else is no role.
fn role_model<'a>(roles: &'a JValue, role: &str) -> Option<&'a str> {
    roles.get(role).as_str().filter(|m| !m.is_empty())
}

/// noevia-rs#991 resolution, per role: the account's own model when it names one, else the
/// default's, else no model (a turn then uses today's fallback, the last-loaded model). The
/// account's object keeps its keys and their order; a role filled from the default replaces an
/// empty value in place or is added after them. Without a default role to fill, the account's
/// roles come back as they were read.
pub fn merge_roles(account: JValue, default: &JValue) -> JValue {
    let fill: Vec<(&str, &str)> = ROLES
        .iter()
        .filter(|role| role_model(&account, role).is_none())
        .filter_map(|role| role_model(default, role).map(|model| (*role, model)))
        .collect();
    if fill.is_empty() {
        return account;
    }
    let mut items = match account {
        JValue::Obj(items) => items,
        _ => Vec::new(),
    };
    for (role, model) in fill {
        match items.iter_mut().find(|(key, _)| key == role) {
            Some((_, value)) => *value = JValue::from(model),
            None => items.push((role.to_owned(), JValue::from(model))),
        }
    }
    JValue::Obj(items)
}

/// The data directory an account's directory (`<data>/users/<id>`) is in.
fn data_dir_of(user_dir: &Path) -> Option<&Path> {
    let users = user_dir.parent()?;
    if users.file_name()? != "users" {
        return None;
    }
    users.parent()
}

/// [`merge_roles`] of `account` (the account's roles, however they were read) and the server
/// default beside the account's directory.
pub fn with_default(user_dir: &Path, account: JValue) -> JValue {
    match data_dir_of(user_dir) {
        Some(data_dir) => merge_roles(account, &read_default(data_dir)),
        None => account,
    }
}

/// The roles a chat turn of the account in `user_dir` uses (noevia-rs#991): its own file with the
/// server default filling the roles it does not set.
pub fn read_effective_roles(user_dir: &Path) -> JValue {
    with_default(user_dir, read_roles(user_dir))
}

/// noevia-rs#991, for the client: every role (core's order) with the model in effect and where it
/// came from: `account`, `default`, or `fallback` (no model named; a turn uses the last-loaded one).
pub fn effective(account: &JValue, default: &JValue) -> JValue {
    JValue::Obj(
        ROLES
            .iter()
            .map(|role| {
                let (model, source) = match (role_model(account, role), role_model(default, role)) {
                    (Some(model), _) => (JValue::from(model), "account"),
                    (None, Some(model)) => (JValue::from(model), "default"),
                    (None, None) => (JValue::Null, "fallback"),
                };
                (
                    (*role).to_owned(),
                    JValue::obj([("model", model), ("source", JValue::from(source))]),
                )
            })
            .collect(),
    )
}

/// The answer's JSON.
pub fn answer(roles: JValue, published: &Published) -> String {
    answer_with_default(roles, &JValue::Null, published)
}

/// [`answer`] with the server default (noevia-rs#991): when the default names any role, the answer
/// adds `effective` ([`effective`]) after its other fields; without one it is byte for byte
/// [`answer`]'s. `configured`, `roles` and `missing` stay the account's own.
pub fn answer_with_default(roles: JValue, default: &JValue, published: &Published) -> String {
    let effective = ROLES
        .iter()
        .any(|role| role_model(default, role).is_some())
        .then(|| effective(&roles, default));
    let configured = roles.truthy();
    let missing = missing(&roles, published);
    let mut items = vec![
        ("configured".to_owned(), JValue::Bool(configured)),
        (
            "roles".to_owned(),
            if configured { roles } else { JValue::Null },
        ),
        ("missing".to_owned(), JValue::Arr(missing)),
    ];
    if !published.machine_models.is_empty() {
        items.push((
            "machineModels".to_owned(),
            JValue::Arr(published.machine_models.clone()),
        ));
    }
    if let Some(effective) = effective {
        items.push(("effective".to_owned(), effective));
    }
    wtf16::stringify(&JValue::Obj(items)).unwrap_or_default()
}

pub async fn serve(
    app: &Arc<App>,
    conn: crate::serve::Conn,
    req: Request<Body>,
    path: String,
) -> Response<Body> {
    if path == DEFAULT_PATH {
        return serve_default(app, req).await;
    }
    if path != PATH || !matches!(*req.method(), Method::GET | Method::PUT) {
        return app.proxy.forward(conn.peer, req).await;
    }
    let (parts, body) = req.into_parts();
    let Some(data_dir) = app.config.data_dir.clone() else {
        return identity::Rejection::Unavailable.into_response();
    };
    let creds = identity::creds_of(&parts);
    let layer = Arc::clone(&app.identity);
    let now = identity::now_ms();
    let (gate_path, gate_creds) = (path.clone(), creds.clone());
    let id = match tokio::task::spawn_blocking(move || {
        layer.gate_blocking(&gate_creds, &gate_path, now)
    })
    .await
    {
        Ok(Ok(id)) => id,
        Ok(Err(rejection)) => return rejection.into_response(),
        Err(_) => return identity::Rejection::Unavailable.into_response(),
    };
    // Node's workspace load makes the account's directory on its first request.
    if let Err(response) = project_routes::ensure_account(
        app,
        &data_dir,
        &creds,
        &path,
        now,
        &id.user.id,
        id.account_role == server_auth::Role::Admin,
    )
    .await
    {
        return *response;
    }
    let user = id.user.id.clone();
    if parts.method == Method::PUT {
        return put(
            app,
            &data_dir,
            &user,
            id.user.role == server_auth::Role::Admin,
            body,
        )
        .await;
    }
    let state = if app.config.auto_roles_native {
        published_native(app, &data_dir).await
    } else {
        // Asks Node to publish (the demand marker); when it was idle the snapshot is waited for, up to
        // two seconds, while the roles file is read.
        let published_dir = data_dir.clone();
        app.demand
            .read(data_dir.clone(), move |now| {
                published_checked(&published_dir, now)
            })
            .await
            .unwrap_or_default()
    };
    let writer = app.auto_roles.user(&user);
    let done = tokio::task::spawn_blocking(move || {
        let dir = server_projects::store::user_dir(&data_dir, &user).ok()?;
        let roles = writer.read(&dir).ok()?.1;
        Some(answer_with_default(roles, &read_default(&data_dir), &state))
    })
    .await;
    match done {
        Ok(Some(text)) => reply::json_text(StatusCode::OK, text, true),
        _ => reply::error(StatusCode::INTERNAL_SERVER_ERROR, "Internal error", true),
    }
}

const BRIDGE: &str = "/internal/auto-roles/";
/// Core's `invalidateModelReads` (its installed-list and scan reads, and the auto-roles
/// republish), which Core ran for every non-GET `/api/models/*` request it served (#2550).
/// Best effort and bounded ([`CORE_CACHE_LIMIT`]): Core ran it in process, so a slow Core must
/// not hold the route that asks.
pub async fn invalidate_model_reads(app: &App) -> bool {
    tokio::time::timeout(
        CORE_CACHE_LIMIT,
        node(app, "invalidate", &serde_json::json!({})),
    )
    .await
    .is_ok_and(|r| r.is_some())
}

/// The longest a route waits for one of Core's cache drops (#2550, #2618).
pub const CORE_CACHE_LIMIT: std::time::Duration = std::time::Duration::from_secs(2);

async fn node(app: &App, op: &str, ask: &serde_json::Value) -> Option<JValue> {
    let (status, bytes) = app
        .config
        .research
        .node_call(
            &format!("{BRIDGE}{op}"),
            ask,
            std::time::Duration::from_secs(30),
        )
        .await?;
    if status != 200 {
        return None;
    }
    wtf16::parse(&String::from_utf8_lossy(&bytes)).ok()
}

fn bad(message: &str) -> Response<Body> {
    reply::error(StatusCode::BAD_REQUEST, message, true)
}
fn unavailable() -> Response<Body> {
    reply::error(
        StatusCode::SERVICE_UNAVAILABLE,
        "Auto-roles state is unavailable.",
        true,
    )
}

// A shallow parse keeps unknown deeply nested fields and out-of-range numbers
// from changing a valid request. Only role strings have meaning to this writer.
fn input(bytes: &[u8]) -> Result<JValue, &'static str> {
    use prompt_framing::json::Value;
    // The shared ECMAScript scanner validates the whole document while retaining
    // only the root's fields. Unknown depth, numeric overflow and lone keys are valid.
    let doc = prompt_framing::json::parse_utf8(bytes, 1).ok_or("invalid JSON")?;
    if !matches!(doc, Value::Obj(_)) {
        return Err("request body must be a JSON object");
    }
    Ok(JValue::Obj(
        ROLES
            .iter()
            .filter_map(|key| {
                doc.get(key).map(|v| {
                    let value = match v {
                        Value::Str(units) => JValue::Str(
                            char::decode_utf16(units.iter().copied())
                                .map(|c| {
                                    c.unwrap_or_else(|e| {
                                        wtf16::lone_char(e.unpaired_surrogate())
                                            .unwrap_or(char::REPLACEMENT_CHARACTER)
                                    })
                                })
                                .collect(),
                        ),
                        _ => JValue::Null,
                    };
                    ((*key).to_owned(), value)
                })
            })
            .collect(),
    ))
}

fn prepared(
    body: &JValue,
    previous: &JValue,
    catalogue: &JValue,
    section_roles: &std::collections::HashMap<String, String>,
    assigned: &crate::model_header_kind::SidecarKinds,
) -> Result<JValue, String> {
    let mut items = Vec::new();
    for role in ROLES {
        let value = body.get(role);
        let name = match value {
            JValue::Str(s) => s.trim_matches(js_ws).to_owned(),
            JValue::Undefined if role == "creative" => {
                previous.get(role).as_str().unwrap_or("").to_owned()
            }
            _ => String::new(),
        };
        if !name.is_empty() || role == "fast" || role == "smart" {
            items.push((role.to_owned(), JValue::from(name)));
        }
    }
    let roles = JValue::Obj(items);
    if !roles.get("fast").truthy() || !roles.get("smart").truthy() {
        return Err("both fast and smart model names are required".into());
    }
    let rows = match catalogue {
        JValue::Arr(rows) => rows.as_slice(),
        _ => &[],
    };
    if matches!(catalogue, JValue::Arr(_)) {
        let unknown: Vec<_> = ROLES
            .iter()
            .filter_map(|role| roles.get(role).as_str())
            .filter(|name| !rows.iter().any(|r| r.get("name").as_str() == Some(*name)))
            .collect();
        if !unknown.is_empty() {
            return Err(format!("unknown model(s): {}", unknown.join(", ")));
        }
    }
    for role in ROLES {
        let Some(name) = roles.get(role).as_str() else {
            continue;
        };
        let labels = rows
            .iter()
            .find(|r| r.get("name").as_str() == Some(name))
            .and_then(|r| match r.get("labels") {
                JValue::Arr(labels) => Some(
                    labels
                        .iter()
                        .filter_map(|v| js_json::to_js_string(v).ok())
                        .collect::<Vec<_>>(),
                ),
                _ => None,
            });
        // #3516: the catalogue's labels (from each model's metadata) and the services' assigned
        // models decide, never the name.
        if assigned.kind_of(name).is_some()
            || !crate::model_kind::is_chat_generation_model(section_roles, name, labels.as_deref())
        {
            return Err(format!("The {role} role needs a chat model; {name} is an embedding, reranking or routing model."));
        }
    }
    Ok(roles)
}

fn stage(dir: &Path, roles: &JValue) -> Result<server_store::json::PreparedAutoRoles, ()> {
    let text = wtf16::stringify_pretty(roles).ok_or(())?;
    server_store::json::prepare_auto_roles(dir, &text).map_err(|_| ())
}

// RPC facts are captured outside the commit section. A racing PUT or cleanup
// makes CAS fail; retry the read/prepare phase so omitted Creative is retained.
fn commit_roles(
    writer: &User,
    dir: &Path,
    body: &JValue,
    catalogue: &JValue,
    section_roles: &std::collections::HashMap<String, String>,
    assigned: &crate::model_header_kind::SidecarKinds,
) -> Result<JValue, Option<String>> {
    for _ in 0..32 {
        let (generation, previous) = writer.read(dir).map_err(|_| None)?;
        let roles = prepared(body, &previous, catalogue, section_roles, assigned).map_err(Some)?;
        let staged = stage(dir, &roles).map_err(|_| None)?;
        if writer.publish(generation, &staged).map_err(|_| None)? {
            return Ok(roles);
        }
    }
    Err(None)
}

/// The PUT body as the per-account PUT reads and checks it: the role strings of a JSON object, with
/// `fast` and `smart` required. Shared by the default's PUT (noevia-rs#991).
async fn put_body(body: Body) -> Result<JValue, Box<Response<Body>>> {
    let bytes = match tokio::time::timeout(
        std::time::Duration::from_secs(10),
        axum::body::to_bytes(body, 1024 * 1024),
    )
    .await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(e)) => {
            return Err(Box::new(
                if e.into_inner().is::<http_body_util::LengthLimitError>() {
                    reply::error(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "Request exceeds size limit",
                        true,
                    )
                } else {
                    bad("invalid JSON")
                },
            ))
        }
        _ => return Err(Box::new(bad("invalid JSON"))),
    };
    let body = input(&bytes).map_err(|e| Box::new(bad(e)))?;
    if ["fast", "smart"].iter().any(|k| {
        body.get(k)
            .as_str()
            .is_none_or(|s| s.trim_matches(js_ws).is_empty())
    }) {
        return Err(Box::new(bad(
            "both fast and smart model names are required",
        )));
    }
    Ok(body)
}

async fn put(
    app: &Arc<App>,
    data_dir: &Path,
    user: &str,
    admin: bool,
    body: Body,
) -> Response<Body> {
    let body = match put_body(body).await {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let (app, data_dir, user) = (Arc::clone(app), data_dir.to_path_buf(), user.to_owned());
    // A client disconnect cannot cancel a partially committed save or its final fence.
    tokio::spawn(async move { save(&app, &data_dir, &user, admin, body).await })
        .await
        .unwrap_or_else(|_| unavailable())
}
/// Pure composition of `Published` from the native served catalogue rows (`(name, missing_file)`)
/// and the `inference:machines` registry state. Matches core `rust-auto-roles.cjs` `autoRolesState`
/// and `chat-machines.cjs` `remoteRoles` / `machineModels` (including `#1855` filtering against all
/// catalogue names before `missingFile` removal and `CHAT_ROLES` order).
pub fn native_published(
    catalogue_rows: Option<&[(String, bool)]>,
    machines_state: &serde_json::Value,
) -> Published {
    let catalogue = catalogue_rows.map(|rows| {
        rows.iter()
            .filter(|(_, missing_file)| !*missing_file)
            .map(|(name, _)| name.clone())
            .collect()
    });
    let all_served: std::collections::HashSet<&str> = catalogue_rows
        .into_iter()
        .flatten()
        .map(|(name, _)| name.as_str())
        .collect();
    let mut machine_roles = Vec::new();
    let mut grouped: Vec<(String, String, String, Vec<String>)> = Vec::new();
    for role in CHAT_ROLES {
        let target = crate::inference_machines::target(machines_state, role);
        if target.is_null() {
            continue;
        }
        machine_roles.push(role.to_owned());
        let Some(model) = target.get("model").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let Some(m_id) = target
            .pointer("/machine/id")
            .and_then(serde_json::Value::as_str)
        else {
            continue;
        };
        let Some(m_name) = target
            .pointer("/machine/name")
            .and_then(serde_json::Value::as_str)
        else {
            continue;
        };
        if let Some((_, _, _, roles)) = grouped
            .iter_mut()
            .find(|(m, id, _, _)| m == model && id == m_id)
        {
            roles.push(role.to_owned());
        } else {
            grouped.push((
                model.to_owned(),
                m_id.to_owned(),
                m_name.to_owned(),
                vec![role.to_owned()],
            ));
        }
    }
    let machine_models = grouped
        .into_iter()
        .filter(|(model, _, _, _)| !all_served.contains(model.as_str()))
        .map(|(model, id, name, roles)| {
            JValue::obj([
                ("model", JValue::Str(model)),
                (
                    "machine",
                    JValue::obj([("id", JValue::Str(id)), ("name", JValue::Str(name))]),
                ),
                (
                    "roles",
                    JValue::Arr(roles.into_iter().map(JValue::Str).collect()),
                ),
            ])
        })
        .collect();
    Published {
        catalogue,
        machine_roles,
        machine_models,
    }
}

fn is_truthy_flag(v: &str) -> bool {
    let t = v.trim();
    t.eq_ignore_ascii_case("1") || t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("on")
}

/// Native sidecar model names for `missingFile` calculation (core `model-system.cjs`
/// `sidecarModelNames`). Returns `Err(())` only if reranker settings cannot be read from SQLite.
pub(crate) fn sidecar_names_native(
    app: &App,
    data_dir: &Path,
) -> Result<std::collections::HashSet<String>, ()> {
    let mut names: std::collections::HashSet<String> = app
        .config
        .embedding_admin
        .sidecar_env_names()
        .into_iter()
        .collect();
    // Embedding config file (active / next / previous model names).
    if let Ok(bytes) = std::fs::read(data_dir.join("embedding-config.json")) {
        if let Ok(doc) = serde_json::from_slice::<serde_json::Value>(&bytes) {
            for slot in ["active", "next", "previous"] {
                if let Some(model) = doc
                    .get(slot)
                    .and_then(|v| v.get("model"))
                    .and_then(serde_json::Value::as_str)
                {
                    let trimmed = model.trim();
                    if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("default") {
                        names.insert(trimmed.to_owned());
                    }
                }
            }
        }
    }
    // Deployment reranker seed env.
    if app
        .config
        .reranker
        .0
        .get("NOEVIA_FEATURE_RAG_RERANK")
        .is_some_and(|v| is_truthy_flag(v))
    {
        if let Some(model) = app.config.reranker.0.get("RERANK_MODEL") {
            let trimmed = model.trim();
            if !trimmed.is_empty() {
                names.insert(trimmed.to_owned());
            }
        }
    }
    // Effective reranker settings from SQLite (fail closed to Err if DB cannot be read, matching
    // core `rerankModelNames`).
    let effective = crate::reranker_routes::effective_env(app).map_err(|_| ())?;
    if effective
        .get("NOEVIA_FEATURE_RAG_RERANK")
        .is_some_and(|v| is_truthy_flag(v))
    {
        if let Some(model) = effective.get("RERANK_MODEL") {
            let trimmed = model.trim();
            if !trimmed.is_empty() {
                names.insert(trimmed.to_owned());
            }
        }
    }
    Ok(names)
}

/// Served catalogue built natively for `PUT /api/auto-roles` validation: `Null` when the model
/// manager is disabled or the router listing cannot be read, else `[{ name, labels }]` filtered
/// identically to core `modelsInstalledFresh` (no 32-40 hex hash ids, no `long_of` variants).
async fn served_catalogue_for_put(app: &App) -> JValue {
    let sizing = Arc::clone(&app.config.sizing);
    if sizing.kind() != server_stats::Kind::LlamaCpp {
        return JValue::Null;
    }
    let listing = sizing.listing().await;
    if crate::model_state_routes::data_rows(&listing).is_none() {
        return JValue::Null;
    }
    let sources = crate::model_header_kind::SidecarSources::from_app(app);
    tokio::task::spawn_blocking(move || {
        let Some(raw) = crate::model_state_routes::data_rows(&listing) else {
            return JValue::Null;
        };
        let rows: Vec<_> = raw
            .iter()
            .filter(|r| crate::model_state_routes::id_of(r).is_some())
            .collect();
        let kinds = crate::model_state_routes::RowKinds::read(&sizing, &sources, raw);
        let pairs = crate::model_state_routes::long_pairs(raw, kinds.presets.as_ref());
        let long_of: std::collections::HashSet<&str> =
            pairs.iter().map(|(l, _)| l.as_str()).collect();
        let out = rows
            .into_iter()
            .filter_map(|row| {
                let id = crate::model_state_routes::id_of(row)?;
                if crate::model_state_routes::hash_id(&id) || long_of.contains(id.as_str()) {
                    return None;
                }
                let labels = crate::model_state_routes::native_labels(row, kinds.kind(row, None));
                Some(JValue::obj([
                    ("name", JValue::Str(id)),
                    ("labels", crate::model_state_routes::labels_json(&labels)),
                ]))
            })
            .collect();
        JValue::Arr(out)
    })
    .await
    .unwrap_or(JValue::Null)
}

/// Native `Published` state for `GET /api/auto-roles` (core `rust-auto-roles.cjs` `autoRolesState`
/// without Node or `auto-roles-snapshot.json`).
async fn published_native(app: &Arc<App>, data_dir: &Path) -> Published {
    let Ok(machines_state) = crate::machine_service::read(app).await else {
        // Core `machinesUnavailable` fails the snapshot build -> default Published (nothing
        // reported missing, no machineModels).
        return Published::default();
    };
    let sizing = Arc::clone(&app.config.sizing);
    let catalogue_rows = if sizing.kind() != server_stats::Kind::LlamaCpp {
        None
    } else {
        let listing = sizing.listing().await;
        match crate::model_state_routes::data_rows(&listing) {
            None => None,
            Some(raw) => {
                let has_preset = raw.iter().any(|r| {
                    crate::model_state_routes::string_at(r, "source").as_deref() == Some("preset")
                });
                let scan = if has_preset && app.config.model_manager_scan.configured() {
                    tokio::time::timeout(
                        NATIVE_SCAN_TIMEOUT,
                        app.config.model_manager_scan.fresh_scan(),
                    )
                    .await
                    .ok()
                    .flatten()
                    .filter(|files| !files.is_empty())
                } else {
                    None
                };
                let app_for_block = Arc::clone(app);
                let data_dir_for_block = data_dir.to_path_buf();
                let sizing_for_block = Arc::clone(&sizing);
                tokio::task::spawn_blocking(move || {
                    let sidecars =
                        sidecar_names_native(&app_for_block, &data_dir_for_block).ok()?;
                    let raw = crate::model_state_routes::data_rows(&listing)?;
                    let presets = sizing_for_block
                        .presets_path()
                        .and_then(|p| crate::model_sizing::read_presets(p).ok());
                    let section_roles =
                        crate::model_kind::roles_beside(sizing_for_block.presets_path());
                    let pairs = crate::model_state_routes::long_pairs(raw, presets.as_ref());
                    let long_of: std::collections::HashSet<&str> =
                        pairs.iter().map(|(l, _)| l.as_str()).collect();
                    let scan_slice = scan.as_deref();
                    let out: Vec<(String, bool)> = raw
                        .iter()
                        .filter_map(|row| {
                            let id = crate::model_state_routes::id_of(row)?;
                            if crate::model_state_routes::hash_id(&id)
                                || long_of.contains(id.as_str())
                            {
                                return None;
                            }
                            let preset = crate::model_state_routes::string_at(row, "source")
                                .as_deref()
                                == Some("preset");
                            let no_file = scan_slice.is_some()
                                && preset
                                && crate::model_state_routes::file_for(scan_slice, &id).is_none();
                            let args = crate::model_state_routes::args_of(row);
                            let system = crate::model_kind::is_system_model_at(
                                &section_roles,
                                &id,
                                crate::model_state_routes::model_path(&args),
                            );
                            let sidecar = sidecars.contains(id.trim());
                            // Algebraic identity with core models.cjs: whenever `sidecar` is true,
                            // `missingFile` is always false regardless of live sidecar state.
                            let elsewhere = preset
                                && ((system && (scan_slice.is_none() || no_file))
                                    || (no_file && sidecar));
                            let missing_file = no_file && !elsewhere;
                            Some((id, missing_file))
                        })
                        .collect();
                    Some(out)
                })
                .await
                .ok()
                .flatten()
            }
        }
    };
    native_published(catalogue_rows.as_deref(), &machines_state)
}

async fn save(
    app: &Arc<App>,
    data_dir: &Path,
    user: &str,
    admin: bool,
    body: JValue,
) -> Response<Body> {
    let Ok(dir) = server_projects::store::user_dir(data_dir, user) else {
        return unavailable();
    };
    if app.config.auto_roles_native {
        let catalogue = served_catalogue_for_put(app).await;
        let writer = app.auto_roles.user(user);
        let presets = app.config.sizing.presets_path().map(Path::to_path_buf);
        let sources = crate::model_header_kind::SidecarSources::from_app(app);
        let roles = match tokio::task::spawn_blocking(move || {
            let section_roles = crate::model_kind::roles_beside(presets.as_deref());
            let assigned = crate::model_header_kind::SidecarKinds::read_from(&sources);
            commit_roles(&writer, &dir, &body, &catalogue, &section_roles, &assigned)
        })
        .await
        {
            Ok(Ok(roles)) => roles,
            Ok(Err(Some(error))) => return bad(&error),
            _ => return unavailable(),
        };
        return reply::json_text(
            StatusCode::OK,
            wtf16::stringify(&JValue::obj([
                ("configured", JValue::Bool(true)),
                ("roles", roles),
            ]))
            .unwrap_or_default(),
            true,
        );
    }
    if node(app, "invalidate", &serde_json::json!({}))
        .await
        .is_none()
    {
        return unavailable();
    }
    let response = async {
        let facts = match node(app, "facts", &serde_json::json!({})).await {
            Some(f) => f,
            None => return unavailable(),
        };
        let writer = app.auto_roles.user(user);
        let presets = app.config.sizing.presets_path().map(Path::to_path_buf);
        let sources = crate::model_header_kind::SidecarSources::from_app(app);
        let roles = match tokio::task::spawn_blocking(move || {
            let section_roles = crate::model_kind::roles_beside(presets.as_deref());
            let assigned = crate::model_header_kind::SidecarKinds::read_from(&sources);
            commit_roles(
                &writer,
                &dir,
                &body,
                facts.get("catalogue"),
                &section_roles,
                &assigned,
            )
        })
        .await
        {
            Ok(Ok(roles)) => roles,
            Ok(Err(Some(error))) => return bad(&error),
            _ => return unavailable(),
        };
        if admin {
            let _ = node(app, "warm", &serde_json::json!({"user":user})).await;
        }
        reply::json_text(
            StatusCode::OK,
            wtf16::stringify(&JValue::obj([
                ("configured", JValue::Bool(true)),
                ("roles", roles),
            ]))
            .unwrap_or_default(),
            true,
        )
    }
    .await;
    let invalidated = node(app, "invalidate", &serde_json::json!({}))
        .await
        .is_some();
    if invalidated {
        response
    } else {
        unavailable()
    }
}

/// One writer of the default file at a time in this process: the read of the stored roles (an
/// omitted Creative is kept, as for an account) and the atomic write are one step.
static DEFAULT_COMMIT: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The default's answer: `{configured, roles}`, as the account's PUT answers.
fn default_answer(roles: JValue) -> Response<Body> {
    let configured = roles.truthy();
    reply::json_text(
        StatusCode::OK,
        wtf16::stringify(&JValue::obj([
            ("configured", JValue::Bool(configured)),
            ("roles", if configured { roles } else { JValue::Null }),
        ]))
        .unwrap_or_default(),
        true,
    )
}

/// noevia-rs#991: `GET|PUT|DELETE` [`DEFAULT_PATH`]. The session gate (401, CSRF), then
/// `Administrator required` (403) for every method, then 405 for the others. PUT validates as the
/// account's PUT does (a JSON object, `fast` and `smart` required, known chat models when the
/// catalogue is read) and writes the file atomically; DELETE removes it. No account's file is read
/// or written.
async fn serve_default(app: &Arc<App>, req: Request<Body>) -> Response<Body> {
    let (parts, body) = req.into_parts();
    let Some(data_dir) = app.config.data_dir.clone() else {
        return identity::Rejection::Unavailable.into_response();
    };
    let creds = identity::creds_of(&parts);
    let layer = Arc::clone(&app.identity);
    let now = identity::now_ms();
    let id =
        match tokio::task::spawn_blocking(move || layer.gate_blocking(&creds, DEFAULT_PATH, now))
            .await
        {
            Ok(Ok(id)) => id,
            Ok(Err(rejection)) => return rejection.into_response(),
            Err(_) => return identity::Rejection::Unavailable.into_response(),
        };
    if id.user.role != server_auth::Role::Admin {
        return reply::error(StatusCode::FORBIDDEN, "Administrator required", true);
    }
    let method = parts.method.clone();
    if method == Method::GET {
        return match tokio::task::spawn_blocking(move || read_default(&data_dir)).await {
            Ok(roles) => default_answer(roles),
            Err(_) => unavailable(),
        };
    }
    if method == Method::DELETE {
        let done = tokio::spawn(async move {
            tokio::task::spawn_blocking(move || {
                let _held = DEFAULT_COMMIT.lock().unwrap_or_else(|p| p.into_inner());
                server_store::json::remove_root_default_roles(&data_dir)
            })
            .await
        })
        .await;
        return match done {
            Ok(Ok(Ok(()))) => default_answer(JValue::Null),
            _ => unavailable(),
        };
    }
    if method != Method::PUT {
        return reply::error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed", true);
    }
    let body = match put_body(body).await {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let app = Arc::clone(app);
    // A client disconnect cannot cancel a write that has started.
    tokio::spawn(async move {
        let catalogue = if app.config.auto_roles_native {
            served_catalogue_for_put(&app).await
        } else {
            match node(&app, "facts", &serde_json::json!({})).await {
                Some(facts) => facts.get("catalogue").clone(),
                None => return unavailable(),
            }
        };
        let presets = app.config.sizing.presets_path().map(Path::to_path_buf);
        let done = tokio::task::spawn_blocking(move || -> Result<JValue, Option<String>> {
            let section_roles = crate::model_kind::roles_beside(presets.as_deref());
            let _held = DEFAULT_COMMIT.lock().unwrap_or_else(|p| p.into_inner());
            let previous = read_default(&data_dir);
            let roles = prepared(&body, &previous, &catalogue, &section_roles).map_err(Some)?;
            let text = wtf16::stringify_pretty(&roles).ok_or(None)?;
            server_store::json::write_root_default_roles(&data_dir, &text).map_err(|_| None)?;
            Ok(roles)
        })
        .await;
        match done {
            Ok(Ok(roles)) => default_answer(roles),
            Ok(Err(Some(error))) => bad(&error),
            _ => unavailable(),
        }
    })
    .await
    .unwrap_or_else(|_| unavailable())
}

/// Deletion cleanup, using the same per-user CAS fence as PUT. Scan disk so dormant
/// accounts are included; return only the requesting user's cleared roles.
fn clear_all(writer: &Writer, data_dir: &Path, user: &str, name: &str) -> Result<Vec<String>, ()> {
    let mut cleared = Vec::new();
    for entry in std::fs::read_dir(data_dir.join("users")).map_err(|_| ())? {
        let entry = entry.map_err(|_| ())?;
        let id = entry.file_name().to_string_lossy().into_owned();
        let Ok(dir) = server_projects::store::user_dir(data_dir, &id) else {
            continue;
        };
        if !entry.file_type().map_err(|_| ())?.is_dir() {
            continue;
        }
        let writer = writer.user(&id);
        let mut completed = false;
        for _ in 0..32 {
            let (generation, current) = writer.read(&dir)?;
            let JValue::Obj(mut roles) = current else {
                completed = true;
                break;
            };
            let mut changed = Vec::new();
            for role in ROLES {
                if !roles
                    .iter()
                    .any(|(k, v)| k == role && v.as_str() == Some(name))
                {
                    continue;
                }
                changed.push(role.to_owned());
                if matches!(role, "fast" | "smart") {
                    let other = if role == "fast" { "smart" } else { "fast" };
                    let fallback = roles
                        .iter()
                        .find(|(k, v)| k == other && v.truthy() && v.as_str() != Some(name))
                        .map(|(_, v)| v.clone())
                        .unwrap_or(JValue::from(""));
                    wtf16::set(&mut roles, role, fallback);
                } else {
                    roles.retain(|(k, _)| k != role);
                }
            }
            if changed.is_empty() {
                completed = true;
                break;
            }
            let value = JValue::Obj(roles);
            let value = if value.get("fast").as_str() == Some("")
                && value.get("smart").as_str() == Some("")
            {
                JValue::Null
            } else {
                value
            };
            let staged = stage(&dir, &value)?;
            if writer.publish(generation, &staged)? {
                if id == user {
                    cleared = changed;
                }
                completed = true;
                break;
            }
        }
        if !completed {
            return Err(());
        }
    }
    Ok(cleared)
}

pub fn store_route(store: crate::project_store::Store, app: Option<Arc<App>>) -> axum::Router {
    let proof_store = store.clone();
    let forget_store = store.clone();
    let forget_app = app.clone();
    axum::Router::new()
        .route(
            "/v1/auto-roles/proof",
            axum::routing::post(move |headers: axum::http::HeaderMap| {
                let store = proof_store.clone();
                async move {
                    if !crate::project_store::authorised(&store, &headers) {
                        return reply::error(StatusCode::UNAUTHORIZED, "unauthorized", true);
                    }
                    reply::json_text(
                        StatusCode::OK,
                        r#"{"capability":"rust-auto-roles-write"}"#.to_owned(),
                        true,
                    )
                }
            }),
        )
        .route(
            "/v1/model-state/forget",
            axum::routing::post(move |headers: axum::http::HeaderMap, raw: bytes::Bytes| {
                let store = forget_store.clone();
                let app = forget_app.clone();
                async move {
                    if !crate::project_store::authorised(&store, &headers) {
                        return reply::error(StatusCode::UNAUTHORIZED, "unauthorized", true);
                    }
                    let Some(name) = input_forget(&raw) else {
                        return bad("Invalid model-state operation.");
                    };
                    let Some(app) = app else {
                        return unavailable();
                    };
                    reply::json_text(
                        StatusCode::OK,
                        forget_model(&app, &name).await.to_string(),
                        true,
                    )
                }
            }),
        )
        .route(
            "/v1/auto-roles/clear",
            axum::routing::post(move |headers: axum::http::HeaderMap, raw: bytes::Bytes| {
                let store = store.clone();
                let app = app.clone();
                async move {
                    if !crate::project_store::authorised(&store, &headers) {
                        return reply::error(StatusCode::UNAUTHORIZED, "unauthorized", true);
                    }
                    let ask = match input_clear(&raw) {
                        Some(v) => v,
                        None => return bad("Invalid auto-roles operation."),
                    };
                    let Some(app) = app else {
                        return unavailable();
                    };
                    let done = clear_role_references(&app, &store.data_dir, &ask.0, &ask.1).await;
                    match done {
                        Ok(cleared) => reply::json_text(
                            StatusCode::OK,
                            serde_json::json!({"cleared":cleared}).to_string(),
                            true,
                        ),
                        _ => unavailable(),
                    }
                }
            }),
        )
}
/// The cross-workspace auto-roles clear as one internal call (also behind `POST /v1/auto-roles/clear`):
/// every role of every account on disk that names `name` is cleared, Core's role cache is invalidated
/// before and after, and the roles cleared for `user` come back. `Err`: Core did not answer or a write
/// failed.
#[allow(clippy::result_unit_err)]
pub async fn clear_role_references(
    app: &Arc<App>,
    data_dir: &Path,
    user: &str,
    name: &str,
) -> Result<Vec<String>, ()> {
    if !app.config.auto_roles_native
        && node(app, "invalidate", &serde_json::json!({}))
            .await
            .is_none()
    {
        return Err(());
    }
    let writer_app = Arc::clone(app);
    let (data_dir, user, name) = (data_dir.to_owned(), user.to_owned(), name.to_owned());
    let done = tokio::task::spawn_blocking(move || {
        clear_all(&writer_app.auto_roles, &data_dir, &user, &name)
    })
    .await;
    if !app.config.auto_roles_native
        && node(app, "invalidate", &serde_json::json!({}))
            .await
            .is_none()
    {
        return Err(());
    }
    done.map_err(|_| ())?
}
/// `POST /v1/model-state/forget` {name}: the one writer of the last-loaded model and the identity
/// cache (model_maint/model_state.rs). Clears the front's copies, then asks Core to clear its own;
/// `nodeCleared` is false when Core did not answer (an older Core keeps its copy until restart).
pub(crate) async fn forget_model(app: &App, name: &str) -> serde_json::Value {
    let cleared = app.config.maint.forget_model_local(name);
    let node_cleared = if app.config.model_state_forget_native {
        false
    } else {
        app.config
            .research
            .node_call(
                "/internal/model-state/forget",
                &serde_json::json!({ "name": name }),
                std::time::Duration::from_secs(5),
            )
            .await
            .is_some_and(|(status, _)| status == 200)
    };
    serde_json::json!({"lastLoadedCleared": cleared, "nodeCleared": node_cleared})
}
fn input_forget(raw: &[u8]) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(raw).ok()?;
    let o = v.as_object()?;
    if o.len() != 1 {
        return None;
    }
    o.get("name")?
        .as_str()
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
}
fn input_clear(raw: &[u8]) -> Option<(String, String)> {
    let ask = wtf16::parse(&String::from_utf8_lossy(raw)).ok()?;
    let user = ask.get("user").as_str()?;
    let name = ask.get("name").as_str()?;
    if server_projects::store::user_dir(Path::new("."), user).is_err() || name.is_empty() {
        return None;
    }
    Some((user.to_owned(), name.to_owned()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn roles(text: &str) -> JValue {
        wtf16::parse(text).unwrap()
    }

    fn published_of(names: &[&str], machine_roles: &[&str]) -> Published {
        Published {
            catalogue: Some(names.iter().map(|n| (*n).to_owned()).collect()),
            machine_roles: machine_roles.iter().map(|n| (*n).to_owned()).collect(),
            machine_models: Vec::new(),
        }
    }

    #[test]
    fn a_role_the_catalogue_does_not_serve_is_missing_in_core_order() {
        let p = published_of(&["a", "b"], &[]);
        let r = roles(r#"{"smart":"gone","fast":"a","creative":"x","code":"b"}"#);
        assert_eq!(
            wtf16::stringify(&JValue::Arr(missing(&r, &p))).unwrap(),
            r#"[{"role":"smart","model":"gone"},{"role":"creative","model":"x"}]"#
        );
    }

    #[test]
    fn a_role_on_a_machine_an_unknown_catalogue_and_no_roles_report_nothing() {
        let r = roles(r#"{"fast":"a","smart":"gone"}"#);
        assert!(missing(&r, &published_of(&["a"], &["smart"])).is_empty());
        assert!(missing(&r, &Published::default()).is_empty());
        assert!(missing(&JValue::Null, &published_of(&[], &[])).is_empty());
        // A model that is not a string is never served.
        let odd = roles(r#"{"fast":5,"smart":""}"#);
        assert_eq!(missing(&odd, &published_of(&["5"], &[])).len(), 1);
    }

    #[test]
    fn the_answer_has_cores_shape() {
        let mut p = published_of(&["a"], &[]);
        assert_eq!(
            answer(roles(r#"{"fast":"a","smart":"a"}"#), &p),
            r#"{"configured":true,"roles":{"fast":"a","smart":"a"},"missing":[]}"#
        );
        assert_eq!(
            answer(JValue::Null, &p),
            r#"{"configured":false,"roles":null,"missing":[]}"#
        );
        // Anything falsy is "not configured" and answers `roles: null`.
        assert_eq!(
            answer(roles("0"), &p),
            r#"{"configured":false,"roles":null,"missing":[]}"#
        );
        p.machine_models = vec![roles(
            r#"{"model":"m","machine":{"id":"i","name":"n"},"roles":["fast"]}"#,
        )];
        assert_eq!(
            answer(roles(r#"{"fast":"a","smart":"b"}"#), &p),
            r#"{"configured":true,"roles":{"fast":"a","smart":"b"},"missing":[{"role":"smart","model":"b"}],"machineModels":[{"model":"m","machine":{"id":"i","name":"n"},"roles":["fast"]}]}"#
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod writer_tests {
    use super::*;
    #[test]
    fn cleanup_includes_dormant_users_falls_back_and_unsets_without_changing_other_roles() {
        let root = tempfile::tempdir().unwrap();
        let writer = Writer::default();
        let a = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
        let b = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
        let c = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
        for (user, text) in [
            (
                a,
                r#"{"fast":"gone","smart":"stay","vision":"gone","code":"stay","creative":"gone"}"#,
            ),
            (b, r#"{"fast":"gone","smart":"gone"}"#),
            (c, r#"{"fast":"stay","smart":"stay"}"#),
        ] {
            let dir = root.path().join("users").join(user);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(FILE), text).unwrap();
        }
        assert_eq!(
            clear_all(&writer, root.path(), a, "gone").unwrap(),
            vec!["fast", "vision", "creative"]
        );
        assert_eq!(
            read_roles(&root.path().join("users").join(a)),
            wtf16::parse(r#"{"fast":"stay","smart":"stay","code":"stay"}"#).unwrap()
        );
        assert_eq!(read_roles(&root.path().join("users").join(b)), JValue::Null);
        assert!(clear_all(&writer, root.path(), a, "gone")
            .unwrap()
            .is_empty());
        assert_eq!(
            std::fs::read_to_string(root.path().join("users").join(c).join(FILE)).unwrap(),
            r#"{"fast":"stay","smart":"stay"}"#
        );
        // A staged PUT based on pre-cleanup roles must not resurrect a deleted
        // reference. The same-user generation rejects it after cleanup commits.
        let dir = root.path().join("users").join(c);
        let state = writer.user(c);
        let (generation, old) = state.read(&dir).unwrap();
        let late = stage(&dir, &old).unwrap();
        clear_all(&writer, root.path(), c, "stay").unwrap();
        assert!(!state.publish(generation, &late).unwrap());
        assert_eq!(read_roles(&dir), JValue::Null);
        drop(late);
        assert_eq!(
            std::fs::read_dir(&dir).unwrap().count(),
            1,
            "staged files removed after a rejected CAS"
        );
    }
    /// Every row of the Node oracle (tests/model-state-oracle.cjs): the roles cleared for the
    /// requesting account and the roles left on disk, for the account itself and for another
    /// account that the request did not come from.
    #[test]
    fn matches_the_node_clear_oracle_in_the_current_and_every_other_workspace() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/model-state-node.json")).unwrap();
        let a = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
        let b = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
        for row in fixture["rows"].as_array().unwrap() {
            let root = tempfile::tempdir().unwrap();
            let writer = Writer::default();
            for user in [a, b] {
                let dir = root.path().join("users").join(user);
                std::fs::create_dir_all(&dir).unwrap();
                if !row["before"].is_null() {
                    std::fs::write(dir.join(FILE), row["before"].to_string()).unwrap();
                }
            }
            let model = row["model"].as_str().unwrap();
            let cleared = clear_all(&writer, root.path(), a, model).unwrap();
            let want: Vec<String> = serde_json::from_value(row["cleared"].clone()).unwrap();
            assert_eq!(cleared, want, "{}", row["name"]);
            for user in [a, b] {
                let after =
                    wtf16::stringify(&read_roles(&root.path().join("users").join(user))).unwrap();
                let after: serde_json::Value = serde_json::from_str(&after).unwrap();
                assert_eq!(after, row["after"], "{} ({user})", row["name"]);
            }
        }
    }
    #[test]
    fn every_role_requires_chat_kind_even_when_unknown_names_are_permitted() {
        let rows =
            wtf16::parse(r#"[{"name":"a"},{"name":"vectors","labels":["embedding"]}]"#).unwrap();
        for role in ROLES {
            let body = JValue::obj([("fast", JValue::from("a")), ("smart", JValue::from("a"))]);
            let JValue::Obj(mut body) = body else {
                return;
            };
            wtf16::set(&mut body, role, JValue::from("vectors"));
            assert_eq!(prepared(&JValue::Obj(body),&JValue::Null,&rows,&Default::default(),&Default::default()).unwrap_err(),format!("The {role} role needs a chat model; vectors is an embedding, reranking or routing model."));
        }
        // #3516: with no catalogue the embedding service's assigned model is refused by its
        // assignment; an unassigned name is never refused for its text.
        let body = wtf16::parse(r#"{"fast":"syn-vectors","smart":"a"}"#).unwrap();
        let mut assigned = crate::model_header_kind::SidecarKinds::default();
        assigned.embedding.insert("syn-vectors".to_owned());
        assert!(prepared(
            &body,
            &JValue::Null,
            &JValue::Null,
            &Default::default(),
            &assigned
        )
        .is_err());
        let body = wtf16::parse(r#"{"fast":"embedding-synthetic","smart":"a"}"#).unwrap();
        assert!(prepared(
            &body,
            &JValue::Null,
            &JValue::Null,
            &Default::default(),
            &Default::default()
        )
        .is_ok());
        let body = wtf16::parse(r#"{"fast":"a","smart":"a","vision":"a","code":"a"}"#).unwrap();
        assert!(prepared(
            &body,
            &JValue::Null,
            &rows,
            &Default::default(),
            &Default::default()
        )
        .is_ok());
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod reclamation_tests {
    use super::*;

    #[test]
    fn writer_reclaims_inactive_accounts_under_churn() {
        let writer = Writer::default();
        for number in 0..10_000 {
            drop(writer.user(&format!("account-{number}")));
        }
        assert!(
            writer.0.lock().unwrap().len() <= 1,
            "completed accounts remain resident"
        );
    }

    #[test]
    fn writer_keeps_one_active_fence_during_concurrent_reclamation() {
        let writer = Writer::default();
        let dir = tempfile::tempdir().unwrap();
        let first = writer.user("active-account");
        let retired = Arc::downgrade(&first);
        let ready = std::sync::Barrier::new(3);
        std::thread::scope(|scope| {
            let operations: Vec<_> = ["alpha", "beta"]
                .into_iter()
                .map(|name| {
                    let (writer, first, ready, dir) = (&writer, &first, &ready, dir.path());
                    scope.spawn(move || {
                        let state = writer.user("active-account");
                        assert!(Arc::ptr_eq(first, &state), "an active fence was replaced");
                        let (generation, _) = state.read(dir).unwrap();
                        let staged = stage(
                            dir,
                            &JValue::obj([
                                ("fast", JValue::from(name)),
                                ("smart", JValue::from(name)),
                            ]),
                        )
                        .unwrap();
                        ready.wait();
                        state.publish(generation, &staged).unwrap()
                    })
                })
                .collect();
            // Both saves retain the same state while unrelated account entries are reclaimed.
            for number in 0..1_000 {
                drop(writer.user(&format!("temporary-{number}")));
            }
            ready.wait();
            let committed = operations
                .into_iter()
                .map(|job| job.join().unwrap())
                .filter(|ok| *ok)
                .count();
            assert_eq!(committed, 1, "two stale stages shared a generation");
        });
        // Exactly one generation can have been published by the two staged saves.
        assert_eq!(first.read(dir.path()).unwrap().0, 1);
        assert!(Arc::ptr_eq(&first, &writer.user("active-account")));
        drop(first);
        drop(writer.user("next-account"));
        assert!(
            retired.upgrade().is_none(),
            "the completed fence was never reclaimed"
        );
        assert!(writer.0.lock().unwrap().len() <= 1);
    }
}

/// JavaScript `String.prototype.trim` whitespace, as Node's validator trims role names. Kept local
/// because the MCP broker that defines the same set is feature-gated.
fn js_ws(c: char) -> bool {
    matches!(c, '\u{9}'..='\u{d}' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod startup_note_tests {
    use super::*;

    /// noevia-rs#675: one line when the switch is on, one warning when it is set but not exactly 1,
    /// nothing when unset; never the value.
    #[test]
    fn the_switch_has_one_startup_line_and_warns_when_not_exactly_one() {
        assert_eq!(startup_note(None), None);
        let on = startup_note(Some("1")).expect("a line when on");
        assert!(
            on.contains(NATIVE_SWITCH) && !on.contains("warning"),
            "{on}"
        );
        for raw in ["", "0"] {
            let warn = startup_note(Some(raw)).expect("a warning when set but not 1");
            assert!(
                warn.contains("warning") && warn.contains(NATIVE_SWITCH),
                "{warn}"
            );
            assert_eq!(parse_native_switch(Some(raw)), Ok(false));
        }
        let secretish = "qa-value-not-printed";
        let warn = startup_note(Some(secretish)).expect("a warning");
        assert!(!warn.contains(secretish), "{warn}");
    }

    fn j(text: &str) -> JValue {
        wtf16::parse(text).expect("synthetic")
    }

    /// noevia-rs#991: synthetic model names only.
    #[test]
    fn an_account_without_roles_gets_the_default() {
        let default = j(r#"{"fast":"d-fast","smart":"d-smart","code":"d-code"}"#);
        assert_eq!(
            wtf16::stringify(&merge_roles(JValue::Null, &default)).expect("synthetic"),
            r#"{"fast":"d-fast","smart":"d-smart","code":"d-code"}"#
        );
    }

    #[test]
    fn an_account_role_overrides_the_default_and_the_default_fills_the_rest() {
        let default = j(r#"{"fast":"d-fast","smart":"d-smart","code":"d-code"}"#);
        // The account's keys keep their order; an empty role is no role and is filled in place.
        let account = j(r#"{"smart":"a-smart","code":"","fast":"a-fast"}"#);
        assert_eq!(
            wtf16::stringify(&merge_roles(account, &default)).expect("synthetic"),
            r#"{"smart":"a-smart","code":"d-code","fast":"a-fast"}"#
        );
        let account = j(r#"{"fast":"a-fast","smart":"a-smart"}"#);
        assert_eq!(
            wtf16::stringify(&merge_roles(account, &default)).expect("synthetic"),
            r#"{"fast":"a-fast","smart":"a-smart","code":"d-code"}"#
        );
    }

    #[test]
    fn no_default_leaves_the_accounts_roles_and_the_fallback_unchanged() {
        for text in [
            "null",
            r#"{"fast":"a-fast","smart":"a-smart"}"#,
            r#"{"fast":"a","code":""}"#,
            "0",
        ] {
            for default in [JValue::Null, j("{}"), j(r#"{"fast":""}"#), j("[]")] {
                assert_eq!(merge_roles(j(text), &default), j(text), "{text}");
            }
        }
    }

    #[test]
    fn the_effective_roles_read_the_default_beside_the_account_and_never_write() {
        let root = tempfile::tempdir().expect("synthetic");
        let user = root
            .path()
            .join("users")
            .join("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa");
        std::fs::create_dir_all(&user).expect("synthetic");
        // No default: no roles stays `null` (today's last-loaded fallback).
        assert_eq!(read_effective_roles(&user), JValue::Null);
        std::fs::write(
            root.path().join(server_store::ROOT_DEFAULT_ROLES_FILE),
            r#"{"fast":"d-fast","smart":"d-smart"}"#,
        )
        .expect("synthetic");
        assert_eq!(
            wtf16::stringify(&read_effective_roles(&user)).expect("synthetic"),
            r#"{"fast":"d-fast","smart":"d-smart"}"#
        );
        assert!(!user.join(FILE).exists());
        std::fs::write(user.join(FILE), r#"{"fast":"a-fast","smart":"a-smart"}"#)
            .expect("synthetic");
        assert_eq!(
            wtf16::stringify(&read_effective_roles(&user)).expect("synthetic"),
            r#"{"fast":"a-fast","smart":"a-smart"}"#
        );
        // A directory that is not an account's reads no default.
        let elsewhere = root.path().join("other");
        std::fs::create_dir_all(&elsewhere).expect("synthetic");
        assert_eq!(read_effective_roles(&elsewhere), JValue::Null);
    }

    #[test]
    fn effective_names_each_roles_source_and_no_default_keeps_the_answer() {
        let default = j(r#"{"fast":"d-fast","smart":"d-smart","code":"d-code"}"#);
        let account = j(r#"{"fast":"a-fast","smart":"a-smart"}"#);
        assert_eq!(
            wtf16::stringify(&effective(&account, &default)).expect("synthetic"),
            r#"{"fast":{"model":"a-fast","source":"account"},"smart":{"model":"a-smart","source":"account"},"vision":{"model":null,"source":"fallback"},"code":{"model":"d-code","source":"default"},"creative":{"model":null,"source":"fallback"}}"#
        );
        let p = Published::default();
        assert_eq!(
            answer_with_default(account.clone(), &JValue::Null, &p),
            answer(account.clone(), &p)
        );
        assert_eq!(
            answer_with_default(account.clone(), &j("{}"), &p),
            answer(account.clone(), &p)
        );
        assert!(answer_with_default(JValue::Null, &default, &p).starts_with(
            r#"{"configured":false,"roles":null,"missing":[],"effective":{"fast":{"model":"d-fast","source":"default"}"#
        ));
    }
}
