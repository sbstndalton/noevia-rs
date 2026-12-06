//! Header stripping and injection.
//!
//! Inbound (client → gateway), in this order:
//! 1. a header name or value with bytes no HTTP/1.1 parser should pass (CR, LF, NUL, non-ASCII
//!    name) refuses the request;
//! 2. a header that claims an identity or scope refuses the request with 400, so a client that
//!    tries is visible in the log instead of silently ignored: any `X-Hermes-*` except
//!    `X-Hermes-Session-Id`, any `X-Noevia-*` except the consumed control headers, any
//!    `X-Cowork-*`, and the common proxy identity headers. Names are compared case-insensitively
//!    and with `_` folded to `-` (some proxies treat them as the same header);
//! 3. the gateway's own control headers (`X-Noevia-Web`) are parsed and never forwarded;
//! 4. everything else not on [`FORWARD_ALLOWLIST`] is dropped (Authorization, Cookie, Host,
//!    X-Forwarded-*, Forwarded, hop-by-hop headers, Origin, Referer, User-Agent, …);
//! 5. a duplicated allowlisted header refuses the request (no "first one wins" ambiguity).
//!
//! Upstream (gateway → Hermes): [`inject`] adds exactly one `Authorization` (the profile's
//! server-derived key), exactly one `X-Hermes-Session-Key` (server-derived) and a fixed
//! `User-Agent`.
//!
//! Responses (Hermes → client): [`strip_response_headers`] drops `X-Hermes-Session-Key` (Hermes
//! echoes it) and `Set-Cookie`, plus hop-by-hop headers.

use crate::egress::WebChoice;
use crate::identity::SessionKey;
use zeroize::Zeroizing;

/// Request headers forwarded to Hermes when present (lowercase).
pub const FORWARD_ALLOWLIST: &[&str] = &[
    "accept",
    "accept-language",
    "content-type",
    "idempotency-key",
    "last-event-id",
    "x-hermes-session-id",
];

/// The gateway's own per-request control header: the Web chip for this turn (`on` / `off`).
pub const WEB_CONTROL_HEADER: &str = "x-noevia-web";

/// User-Agent the gateway sends upstream (Hermes logs it in its audit suffix).
pub const UPSTREAM_USER_AGENT: &str = "noevia-hermes-gateway/0.1";

/// Exact identity-bearing names refused outright (after case and `_` folding).
const REFUSED_EXACT: &[&str] = &[
    "x-forwarded-user",
    "x-forwarded-email",
    "x-forwarded-preferred-username",
    "x-remote-user",
    "remote-user",
    "x-user",
    "x-user-id",
    "x-account-id",
    "x-auth-user",
    "x-mcp-scope",
    "x-scope",
];

/// Refused name prefixes (after folding); [`ALLOWED_UNDER_REFUSED_PREFIX`] are the exceptions.
const REFUSED_PREFIXES: &[&str] = &["x-hermes-", "x-noevia-", "x-cowork-", "x-auth-request-"];
const ALLOWED_UNDER_REFUSED_PREFIX: &[&str] = &["x-hermes-session-id", WEB_CONTROL_HEADER];

/// Longest `X-Hermes-Session-Id` accepted; Hermes ids are far shorter.
pub const MAX_SESSION_ID_LEN: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeaderRefusal {
    /// A name or value with forbidden bytes.
    Malformed,
    /// A client tried to set an identity or scope header (lowercased, folded name).
    IdentityHeader(String),
    /// An allowlisted header sent twice.
    Duplicate(&'static str),
    /// `X-Hermes-Session-Id` with an unexpected shape.
    BadSessionId,
    /// `X-Noevia-Web` other than `on` / `off`.
    BadControl,
}

/// The result of sanitizing a request's headers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Sanitized {
    /// Allowlisted headers, lowercased names, original values.
    pub forwarded: Vec<(&'static str, String)>,
    /// The client's `X-Hermes-Session-Id`, validated for shape only; the gateway still checks
    /// that the account owns it.
    pub session_id: Option<String>,
    /// The turn's Web choice from `X-Noevia-Web`, if sent.
    pub web: Option<WebChoice>,
}

fn fold(name: &str) -> String {
    name.trim().to_ascii_lowercase().replace('_', "-")
}

fn bad_name(name: &str) -> bool {
    name.is_empty() || !name.bytes().all(|b| b.is_ascii_graphic() && b != b':')
}

fn bad_value(value: &str) -> bool {
    value.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
}

fn refused(folded: &str) -> bool {
    if REFUSED_EXACT.contains(&folded) {
        return true;
    }
    REFUSED_PREFIXES.iter().any(|p| folded.starts_with(p))
        && !ALLOWED_UNDER_REFUSED_PREFIX.contains(&folded)
}

/// Shape check for a client-sent Hermes session id: 1..=128 of `[A-Za-z0-9_.:-]`, not starting
/// with `.` (so it can never be `.` or `..` when a later layer uses it in a path).
pub fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_SESSION_ID_LEN
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
}

/// Applies the inbound rules to `headers` as received (name, value).
pub fn sanitize(headers: &[(String, String)]) -> Result<Sanitized, HeaderRefusal> {
    let mut out = Sanitized::default();
    for (name, value) in headers {
        if bad_name(name) || bad_value(value) {
            return Err(HeaderRefusal::Malformed);
        }
        let folded = fold(name);
        if refused(&folded) {
            return Err(HeaderRefusal::IdentityHeader(folded));
        }
        if folded == WEB_CONTROL_HEADER {
            if out.web.is_some() {
                return Err(HeaderRefusal::Duplicate(WEB_CONTROL_HEADER));
            }
            out.web = Some(match value.trim() {
                "on" => WebChoice::Allowed,
                "off" => WebChoice::Blocked,
                _ => return Err(HeaderRefusal::BadControl),
            });
            continue;
        }
        let Some(allowed) = FORWARD_ALLOWLIST.iter().copied().find(|a| *a == folded) else {
            continue; // dropped
        };
        if out.forwarded.iter().any(|(n, _)| *n == allowed) {
            return Err(HeaderRefusal::Duplicate(allowed));
        }
        if allowed == "x-hermes-session-id" {
            let id = value.trim();
            if !valid_session_id(id) {
                return Err(HeaderRefusal::BadSessionId);
            }
            out.session_id = Some(id.to_string());
        }
        out.forwarded.push((allowed, value.trim().to_string()));
    }
    Ok(out)
}

/// The headers sent to Hermes: the sanitized ones plus the server-derived identity. The bearer
/// value is zeroized when the returned vector's entries are dropped by the caller's client.
pub fn inject(
    sanitized: &Sanitized,
    upstream_key: &Zeroizing<String>,
    session_key: &SessionKey,
) -> Vec<(&'static str, Zeroizing<String>)> {
    let mut out: Vec<(&'static str, Zeroizing<String>)> = sanitized
        .forwarded
        .iter()
        .map(|(n, v)| (*n, Zeroizing::new(v.clone())))
        .collect();
    out.push((
        "authorization",
        Zeroizing::new(format!("Bearer {}", upstream_key.as_str())),
    ));
    out.push((
        "x-hermes-session-key",
        Zeroizing::new(session_key.as_str().to_string()),
    ));
    out.push((
        "user-agent",
        Zeroizing::new(UPSTREAM_USER_AGENT.to_string()),
    ));
    out
}

/// Response headers never passed back to the client (lowercase).
const RESPONSE_DROP: &[&str] = &[
    "x-hermes-session-key",
    "set-cookie",
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "server",
];

/// Drops the response headers in [`RESPONSE_DROP`] (case- and `_`-insensitive).
pub fn strip_response_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .filter(|(n, _)| !RESPONSE_DROP.contains(&fold(n).as_str()))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn drops_credentials_and_proxy_headers() {
        let got = sanitize(&h(&[
            ("Authorization", "Bearer client-supplied"),
            ("Cookie", "cowork_session=abc"),
            ("Host", "evil.example"),
            ("X-Forwarded-For", "1.2.3.4"),
            ("Forwarded", "for=1.2.3.4"),
            ("Origin", "https://evil.example"),
            ("User-Agent", "app"),
            ("Connection", "upgrade"),
            ("Content-Type", "application/json"),
            ("Accept", "text/event-stream"),
        ]));
        assert_eq!(
            got.map(|s| s.forwarded),
            Ok(vec![
                ("content-type", "application/json".to_string()),
                ("accept", "text/event-stream".to_string())
            ])
        );
    }

    #[test]
    fn refuses_client_session_key_in_any_spelling() {
        for name in [
            "X-Hermes-Session-Key",
            "x-hermes-session-key",
            "X_HERMES_SESSION_KEY",
            "x-Hermes_session-KEY",
        ] {
            assert_eq!(
                sanitize(&h(&[(name, "agent:main:webui:dm:victim")])),
                Err(HeaderRefusal::IdentityHeader("x-hermes-session-key".into())),
                "{name}"
            );
        }
    }

    #[test]
    fn refuses_other_identity_and_scope_headers() {
        for name in [
            "X-Hermes-Peer-Principal",
            "X-Hermes-Profile",
            "X-Hermes-User",
            "X-Noevia-User",
            "X-Noevia-Account",
            "X-Cowork-Tenant-Assertion",
            "X-Forwarded-User",
            "X-Remote-User",
            "Remote-User",
            "X-User-Id",
            "X-Account-Id",
            "X-MCP-Scope",
            "X-Auth-Request-Email",
        ] {
            assert!(
                matches!(
                    sanitize(&h(&[(name, "x")])),
                    Err(HeaderRefusal::IdentityHeader(_))
                ),
                "{name}"
            );
        }
    }

    #[test]
    fn refuses_malformed_bytes() {
        assert_eq!(
            sanitize(&h(&[("Accept", "a\r\nX-Hermes-Session-Key: v")])),
            Err(HeaderRefusal::Malformed)
        );
        assert_eq!(
            sanitize(&h(&[("Accept", "a\0")])),
            Err(HeaderRefusal::Malformed)
        );
        assert_eq!(
            sanitize(&h(&[("Acc ept", "a")])),
            Err(HeaderRefusal::Malformed)
        );
        assert_eq!(sanitize(&h(&[("", "a")])), Err(HeaderRefusal::Malformed));
    }

    #[test]
    fn session_id_is_shape_checked_and_single() {
        let ok = sanitize(&h(&[("X-Hermes-Session-Id", "20261205_150012_ab12cd")]));
        assert_eq!(
            ok.map(|s| s.session_id),
            Ok(Some("20261205_150012_ab12cd".into()))
        );
        let long = "x".repeat(129);
        for bad in ["", "..", ".x", "a/b", "a b", "a%2fb", long.as_str()] {
            assert_eq!(
                sanitize(&h(&[("X-Hermes-Session-Id", bad)])),
                Err(HeaderRefusal::BadSessionId),
                "{bad:?}"
            );
        }
        assert_eq!(
            sanitize(&h(&[
                ("X-Hermes-Session-Id", "a"),
                ("x-hermes-session-id", "b")
            ])),
            Err(HeaderRefusal::Duplicate("x-hermes-session-id"))
        );
    }

    #[test]
    fn web_control_is_consumed_not_forwarded() {
        let got = sanitize(&h(&[("X-Noevia-Web", "on"), ("Accept", "*/*")]));
        assert_eq!(got.as_ref().map(|s| s.web), Ok(Some(WebChoice::Allowed)));
        assert_eq!(
            got.map(|s| s.forwarded.iter().any(|(n, _)| *n == WEB_CONTROL_HEADER)),
            Ok(false)
        );
        assert_eq!(
            sanitize(&h(&[("X-Noevia-Web", "off")])).map(|s| s.web),
            Ok(Some(WebChoice::Blocked))
        );
        assert_eq!(
            sanitize(&h(&[("X-Noevia-Web", "yes")])),
            Err(HeaderRefusal::BadControl)
        );
        assert_eq!(
            sanitize(&h(&[("X-Noevia-Web", "on"), ("X-Noevia-Web", "off")])),
            Err(HeaderRefusal::Duplicate(WEB_CONTROL_HEADER))
        );
    }

    #[test]
    fn strips_echoed_session_key_and_cookies_from_responses() {
        let got = strip_response_headers(&h(&[
            ("Content-Type", "text/event-stream"),
            ("X-Hermes-Session-Key", "nv1.x"),
            ("Set-Cookie", "a=b"),
            ("Transfer-Encoding", "chunked"),
            ("X-Hermes-Session-Id", "s1"),
        ]));
        assert_eq!(
            got,
            h(&[
                ("Content-Type", "text/event-stream"),
                ("X-Hermes-Session-Id", "s1")
            ])
        );
    }
}
