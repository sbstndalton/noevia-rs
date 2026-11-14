//! The Inference machine host around whole native turns (`chat_turn::native::run`): a scripted engine behind a
//! fake front host, the same turn run plain and through [`MachineHost`] (council p16-1).
//!
//! - Differential: for every answer shape of the provider-row suite (a streamed reply, a tool round then a reply,
//!   401, 429, 500, a reset mid-stream, the client leaving mid-stream) the machine turn writes exactly the events of
//!   the plain one, with the same bodies, deadlines and idle limits; only the headers differ (the keyless row's
//!   Content-Type alone).
//! - The machine's own failure: a request that throws, or a redirect answer, ends the turn with
//!   `{type:'error', code:'machineUnreachable', text: connectError(t, err)}` (chat.cjs ~2196), each of Node's
//!   three details included; the client leaving while the request is in flight writes nothing.
//! - Node's machine rules: no lease, no model manager, no draft evidence; the tools gate, the #1015 mark and the
//!   prefill sample are the machine's; usage stays the inner host's; the title does not wait for the local engine.
//! - Fail closed (the named difference): the role moved, the machine's address changed, the binding expired, a
//!   request naming another address or model: nothing is sent and the turn ends with the provider text.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::pin::pin;
use std::sync::Mutex;
use std::task::{Context, Poll, Waker};

use chat_turn::host::{
    Answer, EditTarget, EngineRequest, GateRefusal, Host, Ran, Read, Scrub, Skill,
    Target as ToolTarget, ToolRun,
};
use chat_turn::js;
use chat_turn::native::{self, Ended, Helpers, Process};
use chat_turn::prepared::Prepared;
use chat_upstream::machine::{
    self, chat_url, Assigned, Machine, MachineBinding, MachineHost, NotBound, Why,
};
use js_json::JValue;

const NOW: f64 = 1_794_571_200_000.0;
const LABEL: &str = "Smart model\u{2019}s machine (QA box)";
const BASE: &str = "http://10.0.0.7:8080";
const URL: &str = "http://10.0.0.7:8080/v1/chat/completions";

fn block_on<F: Future>(f: F) -> F::Output {
    let mut f = pin!(f);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
    }
}

/// A prepared frame for a turn core moved to an Inference machine (the shape a core naming the `machines`
/// capability writes: the machine row as the provider, its address, the machine fact).
fn frame(tools: bool, template_gate: bool, title: bool) -> JValue {
    let tools = if tools {
        r#"[{"type":"function","function":{"name":"get_current_time","description":"Get the current date and time on the server.","parameters":{"type":"object","properties":{"timezone":{"type":"string"}},"required":[]}}}]"#
    } else {
        "[]"
    };
    js_json::parse(&format!(
        r#"{{"type":"prepared","v":1,"startedAt":{NOW},"model":"qa-model","role":"smart","auto":true,"effort":"default","thinkingOff":false,"sampling":{{}},
"provider":{{"id":"machine:qa-m1","label":"{LABEL}","localEngine":false,"capabilities":null}},
"upstreamUrl":"{URL}","limitScope":"qa-scope",
"messages":[{{"role":"system","content":"QA system prompt."}},{{"role":"user","content":"QA hello ünï"}}],
"tools":{tools},"routes":[],"writes":[],"public":[],"automaticOnlyWrites":[],"editTools":[],"routeNote":"",
"templateGate":{template_gate},"managerEnabled":false,"modelLease":false,
"runtimeLimit":{{"tokens":32768,"source":"Provider setting"}},
"machine":{{"id":"qa-m1","name":"QA box","role":"smart","port":8080,"model":"qa-model","baseUrl":"{BASE}","contextTokens":32768}},
"chat":{{"id":"qa-chat-1","contextId":"qa-chat-1","key":"qa-chat-1","grantScope":"project:qa-project","grantHolder":{{"kind":"project","id":"qa-project"}},"recentWrites":[],
"title":{{"chatId":"qa-chat-1","listId":"qa-project","firstMessage":"QA hello","firstReply":true,"enabled":{title}}}}},
"turn":{{"message":"QA hello ünï","spaceId":null,"projectId":"qa-project","declineEndsReply":true,"record":true,"streamIdleMs":120000,"compactOnly":false,"sources":{{"reply":[],"injected":[]}}}},
"skills":{{"loaded":[],"enabled":[],"revokedInHistory":[],"imageWarning":"","coverageWarning":""}}}}"#
    ))
    .unwrap()
}

fn binding() -> MachineBinding {
    MachineBinding {
        machine_id: "qa-m1".into(),
        role: "smart".into(),
        base_url: BASE.into(),
        url: chat_url(BASE),
        model: "qa-model".into(),
        expires_ms: NOW + 600_000.0,
    }
}

/// The front's machine side, scripted: the n-th `now()` reads `states[n]` (the last repeats); `why` reads the
/// error text as the front's machine client writes it; every other call is logged.
struct ScriptMachine {
    states: Vec<Option<Assigned>>,
    asked: Mutex<usize>,
    allows_tools: bool,
    calls: Mutex<Vec<String>>,
}

impl ScriptMachine {
    fn steady() -> ScriptMachine {
        ScriptMachine::with(vec![Some(here())])
    }
    fn with(states: Vec<Option<Assigned>>) -> ScriptMachine {
        ScriptMachine {
            states,
            asked: Mutex::new(0),
            allows_tools: true,
            calls: Mutex::new(Vec::new()),
        }
    }
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
    fn call(&self, c: impl Into<String>) {
        self.calls.lock().unwrap().push(c.into());
    }
}

fn here() -> Assigned {
    Assigned {
        machine_id: "qa-m1".into(),
        base_url: BASE.into(),
    }
}

/// core connectError's texts for the QA target (engine-admission machine_turn::connect_error's).
fn connect_text(why: Why) -> String {
    let detail = match why {
        Why::NotOnThisNetwork => ": its address is not on this network",
        Why::Redirect => ": it answered with a redirect, which is never followed",
        Why::Timeout => ": no answer in time",
        Why::Other => "",
    };
    format!(
        "Smart model\u{2019}s machine (QA box) is unreachable{detail}. Check that it is on and serving qa-model on port 8080, or move the Smart role back to this machine in Settings \u{2192} Inference machines."
    )
}

impl Machine for ScriptMachine {
    fn now(&self, b: &MachineBinding) -> Option<Assigned> {
        assert_eq!(b, &binding());
        let mut n = self.asked.lock().unwrap();
        let s = self.states[(*n).min(self.states.len() - 1)].clone();
        *n += 1;
        s
    }
    fn why(&self, error: &str) -> Why {
        match error {
            "qa:not-on-this-network" => Why::NotOnThisNetwork,
            "qa:timeout" => Why::Timeout,
            _ => Why::Other,
        }
    }
    fn connect_error(&self, why: Why) -> String {
        connect_text(why)
    }
    async fn template_allows_tools(&self, model: &str) -> bool {
        self.call(format!("template {model}"));
        self.allows_tools
    }
    fn mark_tools_unsupported(&self, model: &str) {
        self.call(format!("tools-unsupported {model}"));
    }
    fn prefill_sample(&self, model: &str, prompt: f64, _ms: f64) {
        self.call(format!("prefill {model} {prompt}"));
    }
}

/// One scripted engine answer.
#[derive(Debug, Clone)]
enum Scripted {
    Throws(String),
    /// The client leaves while the request is in flight, which then fails.
    ThrowsLeaving(String),
    Status(u16, Vec<(String, String)>, String),
    /// The chunks, then how the stream ends.
    Stream(Vec<Vec<u8>>, Tail),
}

#[derive(Debug, Clone, Copy)]
enum Tail {
    End,
    Reset,
    Leave,
}

#[derive(Debug, Default)]
struct Body {
    reads: VecDeque<Read>,
    text: String,
}

/// The front's side, faked: a script of engine answers, an in-memory state store, and a log of the calls
/// the provider path must make or must not make.
#[derive(Default)]
struct Fake {
    script: Mutex<VecDeque<Scripted>>,
    requests: Mutex<Vec<EngineRequest>>,
    events: Mutex<Vec<String>>,
    left: Mutex<bool>,
    calls: Mutex<Vec<String>>,
    files: Mutex<BTreeMap<String, String>>,
    /// The idle limit each read was asked with.
    idles: Mutex<Vec<Option<u64>>>,
    /// What `engine_busy` answers.
    busy: bool,
}

impl Fake {
    fn new(script: Vec<Scripted>) -> Fake {
        Fake {
            script: Mutex::new(script.into()),
            ..Fake::default()
        }
    }
    fn call(&self, c: impl Into<String>) {
        self.calls.lock().unwrap().push(c.into());
    }
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
    fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }
    fn requests(&self) -> Vec<EngineRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl Host for Fake {
    type Body = Body;

    fn emit(&self, event: &JValue) {
        if !*self.left.lock().unwrap() {
            self.events.lock().unwrap().push(js::stringify(event));
        }
    }
    fn left(&self) -> bool {
        *self.left.lock().unwrap()
    }
    fn now_ms(&self) -> f64 {
        NOW
    }
    async fn lease(&self, model: &str) -> Result<Option<Vec<(String, String)>>, GateRefusal> {
        self.call(format!("lease {model}"));
        Ok(Some(vec![("X-Noevia-Lease".into(), "qa-lease-1".into())]))
    }
    fn release_lease(&self) {}
    async fn health(&self) -> Option<JValue> {
        self.call("health");
        None
    }
    async fn load(&self, model: &str) -> bool {
        self.call(format!("load {model}"));
        false
    }
    async fn template_allows_tools(&self, model: &str) -> bool {
        self.call(format!("template {model}"));
        true
    }
    async fn request(&self, request: &EngineRequest) -> Result<Answer<Body>, String> {
        self.requests.lock().unwrap().push(request.clone());
        let next = self
            .script
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| panic!("no scripted answer for request {request:?}"));
        match next {
            Scripted::Throws(e) => Err(e),
            Scripted::ThrowsLeaving(e) => {
                *self.left.lock().unwrap() = true;
                Err(e)
            }
            Scripted::Status(status, headers, text) => Ok(Answer {
                status,
                headers,
                body: Body {
                    text,
                    ..Body::default()
                },
            }),
            Scripted::Stream(chunks, tail) => {
                let mut reads: VecDeque<Read> = chunks.into_iter().map(Read::Chunk).collect();
                reads.push_back(match tail {
                    Tail::End => Read::End,
                    Tail::Reset => Read::Failed("terminated".into()),
                    Tail::Leave => Read::Aborted,
                });
                Ok(Answer {
                    status: 200,
                    headers: vec![("content-type".into(), "text/event-stream".into())],
                    body: Body {
                        reads,
                        ..Body::default()
                    },
                })
            }
        }
    }
    async fn read(&self, body: &mut Body, idle_ms: Option<u64>) -> Read {
        self.idles.lock().unwrap().push(idle_ms);
        let r = body.reads.pop_front().unwrap_or(Read::End);
        if r == Read::Aborted {
            *self.left.lock().unwrap() = true;
        }
        r
    }
    async fn text(&self, body: Body, cap: usize) -> (String, bool) {
        let capped = body.text.len() > cap;
        (body.text, capped)
    }
    fn read_state(&self, id: &str) -> JValue {
        match self.files.lock().unwrap().get(id) {
            Some(t) => js_json::wtf16::parse(t).unwrap(),
            None => js::obj(Vec::<(String, JValue)>::new()),
        }
    }
    fn save_state(&self, id: &str, state: &JValue) -> Result<(), String> {
        self.files
            .lock()
            .unwrap()
            .insert(id.to_string(), js::stringify(state));
        Ok(())
    }
    fn mark_tools_unsupported(&self, model: &str) {
        self.call(format!("tools-unsupported {model}"));
    }
    async fn engine_busy(&self) -> bool {
        self.call("busy");
        self.busy
    }
    async fn title_auto_named(&self, _l: Option<&str>, _c: &str, _f: &str) -> bool {
        false
    }
    fn title_save(&self, _l: Option<&str>, _c: &str, _t: &str, _f: &str) {}
    fn record_usage(&self, model: &str, reported: &JValue) {
        self.call(format!("usage {model} {}", js::stringify(reported)));
    }
    fn user_id(&self) -> String {
        "qa-member".into()
    }
    fn uuid(&self) -> String {
        "qa-uuid-1".into()
    }
    fn tool_policy(&self, _name: &str, _write: bool) -> String {
        "allow".into()
    }
    async fn write_target(&self, _n: &str, _a: &str, _k: Option<&str>) -> ToolTarget {
        ToolTarget::None
    }
    async fn edit_target(&self, _p: Option<&str>, _n: &str, _a: &str) -> EditTarget {
        EditTarget::Failed
    }
    async fn permission_binding(
        &self,
        _c: Option<&str>,
        _s: &str,
        _h: &JValue,
    ) -> Result<JValue, ()> {
        Ok(JValue::Null)
    }
    async fn chat_wide_approved(
        &self,
        _c: Option<&str>,
        _s: &str,
        _b: &JValue,
        _e: &str,
    ) -> Option<String> {
        None
    }
    async fn open_approval(&self, _r: &JValue) -> bool {
        false
    }
    async fn await_approval(&self, _r: &JValue) -> String {
        "deny".into()
    }
    async fn revoke_grant(&self, _c: Option<&str>) {}
    fn audit(&self, event: &str, _d: &JValue) {
        self.call(format!("audit {event}"));
    }
    async fn execute_tool(&self, run: &ToolRun) -> Ran {
        self.call(format!("execute {}", run.name));
        Ran::Done {
            text: "QA time: 2026-11-14T11:00:00Z".into(),
            failed: false,
            not_run: false,
        }
    }
    async fn skills_revoked(&self, _p: &str, _l: &[Skill]) -> Option<Vec<(String, String)>> {
        Some(Vec::new())
    }
    async fn skills_read(
        &self,
        _p: &str,
        _c: Option<&str>,
        _k: &[Skill],
        _a: &str,
        _r: &str,
    ) -> Option<Vec<Skill>> {
        Some(Vec::new())
    }
    async fn skills_scrub(&self, _p: &str, _c: Option<&str>, _m: &[JValue]) -> Option<Scrub> {
        Some(Scrub::default())
    }
    fn prefill_sample(&self, model: &str, prompt: f64, _ms: f64) {
        self.call(format!("prefill {model} {prompt}"));
    }
    fn mtp_evidence(&self, model: &str, drafted: f64, accepted: f64) {
        self.call(format!("mtp {model} {drafted} {accepted}"));
    }
    fn gate_record(&self, event: &str, tool: &str) {
        self.call(format!("gate {event} {tool}"));
    }
    async fn supervise(
        &self,
        _round: i32,
        _outputs: &[JValue],
        _goal: &str,
        _wrote: bool,
    ) -> String {
        "continue".to_string()
    }
    async fn condense(
        &self,
        _kind: &str,
        _message: &str,
        _tool: &str,
        _result_text: &str,
        _model: &str,
    ) -> Option<(String, JValue)> {
        None
    }
    async fn reasoner_trace(&self, _trace: &JValue, _answer_chars: f64, _answer_ms: f64) {}
}
fn run_on<H: Host>(host: &H, frame: &JValue) -> Ended {
    let p = Prepared::read(frame).unwrap_or_else(|e| panic!("{e:?}"));
    let helpers = Helpers {
        clean_search_args: &|n, a| chat_turn::helpers::clean_search_args(n, a).into_owned(),
        announces_tool_action: &chat_turn::helpers::announces_tool_action,
        announced_note: chat_turn::helpers::ANNOUNCED_NOTE,
        reduce_tool_result: &|text, cap| chat_turn::reduce::reduce_tool_result(text, cap).text,
        source_links: &chat_turn::helpers::source_links,
        fallback_text: &|s| chat_turn::helpers::fallback_text(s),
        final_answer_note: chat_turn::helpers::FINAL_ANSWER_NOTE,
        tool_result_cap: 8000,
    };
    block_on(native::run(host, &Process::default(), &helpers, &p))
}

fn sse(frames: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    for f in frames {
        out.extend_from_slice(format!("data: {f}\n\n").as_bytes());
    }
    out
}

fn reply_stream() -> Vec<u8> {
    sse(&[
        r#"{"choices":[{"index":0,"delta":{"role":"assistant","content":"QA "},"finish_reason":null}]}"#,
        r#"{"choices":[{"index":0,"delta":{"content":"réponse ✓ 🙂"},"finish_reason":null}]}"#,
        r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
        r#"{"choices":[],"usage":{"prompt_tokens":40,"completion_tokens":4,"total_tokens":44}}"#,
        "[DONE]",
    ])
}

fn tool_stream() -> Vec<u8> {
    sse(&[
        r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"qa-call-1","type":"function","function":{"name":"get_current_time","arguments":"{}"}}]},"finish_reason":null}]}"#,
        r#"{"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#,
        "[DONE]",
    ])
}

fn stream(bytes: Vec<u8>, tail: Tail) -> Scripted {
    Scripted::Stream(vec![bytes], tail)
}

/// The answer shapes of the differential, each with whether the frame offers the tool.
fn scenarios() -> Vec<(&'static str, bool, Vec<Scripted>)> {
    let half = reply_stream();
    let cut = half.len() / 2;
    vec![
        ("reply", false, vec![stream(reply_stream(), Tail::End)]),
        (
            "tool-then-reply",
            true,
            vec![stream(tool_stream(), Tail::End), stream(reply_stream(), Tail::End)],
        ),
        (
            "unauthorized",
            false,
            vec![Scripted::Status(
                401,
                vec![("content-type".into(), "application/json".into())],
                r#"{"error":{"message":"Incorrect API key provided: qa-k***","type":"invalid_request_error"}}"#.into(),
            )],
        ),
        (
            "rate-limited",
            false,
            vec![Scripted::Status(
                429,
                vec![("retry-after".into(), "7".into())],
                r#"{"error":{"message":"Rate limit reached","type":"requests"}}"#.into(),
            )],
        ),
        (
            "server-error",
            false,
            vec![Scripted::Status(500, Vec::new(), "upstream exploded".into())],
        ),
        (
            "reset-mid-stream",
            false,
            vec![Scripted::Stream(vec![half[..cut].to_vec()], Tail::Reset)],
        ),
        (
            "refused-connection",
            false,
            vec![Scripted::Throws("fetch failed".into())],
        ),
        (
            "client-leaves",
            false,
            vec![Scripted::Stream(vec![half[..cut].to_vec()], Tail::Leave)],
        ),
    ]
}
fn ran<'a>(inner: &'a Fake, m: &'a ScriptMachine) -> MachineHost<'a, Fake, ScriptMachine> {
    MachineHost::new(inner, m, binding()).unwrap()
}

#[test]
fn machine_turns_write_the_plain_turns_events() {
    for (name, tools, script) in scenarios() {
        if name == "refused-connection" {
            continue; // the machine's own event: machine_failures_are_the_machines_event
        }
        let f = frame(tools, false, false);
        let plain = Fake::new(script.clone());
        let ended_plain = run_on(&plain, &f);

        let inner = Fake::new(script);
        let m = ScriptMachine::steady();
        let host = ran(&inner, &m);
        let ended = run_on(&host, &f);

        assert_eq!(ended, ended_plain, "{name}: how the turn ended");
        assert_eq!(inner.events(), plain.events(), "{name}: the events");
        assert!(!inner.events().is_empty(), "{name}: wrote nothing");
        let (pr, wr) = (plain.requests(), inner.requests());
        assert_eq!(wr.len(), pr.len(), "{name}: request count");
        for (p, w) in pr.iter().zip(&wr) {
            assert_eq!(w.url, URL, "{name}: the machine's address");
            assert_eq!(w.url, p.url, "{name}");
            assert_eq!(w.body, p.body, "{name}: the body is the executor's");
            assert_eq!(w.stream, p.stream, "{name}");
            assert_eq!(w.timeout_ms, p.timeout_ms, "{name}");
            assert_eq!(
                w.headers,
                vec![("Content-Type".to_string(), "application/json".to_string())],
                "{name}: the keyless row's providerHeaders"
            );
        }
        // chat.cjs keeps the local idle limit for a machine's stream (~2170).
        assert_eq!(
            *inner.idles.lock().unwrap(),
            *plain.idles.lock().unwrap(),
            "{name}: idle limits"
        );
    }
}

#[test]
fn no_lease_no_manager_no_draft_evidence_on_a_machine() {
    let f = frame(true, false, false);
    let script = vec![
        stream(tool_stream(), Tail::End),
        stream(reply_stream(), Tail::End),
    ];
    let inner = Fake::new(script);
    let m = ScriptMachine::steady();
    run_on(&ran(&inner, &m), &f);
    let calls = inner.calls();
    for c in &calls {
        assert!(
            !(c.starts_with("lease")
                || c == "health"
                || c.starts_with("load")
                || c.starts_with("mtp")
                || c.starts_with("prefill")
                || c.starts_with("template")
                || c.starts_with("tools-unsupported")),
            "the inner host was asked {c}"
        );
    }
    // Usage stays the inner host's (recordUsage is not provider-gated); the tool ran through it.
    assert!(
        calls.iter().any(|c| c.starts_with("usage qa-model")),
        "{calls:?}"
    );
    assert!(
        calls.iter().any(|c| c == "execute get_current_time"),
        "{calls:?}"
    );
    // The prefill sample went to the machine's scope.
    assert!(
        m.calls().iter().any(|c| c.starts_with("prefill qa-model")),
        "{:?}",
        m.calls()
    );
}

#[test]
fn machine_failures_are_the_machines_event() {
    for (thrown, why) in [
        ("fetch failed", Why::Other),
        ("qa:not-on-this-network", Why::NotOnThisNetwork),
        ("qa:timeout", Why::Timeout),
    ] {
        let inner = Fake::new(vec![Scripted::Throws(thrown.into())]);
        let m = ScriptMachine::steady();
        let ended = run_on(&ran(&inner, &m), &frame(false, false, false));
        let want = js::stringify(&machine::unreachable_event(&connect_text(why)));
        assert!(
            inner.events().contains(&want),
            "{thrown}: {:?}",
            inner.events()
        );
        assert!(
            !inner.events().iter().any(|e| e.contains(" unreachable: ")),
            "{thrown}: the provider text is not written"
        );
        // The plain turn ends the same way, with the provider text.
        let plain = Fake::new(vec![Scripted::Throws(thrown.into())]);
        assert_eq!(
            run_on(&plain, &frame(false, false, false)),
            ended,
            "{thrown}"
        );
    }
}

#[test]
fn a_redirect_is_the_machines_redirect_failure() {
    for status in [301, 302, 303, 307, 308] {
        let inner = Fake::new(vec![Scripted::Status(
            status,
            vec![(
                "location".into(),
                "http://203.0.113.9/v1/chat/completions".into(),
            )],
            String::new(),
        )]);
        let m = ScriptMachine::steady();
        run_on(&ran(&inner, &m), &frame(false, false, false));
        let want = js::stringify(&machine::unreachable_event(&connect_text(Why::Redirect)));
        assert!(
            inner.events().contains(&want),
            "{status}: {:?}",
            inner.events()
        );
        assert_eq!(inner.requests().len(), 1, "{status}: never followed");
    }
}

#[test]
fn the_client_leaving_mid_request_writes_nothing() {
    let inner = Fake::new(vec![Scripted::ThrowsLeaving(
        "This operation was aborted".into(),
    )]);
    let m = ScriptMachine::steady();
    run_on(&ran(&inner, &m), &frame(false, false, false));
    assert!(
        !inner
            .events()
            .iter()
            .any(|e| e.contains(r#""type":"error""#)),
        "{:?}",
        inner.events()
    );
}

#[test]
fn failed_rechecks_send_nothing_and_end_with_the_provider_text() {
    let moved = Assigned {
        machine_id: "qa-m2".into(),
        base_url: BASE.into(),
    };
    let readdressed = Assigned {
        machine_id: "qa-m1".into(),
        base_url: "http://10.0.0.8:8080".into(),
    };
    for (name, state) in [
        ("moved back", None),
        ("another machine", Some(moved)),
        ("new address", Some(readdressed)),
    ] {
        let inner = Fake::new(Vec::new());
        let m = ScriptMachine::with(vec![state]);
        let ended = run_on(&ran(&inner, &m), &frame(false, false, false));
        assert!(inner.requests().is_empty(), "{name}: nothing sent");
        let want = format!(
            r#"{{"type":"error","text":"{LABEL} unreachable: {}"}}"#,
            machine::MACHINE_CHANGED
        );
        assert!(
            inner.events().contains(&want),
            "{name}: {:?}",
            inner.events()
        );
        // Exactly as the plain turn whose engine threw that message.
        let plain = Fake::new(vec![Scripted::Throws(machine::MACHINE_CHANGED.into())]);
        assert_eq!(run_on(&plain, &frame(false, false, false)), ended, "{name}");
        assert_eq!(plain.events(), inner.events(), "{name}");
    }
}

#[test]
fn moved_between_rounds_stops_the_second_round() {
    let inner = Fake::new(vec![stream(tool_stream(), Tail::End)]);
    let m = ScriptMachine::with(vec![Some(here()), None]);
    run_on(&ran(&inner, &m), &frame(true, false, false));
    assert_eq!(inner.requests().len(), 1, "the second round is not sent");
    assert!(
        inner
            .events()
            .iter()
            .any(|e| e.contains(machine::MACHINE_CHANGED)),
        "{:?}",
        inner.events()
    );
}

#[test]
fn outgoing_refuses_expiry_address_and_model() {
    let inner = Fake::new(Vec::new());
    let m = ScriptMachine::steady();
    let request = |url: &str, body: &str| EngineRequest {
        url: url.into(),
        headers: vec![("X-Noevia-Lease".into(), "qa-lease-1".into())],
        body: body.into(),
        stream: true,
        timeout_ms: None,
    };
    let host = ran(&inner, &m);
    let ok = host
        .outgoing(&request(URL, r#"{"model":"qa-model","stream":true}"#))
        .unwrap();
    assert_eq!(
        ok.headers,
        vec![("Content-Type".to_string(), "application/json".to_string())],
        "the lease header never leaves"
    );
    assert_eq!(
        host.outgoing(&request(
            "http://10.0.0.7:8080/v1/completions",
            r#"{"model":"qa-model"}"#
        )),
        Err(machine::WRONG_ADDRESS)
    );
    for body in [r#"{"model":"qa-other"}"#, r#"{}"#, "[]", "not json"] {
        assert_eq!(
            host.outgoing(&request(URL, body)),
            Err(machine::WRONG_MODEL),
            "{body}"
        );
    }
    for expires_ms in [NOW, NOW - 1.0, f64::NAN] {
        let b = MachineBinding {
            expires_ms,
            ..binding()
        };
        let host = MachineHost::new(&inner, &m, b).unwrap();
        assert_eq!(
            host.outgoing(&request(URL, r#"{"model":"qa-model"}"#)),
            Err(machine::EXPIRED),
            "{expires_ms}"
        );
    }
}

#[test]
fn only_a_whole_binding_is_wrapped() {
    let inner = Fake::new(Vec::new());
    let m = ScriptMachine::steady();
    let other = MachineBinding {
        url: "http://10.0.0.8:8080/v1/chat/completions".into(),
        ..binding()
    };
    assert_eq!(
        MachineHost::new(&inner, &m, other).err(),
        Some(NotBound::Address)
    );
    for b in [
        MachineBinding {
            machine_id: String::new(),
            ..binding()
        },
        MachineBinding {
            role: String::new(),
            ..binding()
        },
        MachineBinding {
            model: String::new(),
            ..binding()
        },
    ] {
        assert_eq!(MachineHost::new(&inner, &m, b).err(), Some(NotBound::Empty));
    }
}

#[test]
fn the_template_gate_is_the_machines() {
    let inner = Fake::new(vec![stream(reply_stream(), Tail::End)]);
    let mut m = ScriptMachine::steady();
    m.allows_tools = false;
    run_on(&ran(&inner, &m), &frame(true, true, false));
    assert!(
        m.calls().contains(&"template qa-model".to_string()),
        "{:?}",
        m.calls()
    );
    assert!(
        !inner.calls().iter().any(|c| c.starts_with("template")),
        "the local gate is not asked"
    );
    let notice = js::stringify(&js::obj([
        ("type", js::s("warning")),
        ("text", js::s(native::TOOLS_OFF_NOTICE)),
    ]));
    assert!(inner.events().contains(&notice), "{:?}", inner.events());
    let body = &inner.requests()[0].body;
    assert!(!body.contains(r#""tools""#), "no tools are sent: {body}");

    // The same frame, the machine's template taking tools: they are sent.
    let inner = Fake::new(vec![stream(reply_stream(), Tail::End)]);
    let m = ScriptMachine::steady();
    run_on(&ran(&inner, &m), &frame(true, true, false));
    assert!(inner.requests()[0].body.contains(r#""tools""#));
}

#[test]
fn the_tools_refused_mark_is_the_machines() {
    let refused = Scripted::Status(
        500,
        vec![("content-type".into(), "application/json".into())],
        r#"{"error":{"code":500,"message":"Template does not support tool calls","type":"server_error"}}"#
            .into(),
    );
    let script = vec![refused, stream(reply_stream(), Tail::End)];
    let plain = Fake::new(script.clone());
    run_on(&plain, &frame(true, true, false));
    let inner = Fake::new(script);
    let m = ScriptMachine::steady();
    run_on(&ran(&inner, &m), &frame(true, true, false));
    // Whatever the local host did with the same answers, the machine host did in the machine's scope.
    let local_marks = plain
        .calls()
        .iter()
        .filter(|c| c.starts_with("tools-unsupported"))
        .count();
    let machine_marks = m
        .calls()
        .iter()
        .filter(|c| c.starts_with("tools-unsupported"))
        .count();
    assert_eq!(machine_marks, local_marks);
    assert!(!inner
        .calls()
        .iter()
        .any(|c| c.starts_with("tools-unsupported")));
    assert_eq!(inner.events(), plain.events());
}

#[test]
fn the_title_does_not_wait_for_the_local_engine() {
    let script = vec![
        stream(reply_stream(), Tail::End),
        Scripted::Status(
            200,
            vec![("content-type".into(), "application/json".into())],
            r#"{"choices":[{"message":{"role":"assistant","content":"QA Title"}}]}"#.into(),
        ),
    ];
    // The local engine busy: the plain turn skips the title, the machine turn asks its machine for one.
    let plain = Fake {
        busy: true,
        ..Fake::new(script.clone())
    };
    run_on(&plain, &frame(false, false, true));
    let inner = Fake {
        busy: true,
        ..Fake::new(script)
    };
    let m = ScriptMachine::steady();
    run_on(&ran(&inner, &m), &frame(false, false, true));
    assert!(
        plain.calls().contains(&"busy".to_string()),
        "{:?}",
        plain.calls()
    );
    assert!(
        !inner.calls().contains(&"busy".to_string()),
        "{:?}",
        inner.calls()
    );
    assert_eq!(inner.requests().len(), plain.requests().len() + 1);
    let title = inner.requests().last().cloned().unwrap();
    assert_eq!(title.url, URL);
    assert_eq!(
        title.headers,
        vec![("Content-Type".to_string(), "application/json".to_string())]
    );
}
