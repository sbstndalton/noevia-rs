//! `POST /v1/mcp/call-routed` end to end (council p26, mcp_route.rs): the real front, its real internal
//! store listener, a synthetic MCP server on 127.0.0.1 and a fixed discovery snapshot. Both switches
//! (`NOEVIA_RUST_MCP_CALLS`, `NOEVIA_RUST_MCP_ROUTE`) keep it a 404 unless both are on; on, a call is routed
//! by (server, name) over the front's offers, ambiguous and unknown names are refused with nothing sent, a
//! fixed caller takes only the operator's server, and a call to a Nextcloud server without the
//! pass-through is answered "needed" before anything is sent. Routing is proven against core by
//! `mcp_route_oracle.rs`.
#![cfg(feature = "rust-storage-reads")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]
mod mcp_support;

use mcp_support::*;
use std::time::Duration;

fn body_of(s: &Seen) -> serde_json::Value {
    serde_json::from_str(&s.body).unwrap_or(serde_json::Value::Null)
}

/// The synthetic server: the handshake, and `tools/call` answered with the tool's name and the path.
fn serve_tools(up: &Upstream) {
    up.set(move |r: &Seen| {
        let body = body_of(r);
        if r.method == "POST" && body["method"] == "tools/call" {
            let id = body["id"].clone();
            let text = format!("{} at {}", body["params"]["name"].as_str().unwrap(), r.path);
            let (_, reply_text) = reply(
                "200 OK",
                &format!(
                    r#"{{"jsonrpc":"2.0","id":{id},"result":{{"content":[{{"type":"text","text":{}}}]}}}}"#,
                    serde_json::Value::String(text)
                ),
            );
            return (Duration::ZERO, reply_text);
        }
        // The shared handshake answers only at /mcp; these servers sit at /a, /b and /nc.
        let mut at_mcp = r.clone();
        at_mcp.path = "/mcp".into();
        mcp_reply(&at_mcp, None).unwrap_or_else(|| reply("404 Not Found", ""))
    });
}

fn env(up: &Upstream, calls: bool, route: bool) -> Vec<(&'static str, String)> {
    let base = up.base();
    let mut e = vec![(
        "MCP_SERVERS",
        format!("first|{base}/a|none,second|{base}/b|none,nextcloud|{base}/nc|nextcloud"),
    )];
    if calls {
        e.push(("NOEVIA_RUST_MCP_CALLS", "1".into()));
    }
    if route {
        e.push(("NOEVIA_RUST_MCP_ROUTE", "1".into()));
    }
    e
}

const OFFERS: [(&str, &str); 5] = [
    ("shared", "first"),
    ("shared", "second"),
    ("only_a", "first"),
    ("only_b", "second"),
    ("nc_tool", "nextcloud"),
];

fn call(name: &str, server: Option<&str>, extra: &str) -> String {
    let server = server.map_or("null".to_owned(), |s| format!("\"{s}\""));
    format!(
        r#"{{"name":"{name}","serverId":{server},"arguments":{{"q":"qa"}},"user":"aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa","write":false{extra}}}"#
    )
}

#[tokio::test]
async fn the_operation_is_a_404_unless_both_switches_are_on() {
    for (calls, route) in [(false, false), (true, false), (false, true)] {
        let d = tempfile::tempdir().unwrap();
        seed(d.path());
        let up = upstream().await;
        serve_tools(&up);
        let f = front_env(d.path(), true, &env(&up, calls, route)).await;
        set_offers(&f, &OFFERS);
        let (st, _) = store(f.store, "call-routed", STORE_TOKEN, &call("only_a", None, "")).await;
        assert_eq!(st, 404, "calls {calls} route {route}");
        assert!(up.seen().is_empty(), "nothing was sent");
    }
}

#[tokio::test]
async fn a_call_is_routed_by_server_and_name() {
    let d = tempfile::tempdir().unwrap();
    seed(d.path());
    let up = upstream().await;
    serve_tools(&up);
    let f = front_env(d.path(), true, &env(&up, true, true)).await;
    set_offers(&f, &OFFERS);
    // The store secret is checked first, as for every operation.
    let (st, _) = store(
        f.store,
        "call-routed",
        "wrong-token-wrong-token-wrong-token",
        &call("only_a", None, ""),
    )
    .await;
    assert_eq!(st, 401);

    let text = |b: serde_json::Value| b["text"].as_str().unwrap().to_owned();
    // One server offers it: that server, without being named.
    let (st, b) = store(f.store, "call-routed", STORE_TOKEN, &call("only_b", None, "")).await;
    assert_eq!((st, text(b)), (200, "only_b at /b".to_owned()));
    // Named: that server's offer, even where another server offers the name too.
    let (_, b) = store(
        f.store,
        "call-routed",
        STORE_TOKEN,
        &call("shared", Some("second"), ""),
    )
    .await;
    assert_eq!(text(b), "shared at /b");
    // Two whole rounds at /b (initialize, initialized, call, close), none at /a.
    up.wait_for("/b", 8).await;
    assert_eq!(up.count("/a"), 0, "the other server offering \"shared\" was not asked");
    let sent = up.seen().len();
    // Refused, nothing sent: ambiguous, unknown, unknown on the named server.
    for (name, server, want) in [
        (
            "shared",
            None,
            "ERROR: tool \"shared\" is offered by more than one MCP server, so it was not run.",
        ),
        ("missing", None, "ERROR: unknown tool \"missing\""),
        (
            "only_a",
            Some("second"),
            "ERROR: unknown tool \"only_a\" on MCP server \"second\"",
        ),
    ] {
        let (st, b) = store(f.store, "call-routed", STORE_TOKEN, &call(name, server, "")).await;
        assert_eq!((st, text(b)), (200, want.to_owned()), "{name}");
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(up.seen().len(), sent, "a refused call sends nothing");
    // A fixed caller: two operator servers offer "shared", so it is not configured.
    let (st, b) = store(
        f.store,
        "call-routed",
        STORE_TOKEN,
        &call("shared", None, r#","operator":true"#),
    )
    .await;
    assert_eq!(
        (st, b),
        (
            200,
            j(r#"{"thrown":"Web search is not configured on this server."}"#)
        )
    );
    let (_, b) = store(
        f.store,
        "call-routed",
        STORE_TOKEN,
        &call("only_a", None, r#","operator":true"#),
    )
    .await;
    assert_eq!(text(b), "only_a at /a");
    // Bodies that are not a routed call.
    for bad in [
        r#"{"server":"first","name":"only_a"}"#,
        r#"{"name":"only_a","serverId":5}"#,
        r#"{"name":"only_a","operator":1}"#,
    ] {
        let (st, _) = store(f.store, "call-routed", STORE_TOKEN, bad).await;
        assert_eq!(st, 400, "{bad}");
    }
}

#[tokio::test]
async fn a_nextcloud_call_asks_for_the_pass_through_before_sending() {
    let d = tempfile::tempdir().unwrap();
    seed(d.path());
    let up = upstream().await;
    serve_tools(&up);
    let f = front_env(d.path(), true, &env(&up, true, true)).await;
    set_offers(&f, &OFFERS);
    let (st, b) = store(f.store, "call-routed", STORE_TOKEN, &call("nc_tool", None, "")).await;
    assert_eq!(
        (st, b),
        (200, j(r#"{"nextcloud":"needed","server":"nextcloud"}"#))
    );
    assert!(up.seen().is_empty(), "nothing was sent");
    // Supplied as none: R5's executor answers core's "connect Nextcloud" text, still nothing sent.
    let (st, b) = store(
        f.store,
        "call-routed",
        STORE_TOKEN,
        &call("nc_tool", None, r#","nextcloud":null"#),
    )
    .await;
    assert_eq!(st, 200);
    assert!(
        b["text"]
            .as_str()
            .unwrap()
            .starts_with("ERROR: this tool needs your Nextcloud account."),
        "{b}"
    );
    assert!(up.seen().is_empty(), "nothing was sent");
    // Supplied: the call goes out with it.
    let (_, b) = store(
        f.store,
        "call-routed",
        STORE_TOKEN,
        &call(
            "nc_tool",
            Some("nextcloud"),
            r#","nextcloud":{"Authorization":"Basic cWE6cWE=","X-Cowork-User-ID":"aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa"}"#,
        ),
    )
    .await;
    assert_eq!(b["text"], "nc_tool at /nc");
    let calls: Vec<Seen> = up
        .seen()
        .into_iter()
        .filter(|s| body_of(s)["method"] == "tools/call")
        .collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        // `headers` is lower-cased whole (values too).
        calls[0].header("authorization").as_deref(),
        Some("basic cwe6cwe=")
    );
}
