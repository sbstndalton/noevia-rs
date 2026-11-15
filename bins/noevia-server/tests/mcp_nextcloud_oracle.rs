//! Replays `tests/fixtures/mcp-nextcloud-node.v1.json` through mcp_nextcloud.rs. The fixture is written by
//! `tests/mcp-nextcloud-oracle.cjs` from core's REAL `parseNextcloudOrigins`, `createCredentialOriginCheck`
//! and `mcpAuthHeaders()`: for every operator list, the parsed list and the verdict for every address; for
//! every request scope and storage connection, the headers (or none, or a throw) and the warnings core
//! logged. The one named difference (an opaque origin never matches, even with `null` listed) is checked
//! as a difference while the fixture comes from a core without the noevia#2900 fix; recorded from a core
//! with it, the two agree there too. Synthetic data only.
//!
//! Without the fixture the replay says so and passes, unless `MCP_NEXTCLOUD_ORACLE_REQUIRED=1` (CI sets it
//! once the fixture is recorded).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]
use noevia_server::mcp_nextcloud::{decide, Decision, Origins, Storage};
use serde_json::Value;
use zeroize::Zeroizing;

fn fixture() -> Option<Value> {
    let path = std::env::var("NOEVIA_MCP_NEXTCLOUD_FIXTURE").unwrap_or_else(|_| {
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/mcp-nextcloud-node.v1.json"
        )
        .into()
    });
    match std::fs::read_to_string(&path) {
        Ok(text) => Some(serde_json::from_str(&text).unwrap()),
        Err(_) if std::env::var("MCP_NEXTCLOUD_ORACLE_REQUIRED").as_deref() != Ok("1") => {
            eprintln!("mcp-nextcloud oracle: no fixture at {path}; record it with tests/mcp-nextcloud-oracle.cjs");
            None
        }
        Err(e) => panic!("mcp-nextcloud oracle: {path}: {e}"),
    }
}

/// The address parses and its origin serializes as `null` (blob: by core's rule, see `web_origin`).
fn opaque(url: &str) -> bool {
    url::Url::parse(url).is_ok() && noevia_server::mcp_nextcloud::web_origin(url).is_none()
}

#[test]
fn the_operator_lists_and_origin_verdicts_are_cores() {
    let Some(f) = fixture() else { return };
    assert_eq!(f["version"], 1);
    let cases = f["origins"].as_array().unwrap();
    assert!(cases.len() >= 20, "{}", cases.len());
    let mut checked = 0;
    let mut differences = 0;
    let mut opaque_cases = 0;
    for case in cases {
        let list = case["list"].as_str().unwrap();
        let o = Origins::parse(list);
        let parsed: Vec<String> = case["parsed"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect();
        assert_eq!(o.list(), parsed.as_slice(), "list {list:?}");
        let opaque_listed = case["opaqueListed"] == true;
        for pair in case["allowed"].as_array().unwrap() {
            let url = pair[0].as_str().unwrap();
            let node = pair[1].as_bool().unwrap();
            let ours = o.allowed(url);
            if opaque_listed && opaque(url) {
                opaque_cases += 1;
            }
            if opaque_listed && node && opaque(url) {
                // The named difference: core forwards to an opaque origin when `null` is listed.
                assert!(!ours, "{list:?} {url:?}");
                differences += 1;
            } else {
                assert_eq!(ours, node, "list {list:?} url {url:?}");
            }
            checked += 1;
        }
    }
    assert!(checked >= 600, "{checked}");
    assert!(opaque_cases > 0, "the opaque-origin case was not recorded");
    // Core main forwards to every opaque address when `null` is listed; core with noevia#2900 to none.
    assert!(
        differences == 0 || differences == opaque_cases,
        "core answered some opaque addresses and not others: {differences} of {opaque_cases}"
    );
}

fn storage(v: &Value) -> Storage {
    if v.is_null() {
        return Storage::Unreadable;
    }
    let s = |k: &str| v[k].as_str().unwrap_or_default().to_owned();
    Storage::Connection {
        // core: ['nextcloud', 'webdav'].includes(storage.kind)
        dav: matches!(v["kind"].as_str(), Some("nextcloud" | "webdav")),
        base_url: s("baseUrl"),
        username: s("username"),
        secret: Zeroizing::new(s("secret").into_bytes()),
    }
}

#[test]
fn the_pass_through_for_every_scope_and_connection_is_cores() {
    let Some(f) = fixture() else { return };
    // The port drops a stored address's userinfo from the warning (noevia#2904 item 4); a core without
    // that fix logs it, so its warnings cannot be the oracle. Record at a core that has it.
    assert_eq!(
        f["coreWithoutUserinfo"], true,
        "fixture recorded at a core without withoutUserinfo (noevia#2904): re-record at the p31-2 core branch or later"
    );
    let cases = f["auth"].as_array().unwrap();
    assert!(cases.len() >= 25, "{}", cases.len());
    for case in cases {
        let why = case["why"].as_str().unwrap();
        let workspace = case["workspaceUser"].as_str();
        let origins = Origins::parse(
            &case["origins"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect::<Vec<_>>()
                .join(","),
        );
        let mut asked = Vec::new();
        let got = decide(
            workspace,
            |u| {
                asked.push(u.to_owned());
                storage(&case["storage"])
            },
            &origins,
        );
        // Core asks storageFor(userId) whenever a workspace exists, even an empty one; the port answers an
        // empty account without asking (the local default never qualifies), so only non-empty asks compare.
        let node_asked: Vec<String> = case["asked"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap_or_default().to_owned())
            .filter(|u| !u.is_empty())
            .collect();
        assert_eq!(asked, node_asked, "{why}: storage reads");
        let warns: Vec<&str> = case["warns"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(
            got.warning().into_iter().collect::<Vec<_>>(),
            warns,
            "{why}: warnings"
        );
        if let Some(thrown) = case.get("thrown") {
            assert!(matches!(got, Decision::Unreadable), "{why}: {thrown} vs {got:?}");
            continue;
        }
        let headers = &case["headers"];
        if headers.is_null() {
            assert!(
                matches!(got, Decision::None | Decision::Refused { .. }),
                "{why}: {got:?}"
            );
            assert_eq!(got.request_value(), Some(js_json::JValue::Null), "{why}");
            continue;
        }
        let Decision::Headers(p) = &got else {
            panic!("{why}: core forwarded, the port answered {got:?}")
        };
        let want: Vec<(String, String)> = ["Authorization", "X-Cowork-User-ID"]
            .iter()
            .map(|k| ((*k).to_owned(), headers[*k].as_str().unwrap().to_owned()))
            .collect();
        assert_eq!(headers.as_object().unwrap().len(), 2, "{why}");
        assert_eq!(p.as_request().pairs(), want.as_slice(), "{why}");
    }
}
