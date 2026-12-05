//! A native chat turn on a plain provider row (sbstndalton/noevia#2996 stage A2; the provider-row
//! slice of the closed noevia-rs#607): what chat_native.rs needs to run a handed-off turn whose
//! `prepared` frame names a provider other than the default one, with `crates/chat-upstream`'s
//! [`ProviderHost`] around the front's own host.
//!
//! Behind `NOEVIA_RUST_CHAT_PROVIDERS` ([`crate::chat_native::ChatProviders`], config.rs
//! `chat_providers`; off unless it says `1`). Off, the hand-off caps are exactly what they were and
//! core keeps every provider row's turn in Node, so nothing here runs. On, the caps name
//! `providers` ([`crate::chat_native::PROVIDERS_CAP`]) and core (rust-chat-native.cjs
//! `plainProviderRow`) hands off a plain provider row's turn: non-default, no Inference machine,
//! not external, not the sign-in provider, no route target. External rows and route-target turns
//! stay in Node whatever the switch says (their tool rules are core's: noevia#2731 item 5).
//!
//! noevia#2996 R2: with the switch on, a turn on the default row whose deployment has a key (core's
//! `provider-key` refusal) is prepared here too (chat_prepare_native.rs no longer defers it, see
//! [`default_key_served`]) and runs on the front's own host with that key as its bearer
//! ([`DefaultKey`], read through [`crate::provider_key::chat_row_key`]). The deployment key is
//! never a sealed row value (core's workspace puts the environment's in place of any stored default
//! row), so Node's `openProviderKey` never read it either.
//!
//! What a provider-row turn gets here, as chat.cjs does for a non-default row:
//! - [`plan`] at the cut: the row looked up as the signed-in account now (the merged view, exact
//!   id), the target resolved and bound by [`chat_upstream::cut::cut`] in Node's order; the frame
//!   must agree with it (the bound address is the frame's `upstreamUrl`; no lease, no model manager,
//!   no title; the runtime limit is [`chat_upstream::limit::hosted_limit`] of the row). Anything else
//!   ends the turn with the native failure text before a byte goes out (fail closed).
//! - [`FrontRows`] per request: the account and the row as they are now (the binding's re-check),
//!   and the row's key read **only** through [`crate::provider_key::chat_row_key`]: opened with the
//!   binding of the file it was read from and the row's stored id, so a bound key copied to another
//!   row, file or account does not open (no bearer is sent, as core `openProviderKey` answers '').
//!   A rotated key is picked up on the next request.
//! - [`row_client`] (noevia-rs#953): the turn's engine client, made once per turn for the bound
//!   address through provider_probe.rs: the address is resolved once, every address it resolved to
//!   must pass the stored-row rules (link-local and cloud metadata never do, whoever owns the row),
//!   and the client connects only to those checked addresses (no second lookup, so no DNS
//!   rebinding). It follows no redirect (Node's fetch with `redirect: 'error'`), so a 3xx reaches
//!   [`ProviderHost`] as an answer and is refused. A refused address ends the turn with a clear
//!   error ([`Setup::AddressRefused`]) before anything is sent; there is no unchecked fallback.
//!
//! #844 PR-B (`NOEVIA_RUST_CHAT_EGRESS`, [`crate::chat_native::ChatEgress`]; only with the providers switch): an
//! external row's turn and a cloud route's turn are cut here too ([`Plan::Egress`]) and run with the egress gate
//! (chat-turn `egress`):
//! - (a) an external row: looked up as the signed-in account now, [`external_row`] (an unknown answer is external)
//!   must agree with the frame's `egress` facts (an external row with none, or facts on a row that is not external
//!   and no cloud route, are refused);
//! - (b) a cloud route's row: the frame's provider must be the account's current routing cloud provider
//!   (`routingModes.cloud.providerId`, server-routing-mode), and the row is forced external for every rule;
//! - either way the key is read only through [`crate::provider_key::chat_row_key`] ([`FrontRows::key`]), the gate is
//!   built from the runtime tool catalogue ([`chat_egress::TurnEgress::build`], #887 R1: no catalogue, no turn), the
//!   row's projection and the account's storage projection (kind, corpus root, address; no credentials).
//!   The sign-in row is not this front's (SIGNIN_EGRESS_AT_BRIDGE is a separate step).
//!
//! [`ProviderHost`]: chat_upstream::host::ProviderHost

use std::path::{Path, PathBuf};
use std::sync::Arc;

use chat_turn::host::Host;
use chat_turn::native::{Ended, Helpers, Process};
use chat_turn::prepared::Prepared;
use chat_upstream::cut::{self, Cut, NotCut};
use chat_upstream::host::Unsupported;
use chat_upstream::target::{Connection, Turn, User};
use js_json::JValue;
use server_auth::secrets::SecretKeys;

use crate::provider_files::CHATGPT_KIND;
use crate::App;

/// How long a cut binding holds (chat-upstream binding expiry).
pub const BINDING_MS: f64 = 2.0 * 60.0 * 60.0 * 1000.0;

/// Why a turn is refused (logged; the client sees the native failure text).
pub const ROW_MISSING: &str = "the frame's provider is not one of this account's rows";
pub const NO_ACCOUNT: &str = "the turn's account is not an active account";
pub const LOCAL_ENGINE: &str =
    "a provider row's frame asks for the local model manager, its lease or a title";
pub const ADDRESS: &str = "the frame's upstreamUrl is not the row's address";
pub const LIMIT: &str = "the frame's runtimeLimit is not the row's hosted limit";
pub const NODE_REFUSES: &str = "Node refuses this row's turn (sign-in or member origin)";
pub const NODE_THROWS: &str = "the row has no text baseUrl";
pub const EXTERNAL: &str =
    "an external row's turn stays in Node (its tool rules are core's, noevia#2731 item 5)";
/// #844 PR-B: why an egress turn is refused at the cut.
pub const EGRESS_OFF: &str =
    "the frame carries egress facts but this front does not run the egress gate";
pub const EGRESS_DEFAULT: &str = "the frame carries egress facts for the default row";
pub const NO_EGRESS: &str = "an external row's frame carries no egress facts";
pub const EGRESS_MISMATCH: &str =
    "the frame's egress facts are for a row that is neither external nor a cloud route's";
pub const CLOUD_ROW: &str = "the frame's cloud row is not the account's routing cloud provider";
/// #844 R2 (noevia-rs#901): a frame naming no cloud route for the row the account routes to the cloud.
pub const CLOUD_ROUTE_DENIED: &str =
    "the frame names no cloud route for the account's routing cloud provider";
/// #922 F3: an egress frame whose account routing setting cannot be read (R2 could not be checked).
pub const CLOUD_UNREAD: &str = "the account's routing cloud provider could not be read";
/// #844 PR-B: why an egress turn has no gate (the turn is refused, never run ungated).
pub const NO_CATALOGUE: &str = "the runtime tool catalogue could not be read or offers no tool";
pub const UNSUPPORTED: &str =
    "the row is not one the provider host takes (default, machine or sign-in transport)";
/// Why a provider-row turn has no client (see [`provider_client`]).
pub const NO_CLIENT: &str = "the redirect-refusing engine client could not be built";
/// noevia-rs#953: what the client is told when the row's address fails the address rules.
pub const ADDRESS_NOT_ALLOWED_TEXT: &str = "This provider's address is not allowed (a link-local, cloud metadata or reserved address), so nothing was sent to it.";
/// noevia-rs#953: what the client is told when the row's address resolves to nothing.
pub const ADDRESS_UNRESOLVED_TEXT: &str =
    "This provider's address could not be resolved, so nothing was sent to it.";
/// noevia-rs#953: what the client is told when the row's address is not an http(s) address, or
/// its checked client cannot be built.
pub const ADDRESS_INVALID_TEXT: &str =
    "This provider's address could not be used, so nothing was sent to it.";
/// noevia-rs#969 (rs#961 review): what a member is told for an address not allowed and for one that resolves to
/// nothing alike (an admin is told which: [`ADDRESS_NOT_ALLOWED_TEXT`], [`ADDRESS_UNRESOLVED_TEXT`]).
pub const ADDRESS_UNREACHABLE_TEXT: &str =
    "This provider's address could not be reached, so nothing was sent to it.";
/// How long the turn's one lookup of the row's address may take (the probe's deadline).
const ADDRESS_DEADLINE: std::time::Duration = crate::provider_probe::DEADLINE;

/// core ssrf.cjs `MEMBER_OUTBOUND_ORIGINS`, read per call ("" when unset).
fn member_origins() -> String {
    std::env::var("MEMBER_OUTBOUND_ORIGINS").unwrap_or_default()
}

/// What [`plan`] reads besides the frame.
pub struct Facts<'a> {
    /// Whether this front named `providers` (the switch, as of the hand-off).
    pub offered: bool,
    /// core `DEFAULT_PROVIDER_ID`.
    pub default_id: &'a str,
    /// The turn's account as the account store says now (`None`: removed or disabled).
    pub user: Option<&'a User>,
    /// The row with the frame's provider id, looked up as this account now (merged view, exact id).
    pub row: Option<&'a JValue>,
    pub member_origins: &'a str,
    pub now_ms: f64,
    /// #844 PR-B: whether this front named `egress-gate-v1` (the egress switch, as of the hand-off).
    pub egress_offered: bool,
    /// #844 PR-B: the account's routing cloud provider now (`routingModes.cloud.providerId`), read for every frame
    /// with egress facts (`None`: not read or unset; an unreadable setting refuses the frame in [`setup`], #922 F3). A
    /// cloud route's frame needs it to name the frame's row; any other egress frame is refused when it names that row
    /// (R2).
    pub cloud_provider: Option<&'a str>,
}

/// How chat_native.rs runs a frame.
#[derive(Debug, Clone, PartialEq)]
pub enum Plan {
    /// The front's host as it is: the default provider, or the switch off (today's path).
    Plain,
    /// The provider host around the front's, bound by this cut (boxed: clippy large_enum_variant).
    Provider(Box<Cut>),
    /// #844 PR-B: as [`Plan::Provider`], for an external row's or a cloud route's turn: run only with the egress
    /// gate. `external`: the turn's row is external for the gate (a cloud route's always is).
    Egress { cut: Box<Cut>, external: bool },
    /// Nothing is sent; the turn ends with the native failure text. The reason is for the log.
    Refuse(&'static str),
}

/// The plan for frame `p` (see the module docs).
pub fn plan(p: &Prepared, f: &Facts<'_>) -> Plan {
    // #844 PR-B: egress facts are only ever this front's when it named the gate, and never the default row's.
    if p.egress.is_some() {
        if !f.egress_offered {
            return Plan::Refuse(EGRESS_OFF);
        }
        if p.provider.id == f.default_id {
            return Plan::Refuse(EGRESS_DEFAULT);
        }
    }
    if !f.offered || p.provider.id == f.default_id {
        return Plan::Plain;
    }
    let Some(user) = f.user else {
        return Plan::Refuse(NO_ACCOUNT);
    };
    let Some(row) = f.row else {
        return Plan::Refuse(ROW_MISSING);
    };
    if p.manager_enabled || p.model_lease || p.title.enabled {
        return Plan::Refuse(LOCAL_ENGINE);
    }
    let turn = Turn {
        row,
        default_id: f.default_id,
        user: Some(user),
        member_origins: f.member_origins,
        machine: None,
        // The sign-in row is never this front's: read with its transport off, Node's own 409.
        sign_in: row.get("kind").as_str() == Some(CHATGPT_KIND),
        sign_in_enabled: false,
        connection: Connection::Missing,
        workspace_user: user.id.as_deref(),
        chat_id: p.chat_id.as_deref(),
        space_id: p.space_id.as_deref(),
    };
    let c = match cut::cut(
        &turn,
        &p.model,
        p.chat_key.as_deref(),
        f.now_ms + BINDING_MS,
    ) {
        Ok(c) => c,
        Err(NotCut::Node(_)) => return Plan::Refuse(NODE_REFUSES),
        Err(NotCut::Throws) => return Plan::Refuse(NODE_THROWS),
        Err(NotCut::NoUser) => return Plan::Refuse(NO_ACCOUNT),
        Err(NotCut::Unsupported(_)) => return Plan::Refuse(UNSUPPORTED),
    };
    // Without the egress gate an external row's turn stays in Node (`plainProviderRow`: `!t.external`). With it
    // (#844 PR-B) the frame's egress facts must agree with the row: (a) an external row carries them, (b) a cloud
    // route's frame names the account's current routing cloud provider; facts for any other row are refused.
    let external = external_row(row);
    let gated = match &p.egress {
        None if external && f.egress_offered => return Plan::Refuse(NO_EGRESS),
        None if external => return Plan::Refuse(EXTERNAL),
        None => None,
        Some(e) if e.route_cloud => {
            if f.cloud_provider != Some(p.provider.id.as_str()) {
                return Plan::Refuse(CLOUD_ROW);
            }
            Some(true)
        }
        // #844 R2: the frame says no cloud route, but its row is the one the account routes to the cloud: the
        // front does not take core's word that no cloud hold applies (fail closed, P02).
        Some(_) if f.cloud_provider == Some(p.provider.id.as_str()) => {
            return Plan::Refuse(CLOUD_ROUTE_DENIED)
        }
        Some(_) if !external => return Plan::Refuse(EGRESS_MISMATCH),
        Some(_) => Some(true),
    };
    if c.target.url != p.upstream_url {
        return Plan::Refuse(ADDRESS);
    }
    let (tokens, source) = chat_upstream::limit::hosted_limit(row);
    if p.runtime_limit.as_ref() != Some(&(tokens, source.to_string())) {
        return Plan::Refuse(LIMIT);
    }
    match gated {
        Some(external) => Plan::Egress {
            cut: Box::new(c),
            external,
        },
        None => Plan::Provider(Box::new(c)),
    }
}

/// core provider-egress.cjs `withoutUserinfo(url)`: the address without its user information (unchanged when it
/// has none or does not parse).
fn without_userinfo(text: &str) -> String {
    match url::Url::parse(text) {
        Ok(mut u) if !u.username().is_empty() || u.password().is_some() => {
            let _ = u.set_username("");
            let _ = u.set_password(None);
            u.to_string()
        }
        _ => text.to_string(),
    }
}

/// #844 PR-B: provider-egress.cjs `providerProjection` of a gated turn's row (the label as the refusal texts print
/// it); a cloud route's row is sent as `{ ...row, external: true }` (chat.cjs `:1045`).
pub fn egress_provider(row: &JValue, cloud: bool) -> chat_egress::Provider {
    let base = js_json::to_js_string(row.get("baseUrl")).unwrap_or_default();
    let label = row.get("label");
    chat_egress::Provider {
        kind: row.get("kind").as_str().map(|k| k.encode_utf16().collect()),
        external: cloud || matches!(row.get("external"), JValue::Bool(true)),
        base_url: without_userinfo(&base).encode_utf16().collect(),
        label: if label.truthy() {
            js_json::to_js_string(label)
                .unwrap_or_default()
                .encode_utf16()
                .collect()
        } else {
            Vec::new()
        },
    }
}

/// #844 PR-B: provider-egress.cjs `storageProjection` of the account's connection (no credentials).
pub fn egress_storage(
    s: &server_storage_reads::owner_secret::EgressStorage,
) -> chat_egress::Storage {
    chat_egress::Storage {
        kind: Some(s.kind.encode_utf16().collect()),
        corpus_root: s.corpus_root.encode_utf16().collect(),
        base_url: without_userinfo(&s.base_url).encode_utf16().collect(),
    }
}

/// #844 PR-B: the gate of a cut egress turn: [`chat_egress::TurnEgress::build`] over the runtime catalogue (`None`
/// when there is none: the turn is refused), the row's projection and the storage projection.
pub fn egress_gate(
    p: &Prepared,
    row: &JValue,
    external: bool,
    catalogue: &[(String, Vec<String>)],
    storage: Option<chat_egress::Storage>,
) -> Option<chat_turn::egress::Egress> {
    let frame = p.egress.as_ref()?;
    let boxes: Vec<chat_egress::CatalogueBox<'_>> = catalogue
        .iter()
        .map(|(id, tools)| chat_egress::CatalogueBox {
            id,
            tools: tools.iter().map(String::as_str).collect(),
        })
        .collect();
    let turn = chat_egress::TurnEgress::build(frame, external, &boxes).ok()?;
    Some(chat_turn::egress::Egress {
        turn,
        provider: egress_provider(row, frame.route_cloud),
        storage,
    })
}

/// core provider-egress.cjs `isExternalProvider(row)`, an unknown answer counted as external: a row
/// the server flagged external, a sign-in row, or a trial-terms host. The address is read without
/// its user information, as provider-egress.cjs `providerProjection` reads it.
pub fn external_row(row: &JValue) -> bool {
    let text = without_userinfo(&js_json::to_js_string(row.get("baseUrl")).unwrap_or_default());
    let provider = provider_egress::Provider {
        kind: row.get("kind").as_str().map(|k| k.encode_utf16().collect()),
        external: matches!(row.get("external"), JValue::Bool(true)),
        base_url: text.encode_utf16().collect(),
        label: Vec::new(),
    };
    provider_egress::external_strict(Some(&provider))
}

/// noevia#2996 R2: whether this front prepares and runs a turn on the default row whose deployment has
/// a key, which core keeps in Node (`provider-key`). Only with the switch on (`on`); only a deployment
/// that is not external ([`external_row`] of core's default row: an external row's tool rules are
/// core's, noevia#2731 item 5); and only when the engine address the turn goes to (`engine_base`, the
/// model router's when there is one) is the deployment's own `baseUrl`, so the key goes nowhere Node
/// would not send it. Without a key (unset or `local`) there is nothing to lift: `false`.
pub fn default_key_served(
    on: bool,
    engine_base: &str,
    env: impl Fn(&str) -> Option<String>,
) -> bool {
    if !on {
        return false;
    }
    let deployment = crate::provider_deployment::deployment_from(env);
    if deployment.key.is_empty() || deployment.key.as_str() == "local" {
        return false;
    }
    !external_row(&deployment.row()) && same_base(engine_base, &deployment.base_url)
}

/// The deployment key a request of a default-row turn to the engine at `engine_base` carries, read
/// through [`crate::provider_key::chat_row_key_in`] (the default row's read touches no file and no
/// account): `None` unless [`default_key_served`]. For the native classifier call (core auto-router.cjs
/// sends `headers(defaultProvider)`) and [`DefaultKey`].
pub fn default_key_for(
    on: bool,
    engine_base: &str,
    env: impl Fn(&str) -> Option<String>,
) -> Option<zeroize::Zeroizing<String>> {
    if !default_key_served(on, engine_base, &env) {
        return None;
    }
    let id = crate::provider_deployment::deployment_from(&env).id;
    crate::provider_key::chat_row_key_in(Path::new(""), None, "", &id, true, &env)
}

/// An engine address without a trailing `/` or `/v1` (chat_prepare_native.rs `base_trimmed`).
fn base_of(url: &str) -> &str {
    let t = url.trim_end_matches('/');
    t.strip_suffix("/v1").unwrap_or(t)
}

fn same_base(a: &str, b: &str) -> bool {
    !base_of(a).is_empty() && base_of(a) == base_of(b)
}

/// The path chat_prepare_native.rs puts after the engine base for a turn's rounds (`upstreamUrl`).
const COMPLETIONS: &str = "/v1/chat/completions";

/// noevia#2996 R2: the bearer of a turn on the default row whose deployment has a key, as core
/// providers.cjs `providerHeaders` sends it (`Authorization: Bearer <key>`), only on the turn's own
/// `upstreamUrl` (every round, the fallback, the summary and the title go there).
pub struct DefaultKey {
    url: String,
    key: zeroize::Zeroizing<String>,
}

impl DefaultKey {
    /// The default row's key for the frame `p`, read through
    /// [`crate::provider_key::chat_row_key`]; `None` with the switch off (`on`), on another row, or
    /// where [`default_key_served`] says the turn is not this front's.
    pub fn for_turn(on: bool, p: &Prepared) -> Option<Self> {
        Self::for_turn_in(on, p, |k| std::env::var(k).ok())
    }

    /// [`Self::for_turn`] over any environment lookup.
    pub fn for_turn_in(
        on: bool,
        p: &Prepared,
        env: impl Fn(&str) -> Option<String>,
    ) -> Option<Self> {
        if !on || p.provider.id != crate::provider_deployment::deployment_from(&env).id {
            return None;
        }
        let base = p.upstream_url.strip_suffix(COMPLETIONS)?;
        let key = default_key_for(on, base, &env)?;
        Some(Self {
            url: p.upstream_url.clone(),
            key,
        })
    }

    /// The `Authorization` value for a request to `url` (marked sensitive), `None` for any other address.
    pub fn header(&self, url: &str) -> Option<reqwest::header::HeaderValue> {
        if url != self.url {
            return None;
        }
        crate::bearer::bearer(self.key.as_str())
    }
}

impl std::fmt::Debug for DefaultKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // #843 N2: through printable_url, so credentials in the address are not printed.
        f.debug_struct("DefaultKey")
            .field("url", &chat_upstream::target::printable_url(&self.url))
            .finish_non_exhaustive()
    }
}

/// How chat_native.rs runs a handed-off frame ([`setup`]).
pub enum Setup {
    /// The front's host as it is: the default row, or the switch off (today's path).
    Plain,
    /// Not run: the reason is logged here, the turn ends with the native failure text.
    Refused,
    /// noevia-rs#953: not run, nothing sent: the row's address failed the address rules. The turn
    /// ends with this text for the client.
    AddressRefused(&'static str),
    /// A provider row's turn, cut and bound (boxed: clippy large_enum_variant).
    Provider(Box<ProviderTurn>),
}

/// A provider row's turn as [`setup`] cut it: run it with [`ProviderTurn::run`] on a front host
/// built with [`ProviderTurn::client`].
pub struct ProviderTurn {
    cut: Cut,
    rows: FrontRows<AppAccounts>,
    client: reqwest::Client,
    default_id: String,
    /// #844 PR-B: an external row's or a cloud route's egress gate.
    egress: Option<chat_turn::egress::Egress>,
}

impl ProviderTurn {
    /// noevia-rs#937: whether the turn runs with an egress gate (an external row or a cloud route). Its tool calls
    /// then all go through core's execute bridge (chat_native.rs `run_tool`), never a tool this front runs itself.
    pub fn egress_gated(&self) -> bool {
        self.egress.is_some()
    }

    /// The engine client the front host of this turn must use (no proxy, no redirect followed).
    pub fn client(&self) -> reqwest::Client {
        self.client.clone()
    }

    /// Runs the rest of the turn on `host` wrapped in the provider host. `Err`: the provider host
    /// does not take this cut (never for what [`plan`] cuts; the caller refuses the turn all the same).
    pub async fn run<H: Host>(
        self,
        host: &H,
        process: &Process,
        helpers: &Helpers<'_>,
        p: &Prepared,
    ) -> Result<Ended, Unsupported> {
        let ProviderTurn {
            cut,
            rows,
            default_id,
            egress,
            ..
        } = self;
        let wrapped = chat_upstream::host::ProviderHost::new(
            host,
            &rows,
            cut.target,
            cut.binding,
            &default_id,
        )?;
        Ok(chat_turn::native::run_gated(&wrapped, process, helpers, p, egress.as_ref()).await)
    }
}

/// The plan for `user`'s handed-off frame `p` as of now (the account store and the provider files
/// read on a blocking thread). With `offered` false (the switch off), or on the default row, nothing
/// is read and the frame runs as before.
pub async fn setup(
    app: &Arc<App>,
    offered: bool,
    egress_offered: bool,
    data_dir: &Path,
    identity: &server_auth::Identity,
    p: &Prepared,
) -> Setup {
    let user = identity.user.id.as_str();
    if !offered {
        // A frame with egress facts never runs ungated: chat-turn `run_gated` refuses it (fail closed).
        return Setup::Plain;
    }
    let default_id = crate::provider_test_routes::default_provider_id();
    if p.provider.id == default_id {
        return Setup::Plain;
    }
    let ai_providers = app.config.ai_providers;
    let (app2, dir, who, id, def) = (
        Arc::clone(app),
        data_dir.to_path_buf(),
        user.to_string(),
        p.provider.id.clone(),
        default_id.clone(),
    );
    let read_cloud = egress_offered && p.egress.is_some();
    let read = tokio::task::spawn_blocking(move || {
        let accounts = AppAccounts(app2);
        let (account, row) = read_facts(&accounts, &dir, &who, &id, &def, ai_providers);
        let keys = row.is_some().then(|| load_keys(&dir)).flatten();
        // #844 PR-B, R2: the account's routing cloud provider, for every frame with egress facts.
        let cloud_provider = if read_cloud {
            once_more_if_busy(|| routing_cloud_provider(&dir, &who), BUSY_PAUSE)
        } else {
            Ok(None)
        };
        (account, row, keys, cloud_provider)
    })
    .await;
    let Ok((account, row, keys, cloud_provider)) = read else {
        eprintln!("chat native: provider turn not run: its facts could not be read");
        return Setup::Refused;
    };
    // #922 F3: an unreadable routing setting is not "unset": R2 could not be checked, so the egress frame is refused.
    let Ok(cloud_provider) = cloud_provider else {
        eprintln!("chat native: provider turn not run: {CLOUD_UNREAD}");
        return Setup::Refused;
    };
    let origins = member_origins();
    #[allow(clippy::cast_precision_loss)]
    let now_ms = crate::identity::now_ms() as f64;
    let facts = Facts {
        offered: true,
        default_id: &default_id,
        user: account.as_ref(),
        row: row.as_ref(),
        member_origins: &origins,
        now_ms,
        egress_offered,
        cloud_provider: cloud_provider.as_deref(),
    };
    let (cut, gate) = match plan(p, &facts) {
        Plan::Plain => return Setup::Plain,
        Plan::Refuse(why) => {
            eprintln!("chat native: provider turn not run: {why}");
            return Setup::Refused;
        }
        Plan::Provider(cut) => (cut, None),
        Plan::Egress { cut, external } => {
            let Some(row) = row.as_ref() else {
                return Setup::Refused;
            };
            let catalogue = crate::chat_prepare_native::egress_catalogue(app).await;
            let storage = storage_projection(app, identity).await;
            let gate = catalogue
                .as_deref()
                .and_then(|c| egress_gate(p, row, external, c, storage));
            let Some(gate) = gate else {
                eprintln!("chat native: provider turn not run: {NO_CATALOGUE}");
                return Setup::Refused;
            };
            (cut, Some(gate))
        }
    };
    // noevia-rs#953: the turn's every request goes to the checked, pinned addresses of the bound
    // address, or the turn is refused (never an unchecked client).
    let admin = account.as_ref().is_some_and(|u| u.admin);
    let client = match row_client(Some(data_dir), &cut.target.url, admin).await {
        Ok(c) => c,
        Err(text) => {
            eprintln!(
                "chat native: provider turn not run: the row's address was refused ({})",
                chat_upstream::target::printable_url(&cut.target.url)
            );
            return Setup::AddressRefused(text);
        }
    };
    let rows = FrontRows::new(
        AppAccounts(Arc::clone(app)),
        data_dir.to_path_buf(),
        user.to_string(),
        default_id.clone(),
        keys,
        ai_providers,
    );
    Setup::Provider(Box::new(ProviderTurn {
        cut: *cut,
        rows,
        client,
        default_id,
        egress: gate,
    }))
}

/// #844 PR-B: the account's routing cloud provider (`routingModes.cloud.providerId` as the routing-mode store
/// normalizes it); `Ok(None)` when unset, `Err` when the setting cannot be read (#922 F3: never read as unset).
fn routing_cloud_provider(
    data_dir: &Path,
    user: &str,
) -> Result<Option<String>, server_routing_mode::storage::Fault> {
    let root = server_routing_mode::storage::Root::open(data_dir)?;
    let setting = root.read(user, &std::sync::atomic::AtomicBool::new(false))?;
    Ok(Some(setting.provider).filter(|p| !p.is_empty()))
}

/// noevia-rs#937 (review finding 3): how long [`setup`] waits before it reads the routing setting a second time,
/// after the first read found it locked for writing.
const BUSY_PAUSE: std::time::Duration = std::time::Duration::from_millis(50);

/// noevia-rs#937 (review finding 3): `read`, and once more after `pause` when it answered
/// [`Fault::Busy`](server_routing_mode::storage::Fault::Busy) (the setting was being written). A second busy
/// answer, or any other fault, is returned as it is: the turn is still refused (#922 F3, fail closed). Runs on a
/// blocking thread ([`setup`]).
fn once_more_if_busy<T>(
    mut read: impl FnMut() -> Result<T, server_routing_mode::storage::Fault>,
    pause: std::time::Duration,
) -> Result<T, server_routing_mode::storage::Fault> {
    match read() {
        Err(server_routing_mode::storage::Fault::Busy) => {
            std::thread::sleep(pause);
            read()
        }
        other => other,
    }
}

/// #844 PR-B: the account's storage projection for the egress gate, read on a blocking thread without its
/// credential; `None` when the account store or the row cannot be read (storage is then closed to the turn, E2).
async fn storage_projection(
    app: &Arc<App>,
    identity: &server_auth::Identity,
) -> Option<chat_egress::Storage> {
    let (app, identity) = (Arc::clone(app), identity.clone());
    tokio::task::spawn_blocking(move || {
        let store = app.identity.store_blocking().ok()?;
        server_storage_reads::owner_secret::egress_projection(&store, &identity)
            .ok()
            .map(|s| egress_storage(&s))
    })
    .await
    .ok()
    .flatten()
}

/// The account store as the re-check reads it.
pub trait Accounts: Send + Sync {
    /// The account `id` if it is active (not removed, not disabled), with whether it is an
    /// administrator; `None` also when the store cannot be read (fail closed).
    fn active(&self, id: &str) -> Option<User>;
}

/// The front's account store: core's `asUser` (a `users` row that is not disabled) and its role.
pub struct AppAccounts(pub Arc<App>);

impl Accounts for AppAccounts {
    fn active(&self, id: &str) -> Option<User> {
        let writer = self.0.writes.writer().ok()?;
        let role = writer
            .read(|r| {
                r.row(
                    "SELECT role FROM users WHERE id=?1 AND (disabled_at IS NULL OR disabled_at=0)",
                    [id],
                    |row| row.get::<_, String>(0),
                )
            })
            .ok()??;
        Some(User {
            id: Some(id.to_string()),
            admin: role == "admin",
        })
    }
}

/// The row with `id` as `user` sees it now (provider_test_routes.rs `find_row`: the shared file,
/// then the account's own rows; the env-derived default row never), without opening any key.
pub fn row_of(
    data_dir: &Path,
    user: &str,
    id: &str,
    default_id: &str,
    ai_providers: bool,
) -> Option<JValue> {
    if id == default_id {
        return None;
    }
    crate::provider_test_routes::find_row(data_dir, user, id, None)
        .filter(|r| server_reasoning_settings::read::is_provider_enabled(&r.raw, ai_providers))
        .map(|r| r.raw)
}

/// [`chat_upstream::host::Rows`] over the front's provider store and account store, for one
/// turn's account.
pub struct FrontRows<A> {
    accounts: A,
    data_dir: PathBuf,
    user: String,
    default_id: String,
    keys: Option<SecretKeys>,
    ai_providers: bool,
}

impl<A: Accounts> FrontRows<A> {
    /// `keys`: the secrets keys as loaded at the cut (`None`: no key file; every row's key then
    /// reads as none).
    pub fn new(
        accounts: A,
        data_dir: PathBuf,
        user: String,
        default_id: String,
        keys: Option<SecretKeys>,
        ai_providers: bool,
    ) -> Self {
        FrontRows {
            accounts,
            data_dir,
            user,
            default_id,
            keys,
            ai_providers,
        }
    }
}

impl<A: Accounts> chat_upstream::host::Rows for FrontRows<A> {
    fn now(&self, binding: &chat_upstream::binding::Binding) -> chat_upstream::host::RowsNow {
        let user = self.accounts.active(&self.user);
        // The row only for an active account (an inactive one fails the re-check on the user anyway).
        let row = user.as_ref().and_then(|_| {
            row_of(
                &self.data_dir,
                &self.user,
                &binding.provider_id,
                &self.default_id,
                self.ai_providers,
            )
        });
        cut::rows_now(
            user.as_ref(),
            user.is_some(),
            row.as_ref(),
            &self.default_id,
            &member_origins(),
            binding,
        )
    }

    /// The chat turn's only read of a provider key (noevia#2996): [`crate::provider_key::chat_row_key`],
    /// handed on in its `Zeroizing` (no plain copy, review R5).
    fn key(&self, provider_id: &str) -> Option<zeroize::Zeroizing<String>> {
        if provider_id == self.default_id {
            return None;
        }
        crate::provider_key::chat_row_key(
            &self.data_dir,
            self.keys.as_ref(),
            &self.user,
            provider_id,
            self.ai_providers,
        )
    }
}

/// The secrets keys as provider_test_routes.rs loads them (`SECRETS_KEY_PREVIOUS` for the previous key).
pub fn load_keys(data_dir: &Path) -> Option<SecretKeys> {
    let previous = std::env::var("SECRETS_KEY_PREVIOUS")
        .ok()
        .map(zeroize::Zeroizing::new);
    server_auth::secrets::load_existing(data_dir, previous.as_deref().map(String::as_str)).ok()
}

/// The facts of [`plan`] for `user`'s turn on `provider_id`, read now (blocking: the account store
/// and the provider files).
pub fn read_facts<A: Accounts>(
    accounts: &A,
    data_dir: &Path,
    user: &str,
    provider_id: &str,
    default_id: &str,
    ai_providers: bool,
) -> (Option<User>, Option<JValue>) {
    let account = accounts.active(user);
    let row = account
        .as_ref()
        .and_then(|_| row_of(data_dir, user, provider_id, default_id, ai_providers));
    (account, row)
}

/// noevia-rs#953: the engine client of a provider-row turn bound to `url`: provider_probe.rs
/// [`check_row_address`](crate::provider_probe::check_row_address) (one lookup, every address
/// allowed for a stored row's own) then its
/// [`pinned_client`](crate::provider_probe::pinned_client). `Err` is the client's error text; nothing
/// was sent. `data_dir` keys the tests' resolver seam. noevia-rs#969: the text is told as
/// [`Refusal::told`](crate::provider_probe::Refusal::told) gives it for `admin` (a member is told one text for an
/// address not allowed and a name that resolves to nothing).
pub async fn row_client(
    data_dir: Option<&Path>,
    url: &str,
    admin: bool,
) -> Result<reqwest::Client, &'static str> {
    use crate::provider_probe::{check_row_address, pinned_client, Refusal};
    let deadline = tokio::time::Instant::now() + ADDRESS_DEADLINE;
    let refused = match check_row_address(data_dir, url, deadline).await {
        Ok(target) => match pinned_client(&target) {
            Some(client) => return Ok(client),
            None => Refusal::NotAllowed,
        },
        Err(r) => r,
    };
    Err(match refused.told(admin) {
        Refusal::NotAllowed => ADDRESS_NOT_ALLOWED_TEXT,
        Refusal::Unresolved => ADDRESS_UNRESOLVED_TEXT,
        Refusal::Unreachable => ADDRESS_UNREACHABLE_TEXT,
        Refusal::Invalid => ADDRESS_INVALID_TEXT,
    })
}

/// The default row's client (a deployment key's turn on the front's own engine, not a provider
/// row's address): no proxy from the environment (as Node's fetch)
/// and no redirect followed (a 3xx comes back as the answer, which [`ProviderHost`] refuses as
/// Node's fetch does). `None` when it cannot be built: the turn is refused, never sent with a
/// client that follows redirects.
///
/// [`ProviderHost`]: chat_upstream::host::ProviderHost
pub fn provider_client() -> Option<reqwest::Client> {
    static CLIENT: std::sync::OnceLock<Option<reqwest::Client>> = std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .ok()
        })
        .clone()
}

#[cfg(test)]
#[path = "chat_provider_tests.rs"]
mod tests;
