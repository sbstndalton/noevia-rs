//! Council p21: the front's MCP call path asks `Backend::inapp_search` for a call to the in-process
//! server once the write and read hooks have passed it by, with the token's account and project and
//! the request's `searchVersions`, and uses its result in place of the server's; `None` calls the
//! server as before, and other servers are never asked. `Request::from_json` reads `searchVersions`.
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
use project_retrieval::search::Versions;
use std::sync::Mutex;
use tool_rate_limit::RateLimit;

const USER: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";

type Asked = (String, Option<String>, String, Option<Versions>);

struct Fake {
    /// What the read hook answers (`Some` = the read hook took the call).
    read: Option<JValue>,
    search: Option<JValue>,
    hooks: Mutex<Vec<&'static str>>,
    asked: Mutex<Vec<Asked>>,
    called: Mutex<Vec<String>>,
}

impl Fake {
    fn new(read: Option<JValue>, search: Option<JValue>) -> Fake {
        Fake {
            read,
            search,
            hooks: Mutex::new(Vec::new()),
            asked: Mutex::new(Vec::new()),
            called: Mutex::new(Vec::new()),
        }
    }
}

fn text_result(text: &str) -> JValue {
    JValue::obj([(
        "content",
        JValue::Arr(vec![JValue::obj([
            ("type", JValue::Str("text".into())),
            ("text", JValue::Str(text.into())),
        ])]),
    )])
}

impl Backend for Fake {
    fn now_ms(&self) -> f64 {
        1_700_000_000_000.0
    }
    async fn servers(&self) -> Vec<ServerSpec> {
        ["noevia", "remote"]
            .iter()
            .map(|id| ServerSpec {
                id: (*id).to_owned(),
                url: format!("http://127.0.0.1:9/{id}"),
                auth: if *id == "noevia" { "internal" } else { "none" }.to_owned(),
                directory: false,
                title: None,
                added_by: None,
                token_env: None,
            })
            .collect()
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
        Some("qa-synthetic-token".into())
    }
    async fn url_public(&self, _: &str) -> bool {
        true
    }
    async fn inapp_write(
        &self,
        _: &str,
        _: Option<&str>,
        _: &str,
        _: &JValue,
        _: Option<&str>,
        _: bool,
    ) -> Option<JValue> {
        self.hooks.lock().unwrap().push("write");
        None
    }
    async fn inapp_read(
        &self,
        _: &str,
        _: Option<&str>,
        _: &str,
        _: &JValue,
    ) -> Option<JValue> {
        self.hooks.lock().unwrap().push("read");
        self.read.clone()
    }
    async fn inapp_search(
        &self,
        uid: &str,
        pid: Option<&str>,
        name: &str,
        _: &JValue,
        versions: Option<&Versions>,
    ) -> Option<JValue> {
        self.hooks.lock().unwrap().push("search");
        self.asked.lock().unwrap().push((
            uid.to_owned(),
            pid.map(str::to_owned),
            name.to_owned(),
            versions.cloned(),
        ));
        self.search.clone()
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
        Ok(text_result("from the server"))
    }
}

fn versions() -> Versions {
    [
        ("qa.md".to_owned(), Some("v2".to_owned())),
        ("qa-gone.md".to_owned(), None),
    ]
    .into_iter()
    .collect()
}

fn request(server: &str, versions: Option<Versions>) -> Request {
    Request {
        user: USER.into(),
        workspace_user: Some(USER.into()),
        server: server.into(),
        name: "project_search".into(),
        arguments: js_json::parse(r#"{"query":"QA"}"#).unwrap(),
        project: Some("qa-p".into()),
        edit_target: None,
        write: false,
        nextcloud: None,
        search_versions: versions,
    }
}

#[tokio::test]
async fn the_front_answers_an_in_app_search_after_the_other_hooks() {
    let limits = Mutex::new(RateLimit::default());
    let native = Fake::new(None, Some(text_result("[from qa.md] QA")));
    let a = execute(&native, &limits, &request("noevia", Some(versions()))).await;
    assert_eq!(a.text, "[from qa.md] QA");
    // A successful result's text goes on to core's reducer, as the server's would.
    assert!(a.reduce);
    assert!(native.called.lock().unwrap().is_empty(), "the server is not called");
    assert_eq!(
        native.hooks.lock().unwrap().clone(),
        vec!["write", "read", "search"]
    );
    assert_eq!(
        native.asked.lock().unwrap().clone(),
        vec![(
            USER.to_owned(),
            Some("qa-p".to_owned()),
            "project_search".to_owned(),
            Some(versions())
        )]
    );
}

#[tokio::test]
async fn none_calls_the_server_and_other_servers_are_never_asked() {
    let limits = Mutex::new(RateLimit::default());
    let core = Fake::new(None, None);
    let a = execute(&core, &limits, &request("noevia", None)).await;
    assert_eq!(a.text, "from the server");
    assert_eq!(core.asked.lock().unwrap()[0].3, None, "no versions passed on");
    assert_eq!(
        core.called.lock().unwrap().clone(),
        vec!["noevia:project_search".to_owned()]
    );
    let other = Fake::new(None, Some(text_result("never")));
    let a = execute(&other, &limits, &request("remote", Some(versions()))).await;
    assert_eq!(a.text, "from the server");
    assert!(other.hooks.lock().unwrap().is_empty());
    assert_eq!(
        other.called.lock().unwrap().clone(),
        vec!["remote:project_search".to_owned()]
    );
}

#[tokio::test]
async fn a_read_hook_answer_is_never_asked_again() {
    let limits = Mutex::new(RateLimit::default());
    let read = Fake::new(Some(text_result("read")), Some(text_result("searched")));
    let a = execute(&read, &limits, &request("noevia", Some(versions()))).await;
    assert_eq!(a.text, "read");
    assert_eq!(read.hooks.lock().unwrap().clone(), vec!["write", "read"]);
}

#[tokio::test]
async fn an_error_result_reads_as_the_servers_would() {
    let limits = Mutex::new(RateLimit::default());
    let mut refused = text_result("ERROR: a query is required");
    if let JValue::Obj(items) = &mut refused {
        items.push(("isError".to_owned(), JValue::Bool(true)));
    }
    let native = Fake::new(None, Some(refused));
    let a = execute(&native, &limits, &request("noevia", Some(Versions::new()))).await;
    assert_eq!(a.text, "ERROR from tool: ERROR: a query is required");
    assert!(native.called.lock().unwrap().is_empty());
}

#[test]
fn from_json_reads_search_versions() {
    let base = r#""server":"noevia","name":"project_search","user":"u","arguments":{"query":"q"}"#;
    let parse = |extra: &str| {
        let body = js_json::parse(&format!("{{{base}{extra}}}")).unwrap();
        Request::from_json(&body)
    };
    assert_eq!(parse("").unwrap().search_versions, None);
    assert_eq!(parse(r#","searchVersions":null"#).unwrap().search_versions, None);
    assert_eq!(
        parse(r#","searchVersions":{}"#).unwrap().search_versions,
        Some(Versions::new())
    );
    assert_eq!(
        parse(r#","searchVersions":{"qa.md":"v2","qa-gone.md":null}"#)
            .unwrap()
            .search_versions,
        Some(versions())
    );
    for bad in [
        r#","searchVersions":[]"#,
        r#","searchVersions":"v""#,
        r#","searchVersions":{"qa.md":1}"#,
        r#","searchVersions":{"qa.md":{}}"#,
    ] {
        assert_eq!(parse(bad), Err("invalid searchVersions"), "{bad}");
    }
}
