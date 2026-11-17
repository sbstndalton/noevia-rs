//! Track R14 step 6: the front's MCP call path asks `Backend::inapp_write` for a call to the
//! in-process server, with the token's account, project and edit pin and the write flag, and uses
//! its result in place of the server's; `None` asks track R13's in-app read answer, then the server as
//! before, and other servers are never asked.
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
use std::sync::Mutex;
use tool_rate_limit::RateLimit;

type Asked = (String, Option<String>, String, Option<String>, bool);

struct Fake {
    answer: Option<JValue>,
    asked: Mutex<Vec<Asked>>,
    called: Mutex<Vec<String>>,
}

fn text_result(text: &str) -> JValue {
    js_json::parse(&format!(
        r#"{{"content":[{{"type":"text","text":"{text}"}}]}}"#
    ))
    .unwrap()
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
        uid: &str,
        pid: Option<&str>,
        name: &str,
        _: &JValue,
        target: Option<&str>,
        write: bool,
    ) -> Option<JValue> {
        self.asked.lock().unwrap().push((
            uid.to_owned(),
            pid.map(str::to_owned),
            name.to_owned(),
            target.map(str::to_owned),
            write,
        ));
        self.answer.clone()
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

fn request(server: &str, name: &str, write: bool, target: Option<&str>) -> Request {
    Request {
        // noevia#2848: the request's own user differs from the workspace's, so the hooks are shown to
        // get the workspace account.
        user: "bbbbbbbb-bbbb-4ccc-8ddd-eeeeeeeeeeee".into(),
        workspace_user: Some("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee".into()),
        server: server.into(),
        name: name.into(),
        arguments: js_json::parse(r#"{"name":"qa.md","text":"QA"}"#).unwrap(),
        project: Some("qa-p".into()),
        edit_target: target.map(str::to_owned),
        write,
        nextcloud: None,
        search_versions: None,
    }
}

#[tokio::test]
async fn the_front_answers_an_in_app_write_and_otherwise_the_server_does() {
    let limits = Mutex::new(RateLimit::default());
    let native = Fake {
        answer: Some(text_result("Created \\\"qa.md\\\" (2 chars).")),
        asked: Mutex::new(Vec::new()),
        called: Mutex::new(Vec::new()),
    };
    let a = execute(
        &native,
        &limits,
        &request("noevia", "project_append_file", true, Some("pin")),
    )
    .await;
    assert!(a.text.contains("Created"), "{}", a.text);
    assert!(
        native.called.lock().unwrap().is_empty(),
        "the server is not called"
    );
    assert_eq!(
        native.asked.lock().unwrap().clone(),
        vec![(
            "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee".to_owned(),
            Some("qa-p".to_owned()),
            "project_append_file".to_owned(),
            Some("pin".to_owned()),
            true
        )]
    );
    // Another server is never asked.
    execute(
        &native,
        &limits,
        &request("remote", "project_append_file", true, None),
    )
    .await;
    assert_eq!(native.asked.lock().unwrap().len(), 1);
    assert_eq!(
        native.called.lock().unwrap().clone(),
        vec!["remote:project_append_file".to_owned()]
    );
    // `None`: the in-process server answers as before.
    let core = Fake {
        answer: None,
        asked: Mutex::new(Vec::new()),
        called: Mutex::new(Vec::new()),
    };
    let a = execute(
        &core,
        &limits,
        &request("noevia", "project_create_file", true, None),
    )
    .await;
    assert!(a.text.contains("from the server"), "{}", a.text);
    assert_eq!(
        core.called.lock().unwrap().clone(),
        vec!["noevia:project_create_file".to_owned()]
    );
    // A call without write approval carries no pin; one without a workspace is never the front's.
    let quiet = Fake {
        answer: None,
        asked: Mutex::new(Vec::new()),
        called: Mutex::new(Vec::new()),
    };
    execute(
        &quiet,
        &limits,
        &request("noevia", "project_append_file", false, Some("pin")),
    )
    .await;
    assert_eq!(quiet.asked.lock().unwrap()[0].3, None);
    assert!(!quiet.asked.lock().unwrap()[0].4);
    let mut nobody = request("noevia", "project_append_file", true, Some("pin"));
    nobody.workspace_user = Some(String::new());
    execute(&quiet, &limits, &nobody).await;
    assert_eq!(quiet.asked.lock().unwrap().len(), 1);
}

/// Both in-app hooks (R14's writes, R13's reads): the write answer is asked first, the read answer
/// only when the write one declines, and the in-process server only when both do; a call is never
/// answered twice.
struct Both {
    log: Mutex<Vec<String>>,
    /// The account each hook was asked for.
    uids: Mutex<Vec<String>>,
}

impl Backend for Both {
    fn now_ms(&self) -> f64 {
        1_700_000_000_000.0
    }
    async fn servers(&self) -> Vec<ServerSpec> {
        Fake {
            answer: None,
            asked: Mutex::new(Vec::new()),
            called: Mutex::new(Vec::new()),
        }
        .servers()
        .await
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
        uid: &str,
        _: Option<&str>,
        name: &str,
        _: &JValue,
        _: Option<&str>,
        write: bool,
    ) -> Option<JValue> {
        self.uids.lock().unwrap().push(uid.to_owned());
        self.log.lock().unwrap().push(format!("write:{name}"));
        (write
            && matches!(
                name,
                "project_create_file" | "project_append_file" | "project_replace_text"
            ))
        .then(|| text_result("written by the front"))
    }
    async fn inapp_read(
        &self,
        uid: &str,
        _: Option<&str>,
        name: &str,
        _: &JValue,
    ) -> Option<JValue> {
        self.uids.lock().unwrap().push(uid.to_owned());
        self.log.lock().unwrap().push(format!("read:{name}"));
        matches!(name, "project_list_files" | "project_read_file")
            .then(|| text_result("read by the front"))
    }
    async fn call(
        &self,
        server: &ServerSpec,
        _: &[(String, String)],
        name: &str,
        _: &JValue,
    ) -> Result<JValue, Failed> {
        self.log
            .lock()
            .unwrap()
            .push(format!("server:{}:{name}", server.id));
        Ok(text_result("from the server"))
    }
}

#[tokio::test]
async fn the_write_hook_is_asked_first_then_the_read_hook_then_the_server() {
    let limits = Mutex::new(RateLimit::default());
    for (server, name, write, text, log) in [
        (
            "noevia",
            "project_append_file",
            true,
            "written by the front",
            vec!["write:project_append_file"],
        ),
        (
            "noevia",
            "project_read_file",
            false,
            "read by the front",
            vec!["write:project_read_file", "read:project_read_file"],
        ),
        (
            "noevia",
            "project_search",
            false,
            "from the server",
            vec![
                "write:project_search",
                "read:project_search",
                "server:noevia:project_search",
            ],
        ),
        // noevia#2848: another server's call never reaches either hook.
        (
            "remote",
            "project_read_file",
            false,
            "from the server",
            vec!["server:remote:project_read_file"],
        ),
    ] {
        let b = Both {
            log: Mutex::new(Vec::new()),
            uids: Mutex::new(Vec::new()),
        };
        let a = execute(&b, &limits, &request(server, name, write, None)).await;
        assert!(a.text.contains(text), "{name}: {}", a.text);
        assert_eq!(b.log.lock().unwrap().clone(), log, "{name}");
        assert!(
            b.uids
                .lock()
                .unwrap()
                .iter()
                .all(|u| u == "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee"),
            "{name}: the workspace account"
        );
    }
}
