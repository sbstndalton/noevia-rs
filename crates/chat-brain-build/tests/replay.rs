//! Every row of tests/fixtures/chat-brain-build.v1.json, recorded from noevia-core's chat-brain.cjs
//! by tools/gen-fixtures.cjs, replayed through the port. Builder rows: the deps as data (the real
//! admission over an injected keep-alongside list and load guard, a fake engine): the outcome, every
//! engine call (model, messages, schema), every log entry (a clock stepping by 7) and every guard
//! call. Runner rows: a scripted builder and a recording store: the reason, the store operations in
//! order, what the builder was given and the log lines. The builder cases of core's
//! chat-brain.test.cjs are rows here (every fallback, the budget gate, the framed transcript, the
//! failed-reply rule of #2116, the #811 delete races).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::collections::HashSet;
use std::sync::Mutex;
use std::time::Duration;

use chat_brain_build::*;
use js_json::JValue;
use server_projects::chat_brain::{validate_brain, Brain, Record};

fn fixture() -> JValue {
    js_json::parse(include_str!("fixtures/chat-brain-build.v1.json")).expect("fixture JSON")
}

fn arr(v: &JValue) -> &[JValue] {
    match v {
        JValue::Arr(a) => a,
        other => panic!("not an array: {other:?}"),
    }
}

fn name(row: &JValue) -> String {
    row.get("name").as_str().unwrap_or("?").to_owned()
}

fn skip_of(code: &str) -> Skip {
    [
        Skip::Off,
        Skip::Empty,
        Skip::NoModel,
        Skip::Budget,
        Skip::Deadline,
        Skip::Error,
        Skip::InvalidJson,
        Skip::Schema,
    ]
    .into_iter()
    .find(|s| s.code() == code)
    .unwrap_or_else(|| panic!("unknown reason {code}"))
}

#[test]
fn sources_and_constants_match_the_recording() {
    let f = fixture();
    for (file, sha) in SOURCES {
        assert_eq!(f.get("sources").get(file).as_str(), Some(sha), "{file}");
    }
    let JValue::Obj(recorded) = f.get("sources") else {
        panic!("sources")
    };
    assert_eq!(recorded.len(), SOURCES.len());
    let c = f.get("constants");
    assert_eq!(
        c.get("DEFAULT_DEADLINE_MS").as_num(),
        Some(DEFAULT_DEADLINE_MS)
    );
    assert_eq!(
        c.get("MAX_TRANSCRIPT_CHARS").as_num(),
        Some(MAX_TRANSCRIPT_CHARS as f64)
    );
    assert_eq!(c.get("SYSTEM").as_str(), Some(SYSTEM));
    assert_eq!(c.get("BRAIN_JSON_SCHEMA"), &brain_json_schema());
}

// ── Builder rows ───────────────────────────────────────────────────────────────────────────────

struct Deps {
    row: JValue,
    t: Mutex<f64>,
    logs: Mutex<Vec<JValue>>,
    guards: Mutex<Vec<String>>,
    keeps: Mutex<usize>,
}

impl BuildDeps for Deps {
    fn enabled(&self) -> bool {
        self.row.get("enabled") == &JValue::Bool(true)
    }
    fn model(&self) -> String {
        self.row
            .get("model")
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }
    fn loaded_model(&self) -> Option<String> {
        self.row.get("loaded").as_str().map(str::to_owned)
    }
    fn deadline_ms(&self) -> f64 {
        self.row.get("deadlineMs").as_num().unwrap_or(0.0)
    }
    async fn keep_alongside(&self) -> Result<Option<Vec<String>>, String> {
        *self.keeps.lock().unwrap() += 1;
        match self.row.get("keep") {
            JValue::Str(s) if s == "throw" => Err("QA settings unreadable".into()),
            JValue::Arr(items) => Ok(Some(
                items
                    .iter()
                    .map(|m| m.as_str().unwrap().to_owned())
                    .collect(),
            )),
            _ => Ok(None),
        }
    }
    fn has_load_guard(&self) -> bool {
        self.row.get("guard").as_str() != Some("none")
    }
    async fn load_refusal(&self, model: String) -> Result<bool, ()> {
        self.guards.lock().unwrap().push(model);
        match self.row.get("guard").as_str() {
            Some("throw") => Err(()),
            Some("refuse") => Ok(true),
            _ => Ok(false),
        }
    }
    fn log(&self, entry: &JValue) {
        self.logs.lock().unwrap().push(entry.clone());
    }
    fn now(&self) -> f64 {
        let mut t = self.t.lock().unwrap();
        *t += 7.0;
        *t
    }
}

struct Engine {
    row: JValue,
    calls: Mutex<Vec<JValue>>,
}

impl Complete for Engine {
    async fn complete(
        &self,
        model: &str,
        messages: &JValue,
        schema: &JValue,
        _cancel: &Cancel,
        _deadline: Duration,
    ) -> Result<String, Failed> {
        let schema = if schema == &brain_json_schema() {
            JValue::Str("BRAIN_JSON_SCHEMA".into())
        } else {
            schema.clone()
        };
        self.calls.lock().unwrap().push(JValue::obj([
            ("model", JValue::Str(model.into())),
            ("messages", messages.clone()),
            ("schema", schema),
        ]));
        let engine = self.row.get("engine");
        if engine.get("hang") == &JValue::Bool(true) {
            std::future::pending::<()>().await;
        }
        if engine.get("error") == &JValue::Bool(true) {
            return Err(Failed::Error("QA engine down".into()));
        }
        Ok(engine.get("output").as_str().unwrap().to_owned())
    }
}

fn builder_for(row: &JValue) -> Builder<Deps, Engine> {
    Builder::new(
        Deps {
            row: row.clone(),
            t: Mutex::new(1000.0),
            logs: Mutex::new(Vec::new()),
            guards: Mutex::new(Vec::new()),
            keeps: Mutex::new(0),
        },
        Engine {
            row: row.clone(),
            calls: Mutex::new(Vec::new()),
        },
    )
}

#[tokio::test(start_paused = true)]
async fn builder_rows() {
    let f = fixture();
    let rows = arr(f.get("builder"));
    assert!(rows.len() >= 30, "every builder case is recorded");
    for row in rows {
        let n = name(row);
        let b = builder_for(row);
        let out = b.build(row.get("chat"), row.get("history")).await;
        let want = row.get("outcome");
        match &out {
            Ok(brain) => {
                assert_eq!(want.get("ok"), &JValue::Bool(true), "{n}: {out:?}");
                assert_eq!(&brain.to_json(), want.get("brain"), "{n}");
            }
            Err(skip) => assert_eq!(want.get("reason").as_str(), Some(skip.code()), "{n}"),
        }
        let calls = std::mem::take(&mut *b.engine().calls.lock().unwrap());
        assert_eq!(&JValue::Arr(calls), row.get("calls"), "{n}: calls");
        let logs = std::mem::take(&mut *b.deps().logs.lock().unwrap());
        assert_eq!(&JValue::Arr(logs), row.get("logs"), "{n}: logs");
        let guards: Vec<JValue> = b
            .deps()
            .guards
            .lock()
            .unwrap()
            .iter()
            .map(|m| JValue::Str(m.clone()))
            .collect();
        assert_eq!(&JValue::Arr(guards), row.get("guards"), "{n}: guards");
        // Node reads the keep-alongside list once per admission it asks for.
        assert_eq!(
            *b.deps().keeps.lock().unwrap(),
            arr(row.get("admits")).len(),
            "{n}: admissions"
        );
        for admit in arr(row.get("admits")) {
            let loaded = row.get("loaded").as_str().filter(|m| !m.is_empty());
            assert_eq!(admit.get("answerModel").as_str(), loaded, "{n}");
            assert_eq!(
                admit.get("answerIsLocal"),
                &JValue::Bool(loaded.is_some()),
                "{n}"
            );
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_zero_deadline_is_the_thirty_second_default() {
    let f = fixture();
    let mut row = arr(f.get("builder"))
        .iter()
        .find(|r| name(r) == "deadline: the engine never answers")
        .unwrap()
        .clone();
    if let JValue::Obj(pairs) = &mut row {
        for (k, v) in pairs.iter_mut() {
            if k == "deadlineMs" {
                *v = JValue::Num(0.0);
            }
        }
    }
    let b = builder_for(&row);
    let start = tokio::time::Instant::now();
    let out = b.build(row.get("chat"), row.get("history")).await;
    assert_eq!(out, Err(Skip::Deadline));
    assert_eq!(start.elapsed(), Duration::from_millis(30000));
}

#[test]
fn the_deadline_follows_node() {
    assert_eq!(deadline(f64::NAN), Duration::from_millis(30000));
    assert_eq!(deadline(0.0), Duration::from_millis(30000));
    assert_eq!(deadline(-5.0), Duration::from_millis(100));
    assert_eq!(deadline(50.0), Duration::from_millis(100));
    assert_eq!(deadline(1500.0), Duration::from_millis(1500));
    // setTimeout: a delay above 2^31 - 1 ms fires after 1 ms.
    assert_eq!(deadline(f64::INFINITY), Duration::from_millis(1));
}

// ── Runner rows ────────────────────────────────────────────────────────────────────────────────

struct State {
    chats: JValue,
    deleted: HashSet<String>,
    enabled_calls: usize,
    ops: Vec<JValue>,
    built: Vec<JValue>,
    logs: Vec<String>,
}

struct RDeps<'a> {
    row: &'a JValue,
    history: JValue,
    st: &'a Mutex<State>,
}

fn throws(row: &JValue, what: &str) -> bool {
    row.get("throws").as_str() == Some(what)
}

impl RunnerDeps for RDeps<'_> {
    fn enabled(&self, _user: &str) -> Result<bool, String> {
        let mut st = self.st.lock().unwrap();
        let answers = arr(self.row.get("enabled"));
        let i = st.enabled_calls.min(answers.len() - 1);
        st.enabled_calls += 1;
        Ok(answers[i] == JValue::Bool(true))
    }
    fn chat(&self, _user: &str, chat: &str) -> Result<Option<JValue>, String> {
        if throws(self.row, "chat") {
            return Err("QA lists unreadable".into());
        }
        let st = self.st.lock().unwrap();
        Ok(Some(st.chats.get(chat).clone()).filter(|c| c.is_object()))
    }
    fn read_history(&self, _user: &str, _chat: &str) -> Result<JValue, String> {
        if throws(self.row, "readHistory") {
            return Err("QA disk".into());
        }
        Ok(self.history.clone())
    }
    fn deleted(&self, _user: &str, chat: &str) -> Result<bool, String> {
        Ok(self.st.lock().unwrap().deleted.contains(chat))
    }
    fn log(&self, line: &str) {
        self.st.lock().unwrap().logs.push(line.to_owned());
    }
    fn now(&self) -> f64 {
        99.0
    }
}

fn op(parts: &[&str]) -> Vec<JValue> {
    parts.iter().map(|p| JValue::Str((*p).into())).collect()
}

struct RStore<'a> {
    row: &'a JValue,
    good: Brain,
    st: &'a Mutex<State>,
}

impl Store for RStore<'_> {
    fn read(&self, user: &str, chat: &str) -> Result<Option<Record>, String> {
        self.st
            .lock()
            .unwrap()
            .ops
            .push(JValue::Arr(op(&["read", user, chat])));
        if throws(self.row, "read") {
            return Err("QA read".into());
        }
        let r = self.row.get("stored").get(chat);
        Ok(r.is_object().then(|| Record {
            brain: self.good.clone(),
            chat_id: chat.to_owned(),
            source_updated_at: r.get("sourceUpdatedAt").as_num().unwrap(),
            built_at: 1.0,
        }))
    }
    fn write(
        &self,
        user: &str,
        chat: &str,
        brain: &Brain,
        source_updated_at: f64,
        built_at: f64,
    ) -> Result<(), String> {
        let mut parts = op(&["write", user, chat]);
        parts.push(JValue::obj([
            ("brain", brain.to_json()),
            ("sourceUpdatedAt", JValue::Num(source_updated_at)),
            ("builtAt", JValue::Num(built_at)),
        ]));
        self.st.lock().unwrap().ops.push(JValue::Arr(parts));
        if throws(self.row, "write") {
            return Err("brain record too large".into());
        }
        Ok(())
    }
    fn remove(&self, user: &str, chat: &str) -> Result<(), String> {
        self.st
            .lock()
            .unwrap()
            .ops
            .push(JValue::Arr(op(&["remove", user, chat])));
        Ok(())
    }
}

struct Scripted<'a> {
    row: &'a JValue,
    st: &'a Mutex<State>,
}

impl Build for Scripted<'_> {
    async fn build(&self, chat: &JValue, history: &JValue) -> Result<Brain, Skip> {
        let mut st = self.st.lock().unwrap();
        st.built.push(JValue::obj([
            ("chat", chat.clone()),
            ("history", history.clone()),
        ]));
        let id = self.row.get("chatId").as_str().unwrap().to_owned();
        if let Some(during) = self.row.get("during").as_str() {
            if let JValue::Obj(pairs) = &mut st.chats {
                pairs.retain(|(k, _)| k != &id);
            }
            if during == "tombstone" {
                st.deleted.insert(id);
            }
        }
        let result = self.row.get("result");
        if result.get("ok") == &JValue::Bool(true) {
            Ok(validate_brain(result.get("brain")).unwrap())
        } else {
            Err(skip_of(result.get("reason").as_str().unwrap()))
        }
    }
}

#[tokio::test]
async fn runner_rows() {
    let f = fixture();
    let history = arr(f.get("builder"))[0].get("history").clone();
    let rows = arr(f.get("runner"));
    assert!(rows.len() >= 20, "every runner case is recorded");
    for row in rows {
        let n = name(row);
        let st = Mutex::new(State {
            chats: row.get("chats").clone(),
            deleted: arr(row.get("deleted"))
                .iter()
                .map(|d| d.as_str().unwrap().to_owned())
                .collect(),
            enabled_calls: 0,
            ops: Vec::new(),
            built: Vec::new(),
            logs: Vec::new(),
        });
        let good = validate_brain(row.get("result").get("brain"))
            .or_else(|_| validate_brain(arr(f.get("builder"))[0].get("outcome").get("brain")))
            .unwrap();
        let runner = Runner::new(
            RDeps {
                row,
                history: history.clone(),
                st: &st,
            },
            RStore { row, good, st: &st },
            Scripted { row, st: &st },
        );
        let reason = runner
            .run("qa-user", row.get("chatId").as_str().unwrap())
            .await;
        assert_eq!(row.get("reason").as_str(), Some(reason), "{n}");
        let st = st.into_inner().unwrap();
        assert_eq!(&JValue::Arr(st.ops), row.get("ops"), "{n}: store");
        assert_eq!(&JValue::Arr(st.built), row.get("built"), "{n}: built");
        let logs: Vec<JValue> = st.logs.into_iter().map(JValue::Str).collect();
        assert_eq!(&JValue::Arr(logs), row.get("logs"), "{n}: logs");
    }
}
