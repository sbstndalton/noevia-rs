//! Replays `tests/fixtures/mcp-route-node.v1.json` through the front's routed call (mcp_route.rs). The fixture
//! is written by `tests/mcp-route-oracle.cjs` from core's REAL `executeMcpToolCall(name, args, signal,
//! serverId)` and `executeOperatorToolCall` over fixed discovery snapshots (the checkout in
//! `tests/fixtures/mcp-route-oracle.core-ref`). For every call: the text the model gets (reduced by core's
//! reducer) or the message core throws, every transport round (address, headers, tool), and core's routing
//! and reducer log lines must be core's.
//!
//! Where the front answers "Nextcloud pass-through needed", the replay asks again with what core's own
//! `mcpAuthHeaders` gave for that scope, as core's client is to do; the second answer must be core's.
//!
//! The fixture is recorded on the build host (`council/p26/opus-2-build.sh`); until it is, this test says so
//! and passes, unless `MCP_ROUTE_ORACLE_REQUIRED=1`.
#![cfg(feature = "rust-storage-reads")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]
use js_json::JValue;
use noevia_server::mcp_call::{Backend, Credential, Failed, Session};
use noevia_server::mcp_discovery_actor::{Entry, ServerSpec, Snapshot};
use noevia_server::mcp_route::{run, Call, Outcome};
use serde_json::{json, Value};
use std::sync::Mutex;
use tool_rate_limit::RateLimit;

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/mcp-route-node.v1.json"
);

fn fixture() -> Option<Value> {
    let path = std::env::var("NOEVIA_MCP_ROUTE_FIXTURE").unwrap_or_else(|_| FIXTURE.into());
    match std::fs::read_to_string(&path) {
        Ok(text) => Some(serde_json::from_str(&text).unwrap()),
        Err(_) if std::env::var("MCP_ROUTE_ORACLE_REQUIRED").as_deref() != Ok("1") => {
            eprintln!("mcp_route_oracle: {path} is not recorded yet (council/p26/opus-2-build.sh records it)");
            None
        }
        Err(e) => panic!("MCP_ROUTE_ORACLE_REQUIRED=1 and {path}: {e}"),
    }
}

fn jv(v: &Value) -> JValue {
    js_json::parse(&v.to_string()).unwrap()
}

fn pairs(v: &Value) -> Vec<(String, String)> {
    v.as_object()
        .map(|o| {
            o.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
                .collect()
        })
        .unwrap_or_default()
}

fn object(h: &[(String, String)]) -> Value {
    let mut m = serde_json::Map::new();
    for (k, v) in h {
        m.insert(k.clone(), Value::String(v.clone()));
    }
    Value::Object(m)
}

/// The fixture's servers and scripted results; every round is recorded.
struct Scripted<'a> {
    f: &'a Value,
    rounds: Mutex<Vec<Value>>,
}

impl Backend for Scripted<'_> {
    fn now_ms(&self) -> f64 {
        1_800_000_000_000.0
    }
    async fn servers(&self) -> Vec<ServerSpec> {
        self.f["servers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                let text = |k: &str| s[k].as_str().map(str::to_owned);
                ServerSpec {
                    id: text("id").unwrap(),
                    url: text("url").unwrap(),
                    auth: text("auth").unwrap(),
                    directory: s["directory"] == true,
                    title: text("title"),
                    added_by: text("addedBy"),
                    token_env: text("tokenEnv"),
                }
            })
            .collect()
    }
    async fn key_headers(&self, _user: &str, _server: &str) -> Credential<Vec<(String, String)>> {
        panic!("no personal-key server in the routing oracle")
    }
    async fn oauth_session(
        &self,
        _user: &str,
        _server: &str,
        _rejected: Option<&str>,
    ) -> Credential<Session> {
        panic!("no sign-in server in the routing oracle")
    }
    async fn reject(&self, _user: &str, _server: &str, _generation: &str) {
        panic!("no sign-in server in the routing oracle")
    }
    async fn directory_headers(&self, id: &str) -> Vec<(String, String)> {
        pairs(&self.f["sharedHeaders"][id])
    }
    fn static_token(&self, env: &str) -> Option<String> {
        self.f["env"][env]
            .as_str()
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    }
    fn internal_token(
        &self,
        _uid: Option<&str>,
        _pid: Option<&str>,
        _write: bool,
        _target: Option<&str>,
    ) -> Option<String> {
        panic!("no in-process server in the routing oracle")
    }
    async fn url_public(&self, _url: &str) -> bool {
        true
    }
    async fn call(
        &self,
        server: &ServerSpec,
        headers: &[(String, String)],
        name: &str,
        _arguments: &JValue,
    ) -> Result<JValue, Failed> {
        self.rounds
            .lock()
            .unwrap()
            .push(json!({"url": server.url, "name": name, "headers": object(headers)}));
        let scripted = &self.f["results"][format!("{}/{name}", server.id)];
        let result = if scripted.is_null() {
            json!({"content": [{"type": "text", "text": format!("{name} from {}", server.id)}]})
        } else {
            scripted.clone()
        };
        Ok(jv(&result))
    }
}

/// core's log lines this module writes (the executor's own are R5's, proven by mcp_call_oracle.rs).
fn routing_line(line: &str) -> bool {
    line.starts_with("[mcp] refused a call to ")
        || line.contains(" for a fixed caller: ")
        || line.starts_with("[tool-result] ")
}

fn snapshot_of(offers: &Value) -> Snapshot {
    Snapshot {
        offers: offers
            .as_array()
            .unwrap()
            .iter()
            .map(|o| Entry {
                name: o[0].as_str().unwrap().into(),
                server: o[1].as_str().unwrap().into(),
                tool: JValue::Null,
                read_only: Some(true),
            })
            .collect(),
        ..Snapshot::default()
    }
}

#[tokio::test]
async fn every_recorded_call_is_routed_and_answered_as_cores_executor_did() {
    let Some(f) = fixture() else { return };
    assert_eq!(f["version"], 1);
    let pin = include_str!("fixtures/mcp-route-oracle.core-ref").trim();
    assert_eq!(f["coreRef"].as_str(), Some(pin));
    let cap = usize::try_from(f["resultCap"].as_u64().unwrap()).unwrap();
    let (mut total, mut asked_twice, mut thrown, mut reduced) = (0, 0, 0, 0);
    for scenario in f["scenarios"].as_array().unwrap() {
        let snap = snapshot_of(&scenario["offers"]);
        let limits = Mutex::new(RateLimit::default());
        for (n, recorded) in scenario["calls"].as_array().unwrap().iter().enumerate() {
            let at = format!("{} / call {n} {}", scenario["name"], recorded["request"]);
            let b = Scripted {
                f: &f,
                rounds: Mutex::new(Vec::new()),
            };
            let first = Call::from_json(&jv(&recorded["request"])).unwrap();
            let mut logs = Vec::new();
            let mut outcome = run(&b, &limits, &snap, &first, cap, &mut logs).await;
            if let Outcome::NeedsNextcloud { .. } = outcome {
                assert!(b.rounds.lock().unwrap().is_empty(), "{at}: sent before asking");
                let mut again = recorded["request"].clone();
                again["nextcloud"] = recorded["nextcloud"].clone();
                let second = Call::from_json(&jv(&again)).unwrap();
                outcome = run(&b, &limits, &snap, &second, cap, &mut logs).await;
                asked_twice += 1;
            }
            match (&outcome, recorded["text"].as_str(), recorded["thrown"].as_str()) {
                (Outcome::Text(t), Some(want), None) => assert_eq!(t, want, "{at}"),
                (Outcome::Thrown(m), None, Some(want)) => {
                    assert_eq!(m, want, "{at}");
                    thrown += 1;
                }
                (o, text, threw) => panic!("{at}: {o:?}, core text {text:?} thrown {threw:?}"),
            }
            let rounds = b.rounds.into_inner().unwrap();
            let want = recorded["rounds"].as_array().unwrap();
            assert_eq!(rounds.len(), want.len(), "{at}: rounds");
            for (ours, core) in rounds.iter().zip(want) {
                assert_eq!(ours["url"], core["url"], "{at}");
                assert_eq!(ours["name"], core["name"], "{at}");
                assert_eq!(ours["headers"], core["headers"], "{at}: headers");
            }
            let core_lines: Vec<&str> = recorded["logs"]
                .as_array()
                .unwrap()
                .iter()
                .map(|l| l.as_str().unwrap())
                .filter(|l| routing_line(l))
                .collect();
            reduced += core_lines
                .iter()
                .filter(|l| l.starts_with("[tool-result]"))
                .count();
            assert_eq!(logs, core_lines, "{at}: log lines");
            total += 1;
        }
    }
    // Every branch was reached: three snapshots x (16 names x 11 forms) + 5 edit-target calls each.
    assert_eq!(total, 3 * (16 * 11 + 5), "calls");
    assert!(asked_twice > 0, "a Nextcloud call asked for the pass-through");
    assert!(thrown > 0, "a fixed caller was refused");
    assert!(reduced > 0, "a long result was reduced");
}

/// Council p28-4: the front's own Nextcloud pass-through (mcp_nextcloud.rs) in the routed call. It is
/// awaited only for a call that routes to a Nextcloud server, and what it makes reaches the call; with
/// none (the switch off) the outcome stays "needed". Synthetic servers, no fixture needed.
#[tokio::test]
async fn the_fronts_own_pass_through_is_asked_only_for_a_nextcloud_server_and_reaches_the_call() {
    use base64::Engine as _;
    use noevia_server::mcp_nextcloud::{decide, Decision, Origins, Storage};
    use noevia_server::mcp_route::run_with_own_nextcloud;
    let f = json!({
        "servers": [
            {"id": "nc", "url": "http://nc.lan/mcp", "auth": "nextcloud"},
            {"id": "ops", "url": "http://ops.lan/mcp", "auth": "none"}
        ],
        "results": {}, "sharedHeaders": {}, "env": {}
    });
    let b = Scripted { f: &f, rounds: Mutex::new(Vec::new()) };
    let limits = Mutex::new(RateLimit::default());
    let snap = snapshot_of(&json!([["nc_notes_search_notes", "nc"], ["web_search", "ops"]]));
    let call = |name: &str, server: &str| {
        Call::from_json(&jv(&json!({"name": name, "serverId": server, "arguments": {}, "user": "u-qa", "workspaceUser": "u-qa"}))).unwrap()
    };
    // Another server: the pass-through is never polled.
    let mut logs = Vec::new();
    let never = async {
        if reached() {
            panic!("the pass-through was asked for a call to another server");
        }
        Decision::None
    };
    let out = run_with_own_nextcloud(&b, &limits, &snap, &call("web_search", "ops"), 8000, &mut logs, Some(never)).await;
    assert!(matches!(&out, Outcome::Text(t) if t.contains("web_search from ops")), "{out:?}");
    // The Nextcloud server: the front's headers reach the call.
    let pass = async {
        decide(
            Some("u-qa"),
            |_| Storage::Connection {
                dav: true,
                base_url: "https://cloud.example.test/dav".into(),
                username: "qa".into(),
                secret: zeroize::Zeroizing::new(b"pw".to_vec()),
            },
            &Origins::parse("https://cloud.example.test"),
        )
    };
    let out = run_with_own_nextcloud(&b, &limits, &snap, &call("nc_notes_search_notes", "nc"), 8000, &mut logs, Some(pass)).await;
    assert!(matches!(&out, Outcome::Text(t) if t.contains("nc_notes_search_notes from nc")), "{out:?}");
    let rounds = b.rounds.lock().unwrap().clone();
    assert_eq!(rounds.len(), 2, "{rounds:?}");
    let want = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("qa:pw"));
    assert_eq!(rounds[1]["headers"]["Authorization"], want.as_str());
    assert_eq!(rounds[1]["headers"]["X-Cowork-User-ID"], "u-qa");
    // The switch off: "needed", as before, and nothing sent.
    let out = run_with_own_nextcloud(&b, &limits, &snap, &call("nc_notes_search_notes", "nc"), 8000, &mut logs, None::<std::future::Ready<Decision>>).await;
    assert_eq!(out, Outcome::NeedsNextcloud { server: "nc".into() });
    assert_eq!(b.rounds.lock().unwrap().len(), 2);
}

/// Always true: makes the never-polled future's panic reachable for the compiler, unreachable at run time
/// unless the future is polled.
fn reached() -> bool {
    true
}
