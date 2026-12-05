//! `POST /api/chat` (chat port S5, capability `rust-chat-turn`; its edge since S6, `rust-chat-edge`; its
//! event stream since S7, `rust-chat-wire`; its admission since S8, `rust-chat-admission`):
//! the front owns the route, answers everything routes/chat.cjs answered before the loop
//! (chat_edge.rs), and relays a turn that passes to Core's loopback `POST /internal/chat/turn` (core
//! rust-chat-turn.cjs), which runs the rest of the unchanged pipeline. Core refuses a POST /api/chat
//! that did not come through here.
//!
//! In order:
//! 1. The request gate, as identity.rs answers it: 401 signed out, 403 `invalid CSRF token`, 403
//!    `browser_session_required`, or 503 if sign-in is unavailable. Answered here before any
//!    admission lease or Node hand-off, so an unauthenticated call never touches Node and still
//!    answers 401/403 when Node is away.
//! 2. Node's inference gate, taken for this call with an admission lease (chat_admission.rs): its 503,
//!    or the lease held while the rest is decided and until the answer has ended.
//! 3. The edge (chat_edge.rs), the gate held: the shared `llm:` budget (429), counted only now, the
//!    body cap (413), JSON and the object (400), the request shape (400), Cowork (403/409) and the
//!    Diary add-on (404).
//! 4. The request, its body as read, to `/internal/chat/turn` (a Cowork start to
//!    `/internal/chat/cowork`, unless the front owns Code: code_routes.rs `cowork` answers it) with the per-start secret, the signed-in user and the admission lease,
//!    which covers Core's turn so that it does not enter the gate again (legacy_proxy.rs `relay`): the
//!    client's headers and credentials ride along, Core authenticates them again and must find the
//!    same user.
//! 5. Core's answer: JSON and the 503 with `Retry-After` byte for byte; a turn's events, which Core
//!    writes as NDJSON for the front since chat port S7, as the event stream the front writes itself
//!    (chat_wire.rs: the headers, one frame per event, the `: keep-alive` comment every 5 s, the end).
//!    The client leaving drops the response, which closes Core's socket (the turn stops and keeps its
//!    interrupted reply, #679).
//!
//! When Core fails before its headers the answer is the proxy's 502 JSON, and so is an event stream
//! Core wrote itself (a Core that is not this front's pair). When the events break after the headers,
//! the client gets the frame index.cjs writes for a handler that throws mid-stream, and the end:
//! `data: {"type":"error","text":"The request could not be completed. Please retry."}`, never half
//! a frame.
use crate::{chat_admission, chat_edge, chat_model, chat_wire, identity, reply, serve::Conn, App};
use axum::{
    body::Body,
    http::{header, HeaderValue, Request, Response, StatusCode},
    response::IntoResponse,
};
use std::sync::Arc;

pub const PATH: &str = "/api/chat";
/// Core rust-chat-turn.cjs `TURN_PATH`.
pub const TURN_PATH: &str = "/internal/chat/turn";
/// Core rust-chat-turn.cjs `USER_HEADER`: the user the front authenticated.
pub const USER_HEADER: &str = "x-noevia-chat-user";
/// core index.cjs `STORED_HISTORY_BYTES`: routes/chat.cjs refuses a longer body with its 413.
pub const STORED_HISTORY_BYTES: u64 = 32 * 1024 * 1024;
/// Core reads one byte past its cap before it answers that 413.
pub const RELAY_LIMIT: u64 = STORED_HISTORY_BYTES + 1;
/// index.cjs handleRequestScoped's answer once the headers are out (chat_wire.rs writes it).
pub use chat_wire::FAILED_FRAME;
/// The proxy's 502 (legacy_proxy.rs) for a Core that does not answer.
pub(crate) const UNAVAILABLE: &str = "The server is not answering. Please retry.";

fn unavailable() -> Response<Body> {
    reply::error(StatusCode::BAD_GATEWAY, UNAVAILABLE, true)
}

fn sensitive(value: &str) -> Option<HeaderValue> {
    let mut v = HeaderValue::from_str(value).ok()?;
    v.set_sensitive(true);
    Some(v)
}

/// One POST to exactly [`PATH`] (WHATWG pathname `path`).
pub async fn serve(app: &Arc<App>, conn: Conn, req: Request<Body>, path: String) -> Response<Body> {
    // An assembled native backend has no Node to relay to: its own executor answers, as before.
    if app.proxy.is_in_process() {
        return app.proxy.forward(conn.peer, req).await;
    }
    let (mut parts, body) = req.into_parts();
    let creds = identity::creds_of(&parts);
    let (gate_creds, gate_path) = (creds.clone(), path.clone());
    let layer = Arc::clone(&app.identity);
    let now = identity::now_ms();
    let gated =
        tokio::task::spawn_blocking(move || layer.gate_blocking(&gate_creds, &gate_path, now))
            .await;
    let authn = match gated {
        Ok(Ok(id)) => id,
        Ok(Err(rejection)) => return rejection.into_response(),
        Err(_) => return identity::Rejection::Unavailable.into_response(),
    };
    // Node's inference gate first: a call is counted only once the gate let it in.
    let lease = match chat_admission::admit(app, chat_admission::Gate::Chat).await {
        Ok(lease) => lease,
        Err(answer) => return *answer,
    };
    // The edge (chat_edge.rs), in routes/chat.cjs's order, the gate held: the budget before the body.
    let Some(limited) = chat_edge::charge(app, &authn.user.id) else {
        return unavailable();
    };
    if limited {
        return reply::error(
            StatusCode::TOO_MANY_REQUESTS,
            chat_edge::CHAT_TOO_MANY,
            true,
        );
    }
    // Review P2 (S5–S9): every await under the lease watches for its loss, the client's body
    // included: a stalled upload must not keep a lost lease's request (and its body) alive.
    let reading = crate::account_routes::read_body(body, STORED_HISTORY_BYTES as usize);
    let Some(read) = chat_admission::until_lost(&lease, reading).await else {
        return chat_admission::lost_answer(chat_admission::Gate::Chat);
    };
    let bytes = match read {
        Ok(b) if !b.over => b.bytes,
        failed => match chat_edge::unread(failed.is_ok()) {
            chat_edge::Verdict::Refuse(status, text) => {
                return reply::json_text(status, text, true)
            }
            _ => return unavailable(),
        },
    };
    let account = chat_edge::Account {
        admin: authn.user.role == server_auth::Role::Admin,
        diary: authn.user.diary_enabled,
    };
    // The harness flag is read only for a Cowork request that got that far. `harness` is what was
    // read (`None`: unread, or unreadable).
    let (verdict, harness) = match chat_edge::check(&bytes, account, || None) {
        chat_edge::Verdict::Cowork => {
            let a = Arc::clone(app);
            let reading = tokio::task::spawn_blocking(move || chat_edge::harness_blocking(&a));
            let Some(harness) = chat_admission::until_lost(&lease, reading).await else {
                return chat_admission::lost_answer(chat_admission::Gate::Chat);
            };
            let harness = harness.ok().flatten();
            (chat_edge::check(&bytes, account, || harness), harness)
        }
        other => (other, None),
    };
    let target = match verdict {
        chat_edge::Verdict::Turn => TURN_PATH,
        chat_edge::Verdict::Cowork => chat_edge::COWORK_PATH,
        chat_edge::Verdict::Refuse(status, text) => return reply::json_text(status, text, true),
    };
    // Per-chat model choice (`perChatModel`, chat_model.rs): a turn's `routing` / `model` are checked
    // here, before any path answers, so an invalid one is a 400 whoever would have prepared the turn.
    // Off, the fields are not read at all.
    if target == TURN_PATH && app.config.per_chat_model {
        if let Err(chat_model::Invalid) = chat_model::from_bytes(&bytes) {
            return chat_model::invalid_response();
        }
    }
    // Track R7 leftover (council p1, noevia#2671): with core saying the front owns Code, the Cowork
    // start is the front's own Code service's (code_routes.rs `cowork`); otherwise it goes to Core,
    // which refuses it (409) since it runs no Code tasks.
    //
    // Only a start whose harness flag was read as on (noevia#2675 item 2): when the setting could
    // not be read, chat_edge.rs let the start through without its project check, leaving the
    // decision to Core, whose own checks answer it (409 outside a project or with the harness off,
    // as routes/chat.cjs `coworkRefusal`); the front must not start a harness it could not see on,
    // nor answer an empty project id with its 404.
    //
    // The start runs to its end under the gate, unwatched (noevia#2675 item 1, a named difference
    // in code_routes.rs `cowork`): a task it made must not be answered as lost, and a client that
    // leaves drops this future (and so the gate's lease) while the blocking start finishes on its
    // own. Then the gate is given back at once, before the answer: the task holds its own lease.
    // Node-free boot (`NOEVIA_FRONT_ONLY=1`, sbstndalton/noevia#3307): with no Node process to
    // run `workspace.get` on a new account's first request, create `users/<uuid>` here (with the
    // legacy-claim and concurrent-deletion fence in `project_routes::ensure_account`) before
    // native Cowork or native chat prepare runs.
    if app.config.front_only {
        if let Some(data_dir) = app.config.data_dir.as_deref() {
            let missing = server_projects::store::user_dir(data_dir, &authn.user.id)
                .is_ok_and(|d| !d.is_dir());
            if missing {
                let ensuring = crate::project_routes::ensure_account(
                    app,
                    data_dir,
                    &creds,
                    &path,
                    now,
                    &authn.user.id,
                    authn.account_role == server_auth::Role::Admin,
                );
                let Some(ensured) = chat_admission::until_lost(&lease, ensuring).await else {
                    return chat_admission::lost_answer(chat_admission::Gate::Chat);
                };
                if let Err(answer) = ensured {
                    return *answer;
                }
            }
        }
    }
    if front_cowork(target, harness) {
        if let Some(answer) = crate::code_routes::cowork(app, &authn, &bytes).await {
            lease.release().await;
            return answer;
        }
    }
    // Track R8: an account the native executor runs (chat_native.rs; NOEVIA_CHAT_EXECUTOR, off by default).
    let native = target == TURN_PATH && crate::chat_native::wanted(app, &authn.user.id);
    // noevia-rs#918: a native turn whose client asked for it outlives the client (chat_detach.rs); the header is
    // the front's to read, never relayed.
    // A turn that asked and is not detached (no `chatId`, or an account core runs) says so in its stream.
    let asked = target == TURN_PATH && crate::chat_detach::asked(&parts.headers);
    let detach = (native && asked)
        .then(|| crate::chat_detach::Detach::start(&authn.user.id, &bytes))
        .flatten();
    parts.headers.remove(crate::chat_detach::HEADER);
    // Port worker 6: native chat turn preparation (NOEVIA_RUST_CHAT_PREPARE=1, strict opt-in).
    // Covered turns prepare and run entirely in the Rust front without calling Node; uncovered
    // turns return Defer and fall through cleanly to Core's `/internal/chat/turn`.
    if !native && target == TURN_PATH && app.config.chat_prepare_native {
        eprintln!(
            "{}",
            crate::chat_prepare_native::deferred_line(crate::chat_prepare_native::NOT_EXECUTOR)
        );
    }
    if native && app.config.chat_prepare_native {
        let preparing = crate::chat_prepare_native::try_serve(app, &authn, &bytes, detach.clone());
        let Some(outcome) = chat_admission::until_lost(&lease, preparing).await else {
            return chat_admission::lost_answer(chat_admission::Gate::Chat);
        };
        // noevia-rs#681: one secret-free line per turn, the live proof of native vs deferred.
        eprintln!("{}", outcome.log_line());
        if let crate::chat_prepare_native::Outcome::Response(res) = outcome {
            return if chat_wire::is_ndjson(res.headers()) {
                let res = not_kept(res, asked, detach.as_ref());
                let Some((stream, completed)) =
                    chat_admission::until_lost(&lease, chat_wire::stream_with_completion(res))
                        .await
                else {
                    return chat_admission::lost_answer(chat_admission::Gate::Chat);
                };
                let done = Arc::clone(&completed);
                detached(
                    chat_admission::hold_until_end(
                        stream,
                        lease,
                        chat_admission::OnLoss::FrameUnless(FAILED_FRAME, completed),
                    ),
                    detach,
                    done,
                )
            } else {
                chat_admission::hold_until_end(res, lease, chat_admission::OnLoss::Abort)
            };
        }
    }
    // Legacy relay to Core (`/internal/chat/turn` or `/internal/chat/cowork`, sbstndalton/noevia#3307):
    // a front started without Node (`NOEVIA_FRONT_ONLY=1`) never relays to Node, and a paired front
    // never relays without its per-start loopback secret (`NOEVIA_PROJECT_STORE_TOKEN`), the
    // authenticated user header, and the admission lease header. Checking here lets native paths
    // (`chat_admission`, `chat_edge`, `code_routes::cowork`, `chat_prepare_native`) serve in
    // Node-free boot without needing `NOEVIA_PROJECT_STORE_TOKEN`, while still failing closed 502
    // whenever a turn defers to Node.
    // A turn that goes to Node carries the chat's choice with it: the body already holds `routing` /
    // `model`, and the choice header below tells Node to read them (chat_model.rs). Nothing is
    // refused here for a choice.
    if app.config.front_only {
        return unavailable();
    }
    let token = app.config.research.front_token().and_then(sensitive);
    let (Some(token), Some(user), Some(lease_id)) = (
        token,
        sensitive(&authn.user.id),
        chat_admission::header_value(&lease),
    ) else {
        return unavailable();
    };
    // Track R8 P7a: the request body again (shared, not copied), for the native preparation in
    // shadow (logs only).
    let bytes = bytes::Bytes::from(bytes);
    // noevia-rs#963 (privacy): core reads no Web chip, so a turn whose chip is OFF is marked here, before it
    // is relayed, and its account's web egress tool calls (which all come back through this front) are
    // refused until the turn's answer is done (web_chip_turns.rs).
    // noevia-rs#983: the results this turn may mark public are of the tool runs it makes from here on.
    crate::web_chip_turns::begin(&authn.user.id);
    let web_off = (target == TURN_PATH)
        .then(|| crate::web_chip_turns::mark(&authn.user.id, &bytes))
        .flatten();
    // Without the front's tool calls core runs every call itself, unguarded: a `webChip: false` turn is not
    // relayed (fail closed), and an older client's turn (no chip) goes with a loud line.
    let web_off = match web_off {
        Some(m) if !crate::web_chip_turns::enforced(app) => {
            eprintln!(
                "noevia-server: ERROR: a chat turn with Web search off reached the relay to core, but NOEVIA_RUST_MCP_CALLS is not 1, so core's web calls cannot be refused (noevia-rs#963); {}",
                if m.chip_off() { "the turn is refused" } else { "relayed unguarded (no webChip sent)" }
            );
            if m.chip_off() {
                m.end();
                return crate::web_chip_turns::unenforceable();
            }
            Some(m)
        }
        other => other,
    };
    let shadow =
        (native && crate::chat_prepare_shadow::wanted(app, &authn.user.id)).then(|| bytes.clone());
    crate::chat_native::strip_client_header(&mut parts.headers);
    parts.headers.remove(header::TRANSFER_ENCODING);
    set_choice_header(&mut parts.headers, target, app.config.per_chat_model);
    // The wire is the front's to ask for: a turn gets NDJSON (chat_wire.rs), anything else nothing.
    parts.headers.remove(chat_wire::WIRE_HEADER);
    // Only this front names a lease.
    parts.headers.remove(chat_admission::LEASE_HEADER);
    if target == TURN_PATH {
        parts.headers.insert(
            chat_wire::WIRE_HEADER,
            HeaderValue::from_static(chat_wire::WIRE),
        );
    }
    parts
        .headers
        .insert(header::CONTENT_LENGTH, HeaderValue::from(bytes.len()));
    let req = Request::from_parts(parts, Body::from(bytes));
    let extra = [
        (crate::project_store::TOKEN_HEADER, token),
        (USER_HEADER, user),
        (chat_admission::LEASE_HEADER, lease_id),
    ];
    // Review P2-1: a lease lost while Core works (Node ended it, or stopped hearing its renewals)
    // stops the call: Core no longer counts it, so maintenance may begin.
    // Track R8: the native executor's answer is core's NDJSON up to its hand-off, then the native turn's
    // own lines (chat_native.rs), so everything below (the wire, the lease) is the same for both.
    let relaying = async {
        if native {
            crate::chat_native::serve(
                app,
                authn.clone(),
                shadow,
                detach.clone(),
                |handoff| async move {
                    let mut extra = extra.to_vec();
                    extra.extend(crate::chat_native::handoff_headers(
                        handoff,
                        app.config.chat_routed_local,
                        app.config.chat_providers,
                        app.config.chat_egress,
                    ));
                    app.proxy
                        .relay(conn.peer, req, target, &extra, RELAY_LIMIT)
                        .await
                },
            )
            .await
        } else {
            app.proxy
                .relay(conn.peer, req, target, &extra, RELAY_LIMIT)
                .await
        }
    };
    let Some(res) = chat_admission::until_lost(&lease, relaying).await else {
        return chat_admission::lost_answer(chat_admission::Gate::Chat);
    };
    let Some(res) = res else {
        return unavailable();
    };
    let res = crate::web_chip_turns::hold(res, web_off, &authn.user.id);
    // Chat port S7 (chat_wire.rs): the turn's events come as NDJSON and the front writes the event
    // stream. A Core that writes its own event stream is not this front's pair: its answer is dropped
    // (which stops that turn) and the client gets the 502 of a Core that did not answer.
    // The lease is the call's one gate count until its answer has ended (chat_admission.rs).
    if chat_wire::is_ndjson(res.headers()) {
        let res = not_kept(res, asked, detach.as_ref());
        // The headers wait for Core's first event; a loss before it is the gate's 503.
        let Some((stream, completed)) =
            chat_admission::until_lost(&lease, chat_wire::stream_with_completion(res)).await
        else {
            return chat_admission::lost_answer(chat_admission::Gate::Chat);
        };
        let done = Arc::clone(&completed);
        // #2494: a loss after the turn's `done` ends the body cleanly, with no failure event.
        detached(
            chat_admission::hold_until_end(
                stream,
                lease,
                chat_admission::OnLoss::FrameUnless(FAILED_FRAME, completed),
            ),
            detach,
            done,
        )
    } else if chat_wire::is_event_stream(res.headers()) {
        unavailable()
    } else {
        chat_admission::hold_until_end(res, lease, chat_admission::OnLoss::Abort)
    }
}

/// A detached turn's event stream, read to its end whatever its client does (chat_detach.rs, noevia-rs#918).
/// `completed`: chat_wire.rs's, set once the turn's `done` went out.
fn detached(
    res: Response<Body>,
    detach: Option<Arc<crate::chat_detach::Detach>>,
    completed: Arc<std::sync::atomic::AtomicBool>,
) -> Response<Body> {
    match detach {
        Some(d) => crate::chat_detach::drain(res, d, completed),
        None => res,
    }
}

/// A turn's NDJSON answer when it asked to be detached and is not (noevia-rs#918 review M1): its first line says
/// `{"type":"detach","kept":false}`, so the client keeps saving the reply itself.
fn not_kept(
    res: Response<Body>,
    asked: bool,
    detach: Option<&Arc<crate::chat_detach::Detach>>,
) -> Response<Body> {
    if asked && detach.is_none() {
        crate::chat_detach::not_kept(res)
    } else {
        res
    }
}

/// Only this front tells Node to honour a model choice (chat_model.rs): a client's copy is always
/// removed, on the turn relay and the Cowork relay alike and whatever the switch, and a turn (not a
/// Cowork start) carries the header only with the switch on. Off, Node reads no choice, as before.
fn set_choice_header(headers: &mut axum::http::HeaderMap, target: &str, per_chat_model: bool) {
    headers.remove(chat_model::CHOICE_HEADER);
    if target == TURN_PATH && per_chat_model {
        headers.insert(
            chat_model::CHOICE_HEADER,
            HeaderValue::from_static(chat_model::CHOICE_HEADER_VALUE),
        );
    }
}

/// Whether a Cowork start may be the front's own (noevia#2675 item 2): only a start to Cowork whose
/// harness flag was read as on. An unread flag (`None`) or an off one leaves the start to Core.
fn front_cowork(target: &str, harness: Option<bool>) -> bool {
    target == chat_edge::COWORK_PATH && harness == Some(true)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod front_cowork_tests {
    use super::*;

    #[test]
    fn only_a_cowork_start_with_the_harness_read_as_on_is_the_fronts() {
        assert!(front_cowork(chat_edge::COWORK_PATH, Some(true)));
        // noevia#2825 item 1: the unread setting goes to Core, as an off one does.
        assert!(!front_cowork(chat_edge::COWORK_PATH, None));
        assert!(!front_cowork(chat_edge::COWORK_PATH, Some(false)));
        assert!(!front_cowork(TURN_PATH, Some(true)));
    }

    #[test]
    fn the_choice_header_is_the_fronts_alone() {
        for target in [TURN_PATH, chat_edge::COWORK_PATH] {
            for switch in [true, false] {
                for client in [None, Some("1"), Some("spoof")] {
                    let mut headers = axum::http::HeaderMap::new();
                    if let Some(v) = client {
                        headers.insert(chat_model::CHOICE_HEADER, HeaderValue::from_static(v));
                    }
                    set_choice_header(&mut headers, target, switch);
                    let sent = headers
                        .get(chat_model::CHOICE_HEADER)
                        .map(|v| v.to_str().unwrap());
                    // Set only on a turn, only with the switch on; a client's copy never survives.
                    let expect = (target == TURN_PATH && switch).then_some("1");
                    assert_eq!(sent, expect, "{target} switch {switch} client {client:?}");
                    assert_eq!(
                        headers.get_all(chat_model::CHOICE_HEADER).iter().count(),
                        usize::from(expect.is_some())
                    );
                }
            }
        }
    }
}
