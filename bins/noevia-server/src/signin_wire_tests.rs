//! The sign-in transport in the front over real HTTP: core's recorded cases
//! (crates/signin-transport/tests/fixtures/node-transport.v1.json) replayed through the front's
//! client against a loopback stub backend, plus the texts, the signal, the broker mapping, the
//! redirect refusal and the abort.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use super::*;
use crate::chatgpt_oauth_routes::{transport, Settings};
use http_body_util::BodyExt;
use std::collections::VecDeque;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../crates/signin-transport/tests/fixtures/node-transport.v1.json"
);

/// Every test's waits end by this.
const DEADLINE: Duration = Duration::from_secs(20);

fn fixture() -> JValue {
    js_json::parse(&std::fs::read_to_string(FIXTURE).unwrap()).unwrap()
}

fn s(v: &JValue) -> String {
    v.as_str()
        .unwrap_or_else(|| panic!("not a string: {v:?}"))
        .to_owned()
}

/// The recorder's scrub: product words become neutral words of the same length.
fn scrub(text: &str) -> String {
    [
        ("ChatGPT", "Service"),
        ("chatgpt", "service"),
        ("Codex", "Relay"),
        ("codex", "relay"),
        ("OpenAI", "Vendor"),
        ("openai", "vendor"),
    ]
    .iter()
    .fold(text.to_owned(), |t, (a, b)| t.replace(a, b))
}

fn b64(text: &str) -> Vec<u8> {
    let val = |c: u8| -> u32 {
        u32::from(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => panic!("bad base64"),
        })
    };
    let bytes: Vec<u8> = text.bytes().filter(|&c| c != b'=').collect();
    let mut out = Vec::new();
    for chunk in bytes.chunks(4) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |acc, (i, &c)| acc | (val(c) << (18 - 6 * i)));
        for i in 0..chunk.len().saturating_sub(1) {
            out.push((n >> (16 - 8 * i)) as u8);
        }
    }
    out
}

/// The fixture's texts and header names (already scrubbed).
fn fixture_transport(f: &JValue, base_url: &str) -> Transport {
    let t = f.get("texts");
    Transport {
        texts: Texts {
            label: s(t.get("label")),
            disconnected: s(t.get("disconnected")),
            reconnect: s(t.get("reconnect")),
            transient: s(t.get("transient")),
            not_included: s(t.get("notIncluded")),
            source: s(t.get("source")),
        },
        protocol: Protocol {
            account_header: "service-account-id".into(),
            region_header: "x-vendor-fedramp".into(),
            user_agent: s(f.get("userAgent")),
        },
        base_url: base_url.to_owned(),
    }
}

#[test]
fn texts_and_header_names_are_cores() {
    let f = fixture();
    let settings = Settings::from_lookup(&|_: &str| None, Some("0"));
    let ours = transport(&settings);
    let want = fixture_transport(&f, "");
    let t = &ours.texts;
    let scrubbed = Texts {
        label: scrub(&t.label),
        disconnected: scrub(&t.disconnected),
        reconnect: scrub(&t.reconnect),
        transient: scrub(&t.transient),
        not_included: scrub(&t.not_included),
        source: scrub(&t.source),
    };
    assert_eq!(scrubbed, want.texts);
    assert_eq!(
        scrub(&ours.protocol.account_header),
        want.protocol.account_header
    );
    assert_eq!(
        scrub(&ours.protocol.region_header),
        want.protocol.region_header
    );
    // The recorder ran core without a package version ("0"); the front's settings were built so too.
    assert_eq!(scrub(&ours.protocol.user_agent), want.protocol.user_agent);
    assert!(!ours.base_url.ends_with('/'));
    // A loopback QA backend keeps its path, without the trailing slash.
    let qa = Settings::from_lookup(
        &|k: &str| {
            (k == "NOEVIA_QA_CHATGPT_CODEX_BASE").then(|| "http://127.0.0.1:9/x/".to_owned())
        },
        None,
    );
    assert_eq!(transport(&qa).base_url, "http://127.0.0.1:9/x");
}

#[test]
fn the_caps_token_is_exact() {
    assert!(offered("a,signin-transport-v1"));
    assert!(offered(" signin-transport-v1 , b"));
    assert!(!offered(""));
    assert!(!offered("signin-transport-v10"));
    assert!(!offered("signin-transport"));
    // chat-upstream refusal::caps' limit (noevia#2754 item 4): 1000 UTF-16 units still name the
    // token, 1001 name nothing; a non-BMP character counts two units.
    let pad = |n: usize| format!("signin-transport-v1,{}", "x".repeat(n - 20));
    assert_eq!(pad(1000).encode_utf16().count(), 1000);
    assert!(offered(&pad(1000)));
    assert!(!offered(&pad(1001)));
    let wide = format!("signin-transport-v1,{}", "\u{1F600}".repeat(490));
    assert_eq!(wide.encode_utf16().count(), 1000);
    assert!(offered(&wide));
    assert!(!offered(&format!("{wide}x")));
    assert!(!offered(",,"));
}

#[test]
fn file_signal_is_cores() {
    use std::os::unix::fs::MetadataExt;
    let dir = std::env::temp_dir().join(format!("qa-signin-signal-{}", uuid_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("changes.json");
    assert_eq!(file_signal(&file).as_deref(), Some(""), "missing file");
    std::fs::write(&file, "{}").unwrap();
    let m = std::fs::metadata(&file).unwrap();
    let first = file_signal(&file).unwrap();
    assert_eq!(
        first,
        format!(
            "{}:2:{}",
            m.ino(),
            i128::from(m.mtime()) * 1_000_000_000 + i128::from(m.mtime_nsec())
        )
    );
    // An atomic replace (the broker's write) moves the inode: the signal moves.
    let tmp = dir.join("changes.json.tmp");
    std::fs::write(&tmp, "{}").unwrap();
    std::fs::rename(&tmp, &file).unwrap();
    assert_ne!(file_signal(&file).unwrap(), first);
    // A path through a file is not "missing": the signal cannot be read.
    assert_eq!(file_signal(&file.join("x")), None);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn broker_answers_map_as_cores_store_client() {
    let e = Fail {
        status: 401,
        message: "again".into(),
        code: Some("reconnect"),
    };
    assert_eq!(
        refusal_of(&e),
        BrokerAnswer::Refused {
            error: Some("again".into()),
            status: Some(401.0),
            code: Some("reconnect".into()),
        }
    );
    let s = session_of("tok", "acct", true, Some(f64::INFINITY), "cipher");
    assert_eq!(s.expires_at, None, "a non-finite expiry is null");
    assert!(s.restricted_region);
    assert_eq!(s.generation, JValue::Str(generation_of("cipher")));
    assert!(!format!("{s:?}").contains("tok\""), "{s:?}");
}

// ── the stub backend ────────────────────────────────────────────────────────

/// One recorded backend answer.
#[derive(Clone)]
struct Scripted {
    status: u16,
    chunks: Vec<Vec<u8>>,
    labelled: bool,
    content_type: String,
    nobody: bool,
    fail_after: Option<usize>,
    throws: bool,
    /// Sent as is instead (redirect tests).
    raw: Option<String>,
    /// Hold the connection open after this many chunks until the client goes away (abort test).
    hold_after: Option<usize>,
}

impl Scripted {
    fn of(u: &JValue) -> Scripted {
        Scripted {
            status: u.get("status").as_num().map_or(200, |x| x as u16),
            chunks: match u.get("chunks") {
                JValue::Arr(items) => items.iter().map(|c| b64(&s(c))).collect(),
                _ => Vec::new(),
            },
            labelled: u.get("labelled").truthy(),
            content_type: u
                .get("contentType")
                .as_str()
                .unwrap_or("text/event-stream")
                .to_owned(),
            nobody: u.get("nobody").truthy(),
            fail_after: u.get("failAfter").as_num().map(|n| n as usize),
            throws: u.get("throws").as_str().is_some(),
            raw: None,
            hold_after: None,
        }
    }
}

/// What the stub received: the request head (lower-case header names) and body.
#[derive(Debug, Clone)]
struct Received {
    path: String,
    headers: Vec<(String, String)>,
    body: String,
}

#[derive(Default)]
struct StubState {
    script: VecDeque<Scripted>,
    /// Answered once the script is used up (core's fake: the text stream).
    default: Option<Scripted>,
    received: Vec<Received>,
    /// Set when a held connection saw the client go away.
    client_gone: bool,
}

type Stub = Arc<Mutex<StubState>>;

async fn read_request(sock: &mut TcpStream) -> Option<Received> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        let n = sock.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let path = lines.next()?.split(' ').nth(1)?.to_owned();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    let len: usize = headers
        .iter()
        .find(|(k, _)| k == "content-length")
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    let mut body = buf[head_end + 4..].to_vec();
    while body.len() < len {
        let n = sock.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    Some(Received {
        path,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

async fn answer(sock: &mut TcpStream, u: &Scripted, stub: &Stub) {
    if u.throws {
        // The connection closes before any answer: the client's send fails.
        return;
    }
    if let Some(raw) = &u.raw {
        let _ = sock.write_all(raw.as_bytes()).await;
        return;
    }
    let mut head = format!(
        "HTTP/1.1 {} QA\r\ncontent-type: {}\r\nconnection: close\r\n",
        u.status, u.content_type
    );
    if u.labelled {
        head.push_str("x-noevia-provider-message: 1\r\n");
    }
    if u.nobody || matches!(u.status, 204 | 304) {
        head.push_str("\r\n");
        let _ = sock.write_all(head.as_bytes()).await;
        return;
    }
    head.push_str("transfer-encoding: chunked\r\n\r\n");
    if sock.write_all(head.as_bytes()).await.is_err() {
        return;
    }
    for (i, c) in u.chunks.iter().enumerate() {
        if u.fail_after == Some(i) {
            // Cut mid-body: the chunked body never ends, the client's read fails.
            return;
        }
        if u.hold_after == Some(i) {
            break;
        }
        if c.is_empty() {
            continue;
        }
        let frame = [
            format!("{:x}\r\n", c.len()).into_bytes(),
            c.clone(),
            b"\r\n".to_vec(),
        ]
        .concat();
        if sock.write_all(&frame).await.is_err() {
            return;
        }
        let _ = sock.flush().await;
        // Let each chunk arrive as its own read where the network allows.
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    if u.fail_after == Some(u.chunks.len()) {
        return;
    }
    if u.hold_after.is_some() {
        // Wait (bounded) for the client to go away.
        let mut tmp = [0u8; 64];
        if let Ok(Ok(0) | Err(_)) = tokio::time::timeout(DEADLINE, sock.read(&mut tmp)).await {
            stub.lock().unwrap().client_gone = true;
        }
        return;
    }
    let _ = sock.write_all(b"0\r\n\r\n").await;
}

/// A loopback backend answering its script in order; its address.
async fn stub(state: StubState) -> (String, Stub) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stub: Stub = Arc::new(Mutex::new(state));
    let st = Arc::clone(&stub);
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let st = Arc::clone(&st);
            tokio::spawn(async move {
                let Some(req) = read_request(&mut sock).await else {
                    return;
                };
                let next = {
                    let mut g = st.lock().unwrap();
                    g.received.push(req);
                    g.script.pop_front().or_else(|| g.default.clone())
                };
                if let Some(u) = next {
                    answer(&mut sock, &u, &st).await;
                }
                let _ = sock.shutdown().await;
            });
        }
    });
    (format!("http://{addr}/api/"), stub)
}

// ── the fake broker ─────────────────────────────────────────────────────────

/// The case's broker answers, logging calls as core's fake did (generation as core's store client
/// sends it: a string).
struct FakeAccounts {
    catalogue: JValue,
    sessions: Mutex<VecDeque<JValue>>,
    calls: Mutex<Vec<JValue>>,
}

fn session_answer(v: &JValue) -> BrokerAnswer {
    if v.as_str() == Some("throw") {
        return BrokerAnswer::Unreachable;
    }
    if v.get("ok").as_bool() != Some(true) {
        return BrokerAnswer::Refused {
            error: v.get("error").as_str().map(str::to_owned),
            status: v.get("status").as_num(),
            code: v.get("code").as_str().map(str::to_owned),
        };
    }
    let x = v.get("session");
    BrokerAnswer::Ok(Session {
        access_token: s(x.get("accessToken")),
        account_id: s(x.get("accountId")),
        restricted_region: x.get("fedRamp").truthy(),
        expires_at: x.get("expiresAt").as_num(),
        generation: JValue::Str(js_string(x.get("generation"))),
    })
}

/// `String(v)` for the fixture's generations (numbers and strings).
fn js_string(v: &JValue) -> String {
    match v {
        JValue::Str(s) => s.clone(),
        JValue::Num(n) => js_json::stringify(&JValue::Num(*n)).unwrap(),
        other => js_json::stringify(other).unwrap(),
    }
}

impl Accounts for FakeAccounts {
    fn signal(&self) -> Option<String> {
        Some("sig-1".into())
    }
    async fn session(&self, user: &str, rejected: Option<&str>) -> BrokerAnswer {
        self.calls.lock().unwrap().push(JValue::Arr(vec![
            "session".into(),
            user.into(),
            rejected.map_or(JValue::Null, JValue::from),
        ]));
        let next = self.sessions.lock().unwrap().pop_front();
        session_answer(&next.unwrap_or(JValue::Str("throw".into())))
    }
    async fn reject(&self, user: &str, generation: &str) {
        self.calls.lock().unwrap().push(JValue::Arr(vec![
            "reject".into(),
            user.into(),
            generation.into(),
        ]));
    }
    async fn catalogue(&self, user: &str) -> Option<JValue> {
        self.calls
            .lock()
            .unwrap()
            .push(JValue::Arr(vec!["catalogue".into(), user.into()]));
        match &self.catalogue {
            JValue::Undefined => Some(
                js_json::parse(
                    r#"[{"slug":"m-large","effort":"medium","summary":"detailed","summaryParam":true,"levels":["low","medium","high","xhigh"]},{"slug":"m-small","summaryParam":false},{"slug":"m-none","summary":"none","summaryParam":true,"levels":[]},{"slug":"m-auto","summaryParam":true,"effort":""}]"#,
                )
                .unwrap(),
            ),
            c if c.get("ok").as_bool() == Some(true) => Some(c.get("models").clone()),
            _ => None,
        }
    }
}

/// What the chat loop read from the front's reply.
#[derive(Debug, Default)]
struct Read {
    status: u16,
    content_type: Option<String>,
    provider_message: Option<String>,
    text: String,
    read_error: bool,
    thrown: Option<String>,
}

async fn read_reply(answer: Answer<HttpBody>) -> Read {
    let res = match into_response(answer) {
        Ok(r) => r,
        Err(m) => {
            return Read {
                thrown: Some(m),
                ..Read::default()
            }
        }
    };
    let header = |n: &str| {
        res.headers()
            .get(n)
            .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
    };
    let mut out = Read {
        status: res.status().as_u16(),
        content_type: header("content-type"),
        provider_message: header("x-noevia-provider-message"),
        ..Read::default()
    };
    let mut body = res.into_body();
    let mut bytes = Vec::new();
    while let Some(frame) = body.frame().await {
        match frame {
            Ok(f) => {
                if let Some(d) = f.data_ref() {
                    bytes.extend_from_slice(d);
                }
            }
            Err(_) => {
                out.read_error = true;
                break;
            }
        }
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    out.text = text
        .strip_prefix('\u{FEFF}')
        .map_or(text.clone(), str::to_owned);
    out
}

/// What the native turn reads of the same answer (src/signin_turn.rs): the engine answer's
/// status and headers, and its body through `signin_turn::read` until it ends.
async fn read_turn(answer: Answer<HttpBody>) -> Read {
    use chat_turn::host::Read as TurnRead;
    let a = match crate::signin_turn::turn_answer(answer, None) {
        Ok(a) => a,
        Err(m) => {
            return Read {
                thrown: Some(m),
                ..Read::default()
            }
        }
    };
    let header = |n: &str| {
        a.headers
            .iter()
            .find(|(k, _)| k == n)
            .map(|(_, v)| v.clone())
    };
    let mut out = Read {
        status: a.status,
        content_type: header("content-type"),
        provider_message: header("x-noevia-provider-message"),
        ..Read::default()
    };
    let mut body = a.body;
    let mut bytes = Vec::new();
    loop {
        match crate::signin_turn::read(&mut body, std::future::pending::<()>()).await {
            TurnRead::Chunk(c) => bytes.extend_from_slice(&c),
            TurnRead::End => break,
            _ => {
                out.read_error = true;
                break;
            }
        }
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    out.text = text
        .strip_prefix('\u{FEFF}')
        .map_or(text.clone(), str::to_owned);
    out
}

/// Which reader a replay reads the answer with.
#[derive(Debug, Clone, Copy)]
enum Via {
    /// The HTTP reply (`into_response`).
    Reply,
    /// The native turn's engine answer (`signin_turn`).
    Turn,
}

/// One recorded case through the front's client against the stub.
async fn run_case(
    f: &JValue,
    input: &JValue,
    via: Via,
) -> (Read, Vec<Received>, Vec<JValue>, bool) {
    let default_stream = Scripted::of(&JValue::obj([
        ("status", JValue::Num(200.0)),
        ("chunks", f.get("streams").get("text").get("chunks").clone()),
    ]));
    let JValue::Arr(upstream) = input.get("upstream").clone() else {
        panic!()
    };
    let JValue::Arr(sessions) = input.get("sessions").clone() else {
        panic!()
    };
    let (base, stub) = stub(StubState {
        script: upstream.iter().map(Scripted::of).collect(),
        default: Some(default_stream),
        ..StubState::default()
    })
    .await;
    let transport = fixture_transport(f, &base);
    let mut wire = SigninWire {
        accounts: FakeAccounts {
            catalogue: input.get("catalogue").clone(),
            sessions: Mutex::new(sessions.into()),
            calls: Mutex::new(Vec::new()),
        },
        client: client().unwrap(),
    };
    let cache = Mutex::new(SessionCache::default());
    let url = input
        .get("url")
        .as_str()
        .unwrap_or("http://x/v1/chat/completions")
        .to_owned();
    let body = s(input.get("body"));
    let conversation = input.get("conversation").as_str().map(str::to_owned);
    let call = Call {
        texts: &transport.texts,
        protocol: &transport.protocol,
        base_url: &transport.base_url,
        user: "qa-user",
        conversation: conversation.as_deref(),
        url: &url,
        body: &body,
        now_ms: f.get("now").as_num().unwrap(),
        reply_uuid: "00000000-0000-4000-8000-000000000000",
    };
    let read = tokio::time::timeout(DEADLINE, async {
        let answer = fetch::fetch(&mut wire, &cache, &call).await;
        match via {
            Via::Reply => read_reply(answer).await,
            Via::Turn => read_turn(answer).await,
        }
    })
    .await
    .expect("a case finished within the deadline");
    let received = stub.lock().unwrap().received.clone();
    let calls = wire.accounts.calls.lock().unwrap().clone();
    let cache_empty = cache.into_inner().unwrap().is_empty();
    (read, received, calls, cache_empty)
}

/// Cases the HTTP wire cannot express as core's fake did, or whose port answer is a named
/// difference already pinned by the crate's replay.
fn skipped(input: &JValue) -> Option<&'static str> {
    let name = s(input.get("name"));
    // Named differences and late failures (crates/signin-transport/tests/node_replay.rs).
    if matches!(
        name.as_str(),
        "catalogueObject"
            | "catalogueString"
            | "catalogueNumber"
            | "catalogueNonArrayNoBody"
            | "catalogueNullEntry"
            | "bodyNull"
            | "noBody204"
            | "noBody304"
            | "streamFailAfterFinish"
            | "completeFailAfterError"
    ) {
        return Some("named");
    }
    // A null body with a status that has a body on the wire: HTTP sends an empty body instead.
    let JValue::Arr(up) = input.get("upstream") else {
        return None;
    };
    if up.iter().any(|u| u.get("nobody").truthy()) {
        return Some("no null body over HTTP");
    }
    None
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recorded_cases_over_real_http_match_core() {
    replay(Via::Reply).await;
}

/// The same 93 cases read as the native turn reads the sign-in row's engine answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recorded_cases_through_the_turn_reader_match_core() {
    replay(Via::Turn).await;
}

async fn replay(via: Via) {
    let f = fixture();
    let JValue::Arr(cases) = f.get("fetch").clone() else {
        panic!()
    };
    assert_eq!(cases.len(), 107);
    let mut wrong = Vec::new();
    let mut ran = 0;
    let mut skips: Vec<String> = Vec::new();
    for c in &cases {
        let (input, want) = (c.get("input"), c.get("output"));
        let name = s(input.get("name"));
        if skipped(input).is_some() {
            skips.push(name);
            continue;
        }
        ran += 1;
        let (got, received, calls, cache_empty) = run_case(&f, input, via).await;
        let mut check = |ok: bool, what: String| {
            if !ok {
                wrong.push(format!("{name}: {what}"));
            }
        };
        let failure_case = match input.get("upstream") {
            JValue::Arr(up) => up.iter().any(|u| {
                u.get("failAfter").as_num().is_some() || u.get("throws").as_str().is_some()
            }),
            _ => false,
        };
        if let Some(thrown) = want.get("thrown").as_str() {
            // core's fake rejects with its own text; over HTTP the client's texts are fetch's.
            let sends = match input.get("upstream") {
                JValue::Arr(up) => up.iter().any(|u| u.get("throws").as_str().is_some()),
                _ => false,
            };
            let expected = if sends { SEND_FAILED } else { READ_FAILED };
            check(
                got.thrown.as_deref() == Some(expected),
                format!("thrown {:?}, core {thrown}", got.thrown),
            );
        } else {
            check(got.thrown.is_none(), format!("thrown {:?}", got.thrown));
            check(
                f64::from(got.status) == want.get("status").as_num().unwrap_or(-1.0),
                format!("status {} vs {}", got.status, json(want.get("status"))),
            );
            check(
                got.content_type.as_deref() == want.get("contentType").as_str(),
                format!("content type {:?}", got.content_type),
            );
            check(
                got.provider_message.as_deref() == want.get("providerMessage").as_str(),
                format!("provider message {:?}", got.provider_message),
            );
            check(
                got.read_error == want.get("readError").as_str().is_some(),
                format!("read error {}", got.read_error),
            );
            // A failed answer's line can quote the failure's own text (core's fake's message
            // against fetch's): compared only where no failure text can appear.
            if !(failure_case && got.status != 200) {
                check(
                    got.text == s(want.get("text")),
                    format!("text\n port {}\n core {}", got.text, s(want.get("text"))),
                );
            }
        }
        // What reached the backend: core's requests, header by header, byte for byte.
        let JValue::Arr(sent) = want.get("sent").clone() else {
            panic!()
        };
        check(
            received.len() == sent.len(),
            format!("{} requests, core {}", received.len(), sent.len()),
        );
        for (r, w) in received.iter().zip(&sent) {
            check(r.path == "/api/responses", format!("path {}", r.path));
            check(r.body == s(w.get("body")), "body".into());
            if let JValue::Obj(h) = w.get("headers") {
                for (k, v) in h {
                    let ours = r
                        .headers
                        .iter()
                        .find(|(n, _)| n == k)
                        .map(|(_, x)| x.as_str());
                    check(ours == v.as_str(), format!("header {k}: {ours:?}"));
                }
            }
        }
        let want_calls: Vec<JValue> = match want.get("brokerCalls") {
            JValue::Arr(items) => items
                .iter()
                .map(|c| match c {
                    JValue::Arr(x) if x.first().and_then(JValue::as_str) == Some("reject") => {
                        JValue::Arr(vec![
                            x[0].clone(),
                            x[1].clone(),
                            JValue::Str(js_string(&x[2])),
                        ])
                    }
                    other => other.clone(),
                })
                .collect(),
            _ => Vec::new(),
        };
        check(
            json(&JValue::Arr(calls.clone())) == json(&JValue::Arr(want_calls.clone())),
            format!(
                "broker calls {} vs {}",
                json(&JValue::Arr(calls)),
                json(&JValue::Arr(want_calls))
            ),
        );
        if json(want.get("brokerCalls")).contains("\"reject\"") {
            check(cache_empty, "cache kept a rejected session".into());
        }
    }
    assert!(
        wrong.is_empty(),
        "{via:?}: {} differences over {ran} cases:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    // Exact counts and the exact skip set (noevia#2724 item 2): 93 replayed, 14 skipped by name.
    skips.sort();
    let mut want_skips = vec![
        // Named differences and late failures, pinned by the crate's replay.
        "bodyNull",
        "catalogueNonArrayNoBody",
        "catalogueNullEntry",
        "catalogueNumber",
        "catalogueObject",
        "catalogueString",
        "completeFailAfterError",
        "noBody204",
        "noBody304",
        "streamFailAfterFinish",
        // A null body with a status that has a body on the wire.
        "noBody200",
        "noBody200Stream",
        "noBody429",
        "noBody500",
    ];
    want_skips.sort_unstable();
    assert_eq!(skips, want_skips);
    assert_eq!(ran, 93, "ran {ran}, skipped {}", skips.len());
    assert_eq!(ran + skips.len(), cases.len());
}

fn json(v: &JValue) -> String {
    js_json::stringify(v).unwrap_or_default()
}

fn qa_accounts(sessions: usize) -> FakeAccounts {
    let ok = JValue::obj([
        ("ok", JValue::Bool(true)),
        (
            "session",
            JValue::obj([
                ("accessToken", JValue::from("tok-1")),
                ("accountId", JValue::from("acct-1")),
                ("fedRamp", JValue::Bool(false)),
                ("expiresAt", JValue::Num(4_000_000_000_000.0)),
                ("generation", JValue::from("g-1")),
            ]),
        ),
    ]);
    FakeAccounts {
        catalogue: JValue::Undefined,
        sessions: Mutex::new(std::iter::repeat_n(ok, sessions).collect()),
        calls: Mutex::new(Vec::new()),
    }
}

const QA_BODY: &str =
    r#"{"model":"m-large","messages":[{"role":"user","content":"q"}],"stream":true}"#;

#[tokio::test]
async fn a_redirect_is_refused_and_not_followed() {
    let (base, stub) = stub(StubState {
        script: VecDeque::from([Scripted {
            raw: Some(
                "HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:9/elsewhere\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    .into(),
            ),
            ..Scripted::of(&JValue::Undefined)
        }]),
        ..StubState::default()
    })
    .await;
    let settings = Settings::from_lookup(&|_: &str| None, None);
    let mut transport = transport(&settings);
    transport.base_url = base.trim_end_matches('/').to_owned();
    let mut wire = SigninWire {
        accounts: qa_accounts(1),
        client: client().unwrap(),
    };
    let cache = Mutex::new(SessionCache::default());
    let answer = tokio::time::timeout(
        DEADLINE,
        fetch_for(
            &mut wire,
            &cache,
            &transport,
            "qa-user",
            None,
            "http://x/v1/chat/completions",
            QA_BODY,
        ),
    )
    .await
    .unwrap();
    let read = read_reply(answer).await;
    assert_eq!(read.thrown.as_deref(), Some(SEND_FAILED));
    assert_eq!(
        stub.lock().unwrap().received.len(),
        1,
        "the redirect was not followed"
    );
}

#[tokio::test]
async fn dropping_the_reply_closes_the_backend_connection() {
    let f = fixture();
    let mut held = Scripted::of(&JValue::obj([
        ("status", JValue::Num(200.0)),
        ("chunks", f.get("streams").get("text").get("chunks").clone()),
    ]));
    held.hold_after = Some(1);
    let (base, stub) = stub(StubState {
        script: VecDeque::from([held]),
        ..StubState::default()
    })
    .await;
    let transport = fixture_transport(&f, base.trim_end_matches('/'));
    let mut wire = SigninWire {
        accounts: qa_accounts(1),
        client: client().unwrap(),
    };
    let cache = Mutex::new(SessionCache::default());
    let answer = tokio::time::timeout(
        DEADLINE,
        fetch_for(
            &mut wire,
            &cache,
            &transport,
            "qa-user",
            Some("chat-1"),
            "http://x/v1/chat/completions",
            QA_BODY,
        ),
    )
    .await
    .unwrap();
    let res = into_response(answer).unwrap();
    assert_eq!(res.status(), 200);
    let mut body = res.into_body();
    // The role chunk and the first part arrive while the backend holds the rest.
    let first = tokio::time::timeout(DEADLINE, body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let text = String::from_utf8_lossy(first.data_ref().unwrap()).into_owned();
    assert!(text.contains("\"role\":\"assistant\""), "{text}");
    // The turn is aborted: the reply is dropped, and with it the backend connection.
    drop(body);
    let gone = tokio::time::timeout(DEADLINE, async {
        loop {
            if stub.lock().unwrap().client_gone {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(gone.is_ok(), "the backend never saw the client go away");
}

#[tokio::test]
async fn the_cache_spans_calls_through_the_wire() {
    let f = fixture();
    let (base, stub) = stub(StubState {
        default: Some(Scripted::of(&JValue::obj([
            ("status", JValue::Num(200.0)),
            ("chunks", f.get("streams").get("text").get("chunks").clone()),
        ]))),
        ..StubState::default()
    })
    .await;
    let transport = fixture_transport(&f, base.trim_end_matches('/'));
    let mut wire = SigninWire {
        accounts: qa_accounts(1),
        client: client().unwrap(),
    };
    let cache = Mutex::new(SessionCache::default());
    for _ in 0..3 {
        let answer = tokio::time::timeout(
            DEADLINE,
            fetch_for(
                &mut wire,
                &cache,
                &transport,
                "qa-user",
                None,
                "http://x/v1/chat/completions",
                QA_BODY,
            ),
        )
        .await
        .unwrap();
        let read = read_reply(answer).await;
        assert_eq!(read.status, 200);
        assert!(read.text.ends_with("data: [DONE]\n\n"), "{}", read.text);
    }
    // One broker session ask for three calls inside the minute; three backend calls.
    let calls = wire.accounts.calls.lock().unwrap().clone();
    let asks = calls
        .iter()
        .filter(|c| json(c).contains("\"session\""))
        .count();
    assert_eq!(asks, 1, "{}", json(&JValue::Arr(calls)));
    assert_eq!(stub.lock().unwrap().received.len(), 3);
}

// ── noevia#2724 item 1 and the native turn's engine (src/signin_turn.rs) ────────────────────

/// A labelled backend answer carrying cookies, a challenge, an encoding and its own headers.
fn labelled_with_extra_headers() -> Scripted {
    Scripted {
        raw: Some(
            "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\nx-noevia-provider-message: 1\r\nset-cookie: qa=1\r\nwww-authenticate: Bearer realm=qa\r\nx-noevia-gate-refusal: 1\r\nx-backend-qa: 1\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}"
                .into(),
        ),
        ..Scripted::of(&JValue::Undefined)
    }
}

async fn qa_answer(script: Scripted) -> Answer<HttpBody> {
    let (base, _stub) = stub(StubState {
        script: VecDeque::from([script]),
        ..StubState::default()
    })
    .await;
    let f = fixture();
    let transport = fixture_transport(&f, base.trim_end_matches('/'));
    let mut wire = SigninWire {
        accounts: qa_accounts(1),
        client: client().unwrap(),
    };
    let cache = Mutex::new(SessionCache::default());
    tokio::time::timeout(
        DEADLINE,
        fetch_for(
            &mut wire,
            &cache,
            &transport,
            "qa-user",
            None,
            "http://x/v1/chat/completions",
            QA_BODY,
        ),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn a_pass_through_reply_carries_only_the_allow_listed_headers() {
    let res = into_response(qa_answer(labelled_with_extra_headers()).await).unwrap();
    assert_eq!(res.status(), 400);
    let mut names: Vec<String> = res
        .headers()
        .keys()
        .map(|k| k.as_str().to_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["content-type", "x-noevia-provider-message"]);
    let body = res.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..], b"{}");
}

#[tokio::test]
async fn a_pass_through_engine_answer_carries_only_the_allow_listed_headers() {
    let a = crate::signin_turn::turn_answer(qa_answer(labelled_with_extra_headers()).await, None)
        .unwrap();
    assert_eq!(a.status, 400);
    let mut names: Vec<&str> = a.headers.iter().map(|(k, _)| k.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["content-type", "x-noevia-provider-message"]);
    let (text, capped) = crate::signin_turn::text(a.body, 1024, std::future::pending()).await;
    assert_eq!((text.as_str(), capped), ("{}", false));
}

fn qa_engine(
    base: &str,
    accounts: Arc<FakeAccounts>,
) -> crate::signin_turn::SigninEngine<Arc<FakeAccounts>> {
    let f = fixture();
    crate::signin_turn::SigninEngine {
        accounts,
        client: client().unwrap(),
        transport: fixture_transport(&f, base.trim_end_matches('/')),
        user: "qa-user".into(),
        conversation: Some("chat-qa".into()),
    }
}

fn qa_request(timeout_ms: Option<u64>) -> chat_turn::host::EngineRequest {
    chat_turn::host::EngineRequest {
        url: "http://x/v1/chat/completions".into(),
        // A lease and a row key as the plain engine path would carry them: never sent here.
        headers: vec![
            ("authorization".into(), "Bearer qa-row-key".into()),
            ("x-noevia-lease".into(), "qa-lease".into()),
        ],
        body: QA_BODY.into(),
        stream: true,
        timeout_ms,
    }
}

#[tokio::test]
async fn the_engine_sends_the_brokers_headers_only_and_streams_to_the_end() {
    let f = fixture();
    let (base, stub) = stub(StubState {
        default: Some(Scripted::of(&JValue::obj([
            ("status", JValue::Num(200.0)),
            ("chunks", f.get("streams").get("text").get("chunks").clone()),
        ]))),
        ..StubState::default()
    })
    .await;
    let accounts = Arc::new(qa_accounts(1));
    let engine = qa_engine(&base, Arc::clone(&accounts));
    let cache = Mutex::new(SessionCache::default());
    let a = tokio::time::timeout(
        DEADLINE,
        engine.request_with(&cache, &qa_request(None), std::future::pending()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(a.status, 200);
    assert_eq!(
        a.headers,
        [("content-type".to_owned(), "text/event-stream".to_owned())]
    );
    let (text, capped) = tokio::time::timeout(
        DEADLINE,
        crate::signin_turn::text(a.body, 1 << 20, std::future::pending()),
    )
    .await
    .unwrap();
    assert!(!capped);
    assert!(text.contains("\"role\":\"assistant\""), "{text}");
    assert!(text.ends_with("data: [DONE]\n\n"), "{text}");
    let received = stub.lock().unwrap().received.clone();
    assert_eq!(received.len(), 1);
    let h = |n: &str| {
        received[0]
            .headers
            .iter()
            .find(|(k, _)| k == n)
            .map(|(_, v)| v.clone())
    };
    assert_eq!(h("authorization").as_deref(), Some("Bearer tok-1"));
    assert_eq!(h("x-noevia-lease"), None);
    assert!(
        received[0]
            .headers
            .iter()
            .all(|(_, v)| !v.contains("qa-row-key")),
        "the caller's key reached the backend"
    );
}

#[tokio::test]
async fn the_engine_answers_a_broker_refusal_as_cores_error() {
    let (base, stub) = stub(StubState::default()).await;
    // No session: the broker is not reached ("throw"), so the turn reads core's transient answer.
    let engine = qa_engine(&base, Arc::new(qa_accounts(0)));
    let cache = Mutex::new(SessionCache::default());
    let a = tokio::time::timeout(
        DEADLINE,
        engine.request_with(&cache, &qa_request(None), std::future::pending()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(a.status, 503);
    assert!(a
        .headers
        .contains(&("x-noevia-provider-message".to_owned(), "1".to_owned())));
    let (text, _) = crate::signin_turn::text(a.body, 1 << 16, std::future::pending()).await;
    let v = js_json::parse(&text).unwrap();
    assert_eq!(v.get("error").get("code").as_str(), Some("transient"));
    assert!(stub.lock().unwrap().received.is_empty(), "no backend call");
}

/// A stream whose backend sends its first part and then holds the connection.
async fn held_stream() -> (String, Stub) {
    let f = fixture();
    let mut held = Scripted::of(&JValue::obj([
        ("status", JValue::Num(200.0)),
        ("chunks", f.get("streams").get("text").get("chunks").clone()),
    ]));
    held.hold_after = Some(1);
    stub(StubState {
        script: VecDeque::from([held]),
        ..StubState::default()
    })
    .await
}

async fn wait_gone(stub: &Stub) -> bool {
    tokio::time::timeout(DEADLINE, async {
        loop {
            if stub.lock().unwrap().client_gone {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .is_ok()
}

#[tokio::test]
async fn a_read_past_the_request_deadline_fails_and_lets_the_backend_go() {
    use chat_turn::host::Read as TurnRead;
    let (base, stub) = held_stream().await;
    let engine = qa_engine(&base, Arc::new(qa_accounts(1)));
    let cache = Mutex::new(SessionCache::default());
    let a = tokio::time::timeout(
        DEADLINE,
        engine.request_with(&cache, &qa_request(Some(1_500)), std::future::pending()),
    )
    .await
    .unwrap()
    .unwrap();
    let mut body = a.body;
    let last = tokio::time::timeout(DEADLINE, async {
        loop {
            match crate::signin_turn::read(&mut body, std::future::pending()).await {
                TurnRead::Chunk(_) => continue,
                other => return other,
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(
        last,
        TurnRead::Failed(crate::signin_turn::ABORTED.to_owned())
    );
    // Later reads end; the backend connection was let go.
    assert_eq!(
        crate::signin_turn::read(&mut body, std::future::pending()).await,
        TurnRead::End
    );
    assert!(
        wait_gone(&stub).await,
        "the backend never saw the client go away"
    );
}

#[tokio::test]
async fn the_client_leaving_aborts_the_read_and_lets_the_backend_go() {
    use chat_turn::host::Read as TurnRead;
    let (base, stub) = held_stream().await;
    let engine = qa_engine(&base, Arc::new(qa_accounts(1)));
    let cache = Mutex::new(SessionCache::default());
    let a = tokio::time::timeout(
        DEADLINE,
        engine.request_with(&cache, &qa_request(None), std::future::pending()),
    )
    .await
    .unwrap()
    .unwrap();
    let mut body = a.body;
    // Read what the backend sent, then the client leaves while the backend holds the rest.
    let (left_tx, left_rx) = tokio::sync::oneshot::channel::<()>();
    let left = async move {
        let _ = left_rx.await;
    };
    let mut left = std::pin::pin!(left);
    let mut chunks = 0;
    let last = tokio::time::timeout(DEADLINE, async {
        let mut tx = Some(left_tx);
        loop {
            let r = tokio::time::timeout(
                Duration::from_millis(500),
                crate::signin_turn::read(&mut body, left.as_mut()),
            )
            .await;
            match r {
                Ok(TurnRead::Chunk(_)) => chunks += 1,
                Ok(other) => return other,
                // Nothing more is coming: the client goes away now.
                Err(_) => {
                    if let Some(t) = tx.take() {
                        let _ = t.send(());
                    }
                }
            }
        }
    })
    .await
    .unwrap();
    assert!(chunks >= 1, "the first part arrived");
    assert_eq!(last, TurnRead::Aborted);
    assert!(
        wait_gone(&stub).await,
        "the backend never saw the client go away"
    );
}

#[tokio::test]
async fn the_client_leaving_before_the_answer_ends_the_request() {
    let (base, stub) = held_stream().await;
    let engine = qa_engine(&base, Arc::new(qa_accounts(1)));
    let cache = Mutex::new(SessionCache::default());
    // Already gone: the request ends with the abort text, whatever the backend does.
    let r = tokio::time::timeout(
        DEADLINE,
        engine.request_with(&cache, &qa_request(None), std::future::ready(())),
    )
    .await
    .unwrap();
    assert_eq!(r.err().as_deref(), Some(crate::signin_turn::ABORTED));
    drop(stub);
}

// ── the sign-in row's host (src/signin_host.rs) over real HTTP ───────────────────────────────

fn qa_host_binding() -> crate::signin_host::SigninBinding {
    crate::signin_host::SigninBinding {
        url: "http://x/v1/chat/completions".into(),
        model: "m-large".into(),
        expires_ms: f64::INFINITY,
    }
}

#[tokio::test]
async fn a_turn_request_through_the_signin_host_streams_to_the_end() {
    use chat_turn::host::{Host, Read as TurnRead};
    let f = fixture();
    let (base, stub) = stub(StubState {
        default: Some(Scripted::of(&JValue::obj([
            ("status", JValue::Num(200.0)),
            ("chunks", f.get("streams").get("text").get("chunks").clone()),
        ]))),
        ..StubState::default()
    })
    .await;
    let inner = crate::signin_host::tests::FakeInner::new(1_000.0);
    let host = crate::signin_host::SigninHost::new(
        &inner,
        qa_engine(&base, Arc::new(qa_accounts(1))),
        qa_host_binding(),
        || Ok(()),
    );
    let a = tokio::time::timeout(DEADLINE, host.request(&qa_request(None)))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(a.status, 200);
    let mut body = a.body;
    let mut bytes = Vec::new();
    tokio::time::timeout(DEADLINE, async {
        loop {
            // The idle limit the loop passes is not applied to this row.
            match host.read(&mut body, Some(1)).await {
                TurnRead::Chunk(c) => bytes.extend_from_slice(&c),
                TurnRead::End => return,
                other => panic!("{other:?}"),
            }
        }
    })
    .await
    .unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    assert!(text.ends_with("data: [DONE]\n\n"), "{text}");
    assert_eq!(stub.lock().unwrap().received.len(), 1);
    // The inner host's engine, lease and manager were not used.
    let calls = inner.calls();
    for c in ["request", "lease", "health", "load", "read", "text"] {
        assert!(!calls.iter().any(|x| x == c), "{c} reached the inner host");
    }
}

#[tokio::test]
async fn the_client_leaving_mid_read_aborts_through_the_signin_host() {
    use chat_turn::host::{Host, Read as TurnRead};
    use std::sync::atomic::Ordering;
    let (base, stub) = held_stream().await;
    let inner = crate::signin_host::tests::FakeInner::new(1_000.0);
    let host = crate::signin_host::SigninHost::new(
        &inner,
        qa_engine(&base, Arc::new(qa_accounts(1))),
        qa_host_binding(),
        || Ok(()),
    );
    let a = tokio::time::timeout(DEADLINE, host.request(&qa_request(None)))
        .await
        .unwrap()
        .unwrap();
    let mut body = a.body;
    let reading = async {
        loop {
            match host.read(&mut body, None).await {
                TurnRead::Chunk(_) => continue,
                other => return other,
            }
        }
    };
    let leave = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        inner.left.store(true, Ordering::SeqCst);
    };
    let (last, ()) = tokio::time::timeout(DEADLINE, async { tokio::join!(reading, leave) })
        .await
        .unwrap();
    assert_eq!(last, TurnRead::Aborted);
    assert!(
        wait_gone(&stub).await,
        "the backend never saw the client go away"
    );
}

/// A prepared frame for a sign-in row turn (the shape core writes; chat-upstream's provider-host
/// test frame with the sign-in row's address and a catalogue model).
fn signin_frame() -> JValue {
    js_json::parse(
        r#"{"type":"prepared","v":1,"startedAt":1000,"model":"m-large","role":null,"auto":false,"effort":"default","thinkingOff":false,"sampling":{},
"provider":{"id":"qa-signin","label":"QA sign-in","localEngine":false,"capabilities":null},
"upstreamUrl":"http://x/v1/chat/completions","limitScope":"qa-scope",
"messages":[{"role":"system","content":"QA system prompt."},{"role":"user","content":"QA hello"}],
"tools":[],"routes":[],"writes":[],"public":[],"automaticOnlyWrites":[],"editTools":[],"routeNote":"",
"templateGate":false,"managerEnabled":false,"modelLease":false,
"chat":{"id":"qa-chat-1","contextId":"qa-chat-1","key":"qa-chat-1","grantScope":"project:qa-project","grantHolder":{"kind":"project","id":"qa-project"},"recentWrites":[],
"title":{"chatId":"qa-chat-1","listId":"qa-project","firstMessage":"QA hello","firstReply":true,"enabled":false}},
"turn":{"message":"QA hello","spaceId":null,"projectId":"qa-project","declineEndsReply":true,"record":true,"streamIdleMs":120000,"compactOnly":false,"sources":{"reply":[],"injected":[]}},
"skills":{"loaded":[],"enabled":[],"revokedInHistory":[],"imageWarning":"","coverageWarning":""}}"#,
    )
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_whole_native_turn_on_the_signin_row_streams_the_reply() {
    use chat_turn::native::{self, Ended, Helpers, Process};
    let f = fixture();
    let (base, stub) = stub(StubState {
        default: Some(Scripted::of(&JValue::obj([
            ("status", JValue::Num(200.0)),
            ("chunks", f.get("streams").get("text").get("chunks").clone()),
        ]))),
        ..StubState::default()
    })
    .await;
    let inner = crate::signin_host::tests::FakeInner::new(1_000.0);
    let host = crate::signin_host::SigninHost::new(
        &inner,
        qa_engine(&base, Arc::new(qa_accounts(4))),
        qa_host_binding(),
        || Ok(()),
    );
    let p = chat_turn::prepared::Prepared::read(&signin_frame()).unwrap();
    let helpers = Helpers {
        clean_search_args: &|n, a| chat_turn::helpers::clean_search_args(n, a).into_owned(),
        announces_tool_action: &chat_turn::helpers::announces_tool_action,
        announced_note: chat_turn::helpers::ANNOUNCED_NOTE,
        reduce_tool_result: &|t, cap| chat_turn::reduce::reduce_tool_result(t, cap).text,
        source_links: &chat_turn::helpers::source_links,
        fallback_text: &|s| chat_turn::helpers::fallback_text(s),
        final_answer_note: chat_turn::helpers::FINAL_ANSWER_NOTE,
        tool_result_cap: 8000,
    };
    let process = Process::default();
    let ended = tokio::time::timeout(DEADLINE, native::run(&host, &process, &helpers, &p))
        .await
        .unwrap();
    let events = inner.events.lock().unwrap().clone();
    assert_eq!(ended, Ended::Done, "{events:#?}");
    let all = events.join("\n");
    // The backend's text reached the client (as two parts or one, however the turn writes it).
    let hel = all.find("Hel").unwrap_or_else(|| panic!("{all}"));
    assert!(all[hel..].contains("lo"), "{all}");
    // Every engine request went to the sign-in backend; none to the inner host's engine.
    assert!(!stub.lock().unwrap().received.is_empty());
    let calls = inner.calls();
    for c in [
        "request",
        "lease",
        "health",
        "load",
        "read",
        "text",
        "mtp_evidence",
    ] {
        assert!(!calls.iter().any(|x| x == c), "{c} reached the inner host");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_whole_turn_planned_and_run_by_signin_drive_streams_the_reply() {
    use crate::signin_drive::{self, SigninCut};
    use chat_turn::native::{Ended, Helpers, Process};
    let f = fixture();
    let (base, stub) = stub(StubState {
        default: Some(Scripted::of(&JValue::obj([
            ("status", JValue::Num(200.0)),
            ("chunks", f.get("streams").get("text").get("chunks").clone()),
        ]))),
        ..StubState::default()
    })
    .await;
    let p = chat_turn::prepared::Prepared::read(&signin_frame()).unwrap();
    let cut = SigninCut {
        owner: "qa-user",
        conversation: Some("chat-qa"),
        url: "http://x/v1/chat/completions",
    };
    let planned =
        signin_drive::plan("skills,signin-transport-v1", "qa-user", &cut, &p, 1.0e15).unwrap();
    let inner = crate::signin_host::tests::FakeInner::new(1_000.0);
    let checks = std::sync::atomic::AtomicUsize::new(0);
    let check = signin_drive::account_check(
        |u: &str| {
            checks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(u == "qa-user")
        },
        "qa-user".to_owned(),
    );
    let helpers = Helpers {
        clean_search_args: &|n, a| chat_turn::helpers::clean_search_args(n, a).into_owned(),
        announces_tool_action: &chat_turn::helpers::announces_tool_action,
        announced_note: chat_turn::helpers::ANNOUNCED_NOTE,
        reduce_tool_result: &|t, cap| chat_turn::reduce::reduce_tool_result(t, cap).text,
        source_links: &chat_turn::helpers::source_links,
        fallback_text: &|s| chat_turn::helpers::fallback_text(s),
        final_answer_note: chat_turn::helpers::FINAL_ANSWER_NOTE,
        tool_result_cap: 8000,
    };
    let process = Process::default();
    let ended = tokio::time::timeout(
        DEADLINE,
        signin_drive::run(
            &inner,
            qa_engine(&base, Arc::new(qa_accounts(4))),
            planned,
            check,
            &process,
            &helpers,
            &p,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    let events = inner.events.lock().unwrap().clone();
    assert_eq!(ended, Ended::Done, "{events:#?}");
    let all = events.join("\n");
    let hel = all.find("Hel").unwrap_or_else(|| panic!("{all}"));
    assert!(all[hel..].contains("lo"), "{all}");
    // The account was re-checked before the request, and the request went to the sign-in backend.
    assert!(checks.load(std::sync::atomic::Ordering::SeqCst) >= 1);
    assert!(!stub.lock().unwrap().received.is_empty());
    let calls = inner.calls();
    for c in [
        "request",
        "lease",
        "health",
        "load",
        "read",
        "text",
        "mtp_evidence",
    ] {
        assert!(!calls.iter().any(|x| x == c), "{c} reached the inner host");
    }
}
