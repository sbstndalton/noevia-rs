//! What the gate reads from a request, as Node's `req.headers` presents it, and core auth.cjs
//! `parseCookies` / device-auth.cjs `bearerToken` / `hasSessionCookie`.

use crate::js;
use std::collections::BTreeMap;

/// The credential-bearing parts of one request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Creds {
    /// `req.headers.cookie`: every Cookie header, joined with `"; "`.
    pub cookie: Option<String>,
    /// `req.headers.authorization`: the first Authorization header (Node drops duplicates).
    pub authorization: Option<String>,
    /// `req.headers.origin`: every Origin header, joined with `", "`.
    pub origin: Option<String>,
    /// `req.headers['x-csrf-token']`: joined with `", "`.
    pub csrf: Option<String>,
    /// The method, upper case as it arrived (Node compares it case-sensitively).
    pub method: String,
}

/// Header bytes as Node decodes them: latin1, one character per byte.
pub fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|b| char::from(*b)).collect()
}

impl Creds {
    /// From the raw header list (`name` compared ASCII case-insensitively), with Node's
    /// `IncomingMessage` duplicate rules.
    pub fn from_headers<'a>(
        method: &str,
        headers: impl IntoIterator<Item = (&'a str, &'a [u8])>,
    ) -> Self {
        let mut c = Creds {
            method: method.to_string(),
            ..Creds::default()
        };
        let join = |slot: &mut Option<String>, value: String, sep: &str| match slot {
            Some(prev) => {
                prev.push_str(sep);
                prev.push_str(&value);
            }
            None => *slot = Some(value),
        };
        for (name, value) in headers {
            let value = latin1(value);
            if name.eq_ignore_ascii_case("cookie") {
                join(&mut c.cookie, value, "; ");
            } else if name.eq_ignore_ascii_case("authorization") {
                if c.authorization.is_none() {
                    c.authorization = Some(value);
                }
            } else if name.eq_ignore_ascii_case("origin") {
                join(&mut c.origin, value, ", ");
            } else if name.eq_ignore_ascii_case("x-csrf-token") {
                join(&mut c.csrf, value, ", ");
            }
        }
        c
    }

    /// `parseCookies(req)[name]`.
    pub fn cookie(&self, name: &str) -> Option<String> {
        cookie_value(self.cookie.as_deref().unwrap_or(""), name)
    }

    /// The session cookie (2026-12-01 rename, phase 1): a non-empty `noevia_session`, else a
    /// non-empty `cowork_session`. Every response that sets one sets both with the same value.
    pub fn session_cookie(&self) -> Option<String> {
        self.cookie(SESSION_COOKIE)
            .filter(|v| !v.is_empty())
            .or_else(|| self.cookie(LEGACY_SESSION_COOKIE).filter(|v| !v.is_empty()))
    }

    /// Every non-empty session cookie, new name first, without repeats. A stale new cookie (left
    /// by a rollback to a release that set only the old one) must not hide a live old one: the
    /// caller tries each until one authenticates (review of noevia#3525, the same kind of bug).
    pub fn session_cookies(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for name in [SESSION_COOKIE, LEGACY_SESSION_COOKIE] {
            if let Some(v) = self.cookie(name).filter(|v| !v.is_empty()) {
                if !out.contains(&v) {
                    out.push(v);
                }
            }
        }
        out
    }

    /// The CSRF cookies the `X-CSRF-Token` header may match, new name first. The header must
    /// equal one of them and hash to the session's own CSRF hash, so a stale cookie never matches
    /// (its value was minted for another session) and a live one is never hidden by it.
    pub fn csrf_cookies(&self) -> Vec<String> {
        [CSRF_COOKIE, LEGACY_CSRF_COOKIE]
            .into_iter()
            .filter_map(|n| self.cookie(n))
            .collect()
    }
}

/// The session and CSRF cookie names (2026-12-01 rename, phase 1): the Noevia names, and the old
/// ones still set beside them with the same values and still read.
pub const SESSION_COOKIE: &str = "noevia_session";
pub const CSRF_COOKIE: &str = "noevia_csrf";
pub const LEGACY_SESSION_COOKIE: &str = "cowork_session";
pub const LEGACY_CSRF_COOKIE: &str = "cowork_csrf";

/// core auth.cjs `parseCookies`: split on `;`, the first `=` separates; the name is trimmed, the
/// value is not; `decodeURIComponent`, keeping the raw value where it throws; later names win.
/// `__proto__` is never an own key of the JS object (assigning a string to it is a no-op).
pub fn parse_cookies(header: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for part in header.split(';') {
        let Some(i) = part.find('=') else { continue };
        if i == 0 {
            continue;
        }
        let (Some(name), Some(raw)) = (part.get(..i), part.get(i + 1..)) else {
            continue;
        };
        let name = name.trim_matches(js::is_space);
        if name == "__proto__" {
            continue;
        }
        let value = js::decode_uri_component(raw).unwrap_or_else(|| raw.to_string());
        out.insert(name.to_string(), value);
    }
    out
}

/// One cookie of [`parse_cookies`] without building the whole map.
pub fn cookie_value(header: &str, wanted: &str) -> Option<String> {
    let mut found = None;
    for part in header.split(';') {
        let Some(i) = part.find('=') else { continue };
        if i == 0 {
            continue;
        }
        let (Some(name), Some(raw)) = (part.get(..i), part.get(i + 1..)) else {
            continue;
        };
        if name.trim_matches(js::is_space) == wanted {
            found = Some(raw);
        }
    }
    found.map(|raw| js::decode_uri_component(raw).unwrap_or_else(|| raw.to_string()))
}

/// False only when no identity source can match, so the gate's answer is 401 without a store
/// read: no non-empty `cowork_session` cookie (auth.cjs `authenticate`) and no Authorization
/// header (a device bearer, or the legacy token, which is never empty when it is accepted).
pub fn could_authenticate(creds: &Creds) -> bool {
    creds.session_cookie().is_some()
        || creds
            .authorization
            .as_deref()
            .is_some_and(|a| !a.is_empty())
}

/// device-auth.cjs `hasSessionCookie`: any `;` part whose text before the first `=` (or all of
/// it), trimmed, is a session or CSRF cookie name, new or old.
pub fn has_session_cookie(creds: &Creds) -> bool {
    creds
        .cookie
        .as_deref()
        .unwrap_or("")
        .split(';')
        .any(|part| {
            let name = part
                .split('=')
                .next()
                .unwrap_or("")
                .trim_matches(js::is_space);
            [
                SESSION_COOKIE,
                CSRF_COOKIE,
                LEGACY_SESSION_COOKIE,
                LEGACY_CSRF_COOKIE,
            ]
            .contains(&name)
        })
}

/// device-auth.cjs `ACCESS_PREFIX`.
pub const ACCESS_PREFIX: &str = "nva_";

/// device-auth.cjs `bearerToken`: `/^Bearer\s+(\S+)\s*$/i`, and only when the token starts with
/// `nva_`; else `""`.
pub fn bearer_token(creds: &Creds) -> &str {
    let header = creds.authorization.as_deref().unwrap_or("");
    let Some(rest) = js::strip_prefix_ci(header, "Bearer") else {
        return "";
    };
    let after = js::trim_start(rest);
    if after.len() == rest.len() {
        return ""; // \s+ needs at least one
    }
    let end = after.find(js::is_space).unwrap_or(after.len());
    let (token, tail) = after.split_at(end);
    if token.is_empty() || !tail.chars().all(js::is_space) || !token.starts_with(ACCESS_PREFIX) {
        return "";
    }
    token
}

/// auth.cjs's legacy bearer: `String(req.headers.authorization || '').replace(/^Bearer\s+/i, '')`.
pub fn legacy_supplied(creds: &Creds) -> &str {
    let header = creds.authorization.as_deref().unwrap_or("");
    match js::strip_prefix_ci(header, "Bearer") {
        Some(rest) => {
            let after = js::trim_start(rest);
            if after.len() == rest.len() {
                header
            } else {
                after
            }
        }
        None => header,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn auth(v: &str) -> Creds {
        Creds {
            authorization: Some(v.to_string()),
            ..Creds::default()
        }
    }

    #[test]
    fn new_and_old_cookie_names_old_old_new_new_both_equal_mixed_and_missing() {
        let c = |v: &str| Creds {
            cookie: Some(v.to_string()),
            ..Creds::default()
        };
        // CSRF: the cookies the header may match (it must also hash to the session's own hash).
        assert_eq!(c("cowork_csrf=t1").csrf_cookies(), ["t1"]);
        assert_eq!(c("noevia_csrf=t1").csrf_cookies(), ["t1"]);
        assert_eq!(
            c("cowork_csrf=t1; noevia_csrf=t1").csrf_cookies(),
            ["t1", "t1"]
        );
        assert_eq!(
            c("noevia_csrf=t2; cowork_csrf=t1").csrf_cookies(),
            ["t2", "t1"]
        );
        assert!(c("theme=dark").csrf_cookies().is_empty());
        assert!(Creds::default().csrf_cookies().is_empty());
        // Sessions in the order tried: new first, empty skipped, no repeats.
        assert_eq!(
            c("cowork_session=s1; noevia_session=s2").session_cookies(),
            ["s2", "s1"]
        );
        assert_eq!(
            c("cowork_session=s1; noevia_session=s1").session_cookies(),
            ["s1"]
        );
        assert_eq!(
            c("cowork_session=s1; noevia_session=").session_cookies(),
            ["s1"]
        );
        assert!(c("noevia_session=").session_cookies().is_empty());
        // Session: the non-empty new cookie, else the old one.
        assert_eq!(
            c("cowork_session=s1").session_cookie().as_deref(),
            Some("s1")
        );
        assert_eq!(
            c("noevia_session=s2").session_cookie().as_deref(),
            Some("s2")
        );
        assert_eq!(
            c("cowork_session=s1; noevia_session=s2")
                .session_cookie()
                .as_deref(),
            Some("s2")
        );
        assert_eq!(
            c("cowork_session=s1; noevia_session=")
                .session_cookie()
                .as_deref(),
            Some("s1")
        );
        assert_eq!(c("noevia_session=").session_cookie(), None);
        assert!(could_authenticate(&c("noevia_session=s2")));
        assert!(has_session_cookie(&c("noevia_csrf")));
        assert!(has_session_cookie(&c(" noevia_session=x")));
    }

    #[test]
    fn could_authenticate_needs_a_session_cookie_or_authorization() {
        let cookie = |v: &str| Creds {
            cookie: Some(v.to_string()),
            ..Creds::default()
        };
        assert!(!could_authenticate(&Creds::default()));
        assert!(!could_authenticate(&auth("")));
        assert!(!could_authenticate(&cookie("cowork_csrf=x; theme=dark")));
        assert!(!could_authenticate(&cookie("cowork_session=")));
        assert!(could_authenticate(&cookie(
            "theme=dark; cowork_session=abc"
        )));
        assert!(could_authenticate(&auth("Bearer nva_x")));
        assert!(could_authenticate(&auth("legacy-token")));
    }

    #[test]
    fn bearer_shapes() {
        assert_eq!(bearer_token(&auth("Bearer nva_x")), "nva_x");
        assert_eq!(bearer_token(&auth("bearer \t nva_x \u{a0}")), "nva_x");
        assert_eq!(bearer_token(&auth("Bearer nva_x y")), "");
        assert_eq!(bearer_token(&auth("Bearernva_x")), "");
        assert_eq!(bearer_token(&auth("Bearer nvr_x")), "");
        assert_eq!(bearer_token(&auth(" Bearer nva_x")), "");
        assert_eq!(legacy_supplied(&auth("Bearer  tok")), "tok");
        assert_eq!(legacy_supplied(&auth("Bearertok")), "Bearertok");
        assert_eq!(legacy_supplied(&auth("tok")), "tok");
        assert_eq!(legacy_supplied(&auth("Bearer Bearer tok")), "Bearer tok");
    }

    #[test]
    fn node_header_joining() {
        let h: Vec<(&str, &[u8])> = vec![
            ("Cookie", b"a=1"),
            ("authorization", b"Bearer first"),
            ("cookie", b"b=2"),
            ("Authorization", b"Bearer second"),
            ("origin", b"https://a"),
            ("Origin", b"https://b"),
            ("x-csrf-token", b"t\xe9"),
        ];
        let c = Creds::from_headers("POST", h);
        assert_eq!(c.cookie.as_deref(), Some("a=1; b=2"));
        assert_eq!(c.authorization.as_deref(), Some("Bearer first"));
        assert_eq!(c.origin.as_deref(), Some("https://a, https://b"));
        assert_eq!(c.csrf.as_deref(), Some("t\u{e9}"));
    }

    #[test]
    fn cookie_value_agrees_with_parse() {
        for h in [
            "a=1; a=2",
            " a =%41",
            "a",
            "=a; a=b=c",
            "__proto__=1; a=%",
            "a=%C3%A9;a",
        ] {
            let all = parse_cookies(h);
            assert_eq!(cookie_value(h, "a"), all.get("a").cloned(), "{h}");
        }
    }
}
