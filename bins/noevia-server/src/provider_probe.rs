//! The address rules for every connection to a provider row's address (noevia-rs#934, #953).
//!
//! Callers:
//! - the model-list probe, `GET <base>/v1/models` ([`probe_models`]: [`check_target`] then
//!   [`fetch_models`]), for `POST /api/providers/test`, `POST /api/providers/discover`, the provider
//!   status poller and `GET /api/providers/{id}/models`;
//! - a native chat turn on a provider row (chat_provider.rs `setup`, noevia-rs#953): the row's bound
//!   address is checked with [`check_row_address`] ([`Scope::StoredRow`]) once per turn, and the
//!   turn's every request goes through the [`pinned_client`] of that check. A refused address ends the
//!   turn before anything is sent; there is no unchecked fallback.
//!
//! Provider-related traffic that is not to a row's address does not come through here: the default
//! row (the deployment's own engine, `INFERENCE_BASE_URL`), the auto-router classifier and the
//! decision service on that default engine, the embedding and model-loader settings, and the
//! registered machines' agents. Those addresses come from the operator's environment or the machine
//! registry, not from a provider row.
//!
//! Which addresses may be probed ([`allowed`]):
//!
//! | address class                                     | typed address | registered machine | a stored row's own address |
//! |---------------------------------------------------|---------------|--------------------|----------------------------|
//! | loopback, RFC1918                                 | yes           | yes                | yes                        |
//! | carrier-grade NAT 100.64/10, IPv6 ULA fc00::/7    | if registered | yes                | yes                        |
//! | any other (public) address                        | no            | no                 | yes                        |
//! | link-local (169.254/16, fe80::/10, cloud metadata), unspecified, multicast, broadcast, reserved | no | no | no |
//!
//! An IPv4-mapped IPv6 address (::ffff:a.b.c.d) is judged as its IPv4 address. An address that only
//! carries an IPv4 one through a translator or tunnel (NAT64 64:ff9b::/96, 6to4 2002::/16, Teredo
//! 2001::/32, whose client address is stored inverted) is judged by that embedded address too: a
//! public embedded address is public, and any other (loopback, private, carrier-grade NAT,
//! link-local, metadata, reserved) is refused for every scope, since the translated route never
//! reaches the local network the plain address would name (noevia-rs#953).
//!
//! DNS rebinding: a host name is resolved once ([`check_target`]), every address it resolved to
//! must be allowed (one refused address refuses the target), and the connection is then made with a
//! client whose only resolver is [`Pinned`]: it answers that one name with exactly the checked
//! addresses, checking each again as the connection is made, and refuses every other name. No
//! second lookup happens, so a name cannot answer a checked address first and another one later.
//!
//! Kept from core's `fetchJson(url, { redirect: 'error' }, 8000)`: no redirect is followed (a 3xx is
//! `fetch failed`), no environment proxy, one deadline for the whole exchange (lookup included), an
//! 8 MiB reply cap, `GET` of a path ending `/v1/models` with no query or fragment only.

use crate::App;
use js_json::JValue;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

/// `POST /api/providers/test`, the status poller and the model list: core's 8 s.
pub(crate) const DEADLINE: Duration = Duration::from_secs(8);
/// core http.cjs `DEFAULT_MAX_RESPONSE_BYTES`.
const REPLY_CAP: usize = 8 * 1024 * 1024;
/// undici's messages, which Node passes on as `e.message`.
const FETCH_FAILED: &str = "fetch failed";
const ABORTED: &str = "This operation was aborted";
const TERMINATED: &str = "terminated";
/// undici's own User-Agent.
const NODE_AGENT: &str = "node";
/// The IPv6 instance-metadata address some clouds serve (inside the ULA range).
const METADATA_V6: Ipv6Addr = Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254);

/// What the caller vouches for about the address it probes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    /// An address someone typed (a test of a provider not yet saved, or of another address).
    Typed,
    /// One of the registered machines' addresses (discovery scans those only).
    RegisteredMachine,
    /// A stored provider row's own address, probed as stored (status, model list, a test of a
    /// row the caller may edit, at that row's origin).
    StoredRow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    Denied,
    Private,
    Internal,
    Public,
}

fn class_v4(v4: Ipv4Addr) -> Class {
    let [a, b, ..] = v4.octets();
    if a == 0 || a >= 240 || v4.is_link_local() || v4.is_multicast() || v4.is_broadcast() {
        return Class::Denied;
    }
    if v4.is_loopback() || v4.is_private() {
        return Class::Private;
    }
    if a == 100 && (b & 0xc0) == 64 {
        return Class::Internal;
    }
    Class::Public
}

/// An address that only carries an IPv4 one (NAT64, 6to4, Teredo), judged by that address: public
/// stays public, anything else is refused (noevia-rs#953).
fn embedded(v4: Ipv4Addr) -> Class {
    match class_v4(v4) {
        Class::Public => Class::Public,
        _ => Class::Denied,
    }
}

fn class_of(ip: IpAddr) -> Class {
    let v6 = match ip {
        IpAddr::V4(v4) => return class_v4(v4),
        IpAddr::V6(v6) => v6,
    };
    if let Some(v4) = v6.to_ipv4_mapped() {
        return class_v4(v4);
    }
    let [s0, s1, s2, s3, s4, s5, s6, s7] = v6.segments();
    if v6.is_loopback() {
        return Class::Private;
    }
    let [l0, l1] = s6.to_be_bytes();
    let [l2, l3] = s7.to_be_bytes();
    if v6 == METADATA_V6
        || v6.is_unspecified()
        || v6.is_multicast()
        // fe80::/10 link-local, fec0::/10 the old site-local.
        || (s0 & 0xffc0) == 0xfe80
        || (s0 & 0xffc0) == 0xfec0
        // ::/96 the old IPv4-compatible form (:: and ::1 are handled above).
        || [s0, s1, s2, s3, s4, s5] == [0; 6]
    {
        return Class::Denied;
    }
    if s0 == 0x0064 && s1 == 0xff9b && [s2, s3, s4, s5] == [0; 4] {
        return embedded(Ipv4Addr::new(l0, l1, l2, l3));
    }
    if s0 == 0x2002 {
        let [h0, h1] = s1.to_be_bytes();
        let [h2, h3] = s2.to_be_bytes();
        return embedded(Ipv4Addr::new(h0, h1, h2, h3));
    }
    // Teredo 2001:0::/32: the server's IPv4 in the second 32 bits, the client's (the one the traffic
    // reaches) in the last 32 bits, inverted. Either one not public refuses the address.
    if s0 == 0x2001 && s1 == 0 {
        let [h0, h1] = s2.to_be_bytes();
        let [h2, h3] = s3.to_be_bytes();
        let server = embedded(Ipv4Addr::new(h0, h1, h2, h3));
        let client = embedded(Ipv4Addr::new(!l0, !l1, !l2, !l3));
        return if server == Class::Public && client == Class::Public {
            Class::Public
        } else {
            Class::Denied
        };
    }
    if (s0 & 0xfe00) == 0xfc00 {
        return Class::Internal;
    }
    Class::Public
}

/// The policy table above: whether `ip` may be probed for `scope`. `registered` says whether the
/// address is one of a registered machine's (it only matters for a typed internal address).
pub(crate) fn allowed(ip: IpAddr, scope: Scope, registered: bool) -> bool {
    match class_of(ip) {
        Class::Denied => false,
        Class::Private => true,
        Class::Internal => scope != Scope::Typed || registered,
        Class::Public => scope == Scope::StoredRow,
    }
}

/// Why a target was not probed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// Not an `http(s)://` address without credentials ending in `/v1/models`.
    Invalid,
    /// The address (or one its name resolved to) is not allowed for this scope.
    NotAllowed,
    /// The name resolved to nothing within the deadline: core's `fetch failed`.
    Unresolved,
    /// noevia-rs#969 (rs#961 review): `NotAllowed` or `Unresolved` as a member is told it ([`Refusal::told`]);
    /// never returned by a check.
    Unreachable,
}

impl Refusal {
    /// noevia-rs#969 (rs#961 review): the refusal as the caller is told it. An admin keeps the detail; a member
    /// gets one [`Refusal::Unreachable`] for a name that resolves to nothing and for an address not allowed, so the
    /// text never says whether an approved origin's name resolves, or to what class of address.
    pub(crate) fn told(self, admin: bool) -> Refusal {
        match self {
            Refusal::NotAllowed | Refusal::Unresolved if !admin => Refusal::Unreachable,
            r => r,
        }
    }
}

/// A checked target: the request URL and the addresses the connection may use.
#[derive(Clone, Debug)]
pub(crate) struct Target {
    url: url::Url,
    /// The host name to pin, `None` for an IP literal.
    name: Option<String>,
    /// The checked addresses with whether each is a registered machine's.
    addrs: Vec<(IpAddr, bool)>,
    scope: Scope,
}

impl Target {
    /// The same target on another port (discovery tries each driver's default port).
    pub(crate) fn on_port(&self, port: u16) -> Target {
        let mut out = self.clone();
        let _ = out.url.set_port(Some(port));
        out
    }
}

/// `<base minus a trailing /v1>/v1/models`, parsed; `None` unless it is a plain `http(s)` URL
/// without credentials whose path ends `/v1/models` (no query, no fragment).
pub(crate) fn models_url(base: &str) -> Option<url::Url> {
    let base = base.trim_end_matches('/');
    let raw = format!("{}/v1/models", base.strip_suffix("/v1").unwrap_or(base));
    let u = url::Url::parse(&raw).ok()?;
    let plain = matches!(u.scheme(), "http" | "https")
        && u.username().is_empty()
        && u.password().is_none()
        && u.query().is_none()
        && u.fragment().is_none()
        && u.path().ends_with("/v1/models");
    plain.then_some(u)
}

/// Debug builds only (the tests): a host name's answers from the resolver seam
/// (`provider_routes::hooks::DISCOVER_RESOLVER`, keyed by data directory). A name listed more than
/// once answers its entries in order, one per lookup, the last one from then on (a rebinding name).
#[cfg(debug_assertions)]
fn seam(data_dir: &Path, name: &str) -> Option<Vec<IpAddr>> {
    let mut guard = crate::provider_routes::hooks::DISCOVER_RESOLVER
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let entries = &mut guard.iter_mut().find(|(d, _)| d == data_dir)?.1;
    let matching: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter(|(_, (h, _))| h.eq_ignore_ascii_case(name))
        .map(|(i, _)| i)
        .collect();
    let first = *matching.first()?;
    if matching.len() > 1 {
        return Some(entries.remove(first).1);
    }
    entries.get(first).map(|(_, ips)| ips.clone())
}

async fn lookup(data_dir: Option<&Path>, name: &str) -> Vec<IpAddr> {
    #[cfg(debug_assertions)]
    if let Some(dir) = data_dir {
        let delay = crate::provider_routes::hooks::DISCOVER_RESOLVER_DELAY
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .find(|(d, _)| d == dir)
            .map(|(_, dur)| *dur);
        if let Some(dur) = delay {
            tokio::time::sleep(dur).await;
        }
        if let Some(ips) = seam(dir, name) {
            return ips;
        }
    }
    let _ = data_dir;
    match tokio::net::lookup_host((name, 0u16)).await {
        Ok(addrs) => addrs.map(|a| a.ip()).collect(),
        Err(_) => Vec::new(),
    }
}

async fn resolve(
    data_dir: Option<&Path>,
    host: &url::Host<&str>,
    deadline: Instant,
) -> Vec<IpAddr> {
    match host {
        url::Host::Ipv4(v4) => vec![IpAddr::V4(*v4)],
        url::Host::Ipv6(v6) => vec![IpAddr::V6(*v6)],
        url::Host::Domain(name) => tokio::time::timeout_at(deadline, lookup(data_dir, name))
            .await
            .unwrap_or_default(),
    }
}

/// The registered machines as `(id, address)`: the machine registry (`inference:machines`), and
/// the engine's own address when the registry does not list it. Discovery scans exactly these, and
/// a typed carrier-grade NAT or ULA address is allowed only when it is one of them.
pub(crate) fn registered_machines(app: &App) -> Vec<(String, String)> {
    let state = crate::provider_routes::read_machines_state(app);
    let mut out: Vec<(String, String)> = state
        .get("machines")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|m| {
            Some((
                m["id"].as_str()?.to_owned(),
                m["address"].as_str()?.to_owned(),
            ))
        })
        .collect();
    let host_id = crate::inference_machines::HostIdentity::from_env(
        &|k| std::env::var(k).ok(),
        None,
        std::collections::HashMap::new(),
    );
    if host_id.merged_added_machine_id(&state).is_none() {
        if let (Some(engine), _) = host_id.resolved_engine_target() {
            out.push(("engine".to_owned(), engine));
        }
    }
    out
}

fn registered_hosts(app: &App) -> Vec<url::Host<String>> {
    registered_machines(app)
        .iter()
        .filter_map(|(_, a)| url::Url::parse(a).ok())
        .filter_map(|u| u.host().map(|h| h.to_owned()))
        .collect()
}

/// Whether `ip` (reached as `name`, when a name) is one of the registered machines' addresses.
async fn is_registered(app: &Arc<App>, name: Option<&str>, ip: IpAddr, deadline: Instant) -> bool {
    let reg = Arc::clone(app);
    let Ok(hosts) = tokio::task::spawn_blocking(move || registered_hosts(&reg)).await else {
        return false;
    };
    let ip = canonical(ip);
    for host in hosts {
        match &host {
            url::Host::Domain(d) => {
                if name.is_some_and(|n| n.eq_ignore_ascii_case(d)) {
                    return true;
                }
                let ips = resolve(
                    app.config.data_dir.as_deref(),
                    &url::Host::Domain(d.as_str()),
                    deadline,
                )
                .await;
                if ips.into_iter().any(|r| canonical(r) == ip) {
                    return true;
                }
            }
            url::Host::Ipv4(v4) if canonical(IpAddr::V4(*v4)) == ip => return true,
            url::Host::Ipv6(v6) if canonical(IpAddr::V6(*v6)) == ip => return true,
            _ => {}
        }
    }
    false
}

fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    }
}

/// Resolve and check `url`'s host for `scope` before anything is sent: every address must be
/// allowed. The returned target connects to exactly these addresses.
pub(crate) async fn check_target(
    app: &Arc<App>,
    url: url::Url,
    scope: Scope,
    deadline: Instant,
) -> Result<Target, Refusal> {
    check_with(
        app.config.data_dir.as_deref(),
        Some(app),
        url,
        scope,
        deadline,
    )
    .await
}

/// noevia-rs#953: a stored provider row's own address for a chat turn (or any other traffic to
/// it besides the model probe), checked as [`check_target`] checks it for [`Scope::StoredRow`]:
/// resolved once, every address allowed or the whole address refused. Only an `http(s)` URL is
/// taken. `data_dir` keys the tests' resolver seam (debug builds only).
pub(crate) async fn check_row_address(
    data_dir: Option<&Path>,
    raw: &str,
    deadline: Instant,
) -> Result<Target, Refusal> {
    let url = url::Url::parse(raw).map_err(|_| Refusal::Invalid)?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(Refusal::Invalid);
    }
    check_with(data_dir, None, url, Scope::StoredRow, deadline).await
}

/// [`check_target`]'s work. `app` is only read for a typed internal address (whether it is a
/// registered machine's); without one such an address counts as not registered.
async fn check_with(
    data_dir: Option<&Path>,
    app: Option<&Arc<App>>,
    url: url::Url,
    scope: Scope,
    deadline: Instant,
) -> Result<Target, Refusal> {
    let host = url.host().ok_or(Refusal::Invalid)?;
    let name = match &host {
        url::Host::Domain(d) => Some((*d).to_owned()),
        _ => None,
    };
    let ips = resolve(data_dir, &host, deadline).await;
    if ips.is_empty() {
        return Err(Refusal::Unresolved);
    }
    let mut addrs = Vec::with_capacity(ips.len());
    for ip in ips {
        let registered = match app {
            Some(app) if scope == Scope::Typed && class_of(ip) == Class::Internal => {
                is_registered(app, name.as_deref(), ip, deadline).await
            }
            _ => false,
        };
        if !allowed(ip, scope, registered) {
            return Err(Refusal::NotAllowed);
        }
        addrs.push((ip, registered));
    }
    Ok(Target {
        url,
        name,
        addrs,
        scope,
    })
}

/// The connection-time resolver: the pinned name answers its checked addresses (each checked
/// again here, the last step before the connection), every other name nothing.
struct Pinned {
    name: Option<String>,
    addrs: Vec<(IpAddr, bool)>,
    scope: Scope,
}

impl reqwest::dns::Resolve for Pinned {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let ours = self
            .name
            .as_deref()
            .is_some_and(|n| n.eq_ignore_ascii_case(name.as_str()));
        let addrs: Vec<SocketAddr> = if ours {
            self.addrs
                .iter()
                .filter(|(ip, registered)| allowed(*ip, self.scope, *registered))
                // Port 0: the connector puts the URL's port in.
                .map(|(ip, _)| SocketAddr::new(*ip, 0))
                .collect()
        } else {
            Vec::new()
        };
        Box::pin(async move {
            if addrs.is_empty() {
                return Err::<reqwest::dns::Addrs, _>(FETCH_FAILED.into());
            }
            let out: reqwest::dns::Addrs = Box::new(addrs.into_iter());
            Ok(out)
        })
    }
}

/// A client that connects only to `target`'s checked addresses: its one resolver is [`Pinned`]
/// (no second lookup, every other name refused), no proxy from the environment, no redirect.
fn pinned_builder(target: &Target) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .dns_resolver(Arc::new(Pinned {
            name: target.name.clone(),
            addrs: target.addrs.clone(),
            scope: target.scope,
        }))
}

/// noevia-rs#953: the client for traffic to a checked target other than the model probe (a
/// provider row's chat turn). It reaches the target's host name only at the checked addresses; an
/// IP-literal target was checked as it is and is never looked up. Its requests must go to the
/// target's own host (the turn's bound address). `None` when it cannot be built: the caller then
/// sends nothing.
pub(crate) fn pinned_client(target: &Target) -> Option<reqwest::Client> {
    // An IP literal is never looked up, so it is checked again here as fetch_models does.
    if target.name.is_none()
        && !target
            .addrs
            .iter()
            .all(|(ip, r)| allowed(*ip, target.scope, *r))
    {
        return None;
    }
    pinned_builder(target).build().ok()
}

/// What the probe got: Node's `{ ok, status, body }` or the thrown message.
pub(crate) enum Probe {
    Reply { ok: bool, status: u16, body: JValue },
    Thrown(&'static str),
}

/// `GET` the checked target with the key as a bearer, by the rules in the module docs.
pub(crate) async fn fetch_models(target: &Target, key: &str, deadline: Instant) -> Probe {
    // An IP literal is never looked up; it was checked as it is.
    if target.name.is_none()
        && !target
            .addrs
            .iter()
            .all(|(ip, r)| allowed(*ip, target.scope, *r))
    {
        return Probe::Thrown(FETCH_FAILED);
    }
    let client = match pinned_builder(target).user_agent(NODE_AGENT).build() {
        Ok(c) => c,
        Err(_) => return Probe::Thrown(FETCH_FAILED),
    };
    let mut request = client
        .get(target.url.clone())
        .header("Content-Type", "application/json");
    if !key.is_empty() {
        request = crate::bearer::with_bearer(request, key);
    }
    let mut response = match tokio::time::timeout_at(deadline, request.send()).await {
        Err(_) => return Probe::Thrown(ABORTED),
        Ok(Err(e)) if e.is_timeout() => return Probe::Thrown(ABORTED),
        Ok(Err(_)) => return Probe::Thrown(FETCH_FAILED),
        Ok(Ok(r)) => r,
    };
    let status = response.status().as_u16();
    if matches!(status, 301 | 302 | 303 | 307 | 308) {
        return Probe::Thrown(FETCH_FAILED);
    }
    let read = async {
        let mut body = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    if body.len() + chunk.len() > REPLY_CAP {
                        return Err(None);
                    }
                    body.extend_from_slice(&chunk);
                }
                Ok(None) => return Ok(body),
                Err(_) => return Err(Some(TERMINATED)),
            }
        }
    };
    match tokio::time::timeout_at(deadline, read).await {
        Err(_) => Probe::Thrown(ABORTED),
        Ok(Err(Some(message))) => Probe::Thrown(message),
        // `{ ok: false, status, error: 'response too large' }`.
        Ok(Err(None)) => Probe::Reply {
            ok: false,
            status,
            body: JValue::Undefined,
        },
        Ok(Ok(bytes)) => {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let body = js_json::parse(&text).unwrap_or(JValue::Str(text));
            Probe::Reply {
                ok: (200..300).contains(&status),
                status,
                body,
            }
        }
    }
}

/// [`check_target`] then [`fetch_models`] for a provider address, within `timeout` overall.
pub(crate) async fn probe_models(
    app: &Arc<App>,
    base: &str,
    key: &str,
    scope: Scope,
    timeout: Duration,
) -> Result<Probe, Refusal> {
    let deadline = Instant::now() + timeout;
    let url = models_url(base).ok_or(Refusal::Invalid)?;
    let target = check_target(app, url, scope, deadline).await?;
    Ok(fetch_models(&target, key, deadline).await)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn private_and_loopback_are_allowed_for_every_scope() {
        for scope in [Scope::Typed, Scope::RegisteredMachine, Scope::StoredRow] {
            for a in [
                "127.0.0.1",
                "10.1.2.3",
                "172.16.0.1",
                "172.31.255.254",
                "192.168.1.20",
                "::1",
                "::ffff:10.0.0.1",
            ] {
                assert!(allowed(ip(a), scope, false), "{a} {scope:?}");
            }
        }
    }

    #[test]
    fn link_local_metadata_and_reserved_are_refused_for_every_scope() {
        for scope in [Scope::Typed, Scope::RegisteredMachine, Scope::StoredRow] {
            for a in [
                "169.254.169.254",
                "169.254.1.1",
                "::ffff:169.254.169.254",
                "fe80::1",
                "fec0::1",
                "fd00:ec2::254",
                "0.0.0.0",
                "0.1.2.3",
                "::",
                "255.255.255.255",
                "224.0.0.1",
                "240.0.0.1",
                "ff02::1",
                "::a9fe:a9fe",
                "64:ff9b::a9fe:a9fe",
                "2002:a9fe:a9fe::1",
            ] {
                assert!(!allowed(ip(a), scope, true), "{a} {scope:?}");
            }
        }
    }

    #[test]
    fn a_public_address_is_allowed_only_as_a_stored_rows_own() {
        for a in [
            "8.8.8.8",
            "93.184.216.34",
            "172.32.0.1",
            "2001:db8::1",
            "::ffff:8.8.8.8",
            "64:ff9b::808:808",
            "2002:808:808::1",
        ] {
            assert!(!allowed(ip(a), Scope::Typed, false), "{a}");
            assert!(!allowed(ip(a), Scope::Typed, true), "{a}");
            assert!(!allowed(ip(a), Scope::RegisteredMachine, true), "{a}");
            assert!(allowed(ip(a), Scope::StoredRow, false), "{a}");
        }
        // NAT64 or 6to4 of a private address is never private (#953: it is refused outright).
        assert!(!allowed(ip("64:ff9b::a00:1"), Scope::Typed, false));
    }

    /// noevia-rs#953 (low): the IPv6 forms that carry an IPv4 address are judged by that address,
    /// never as public by default.
    #[test]
    fn ipv4_embedded_ipv6_forms_are_judged_by_their_ipv4_address() {
        let teredo = |server: [u8; 4], client: [u8; 4]| {
            let [s0, s1, s2, s3] = server;
            let [c0, c1, c2, c3] = client;
            IpAddr::V6(Ipv6Addr::new(
                0x2001,
                0,
                u16::from_be_bytes([s0, s1]),
                u16::from_be_bytes([s2, s3]),
                0,
                0xffff,
                u16::from_be_bytes([!c0, !c1]),
                u16::from_be_bytes([!c2, !c3]),
            ))
        };
        // The embedded address is metadata, link-local, loopback, private or carrier-grade NAT:
        // refused for every scope, the stored row's own included.
        let refused = [
            ip("::ffff:169.254.169.254"),
            ip("64:ff9b::a9fe:a9fe"),
            ip("64:ff9b::7f00:1"),
            ip("64:ff9b::c0a8:101"),
            ip("64:ff9b::6440:1"),
            ip("2002:a9fe:a9fe::1"),
            ip("2002:7f00:1::1"),
            ip("2002:a00:1::1"),
            teredo([8, 8, 8, 8], [169, 254, 169, 254]),
            teredo([8, 8, 8, 8], [127, 0, 0, 1]),
            teredo([8, 8, 8, 8], [10, 0, 0, 1]),
            teredo([169, 254, 169, 254], [8, 8, 8, 8]),
        ];
        for a in refused {
            assert_eq!(class_of(a), Class::Denied, "{a}");
            for scope in [Scope::Typed, Scope::RegisteredMachine, Scope::StoredRow] {
                assert!(!allowed(a, scope, true), "{a} {scope:?}");
            }
        }
        // IPv4-mapped is exactly its IPv4 address.
        assert_eq!(class_of(ip("::ffff:127.0.0.1")), Class::Private);
        assert_eq!(class_of(ip("::ffff:192.168.1.1")), Class::Private);
        assert_eq!(class_of(ip("::ffff:100.64.0.1")), Class::Internal);
        // A public embedded address stays public: a stored row's own only.
        for a in [
            ip("64:ff9b::808:808"),
            ip("2002:808:808::1"),
            teredo([8, 8, 8, 8], [93, 184, 216, 34]),
        ] {
            assert_eq!(class_of(a), Class::Public, "{a}");
            assert!(allowed(a, Scope::StoredRow, false), "{a}");
            assert!(!allowed(a, Scope::Typed, true), "{a}");
        }
        // Not Teredo: the documentation prefix is plain public.
        assert_eq!(class_of(ip("2001:db8::1")), Class::Public);
    }

    #[test]
    fn cgnat_and_ula_need_a_registered_machine_when_typed() {
        for a in ["100.64.0.1", "100.127.255.254", "fd12:3456::1"] {
            assert!(!allowed(ip(a), Scope::Typed, false), "{a}");
            assert!(allowed(ip(a), Scope::Typed, true), "{a}");
            assert!(allowed(ip(a), Scope::RegisteredMachine, false), "{a}");
            assert!(allowed(ip(a), Scope::StoredRow, false), "{a}");
        }
        assert_eq!(class_of(ip("100.128.0.1")), Class::Public);
    }

    #[test]
    fn the_models_url_is_get_v1_models_on_a_plain_http_address() {
        let u = |s| models_url(s).map(|u| u.to_string());
        assert_eq!(u("http://h:1/v1").as_deref(), Some("http://h:1/v1/models"));
        assert_eq!(u("http://h:1/").as_deref(), Some("http://h:1/v1/models"));
        assert_eq!(
            u("https://h/openai/v1/").as_deref(),
            Some("https://h/openai/v1/models")
        );
        assert_eq!(u("http://h/?x=1"), None);
        assert_eq!(u("http://h/#f"), None);
        assert_eq!(u("http://u:p@h/v1"), None);
        assert_eq!(u("ftp://h/v1"), None);
        assert_eq!(u("nope"), None);
    }

    /// noevia-rs#969 (rs#961 review): a member is told one refusal for an address not allowed and a name that
    /// resolves to nothing; an admin keeps both; an invalid address is the same for both.
    #[test]
    fn a_member_is_told_one_refusal_for_both_address_failures() {
        for r in [Refusal::NotAllowed, Refusal::Unresolved] {
            assert_eq!(r.told(false), Refusal::Unreachable, "{r:?}");
            assert_eq!(r.told(true), r, "{r:?}");
        }
        assert_eq!(Refusal::Invalid.told(false), Refusal::Invalid);
        assert_eq!(Refusal::Invalid.told(true), Refusal::Invalid);
    }

    #[tokio::test]
    async fn the_pinned_resolver_answers_only_its_name_with_its_checked_addresses() {
        use reqwest::dns::Resolve;
        use std::str::FromStr;
        let pinned = Pinned {
            name: Some("box.test".into()),
            addrs: vec![(ip("127.0.0.1"), false)],
            scope: Scope::Typed,
        };
        let got: Vec<SocketAddr> = pinned
            .resolve(reqwest::dns::Name::from_str("BOX.test").unwrap())
            .await
            .unwrap()
            .collect();
        assert_eq!(got, [SocketAddr::new(ip("127.0.0.1"), 0)]);
        assert!(pinned
            .resolve(reqwest::dns::Name::from_str("other.test").unwrap())
            .await
            .is_err());
        // An address that fails the connect-time check is never handed to the connector.
        let bad = Pinned {
            name: Some("box.test".into()),
            addrs: vec![(ip("169.254.169.254"), true)],
            scope: Scope::StoredRow,
        };
        assert!(bad
            .resolve(reqwest::dns::Name::from_str("box.test").unwrap())
            .await
            .is_err());
    }
}
