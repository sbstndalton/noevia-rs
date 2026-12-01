//! port-6e: the native chat prepare's decision-service client against core's own.
//!
//! The live oracle runs core's real `createDecisionSettings` (decision-settings.cjs, the endpoint,
//! lanes and checks), `createSystemOneRouter` and `createToolGate` (over core's dav-parse.wasm)
//! against a recording decision-service stub, and this crate's `chat_decision_native` against the
//! same stub logic in Rust, case by case: the exact request bodies each side sends (and whether a
//! bearer key went with them), the outcome (role and routingDecision, or the gate's decision) and
//! the text-free decision-log entries, timings aside. It FAILS (never skips) when
//! `NOEVIA_CORE_CHECKOUT` is unset or the checkout lacks the files it runs.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use js_json::JValue;
use noevia_server::chat_decision_native as native;
use noevia_server::decision_state::{DecisionEnv, DecisionState};
use server_store::{rusqlite::Connection, Store};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// The synthetic tools the gate cases offer (OpenAI shape).
const TOOLS: &str = r#"[
  {"type":"function","function":{"name":"web_search","description":"Search the web for current information.","parameters":{"type":"object","properties":{"query":{"type":"string"}},"required":["query"]}}},
  {"type":"function","function":{"name":"web_fetch","description":"Fetch one public web page.","parameters":{"type":"object","properties":{"url":{"type":"string"}},"required":["url"]}}},
  {"type":"function","function":{"name":"diary_read_month","description":"Read the diary entries of one month.","parameters":{"type":"object","properties":{"month":{"type":"string"}},"required":["month"]}}},
  {"type":"function","function":{"name":"project_search","description":"Search this project's files.","parameters":{"type":"object","properties":{"query":{"type":"string"}},"required":["query"]}}},
  {"type":"function","function":{"name":"QA.Lookup-Tool","description":"  QA   synthetic\tlookup  ","parameters":{"type":"object","properties":{"q":{"type":"string"}}}}}
]"#;

/// The cases, read by both sides. `mode` scripts the stub (see `reply`).
const CASES: &str = r#"[
  {"name":"s1_smart","kind":"s1","message":"QA synthetic: explain why the sky is blue","roles":{"fast":"good","smart":"good"},"timeoutMs":1500,"mode":"pick:smart"},
  {"name":"s1_code","kind":"s1","message":"QA synthetic: compare two sorting ideas for me","roles":{"fast":"good","smart":"good","code":"good"},"timeoutMs":1500,"mode":"pick:code"},
  {"name":"s1_http503","kind":"s1","message":"QA synthetic: plan a small garden","roles":{"fast":"good","smart":"good"},"timeoutMs":1500,"mode":"status:503"},
  {"name":"s1_invalid","kind":"s1","message":"QA synthetic: plan a small garden","roles":{"fast":"good","smart":"good"},"timeoutMs":1500,"mode":"raw:{\"selected\":\"smart\",\"scores\":{\"fast\":0.6,\"smart\":0.4}}"},
  {"name":"s1_null","kind":"s1","message":"QA synthetic: plan a small garden","roles":{"fast":"good","smart":"good"},"timeoutMs":1500,"mode":"raw:null"},
  {"name":"s1_deadline","kind":"s1","message":"QA synthetic: plan a small garden","roles":{"fast":"good","smart":"good"},"timeoutMs":1500,"deadlineEnv":"100","mode":"pick:smart","delayMs":600},
  {"name":"s1_default_deadline","kind":"s1","message":"QA synthetic: plan a small garden","roles":{"fast":"good","smart":"good"},"timeoutMs":1500,"mode":"pick:smart","delayMs":600},
  {"name":"s1_settings_do_not_lower","kind":"s1","message":"QA synthetic: plan a small garden","roles":{"fast":"good","smart":"good"},"timeoutMs":20,"mode":"pick:smart","delayMs":80},
  {"name":"s1_env_raises","kind":"s1","message":"QA synthetic: plan a small garden","roles":{"fast":"good","smart":"good"},"timeoutMs":1500,"deadlineEnv":"900","mode":"pick:smart","delayMs":500},
  {"name":"s1_kev","kind":"s1","message":"QA synthetic: explain tides","roles":{"fast":"good","smart":"good"},"timeoutMs":1500,"mode":"pick:fast","model":"kev-0.8b","key":true},
  {"name":"gate_rule_url","kind":"gate","message":"QA synthetic: please read https://example.com/qa-page","timeoutMs":1500,"mode":"first"},
  {"name":"gate_require","kind":"gate","message":"QA synthetic: my kettle notes","timeoutMs":1500,"mode":"pick:qa_lookup_tool"},
  {"name":"gate_none","kind":"gate","message":"QA synthetic: thanks, that was all","timeoutMs":1500,"mode":"none"},
  {"name":"gate_low","kind":"gate","message":"QA synthetic: my kettle notes","timeoutMs":1500,"mode":"low"},
  {"name":"gate_http503","kind":"gate","message":"QA synthetic: my kettle notes","timeoutMs":1500,"mode":"status:503"},
  {"name":"gate_deadline","kind":"gate","message":"QA synthetic: my kettle notes","timeoutMs":100,"mode":"first","delayMs":600},
  {"name":"gate_search_frame","kind":"gate","message":"QA synthetic: kettles and their history","timeoutMs":1500,"mode":"first","bias":"search"},
  {"name":"gate_idea_frame","kind":"gate","message":"QA synthetic: kettles and their history","timeoutMs":1500,"mode":"first","bias":"idea"},
  {"name":"gate_kev","kind":"gate","message":"QA synthetic: my kettle notes","timeoutMs":1500,"mode":"first","model":"kev-0.8b","key":true},
  {"name":"gate_unconfigured","kind":"gate","message":"QA synthetic: my kettle notes","timeoutMs":1500,"mode":"first","noBackend":true}
]"#;

/// Synthetic bearer key for the TypeSafe cases (never a real key).
const QA_KEY: &str = "qa-synthetic-key-0123456789";

/// The stub's reply to one request body: `(status, body)`. Same logic as the Node stub.
fn reply(mode: &str, body: &str) -> (u16, String) {
    if let Some(s) = mode.strip_prefix("status:") {
        return (s.parse().unwrap(), "{}".into());
    }
    if let Some(r) = mode.strip_prefix("raw:") {
        return (200, r.into());
    }
    let req = js_json::wtf16::parse(body).unwrap();
    let typesafe = !req.get("questions").is_nullish();
    let ids: Vec<String> = if typesafe {
        match req.get("questions").get("d").get("criteria") {
            JValue::Obj(items) => items.iter().map(|(k, _)| k.clone()).collect(),
            _ => panic!("criteria"),
        }
    } else {
        match req.get("options") {
            JValue::Arr(os) => os
                .iter()
                .map(|o| o.get("id").as_str().unwrap().to_owned())
                .collect(),
            _ => panic!("options"),
        }
    };
    let (sel, p) = match mode {
        "first" => (ids[0].clone(), 0.9),
        "low" => (ids[0].clone(), 0.55),
        "none" => (
            if ids.iter().any(|i| i == "none") {
                "none".to_owned()
            } else {
                ids[ids.len() - 1].clone()
            },
            0.9,
        ),
        m => (m.strip_prefix("pick:").unwrap().to_owned(), 0.9),
    };
    let rest = (1.0 - p) / (ids.len() as f64 - 1.0);
    let scores = JValue::Obj(
        ids.iter()
            .map(|i| (i.clone(), JValue::Num(if *i == sel { p } else { rest })))
            .collect(),
    );
    let out = if typesafe {
        JValue::obj([(
            "answers",
            JValue::obj([("d", JValue::obj([("probabilities", scores)]))]),
        )])
    } else {
        JValue::obj([
            ("selected", JValue::from(sel.as_str())),
            ("scores", scores),
            ("model", JValue::from("syn-service-model")),
        ])
    };
    (200, js_json::stringify(&out).unwrap())
}

const NODE: &str = r#"
'use strict';
const path = require('node:path');
const http = require('node:http');
for (const k of ['log', 'info', 'warn', 'error', 'debug']) console[k] = (...a) => process.stderr.write(a.map(String).join(' ') + '\n');
const root = process.argv[1];
const cases = JSON.parse(process.argv[2]);
const TOOLS = JSON.parse(process.argv[3]);
const QA_KEY = process.argv[4];
const sr = (f) => require(path.join(root, 'server', f));
const { createDecisionSettings } = sr('decision-settings.cjs');
const { createSystemOneRouter } = sr('system-one-router.cjs');
const { createToolGate } = sr('tool-gate.cjs');
function reply(mode, body) {
  if (mode.startsWith('status:')) return [Number(mode.slice(7)), '{}'];
  if (mode.startsWith('raw:')) return [200, mode.slice(4)];
  const req = JSON.parse(body);
  const typesafe = req.questions != null;
  const ids = typesafe ? Object.keys(req.questions.d.criteria) : req.options.map((o) => o.id);
  let sel, p = 0.9;
  if (mode === 'first') sel = ids[0];
  else if (mode === 'low') { sel = ids[0]; p = 0.55; }
  else if (mode === 'none') sel = ids.includes('none') ? 'none' : ids[ids.length - 1];
  else sel = mode.slice(5);
  const rest = (1 - p) / (ids.length - 1);
  const scores = Object.fromEntries(ids.map((i) => [i, i === sel ? p : rest]));
  return [200, JSON.stringify(typesafe ? { answers: { d: { probabilities: scores } } } : { selected: sel, scores, model: 'syn-service-model' })];
}
const BIAS = { search: { prefer: ['search', 'drive'], hint: 'The user framed this chat as a lookup.' },
  action: { hint: 'The user framed this chat as a request to get something done, so a tool is expected.' }, idea: { noForce: true } };
async function runCase(c) {
  const requests = [];
  const server = http.createServer((req, res) => {
    let body = '';
    req.on('data', (d) => { body += d; });
    req.on('end', () => {
      requests.push({ path: req.url, auth: typeof req.headers.authorization === 'string', authOk: req.headers.authorization === `Bearer ${QA_KEY}`, body });
      const [status, text] = reply(c.mode, body);
      setTimeout(() => { res.writeHead(status, { 'content-type': 'application/json' }); res.end(text); }, c.delayMs || 0);
    });
  });
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  const url = c.noBackend ? '' : `http://127.0.0.1:${server.address().port}`;
  const saved = JSON.stringify({ url, timeoutMs: c.timeoutMs, ...(c.model ? { model: c.model } : {}) });
  const env = { COWORK_DECISION_URL: url, ...(c.key ? { COWORK_DECISION_API_KEY: QA_KEY } : {}) };
  const ds = createDecisionSettings({ store: { get: () => saved }, env });
  const logs = [];
  let out;
  if (c.kind === 's1') {
    // core main 0c6f99f: the deadline is the env's (read at construction), never the settings' timeoutMs.
    const router = createSystemOneRouter({ enabled: () => true, roles: () => c.roles, getBackend: ds.backend,
      env: c.deadlineEnv === undefined ? {} : { NOEVIA_RUST_MODEL_DECIDER_DEADLINE_MS: c.deadlineEnv }, fallback: async () => 'fast', log: (e) => logs.push(['route', e]) });
    out = await router.classifyWithDetails(c.message);
  } else {
    let tgBackend = null, tgDecisions = null;
    const gate = createToolGate({ enabled: () => true, isWriteTool: () => false, deadlineMs: () => ds.get().timeoutMs,
      log: (e) => logs.push(['tool-gate', e]), limits: () => ds.backend()?.limits || null,
      wording: () => sr('decision-wording.cjs').normalizeWording(ds.backend()?.wording) || 'standard',
      unavailable: () => ds.unavailable('choice'),
      decide: (request) => { const b = ds.backend(); if (!b) throw Error('Decision service unavailable');
        if (b !== tgBackend) { tgBackend = b; tgDecisions = sr('decision/index.cjs').createDecisions({ backends: { configured: b }, chains: { 'tool.gate': ['configured'] } }); }
        return tgDecisions.decide(request); } });
    out = await gate.evaluate(c.message, TOOLS, ...(c.bias ? [BIAS[c.bias]] : []));
  }
  // let a deadline case's late reply land before the server closes
  await new Promise((r) => setTimeout(r, (c.delayMs || 0) + 50));
  server.close();
  return { name: c.name, requests, out, logs };
}
(async () => {
  const results = [];
  for (const c of cases) results.push(await runCase(c));
  process.stdout.write(JSON.stringify(results));
  process.exit(0);
})().catch((e) => { console.error(e); process.exit(1); });
"#;

/// A recorded request: path, whether an Authorization header came, whether it was the QA key, body.
type Seen = Arc<Mutex<Vec<(String, bool, bool, String)>>>;

async fn stub(mode: String, delay_ms: u64) -> (String, Seen) {
    let seen: Seen = Arc::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let s = Arc::clone(&seen);
    let app = axum::Router::new().fallback(move |req: axum::extract::Request| {
        let s = Arc::clone(&s);
        let mode = mode.clone();
        async move {
            let path = req.uri().path().to_owned();
            let auth = req
                .headers()
                .get("authorization")
                .map(|v| v.to_str().unwrap_or("").to_owned());
            let bytes = axum::body::to_bytes(req.into_body(), 1 << 20)
                .await
                .unwrap();
            let body = String::from_utf8(bytes.to_vec()).unwrap();
            s.lock().unwrap().push((
                path,
                auth.is_some(),
                auth.as_deref() == Some(&format!("Bearer {QA_KEY}")),
                body.clone(),
            ));
            let (status, text) = reply(&mode, &body);
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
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

/// `decisionSettings.backend()` and `get().timeoutMs` for one case, through the front's own store.
fn backend_for(
    url: &str,
    case: &JValue,
) -> (Option<noevia_server::decision_state::Backend>, JValue) {
    let dir = tempfile::tempdir().unwrap();
    let db = Connection::open(dir.path().join("cowork.db")).unwrap();
    db.execute_batch(include_str!(
        "../../../crates/server-store/tests/fixtures/node-schema.sql"
    ))
    .unwrap();
    let mut saved = vec![
        ("url", JValue::from(url)),
        ("timeoutMs", case.get("timeoutMs").clone()),
    ];
    if let Some(m) = case.get("model").as_str() {
        saved.push(("model", JValue::from(m)));
    }
    db.execute(
        "INSERT INTO settings(key,value) VALUES('decision:configuration',?1)",
        [js_json::stringify(&JValue::obj(saved)).unwrap()],
    )
    .unwrap();
    drop(db);
    let store = Store::open(dir.path()).unwrap();
    let key = case.get("key").truthy();
    let u = url.to_owned();
    let state = DecisionState::new(DecisionEnv::from_lookup(&|k| match k {
        "COWORK_DECISION_URL" => Some(u.clone()),
        "COWORK_DECISION_API_KEY" if key => Some(QA_KEY.to_owned()),
        _ => None,
    }));
    let out = store
        .read(|r| Ok((state.backend(r)?, state.timeout_ms(r)?)))
        .unwrap();
    drop(store);
    out
}

/// Timings are measured, not compared.
fn untimed(v: &JValue) -> JValue {
    match v {
        JValue::Obj(items) => JValue::Obj(
            items
                .iter()
                .map(|(k, v)| {
                    let v = if (k == "ms" || k == "latencyMs" || k == "elapsedMs")
                        && v.as_num().is_some()
                    {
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

fn bias_of(name: Option<&str>) -> Option<chat_prepare::frame::GateBias> {
    match name? {
        "search" => Some(chat_prepare::frame::GateBias {
            prefer: &["search", "drive"],
            hint: Some("The user framed this chat as a lookup."),
            no_force: false,
        }),
        "idea" => Some(chat_prepare::frame::GateBias {
            prefer: &[],
            hint: None,
            no_force: true,
        }),
        _ => panic!("bias"),
    }
}

async fn run_native(case: &JValue) -> (Vec<(String, bool, bool, String)>, JValue, Vec<JValue>) {
    let mode = case.get("mode").as_str().unwrap().to_owned();
    let delay = case.get("delayMs").as_num().unwrap_or(0.0) as u64;
    let (url, seen) = stub(mode, delay).await;
    let url = if case.get("noBackend").truthy() {
        String::new()
    } else {
        url
    };
    let (backend, timeout) = backend_for(&url, case);
    let message = case.get("message").as_str().unwrap();
    let mut logs = Vec::new();
    let out = if case.get("kind").as_str() == Some("s1") {
        let backend = backend.expect("s1 case has a backend");
        let roles = case.get("roles").clone();
        let wording = JValue::from(backend.wording);
        let id = JValue::from("decision-service");
        let router = chat_prepare::system_one::Router {
            roles: &roles,
            enabled: true,
            backend: Some(chat_prepare::system_one::Backend {
                id: &id,
                wording: &wording,
            }),
            precheck: true,
            // noevia-rs#687: core main's sealed deadline, not the settings' timeoutMs.
            deadline_ms: chat_prepare::system_one::decision_deadline_from_env(
                case.get("deadlineEnv").as_str(),
            )
            .unwrap(),
            service_models: native::REPORTED_MODELS,
        };
        let chat_prepare::system_one::Start::Decide(request) = router.start(message) else {
            panic!("expected a decision call");
        };
        let result = match native::system_one_decide(&backend, &request).await {
            Ok(r) => r,
            Err(u) => return (Vec::new(), JValue::from(u.0), Vec::new()),
        };
        let role = router
            .accepted(&result)
            .unwrap_or(chat_prepare::roles::Role::Fast);
        let c = router.decided(&result, role);
        logs.push(JValue::Arr(vec![
            JValue::from("route"),
            native::system_one_log(&c.decision, &result),
        ]));
        JValue::obj([
            ("role", JValue::from(role.as_str())),
            ("routingDecision", c.decision),
        ])
    } else {
        let tools = match js_json::wtf16::parse(TOOLS).unwrap() {
            JValue::Arr(a) => a,
            _ => unreachable!(),
        };
        let cfg = native::GateConfig {
            backend: backend.as_ref(),
            timeout_ms: &timeout,
            bias: bias_of(case.get("bias").as_str()),
        };
        let gate = match native::gate_evaluate(message, &tools, &|_| true, &cfg).await {
            Ok(g) => g,
            Err(u) => return (Vec::new(), JValue::from(u.0), Vec::new()),
        };
        logs.push(JValue::Arr(vec![JValue::from("tool-gate"), gate.log]));
        JValue::obj([(
            "decision",
            gate.decision.unwrap_or_else(|| JValue::from("none")),
        )])
    };
    tokio::time::sleep(std::time::Duration::from_millis(delay + 50)).await;
    let seen = seen.lock().unwrap().clone();
    (seen, out, logs)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "live: needs node and NOEVIA_CORE_CHECKOUT (run with --ignored; fails if checkout missing)"]
async fn live_core_decision_client_parity_oracle() {
    let core = std::env::var_os("NOEVIA_CORE_CHECKOUT")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .expect("NOEVIA_CORE_CHECKOUT must point to a noevia-core checkout (oracle must not skip)");
    for rel in [
        "server/decision-settings.cjs",
        "server/decision-endpoint.cjs",
        "server/decision/index.cjs",
        "server/system-one-router.cjs",
        "server/tool-gate.cjs",
        "server/wasm/dav-parse.wasm",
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
        .arg(TOOLS)
        .arg(QA_KEY)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("node must run the decision oracle");
    assert!(
        out.status.success(),
        "node oracle failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let core_out = js_json::wtf16::parse(&String::from_utf8(out.stdout).unwrap()).unwrap();
    let JValue::Arr(core_cases) = core_out else {
        panic!("oracle output")
    };
    let JValue::Arr(cases) = js_json::wtf16::parse(CASES).unwrap() else {
        unreachable!()
    };
    assert_eq!(core_cases.len(), cases.len());
    let mut asked = 0usize;
    for (case, core_case) in cases.iter().zip(&core_cases) {
        let name = case.get("name").as_str().unwrap();
        assert_eq!(core_case.get("name").as_str(), Some(name));
        let (seen, out, logs) = run_native(case).await;
        // port-6f: TypeSafe (kev-0.8b) is native now; its tempered scores are compared below.
        assert_ne!(
            out.as_str(),
            Some("decision-typesafe"),
            "{name}: TypeSafe must not defer"
        );
        // 1. The requests sent to the decision service: same path, key presence and bytes.
        let core_seen: Vec<(String, bool, bool, String)> = match core_case.get("requests") {
            JValue::Arr(rs) => rs
                .iter()
                .map(|r| {
                    (
                        r.get("path").as_str().unwrap().to_owned(),
                        r.get("auth").truthy(),
                        r.get("authOk").truthy(),
                        r.get("body").as_str().unwrap().to_owned(),
                    )
                })
                .collect(),
            _ => panic!("{name}: requests"),
        };
        assert_eq!(seen, core_seen, "{name}: requests to the decision service");
        asked += seen.len();
        // 2. The outcome.
        let core_o = core_case.get("out");
        if case.get("kind").as_str() == Some("s1") {
            assert_eq!(out.get("role"), core_o.get("role"), "{name}: role");
            assert_eq!(
                js_json::stringify(&untimed(out.get("routingDecision"))),
                js_json::stringify(&untimed(core_o.get("routingDecision"))),
                "{name}: routingDecision"
            );
        } else {
            assert_eq!(
                js_json::stringify(out.get("decision")),
                js_json::stringify(core_o.get("decision")),
                "{name}: gate decision"
            );
        }
        // 3. The decision-log entries.
        assert_eq!(
            js_json::stringify(&untimed(&JValue::Arr(logs))),
            js_json::stringify(&untimed(core_case.get("logs"))),
            "{name}: decision log"
        );
    }
    assert!(
        asked >= 12,
        "the stubs must have been asked (asked {asked})"
    );
}
