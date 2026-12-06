//! The request pipeline: switch → route → authentication → headers → ownership → rewrite.
//!
//! [`Gateway::prepare`] turns one inbound request plus the identity the Noevia auth gate already
//! established into the exact request to send to Hermes, or a [`Refusal`]. It does no I/O; the
//! front (not wired in this scaffold) authenticates, calls this, sends the result to
//! `127.0.0.1:<port>` and streams the response back through
//! [`crate::headers::strip_response_headers`].

use crate::config::GatewayConfig;
use crate::egress::{self, WebChoice};
use crate::headers::{self, HeaderRefusal};
use crate::identity::{
    derive_scope, derive_session_key, derive_upstream_key, AccountId, AuthVia, AuthenticatedUser,
    Channel, ProfileName, ScopeSecret, UserScope,
};
use crate::routes::{self, Denied, Route, RunOp, SessionOp};
use std::collections::{HashMap, HashSet};
use std::fmt;
use zeroize::Zeroizing;

/// Why the gateway answered itself instead of forwarding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The switch is off: 404, indistinguishable from no route.
    Disabled,
    /// No authenticated Noevia user: 401.
    Unauthenticated,
    /// Not allowlisted, malformed, or another account's session/run: 404 (never 403, so ids do
    /// not leak whether they exist).
    NotFound,
    /// A header rule refused the request: 400.
    BadHeader(HeaderRefusal),
}

impl Refusal {
    pub fn status(&self) -> u16 {
        match self {
            Refusal::Disabled | Refusal::NotFound => 404,
            Refusal::Unauthenticated => 401,
            Refusal::BadHeader(_) => 400,
        }
    }
}

/// One inbound request, as the front parsed it.
#[derive(Debug, Clone, Copy)]
pub struct InboundRequest<'a> {
    pub method: &'a str,
    /// Path without the query string.
    pub path: &'a str,
    /// Raw query string without `?`.
    pub query: Option<&'a str>,
    pub headers: &'a [(String, String)],
}

/// Which Hermes sessions and runs each profile created through the gateway. Hermes's own
/// profile isolation already answers 404 for another profile's ids; this is the second,
/// independent check (spec section c).
pub trait OwnershipCheck {
    fn owns_session(&self, profile: &ProfileName, session_id: &str) -> bool;
    fn owns_run(&self, profile: &ProfileName, run_id: &str) -> bool;
}

/// In-memory ownership ledger (tests, and the shape of the persistent table in the spec).
#[derive(Debug, Default)]
pub struct OwnershipLedger {
    sessions: HashMap<ProfileName, HashSet<String>>,
    runs: HashMap<ProfileName, HashSet<String>>,
}

impl OwnershipLedger {
    pub fn record_session(&mut self, profile: &ProfileName, session_id: &str) {
        self.sessions
            .entry(profile.clone())
            .or_default()
            .insert(session_id.to_string());
    }

    pub fn record_run(&mut self, profile: &ProfileName, run_id: &str) {
        self.runs
            .entry(profile.clone())
            .or_default()
            .insert(run_id.to_string());
    }
}

impl OwnershipCheck for OwnershipLedger {
    fn owns_session(&self, profile: &ProfileName, session_id: &str) -> bool {
        self.sessions
            .get(profile)
            .is_some_and(|s| s.contains(session_id))
    }

    fn owns_run(&self, profile: &ProfileName, run_id: &str) -> bool {
        self.runs.get(profile).is_some_and(|s| s.contains(run_id))
    }
}

/// What the account is allowed beyond authentication (from Noevia settings).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccountPolicy {
    /// Admin cap on web access for this account.
    pub web_cap: WebChoice,
    /// Web default for turns that send no `X-Noevia-Web` on this channel.
    pub channel_web_default: WebChoice,
}

impl Default for AccountPolicy {
    fn default() -> AccountPolicy {
        AccountPolicy {
            web_cap: WebChoice::Allowed,
            channel_web_default: WebChoice::Blocked,
        }
    }
}

/// The exact request to send to Hermes on loopback.
pub struct UpstreamRequest {
    pub route: Route,
    pub method: &'static str,
    /// `/p/<profile>` + the canonical Hermes path.
    pub path: String,
    pub query: Option<String>,
    pub headers: Vec<(&'static str, Zeroizing<String>)>,
    pub scope: UserScope,
    /// The turn's web decision, recorded for the policy plugin when [`Route::starts_turn`].
    pub web: WebChoice,
}

impl fmt::Debug for UpstreamRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<&str> = self.headers.iter().map(|(n, _)| *n).collect();
        f.debug_struct("UpstreamRequest")
            .field("method", &self.method)
            .field("path", &self.path)
            .field("query", &self.query)
            .field("header_names", &names)
            .field("profile", &self.scope.profile)
            .field("web", &self.web)
            .finish()
    }
}

/// The outcome of [`Gateway::prepare`].
#[derive(Debug)]
pub enum Prepared {
    /// Answer locally (health): no upstream call.
    Local(Route),
    Forward(UpstreamRequest),
}

pub struct Gateway {
    config: GatewayConfig,
    scope_secret: ScopeSecret,
    upstream_secret: ScopeSecret,
}

impl fmt::Debug for Gateway {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Gateway")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl Gateway {
    pub fn new(
        config: GatewayConfig,
        scope_secret: ScopeSecret,
        upstream_secret: ScopeSecret,
    ) -> Gateway {
        Gateway {
            config,
            scope_secret,
            upstream_secret,
        }
    }

    pub fn scope_for(&self, account: &AccountId) -> UserScope {
        derive_scope(&self.scope_secret, account)
    }

    /// Decides one request. `user` is what the Noevia auth gate established (`None` when it found
    /// no valid credential); nothing in `req` can change it.
    pub fn prepare(
        &self,
        req: InboundRequest<'_>,
        user: Option<&AuthenticatedUser>,
        policy: AccountPolicy,
        owned: &dyn OwnershipCheck,
    ) -> Result<Prepared, Refusal> {
        if !self.config.switch.is_on() {
            return Err(Refusal::Disabled);
        }
        let route =
            routes::classify(req.method, req.path).map_err(|_: Denied| Refusal::NotFound)?;
        if route.is_local() {
            return Ok(Prepared::Local(route));
        }
        let user = user.ok_or(Refusal::Unauthenticated)?;
        let sanitized = headers::sanitize(req.headers).map_err(Refusal::BadHeader)?;
        let scope = derive_scope(&self.scope_secret, &user.account);

        // Ownership: path ids and a continued session id must belong to this account's profile.
        let path_owned = match &route {
            Route::Session { id, .. } => owned.owns_session(&scope.profile, id),
            Route::Run { id, .. } => owned.owns_run(&scope.profile, id),
            _ => true,
        };
        let header_owned = sanitized
            .session_id
            .as_deref()
            .is_none_or(|sid| owned.owns_session(&scope.profile, sid));
        if !path_owned || !header_owned {
            return Err(Refusal::NotFound);
        }

        let web = if route.starts_turn() {
            egress::effective(policy.web_cap, sanitized.web, policy.channel_web_default)
        } else {
            WebChoice::Blocked
        };
        let session_key = derive_session_key(
            &self.scope_secret,
            &user.account,
            &Channel::for_via(&user.via),
        );
        let upstream_key = derive_upstream_key(&self.upstream_secret, &user.account);
        let headers = headers::inject(&sanitized, &upstream_key, &session_key);
        let method = method_str(&route);
        let query = route.filter_query(req.query);
        Ok(Prepared::Forward(UpstreamRequest {
            path: format!("/p/{}{}", scope.profile.as_str(), route.path()),
            route,
            method,
            query,
            headers,
            scope,
            web,
        }))
    }
}

fn method_str(route: &Route) -> &'static str {
    match route {
        Route::Health
        | Route::Models
        | Route::Capabilities
        | Route::Skills
        | Route::Toolsets
        | Route::ListSessions
        | Route::GetResponse { .. } => "GET",
        Route::CreateSession
        | Route::ChatCompletions
        | Route::CreateResponse
        | Route::CreateRun => "POST",
        Route::DeleteResponse { .. } => "DELETE",
        Route::Session { op, .. } => match op {
            SessionOp::Get | SessionOp::Messages => "GET",
            SessionOp::Patch => "PATCH",
            SessionOp::Delete => "DELETE",
            SessionOp::Fork | SessionOp::Chat | SessionOp::ChatStream => "POST",
        },
        Route::Run { op, .. } => match op {
            RunOp::Get | RunOp::Events => "GET",
            RunOp::Approval | RunOp::Clarify | RunOp::Steer | RunOp::Stop => "POST",
        },
    }
}

/// Whether this identity may manage app keys (issuance, rotation, revocation): a signed-in
/// browser session only, never an app key or a device token.
pub fn may_manage_app_keys(user: &AuthenticatedUser) -> bool {
    matches!(user.via, AuthVia::BrowserSession)
}
