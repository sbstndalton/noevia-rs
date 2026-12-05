//! The route allowlist. Paths keep Hermes's own API shape (unprefixed), so the native phone apps
//! work unchanged; the gateway adds the `/p/<profile>/` prefix upstream. Anything not listed is
//! a 404 from the gateway and never reaches Hermes.
//!
//! Deliberately NOT allowlisted in Phase 1 (see the spec, section d):
//! `/p/<profile>/…` from clients (profile choice is server-side only), `/health/detailed`,
//! `/api/model/options` and `/api/sessions/{id}/model` (model switching), `/api/platforms/…`
//! (platform ingress), `/api/cron/fire`, `/api/jobs…` (scheduled agent work runs without a
//! human watching: Phase 3, after the security review), `/v1/room-members/…` (hosted rooms),
//! and `/v1/runs/{id}/resolve-unknown` (operator recovery).
//!
//! Path rules before matching: ASCII, starts with `/`, at most [`MAX_PATH_LEN`] bytes, no `%`
//! (no percent-encoding at all, so `%2f`/`%2e` tricks cannot reach Hermes's router), no `\`,
//! no `;`, no empty segment (`//` or a trailing `/`), no `.` or `..` segment. Ids are checked
//! with [`crate::headers::valid_session_id`]'s shape.

use crate::headers::valid_session_id;

pub const MAX_PATH_LEN: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Patch,
    Delete,
}

impl Method {
    pub fn parse(m: &str) -> Option<Method> {
        match m {
            "GET" => Some(Method::Get),
            "POST" => Some(Method::Post),
            "PATCH" => Some(Method::Patch),
            "DELETE" => Some(Method::Delete),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Patch => "PATCH",
            Method::Delete => "DELETE",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionOp {
    Get,
    Patch,
    Delete,
    Messages,
    Fork,
    Chat,
    ChatStream,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunOp {
    Get,
    Events,
    Approval,
    Clarify,
    Steer,
    Stop,
}

/// An allowlisted Hermes route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// `GET /health`, `GET /v1/health`: answered by the gateway itself, no auth, no upstream.
    Health,
    Models,
    Capabilities,
    Skills,
    Toolsets,
    ListSessions,
    CreateSession,
    Session {
        id: String,
        op: SessionOp,
    },
    ChatCompletions,
    CreateResponse,
    GetResponse {
        id: String,
    },
    DeleteResponse {
        id: String,
    },
    CreateRun,
    Run {
        id: String,
        op: RunOp,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Denied {
    /// The path breaks a path rule.
    Malformed,
    /// Well-formed, but not on the allowlist (or the method is not).
    NotAllowlisted,
}

fn segments(path: &str) -> Result<Vec<&str>, Denied> {
    let ok = path.is_ascii()
        && path.starts_with('/')
        && path.len() <= MAX_PATH_LEN
        && !path
            .bytes()
            .any(|b| matches!(b, b'%' | b'\\' | b';' | b'?' | b'#') || b.is_ascii_control());
    if !ok {
        return Err(Denied::Malformed);
    }
    let segs: Vec<&str> = path.split('/').skip(1).collect();
    if segs.iter().any(|s| s.is_empty() || *s == "." || *s == "..") {
        return Err(Denied::Malformed);
    }
    Ok(segs)
}

fn id(s: &str) -> Result<String, Denied> {
    if valid_session_id(s) {
        Ok(s.to_string())
    } else {
        Err(Denied::Malformed)
    }
}

/// Classifies a request line. `path` excludes the query string.
pub fn classify(method: &str, path: &str) -> Result<Route, Denied> {
    let segs = segments(path)?;
    let m = Method::parse(method).ok_or(Denied::NotAllowlisted)?;
    use Method::{Delete, Get, Patch, Post};
    let route = match (m, segs.as_slice()) {
        (Get, ["health"]) | (Get, ["v1", "health"]) => Route::Health,
        (Get, ["v1", "models"]) => Route::Models,
        (Get, ["v1", "capabilities"]) => Route::Capabilities,
        (Get, ["v1", "skills"]) => Route::Skills,
        (Get, ["v1", "toolsets"]) => Route::Toolsets,
        (Get, ["api", "sessions"]) => Route::ListSessions,
        (Post, ["api", "sessions"]) => Route::CreateSession,
        (m, ["api", "sessions", sid]) => {
            let op = match m {
                Get => SessionOp::Get,
                Patch => SessionOp::Patch,
                Delete => SessionOp::Delete,
                Post => return Err(Denied::NotAllowlisted),
            };
            Route::Session { id: id(sid)?, op }
        }
        (m, ["api", "sessions", sid, tail @ ..]) => {
            let op = match (m, tail) {
                (Get, ["messages"]) => SessionOp::Messages,
                (Post, ["fork"]) => SessionOp::Fork,
                (Post, ["chat"]) => SessionOp::Chat,
                (Post, ["chat", "stream"]) => SessionOp::ChatStream,
                _ => return Err(Denied::NotAllowlisted),
            };
            Route::Session { id: id(sid)?, op }
        }
        (Post, ["v1", "chat", "completions"]) => Route::ChatCompletions,
        (Post, ["v1", "responses"]) => Route::CreateResponse,
        (Get, ["v1", "responses", rid]) => Route::GetResponse { id: id(rid)? },
        (Delete, ["v1", "responses", rid]) => Route::DeleteResponse { id: id(rid)? },
        (Post, ["v1", "runs"]) => Route::CreateRun,
        (m, ["v1", "runs", rid, tail @ ..]) => {
            let op = match (m, tail) {
                (Get, []) => RunOp::Get,
                (Get, ["events"]) => RunOp::Events,
                (Post, ["approval"]) => RunOp::Approval,
                (Post, ["clarify"]) => RunOp::Clarify,
                (Post, ["steer"]) => RunOp::Steer,
                (Post, ["stop"]) => RunOp::Stop,
                _ => return Err(Denied::NotAllowlisted),
            };
            Route::Run { id: id(rid)?, op }
        }
        _ => return Err(Denied::NotAllowlisted),
    };
    Ok(route)
}

impl Route {
    /// Answered by the gateway without authentication or an upstream call.
    pub fn is_local(&self) -> bool {
        matches!(self, Route::Health)
    }

    /// The response is an SSE stream the gateway must pass through unbuffered.
    pub fn is_stream(&self) -> bool {
        matches!(
            self,
            Route::Session {
                op: SessionOp::ChatStream,
                ..
            } | Route::Run {
                op: RunOp::Events,
                ..
            }
        )
    }

    /// The request may start agent work (a turn), so the Web-chip decision applies to it.
    pub fn starts_turn(&self) -> bool {
        matches!(
            self,
            Route::ChatCompletions
                | Route::CreateResponse
                | Route::CreateRun
                | Route::Session {
                    op: SessionOp::Chat | SessionOp::ChatStream,
                    ..
                }
        )
    }

    /// The canonical unprefixed Hermes path for this route.
    pub fn path(&self) -> String {
        match self {
            Route::Health => "/health".into(),
            Route::Models => "/v1/models".into(),
            Route::Capabilities => "/v1/capabilities".into(),
            Route::Skills => "/v1/skills".into(),
            Route::Toolsets => "/v1/toolsets".into(),
            Route::ListSessions | Route::CreateSession => "/api/sessions".into(),
            Route::Session { id, op } => {
                let tail = match op {
                    SessionOp::Get | SessionOp::Patch | SessionOp::Delete => "",
                    SessionOp::Messages => "/messages",
                    SessionOp::Fork => "/fork",
                    SessionOp::Chat => "/chat",
                    SessionOp::ChatStream => "/chat/stream",
                };
                format!("/api/sessions/{id}{tail}")
            }
            Route::ChatCompletions => "/v1/chat/completions".into(),
            Route::CreateResponse => "/v1/responses".into(),
            Route::GetResponse { id } | Route::DeleteResponse { id } => {
                format!("/v1/responses/{id}")
            }
            Route::CreateRun => "/v1/runs".into(),
            Route::Run { id, op } => {
                let tail = match op {
                    RunOp::Get => "",
                    RunOp::Events => "/events",
                    RunOp::Approval => "/approval",
                    RunOp::Clarify => "/clarify",
                    RunOp::Steer => "/steer",
                    RunOp::Stop => "/stop",
                };
                format!("/v1/runs/{id}{tail}")
            }
        }
    }

    /// Query parameters forwarded for this route; every other parameter is dropped.
    /// `GET /api/sessions` keeps only paging: `include_hidden`, `title`, `source` and
    /// `include_children` stay off the client surface.
    fn allowed_query_keys(&self) -> &'static [&'static str] {
        match self {
            Route::ListSessions => &["limit", "offset"],
            Route::Session {
                op: SessionOp::Messages,
                ..
            } => &["limit", "offset"],
            _ => &[],
        }
    }

    /// Filters a raw query string (without `?`) to the allowed keys; values must be decimal
    /// digits (paging only). Returns `None` when nothing is left.
    pub fn filter_query(&self, query: Option<&str>) -> Option<String> {
        let allowed = self.allowed_query_keys();
        let kept: Vec<&str> = query
            .unwrap_or("")
            .split('&')
            .filter(|pair| match pair.split_once('=') {
                Some((k, v)) => {
                    allowed.contains(&k)
                        && !v.is_empty()
                        && v.len() <= 9
                        && v.bytes().all(|b| b.is_ascii_digit())
                }
                None => false,
            })
            .collect();
        if kept.is_empty() {
            None
        } else {
            Some(kept.join("&"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlisted_routes_round_trip() {
        let cases = [
            ("GET", "/v1/models"),
            ("GET", "/v1/capabilities"),
            ("GET", "/v1/skills"),
            ("GET", "/v1/toolsets"),
            ("GET", "/api/sessions"),
            ("POST", "/api/sessions"),
            ("GET", "/api/sessions/s1"),
            ("PATCH", "/api/sessions/s1"),
            ("DELETE", "/api/sessions/s1"),
            ("GET", "/api/sessions/s1/messages"),
            ("POST", "/api/sessions/s1/fork"),
            ("POST", "/api/sessions/s1/chat"),
            ("POST", "/api/sessions/s1/chat/stream"),
            ("POST", "/v1/chat/completions"),
            ("POST", "/v1/responses"),
            ("GET", "/v1/responses/resp_1"),
            ("DELETE", "/v1/responses/resp_1"),
            ("POST", "/v1/runs"),
            ("GET", "/v1/runs/run_1"),
            ("GET", "/v1/runs/run_1/events"),
            ("POST", "/v1/runs/run_1/approval"),
            ("POST", "/v1/runs/run_1/clarify"),
            ("POST", "/v1/runs/run_1/steer"),
            ("POST", "/v1/runs/run_1/stop"),
        ];
        for (m, p) in cases {
            let r = classify(m, p);
            assert_eq!(r.as_ref().map(Route::path), Ok(p.to_string()), "{m} {p}");
        }
        assert_eq!(classify("GET", "/v1/health"), Ok(Route::Health));
    }

    #[test]
    fn denied_surfaces_never_match() {
        for (m, p) in [
            ("GET", "/p/nv-0123/api/sessions"),
            ("GET", "/p/default/v1/models"),
            ("GET", "/health/detailed"),
            ("GET", "/api/model/options"),
            ("POST", "/api/sessions/s1/model"),
            ("POST", "/api/platforms/telegram/events"),
            ("POST", "/api/cron/fire"),
            ("GET", "/api/jobs"),
            ("POST", "/api/jobs/j1/run"),
            ("POST", "/v1/room-members/invitations"),
            ("POST", "/v1/runs/r1/resolve-unknown"),
            ("POST", "/api/sessions/s1"),
            ("PUT", "/api/sessions/s1"),
            ("OPTIONS", "/v1/models"),
            ("GET", "/api/memory/providers"),
        ] {
            assert_eq!(classify(m, p), Err(Denied::NotAllowlisted), "{m} {p}");
        }
    }

    #[test]
    fn malformed_paths_refused() {
        for p in [
            "api/sessions",
            "/api//sessions",
            "/api/sessions/",
            "/api/sessions/../jobs",
            "/api/./sessions",
            "/api/sessions/s1%2f..%2fjobs",
            "/api/sessions/%2e%2e",
            "/api\\sessions",
            "/api/sessions;x=1",
            "/api/sessions?x=1",
            "/api/sessions/ä",
            "/api/sessions/.hidden",
            "/",
        ] {
            assert_eq!(classify("GET", p), Err(Denied::Malformed), "{p}");
        }
        let long = format!("/{}", "a".repeat(MAX_PATH_LEN));
        assert_eq!(classify("GET", &long), Err(Denied::Malformed));
    }

    #[test]
    fn route_kinds() {
        let stream = classify("POST", "/api/sessions/s1/chat/stream");
        assert_eq!(stream.as_ref().map(Route::is_stream), Ok(true));
        assert_eq!(stream.as_ref().map(Route::starts_turn), Ok(true));
        assert_eq!(
            classify("GET", "/v1/runs/r/events").map(|r| r.is_stream()),
            Ok(true)
        );
        assert_eq!(
            classify("POST", "/v1/runs/r/stop").map(|r| r.starts_turn()),
            Ok(false)
        );
        assert_eq!(classify("GET", "/health").map(|r| r.is_local()), Ok(true));
        assert_eq!(
            classify("GET", "/v1/models").map(|r| r.is_local()),
            Ok(false)
        );
    }

    #[test]
    fn query_filtered_to_paging() -> Result<(), Denied> {
        let list = classify("GET", "/api/sessions")?;
        assert_eq!(
            list.filter_query(Some(
                "limit=20&include_hidden=1&title=Bot%20Chat&offset=40&source=telegram"
            )),
            Some("limit=20&offset=40".to_string())
        );
        assert_eq!(list.filter_query(Some("limit=-1&offset=x")), None);
        assert_eq!(list.filter_query(None), None);
        let run = classify("POST", "/v1/runs")?;
        assert_eq!(run.filter_query(Some("limit=1")), None);
        Ok(())
    }
}
