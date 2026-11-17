//! The provider checks of `rust-chat-native.cjs` `refusal()` (`provider`, then `provider-key`),
//! and what a front that runs this crate's call path may lift.
//!
//! Lifting is all or nothing for a row: `provider-key` (a turn that sends a key) goes only together
//! with `provider` (a non-default or external row), never alone. Inference machines, the sign-in
//! provider and route targets stay refused in this slice: they have their own transports
//! ([`crate::target::Fetch`]) and their own checks (machine readiness, the broker, the cloud grant).
//!
//! One route target is lifted on its own, by [`ROUTED_LOCAL_CAP`]: a routing-modes turn the router
//! kept local (chat.cjs `routeTarget.route === 'local'`, no cloud row). Its provider is the default
//! row, so after the hand-off nothing in chat.cjs reads the route again (the cloud hold, the title
//! rule and the off-box checks all ask for a cloud route); its `routing` meta line is core's, written
//! before the cut. A cloud route stays refused whatever the caps say.

/// The caps token a front sends when it runs this call path (not sent by any front yet; core
/// does not know it yet, so it changes nothing).
pub const CAP: &str = "providers";

/// The caps token a front sends when it runs a turn routed local (core rust-chat-native.cjs
/// `ROUTED_LOCAL_CAP`, behind the front's `NOEVIA_RUST_CHAT_ROUTED_LOCAL`; off by default).
pub const ROUTED_LOCAL_CAP: &str = "routed-local";

/// The facts `refusal()` reads for these two checks (`preparedTurn`'s `t`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts {
    /// `t.providerId` (absent: `None`; Node's `!==` then compares with the default id's text).
    pub provider_id: Option<String>,
    pub default_provider_id: Option<String>,
    /// Truthiness of `t.machine`, `t.external`, `t.chatgpt`, `t.routeTarget`, `t.authorized`.
    pub machine: bool,
    pub external: bool,
    pub sign_in: bool,
    pub route_target: bool,
    pub authorized: bool,
    /// `t.routeLocal === true`: the route target is a local route with no cloud row (chat.cjs
    /// `routeTarget.route === 'local' && !routeTarget.row`); false on a turn with no route target.
    pub route_local: bool,
}

/// Node's answer for these two checks, in its order.
pub fn node_reason(f: &Facts) -> Option<&'static str> {
    if f.provider_id != f.default_provider_id
        || f.machine
        || f.external
        || f.sign_in
        || f.route_target
    {
        return Some("provider");
    }
    if f.authorized {
        return Some("provider-key");
    }
    None
}

/// The reason for a front that sends [`CAP`]: a provider row (non-default, external, with or
/// without a key) runs natively; a machine, the sign-in provider or a route target still answers
/// `provider`. Without the token, exactly [`node_reason`]. With [`ROUTED_LOCAL_CAP`] a local route
/// target is no route target for these checks (core's `routedLocal(t)`); everything else about the
/// row is checked as before, so a routed-local turn on a machine or a keyed row stays refused.
pub fn with_caps(f: &Facts, caps: &[&str]) -> Option<&'static str> {
    let lifted;
    let f = if f.route_target && routed_local(f, caps) {
        lifted = Facts {
            route_target: false,
            ..f.clone()
        };
        &lifted
    } else {
        f
    };
    if !caps.contains(&CAP) {
        return node_reason(f);
    }
    if f.machine || f.sign_in || f.route_target {
        return Some("provider");
    }
    None
}

/// Core's `routedLocal(t)`: the front named [`ROUTED_LOCAL_CAP`] and the route is local.
pub fn routed_local(f: &Facts, caps: &[&str]) -> bool {
    f.route_local && caps.contains(&ROUTED_LOCAL_CAP)
}

/// The caps header's tokens as core reads them (`a,b,c`, trimmed by JavaScript's `trim`, empty ones
/// dropped); a header over 1000 UTF-16 units names no caps at all.
pub fn caps(header: &str) -> Vec<&str> {
    if js_json::js_len(header) > 1000 {
        return Vec::new();
    }
    header
        .split(',')
        .map(js_trim)
        .filter(|s| !s.is_empty())
        .collect()
}

/// `String.prototype.trim`: WhiteSpace and LineTerminator. Not Rust's `str::trim`, which also trims
/// U+0085 (NEL, not JavaScript white space) and keeps U+FEFF (which JavaScript trims).
fn js_trim(s: &str) -> &str {
    s.trim_matches(|c| {
        matches!(c,
            '\u{9}'..='\u{d}'
            | '\u{20}'
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}')
    })
}

/// [`Facts::route_target`] and [`Facts::route_local`] of chat.cjs's `routeTarget` (a JSON value; `undefined`
/// when the turn has none): `!!routeTarget`, and `routeTarget.route === 'local' && !routeTarget.row`.
pub fn route_facts(route_target: &js_json::JValue) -> (bool, bool) {
    if !route_target.truthy() {
        return (false, false);
    }
    let local =
        route_target.get("route").as_str() == Some("local") && !route_target.get("row").truthy();
    (true, local)
}
