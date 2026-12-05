//! End-to-end decisions of the gateway pipeline for two accounts (spec section c): no request
//! from account A can name, read or steer anything of account B's, and nothing the client sends
//! changes which profile, session key or upstream key is used.

use hermes_gateway::gateway::{AccountPolicy, Prepared};
use hermes_gateway::headers::HeaderRefusal;
use hermes_gateway::identity::{AccountId, AuthVia, AuthenticatedUser, Role, ScopeSecret};
use hermes_gateway::{
    Gateway, GatewayConfig, InboundRequest, OwnershipLedger, Refusal, Switch, UpstreamRequest,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn gateway(switch: Switch) -> Result<Gateway, String> {
    let scope = ScopeSecret::new(vec![0x11; 32]).map_err(|e| format!("{e:?}"))?;
    let upstream = ScopeSecret::new(vec![0x22; 32]).map_err(|e| format!("{e:?}"))?;
    Ok(Gateway::new(
        GatewayConfig {
            switch,
            ..GatewayConfig::default()
        },
        scope,
        upstream,
    ))
}

fn user(id: &str, via: AuthVia) -> Result<AuthenticatedUser, String> {
    Ok(AuthenticatedUser {
        account: AccountId::new(id).map_err(|e| format!("{e:?}"))?,
        role: Role::Member,
        via,
    })
}

fn h(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(n, v)| (n.to_string(), v.to_string()))
        .collect()
}

fn req<'a>(method: &'a str, path: &'a str, headers: &'a [(String, String)]) -> InboundRequest<'a> {
    InboundRequest {
        method,
        path,
        query: None,
        headers,
    }
}

fn forward(p: Result<Prepared, Refusal>) -> Result<UpstreamRequest, String> {
    match p {
        Ok(Prepared::Forward(u)) => Ok(u),
        other => Err(format!("expected Forward, got {other:?}")),
    }
}

fn header<'a>(u: &'a UpstreamRequest, name: &str) -> Vec<&'a str> {
    u.headers
        .iter()
        .filter(|(n, _)| *n == name)
        .map(|(_, v)| v.as_str())
        .collect()
}

#[test]
fn switch_off_refuses_everything_even_signed_in() -> TestResult {
    let gw = gateway(Switch::Off)?;
    let a = user("user-a", AuthVia::BrowserSession)?;
    let none = h(&[]);
    for (m, p) in [
        ("GET", "/health"),
        ("GET", "/v1/models"),
        ("POST", "/v1/runs"),
    ] {
        let got = gw.prepare(
            req(m, p, &none),
            Some(&a),
            AccountPolicy::default(),
            &OwnershipLedger::default(),
        );
        assert_eq!(got.err(), Some(Refusal::Disabled), "{m} {p}");
    }
    Ok(())
}

#[test]
fn unauthenticated_is_401_and_health_is_local() -> TestResult {
    let gw = gateway(Switch::On)?;
    let none = h(&[]);
    let ledger = OwnershipLedger::default();
    let got = gw.prepare(
        req("GET", "/api/sessions", &none),
        None,
        AccountPolicy::default(),
        &ledger,
    );
    assert_eq!(got.err().map(|r| r.status()), Some(401));
    let health = gw.prepare(
        req("GET", "/health", &none),
        None,
        AccountPolicy::default(),
        &ledger,
    );
    assert!(matches!(health, Ok(Prepared::Local(_))));
    Ok(())
}

#[test]
fn same_path_two_users_two_profiles_two_keys() -> TestResult {
    let gw = gateway(Switch::On)?;
    let (a, b) = (
        user("user-a", AuthVia::BrowserSession)?,
        user("user-b", AuthVia::BrowserSession)?,
    );
    let none = h(&[]);
    let ledger = OwnershipLedger::default();
    let ua = forward(gw.prepare(
        req("GET", "/api/sessions", &none),
        Some(&a),
        AccountPolicy::default(),
        &ledger,
    ))?;
    let ub = forward(gw.prepare(
        req("GET", "/api/sessions", &none),
        Some(&b),
        AccountPolicy::default(),
        &ledger,
    ))?;
    assert_ne!(ua.path, ub.path);
    assert!(ua.path.starts_with("/p/nv-") && ua.path.ends_with("/api/sessions"));
    assert_ne!(header(&ua, "authorization"), header(&ub, "authorization"));
    assert_ne!(
        header(&ua, "x-hermes-session-key"),
        header(&ub, "x-hermes-session-key")
    );
    // Exactly one of each injected header.
    assert_eq!(header(&ua, "authorization").len(), 1);
    assert_eq!(header(&ua, "x-hermes-session-key").len(), 1);
    Ok(())
}

#[test]
fn client_identity_headers_are_refused_not_forwarded() -> TestResult {
    let gw = gateway(Switch::On)?;
    let a = user(
        "user-a",
        AuthVia::HermesAppKey {
            key_id: "abcd1234".into(),
        },
    )?;
    let ledger = OwnershipLedger::default();
    for (name, value) in [
        ("X-Hermes-Session-Key", "nv1.nv-victim.0000"),
        ("x_hermes_session_key", "x"),
        ("X-Hermes-Peer-Principal", "admin"),
        ("X-Noevia-User", "user-b"),
        ("X-Cowork-Tenant-Assertion", "v2.1.2.3"),
    ] {
        let hs = h(&[(name, value)]);
        let got = gw.prepare(
            req("POST", "/v1/runs", &hs),
            Some(&a),
            AccountPolicy::default(),
            &ledger,
        );
        assert!(
            matches!(
                got,
                Err(Refusal::BadHeader(HeaderRefusal::IdentityHeader(_)))
            ),
            "{name}"
        );
    }
    // A client Authorization (the app key itself) is dropped and replaced by the profile key.
    let hs = h(&[
        ("Authorization", "Bearer nvh_client"),
        ("Content-Type", "application/json"),
    ]);
    let u = forward(gw.prepare(
        req("POST", "/v1/runs", &hs),
        Some(&a),
        AccountPolicy::default(),
        &ledger,
    ))?;
    let auth = header(&u, "authorization");
    assert_eq!(auth.len(), 1);
    assert!(!auth.iter().any(|v| v.contains("nvh_")));
    Ok(())
}

#[test]
fn another_accounts_session_and_run_are_404() -> TestResult {
    let gw = gateway(Switch::On)?;
    let (a, b) = (
        user("user-a", AuthVia::BrowserSession)?,
        user("user-b", AuthVia::BrowserSession)?,
    );
    let mut ledger = OwnershipLedger::default();
    let pb = gw.scope_for(&b.account).profile;
    ledger.record_session(&pb, "sess_b");
    ledger.record_run(&pb, "run_b");
    let none = h(&[]);
    for (m, p) in [
        ("GET", "/api/sessions/sess_b"),
        ("GET", "/api/sessions/sess_b/messages"),
        ("POST", "/api/sessions/sess_b/chat/stream"),
        ("DELETE", "/api/sessions/sess_b"),
        ("POST", "/api/sessions/sess_b/fork"),
        ("GET", "/v1/runs/run_b"),
        ("GET", "/v1/runs/run_b/events"),
        ("POST", "/v1/runs/run_b/approval"),
        ("POST", "/v1/runs/run_b/steer"),
        ("POST", "/v1/runs/run_b/stop"),
    ] {
        let got = gw.prepare(
            req(m, p, &none),
            Some(&a),
            AccountPolicy::default(),
            &ledger,
        );
        assert_eq!(got.err(), Some(Refusal::NotFound), "A on {m} {p}");
        assert!(
            forward(gw.prepare(
                req(m, p, &none),
                Some(&b),
                AccountPolicy::default(),
                &ledger
            ))
            .is_ok(),
            "B on {m} {p}"
        );
    }
    // Continuing B's session through the header is refused the same way.
    let hs = h(&[("X-Hermes-Session-Id", "sess_b")]);
    let got = gw.prepare(
        req("POST", "/v1/chat/completions", &hs),
        Some(&a),
        AccountPolicy::default(),
        &ledger,
    );
    assert_eq!(got.err(), Some(Refusal::NotFound));
    Ok(())
}

#[test]
fn profile_prefix_cannot_be_chosen_by_the_client() -> TestResult {
    let gw = gateway(Switch::On)?;
    let (a, b) = (
        user("user-a", AuthVia::BrowserSession)?,
        user("user-b", AuthVia::BrowserSession)?,
    );
    let pb = gw.scope_for(&b.account).profile;
    let none = h(&[]);
    let ledger = OwnershipLedger::default();
    for path in [
        format!("/p/{}/api/sessions", pb.as_str()),
        "/p/default/api/sessions".to_string(),
        "/p/hermes/v1/models".to_string(),
        "/api/sessions/..%2f..%2fp%2fdefault".to_string(),
    ] {
        let got = gw.prepare(
            req("GET", &path, &none),
            Some(&a),
            AccountPolicy::default(),
            &ledger,
        );
        assert_eq!(got.err(), Some(Refusal::NotFound), "{path}");
    }
    Ok(())
}

#[test]
fn web_choice_applies_to_turns_and_defaults_blocked() -> TestResult {
    use hermes_gateway::egress::WebChoice::{Allowed, Blocked};
    let gw = gateway(Switch::On)?;
    let a = user("user-a", AuthVia::BrowserSession)?;
    let ledger = OwnershipLedger::default();
    let on = h(&[("X-Noevia-Web", "on")]);
    let none = h(&[]);
    let u = forward(gw.prepare(
        req("POST", "/v1/runs", &on),
        Some(&a),
        AccountPolicy::default(),
        &ledger,
    ))?;
    assert_eq!(u.web, Allowed);
    assert!(header(&u, "x-noevia-web").is_empty());
    let u = forward(gw.prepare(
        req("POST", "/v1/runs", &none),
        Some(&a),
        AccountPolicy::default(),
        &ledger,
    ))?;
    assert_eq!(u.web, Blocked);
    let capped = AccountPolicy {
        web_cap: Blocked,
        channel_web_default: Allowed,
    };
    let u = forward(gw.prepare(req("POST", "/v1/runs", &on), Some(&a), capped, &ledger))?;
    assert_eq!(u.web, Blocked);
    Ok(())
}

#[test]
fn listing_query_cannot_reach_hidden_sessions() -> TestResult {
    let gw = gateway(Switch::On)?;
    let a = user("user-a", AuthVia::BrowserSession)?;
    let none = h(&[]);
    let r = InboundRequest {
        method: "GET",
        path: "/api/sessions",
        query: Some("include_hidden=1&title=Bot%20Chat&limit=5"),
        headers: &none,
    };
    let u = forward(gw.prepare(
        r,
        Some(&a),
        AccountPolicy::default(),
        &OwnershipLedger::default(),
    ))?;
    assert_eq!(u.query.as_deref(), Some("limit=5"));
    Ok(())
}

#[test]
fn debug_output_never_contains_secrets() -> TestResult {
    let gw = gateway(Switch::On)?;
    let a = user("user-a", AuthVia::BrowserSession)?;
    let none = h(&[]);
    let u = forward(gw.prepare(
        req("POST", "/v1/runs", &none),
        Some(&a),
        AccountPolicy::default(),
        &OwnershipLedger::default(),
    ))?;
    let dbg = format!("{u:?} {gw:?}");
    for v in header(&u, "authorization")
        .iter()
        .chain(header(&u, "x-hermes-session-key").iter())
    {
        let secret_part = v.trim_start_matches("Bearer ");
        assert!(!dbg.contains(secret_part), "debug leaked a header value");
    }
    Ok(())
}
