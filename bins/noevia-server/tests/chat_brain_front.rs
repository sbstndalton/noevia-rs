//! The front's chat brain executor (`NOEVIA_RUST_CHAT_BRAIN=1`): the facts contract, the native
//! account reads, and whole builds over a fake core facts source and a fake engine on a socket.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use chat_mirror_sched::{BoxFut, BrainExecutor, Log};
use js_json::JValue;
use noevia_server::chat_brain_front::{
    default_engine_from, find_chat, parse_facts, read_history, read_tombstones, BuilderFacts, Engine,
    Facts, FactsSource, FrontBrain, Gates, Switch, WithGates,
};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const U: &str = "11111111-2222-4333-8444-555555555555";
const REPLY: &str = r#"{"brain_schema":1,"summary":"Planning a synthetic QA garden shed.","decisions":["Use untreated timber"],"facts":["The plot is 3 by 4 metres"],"open_questions":["Is a permit needed?"],"entities":["Garden shed"]}"#;

fn parse(text: &str) -> JValue {
    js_json::parse(text).unwrap()
}

fn user_dir(root: &Path) -> PathBuf {
    let dir = root.join("users").join(U);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn the_switch_is_on_for_exactly_one_and_refuses_what_it_cannot_read() {
    assert_eq!(Switch::parse(Some("1")), Ok(Switch::On));
    assert_eq!(Switch::parse(Some(" 1")), Ok(Switch::On));
    for v in [None, Some(""), Some("0")] {
        assert_eq!(Switch::parse(v), Ok(Switch::Off), "{v:?}");
    }
    for v in ["true", "on", "yes", "01"] {
        assert!(Switch::parse(Some(v)).unwrap_err().contains("NOEVIA_RUST_CHAT_BRAIN"), "{v:?}");
    }
    assert!(!Switch::default().on());
}

#[test]
fn facts_replies_are_read_strictly() {
    let full = br#"{"enabled":true,"builder":{"enabled":true,"model":" qa-reasoner ","loadedModel":"qa-answer","keep":["qa-reasoner"],"loadRefusal":false,"engine":{"baseUrl":"http://127.0.0.1:1/v1/","jsonSchemaParam":true,"headers":{"Authorization":"Bearer qa"}}}}"#;
    let f = parse_facts(full, true).unwrap();
    assert!(f.enabled);
    let b = f.builder.unwrap();
    assert_eq!(b.model, " qa-reasoner ");
    assert_eq!(b.loaded_model.as_deref(), Some("qa-answer"));
    assert_eq!(b.keep, Ok(vec!["qa-reasoner".to_string()]));
    assert_eq!(b.load_refusal, Some(false));
    let e = b.engine.unwrap();
    assert_eq!(e.base_url.as_deref(), Some("http://127.0.0.1:1/v1/"));
    assert!(e.json_schema_param);
    assert_eq!(e.headers, vec![("Authorization".to_string(), "Bearer qa".to_string())]);
    assert!(!format!("{e:?}").contains("Bearer"), "Debug never prints a header value");

    // The re-check reads only the gate.
    assert_eq!(
        parse_facts(br#"{"enabled":false}"#, false),
        Some(Facts { enabled: false, builder: None })
    );
    // keepError is the keep list's throw; no guard and no engine are allowed.
    let f = parse_facts(
        br#"{"enabled":true,"builder":{"enabled":true,"model":"m","loadedModel":null,"keepError":"rerank settings unreadable","loadRefusal":null,"engine":null}}"#,
        true,
    )
    .unwrap();
    let b = f.builder.unwrap();
    assert_eq!(b.keep, Err("rerank settings unreadable".to_string()));
    assert_eq!(b.load_refusal, None);
    assert_eq!(b.engine, None);

    // Anything else is a thrown dependency, never a guessed flag.
    for bad in [
        &b""[..],
        b"null",
        b"[]",
        b"{}",
        br#"{"enabled":"true"}"#,
        br#"{"enabled":1}"#,
        br#"{"enabled":true}"#, // the build phase needs the builder facts
        br#"{"enabled":true,"builder":{"enabled":"yes","model":"m","keep":[]}}"#,
        br#"{"enabled":true,"builder":{"enabled":true,"model":7,"keep":[]}}"#,
        br#"{"enabled":true,"builder":{"enabled":true,"model":"m"}}"#,
        br#"{"enabled":true,"builder":{"enabled":true,"model":"m","keep":[1]}}"#,
        br#"{"enabled":true,"builder":{"enabled":true,"model":"m","keep":[],"loadRefusal":"no"}}"#,
        br#"{"enabled":true,"builder":{"enabled":true,"model":"m","keep":[],"engine":{"headers":{"x":1}}}}"#,
        br#"{"enabled":true,"builder":{"enabled":true,"model":"m","keep":[],"engine":{"jsonSchemaParam":"true"}}}"#,
        br#"{"enabled":true,"builder":{"enabled":true,"model":"m","keep":[],"engine":"http://x"}}"#,
        b"\xff",
    ] {
        assert_eq!(parse_facts(bad, true), None, "{}", String::from_utf8_lossy(bad));
    }
}

#[test]
fn the_chat_is_found_in_free_chats_then_in_non_internal_projects() {
    let root = tempfile::tempdir().unwrap();
    let dir = user_dir(root.path());
    assert_eq!(find_chat(&dir, "c1").unwrap(), None, "no lists at all");
    std::fs::write(
        dir.join("free-chats.json"),
        r#"[null,7,{"id":1},{"id":"c1","title":"QA free","updatedAt":5}]"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("projects.json"),
        r#"{"projects":[{"id":"cowork-diary-extras","chats":[{"id":"c2","title":"internal"}]},{"id":"cowork-chat-context-x","chats":[{"id":"c2"}]},{"id":"p1","chats":[{"id":"c2","title":"QA project"}]},{"id":"p2"}]}"#,
    )
    .unwrap();
    assert_eq!(find_chat(&dir, "c1").unwrap().unwrap().get("title").as_str(), Some("QA free"));
    assert_eq!(
        find_chat(&dir, "c2").unwrap().unwrap().get("title").as_str(),
        Some("QA project"),
        "internal projects are skipped"
    );
    assert_eq!(find_chat(&dir, "1").unwrap(), None, "ids match strictly");
    assert_eq!(find_chat(&dir, "c9").unwrap(), None);
    std::fs::write(dir.join("projects.json"), r#"{"projects":[{"name":"no id"}]}"#).unwrap();
    assert!(find_chat(&dir, "c9").is_err(), "internalProject throws on a project without an id");
}

#[test]
fn tombstones_and_history_read_as_core_reads_them() {
    let root = tempfile::tempdir().unwrap();
    let dir = user_dir(root.path());
    assert!(read_tombstones(&dir).unwrap().is_empty());
    std::fs::write(dir.join("deleted-chats.json"), r#"["c1",2,null,"c-2"]"#).unwrap();
    let t = read_tombstones(&dir).unwrap();
    assert_eq!(t.len(), 2);
    assert!(t.contains("c1") && t.contains("c-2"));
    std::fs::write(dir.join("deleted-chats.json"), b"[\"c1\",\"x\xff\"]").unwrap();
    assert!(
        read_tombstones(&dir).unwrap().contains("c1"),
        "invalid UTF-8 is read lossily, as readFileSync does"
    );
    std::fs::write(dir.join("deleted-chats.json"), r#"{"c1":true}"#).unwrap();
    assert!(read_tombstones(&dir).unwrap().is_empty(), "not an array");
    std::fs::write(dir.join("deleted-chats.json"), "not json").unwrap();
    assert!(read_tombstones(&dir).unwrap().is_empty());
    // Council p26-1: a lone surrogate in one entry keeps the others (JSON.parse reads it), and text this port
    // cannot hold fails closed (#811) instead of an empty set.
    std::fs::write(dir.join("deleted-chats.json"), r#"["c1","qa-\ud800"]"#).unwrap();
    let t = read_tombstones(&dir).unwrap();
    assert!(t.contains("c1"), "{t:?}");
    assert!(t.contains("qa-\u{10f800}"), "{t:?}");
    std::fs::write(dir.join("deleted-chats.json"), "[\"c1\",\"qa-\u{10f800}\"]").unwrap();
    assert!(read_tombstones(&dir).is_err());

    assert_eq!(read_history(&dir, "c1"), JValue::Arr(Vec::new()), "missing");
    std::fs::write(
        dir.join("history-c1.json"),
        r#"{"history":[{"role":"user","content":"QA question"}]}"#,
    )
    .unwrap();
    assert_eq!(
        read_history(&dir, "c1"),
        parse(r#"[{"role":"user","content":"QA question"}]"#)
    );
    std::fs::write(dir.join("history-c1.json"), r#"{"history":0}"#).unwrap();
    assert_eq!(read_history(&dir, "c1"), JValue::Arr(Vec::new()), "`|| []`");
}

/// A fake core: the build-phase facts, then the re-check's gate (in order), and the decision lines.
struct FakeCore {
    build: Result<Facts, String>,
    recheck: Mutex<Vec<Result<bool, String>>>,
    calls: Mutex<Vec<String>>,
    lines: Mutex<Vec<JValue>>,
    /// Runs at the re-check (e.g. a delete while the model was answering).
    at_recheck: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl FakeCore {
    fn new(build: Result<Facts, String>, recheck: Vec<Result<bool, String>>) -> Arc<FakeCore> {
        Arc::new(FakeCore {
            build,
            recheck: Mutex::new(recheck),
            calls: Mutex::new(Vec::new()),
            lines: Mutex::new(Vec::new()),
            at_recheck: Mutex::new(None),
        })
    }
}

struct Shared(Arc<FakeCore>);

impl FactsSource for Shared {
    fn facts(&self, user: &str, chat: &str, build: bool) -> BoxFut<Result<Facts, String>> {
        let core = Arc::clone(&self.0);
        core.calls
            .lock()
            .unwrap()
            .push(format!("{} {user} {chat}", if build { "build" } else { "recheck" }));
        Box::pin(async move {
            if build {
                return core.build.clone();
            }
            if let Some(f) = core.at_recheck.lock().unwrap().take() {
                f();
            }
            let next = core.recheck.lock().unwrap().remove(0);
            next.map(|enabled| Facts { enabled, builder: None })
        })
    }

    fn decisions(&self, lines: Vec<JValue>) -> BoxFut<()> {
        let core = Arc::clone(&self.0);
        Box::pin(async move { core.lines.lock().unwrap().extend(lines) })
    }
}

#[derive(Default)]
struct Lines(Mutex<Vec<String>>);

impl Log for Lines {
    fn line(&self, text: &str) {
        self.0.lock().unwrap().push(text.to_string());
    }
}

/// One request the fake engine saw: the head (lower-cased) and the body.
type Seen = Arc<Mutex<Vec<(String, String)>>>;

/// A one-connection-at-a-time HTTP/1.1 engine answering every POST with `status` and `body`.
async fn engine(status: u16, body: &'static str) -> (String, Seen) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen: Seen = Arc::default();
    let record = Arc::clone(&seen);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let (head, len) = loop {
                let n = sock.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    break (String::new(), 0);
                }
                buf.extend_from_slice(&chunk[..n]);
                if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..end]).to_lowercase();
                    let len = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    buf.drain(..end + 4);
                    break (head, len);
                }
            };
            while buf.len() < len {
                let n = sock.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            record
                .lock()
                .unwrap()
                .push((head, String::from_utf8_lossy(&buf).to_string()));
            let reply = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(reply.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });
    (format!("http://{addr}/v1/"), seen)
}

fn completion_body() -> &'static str {
    // The engine's chat/completions reply carrying the brain JSON as the message content.
    Box::leak(
        format!(
            r#"{{"choices":[{{"message":{{"role":"assistant","content":{}}}}}]}}"#,
            js_json::stringify(&JValue::Str(REPLY.to_string())).unwrap()
        )
        .into_boxed_str(),
    )
}

fn build_facts(base_url: &str, json_schema_param: bool) -> Facts {
    Facts {
        enabled: true,
        builder: Some(BuilderFacts {
            enabled: true,
            model: "qa-reasoner".to_string(),
            loaded_model: Some("qa-reasoner".to_string()),
            keep: Ok(Vec::new()),
            load_refusal: None,
            engine: Some(Engine {
                base_url: Some(base_url.to_string()),
                json_schema_param,
                headers: vec![("Authorization".to_string(), "Bearer qa-token".to_string())],
            }),
        }),
    }
}

/// An account with one free chat and its transcript.
fn account(root: &Path) -> PathBuf {
    let dir = user_dir(root);
    std::fs::write(
        dir.join("free-chats.json"),
        r#"[{"id":"c1","title":"QA shed","updatedAt":10}]"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("history-c1.json"),
        r#"{"history":[{"role":"user","content":"QA: plan a garden shed"},{"role":"assistant","content":"QA: use untreated timber"}]}"#,
    )
    .unwrap();
    dir
}

fn front(core: &Arc<FakeCore>, root: &Path) -> (FrontBrain<Shared>, Arc<Lines>) {
    let log = Arc::new(Lines::default());
    let brain = FrontBrain::with_facts(Shared(Arc::clone(core)), root.to_path_buf(), log.clone());
    (brain, log)
}

#[tokio::test]
async fn a_build_reads_facts_calls_the_engine_writes_the_brain_and_reports_its_lines() {
    let root = tempfile::tempdir().unwrap();
    let dir = account(root.path());
    let (url, seen) = engine(200, completion_body()).await;
    let core = FakeCore::new(Ok(build_facts(&url, true)), vec![Ok(true)]);
    let (brain, _log) = front(&core, root.path());

    assert_eq!(BrainExecutor::run(&brain, U, "c1").await, "built");

    let record = server_projects::chat_brain::read_brain(&dir, "c1").expect("brain written");
    assert_eq!(record.source_updated_at, 10.0);
    assert_eq!(record.brain.summary, "Planning a synthetic QA garden shed.");
    assert_eq!(
        *core.calls.lock().unwrap(),
        vec![format!("build {U} c1"), format!("recheck {U} c1")]
    );
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "one constrained call, accepted");
    let (head, body) = &seen[0];
    assert!(head.starts_with("post /v1/chat/completions "), "{head}");
    assert!(head.contains("authorization: bearer qa-token"), "the row's own headers");
    assert!(head.contains("content-type: application/json"));
    let body = parse(body);
    assert_eq!(body.get("model").as_str(), Some("qa-reasoner"));
    assert_eq!(body.get("stream"), &JValue::Bool(false));
    assert!(body.get("response_format").truthy(), "jsonSchemaParam row: constrained");
    let lines = core.lines.lock().unwrap();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].get("event").as_str(), Some("brain.built"));

    // Built again with the same updatedAt: current, no facts beyond the gate, no engine call.
    drop(seen);
    drop(lines);
    assert_eq!(BrainExecutor::run(&brain, U, "c1").await, "current");
}

#[tokio::test]
async fn off_and_a_failed_facts_read_never_reach_the_engine() {
    let root = tempfile::tempdir().unwrap();
    let dir = account(root.path());
    let (url, seen) = engine(200, completion_body()).await;

    let mut off = build_facts(&url, true);
    off.enabled = false;
    let core = FakeCore::new(Ok(off), vec![]);
    let (brain, _) = front(&core, root.path());
    assert_eq!(BrainExecutor::run(&brain, U, "c1").await, "off");

    let core = FakeCore::new(Err("brain facts unavailable".to_string()), vec![]);
    let (brain, log) = front(&core, root.path());
    assert_eq!(BrainExecutor::run(&brain, U, "c1").await, "error");
    assert_eq!(
        *log.0.lock().unwrap(),
        vec!["chat-brain: build failed brain facts unavailable".to_string()]
    );

    // The builder's own switch off: `off`, and no decision line.
    let mut builder_off = build_facts(&url, true);
    if let Some(b) = builder_off.builder.as_mut() {
        b.enabled = false;
    }
    let core = FakeCore::new(Ok(builder_off), vec![]);
    let (brain, _) = front(&core, root.path());
    assert_eq!(BrainExecutor::run(&brain, U, "c1").await, "off");
    assert!(core.lines.lock().unwrap().is_empty());

    assert!(seen.lock().unwrap().is_empty());
    assert!(server_projects::chat_brain::read_brain(&dir, "c1").is_none());
}

#[tokio::test]
async fn the_recheck_after_the_model_call_stops_the_write() {
    let root = tempfile::tempdir().unwrap();
    let dir = account(root.path());
    let (url, seen) = engine(200, completion_body()).await;

    // Mirror switched off while the model answered.
    let core = FakeCore::new(Ok(build_facts(&url, false)), vec![Ok(false)]);
    let (brain, _) = front(&core, root.path());
    assert_eq!(BrainExecutor::run(&brain, U, "c1").await, "off");
    assert!(server_projects::chat_brain::read_brain(&dir, "c1").is_none());
    assert!(
        !parse(&seen.lock().unwrap()[0].1).get("response_format").truthy(),
        "a row without jsonSchemaParam is never constrained"
    );

    // The re-check read failing is the thrown dependency.
    let core = FakeCore::new(Ok(build_facts(&url, false)), vec![Err("down".to_string())]);
    let (brain, _) = front(&core, root.path());
    assert_eq!(BrainExecutor::run(&brain, U, "c1").await, "error");
    assert!(server_projects::chat_brain::read_brain(&dir, "c1").is_none());

    // #811: deleted (tombstoned) while the model answered: gone, nothing written.
    let core = FakeCore::new(Ok(build_facts(&url, false)), vec![Ok(true)]);
    let tomb = dir.join("deleted-chats.json");
    *core.at_recheck.lock().unwrap() = Some(Box::new(move || {
        std::fs::write(tomb, r#"["c1"]"#).unwrap();
    }));
    let (brain, _) = front(&core, root.path());
    assert_eq!(BrainExecutor::run(&brain, U, "c1").await, "gone");
    assert!(server_projects::chat_brain::read_brain(&dir, "c1").is_none());
}

#[tokio::test]
async fn an_engine_failure_is_the_builders_fallback_and_its_line_reaches_core() {
    let root = tempfile::tempdir().unwrap();
    account(root.path());
    let (url, _) = engine(500, r#"{"error":"qa"}"#).await;
    let core = FakeCore::new(Ok(build_facts(&url, false)), vec![]);
    let (brain, _) = front(&core, root.path());
    let reason = BrainExecutor::run(&brain, U, "c1").await;
    assert_eq!(reason, "error");
    assert_eq!(
        *core.calls.lock().unwrap(),
        vec![format!("build {U} c1")],
        "no re-check without a brain"
    );
    let lines = core.lines.lock().unwrap();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].get("event").as_str(), Some("brain.fallback"));
    assert_eq!(lines[0].get("reason").as_str(), Some("error"));
}

#[tokio::test]
async fn a_reasoner_off_the_keep_list_is_refused_by_budget_before_any_call() {
    let root = tempfile::tempdir().unwrap();
    account(root.path());
    let (url, seen) = engine(200, completion_body()).await;
    let mut facts = build_facts(&url, true);
    if let Some(b) = facts.builder.as_mut() {
        b.loaded_model = Some("qa-answer".to_string());
        b.keep = Ok(vec!["qa-other".to_string()]);
        b.load_refusal = Some(false);
    }
    let core = FakeCore::new(Ok(facts), vec![]);
    let (brain, _) = front(&core, root.path());
    assert_eq!(BrainExecutor::run(&brain, U, "c1").await, "budget");
    assert!(seen.lock().unwrap().is_empty());

    // On the keep list with a passing guard it is admitted.
    let mut facts = build_facts(&url, true);
    if let Some(b) = facts.builder.as_mut() {
        b.loaded_model = Some("qa-answer".to_string());
        b.keep = Ok(vec!["qa-reasoner".to_string()]);
        b.load_refusal = Some(false);
    }
    let core = FakeCore::new(Ok(facts), vec![Ok(true)]);
    let (brain, _) = front(&core, root.path());
    assert_eq!(BrainExecutor::run(&brain, U, "c1").await, "built");

    // The keep list's own throw is `error`, even for the answer model (core awaits it first).
    let fresh = tempfile::tempdir().unwrap();
    account(fresh.path());
    let mut facts = build_facts(&url, true);
    if let Some(b) = facts.builder.as_mut() {
        b.keep = Err("qa keep list failed".to_string());
    }
    let core = FakeCore::new(Ok(facts), vec![]);
    let (brain, _) = front(&core, fresh.path());
    assert_eq!(BrainExecutor::run(&brain, U, "c1").await, "error");
}

/// Council p26-1: gates answered by a table (the account store in tests/chat_brain_gates.rs).
struct TableGates {
    runner: Mutex<Vec<Result<bool, String>>>,
    builder: Result<bool, String>,
    model: Result<String, String>,
    asked: Mutex<Vec<&'static str>>,
}

impl TableGates {
    fn new(runner: Vec<Result<bool, String>>, builder: Result<bool, String>) -> Arc<TableGates> {
        Self::with_model(runner, builder, Ok("qa-reasoner".to_string()))
    }

    fn with_model(
        runner: Vec<Result<bool, String>>,
        builder: Result<bool, String>,
        model: Result<String, String>,
    ) -> Arc<TableGates> {
        Arc::new(TableGates {
            runner: Mutex::new(runner),
            builder,
            model,
            asked: Mutex::new(Vec::new()),
        })
    }
}

impl Gates for TableGates {
    fn runner(&self, _user: &str) -> Result<bool, String> {
        self.asked.lock().unwrap().push("runner");
        self.runner.lock().unwrap().remove(0)
    }
    fn builder(&self) -> Result<bool, String> {
        self.asked.lock().unwrap().push("builder");
        self.builder.clone()
    }
    fn reasoner_model(&self) -> Result<String, String> {
        self.asked.lock().unwrap().push("model");
        self.model.clone()
    }
}

#[tokio::test]
async fn gates_answered_here_ask_core_only_for_an_open_build() {
    let core = FakeCore::new(Ok(build_facts("http://127.0.0.1:1/v1/", true)), vec![]);
    // Re-check: the runner's gate alone, never core.
    let gates = TableGates::new(vec![Ok(true), Ok(false), Ok(false)], Ok(true));
    let with = WithGates::new(Shared(Arc::clone(&core)), gates.clone());
    let f = with.facts(U, "c1", false).await.unwrap();
    assert_eq!((f.enabled, f.builder.is_none()), (true, true));
    let f = with.facts(U, "c1", false).await.unwrap();
    assert!(!f.enabled);
    // A build whose gate is off: no core call, no builder facts.
    let f = with.facts(U, "c1", true).await.unwrap();
    assert_eq!((f.enabled, f.builder.is_none()), (false, true));
    assert!(core.calls.lock().unwrap().is_empty());
    assert_eq!(*gates.asked.lock().unwrap(), vec!["runner"; 3]);

    // An open build asks core once and puts this process's flags over core's (a stale core says off).
    let mut stale = build_facts("http://127.0.0.1:1/v1/", true);
    stale.enabled = false;
    if let Some(b) = stale.builder.as_mut() {
        b.enabled = true;
    }
    let core = FakeCore::new(Ok(stale), vec![]);
    let gates = TableGates::new(vec![Ok(true)], Ok(false));
    let with = WithGates::new(Shared(Arc::clone(&core)), gates.clone());
    let f = with.facts(U, "c1", true).await.unwrap();
    assert!(f.enabled);
    let b = f.builder.unwrap();
    assert!(!b.enabled, "the builder's gate is this process's");
    assert_eq!(b.model, "qa-reasoner", "the rest is core's");
    assert_eq!(*core.calls.lock().unwrap(), vec![format!("build {U} c1")]);
    assert_eq!(*gates.asked.lock().unwrap(), vec!["runner", "builder"], "no model() while off");

    // With the builder on, the reasoner model setting is this process's too (untrimmed: the builder trims).
    let core = FakeCore::new(Ok(build_facts("http://127.0.0.1:1/v1/", true)), vec![]);
    let gates = TableGates::with_model(vec![Ok(true)], Ok(true), Ok(" qa-native ".to_string()));
    let with = WithGates::new(Shared(Arc::clone(&core)), gates.clone());
    let b = with.facts(U, "c1", true).await.unwrap().builder.unwrap();
    assert_eq!((b.enabled, b.model.as_str()), (true, " qa-native "));
    assert_eq!(b.loaded_model.as_deref(), Some("qa-reasoner"), "still core's");
    assert_eq!(*gates.asked.lock().unwrap(), vec!["runner", "builder", "model"]);
    let with = WithGates::new(
        Shared(Arc::clone(&core)),
        TableGates::with_model(vec![Ok(true)], Ok(true), Err("framing settings".into())),
    );
    assert_eq!(with.facts(U, "c1", true).await.unwrap_err(), "framing settings");

    // A gate that throws is the facts read's error (the build reports `error`); core is not asked.
    let core = FakeCore::new(Ok(build_facts("http://127.0.0.1:1/v1/", true)), vec![]);
    let with = WithGates::new(
        Shared(Arc::clone(&core)),
        TableGates::new(vec![Err("feature context".into())], Ok(true)),
    );
    assert_eq!(with.facts(U, "c1", true).await.unwrap_err(), "feature context");
    assert!(core.calls.lock().unwrap().is_empty());
    let with = WithGates::new(
        Shared(Arc::clone(&core)),
        TableGates::new(vec![Ok(true)], Err("feature context".into())),
    );
    assert_eq!(with.facts(U, "c1", true).await.unwrap_err(), "feature context");

    // Decision lines still go to core.
    with.decisions(vec![parse(r#"{"event":"qa"}"#)]).await;
    assert_eq!(core.lines.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_whole_build_with_gates_here_rechecks_without_core() {
    let root = tempfile::tempdir().unwrap();
    let dir = account(root.path());
    let (url, seen) = engine(200, completion_body()).await;
    let core = FakeCore::new(Ok(build_facts(&url, true)), vec![]);
    let gates = TableGates::new(vec![Ok(true), Ok(true)], Ok(true));
    let log = Arc::new(Lines::default());
    let brain = FrontBrain::with_facts(
        WithGates::new(Shared(Arc::clone(&core)), gates.clone()),
        root.path().to_path_buf(),
        log,
    );
    assert_eq!(BrainExecutor::run(&brain, U, "c1").await, "built");
    assert!(server_projects::chat_brain::read_brain(&dir, "c1").is_some());
    assert_eq!(*core.calls.lock().unwrap(), vec![format!("build {U} c1")], "no recheck call");
    assert_eq!(
        *gates.asked.lock().unwrap(),
        vec!["runner", "builder", "model", "runner"]
    );
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert_eq!(core.lines.lock().unwrap().len(), 1, "the decision line reached core");

    // The gate turned off while the model answered: nothing written.
    let root = tempfile::tempdir().unwrap();
    let dir = account(root.path());
    let (url, _seen) = engine(200, completion_body()).await;
    let core = FakeCore::new(Ok(build_facts(&url, true)), vec![]);
    let gates = TableGates::new(vec![Ok(true), Ok(false)], Ok(true));
    let brain = FrontBrain::with_facts(
        WithGates::new(Shared(Arc::clone(&core)), gates),
        root.path().to_path_buf(),
        Arc::new(Lines::default()),
    );
    assert_eq!(BrainExecutor::run(&brain, U, "c1").await, "off");
    assert!(server_projects::chat_brain::read_brain(&dir, "c1").is_none());

    // Off from the start: "off", core never asked.
    let core = FakeCore::new(Ok(build_facts(&url, true)), vec![]);
    let brain = FrontBrain::with_facts(
        WithGates::new(Shared(Arc::clone(&core)), TableGates::new(vec![Ok(false)], Ok(true))),
        root.path().to_path_buf(),
        Arc::new(Lines::default()),
    );
    assert_eq!(BrainExecutor::run(&brain, U, "c1").await, "off");
    assert!(core.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn with_a_decision_log_the_lines_are_written_here_not_sent_to_core() {
    let root = tempfile::tempdir().unwrap();
    let core = FakeCore::new(Ok(build_facts("http://127.0.0.1:1/v1/", true)), vec![]);
    let log = chat_brain_run::decision_log::DecisionLog::with(
        root.path(),
        chat_brain_run::decision_log::FILE,
        chat_brain_run::decision_log::MAX_BYTES,
        Box::new(|| 0.0),
        None,
    );
    let with = WithGates::new(Shared(Arc::clone(&core)), TableGates::new(vec![], Ok(true))).with_log(log);
    with.decisions(vec![
        parse(r#"{"event":"brain.built","ms":3}"#),
        parse("7"),
        parse(r#"["qa"]"#),
    ])
    .await;
    assert!(core.lines.lock().unwrap().is_empty());
    let text = std::fs::read_to_string(root.path().join("system-one-decisions.jsonl")).unwrap();
    assert_eq!(
        text,
        "{\"at\":\"1970-01-01T00:00:00.000Z\",\"kind\":\"chat-brain\",\"event\":\"brain.built\",\"ms\":3}\n",
        "objects only, as core's /brain-decisions records them"
    );
}

/// Council p28-3: the engine row answered here from the environment (`default_engine_from`), over
/// whatever core says (a stale row, or none: core leaves it out when the front names it native).
#[tokio::test]
async fn the_engine_row_is_this_processs_own_over_cores() {
    let env_for = |url: &str, kind: &str| {
        let pairs = [
            ("INFERENCE_BASE_URL", url.to_string()),
            ("INFERENCE_API_KEY", "qa-native".to_string()),
            ("MODEL_MANAGER_KIND", kind.to_string()),
        ];
        move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone())
    };
    for (kind, constrained) in [("llamacpp", true), ("none", false)] {
        for core_engine in [true, false] {
            let root = tempfile::tempdir().unwrap();
            let dir = account(root.path());
            let (url, seen) = engine(200, completion_body()).await;
            // Core's row points nowhere and carries another token; or core left it out.
            let mut facts = build_facts("http://127.0.0.1:1/v1/", !constrained);
            if !core_engine {
                if let Some(b) = facts.builder.as_mut() {
                    b.engine = None;
                }
            }
            let core = FakeCore::new(Ok(facts), vec![]);
            let gates = TableGates::new(vec![Ok(true), Ok(true)], Ok(true));
            let native = default_engine_from(env_for(&url, kind));
            assert!(native.is_some());
            let brain = FrontBrain::with_facts(
                WithGates::new(Shared(Arc::clone(&core)), gates).with_engine(native),
                root.path().to_path_buf(),
                Arc::new(Lines::default()),
            );
            assert_eq!(BrainExecutor::run(&brain, U, "c1").await, "built", "{kind} {core_engine}");
            assert!(server_projects::chat_brain::read_brain(&dir, "c1").is_some());
            let seen = seen.lock().unwrap();
            assert_eq!(seen.len(), 1, "{kind} {core_engine}");
            let (head, body) = &seen[0];
            assert!(head.starts_with("post /v1/chat/completions "), "{head}");
            assert!(head.contains("authorization: bearer qa-native"), "{head}");
            assert!(!head.contains("qa-token"), "core's row is not used");
            assert!(head.contains("content-type: application/json"));
            assert_eq!(
                parse(body).get("response_format").truthy(),
                constrained,
                "kind {kind}: supportsJsonSchema of the deployment row"
            );
        }
    }

    // Without `with_engine` core's row stays (today's facts contract).
    let core = FakeCore::new(Ok(build_facts("http://127.0.0.1:1/v1/", true)), vec![]);
    let with = WithGates::new(Shared(Arc::clone(&core)), TableGates::new(vec![Ok(true)], Ok(true)));
    let b = with.facts(U, "c1", true).await.unwrap().builder.unwrap();
    assert_eq!(
        b.engine.unwrap().base_url.as_deref(),
        Some("http://127.0.0.1:1/v1/")
    );
    // With it, even core's re-check stays out (the engine is a build-phase fact only).
    let core = FakeCore::new(Ok(build_facts("http://127.0.0.1:1/v1/", true)), vec![]);
    let with = WithGates::new(Shared(Arc::clone(&core)), TableGates::new(vec![Ok(true)], Ok(true)))
        .with_engine(None);
    let f = with.facts(U, "c1", false).await.unwrap();
    assert!(f.builder.is_none());
    assert!(core.calls.lock().unwrap().is_empty());
}
