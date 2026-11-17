//! Replays `fixtures/node-routed-local.v1.json` (written by `record_routed_local.cjs` from noevia-core's own
//! rust-chat-native.cjs: the caps header as `createHandoff` reads it, `routeTargetKept` and `refusal()`): for every
//! recorded route target, caps header and provider row, [`refusal::caps`], [`refusal::route_facts`] and
//! [`refusal::with_caps`] must give core's answer exactly.
//!
//! The fixture is recorded at the core commit in `oracle-core.ref` (the first with the routed-local lift); the
//! `Recorded chat upstream` workflow records it again there and compares. The tests below the replay need no fixture.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use chat_upstream::refusal::{self, Facts};
use js_json::JValue;

fn arr(v: &JValue) -> &[JValue] {
    match v {
        JValue::Arr(a) => a,
        other => panic!("not an array: {other:?}"),
    }
}

fn recorded() -> JValue {
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/node-routed-local.v1.json");
    let text = std::fs::read_to_string(&file).unwrap_or_else(|e| {
        panic!(
            "{}: {e}; record it with record_routed_local.cjs",
            file.display()
        )
    });
    js_json::parse(&text).expect("fixture")
}

/// The facts of a recorded provider (`{}` = the default row) and route target.
fn facts(provider: &JValue, target: &JValue) -> Facts {
    let route_target = if target.get("absent").truthy() {
        JValue::Undefined
    } else {
        target.get("value").clone()
    };
    let (route_target, route_local) = refusal::route_facts(&route_target);
    Facts {
        provider_id: Some(
            provider
                .get("providerId")
                .as_str()
                .unwrap_or("default")
                .to_string(),
        ),
        default_provider_id: Some("default".to_string()),
        machine: provider.get("machine").truthy(),
        external: provider.get("external").truthy(),
        sign_in: provider.get("chatgpt").truthy(),
        route_target,
        authorized: provider.get("authorized").truthy(),
        route_local,
    }
}

#[test]
fn every_recorded_routed_local_case() {
    let rec = recorded();
    let JValue::Obj(sources) = rec.get("sources") else {
        panic!("no sources")
    };
    assert_eq!(sources.len(), 2);
    let targets = arr(rec.get("targets"));
    let headers = arr(rec.get("headers"));
    let providers = arr(rec.get("providers"));
    assert_eq!((targets.len(), headers.len(), providers.len()), (51, 20, 6));
    // The caps header: absent names nothing; otherwise core's reading, token for token.
    let caps: Vec<Vec<&str>> = headers
        .iter()
        .map(|h| {
            let want: Vec<&str> = arr(h.get("caps"))
                .iter()
                .map(|c| c.as_str().unwrap())
                .collect();
            let got = match h.get("header").as_str() {
                Some(text) => refusal::caps(text),
                None => Vec::new(),
            };
            // Core's caps are a Set: compare the first occurrence of each token (with_caps only asks `contains`).
            let mut once: Vec<&str> = Vec::new();
            for c in &got {
                if !once.contains(c) {
                    once.push(c);
                }
            }
            assert_eq!(once, want, "{:?}", h.get("header"));
            got
        })
        .collect();
    let cases = arr(rec.get("cases"));
    assert_eq!(cases.len(), 51 * 20 * 6);
    let (mut lifted, mut kept) = (0, 0);
    for c in cases {
        let index = |k: &str| c.get(k).as_num().unwrap() as usize;
        let (t, h, p) = (index("t"), index("h"), index("p"));
        let f = facts(&providers[p], &targets[t]);
        let caps = &caps[h];
        let want = c.get("node").as_str();
        assert_eq!(
            refusal::with_caps(&f, caps),
            want,
            "target {t} header {h} provider {p}"
        );
        // routeTargetKept is the route part alone: a target, not lifted.
        let node_kept = c.get("kept").as_bool().unwrap();
        assert_eq!(
            f.route_target && !refusal::routed_local(&f, caps),
            node_kept,
            "target {t} header {h}"
        );
        // Without the token every answer is today's (refusal() with `!!routeTarget`).
        if !caps.contains(&refusal::ROUTED_LOCAL_CAP) {
            assert_eq!(
                refusal::node_reason(&f),
                want,
                "target {t} header {h} provider {p}"
            );
        }
        if f.route_target && !node_kept {
            lifted += 1;
        } else if f.route_target {
            kept += 1;
        }
    }
    // Both kinds occur: the recording would prove nothing otherwise.
    assert!(lifted > 0 && kept > 0, "{lifted} lifted, {kept} kept");
}

#[test]
fn a_local_route_is_lifted_only_with_the_token_and_nothing_else_changes() {
    let local = js_json::parse(r#"{"route":"local","reason":"mode","row":null}"#).unwrap();
    let cloud =
        js_json::parse(r#"{"route":"cloud","reason":"mode","row":{"id":"qa-cloud"}}"#).unwrap();
    let base = Facts {
        provider_id: Some("default".into()),
        default_provider_id: Some("default".into()),
        ..Facts::default()
    };
    let with = |target: &JValue, more: Facts| {
        let (route_target, route_local) = refusal::route_facts(target);
        Facts {
            route_target,
            route_local,
            ..more
        }
    };
    let named = refusal::caps("skills,once,routed-local");
    let unnamed = refusal::caps("skills,once");
    assert_eq!(
        refusal::with_caps(&with(&local, base.clone()), &named),
        None
    );
    assert_eq!(
        refusal::with_caps(&with(&local, base.clone()), &unnamed),
        Some("provider")
    );
    assert_eq!(
        refusal::with_caps(&with(&cloud, base.clone()), &named),
        Some("provider")
    );
    assert_eq!(
        refusal::with_caps(&with(&JValue::Undefined, base.clone()), &named),
        None
    );
    // The other provider checks stay: a machine, another row, a key.
    let machine = Facts {
        machine: true,
        ..base.clone()
    };
    assert_eq!(
        refusal::with_caps(&with(&local, machine), &named),
        Some("provider")
    );
    let other = Facts {
        provider_id: Some("qa-other".into()),
        ..base.clone()
    };
    assert_eq!(
        refusal::with_caps(&with(&local, other), &named),
        Some("provider")
    );
    let keyed = Facts {
        authorized: true,
        ..base.clone()
    };
    assert_eq!(
        refusal::with_caps(&with(&local, keyed.clone()), &named),
        Some("provider-key")
    );
    // With the providers token too, a keyed default row on a local route runs (both lifts apply).
    let both = refusal::caps("providers,routed-local");
    assert_eq!(refusal::with_caps(&with(&local, keyed), &both), None);
    // A local route that still has a row is a cloud row: kept.
    let rowed = js_json::parse(r#"{"route":"local","row":{"id":"qa-cloud"}}"#).unwrap();
    assert_eq!(refusal::route_facts(&rowed), (true, false));
    assert_eq!(
        refusal::route_facts(&js_json::parse("null").unwrap()),
        (false, false)
    );
    assert_eq!(
        refusal::route_facts(&js_json::parse(r#"{"route":"local","row":0}"#).unwrap()),
        (true, true)
    );
    assert_eq!(
        refusal::route_facts(&js_json::parse(r#"{"route":"LOCAL","row":null}"#).unwrap()),
        (true, false)
    );
}

#[test]
fn caps_trims_as_javascript_does() {
    // U+FEFF is JavaScript white space, U+0085 is not (Rust's trim says the opposite of both).
    assert_eq!(refusal::caps("\u{feff}routed-local"), vec!["routed-local"]);
    assert_eq!(
        refusal::caps("\u{85}routed-local"),
        vec!["\u{85}routed-local"]
    );
    assert_eq!(
        refusal::caps("\u{180e}routed-local"),
        vec!["\u{180e}routed-local"]
    );
    assert_eq!(
        refusal::caps(" \t routed-local \u{3000}"),
        vec!["routed-local"]
    );
    assert_eq!(refusal::caps(",,routed-local,,"), vec!["routed-local"]);
    assert!(refusal::caps(&format!("{},routed-local", "q".repeat(988))).is_empty());
    assert_eq!(
        refusal::caps(&format!("{},routed-local", "q".repeat(987))).len(),
        2
    );
    // 1000 UTF-16 units of two-byte characters still name caps.
    assert_eq!(
        refusal::caps(&format!("{},routed-local", "\u{e9}".repeat(987))).len(),
        2
    );
}
