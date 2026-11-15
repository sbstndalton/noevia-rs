//! The Nextcloud MCP pass-through credential, made by the front itself: core `mcp-wiring.cjs`
//! `mcpAuthHeaders()` with `parseNextcloudOrigins` / `createCredentialOriginCheck`, over this front's
//! own projection of the account's storage connection (core `authService.getStorage(userId, true)`).
//!
//! Today Node supplies this credential with every routed call (`nextcloud` in `POST /v1/mcp/call`,
//! mcp_call.rs), because Node used to hold the storage connection. The front has owned that row and its
//! credential for a long time (storage_integration_routes.rs, nextcloud_routes.rs), so a caller with no
//! Node behind it (the native chat loop calling the front's call routing, which answers "needed" when
//! a call routes to a Nextcloud server without it) can make the same headers here.
//!
//! What core does, step by step, and what this module does for each:
//! - no workspace in the request scope: no pass-through ([`Decision::None`]);
//! - the workspace account's connection is read with its credential; a read that throws makes the whole
//!   call throw ([`Decision::Unreadable`]);
//! - only a `nextcloud` or `webdav` connection qualifies, and only with a user name and a credential
//!   (a credential that no longer opens reads as none, as core's `getStorage` treats it);
//! - the connection's address must have an origin the operator declared in `MCP_NEXTCLOUD_ORIGINS`,
//!   else core logs `[mcp] refusing to forward credentials for <address>: origin not in
//!   MCP_NEXTCLOUD_ORIGINS` and answers none ([`Decision::Refused`]);
//! - then `Authorization: Basic base64(user:credential)` and `X-Cowork-User-ID: <workspace account>`, in
//!   that order ([`PassThrough`]).
//!
//! Switch: `NOEVIA_RUST_MCP_NEXTCLOUD=1` ([`enabled`]; off by default). Nothing in this build calls
//! this module yet: the caller is the front's call routing (council p26-2 `mcp_route.rs`), which with
//! the switch on answers its own "needed" instead of asking Node. Off, everything is as before.
//!
//! Named differences (both fail closed; neither forwards anything core would not):
//! - core main's origin check compares serialized origins, and an address with an opaque origin (any
//!   non-special scheme) serializes as `null`; an operator list that contains the word `null` therefore
//!   lets core forward a credential to such an address (noevia#2900, fixed in core alongside). Here an
//!   opaque origin never matches.
//! - core with no secrets key loaded forwards the stored value as it is (`secrets ? decrypt : row.secret`);
//!   this front refuses to open a stored credential without its keys ([`Decision::Unreadable`]).
//! - the workspace must be the signed-in account's own (the projection binds a credential to the
//!   request gate's identity); a workspace of another account is [`Decision::OtherAccount`], never
//!   that account's credential. Core reads `workspace.userId` whatever it is.
//! - more fail-closed refusals than core has, all [`Decision::Unreadable`] (the call then answers
//!   `mcp_call::UNAVAILABLE`): no data directory, a store that does not open, a key file that does not
//!   read, a stored credential over the projection's size bound (noevia#2904 item 5).
//! - [`resolve_blocking`] reads the key file on every call and callers pass the [`Origins`] they hold;
//!   core reads both once at boot. A key rotated while the front runs is picked up on the next call here.
//!
//! The operator's list is trimmed as JavaScript trims (U+FEFF yes, U+0085 no). The discovery handle
//! (`mcp_discovery_backend::parse_nextcloud_origins`) and the connector view (`nextcloud_routes.rs`) use
//! this same list and check (noevia#2900), so the three can never disagree on an address.
use crate::decision_settings_routes::js_trim;
use base64::Engine as _;
use js_json::JValue;
use zeroize::Zeroizing;

/// The switch: `1` makes the pass-through here; anything else leaves it to Node.
pub const SWITCH: &str = "NOEVIA_RUST_MCP_NEXTCLOUD";
/// The operator's declared origins of the one Nextcloud the MCP server talks to.
pub const ORIGINS_ENV: &str = "MCP_NEXTCLOUD_ORIGINS";
/// The second header core sends: which account the call acts for.
pub const USER_HEADER: &str = "X-Cowork-User-ID";

/// Whether `NOEVIA_RUST_MCP_NEXTCLOUD` (its value, if set) turns this on: exactly `1`.
pub fn enabled_from(value: Option<&str>) -> bool {
    value == Some("1")
}

/// [`enabled_from`] over the process environment.
pub fn enabled() -> bool {
    enabled_from(std::env::var(SWITCH).ok().as_deref())
}

/// The operator's list (core `parseNextcloudOrigins`): split at commas, each trimmed and stripped of
/// trailing slashes, empties dropped. Entries are compared as written (core does not normalise them).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Origins(Vec<String>);

impl Origins {
    /// `parseNextcloudOrigins(value)`.
    pub fn parse(value: &str) -> Origins {
        Origins(
            value
                .split(',')
                .map(|x| js_trim(x).trim_end_matches('/').to_owned())
                .filter(|x| !x.is_empty())
                .collect(),
        )
    }

    /// The process's `MCP_NEXTCLOUD_ORIGINS` (unset: none, so nothing is ever forwarded).
    pub fn from_env() -> Origins {
        Origins::parse(&std::env::var(ORIGINS_ENV).unwrap_or_default())
    }

    pub fn list(&self) -> &[String] {
        &self.0
    }

    /// core `createCredentialOriginCheck(list)(baseUrl)`: the address's origin is on the list. An
    /// address that does not parse never is; nor (difference, see the module) is an opaque origin.
    pub fn allowed(&self, base_url: &str) -> bool {
        allowed_in(&self.0, base_url)
    }
}

/// [`Origins::allowed`] over a list already parsed (the discovery handle keeps it as a `Vec`): the one
/// origin check of this front, used by the pass-through and the connector view alike (noevia#2900).
pub fn allowed_in(list: &[String], base_url: &str) -> bool {
    web_origin(base_url).is_some_and(|origin| list.contains(&origin))
}

/// `new URL(address).origin` as core's runtime serializes it, or `None` where that is `null` (an
/// opaque origin) or the address does not parse. One rule differs from the `url` crate's `origin()`:
/// a `blob:` address has its inner address's origin only when that address is `http` or `https`
/// (WHATWG URL, "origin" for `blob`); the crate takes it for any inner scheme, nested `blob:` included
/// (noevia#2904 item 2), which would let `blob:ws://host/x` match a listed `ws://host`.
pub fn web_origin(address: &str) -> Option<String> {
    let url = url::Url::parse(address).ok()?;
    let origin = if url.scheme() == "blob" {
        let inner = url::Url::parse(url.path()).ok()?;
        if !matches!(inner.scheme(), "http" | "https") {
            return None;
        }
        inner.origin()
    } else {
        url.origin()
    };
    origin.is_tuple().then(|| origin.ascii_serialization())
}

/// The account's saved connection, as far as the pass-through reads it.
pub enum Storage {
    /// The connection could not be read (core's `getStorage` throwing; here also: the credential keys
    /// are not loaded while a row exists).
    Unreadable,
    /// No row (the local default) or any connection: `dav` for a `nextcloud` or `webdav` kind.
    Connection {
        dav: bool,
        base_url: String,
        username: String,
        /// The opened credential; empty when there is none or it no longer opens.
        secret: Zeroizing<Vec<u8>>,
    },
}

impl Storage {
    /// The local default (no row).
    pub fn local() -> Storage {
        Storage::Connection {
            dav: false,
            base_url: String::new(),
            username: String::new(),
            secret: Zeroizing::new(Vec::new()),
        }
    }
}

/// The Nextcloud pass-through's headers as a call carries them (mcp_call.rs `Request::nextcloud`). They hold the account's storage
/// credential (`Authorization: Basic ...`), so `Debug` prints the header names only (noevia#2904 item 1):
/// a `{request:?}` never prints the credential. Each copy wipes its values when dropped; the copies the
/// transport makes to send them (and a parsed request body's text) are not wiped.
#[derive(Clone, PartialEq)]
pub struct PassHeaders(Vec<(String, String)>);

impl PassHeaders {
    pub fn new(pairs: Vec<(String, String)>) -> PassHeaders {
        PassHeaders(pairs)
    }

    /// The pairs in the order they are sent.
    pub fn pairs(&self) -> &[(String, String)] {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Debug for PassHeaders {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.0.iter().map(|(k, _)| format!("{k}: <redacted>")))
            .finish()
    }
}

impl Drop for PassHeaders {
    fn drop(&mut self) {
        use zeroize::Zeroize as _;
        for (_, v) in &mut self.0 {
            v.zeroize();
        }
    }
}

/// The two headers for one call. No `Debug`, `Clone` or serialization: it carries the credential.
pub struct PassThrough {
    authorization: Zeroizing<String>,
    user: String,
}

impl PassThrough {
    /// `{ Authorization: 'Basic ' + base64(user:secret), 'X-Cowork-User-ID': workspace }`.
    fn new(username: &str, secret: &[u8], workspace_user: &str) -> PassThrough {
        // core: Buffer.from(`${username}:${secret}`) (UTF-8; the credential was opened as text).
        let mut plain = Zeroizing::new(Vec::with_capacity(username.len() + 1 + secret.len()));
        plain.extend_from_slice(username.as_bytes());
        plain.push(b':');
        plain.extend_from_slice(secret);
        // Sized up front so the encoder never reallocates (a grown buffer would leave unzeroed copies).
        let mut authorization = Zeroizing::new(String::with_capacity(6 + 4 * (plain.len() / 3 + 1)));
        authorization.push_str("Basic ");
        base64::engine::general_purpose::STANDARD.encode_string(plain.as_slice(), &mut *authorization);
        PassThrough {
            authorization,
            user: workspace_user.to_owned(),
        }
    }

    /// The headers in core's order.
    pub fn headers(&self) -> Vec<(String, Zeroizing<String>)> {
        vec![
            ("Authorization".into(), self.authorization.clone()),
            (USER_HEADER.into(), Zeroizing::new(self.user.clone())),
        ]
    }

    /// mcp_call.rs `Request::nextcloud`: the same pairs, as Node sends them ([`PassHeaders`]).
    pub fn as_request(&self) -> PassHeaders {
        PassHeaders::new(vec![
            ("Authorization".into(), self.authorization.to_string()),
            (USER_HEADER.into(), self.user.clone()),
        ])
    }

    /// The `nextcloud` field of a routed call's body (core `Object.fromEntries(...)`). Plain text: it is
    /// the body Node would send, made only to be sent.
    pub fn as_json(&self) -> JValue {
        JValue::Obj(
            self.as_request()
                .pairs()
                .iter()
                .map(|(k, v)| (k.clone(), JValue::Str(v.clone())))
                .collect(),
        )
    }

    /// The account the call acts for.
    pub fn user(&self) -> &str {
        &self.user
    }
}

/// What `mcpAuthHeaders()` comes to for one call.
pub enum Decision {
    Headers(PassThrough),
    /// No pass-through: no workspace, not a Nextcloud or WebDAV connection, or no user name or
    /// credential. The call then answers core's "needs your Nextcloud account" text.
    None,
    /// The connection's origin is not on the operator's list: core warns (with the address) and
    /// answers none, so the call answers the same text as [`Decision::None`].
    Refused { base_url: String },
    /// The connection could not be read: core's call throws.
    Unreadable,
    /// The workspace is not the signed-in account's own (see the module): nothing is read.
    OtherAccount,
}

impl Decision {
    /// The `nextcloud` field of the call: the headers, or `null` for none. `None` for the two cases
    /// that are not an answer core would send (the call fails instead).
    pub fn request_value(&self) -> Option<JValue> {
        match self {
            Decision::Headers(p) => Some(p.as_json()),
            Decision::None | Decision::Refused { .. } => Some(JValue::Null),
            Decision::Unreadable | Decision::OtherAccount => None,
        }
    }

    /// core's warning for a refused origin, word for word.
    pub fn warning(&self) -> Option<String> {
        match self {
            Decision::Refused { base_url } => Some(format!(
                "[mcp] refusing to forward credentials for {}: origin not in {ORIGINS_ENV}",
                without_userinfo(base_url)
            )),
            _ => None,
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Decision::Headers(_) => "headers",
            Decision::None => "none",
            Decision::Refused { .. } => "refused",
            Decision::Unreadable => "unreadable",
            Decision::OtherAccount => "other-account",
        }
    }
}

impl std::fmt::Debug for Decision {
    // The headers are never printed: only which case it is and, for a refusal, the address.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Decision::Refused { base_url } => write!(f, "Refused({})", without_userinfo(base_url)),
            Decision::Headers(p) => write!(f, "Headers(user={})", p.user),
            other => f.write_str(other.kind()),
        }
    }
}

/// The stored address without its `user:password@` (core `withoutUserinfo`, noevia#2904 item 4): a log
/// line never carries a credential. Byte for byte core's
/// `/^([A-Za-z][A-Za-z0-9+.-]*:[\/\\]{2})[^\/\\?#]*@/` replaced by its first group: after a scheme
/// and two slashes (either way), everything up to the authority's last `@`.
pub fn without_userinfo(address: &str) -> std::borrow::Cow<'_, str> {
    let b = address.as_bytes();
    let Some(first) = b.first() else {
        return address.into();
    };
    if !first.is_ascii_alphabetic() {
        return address.into();
    }
    let mut i = 1;
    while b
        .get(i)
        .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'.' | b'-'))
    {
        i += 1;
    }
    let slash = |c: Option<&u8>| matches!(c, Some(b'/' | b'\\'));
    if b.get(i) != Some(&b':') || !slash(b.get(i + 1)) || !slash(b.get(i + 2)) {
        return address.into();
    }
    let start = i + 3;
    let rest = b.get(start..).unwrap_or_default();
    let end = rest
        .iter()
        .position(|c| matches!(c, b'/' | b'\\' | b'?' | b'#'))
        .unwrap_or(rest.len());
    let authority = rest.get(..end).unwrap_or_default();
    match authority.iter().rposition(|c| *c == b'@') {
        // Every cut is at an ASCII byte, so both halves stay valid text.
        Some(at) => format!(
            "{}{}",
            address.get(..start).unwrap_or_default(),
            address.get(start + at + 1..).unwrap_or_default()
        )
        .into(),
        None => address.into(),
    }
}

/// core `mcpAuthHeaders()` over a storage read: `workspace_user` is `workspace.userId` (`None`: no
/// workspace in the scope), `read` is `storageFor(userId)` (asked only when a workspace exists).
pub fn decide(
    workspace_user: Option<&str>,
    read: impl FnOnce(&str) -> Storage,
    origins: &Origins,
) -> Decision {
    let Some(user) = workspace_user else {
        return Decision::None;
    };
    // core: storageFor('') finds no row, the local default, which never qualifies.
    if user.is_empty() {
        return Decision::None;
    }
    match read(user) {
        Storage::Unreadable => Decision::Unreadable,
        Storage::Connection {
            dav,
            base_url,
            username,
            secret,
        } => {
            if !dav || username.is_empty() || secret.is_empty() {
                return Decision::None;
            }
            if !origins.allowed(&base_url) {
                return Decision::Refused { base_url };
            }
            Decision::Headers(PassThrough::new(&username, &secret, user))
        }
    }
}

/// The account's connection through this front's projection (the same read the connectors page and
/// the storage routes make), bound to the request gate's `identity`.
#[cfg(feature = "rust-storage-reads")]
pub fn read_storage(app: &crate::App, identity: &server_auth::Identity) -> Storage {
    use server_storage_reads::{owner_secret, protocol::Kind};
    let Some(data_dir) = app.config.data_dir.as_ref() else {
        return Storage::Unreadable;
    };
    let previous = std::env::var("SECRETS_KEY_PREVIOUS")
        .ok()
        .map(Zeroizing::new);
    let keys =
        owner_secret::load_existing_keys(data_dir, previous.as_deref().map(String::as_str)).ok();
    let Ok(store) = app.identity.store_blocking() else {
        return Storage::Unreadable;
    };
    let Ok(projected) = owner_secret::project_connection_with(&store, identity, keys.as_ref())
    else {
        return Storage::Unreadable;
    };
    let c = projected.connection();
    Storage::Connection {
        dav: matches!(c.kind, Kind::Nextcloud | Kind::WebDav),
        base_url: c.base_url.clone(),
        username: c.username.clone(),
        secret: c.secret.clone(),
    }
}

/// [`decide`] for a call made by the signed-in `identity` in `workspace_user`'s workspace. The caller
/// logs [`Decision::warning`] where core logs it (in order with the call's other lines). Blocking (a
/// store read): call it off the async workers.
#[cfg(feature = "rust-storage-reads")]
pub fn resolve_blocking(
    app: &crate::App,
    identity: &server_auth::Identity,
    workspace_user: Option<&str>,
    origins: &Origins,
) -> Decision {
    if let Some(w) = workspace_user {
        if !w.is_empty() && w != identity.user.id {
            return Decision::OtherAccount;
        }
    }
    decide(workspace_user, |_| read_storage(app, identity), origins)
}

/// [`resolve_blocking`] on the blocking pool. A task that does not finish is [`Decision::Unreadable`].
#[cfg(feature = "rust-storage-reads")]
pub async fn resolve(
    app: std::sync::Arc<crate::App>,
    identity: server_auth::Identity,
    workspace_user: Option<String>,
    origins: std::sync::Arc<Origins>,
) -> Decision {
    tokio::task::spawn_blocking(move || {
        resolve_blocking(&app, &identity, workspace_user.as_deref(), &origins)
    })
    .await
    .unwrap_or(Decision::Unreadable)
}

#[cfg(test)]
#[allow(clippy::panic)]
mod tests {
    use super::*;

    fn conn(dav: bool, base: &str, user: &str, secret: &str) -> Storage {
        Storage::Connection {
            dav,
            base_url: base.into(),
            username: user.into(),
            secret: Zeroizing::new(secret.as_bytes().to_vec()),
        }
    }

    fn origins() -> Origins {
        Origins::parse("https://cloud.example.test, http://nc.lan:8080/")
    }

    #[test]
    fn the_switch_is_exactly_one() {
        assert!(enabled_from(Some("1")));
        for v in [None, Some(""), Some("0"), Some("true"), Some(" 1"), Some("1 "), Some("on")] {
            assert!(!enabled_from(v), "{v:?}");
        }
    }

    #[test]
    fn the_list_is_split_trimmed_and_stripped_as_core_does() {
        assert_eq!(
            Origins::parse(" https://a.test/ ,, http://b.test:81//,\u{feff}https://c.test\u{feff},")
                .list(),
            ["https://a.test", "http://b.test:81", "https://c.test"]
        );
        // U+0085 is not JavaScript white space: kept, so it never matches an origin.
        assert_eq!(
            Origins::parse("\u{85}https://a.test").list(),
            ["\u{85}https://a.test"]
        );
        // Trim first, then the slashes: a slash before a space survives with the space gone.
        assert_eq!(Origins::parse("https://a.test/ /").list(), ["https://a.test/ "]);
        assert!(Origins::parse("").list().is_empty());
        assert!(Origins::parse(" , ,").list().is_empty());
    }

    // noevia#2904 item 2: a blob: address has its inner origin only for an http(s) inner address.
    #[test]
    fn a_blob_address_has_an_origin_only_around_http_or_https() {
        let o = Origins::parse(
            "https://cloud.example.test, ws://cloud.example.test, ftp://cloud.example.test, null",
        );
        assert!(o.allowed("blob:https://cloud.example.test/0000"));
        assert!(o.allowed("BLOB:https://cloud.example.test/0000"));
        for no in [
            "blob:ws://cloud.example.test/0000",
            "blob:ftp://cloud.example.test/0000",
            "blob:blob:https://cloud.example.test/0000",
            "blob:dav://cloud.example.test/0000",
            "blob:not a url",
            "blob:",
        ] {
            assert!(!o.allowed(no), "{no}");
            assert_eq!(web_origin(no), None, "{no}");
        }
        assert_eq!(
            web_origin("blob:http://nc.lan:8080/x").as_deref(),
            Some("http://nc.lan:8080")
        );
        assert_eq!(
            web_origin("ws://cloud.example.test/").as_deref(),
            Some("ws://cloud.example.test")
        );
    }

    // noevia#2904 item 4: the warning and Debug never print a stored user name or password.
    #[test]
    fn the_refusal_warning_drops_the_userinfo_as_core_does() {
        for (from, to) in [
            ("https://qa:pw@other.test/dav", "https://other.test/dav"),
            ("https://qa@x:pw@other.test/dav?a@b", "https://other.test/dav?a@b"),
            ("https:\\\\qa:pw@other.test\\dav", "https:\\\\other.test\\dav"),
            ("dav://qa:pw@cloud.example.test/", "dav://cloud.example.test/"),
            ("https://other.test/a@b", "https://other.test/a@b"),
            ("https://other.test#qa:pw@x", "https://other.test#qa:pw@x"),
            ("https:/qa:pw@other.test/", "https:/qa:pw@other.test/"),
            ("1https://qa:pw@other.test/", "1https://qa:pw@other.test/"),
            ("https://ü:pw@other.test/", "https://other.test/"),
            ("https://qa:pw@", "https://"),
            ("", ""),
        ] {
            assert_eq!(without_userinfo(from), to, "{from}");
        }
        let d = decide(
            Some("u-qa-1"),
            |_| conn(true, "https://qa:secret-pw@other.test/dav", "qa", "x"),
            &origins(),
        );
        let warning = d.warning().unwrap_or_default();
        assert_eq!(
            warning,
            "[mcp] refusing to forward credentials for https://other.test/dav: origin not in MCP_NEXTCLOUD_ORIGINS"
        );
        assert!(!format!("{d:?}").contains("secret-pw"));
    }

    #[test]
    fn an_origin_is_compared_as_the_url_serializes_it() {
        let o = origins();
        for yes in [
            "https://cloud.example.test",
            "https://cloud.example.test/remote.php/dav/files/qa",
            "https://CLOUD.Example.TEST:443/x",
            "https://qa:pw@cloud.example.test/x",
            "http://nc.lan:8080/",
        ] {
            assert!(o.allowed(yes), "{yes}");
        }
        for no in [
            "",
            "not a url",
            "http://cloud.example.test",
            "https://cloud.example.test:8443/",
            "https://cloud.example.test.evil.test/",
            "http://nc.lan/",
            "http://nc.lan:8081/",
            "https://evil.test/?https://cloud.example.test",
        ] {
            assert!(!o.allowed(no), "{no}");
        }
    }

    #[test]
    fn an_opaque_origin_never_matches_even_a_listed_null() {
        let o = Origins::parse("null,https://cloud.example.test");
        for no in ["dav://cloud.example.test/", "data:text/plain,x", "file:///etc/x"] {
            assert!(!o.allowed(no), "{no}");
        }
        assert!(o.allowed("https://cloud.example.test/"));
    }

    #[test]
    fn no_workspace_or_no_qualifying_connection_is_none_and_reads_nothing_without_a_workspace() {
        let o = origins();
        assert!(matches!(
            decide(None, |_| panic!("not read"), &o),
            Decision::None
        ));
        assert!(matches!(
            decide(Some(""), |_| panic!("not read"), &o),
            Decision::None
        ));
        assert!(matches!(decide(Some("u1"), |_| Storage::local(), &o), Decision::None));
        for s in [
            conn(false, "https://cloud.example.test", "qa", "pw"),
            conn(true, "https://cloud.example.test", "", "pw"),
            conn(true, "https://cloud.example.test", "qa", ""),
        ] {
            assert!(matches!(decide(Some("u1"), |_| s, &o), Decision::None));
        }
    }

    #[test]
    fn a_connection_off_the_list_is_refused_with_cores_warning() {
        let d = decide(
            Some("u1"),
            |_| conn(true, "https://other.example.test/dav", "qa", "pw"),
            &origins(),
        );
        assert_eq!(
            d.warning().as_deref(),
            Some("[mcp] refusing to forward credentials for https://other.example.test/dav: origin not in MCP_NEXTCLOUD_ORIGINS")
        );
        assert_eq!(d.request_value(), Some(JValue::Null));
        // An empty list forwards nothing.
        let d = decide(
            Some("u1"),
            |_| conn(true, "https://cloud.example.test", "qa", "pw"),
            &Origins::default(),
        );
        assert!(matches!(d, Decision::Refused { .. }));
    }

    #[test]
    fn the_headers_are_basic_user_colon_secret_then_the_workspace_account() {
        let mut asked = None;
        let d = decide(
            Some("u-qa-1"),
            |u| {
                asked = Some(u.to_owned());
                conn(true, "http://nc.lan:8080/remote.php/dav", "qa-user", "app pässword:x")
            },
            &origins(),
        );
        assert_eq!(asked.as_deref(), Some("u-qa-1"));
        let Decision::Headers(p) = &d else {
            panic!("{d:?}")
        };
        let want = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode("qa-user:app pässword:x")
        );
        assert_eq!(
            p.as_request().pairs(),
            [
                ("Authorization".to_string(), want.clone()),
                ("X-Cowork-User-ID".to_string(), "u-qa-1".to_string())
            ]
        );
        assert_eq!(
            d.request_value(),
            Some(JValue::Obj(vec![
                ("Authorization".into(), JValue::Str(want)),
                ("X-Cowork-User-ID".into(), JValue::Str("u-qa-1".into())),
            ]))
        );
        assert_eq!(d.warning(), None);
        // The debug form never shows the credential.
        assert_eq!(format!("{d:?}"), "Headers(user=u-qa-1)");
    }

    #[test]
    fn an_unreadable_connection_is_no_answer_core_would_send() {
        let d = decide(Some("u1"), |_| Storage::Unreadable, &origins());
        assert!(matches!(d, Decision::Unreadable));
        assert_eq!(d.request_value(), None);
        assert_eq!(Decision::OtherAccount.request_value(), None);
    }
}
