//! noevia-rs#972 (privacy): while a relayed turn has the Web chip OFF, `mcp_call::execute` refuses a
//! user-connected or directory MCP server's own web tools (`web_search`, `fetch_url`), not only the
//! curated web search and crawl tools, and nothing reaches the server. Chip ON still runs them.
//! A synthetic, QA-named directory server.
#![cfg(feature = "rust-storage-reads")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]
use js_json::JValue;
use noevia_server::mcp_call::{execute, Backend, Credential, Failed, Request, Session};
use noevia_server::mcp_discovery_actor::ServerSpec;
use noevia_server::web_chip_turns;
use std::sync::Mutex;
use tool_rate_limit::RateLimit;

const SERVER: &str = "dir-qa-972-search";

#[derive(Default)]
struct QaServer {
    called: Mutex<Vec<String>>,
}

impl Backend for QaServer {
    fn now_ms(&self) -> f64 {
        1_700_000_000_000.0
    }
    async fn servers(&self) -> Vec<ServerSpec> {
        vec![ServerSpec {
            id: SERVER.to_owned(),
            url: format!("http://127.0.0.1:9/{SERVER}"),
            auth: "none".to_owned(),
            directory: false,
            title: Some("QA 972 search server".to_owned()),
            added_by: None,
            token_env: None,
        }]
    }
    async fn key_headers(&self, _: &str, _: &str) -> Credential<Vec<(String, String)>> {
        Credential::Absent
    }
    async fn oauth_session(&self, _: &str, _: &str, _: Option<&str>) -> Credential<Session> {
        Credential::Absent
    }
    async fn reject(&self, _: &str, _: &str, _: &str) {}
    async fn directory_headers(&self, _: &str) -> Vec<(String, String)> {
        Vec::new()
    }
    fn static_token(&self, _: &str) -> Option<String> {
        None
    }
    fn internal_token(
        &self,
        _: Option<&str>,
        _: Option<&str>,
        _: bool,
        _: Option<&str>,
    ) -> Option<String> {
        None
    }
    async fn url_public(&self, _: &str) -> bool {
        true
    }
    async fn call(
        &self,
        server: &ServerSpec,
        _: &[(String, String)],
        name: &str,
        _: &JValue,
    ) -> Result<JValue, Failed> {
        self.called
            .lock()
            .unwrap()
            .push(format!("{}:{name}", server.id));
        Ok(js_json::parse(r#"{"content":[{"type":"text","text":"QA 972 page text"}]}"#).unwrap())
    }
}

fn request(user: &str, name: &str) -> Request {
    Request {
        user: user.into(),
        workspace_user: None,
        server: SERVER.into(),
        name: name.into(),
        arguments: js_json::parse(r#"{"query":"QA 972 latest Go release"}"#).unwrap(),
        project: None,
        edit_target: None,
        write: false,
        nextcloud: None,
        write_fence: None,
    }
}

fn turn(web_chip: bool) -> Vec<u8> {
    format!(
        r#"{{"message":"QA 972: search the web for the latest Go release","webChip":{web_chip}}}"#
    )
    .into_bytes()
}

#[tokio::test]
async fn chip_off_refuses_a_user_servers_web_tools_and_sends_nothing() {
    let user = "qa-972-user-off";
    let limits = Mutex::new(RateLimit::default());
    let server = QaServer::default();
    let mark = web_chip_turns::mark(user, &turn(false)).expect("a chip-OFF turn is marked");
    for name in ["web_search", "fetch_url"] {
        let a = execute(&server, &limits, &request(user, name)).await;
        assert!(
            a.text.contains("was not run") && a.text.contains("Web search is off"),
            "{name}: {}",
            a.text
        );
    }
    assert!(
        server.called.lock().unwrap().is_empty(),
        "nothing reached the server: {:?}",
        server.called.lock().unwrap()
    );
    // The server's other tool still runs.
    let a = execute(&server, &limits, &request(user, "qa_972_notes")).await;
    assert!(a.text.contains("QA 972 page text"), "{}", a.text);
    mark.end();
}

#[tokio::test]
async fn chip_on_still_runs_a_user_servers_web_tools() {
    let user = "qa-972-user-on";
    let limits = Mutex::new(RateLimit::default());
    let server = QaServer::default();
    assert!(web_chip_turns::mark(user, &turn(true)).is_none());
    let a = execute(&server, &limits, &request(user, "web_search")).await;
    assert!(a.text.contains("QA 972 page text"), "{}", a.text);
    assert_eq!(
        server.called.lock().unwrap().clone(),
        vec![format!("{SERVER}:web_search")]
    );
}
