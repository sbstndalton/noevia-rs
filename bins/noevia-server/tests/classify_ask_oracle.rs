//! port-22: the native chat prepare's classifier ask (classify-ask) against core's own.
//!
//! The live oracle runs core's real `createSystemOneRouter` (system-one-router.cjs) with core's real
//! `createAutoRouter` (auto-router.cjs) as its fallback and http.cjs `fetchJson` as the classifier's
//! fetch, against a recording decision-service stub and a recording engine stub; this crate's
//! `chat_decision_native::system_one_decide` + `chat_prepare::router::rules` +
//! `chat_classify_native::ask` run against the same stub logic in Rust. Per case it compares the
//! requests each stub saw (path, content type, bearer presence, exact bytes; the decision service
//! must be asked exactly once), the role, the routingDecision and the text-free decision-log
//! entries (timings aside). It FAILS (never skips) when `NOEVIA_CORE_CHECKOUT` is unset or the
//! checkout lacks the files it runs.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use js_json::JValue;
use noevia_server::chat_classify_native as classify;
use noevia_server::chat_decision_native as native;
use noevia_server::decision_state::{DecisionEnv, DecisionState};
use server_store::{rusqlite::Connection, Store};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// `decision`: the decision-service stub (`status:<n>`, `raw:<json>`, `pick:<id>`, `off` = System
/// One disabled). `engine`: the engine stub (see `engine_reply`). `admit`: null or a skip cause.
const CASES: &str = r#"[
  {"name":"s1_503_ask_smart","message":"QA synthetic: tell me about kettles","roles":{"fast":"qa-fast","smart":"qa-smart"},"decision":"status:503","engine":"say:SMART"},
  {"name":"s1_invalid_ask_fast","message":"QA synthetic: tell me about kettles","roles":{"fast":"qa-fast","smart":"qa-smart"},"decision":"raw:{\"selected\":\"smart\",\"scores\":{\"fast\":0.6,\"smart\":0.4}}","engine":"say:fast please"},
  {"name":"s1_null_ask_code","message":"QA synthetic: tell me about kettles","roles":{"fast":"qa-fast","smart":"qa-smart","code":"qa-code"},"decision":"raw:null","engine":"say:I think CODE"},
  {"name":"s1_low_ask_reasoning","message":"QA synthetic: tell me about kettles","roles":{"fast":"qa-fast","smart":"qa-smart"},"decision":"low","engine":"reason:FAST or SMART? SMART"},
  {"name":"s1_503_ask_400_retry","message":"QA synthetic: tell me about kettles","roles":{"fast":"qa-fast","smart":"qa-smart"},"decision":"status:503","engine":"400then:SMART"},
  {"name":"s1_503_ask_500","message":"QA synthetic: tell me about kettles","roles":{"fast":"qa-fast","smart":"qa-smart"},"decision":"status:503","engine":"status:500"},
  {"name":"s1_503_ask_notjson","message":"QA synthetic: tell me about kettles","roles":{"fast":"qa-fast","smart":"qa-smart"},"decision":"status:503","engine":"raw:SMART not json"},
  {"name":"s1_503_ask_noverdict","message":"QA synthetic: tell me about kettles","roles":{"fast":"qa-fast","smart":"qa-smart"},"decision":"status:503","engine":"length"},
  {"name":"s1_503_ask_nochoices","message":"QA synthetic: tell me about kettles","roles":{"fast":"qa-fast","smart":"qa-smart"},"decision":"status:503","engine":"raw:{\"choices\":[]}"},
  {"name":"s1_503_skip_resident","message":"QA synthetic: tell me about kettles","roles":{"fast":"qa-fast","smart":"qa-smart"},"decision":"status:503","engine":"say:SMART","admit":"not-resident"},
  {"name":"s1_503_skip_budget","message":"QA synthetic: tell me about kettles","roles":{"fast":"qa-fast","smart":"qa-smart"},"decision":"status:503","engine":"say:SMART","admit":"over-budget"},
  {"name":"s1_503_rules_smart","message":"QA synthetic: explain step by step in detail","roles":{"fast":"qa-fast","smart":"qa-smart"},"decision":"status:503","engine":"say:FAST"},
  {"name":"s1_long_message","message":"QA synthetic: kettles 😀 LONG","roles":{"fast":"qa-fast","smart":"qa-smart"},"decision":"status:503","engine":"say:SMART","repeat":260},
  {"name":"off_ask_smart","message":"QA synthetic: tell me about kettles","roles":{"fast":"qa-fast","smart":"qa-smart"},"decision":"off","engine":"say:SMART"},
  {"name":"off_ask_code_400","message":"QA synthetic: tell me about kettles","roles":{"fast":"qa-fast","smart":"qa-smart","code":"qa-code"},"decision":"off","engine":"400then:CODE"},
  {"name":"missing_smart_ask","message":"QA synthetic: tell me about kettles","roles":{"fast":"qa-fast"},"decision":"pick:smart","engine":"say:SMART"}
]"#;

/// The engine stub's reply to the `nth` (0-based) classifier request: `(status, body)`.
fn engine_reply(mode: &str, nth: usize) -> (u16, String) {
    let choice = |content: JValue, reasoning: Option<&str>, finish: &str| {
        let mut msg = vec![("role", JValue::from("assistant")), ("content", content)];
        if let Some(r) = reasoning {
            msg.push(("reasoning_content", JValue::from(r)));
        }
        js_json::stringify(&JValue::obj([(
            "choices",
            JValue::Arr(vec![JValue::obj([
                ("index", JValue::Num(0.0)),
                ("message", JValue::obj(msg)),
                ("finish_reason", JValue::from(finish)),
            ])]),
        )]))
        .unwrap()
    };
    if let Some(s) = mode.strip_prefix("status:") {
        return (s.parse().unwrap(), "{\"error\":\"qa\"}".into());
    }
    if let Some(r) = mode.strip_prefix("raw:") {
        return (200, r.into());
    }
    if let Some(t) = mode.strip_prefix("say:") {
        return (200, choice(JValue::from(t), None, "stop"));
    }
    if let Some(t) = mode.strip_prefix("reason:") {
        return (200, choice(JValue::from(""), Some(t), "stop"));
    }
    if let Some(t) = mode.strip_prefix("400then:") {
        if nth == 0 {
            return (400, "{\"error\":\"unknown field\"}".into());
        }
        return (200, choice(JValue::from(t), None, "stop"));
    }
    assert_eq!(mode, "length");
    (200, choice(JValue::from(""), Some("thinking"), "length"))
}

/// The decision-service stub (core's `{selected, scores, model}` reply shape).
fn decision_reply(mode: &str, body: &str) -> (u16, String) {
    if let Some(s) = mode.strip_prefix("status:") {
        return (s.parse().unwrap(), "{}".into());
    }
    if let Some(r) = mode.strip_prefix("raw:") {
        return (200, r.into());
    }
    let req = js_json::wtf16::parse(body).unwrap();
    let ids: Vec<String> = match req.get("options") {
        JValue::Arr(os) => os
            .iter()
            .map(|o| o.get("id").as_str().unwrap().to_owned())
            .collect(),
        _ => panic!("options"),
    };
    let (sel, p) = match mode {
        "low" => (ids[0].clone(), 0.55),
        m => (m.strip_prefix("pick:").unwrap().to_owned(), 0.9),
    };
    let rest = (1.0 - p) / (ids.len() as f64 - 1.0);
    let scores = JValue::Obj(
        ids.iter()
            .map(|i| (i.clone(), JValue::Num(if *i == sel { p } else { rest })))
            .collect(),
    );
    let out = JValue::obj([
        ("selected", JValue::from(sel.as_str())),
        ("scores", scores),
        ("model", JValue::from("syn-service-model")),
    ]);
    (200, js_json::stringify(&out).unwrap())
}

const NODE: &str = r#"
'use strict';
const path = require('node:path');
const http = require('node:http');
for (const k of ['log', 'info', 'warn', 'error', 'debug']) console[k] = (...a) => process.stderr.write(a.map(String).join(' ') + '\n');
const root = process.argv[1];
const cases = JSON.parse(process.argv[2]);
const sr = (f) => require(path.join(root, 'server', f));
const { createDecisionSettings } = sr('decision-settings.cjs');
const { createSystemOneRouter } = sr('system-one-router.cjs');
const { createAutoRouter } = sr('auto-router.cjs');
const { fetchJson } = sr('http.cjs');
const { createProviderRegistry } = sr('providers.cjs');
function engineReply(mode, nth) {
  const choice = (content, reasoning, finish) => JSON.stringify({ choices: [{ index: 0,
    message: { role: 'assistant', content, ...(reasoning != null ? { reasoning_content: reasoning } : {}) }, finish_reason: finish }] });
  if (mode.startsWith('status:')) return [Number(mode.slice(7)), '{"error":"qa"}'];
  if (mode.startsWith('raw:')) return [200, mode.slice(4)];
  if (mode.startsWith('say:')) return [200, choice(mode.slice(4), null, 'stop')];
  if (mode.startsWith('reason:')) return [200, choice('', mode.slice(7), 'stop')];
  if (mode.startsWith('400then:')) return nth === 0 ? [400, '{"error":"unknown field"}'] : [200, choice(mode.slice(8), null, 'stop')];
  return [200, choice('', 'thinking', 'length')];
}
function decisionReply(mode, body) {
  if (mode.startsWith('status:')) return [Number(mode.slice(7)), '{}'];
  if (mode.startsWith('raw:')) return [200, mode.slice(4)];
  const ids = JSON.parse(body).options.map((o) => o.id);
  let sel, p = 0.9;
  if (mode === 'low') { sel = ids[0]; p = 0.55; } else sel = mode.slice(5);
  const rest = (1 - p) / (ids.length - 1);
  return [200, JSON.stringify({ selected: sel, scores: Object.fromEntries(ids.map((i) => [i, i === sel ? p : rest])), model: 'syn-service-model' })];
}
function stub(reply) {
  const seen = [];
  const server = http.createServer((req, res) => {
    const chunks = [];
    req.on('data', (c) => chunks.push(c));
    req.on('end', () => {
      const body = Buffer.concat(chunks).toString('utf8');
      seen.push({ path: req.url, ctype: req.headers['content-type'] || null, auth: req.headers.authorization != null, body });
      const [status, text] = reply(body, seen.length - 1);
      res.writeHead(status, { 'content-type': 'application/json' });
      res.end(text);
    });
  });
  return new Promise((ok) => server.listen(0, '127.0.0.1', () => ok({ server, seen, url: `http://127.0.0.1:${server.address().port}` })));
}
(async () => {
  const out = [];
  for (const c of cases) {
    const engine = await stub((_b, nth) => engineReply(c.engine, nth));
    const dec = await stub((b) => decisionReply(c.decision, b));
    const logs = [];
    const env = { COWORK_DECISION_URL: dec.url };
    const saved = JSON.stringify({ url: dec.url, timeoutMs: 1500 });
    const settings = createDecisionSettings({ store: { get: () => saved }, env });
    const providers = createProviderRegistry({ PROVIDERS: [{ id: 'default', baseUrl: `${engine.url}/v1`, apiKey: 'local' }], DEFAULT_PROVIDER_ID: 'default' });
    const auto = createAutoRouter({
      roles: () => c.roles,
      provider: () => providers.getProvider('default'),
      headers: (p) => providers.providerHeaders(p),
      fetchJson: (url, init, t) => fetchJson(url, init, t),
      admit: async () => (c.admit ? { cause: c.admit } : null),
      record: (entry) => logs.push(['route', entry]),
      machine: null,
    });
    const router = createSystemOneRouter({
      log: (entry) => logs.push(['route', entry]),
      getBackend: settings.backend,
      enabled: () => c.decision !== 'off',
      roles: () => c.roles,
      env: {},
      fallback: (m) => auto.classify(m),
    });
    const message = c.repeat ? c.message.repeat(c.repeat) : c.message;
    const r = await router.classifyWithDetails(message);
    out.push({ name: c.name, out: r, logs, engine: engine.seen, decision: dec.seen });
    engine.server.close(); dec.server.close();
  }
  process.stdout.write(JSON.stringify(out));
  process.exit(0);
})().catch((e) => { console.error(e && e.stack || e); process.exit(1); });
"#;

type Seen = Arc<Mutex<Vec<(String, Option<String>, bool, String)>>>;

async fn stub<F>(reply: F) -> (String, Seen)
where
    F: Fn(&str, usize) -> (u16, String) + Send + Sync + 'static,
{
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let s = Arc::clone(&seen);
    let reply = Arc::new(reply);
    let app = axum::Router::new().fallback(move |req: axum::extract::Request| {
        let s = Arc::clone(&s);
        let reply = Arc::clone(&reply);
        async move {
            let path = req
                .uri()
                .path_and_query()
                .map(|p| p.as_str().to_owned())
                .unwrap_or_default();
            let ctype = req
                .headers()
                .get("content-type")
                .map(|v| v.to_str().unwrap_or("").to_owned());
            let auth = req.headers().get("authorization").is_some();
            let bytes = axum::body::to_bytes(req.into_body(), 1 << 20)
                .await
                .unwrap();
            let body = String::from_utf8(bytes.to_vec()).unwrap();
            let nth = {
                let mut g = s.lock().unwrap();
                g.push((path, ctype, auth, body.clone()));
                g.len() - 1
            };
            let (status, text) = reply(&body, nth);
            axum::response::Response::builder()
                .status(status)
                .header("content-type", "application/json")
                .body(axum::body::Body::from(text))
                .unwrap()
        }
    });
    tokio::spawn(async move { axum::serve(listener, app).await });
    (format!("http://127.0.0.1:{port}"), seen)
}

fn backend_for(url: &str) -> Option<noevia_server::decision_state::Backend> {
    let dir = tempfile::tempdir().unwrap();
    let db = Connection::open(dir.path().join("cowork.db")).unwrap();
    db.execute_batch(include_str!(
        "../../../crates/server-store/tests/fixtures/node-schema.sql"
    ))
    .unwrap();
    db.execute(
        "INSERT INTO settings(key,value) VALUES('decision:configuration',?1)",
        [js_json::stringify(&JValue::obj([
            ("url", JValue::from(url)),
            ("timeoutMs", JValue::Num(1500.0)),
        ]))
        .unwrap()],
    )
    .unwrap();
    drop(db);
    let store = Store::open(dir.path()).unwrap();
    let u = url.to_owned();
    let state = DecisionState::new(DecisionEnv::from_lookup(&|k| match k {
        "COWORK_DECISION_URL" => Some(u.clone()),
        _ => None,
    }));
    let out = store.read(|r| state.backend(r)).unwrap();
    drop(store);
    out
}

fn untimed(v: &JValue) -> JValue {
    match v {
        JValue::Obj(items) => JValue::Obj(
            items
                .iter()
                .map(|(k, v)| {
                    let v = if (k == "ms" || k == "latencyMs") && v.as_num().is_some() {
                        JValue::Num(0.0)
                    } else {
                        untimed(v)
                    };
                    (k.clone(), v)
                })
                .collect(),
        ),
        JValue::Arr(xs) => JValue::Arr(xs.iter().map(untimed).collect()),
        other => other.clone(),
    }
}

fn seen_json(seen: &Seen) -> JValue {
    JValue::Arr(
        seen.lock()
            .unwrap()
            .iter()
            .map(|(p, c, a, b)| {
                JValue::obj([
                    ("path", JValue::from(p.as_str())),
                    ("ctype", c.as_deref().map_or(JValue::Null, JValue::from)),
                    ("auth", JValue::Bool(*a)),
                    ("body", JValue::from(b.as_str())),
                ])
            })
            .collect(),
    )
}

struct NativeOut {
    role: &'static str,
    decision: JValue,
    logs: Vec<JValue>,
    engine: JValue,
    service: JValue,
}

/// The native prepare's order (chat_prepare_native): System One start, the decision call, accepted
/// or the auto router's rules, and on Ask the classifier (admission scripted as core's `admit`).
async fn run_native(case: &JValue) -> NativeOut {
    use chat_prepare::roles::Role;
    use chat_prepare::router;
    use chat_prepare::system_one::{Backend, Router, Start};
    let ecase = case.get("engine").as_str().unwrap().to_owned();
    let (engine_url, engine_seen) = stub(move |_, nth| engine_reply(&ecase, nth)).await;
    let dmode = case.get("decision").as_str().unwrap().to_owned();
    let dm = dmode.clone();
    let (dec_url, dec_seen) = stub(move |b, _| decision_reply(&dm, b)).await;
    let backend = backend_for(&dec_url).expect("backend");
    let roles = case.get("roles").clone();
    let base = case.get("message").as_str().unwrap();
    let message = match case.get("repeat").as_num() {
        Some(n) => base.repeat(n as usize),
        None => base.to_owned(),
    };
    let message = message.as_str();
    let wording = JValue::from(backend.wording);
    let id = JValue::from("decision-service");
    let s1 = Router {
        roles: &roles,
        enabled: dmode != "off",
        backend: Some(Backend {
            id: &id,
            wording: &wording,
        }),
        precheck: true,
        deadline_ms: chat_prepare::system_one::DECISION_DEADLINE_DEFAULT_MS,
        service_models: native::REPORTED_MODELS,
    };
    let admit = case.get("admit").as_str().map(str::to_owned);
    let ask = |with_code: bool| {
        let admit = admit.clone();
        let roles = roles.clone();
        let url = format!("{engine_url}/v1/chat/completions");
        async move {
            if let Some(cause) = admit {
                return (Role::Fast, Some(classify::skipped_entry(&cause)));
            }
            let (r, _) = classify::ask(&url, roles.get("fast"), message, with_code).await;
            (r, None)
        }
    };
    let mut logs = Vec::new();
    let (role, decision) = match s1.start(message) {
        Start::Decide(request) => {
            let result = native::system_one_decide(&backend, &request).await.unwrap();
            let mut extra = None;
            let role = match s1.accepted(&result) {
                Some(r) => r,
                None => match router::rules(&roles, message) {
                    router::Rules::Role(r) => r,
                    router::Rules::Ask { with_code } => {
                        let (r, e) = ask(with_code).await;
                        extra = e;
                        r
                    }
                },
            };
            let c = s1.decided(&result, role);
            logs.push(JValue::Arr(vec![
                JValue::from("route"),
                native::system_one_log(&c.decision, &result),
            ]));
            if let Some(e) = extra {
                logs.push(JValue::Arr(vec![JValue::from("route"), e]));
            }
            (role, c.decision)
        }
        Start::Fallback(reason) => {
            let role = match router::rules(&roles, message) {
                router::Rules::Role(r) => r,
                router::Rules::Ask { with_code } => {
                    let (r, e) = ask(with_code).await;
                    if let Some(e) = e {
                        logs.push(JValue::Arr(vec![JValue::from("route"), e]));
                    }
                    r
                }
            };
            (role, s1.fallback(reason, role).decision)
        }
        Start::Simple(_) => panic!("cases avoid the precheck"),
    };
    NativeOut {
        role: role.as_str(),
        decision,
        logs,
        engine: seen_json(&engine_seen),
        service: seen_json(&dec_seen),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "live: needs node and NOEVIA_CORE_CHECKOUT (run with --ignored; fails if checkout missing)"]
async fn live_core_classify_ask_parity_oracle() {
    let core = std::env::var_os("NOEVIA_CORE_CHECKOUT")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .expect("NOEVIA_CORE_CHECKOUT must point to a noevia-core checkout (oracle must not skip)");
    for rel in [
        "server/decision-settings.cjs",
        "server/system-one-router.cjs",
        "server/auto-router.cjs",
        "server/http.cjs",
        "server/providers.cjs",
    ] {
        assert!(
            core.join(rel).is_file(),
            "NOEVIA_CORE_CHECKOUT={} is missing required file {rel}",
            core.display()
        );
    }
    let out = std::process::Command::new("node")
        .arg("-e")
        .arg(NODE)
        .arg(&core)
        .arg(CASES)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("node must run the classify oracle");
    assert!(
        out.status.success(),
        "node oracle failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let JValue::Arr(core_cases) =
        js_json::wtf16::parse(&String::from_utf8(out.stdout).unwrap()).unwrap()
    else {
        panic!("oracle output")
    };
    let JValue::Arr(cases) = js_json::wtf16::parse(CASES).unwrap() else {
        unreachable!()
    };
    assert_eq!(core_cases.len(), cases.len());
    let (mut engine_calls, mut skipped) = (0usize, 0usize);
    for (case, core_case) in cases.iter().zip(&core_cases) {
        let name = case.get("name").as_str().unwrap();
        assert_eq!(core_case.get("name").as_str(), Some(name));
        let n = run_native(case).await;
        let st = |v: &JValue| js_json::stringify(v).unwrap();
        assert_eq!(
            st(&n.service),
            st(core_case.get("decision")),
            "{name}: decision-service requests"
        );
        let asked = match &n.service {
            JValue::Arr(a) => a.len(),
            _ => 0,
        };
        let expect = usize::from(
            case.get("decision").as_str() != Some("off") && case.get("roles").get("smart").truthy(),
        );
        assert_eq!(
            asked, expect,
            "{name}: the decision service is asked once at most"
        );
        assert_eq!(
            st(&n.engine),
            st(core_case.get("engine")),
            "{name}: classifier requests"
        );
        if let JValue::Arr(a) = &n.engine {
            engine_calls += a.len();
        }
        assert_eq!(
            Some(n.role),
            core_case.get("out").get("role").as_str(),
            "{name}: role"
        );
        assert_eq!(
            st(&untimed(&n.decision)),
            st(&untimed(core_case.get("out").get("routingDecision"))),
            "{name}: routingDecision"
        );
        assert_eq!(
            st(&untimed(&JValue::Arr(n.logs.clone()))),
            st(&untimed(core_case.get("logs"))),
            "{name}: decision log"
        );
        skipped += usize::from(case.get("admit").truthy());
    }
    assert!(
        engine_calls >= 12,
        "the engine stub must be asked ({engine_calls})"
    );
    assert_eq!(skipped, 2);
}
