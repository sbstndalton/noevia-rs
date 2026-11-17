//! The project store Node writes `projects.json` and `free-chats.json` through
//! (sbstndalton/noevia#1264; crates/server-projects `store_api`); permanent (the NOEVIA_RUST_PROJECT_STORE switch is retired).
//!
//! Internal only: its own listener on 127.0.0.1 (NOEVIA_PROJECT_STORE_PORT), never the public
//! front's router, so nothing proxied from outside reaches it. Every request carries the per-start
//! secret the web supervisor hands both processes (NOEVIA_PROJECT_STORE_TOKEN, header
//! `x-noevia-store-token`, compared in constant time); anything else is 401 and touches nothing.
//!
//! `POST /v1/read  { user, file }`                 -> 200 `{ version, text }` (`text` null: no file)
//! `POST /v1/write { user, file, version, text }`  -> 200 `{ version }`
//!                                                  | 409 `{ version, text }` (changed: merge again)
//!
//! A chat's transcript, `history-<id>.json` (sbstndalton/noevia#1071 slice 4; Rust is its only
//! writer, crates/server-projects `transcript`). `chat` is the chat id as Node holds it (reduced to
//! `[A-Za-z0-9_-]` here); `history` and `entry` are JSON values, read losslessly (a lone surrogate
//! survives) and answered the same way:
//!
//! `POST /v1/history/read   { user, chat }`           -> 200 `{ history, revision, exists }`
//! `POST /v1/history/write  { user, chat, history, baseRevision?, ifAbsent?, supersedePartial? }`
//!                                                  -> 200 `{ revision }`
//!                                                   | 409 `{ history, revision, exists, proposedRevision }`
//!                                                   | 410 `{ error, code: "CHAT_DELETED" }` (tombstoned)
//! `POST /v1/history/append-if-last { user, chat, message, entry }`
//!                                                  -> 200 `{ outcome, revision? }` (`saved`,
//!                                                     `not-last`, `no-user-message`, `deleted`)
//! `POST /v1/history/remove-if { user, chat, history }` -> 200 `{ removed }` (only that exact transcript)
//!
//! Each of the three mutations also takes an optional `origin`, who asked (journalled on the
//! change's entry): one of `history` (the user's own save), `import`, `turn`, `remove`, `other`;
//! absent or null is `other`, anything else is 400 and changes nothing. Other unknown fields are
//! ignored, as they always were.
//!
//! A user's chat change journal (sbstndalton/noevia#2153; crates/server-projects `journal`), one
//! entry per transcript mutation. This process's chat mirror schedule consumes it in process
//! (chat_mirror.rs); the read op below is kept as the journal's observation interface:
//!
//! `POST /v1/changes/read { user, after? }`         -> 200 `{ entries, oldestSeq, latestSeq, more, start }`
//!   Each entry is `{ seq, chatId, revision, op, origin, start, at }` (`origin` missing on
//!   entries journalled before it existed).
//!   `entries` those with `seq > after` (default 0), oldest first, at most 1,000 (`more`: read
//!   again after the last). `oldestSeq`/`latestSeq` the journal's bounds (null: empty): a cursor
//!   below `oldestSeq - 1` fell behind a rotation, one above `latestSeq` predates a reset; either
//!   way the reader rescans. `start` is this process's NOEVIA_START_ID: a different one than the
//!   reader last saw means the store restarted (rescan too).
//!
//! A chat's delete, the whole cascade in one hold of the transcript lock (sbstndalton/noevia#1071
//! slice 6; crates/server-projects `chat_delete`): the tombstone, the list without the chat (written
//! here, under its file's lock), then the chat's transcript, context meter, brain note and saved
//! partial reply. `kind` is `free` (free-chats.json), `project` (with `projectId`) or `unlisted`
//! (a deleted project's chat, in no list any more); `origin` as above, absent or null `remove`:
//!
//! `POST /v1/chat/delete { user, chat, kind, projectId?, origin? }`
//!                                                  -> 200 `{ deleted, swept, leftovers }`
//!                                                   | 409 `{ error, code: "CHAT_LISTED" }` (`unlisted`
//!                                                     for a chat a list still holds: nothing changed)
//!   `deleted`: taken out of its list by this call; `swept`: already deleted and in no list, its
//!   leftover files removed (a delete a crash cut short); neither: no such chat. A failed list save
//!   takes back the tombstone and removes nothing (the error below). The attachments project is
//!   Node's to free (its orphan reaper, once the chat is tombstoned and in no list).
//!
//! The provider keys' re-seal (sbstndalton/noevia#2190 round 6, capability `rust-providers-reseal`;
//! provider_reseal.rs), the Rust front being the only writer of `providers.json` and
//! `shared-providers.json`: core's secrets rotation asks for one pass per file under its lock, with
//! the current and the previous key, instead of rewriting the files itself:
//!
//! `POST /v1/providers/reseal { scope, user? }`    -> 200 `{ ok, tables, failures }`
//!                                                   | 503 `credential store unavailable` (no usable keys)
//!   `scope` is `user` (every account's file, or `user`'s alone), `shared` or `all`; `tables` maps
//!   `shared_providers` / `user_providers:<id>` to `{ current, rotated, upgraded, empty, failed }`,
//!   `failures` lists `{ table, ref, error }`. A key no available key opens is a failure, never an
//!   error, and its row is left as it was.
//!
//! The seal-on-load migration of a plaintext provider key (capability `rust-provider-key-seal`,
//! cargo feature of the same name, not a default one; provider_key_seal_host.rs): a paired core whose
//! load finds a plaintext key asks the front to seal that account's file under its lock instead of
//! writing it itself:
//!
//! `POST /v1/providers/seal-legacy { user }`        -> 200 `{ ok: true, sealed }`
//!                                                   | 400 `invalid JSON` / `user must be a string` / `invalid user`
//!                                                   | 410 `account removed` | 503 `credential store unavailable` / `busy`
//!                                                   | 500 `seal_failed` / `store_write_failed`
//!   `sealed` counts the keys sealed by this call (0: none left, no file, or a file that is not rows,
//!   which is never rewritten). The answer never holds a key. Without the feature: 404.
//!   With the feature and `NOEVIA_RUST_PROVIDER_KEY_SEAL=1` (the same switch turns core's
//!   migration onto this op), `POST /v1/write` of `providers.json` is refused, 403: the front is the
//!   file's only writer.
//!
//! The preset reload baseline's authority (port contract 2026-11-04 §4, capability
//! `rust-preset-baseline`; model_maint/reload.rs [`crate::model_maint::reload::Guard::bridge`]).
//! Bodies are read losslessly (js_json::wtf16); `origin` is a short lowercase name other than
//! `rust`, `expired` and `stale`; a bad body is 400 `{ error, code }`:
//!
//! `POST /v1/preset-baseline/session { nodeBoot, protocol: 1 }` -> 200 `{ epoch, protocol: 1 }`
//! `POST /v1/preset-baseline/begin { origin }`  -> 200 `{ ticket, gen, epoch, deadlineMs }`
//! `POST /v1/preset-baseline/settle { ticket, outcome: "record"|"forget", before?, rows?, after? }`
//!                                                  -> 200 `{ gen, saved }`
//!                                                   | 409 `{ error, code: "stale_ticket", gen, saved }`
//!                                                     (unknown or expired: forgotten instead)
//! `POST /v1/preset-baseline/invalidate { origin }` -> 200 `{ gen, saved }`
//! `POST /v1/preset-baseline/verdict { current, rows, loaded }` -> 200 `{ safe, reason, changed? }`
//! `POST /v1/preset-baseline/router-text { rows }`  -> 200 `{ text }` (null: unknown)
//!
//! settle and invalidate answer once their write was tried. Without the front's model maintenance
//! (no App) they are 503.
//!
//! The chat approval registry (port contract 2026-11-04 S9, capability `rust-approval-registry`;
//! approval_registry.rs): Node's turn opens a question before it shows the card, then waits for
//! it. The public `POST /api/tool-approvals/{id}` answers it in this process. Without the front's
//! App every op is 503.
//!
//! `POST /v1/approvals/open { user, id, kind: "write"|"route", chat?, scope?, binding?, once? }`
//!                                                  -> 200 `{ opened: true }`
//!                                                   | 409 `{ error, code: "APPROVAL_EXISTS" }`
//!                                                   | 503 `{ error, code: "APPROVALS_FULL" }`
//! `POST /v1/approvals/wait { user, id }`          -> 200 `{ outcome }` once answered or timed out
//!   (`approve` | `deny` | `timeout`; a routing question `cloud` | `local` with `remember`).
//!   A long-poll: when Node drops the request (its turn stopped) the question is withdrawn, so a
//!   later answer finds nothing (#679: stopped, not declined). 404 `{ error }` no such question.
//! `POST /v1/approvals/cancel { user, id }`        -> 200 `{ cancelled }` (opened, never waited)
//! `POST /v1/approvals/granted { user, chat, scope, binding, protocol }` -> 200 `{ granted, ticket? }`
//! `POST /v1/approvals/redeem { user, chat, scope, binding, ticket, protocol }`
//!                                                  -> 200 `{ redeemed, protocol, window_ms }`
//!   Capability `registry-executor-v3`: `protocol` must be that string, or the answer is no grant
//!   (`code: "APPROVAL_PROTOCOL"`), so a Core from before tickets never reads a ticket as approval.
//!   A grant answer authorises nothing by itself: Node redeems its single-use ticket just before
//!   it dispatches the write, and the redeem succeeds only if no revocation of that chat (Node's,
//!   a move, a delete, a failed move, anything) ordered before it under the registry's lock.
//!   The executor rechecks Node's revocation epoch immediately before its outbound write.
//! `POST /v1/approvals/revoke { user, chat }` -> 200 `{ revoked }` only after authenticated Node
//!   epoch acknowledgement; 503 on missing/refused/timed-out acknowledgement. Revocation is still
//!   recorded; Node's pending-revoke backoff retries it. Mutations fence before and after as well.

//!
//! Errors use Node's shapes: 503 `{ error, code: "PROJECTS_BUSY" }` (the lock was held past its
//! wait), 410 `account no longer exists`, 400 a bad request, 413 a body over the limit, 500 else.
//! The body limit is [`BODY_LIMIT`]; a request's file work runs on the blocking pool.

use axum::body::{Body, Bytes};
// Slice7 foundation adds secret-authenticated POST /v1/chat/grant-context {user,chat}
// and POST /v1/chat/move {user,chat,projectId:null|string,frame?}. Holders are tagged
// free/project(id)/absent; generations are canonical decimal strings, bound to the start id.
// A prepared move fences list writers until strict recovery completes. These internal operations
// do NOT change public route ownership or make older Node grants generation-aware; that paired
// migration must be reviewed before the public move switch is enabled.

use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, Response, StatusCode};
use axum::routing::post;
use axum::Router;
use js_json::{wtf16, JValue};
use serde_json::{json, Value};
use server_projects::chat_delete::{self, DeleteError, Kind};
use server_projects::chat_move::{self, Holder, MoveError};
use server_projects::journal;
use server_projects::store::StoreError;
use server_projects::store_api::{self, StoreFile, WriteError};
use server_projects::transcript::{self, Appended, Base, Origin, Saved, TranscriptError};
use std::path::PathBuf;
use std::sync::Arc;

/// A text of [`store_api::TEXT_LIMIT`], JSON-escaped, plus the envelope.
pub const BODY_LIMIT: usize = 2 * store_api::TEXT_LIMIT + 64 * 1024;
pub const TOKEN_HEADER: &str = "x-noevia-store-token";
/// The shortest secret accepted (config.rs).
pub const TOKEN_MIN: usize = 32;

#[derive(Clone)]
pub struct Store {
    pub data_dir: PathBuf,
    pub token: Arc<str>,
    pub switch: server_store::RustProjects,
    /// This container start's NOEVIA_START_ID: a client save leaves the partial of a reply still
    /// running in this start alone (empty: none can be running).
    pub start_id: Arc<str>,
}

fn reply(status: StatusCode, body: &Value) -> Response<Body> {
    reply_text(status, body.to_string())
}

fn reply_text(status: StatusCode, text: String) -> Response<Body> {
    let mut res = Response::new(Body::from(text));
    *res.status_mut() = status;
    res.headers_mut().insert(
        "content-type",
        axum::http::HeaderValue::from_static("application/json"),
    );
    res.headers_mut().insert(
        "cache-control",
        axum::http::HeaderValue::from_static("no-store"),
    );
    res
}

fn error(status: StatusCode, message: &str) -> Response<Body> {
    reply(status, &json!({ "error": message }))
}

fn store_error(e: &StoreError) -> Response<Body> {
    match e {
        StoreError::Busy => reply(
            StatusCode::SERVICE_UNAVAILABLE,
            &json!({ "error": "The project store is busy. Try again shortly.", "code": "PROJECTS_BUSY" }),
        ),
        StoreError::Gone => error(StatusCode::GONE, "account no longer exists"),
        StoreError::InvalidUser => error(StatusCode::BAD_REQUEST, "invalid user"),
        _ => error(StatusCode::INTERNAL_SERVER_ERROR, "Internal error"),
    }
}

fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub(crate) fn authorised(store: &Store, headers: &HeaderMap) -> bool {
    headers
        .get(TOKEN_HEADER)
        .is_some_and(|v| same(v.as_bytes(), store.token.as_bytes()))
}

/// The request's `user` and `file`, or why not (the 400's message).
fn target(body: &Value) -> Result<(String, StoreFile), &'static str> {
    let user = body
        .get("user")
        .and_then(Value::as_str)
        .ok_or("user required")?;
    let file = body
        .get("file")
        .and_then(Value::as_str)
        .and_then(StoreFile::parse)
        .ok_or("file must be projects.json, free-chats.json or providers.json")?;
    Ok((user.to_string(), file))
}

async fn handle(store: Store, headers: HeaderMap, raw: Bytes, write: bool) -> Response<Body> {
    if !authorised(&store, &headers) {
        return error(StatusCode::UNAUTHORIZED, "unauthorised");
    }
    let Ok(body) = serde_json::from_slice::<Value>(&raw) else {
        return error(StatusCode::BAD_REQUEST, "invalid JSON");
    };
    let (user, file) = match target(&body) {
        Ok(t) => t,
        Err(why) => return error(StatusCode::BAD_REQUEST, why),
    };
    // With the front sealing provider keys itself, Node's one providers.json write (its own
    // seal-on-load migration) is refused: the front is then the file's only writer.
    #[cfg(feature = "rust-provider-key-seal")]
    {
        use crate::provider_key_seal_host::{enabled, refuses_node_write, NODE_WRITE_REFUSED};
        if write && refuses_node_write(file == StoreFile::Providers, enabled()) {
            return error(StatusCode::FORBIDDEN, NODE_WRITE_REFUSED);
        }
    }
    let done = tokio::task::spawn_blocking(move || {
        if !write {
            return match store_api::read(&store.data_dir, &user, file) {
                Ok(s) => reply(
                    StatusCode::OK,
                    &json!({ "version": s.version, "text": s.text }),
                ),
                Err(e) => store_error(&e),
            };
        }
        let (Some(version), Some(text)) = (
            body.get("version").and_then(Value::as_str),
            body.get("text").and_then(Value::as_str),
        ) else {
            return error(StatusCode::BAD_REQUEST, "version and text required");
        };
        match store_api::write(&store.data_dir, &user, file, version, text, store.switch) {
            Ok(v) => reply(StatusCode::OK, &json!({ "version": v })),
            Err(WriteError::Conflict(now)) => reply(
                StatusCode::CONFLICT,
                &json!({ "version": now.version, "text": now.text }),
            ),
            Err(WriteError::Invalid(why)) => error(StatusCode::BAD_REQUEST, why),
            Err(WriteError::Store(e)) => store_error(&e),
        }
    })
    .await;
    done.unwrap_or_else(|_| error(StatusCode::INTERNAL_SERVER_ERROR, "Internal error"))
}

/// A transcript op's answer, written losslessly.
fn reply_js(status: StatusCode, body: JValue) -> Response<Body> {
    match wtf16::stringify(&body) {
        Some(text) => reply_text(status, text),
        None => error(StatusCode::INTERNAL_SERVER_ERROR, "Internal error"),
    }
}

fn transcript_error(e: &TranscriptError) -> Response<Body> {
    match e {
        TranscriptError::InvalidChat => error(StatusCode::BAD_REQUEST, "invalid chat id"),
        TranscriptError::Unsanitisable => error(StatusCode::BAD_REQUEST, "invalid history"),
        TranscriptError::Store(e) => store_error(e),
    }
}

fn current_js(c: transcript::Current) -> Vec<(String, JValue)> {
    vec![
        ("history".into(), c.history),
        ("revision".into(), JValue::Str(c.revision)),
        ("exists".into(), JValue::Bool(c.exists)),
    ]
}

#[derive(Clone, Copy)]
enum Op {
    Read,
    Write,
    Append,
    RemoveIf,
}

/// The JSON list at `key`, or the 400 to answer.
fn list<'a>(body: &'a JValue, key: &str) -> Result<&'a [JValue], Box<Response<Body>>> {
    match body.get(key) {
        JValue::Arr(items) => Ok(items),
        _ => Err(Box::new(error(
            StatusCode::BAD_REQUEST,
            &format!("{key} must be a list"),
        ))),
    }
}

/// The request's `origin` (absent or null: `other`), or the 400 to answer.
fn origin(body: &JValue) -> Result<Origin, Box<Response<Body>>> {
    match body.get("origin") {
        JValue::Undefined | JValue::Null => Ok(Origin::Other),
        JValue::Str(s) => Origin::parse(s).ok_or(()),
        _ => Err(()),
    }
    .map_err(|()| {
        Box::new(error(
            StatusCode::BAD_REQUEST,
            "origin must be one of history, import, turn, remove, other",
        ))
    })
}

fn history_op(store: &Store, op: Op, body: &JValue) -> Response<Body> {
    let (Some(user), Some(chat)) = (body.get("user").as_str(), body.get("chat").as_str()) else {
        return error(StatusCode::BAD_REQUEST, "user and chat required");
    };
    let origin = match op {
        Op::Read => Origin::Other,
        _ => match origin(body) {
            Ok(o) => o,
            Err(r) => return *r,
        },
    };
    let data_dir = store.data_dir.as_path();
    match op {
        Op::Read => match transcript::read(data_dir, user, chat) {
            Ok(c) => reply_js(StatusCode::OK, JValue::Obj(current_js(c))),
            Err(e) => transcript_error(&e),
        },
        Op::Write => {
            let history = match list(body, "history") {
                Ok(h) => h,
                Err(r) => return *r,
            };
            let base = match (body.get("baseRevision"), body.get("ifAbsent")) {
                (JValue::Str(r), JValue::Undefined | JValue::Null | JValue::Bool(false)) => {
                    Base::Revision(r.clone())
                }
                (JValue::Undefined | JValue::Null, JValue::Bool(true)) => Base::Absent,
                (
                    JValue::Undefined | JValue::Null,
                    JValue::Undefined | JValue::Null | JValue::Bool(false),
                ) => Base::Any,
                _ => {
                    return error(
                        StatusCode::BAD_REQUEST,
                        "baseRevision must be a string, ifAbsent true, not both",
                    )
                }
            };
            let supersede =
                (body.get("supersedePartial").as_bool() == Some(true)).then_some(&*store.start_id);
            match transcript::write_as(data_dir, user, chat, history, &base, supersede, origin) {
                Ok(Saved::Saved { revision }) => reply_js(
                    StatusCode::OK,
                    JValue::obj([("revision", JValue::Str(revision))]),
                ),
                Ok(Saved::Conflict { current, proposed }) => {
                    let mut items = current_js(current);
                    items.push(("proposedRevision".into(), JValue::Str(proposed)));
                    reply_js(StatusCode::CONFLICT, JValue::Obj(items))
                }
                Ok(Saved::Deleted) => reply(
                    StatusCode::GONE,
                    &json!({ "error": "This chat was deleted.", "code": "CHAT_DELETED" }),
                ),
                Err(e) => transcript_error(&e),
            }
        }
        Op::Append => {
            let Some(message) = body.get("message").as_str() else {
                return error(StatusCode::BAD_REQUEST, "message required");
            };
            let entry = body.get("entry");
            if !matches!(entry, JValue::Obj(_)) {
                return error(StatusCode::BAD_REQUEST, "entry must be an object");
            }
            match transcript::append_if_last_as(data_dir, user, chat, message, entry, origin) {
                Ok(done) => {
                    let mut items =
                        vec![("outcome".to_string(), JValue::Str(done.outcome().into()))];
                    if let Appended::Saved { revision } = done {
                        items.push(("revision".into(), JValue::Str(revision)));
                    }
                    reply_js(StatusCode::OK, JValue::Obj(items))
                }
                Err(e) => transcript_error(&e),
            }
        }
        Op::RemoveIf => {
            let history = match list(body, "history") {
                Ok(h) => h,
                Err(r) => return *r,
            };
            match transcript::remove_if_as(data_dir, user, chat, history, origin) {
                Ok(removed) => reply(StatusCode::OK, &json!({ "removed": removed })),
                Err(e) => transcript_error(&e),
            }
        }
    }
}

async fn handle_history(store: Store, headers: HeaderMap, raw: Bytes, op: Op) -> Response<Body> {
    if !authorised(&store, &headers) {
        return error(StatusCode::UNAUTHORIZED, "unauthorised");
    }
    let done = tokio::task::spawn_blocking(move || {
        let Ok(text) = std::str::from_utf8(&raw) else {
            return error(StatusCode::BAD_REQUEST, "invalid JSON");
        };
        match wtf16::parse(text) {
            Ok(body @ JValue::Obj(_)) => history_op(&store, op, &body),
            _ => error(StatusCode::BAD_REQUEST, "invalid JSON"),
        }
    })
    .await;
    done.unwrap_or_else(|_| error(StatusCode::INTERNAL_SERVER_ERROR, "Internal error"))
}

fn chat_delete_op(store: &Store, body: &JValue) -> Response<Body> {
    let (Some(user), Some(chat)) = (body.get("user").as_str(), body.get("chat").as_str()) else {
        return error(StatusCode::BAD_REQUEST, "user and chat required");
    };
    let kind = match (body.get("kind").as_str(), body.get("projectId")) {
        (Some("free"), JValue::Undefined | JValue::Null) => Kind::Free,
        (Some("unlisted"), JValue::Undefined | JValue::Null) => Kind::Unlisted,
        (Some("project"), JValue::Str(p)) => Kind::Project(p),
        _ => {
            return error(
                StatusCode::BAD_REQUEST,
                "kind must be free, unlisted, or project with a projectId",
            )
        }
    };
    let origin = match body.get("origin") {
        JValue::Undefined | JValue::Null => Origin::Remove,
        _ => match origin(body) {
            Ok(o) => o,
            Err(r) => return *r,
        },
    };
    match chat_delete::delete(&store.data_dir, user, chat, kind, origin, store.switch) {
        Ok(o) => reply(
            StatusCode::OK,
            &json!({ "deleted": o.deleted, "swept": o.swept, "leftovers": o.leftovers }),
        ),
        Err(DeleteError::InvalidChat) => error(StatusCode::BAD_REQUEST, "invalid chat id"),
        Err(DeleteError::Listed) => reply(
            StatusCode::CONFLICT,
            &json!({ "error": "a list still holds this chat", "code": "CHAT_LISTED" }),
        ),
        Err(DeleteError::Unsupported) => error(StatusCode::INTERNAL_SERVER_ERROR, "Internal error"),
        Err(DeleteError::Store(e)) => store_error(&e),
    }
}

async fn handle_chat_delete(store: Store, headers: HeaderMap, raw: Bytes) -> Response<Body> {
    if !authorised(&store, &headers) {
        return error(StatusCode::UNAUTHORIZED, "unauthorised");
    }
    let done = tokio::task::spawn_blocking(move || {
        let Ok(text) = std::str::from_utf8(&raw) else {
            return error(StatusCode::BAD_REQUEST, "invalid JSON");
        };
        match wtf16::parse(text) {
            Ok(body @ JValue::Obj(_)) => chat_delete_op(&store, &body),
            _ => error(StatusCode::BAD_REQUEST, "invalid JSON"),
        }
    })
    .await;
    done.unwrap_or_else(|_| error(StatusCode::INTERNAL_SERVER_ERROR, "Internal error"))
}

fn move_error(problem: MoveError) -> Response<Body> {
    match problem {
        MoveError::Store(StoreError::Busy) => {
            let mut response = store_error(&StoreError::Busy);
            response
                .headers_mut()
                .insert("retry-after", axum::http::HeaderValue::from_static("1"));
            response
        }
        MoveError::Store(e) => store_error(&e),
        MoveError::Invalid => error(StatusCode::BAD_REQUEST, "invalid chat move or start id"),
        MoveError::NotFound => error(StatusCode::NOT_FOUND, "no such chat or project"),
        MoveError::Ambiguous => reply(
            StatusCode::CONFLICT,
            &json!({"error":"ambiguous canonical chat identity","code":"CHAT_ID_AMBIGUOUS"}),
        ),
        MoveError::Capacity => reply(
            StatusCode::CONFLICT,
            &json!({"error":"the move would evict chat metadata","code":"CHAT_DESTINATION_FULL"}),
        ),
    }
}

fn chat_move_op(store: &Store, body: &JValue, moving: bool) -> Response<Body> {
    let (Some(user), Some(chat)) = (body.get("user").as_str(), body.get("chat").as_str()) else {
        return error(StatusCode::BAD_REQUEST, "user and chat required");
    };
    if !moving {
        return match chat_move::grant_context(&store.data_dir, user, chat, &store.start_id) {
            Ok(context) => reply(StatusCode::OK, &context.json()),
            Err(e) => move_error(e),
        };
    }
    let destination = match body.get("projectId") {
        JValue::Null => Holder::Free,
        JValue::Str(id) => Holder::Project(id.clone()),
        _ => return error(StatusCode::BAD_REQUEST, "projectId (or null) required"),
    };
    let patch = match body.get("frame") {
        JValue::Undefined => None,
        value => Some(value),
    };
    match chat_move::move_chat(
        &store.data_dir,
        user,
        chat,
        destination,
        patch,
        &store.start_id,
    ) {
        Ok(moved) => reply(
            StatusCode::OK,
            &json!({"from":moved.from.json(),"to":moved.to.json(),"generation":moved.generation}),
        ),
        Err(e) => move_error(e),
    }
}

async fn handle_chat_move(
    store: Store,
    headers: HeaderMap,
    raw: Bytes,
    moving: bool,
) -> Response<Body> {
    if !authorised(&store, &headers) {
        return error(StatusCode::UNAUTHORIZED, "unauthorised");
    }
    tokio::task::spawn_blocking(move || {
        let Ok(text) = std::str::from_utf8(&raw) else {
            return error(StatusCode::BAD_REQUEST, "invalid JSON");
        };
        match wtf16::parse(text) {
            Ok(body @ JValue::Obj(_)) => chat_move_op(&store, &body, moving),
            _ => error(StatusCode::BAD_REQUEST, "invalid JSON"),
        }
    })
    .await
    .unwrap_or_else(|_| error(StatusCode::INTERNAL_SERVER_ERROR, "Internal error"))
}

async fn handle_changes(store: Store, headers: HeaderMap, raw: Bytes) -> Response<Body> {
    if !authorised(&store, &headers) {
        return error(StatusCode::UNAUTHORIZED, "unauthorised");
    }
    let Ok(body) = serde_json::from_slice::<Value>(&raw) else {
        return error(StatusCode::BAD_REQUEST, "invalid JSON");
    };
    let Some(user) = body.get("user").and_then(Value::as_str).map(str::to_string) else {
        return error(StatusCode::BAD_REQUEST, "user required");
    };
    let after = match body.get("after") {
        None | Some(Value::Null) => 0,
        Some(v) => match v.as_u64() {
            Some(n) => n,
            None => {
                return error(
                    StatusCode::BAD_REQUEST,
                    "after must be a non-negative integer",
                )
            }
        },
    };
    let done =
        tokio::task::spawn_blocking(move || match journal::read(&store.data_dir, &user, after) {
            Ok(c) => reply(
                StatusCode::OK,
                &json!({
                    "entries": c.entries,
                    "oldestSeq": c.oldest_seq,
                    "latestSeq": c.latest_seq,
                    "more": c.more,
                    "start": &*store.start_id,
                }),
            ),
            Err(e) => store_error(&e),
        })
        .await;
    done.unwrap_or_else(|_| error(StatusCode::INTERNAL_SERVER_ERROR, "Internal error"))
}

fn history_route(op: Op) -> axum::routing::MethodRouter<Store> {
    post(move |State(s): State<Store>, h: HeaderMap, b: Bytes| handle_history(s, h, b, op))
}

pub fn router(store: Store) -> Router {
    Router::new()
        .route(
            "/v1/chat/grant-context",
            post(|State(s): State<Store>, h: HeaderMap, b: Bytes| handle_chat_move(s, h, b, false)),
        )
        .route(
            "/v1/chat/move",
            post(|State(s): State<Store>, h: HeaderMap, b: Bytes| handle_chat_move(s, h, b, true)),
        )
        .route("/v1/history/read", history_route(Op::Read))
        .route("/v1/history/write", history_route(Op::Write))
        .route("/v1/history/append-if-last", history_route(Op::Append))
        .route("/v1/history/remove-if", history_route(Op::RemoveIf))
        .route(
            "/v1/chat/delete",
            post(|State(s): State<Store>, h: HeaderMap, b: Bytes| handle_chat_delete(s, h, b)),
        )
        .route(
            "/v1/changes/read",
            post(|State(s): State<Store>, h: HeaderMap, b: Bytes| handle_changes(s, h, b)),
        )
        .route(
            "/v1/read",
            post(|State(s): State<Store>, h: HeaderMap, b: Bytes| handle(s, h, b, false)),
        )
        .route(
            "/v1/write",
            post(|State(s): State<Store>, h: HeaderMap, b: Bytes| handle(s, h, b, true)),
        )
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .with_state(store)
}

/// Serves the store on `listener` until `shutdown`.
pub fn router_with_context(
    store: Store,
    context: Option<Arc<crate::feature_context::Layer>>,
) -> Router {
    let feature_store = store.clone();
    router(store).route(
        "/v1/features/context",
        post(move |request: axum::http::Request<Body>| {
            let store = feature_store.clone();
            let context = context.clone();
            async move { crate::feature_context::serve(context, store, request).await }
        }),
    )
}

/// [`router_with_context`] plus the operations that need the front's [`crate::App`] (its cowork.db
/// writer and credential keys): `POST /v1/storage/legacy-webdav` (sbstndalton/noevia#2190 round 4)
/// and `POST /v1/chatgpt/{session,reject,catalogue,disconnect,connected}` (round 5).
pub fn router_with_app(
    store: Store,
    context: Option<Arc<crate::feature_context::Layer>>,
    app: Option<Arc<crate::App>>,
) -> Router {
    let roles_route = crate::auto_roles_routes::store_route(store.clone(), app.clone());
    let storage_store = store.clone();
    let storage_app = app.clone();
    let mut router = router_with_context(store.clone(), context).route(
        "/v1/storage/legacy-webdav",
        post(move |headers: HeaderMap, raw: Bytes| {
            let store = storage_store.clone();
            let app = storage_app.clone();
            async move { legacy_webdav(store, app, headers, raw).await }
        }),
    );
    router = router.merge(crate::machine_service::router(store.clone(), app.clone()));
    // Track R14: core's writeProjectTextFile, asked only under core's NOEVIA_RUST_PROJECT_WRITE.
    #[cfg(feature = "rust-storage-reads")]
    {
        router = crate::text_write_op::route(router, store.clone(), app.clone());
    }
    let reranker_store = store.clone();
    let reranker_app = app.clone();
    router = router.route(
        "/v1/reranker/settings",
        post(move |headers: HeaderMap, raw: Bytes| {
            let store = reranker_store.clone();
            let app = reranker_app.clone();
            async move {
                if !authorised(&store, &headers) {
                    return error(StatusCode::UNAUTHORIZED, "unauthorized");
                }
                let Some(app) = app else {
                    return error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "Reranker settings are unavailable.",
                    );
                };
                let Some(installed) = crate::reranker_settings::parse_consumer_request(&raw) else {
                    return error(StatusCode::BAD_REQUEST, "invalid JSON");
                };
                crate::reranker_routes::internal(app, installed).await
            }
        }),
    );
    router = router.merge(roles_route);
    // Rust port track R4: Node's project search through the native one (native_retrieval.rs).
    let retrieval_store = store.clone();
    let retrieval_app = app.clone();
    router = router.route(
        "/v1/retrieval/search",
        post(move |headers: HeaderMap, raw: Bytes| {
            let store = retrieval_store.clone();
            let app = retrieval_app.clone();
            async move {
                if !authorised(&store, &headers) {
                    return error(StatusCode::UNAUTHORIZED, "unauthorized");
                }
                let Some(app) = app else {
                    return reply(StatusCode::OK, &json!({ "defer": "unavailable" }));
                };
                let (status, body) = crate::native_retrieval::store_answer(app, &raw).await;
                reply_text(
                    StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                    body,
                )
            }
        }),
    );
    // Port contract 2026-11-04 RS-1: the preset reload baseline's authority.
    router = router.merge(preset_baseline_routes(
        store.clone(),
        app.as_ref().map(|a| a.config.maint.guard.clone()),
    ));
    // #2516: Core's half of the native auto-tune runner (its prepareLoad's re-read, its "tuning").
    router = router.merge(crate::autotune_runner::core_routes(
        store.clone(),
        app.as_ref().and_then(|a| a.config.autotune.clone()),
    ));
    // Port contract 2026-11-04 S9: the chat approval registry (approval_registry.rs).
    for op in ["open", "wait", "cancel", "granted", "redeem", "revoke"] {
        let (store, app) = (store.clone(), app.clone());
        router = router.route(
            &format!("/v1/approvals/{op}"),
            post(move |headers: HeaderMap, raw: Bytes| {
                let (store, app) = (store.clone(), app.clone());
                async move { approvals_op(store, app, headers, raw, op).await }
            }),
        );
    }
    // Port contract row H: Node's session with the inference admission lease authority.
    router = router.merge(inference_admission_routes(store.clone()));
    // Port contract row J: the maintenance lease authority, for Node's maintenance gate.
    router = router.merge(maintenance_lease_routes(
        store.clone(),
        app.as_ref().map(|a| a.config.maint.authority.clone()),
    ));
    // Track R12: the usage writer (usage_writes.rs), called by core's usage.cjs only with
    // NOEVIA_RUST_USAGE_WRITES=1.
    let usage_store = store.clone();
    router = router.route(
        "/v1/usage/record",
        post(move |headers: HeaderMap, raw: Bytes| {
            let store = usage_store.clone();
            async move { usage_record(store, headers, raw).await }
        }),
    );
    // sbstndalton/noevia#2190 round 6: the provider keys' re-seal (provider_reseal.rs).
    let reseal_store = store.clone();
    router = router.route(
        "/v1/providers/reseal",
        post(move |headers: HeaderMap, raw: Bytes| {
            let store = reseal_store.clone();
            async move { providers_reseal(store, headers, raw).await }
        }),
    );
    // The seal-on-load migration of a plaintext provider key (provider_key_seal_host.rs), built only
    // with the cargo feature rust-provider-key-seal; 404 otherwise.
    let seal_store = store.clone();
    router = router.route(
        "/v1/providers/seal-legacy",
        post(move |headers: HeaderMap, raw: Bytes| {
            let store = seal_store.clone();
            async move { providers_seal_legacy(store, headers, raw).await }
        }),
    );
    // sbstndalton/noevia#2190 round 5: Sign in with ChatGPT's token broker
    // (chatgpt_oauth_routes.rs `internal_op`), behind the same secret.
    for op in ["session", "reject", "catalogue", "disconnect", "connected"] {
        let (store, app) = (store.clone(), app.clone());
        router = router.route(
            &format!("/v1/chatgpt/{op}"),
            post(move |headers: HeaderMap, raw: Bytes| {
                let (store, app) = (store.clone(), app.clone());
                async move { chatgpt_op(store, app, headers, raw, op).await }
            }),
        );
    }
    // sbstndalton/noevia#2190 round 7: Google Drive's token broker (connector_routes.rs `internal_op`).
    for op in [
        "session",
        "reject",
        "disconnect",
        "reseal",
        "tool",
        "target",
    ] {
        let (store, app) = (store.clone(), app.clone());
        router = router.route(
            &format!("/v1/gdrive/{op}"),
            post(move |headers: HeaderMap, raw: Bytes| {
                let (store, app) = (store.clone(), app.clone());
                async move { gdrive_op(store, app, headers, raw, op).await }
            }),
        );
    }
    // Track R5: the chat's Offline Wikipedia tools (kiwix_tools.rs), behind NOEVIA_RUST_KIWIX_TOOLS, same secret.
    {
        let (store, app) = (store.clone(), app.clone());
        router = router.route(
            "/v1/kiwix/tool",
            post(move |headers: HeaderMap, raw: Bytes| {
                let (store, app) = (store.clone(), app.clone());
                async move {
                    if !authorised(&store, &headers) {
                        return error(StatusCode::UNAUTHORIZED, "unauthorised");
                    }
                    crate::kiwix_tools::internal_op(app, &raw).await
                }
            }),
        );
    }
    // `rust-chat-mirror-v1`: Node's triggers for the chat mirror schedule (chat_mirror.rs), same secret.
    for op in ["schedule", "touch"] {
        let (store, app) = (store.clone(), app.clone());
        router = router.route(
            &format!("/v1/chat-mirror/{op}"),
            post(move |headers: HeaderMap, raw: Bytes| {
                let (store, app) = (store.clone(), app.clone());
                async move { chat_mirror_op(store, app, headers, raw, op).await }
            }),
        );
    }
    // sbstndalton/noevia#2202: the MCP credential broker (mcp_routes.rs `internal_op`), same secret.
    for op in [
        "session",
        "key",
        "reject",
        "start",
        "client",
        "client-info",
        "forget",
        "key-set",
        "reseal",
        "discovery",
        "call",
    ] {
        let (store, app) = (store.clone(), app.clone());
        router = router.route(
            &format!("/v1/mcp/{op}"),
            post(move |headers: HeaderMap, raw: Bytes| {
                let (store, app) = (store.clone(), app.clone());
                async move { mcp_op(store, app, headers, raw, op).await }
            }),
        );
    }
    // sbstndalton/noevia#2446 slice 4b: the coworker conversation's `space_page_save` tool, same secret.
    let page_store = store.clone();
    router = router.route(
        "/v1/specialists/page-save",
        // The layer above only wraps the routes added before it; a page of 512 KiB of control characters is
        // 3 MiB of JSON, past the extractor's own 2 MiB default.
        post(move |headers: HeaderMap, raw: Bytes| {
            let store = page_store.clone();
            async move {
                if !authorised(&store, &headers) {
                    return error(StatusCode::UNAUTHORIZED, "unauthorised");
                }
                crate::specialists_routes::page_save_internal(store.data_dir.clone(), &raw).await
            }
        })
        .layer(DefaultBodyLimit::max(BODY_LIMIT)),
    );
    // Row V: the code-sandbox egress control (code_egress.rs), same secret.
    for op in ["status", "grant", "activity", "revoke", "forget"] {
        let (store, app) = (store.clone(), app.clone());
        router = router.route(
            &format!("/v1/egress/{op}"),
            post(move |headers: HeaderMap, raw: Bytes| {
                let (store, app) = (store.clone(), app.clone());
                async move { egress_op(store, app, headers, raw, op).await }
            }),
        );
    }
    // Port contract S9 (re-review 1ed3a14): Node's store move and delete revoke the chat's grant
    // and advance its revocation epoch before the change and again after it, whatever the outcome,
    // so every grant redeem orders strictly before or after them.
    if let Some(app) = app {
        let store = store.clone();
        router = router.layer(axum::middleware::from_fn(
            move |request: axum::http::Request<Body>, next: axum::middleware::Next| {
                let (app, store) = (Arc::clone(&app), store.clone());
                async move { revoking_chat_change(app, store, request, next).await }
            },
        ));
    }
    router
}

/// `POST /v1/chat-mirror/schedule {user, chatId|null, immediate?}` and `/touch {user}`: Node's
/// triggers for the mirror schedule (a project change, an import, a request start). 200 `{}` when taken;
/// 400 for a body that is not that; 503 while the schedule is not running.
async fn chat_mirror_op(
    store: Store,
    app: Option<Arc<crate::App>>,
    headers: HeaderMap,
    raw: Bytes,
    op: &'static str,
) -> Response<Body> {
    if !authorised(&store, &headers) {
        return error(StatusCode::UNAUTHORIZED, "unauthorised");
    }
    let Some(mirror) = app.as_ref().and_then(|a| a.chat_mirror.get()) else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "chat mirror unavailable");
    };
    let Ok(body) = serde_json::from_slice::<Value>(&raw) else {
        return error(StatusCode::BAD_REQUEST, "invalid JSON");
    };
    let Some(user) = body
        .get("user")
        .and_then(Value::as_str)
        .filter(|u| !u.is_empty() && u.len() <= 1024)
    else {
        return error(StatusCode::BAD_REQUEST, "user required");
    };
    if op == "touch" {
        mirror.touch(user);
    } else {
        let chat = match body.get("chatId") {
            None | Some(Value::Null) => None,
            Some(Value::String(c)) if !c.is_empty() && c.len() <= 1024 => Some(c.as_str()),
            Some(_) => return error(StatusCode::BAD_REQUEST, "chatId must be a string or null"),
        };
        let immediate = body.get("immediate").and_then(Value::as_bool) == Some(true);
        mirror.schedule(user, chat, immediate);
    }
    reply(StatusCode::OK, &json!({}))
}

/// `POST /v1/egress/{op}` (see code_egress.rs): 401 without the secret, 503 while unconfigured.
async fn egress_op(
    store: Store,
    app: Option<Arc<crate::App>>,
    headers: HeaderMap,
    raw: Bytes,
    op: &'static str,
) -> Response<Body> {
    if !authorised(&store, &headers) {
        return error(StatusCode::UNAUTHORIZED, "unauthorised");
    }
    let issuer = app.and_then(|a| a.code_egress.clone());
    if op == "status" && issuer.is_none() {
        return reply(StatusCode::OK, &crate::code_egress::unconfigured_status());
    }
    let (status, body) = crate::code_egress::internal_op(issuer, op, &raw).await;
    reply(
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        &body,
    )
}

/// The bodies of the preset baseline bridge: two preset texts and the router's rows.
pub const PRESET_BASELINE_LIMIT: usize =
    2 * preset_reload::MAX_INPUT_BYTES + 16 * 1024 * 1024 + 64 * 1024;

/// `POST /v1/inference-admission/session` (engine_admission::authority): a Node process start
/// registers with this process's one inference admission authority and is issued its incarnation.
pub fn inference_admission_routes(store: Store) -> Router {
    use engine_admission::authority;
    Router::new()
        .route(
            authority::SESSION_ROUTE,
            post(move |headers: HeaderMap, raw: Bytes| {
                let store = store.clone();
                async move {
                    if !authorised(&store, &headers) {
                        return error(StatusCode::UNAUTHORIZED, "unauthorised");
                    }
                    let Ok(body @ Value::Object(_)) = serde_json::from_slice::<Value>(&raw) else {
                        return error(StatusCode::BAD_REQUEST, "invalid JSON");
                    };
                    let (status, answer) = authority::global().answer_session(&body);
                    reply(
                        StatusCode::from_u16(status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
                        &answer,
                    )
                }
            }),
        )
        .layer(DefaultBodyLimit::max(authority::BODY_LIMIT))
}

/// `POST /v1/maintenance-lease/{op}` (model_maint/lease.rs), answered by `authority` (`None`: 503,
/// so Node's holds fail closed).
pub fn maintenance_lease_routes(
    store: Store,
    authority: Option<crate::model_maint::lease::Authority>,
) -> Router {
    use crate::model_maint::lease;
    let mut router = Router::new();
    for op in lease::OPS {
        let (store, authority) = (store.clone(), authority.clone());
        router = router.route(
            &format!("{}/{op}", lease::ROUTE_PREFIX),
            post(move |headers: HeaderMap, raw: Bytes| {
                let (store, authority) = (store.clone(), authority.clone());
                async move {
                    if !authorised(&store, &headers) {
                        return error(StatusCode::UNAUTHORIZED, "unauthorised");
                    }
                    let Some(authority) = authority else {
                        return error(
                            StatusCode::SERVICE_UNAVAILABLE,
                            "The maintenance lease authority is unavailable.",
                        );
                    };
                    let body = if raw.iter().all(u8::is_ascii_whitespace) {
                        json!({})
                    } else {
                        match serde_json::from_slice::<Value>(&raw) {
                            Ok(b @ Value::Object(_)) => b,
                            _ => return error(StatusCode::BAD_REQUEST, "invalid JSON"),
                        }
                    };
                    lease::answer_node(&authority, op, &body).await
                }
            }),
        );
    }
    router.layer(DefaultBodyLimit::max(lease::BODY_LIMIT))
}

/// `POST /v1/preset-baseline/{op}` (see the header), answered by `guard` (`None`: 503).
pub fn preset_baseline_routes(
    store: Store,
    guard: Option<crate::model_maint::reload::Guard>,
) -> Router {
    let mut router = Router::new();
    for op in crate::model_maint::reload::BRIDGE_OPS {
        let (store, guard) = (store.clone(), guard.clone());
        router = router.route(
            &format!("/v1/preset-baseline/{op}"),
            post(move |headers: HeaderMap, raw: Bytes| {
                let (store, guard) = (store.clone(), guard.clone());
                async move { preset_baseline(store, guard, headers, raw, op).await }
            }),
        );
    }
    router.layer(DefaultBodyLimit::max(PRESET_BASELINE_LIMIT))
}

async fn preset_baseline(
    store: Store,
    guard: Option<crate::model_maint::reload::Guard>,
    headers: HeaderMap,
    raw: Bytes,
    op: &'static str,
) -> Response<Body> {
    if !authorised(&store, &headers) {
        return error(StatusCode::UNAUTHORIZED, "unauthorised");
    }
    let Some(guard) = guard else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "preset reload baseline unavailable",
        );
    };
    // The bodies can be large and settle waits for its write: the blocking pool.
    let done = tokio::task::spawn_blocking(move || {
        let Ok(text) = std::str::from_utf8(&raw) else {
            return error(StatusCode::BAD_REQUEST, "invalid JSON");
        };
        match wtf16::parse(text) {
            Ok(body @ JValue::Obj(_)) => {
                let (status, answer) = guard.bridge(op, &body);
                reply_js(
                    StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                    answer,
                )
            }
            _ => error(StatusCode::BAD_REQUEST, "invalid JSON"),
        }
    })
    .await;
    done.unwrap_or_else(|_| error(StatusCode::INTERNAL_SERVER_ERROR, "Internal error"))
}

/// `/v1/chat/move` and `/v1/chat/delete` with the chat's grant revoked before and after.
async fn revoking_chat_change(
    app: Arc<crate::App>,
    store: Store,
    request: axum::http::Request<Body>,
    next: axum::middleware::Next,
) -> Response<Body> {
    let path = request.uri().path();
    if (path != "/v1/chat/move" && path != "/v1/chat/delete")
        || !authorised(&store, request.headers())
    {
        return next.run(request).await;
    }
    let (parts, body) = request.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, BODY_LIMIT).await else {
        return error(StatusCode::PAYLOAD_TOO_LARGE, "Request exceeds size limit");
    };
    let target = serde_json::from_slice::<Value>(&bytes).ok().and_then(|v| {
        Some((
            v.get("user")?.as_str()?.to_owned(),
            v.get("chat")?.as_str()?.to_owned(),
        ))
    });
    // Each revoke completes only once its chat is drained (re-review 689d17a P1-1).
    if let Some((user, chat)) = &target {
        if app.revoke_approvals(user, chat).await.is_err() {
            return error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Approval revocation pending; retry",
            );
        }
    }
    let response = next
        .run(axum::http::Request::from_parts(parts, Body::from(bytes)))
        .await;
    if let Some((user, chat)) = &target {
        if app.revoke_approvals(user, chat).await.is_err() {
            return error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Approval revocation pending; retry",
            );
        }
    }
    response
}

/// `POST /v1/approvals/{op}` (see the header).
async fn approvals_op(
    store: Store,
    app: Option<Arc<crate::App>>,
    headers: HeaderMap,
    raw: Bytes,
    op: &'static str,
) -> Response<Body> {
    use crate::approval_registry::{DecideError, Kind, OpenError, Question};
    if !authorised(&store, &headers) {
        return error(StatusCode::UNAUTHORIZED, "unauthorised");
    }
    let Some(app) = app else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "approval registry unavailable",
        );
    };
    let Ok(body) = serde_json::from_slice::<Value>(&raw) else {
        return error(StatusCode::BAD_REQUEST, "invalid JSON");
    };
    let Some(user) = body
        .get("user")
        .and_then(Value::as_str)
        .filter(|u| !u.is_empty())
        .map(str::to_owned)
    else {
        return error(StatusCode::BAD_REQUEST, "user required");
    };
    // An absent or null optional field is none; any other non-string is a bad request.
    let text = |key: &str| -> Result<Option<String>, ()> {
        match body.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(_) => Err(()),
        }
    };
    let id = text("id").ok().flatten().unwrap_or_default();
    let missing = || {
        error(
            StatusCode::NOT_FOUND,
            server_account::tool_approvals::MISSING,
        )
    };
    match op {
        "open" => {
            let Some(kind) = body
                .get("kind")
                .and_then(Value::as_str)
                .and_then(Kind::parse)
            else {
                return error(StatusCode::BAD_REQUEST, "kind must be 'write' or 'route'");
            };
            let (Ok(chat), Ok(scope)) = (text("chat"), text("scope")) else {
                return error(StatusCode::BAD_REQUEST, "chat and scope must be strings");
            };
            let binding = body.get("binding").filter(|b| !b.is_null()).cloned();
            let once = body.get("once").and_then(Value::as_bool) == Some(true);
            match app.approvals.open(Question {
                id,
                user,
                kind,
                chat,
                scope,
                binding,
                once,
            }) {
                Ok(()) => reply(StatusCode::OK, &json!({"opened":true})),
                Err(OpenError::Invalid) => error(StatusCode::BAD_REQUEST, "invalid approval id"),
                Err(OpenError::Duplicate) => reply(
                    StatusCode::CONFLICT,
                    &json!({"error":"approval already open","code":"APPROVAL_EXISTS"}),
                ),
                Err(OpenError::Capacity) => reply(
                    StatusCode::SERVICE_UNAVAILABLE,
                    &json!({"error":"too many open approvals","code":"APPROVALS_FULL"}),
                ),
                Err(OpenError::Unavailable) => error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "approval registry unavailable",
                ),
            }
        }
        "wait" => match app.approvals.wait(&user, &id).await {
            Ok(outcome) => reply(StatusCode::OK, &outcome.json()),
            Err(DecideError::Missing | DecideError::Choice) => missing(),
            Err(DecideError::Unavailable) => error(
                StatusCode::SERVICE_UNAVAILABLE,
                "approval registry unavailable",
            ),
        },
        "cancel" => reply(
            StatusCode::OK,
            &json!({"cancelled": app.approvals.cancel(&user, &id)}),
        ),
        "granted" | "revoke" | "redeem" => {
            let (Ok(Some(chat)), Ok(scope)) = (text("chat"), text("scope")) else {
                return error(StatusCode::BAD_REQUEST, "chat required");
            };
            if op == "revoke" {
                return match app.revoke_approvals(&user, &chat).await {
                    Ok(revoked) => reply(StatusCode::OK, &json!({"revoked":revoked})),
                    Err(_) => error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "Approval revocation pending; retry",
                    ),
                };
            }
            // Re-review 689d17a P1-2: a caller that does not name the redeem protocol (a Core from
            // before tickets, which would read a ticketed answer as plain approval) gets no grant.
            if text("protocol").ok().flatten().as_deref()
                != Some(crate::approval_registry::PROTOCOL)
            {
                return reply(
                    StatusCode::OK,
                    &json!({"granted": false, "redeemed": false, "code": "APPROVAL_PROTOCOL"}),
                );
            }
            let binding = body.get("binding").filter(|b| !b.is_null()).cloned();
            let ticket = text("ticket").ok().flatten();
            if op == "redeem" && ticket.as_deref().is_none_or(str::is_empty) {
                return error(StatusCode::BAD_REQUEST, "ticket required");
            }
            let scope = scope.unwrap_or_default();
            // The live grant context is a store read under the chat's lock: the blocking pool.
            let registry = Arc::clone(&app.approvals);
            let (check_user, check_chat) = (user.clone(), chat.clone());
            let answer = tokio::task::spawn_blocking(move || {
                let approvals = registry;
                let use_ticket = if op == "redeem" { ticket.as_deref() } else { None };
                let answer = approvals.check(&user, &chat, &scope, binding.as_ref(), use_ticket);
                let body = match answer {
                    Ok(crate::approval_registry::GrantUse::Redeemed(redeemed)) => Some(json!({
                        "redeemed":redeemed,"protocol":crate::approval_registry::PROTOCOL,
                        "window_ms":u64::try_from(approvals.window().as_millis()).unwrap_or(u64::MAX),
                    })),
                    Ok(crate::approval_registry::GrantUse::Ticket(Some(t))) => Some(json!({"granted":true,"ticket":t})),
                    Ok(crate::approval_registry::GrantUse::Ticket(None)) => Some(json!({"granted":false})),
                    Err(_) => None,
                };
                (body, approvals.pending_invalidation(&user, &chat))
            })
            .await;
            match answer {
                Ok((None, _)) => {
                    app.drain_approval_invalidations();
                    error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "Approval revocation pending; retry",
                    )
                }
                Ok((Some(body), Ok(invalidated))) => {
                    if app
                        .confirm_approval_invalidation(&check_user, &check_chat, invalidated)
                        .await
                        .is_err()
                    {
                        return error(
                            StatusCode::SERVICE_UNAVAILABLE,
                            "Approval revocation pending; retry",
                        );
                    }
                    reply(StatusCode::OK, &body)
                }
                Ok((_, Err(_))) => error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Approval revocation pending; retry",
                ),
                Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "Internal error"),
            }
        }
        _ => error(StatusCode::NOT_FOUND, "not found"),
    }
}

async fn gdrive_op(
    store: Store,
    app: Option<Arc<crate::App>>,
    headers: HeaderMap,
    raw: Bytes,
    op: &'static str,
) -> Response<Body> {
    if !authorised(&store, &headers) {
        return error(StatusCode::UNAUTHORIZED, "unauthorised");
    }
    crate::connector_routes::internal_op(app, op, &raw).await
}

async fn mcp_op(
    store: Store,
    app: Option<Arc<crate::App>>,
    headers: HeaderMap,
    raw: Bytes,
    op: &'static str,
) -> Response<Body> {
    if !authorised(&store, &headers) {
        return error(StatusCode::UNAUTHORIZED, "unauthorised");
    }
    #[cfg(feature = "rust-storage-reads")]
    {
        crate::mcp_routes::internal_op(app, op, &raw).await
    }
    #[cfg(not(feature = "rust-storage-reads"))]
    {
        let _ = (app, raw, op);
        error(StatusCode::NOT_FOUND, "not found")
    }
}

/// `POST /v1/usage/record { user, kind: "reply", model, usage } | { user, kind: "tool", name }` (track
/// R12): core usage.cjs `recordUsage` / `recordToolUse` for that account, made here
/// (usage_writes.rs). 200 `{ ok: true, recorded: "written" | "nothing" | "skipped" }`.
async fn usage_record(store: Store, headers: HeaderMap, raw: Bytes) -> Response<Body> {
    if !authorised(&store, &headers) {
        return error(StatusCode::UNAUTHORIZED, "unauthorised");
    }
    let Ok(body) = js_json::wtf16::parse(&String::from_utf8_lossy(&raw)) else {
        return error(StatusCode::BAD_REQUEST, "invalid JSON");
    };
    let Some(user) = body.get("user").as_str().map(str::to_owned) else {
        return error(StatusCode::BAD_REQUEST, "user is required");
    };
    let kind = body.get("kind").as_str().map(str::to_owned);
    if !matches!(kind.as_deref(), Some("reply" | "tool")) {
        return error(StatusCode::BAD_REQUEST, "kind must be reply or tool");
    }
    let data_dir = store.data_dir.clone();
    let done = tokio::task::spawn_blocking(move || {
        use crate::usage_writes::{record, Record};
        let what = if kind.as_deref() == Some("tool") {
            Record::Tool {
                name: body.get("name"),
            }
        } else {
            Record::Reply {
                model: body.get("model"),
                usage: body.get("usage"),
            }
        };
        record(&data_dir, &user, what)
    })
    .await;
    let recorded = match done {
        Ok(crate::usage_writes::Recorded::Written) => "written",
        Ok(crate::usage_writes::Recorded::Nothing) => "nothing",
        Ok(crate::usage_writes::Recorded::Skipped) | Err(_) => "skipped",
    };
    reply(StatusCode::OK, &json!({ "ok": true, "recorded": recorded }))
}

/// `POST /v1/providers/reseal { scope, user? }` (see the header).
async fn providers_reseal(store: Store, headers: HeaderMap, raw: Bytes) -> Response<Body> {
    if !authorised(&store, &headers) {
        return error(StatusCode::UNAUTHORIZED, "unauthorised");
    }
    #[cfg(feature = "rust-storage-reads")]
    {
        use crate::provider_reseal::{fresh_nonce, run, Scope};
        let Ok(body) = serde_json::from_slice::<Value>(&raw) else {
            return error(StatusCode::BAD_REQUEST, "invalid JSON");
        };
        let text = |k: &str| body.get(k).and_then(Value::as_str);
        let scope = match Scope::parse(text("scope"), text("user")) {
            Ok(s) => s,
            Err(why) => return error(StatusCode::BAD_REQUEST, why),
        };
        let data_dir = store.data_dir.clone();
        let done = tokio::task::spawn_blocking(move || {
            let keys = crate::provider_routes::load_keys(&data_dir)?;
            Some(run(&data_dir, &scope, &keys, fresh_nonce))
        })
        .await;
        match done {
            Ok(Some(report)) => reply(StatusCode::OK, &report.json()),
            Ok(None) => error(
                StatusCode::SERVICE_UNAVAILABLE,
                "credential store unavailable",
            ),
            Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "Internal error"),
        }
    }
    #[cfg(not(feature = "rust-storage-reads"))]
    {
        let _ = raw;
        error(StatusCode::NOT_FOUND, "not found")
    }
}

/// `POST /v1/providers/seal-legacy { user }` (see the header).
async fn providers_seal_legacy(store: Store, headers: HeaderMap, raw: Bytes) -> Response<Body> {
    if !authorised(&store, &headers) {
        return error(StatusCode::UNAUTHORIZED, "unauthorised");
    }
    #[cfg(feature = "rust-provider-key-seal")]
    {
        use crate::provider_key_seal_host::{parse_op, seal_op};
        let answer = match parse_op(&raw) {
            Err(refused) => refused,
            Ok(user) => {
                let (data_dir, switch) = (store.data_dir.clone(), store.switch);
                let done = tokio::task::spawn_blocking(move || {
                    let keys = crate::provider_routes::load_keys(&data_dir);
                    seal_op(&data_dir, &user, keys.as_ref(), switch)
                })
                .await;
                match done {
                    Ok(answer) => answer,
                    Err(_) => return error(StatusCode::INTERNAL_SERVER_ERROR, "Internal error"),
                }
            }
        };
        let (status, body) = answer.status_body();
        reply(
            StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            &body,
        )
    }
    #[cfg(not(feature = "rust-provider-key-seal"))]
    {
        let _ = raw;
        error(StatusCode::NOT_FOUND, "not found")
    }
}

async fn chatgpt_op(
    store: Store,
    app: Option<Arc<crate::App>>,
    headers: HeaderMap,
    raw: Bytes,
    op: &'static str,
) -> Response<Body> {
    if !authorised(&store, &headers) {
        return error(StatusCode::UNAUTHORIZED, "unauthorised");
    }
    #[cfg(feature = "rust-chatgpt-status")]
    {
        crate::chatgpt_oauth_routes::internal_op(app, op, &raw).await
    }
    #[cfg(not(feature = "rust-chatgpt-status"))]
    {
        let _ = (app, raw, op);
        error(StatusCode::NOT_FOUND, "not found")
    }
}

/// `POST /v1/storage/legacy-webdav { user, baseUrl, username, secret, corpusRoot }` -> 200
/// `{ saved }`: core index.cjs's legacy WebDAV setup (an administrator's legacy workspace with
/// CORPUS_BACKEND=webdav), which Node used to save with `authService.saveStorage`. Node checks its
/// own preconditions (role, Diary add-on, migration.json, the environment); the row is saved only
/// while the account has none or a `local` one, checked inside the write (`saved: false`
/// otherwise). The Rust front is then the only writer of `storage_connections`.
async fn legacy_webdav(
    store: Store,
    app: Option<Arc<crate::App>>,
    headers: HeaderMap,
    raw: Bytes,
) -> Response<Body> {
    if !authorised(&store, &headers) {
        return error(StatusCode::UNAUTHORIZED, "unauthorised");
    }
    #[cfg(feature = "rust-storage-reads")]
    {
        let Some(app) = app else {
            return error(StatusCode::SERVICE_UNAVAILABLE, "storage unavailable");
        };
        let body = match js_json::parse(&String::from_utf8_lossy(&raw)) {
            Ok(b @ JValue::Obj(_)) => b,
            _ => return error(StatusCode::BAD_REQUEST, "invalid JSON"),
        };
        let user = match body.get("user") {
            JValue::Str(u) if !u.is_empty() && u.len() <= 256 => u.clone(),
            _ => return error(StatusCode::BAD_REQUEST, "invalid user"),
        };
        let text = |k: &str| match body.get(k) {
            JValue::Str(v) => v.clone(),
            _ => String::new(),
        };
        let row = crate::storage_integration_routes::Row {
            kind: "webdav",
            base_url: text("baseUrl").trim_end_matches('/').to_string(),
            bucket: String::new(),
            region: s3_sign::DEFAULT_REGION.to_string(),
            username: text("username"),
            secret: zeroize::Zeroizing::new(text("secret")),
            corpus_root: text("corpusRoot"),
        };
        let data_dir = store.data_dir.clone();
        let saved = tokio::task::spawn_blocking(move || {
            let previous = std::env::var("SECRETS_KEY_PREVIOUS")
                .ok()
                .map(zeroize::Zeroizing::new);
            let keys = server_storage_reads::owner_secret::load_existing_keys(
                &data_dir,
                previous.as_deref().map(String::as_str),
            )
            .map_err(|_| StoreError::Busy)?;
            crate::storage_integration_routes::write_row(
                &app,
                &keys,
                &user,
                &row,
                crate::storage_integration_routes::When::Local,
            )
            .map_err(|_| StoreError::Busy)
        })
        .await;
        match saved {
            Ok(Ok(saved)) => reply(StatusCode::OK, &json!({ "saved": saved })),
            _ => error(StatusCode::SERVICE_UNAVAILABLE, "storage unavailable"),
        }
    }
    #[cfg(not(feature = "rust-storage-reads"))]
    {
        let _ = (store, app, raw);
        error(StatusCode::NOT_FOUND, "not found")
    }
}

pub async fn serve_with_context(
    listener: tokio::net::TcpListener,
    store: Store,
    context: Option<Arc<crate::feature_context::Layer>>,
    app: Option<Arc<crate::App>>,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) {
    let _ = axum::serve(listener, router_with_app(store, context, app))
        .with_graceful_shutdown(shutdown)
        .await;
}

pub async fn serve(
    listener: tokio::net::TcpListener,
    store: Store,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) {
    let _ = axum::serve(listener, router(store))
        .with_graceful_shutdown(shutdown)
        .await;
}
