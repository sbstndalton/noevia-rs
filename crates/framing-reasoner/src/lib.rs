//! noevia-core's `server/framing-reasoner.cjs` reasoner completion and admission decision in Rust
//! (port queue 41a): [`EngineCompletion`] is `createEngineCompletion` (with
//! plan-constrained-decoding.cjs `requestPlanArtifact` / `constrainedPayload`), and
//! [`admit_reasoner`] is `admitReasoner`.
//!
//! A plain in-process handle: no route, no caller. The provider row (`getProvider(providerId)`),
//! the request headers (`providerHeaders`) and the HTTP client (`fetch`) are injected through
//! [`CompletionDeps`], whose transport types are the role engine's, so the front can hand in the
//! transport it already builds. The keep list, the loaded answer model and the load guard are
//! inputs to [`admit_reasoner`]; reading them natively is a separate step.
//!
//! Switch for the later caller: [`SWITCH`] (`NOEVIA_RUST_REASONER_COMPLETION`). Nothing reads it
//! yet; unset will mean today's behaviour (core makes the call).
//!
//! Every behaviour is replayed against tests/fixtures/framing-reasoner.v1.json, recorded from the
//! Node code over a fake engine by tools/gen-fixtures.cjs (the sha256 of each source in
//! [`SOURCES`]): the exact request bodies, the retry sequence and the outcome of each reply.
//!
//! Strings are JS strings held the [`js_json::wtf16`] way: a lone surrogate in a message is sent
//! as `JSON.stringify` writes it, and one in the engine's reply comes back as the mapped character.
//!
//! # Named differences from Node
//!
//! - D1 Node's `complete` takes an `AbortSignal` and the caller races its own deadline. Here
//!   [`EngineCompletion::complete`] takes the caller's [`Cancel`] and an optional deadline itself;
//!   either one stops the request (the transport sees its cancel) and answers
//!   [`CompletionError::Cancelled`] / [`CompletionError::Deadline`]. The deadline needs a tokio
//!   runtime with the time driver. The deadline is fixed when `complete` is called, the timer
//!   wins over a result that is ready at the same poll, and no request (the retry included) is
//!   sent once either stop has fired.
//! - D2 `String(provider.baseUrl)` throws for an object with an own `toString`; here that is
//!   [`CompletionError::NoEngine`] (an error either way).
//! - D3 a reply `JSON.parse` would accept but [`js_json::wtf16::parse`] refuses (a number beyond
//!   the `f64` range, a character of U+10F800..=U+10FFFF) is [`CompletionError::Unsupported`]
//!   (Node resolves or fails on it further on; a caller falls back either way).
//! - D4 a non-2xx reply's body is cancelled here; Node leaves it unread.
//! - D5 redirects are refused (a compatibility change): Node's `fetch` follows a 3xx to wherever
//!   `Location` points, carrying the provider headers and the body along. The native completion
//!   does not follow: the transport injected through [`CompletionDeps::fetch`] must not follow
//!   redirects, and a 3xx it hands back is [`CompletionError::Status`] (no follow, no retry), so
//!   neither the provider authorization header nor the request body ever reaches the second
//!   origin. tests/redirect.rs pins this through a real loopback HTTP transport.

#![forbid(unsafe_code)]

pub mod keep;
use js_json::{wtf16, JValue};
use role_engine::{has_harmony_reasoning, supports_json_schema};
pub use role_engine::{Body, Cancel, Request, Response, TransportError};
use std::future::Future;
use std::time::Duration;
use tokio::time::Instant;

/// The environment switch the later caller reads (unset: core keeps making the call).
pub const SWITCH: &str = "NOEVIA_RUST_REASONER_COMPLETION";
/// `MAX_OUTPUT_TOKENS`.
pub const MAX_OUTPUT_TOKENS: u32 = 1200;
/// The reply body cap (`readCappedJson(r, 4 * 1024 * 1024)`).
pub const MAX_REPLY_BYTES: usize = 4 * 1024 * 1024;
/// `REJECTED`: the engine statuses that retry once unconstrained.
pub const REJECTED: [u16; 3] = [400, 422, 501];
/// The json_schema `name` the reasoner sends.
pub const SCHEMA_NAME: &str = "task_packet";
/// The reason an unconstrained call records (core uses it for both a provider without
/// `jsonSchemaParam` and a model with a harmony reasoning channel).
pub const UNCONSTRAINED_REASON: &str = "provider_unsupported";

/// The sha256 of every noevia-core file the fixture was recorded from.
pub const SOURCES: [(&str, &str); 4] = [
    (
        "framing-reasoner.cjs",
        "e2f8b6276338f0c02f5d124a20fe7d0e7d081ef49a619c96fe40faa0ab794968",
    ),
    (
        "plan-constrained-decoding.cjs",
        "5cc023774e794b0e3dce92821915578e24583058d7eea9a5f8c07f02829284be",
    ),
    (
        "http.cjs",
        "d9bc3d67258f4adcbd10bfaaf9e6674086110fbba079fe8f6678340d3a0080e0",
    ),
    (
        "sampling-recommendation.cjs",
        "af44ab5adb04d8f5de3e74a7724e4d1da872aa70d7152ca15ec275c14795ac41",
    ),
];

static UNDEFINED: JValue = JValue::Undefined;

// ── Admission ──────────────────────────────────────────────────────────────────────────────

/// Why the reasoner is not admitted (`admitReasoner`'s non-null answer).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// `'budget'`: it would load a second chat model or swap the answer model out.
    Budget,
}

impl Refusal {
    pub fn as_str(self) -> &'static str {
        match self {
            Refusal::Budget => "budget",
        }
    }
}

/// `admitReasoner({ model, answerModel, answerIsLocal, keep, loadRefusal })`: `None` admits.
///
/// Admitted when the reasoner IS the answer model already on the local engine, or when it is on
/// the keep-alongside list AND the load guard says it fits. `keep` is `None` when the value is not
/// an array (a missing list is `Some(&[])`, Node's default). `load_refusal` is the manager's load
/// guard when one is injected: `Ok(true)` is a truthy refusal, `Err(())` a throw; it is called
/// only when the model is on the list.
pub async fn admit_reasoner<F, Fut>(
    model: &str,
    answer_model: Option<&str>,
    answer_is_local: bool,
    keep: Option<&[String]>,
    load_refusal: Option<F>,
) -> Option<Refusal>
where
    F: FnOnce(String) -> Fut,
    Fut: Future<Output = Result<bool, ()>>,
{
    if answer_is_local && answer_model.is_some_and(|a| !a.is_empty() && a == model) {
        return None;
    }
    if !keep.is_some_and(|k| k.iter().any(|m| m == model)) {
        return Some(Refusal::Budget);
    }
    let Some(guard) = load_refusal else {
        return Some(Refusal::Budget);
    };
    match guard(model.to_owned()).await {
        Ok(false) => None,
        Ok(true) | Err(()) => Some(Refusal::Budget),
    }
}

// ── Completion ─────────────────────────────────────────────────────────────────────────────

/// Everything the completion uses from outside (`createEngineCompletion`'s options).
pub trait CompletionDeps: Send + Sync {
    type Body: Body;
    /// `getProvider(providerId)`: the local default engine's row with its effective
    /// capabilities attached, or `null` / `undefined`.
    fn provider(&self) -> JValue;
    /// `providerHeaders(provider, base)`; `base` is `[("Content-Type", "application/json")]`.
    fn headers(&self, provider: &JValue, base: Vec<(String, String)>) -> Vec<(String, String)>;
    /// `fetch(url, init)`: one POST; `cancel` stops it. Redirect policy (D5): the transport must
    /// not follow redirects; it hands the 3xx back, which is answered as
    /// [`CompletionError::Status`] (no retry, no follow).
    fn fetch(
        &self,
        req: Request,
        cancel: Cancel,
    ) -> impl Future<Output = Result<Response<Self::Body>, TransportError>> + Send;
}

/// Why a completion failed (Node throws; the caller falls back to the raw tool result).
#[derive(Debug, Clone, PartialEq)]
pub enum CompletionError {
    /// `no local engine`: no provider row or no `baseUrl`.
    NoEngine,
    /// `engine returned <status>`: a non-2xx reply (after the one retry where it applies).
    Status(u16),
    /// `fetch` or a body read failed.
    Transport(TransportError),
    /// The reply exceeded [`MAX_REPLY_BYTES`] (`code: 'too_large'`, status 502).
    TooLarge,
    /// The reply is not JSON (`JSON.parse` throws).
    InvalidJson,
    /// D3: JSON this port does not hold.
    Unsupported,
    /// `no content`: `choices[0].message.content` is not a string.
    NoContent,
    /// D1: the caller's cancel fired.
    Cancelled,
    /// D1: the caller's deadline passed.
    Deadline,
}

impl CompletionError {
    /// The HTTP status the Node error carries, where it has one.
    pub fn status(&self) -> Option<u16> {
        match self {
            CompletionError::Status(s) => Some(*s),
            CompletionError::TooLarge => Some(502),
            _ => None,
        }
    }
}

/// `{ model, messages, stream: false, temperature: 0, max_tokens: MAX_OUTPUT_TOKENS }`.
pub fn payload(model: &str, messages: &JValue) -> JValue {
    JValue::obj([
        ("model", model.into()),
        ("messages", messages.clone()),
        ("stream", false.into()),
        ("temperature", JValue::Num(0.0)),
        ("max_tokens", MAX_OUTPUT_TOKENS.into()),
    ])
}

/// `constrainedPayload(payload, constraint)` with the reasoner's json_schema fields: the plain
/// payload, then `response_format`, then `chat_template_kwargs: { enable_thinking: false }`.
pub fn constrained_payload(model: &str, messages: &JValue, schema: &JValue) -> JValue {
    let JValue::Obj(mut items) = payload(model, messages) else {
        return JValue::Undefined;
    };
    let json_schema = JValue::obj([
        ("name", SCHEMA_NAME.into()),
        ("strict", true.into()),
        ("schema", schema.clone()),
    ]);
    items.push((
        "response_format".into(),
        JValue::obj([("type", "json_schema".into()), ("json_schema", json_schema)]),
    ));
    items.push((
        "chat_template_kwargs".into(),
        JValue::obj([("enable_thinking", false.into())]),
    ));
    JValue::Obj(items)
}

/// Whether the call is constrained: the provider declares `jsonSchemaParam: true` and the model
/// family's reasoning channel can be switched off (no harmony format).
pub fn constrained(provider: &JValue, model: &str) -> bool {
    supports_json_schema(provider) && !has_harmony_reasoning(model)
}

/// `${String(baseUrl).replace(/\/+$/, '').replace(/\/v1$/, '')}/v1/chat/completions`.
pub fn completions_url(base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    let root = trimmed.strip_suffix("/v1").unwrap_or(trimmed);
    format!("{root}/v1/chat/completions")
}

/// `body?.choices?.[0]?.message?.content` when it is a string.
pub fn content_of(body: &JValue) -> Option<String> {
    let first = match body.get("choices") {
        JValue::Arr(items) => items.first().unwrap_or(&UNDEFINED),
        choices @ JValue::Obj(_) => choices.get("0"),
        _ => &UNDEFINED,
    };
    first
        .get("message")
        .get("content")
        .as_str()
        .map(str::to_owned)
}

/// `createEngineCompletion({ getProvider, providerHeaders, providerId, fetch })`.
pub struct EngineCompletion<D> {
    deps: D,
}

impl<D: CompletionDeps> EngineCompletion<D> {
    pub fn new(deps: D) -> Self {
        EngineCompletion { deps }
    }

    pub fn deps(&self) -> &D {
        &self.deps
    }

    /// `complete({ model, messages, schema, signal })`: the message text, or why not. The
    /// constrained request goes first where [`constrained`] holds; an engine rejection
    /// ([`REJECTED`]) is retried once unconstrained, anything else is the answer.
    pub async fn complete(
        &self,
        model: &str,
        messages: &JValue,
        schema: &JValue,
        cancel: &Cancel,
        deadline: Option<Duration>,
    ) -> Result<String, CompletionError> {
        // The deadline starts now, before the first poll; the timer is polled before the work,
        // and every send checks both stops first, so a rejection that is already settled cannot
        // issue its retry past the deadline or after a cancel.
        // A deadline past what the clock can hold (`Duration::MAX`) is no deadline: the far-future
        // sleep it stands for never fires (sbstndalton/noevia#3054).
        let at = deadline.and_then(|d| Instant::now().checked_add(d));
        let stops = Stops { cancel, at };
        let inner = Cancel::new();
        let expiry = async {
            match at {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        let out = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(CompletionError::Cancelled),
            _ = expiry => Err(CompletionError::Deadline),
            r = self.run(model, messages, schema, &inner, &stops) => r,
        };
        if matches!(
            out,
            Err(CompletionError::Cancelled | CompletionError::Deadline)
        ) {
            inner.cancel();
        }
        out
    }

    async fn run(
        &self,
        model: &str,
        messages: &JValue,
        schema: &JValue,
        cancel: &Cancel,
        stops: &Stops<'_>,
    ) -> Result<String, CompletionError> {
        let provider = self.deps.provider();
        let base = provider.get("baseUrl");
        if !base.truthy() {
            return Err(CompletionError::NoEngine);
        }
        let base = js_json::to_js_string(base).map_err(|_| CompletionError::NoEngine)?;
        let url = completions_url(&base);
        let body = if constrained(&provider, model) {
            let first = self
                .send(
                    &url,
                    &provider,
                    &constrained_payload(model, messages, schema),
                    cancel,
                    stops,
                )
                .await;
            match first {
                Err(CompletionError::Status(s)) if REJECTED.contains(&s) => {
                    self.send(&url, &provider, &payload(model, messages), cancel, stops)
                        .await?
                }
                other => other?,
            }
        } else {
            self.send(&url, &provider, &payload(model, messages), cancel, stops)
                .await?
        };
        content_of(&body).ok_or(CompletionError::NoContent)
    }

    async fn send(
        &self,
        url: &str,
        provider: &JValue,
        payload: &JValue,
        cancel: &Cancel,
        stops: &Stops<'_>,
    ) -> Result<JValue, CompletionError> {
        stops.check()?;
        let headers = self.deps.headers(
            provider,
            vec![("Content-Type".into(), "application/json".into())],
        );
        let req = Request {
            url: url.to_owned(),
            method: "POST",
            headers,
            body: wtf16::stringify(payload),
            timeout_ms: None,
        };
        let mut r = self
            .deps
            .fetch(req, cancel.clone())
            .await
            .map_err(CompletionError::Transport)?;
        if !(200..300).contains(&r.status) {
            r.body.cancel();
            return Err(CompletionError::Status(r.status));
        }
        let bytes = read_capped(&mut r.body, MAX_REPLY_BYTES).await?;
        match wtf16::parse(&String::from_utf8_lossy(&bytes)) {
            Ok(v) => Ok(v),
            Err(wtf16::Refusal::Invalid) => Err(CompletionError::InvalidJson),
            Err(wtf16::Refusal::Unsupported) => Err(CompletionError::Unsupported),
        }
    }
}

/// The caller's cancel and the deadline instant, checked before every request is sent.
struct Stops<'a> {
    cancel: &'a Cancel,
    at: Option<Instant>,
}

impl Stops<'_> {
    fn check(&self) -> Result<(), CompletionError> {
        if self.cancel.is_cancelled() {
            return Err(CompletionError::Cancelled);
        }
        if self.at.is_some_and(|at| Instant::now() >= at) {
            return Err(CompletionError::Deadline);
        }
        Ok(())
    }
}

/// http.cjs `readCappedText` as `readCappedJson` uses it: at most `cap` bytes; a body with more
/// on offer (a chunk past the cap, or any chunk after exactly `cap`) is cancelled and too large.
/// A failed read after exactly `cap` bytes counts as the end, as in Node.
async fn read_capped<B: Body>(body: &mut B, cap: usize) -> Result<Vec<u8>, CompletionError> {
    let mut buf = Vec::new();
    while buf.len() < cap {
        match body.read().await.map_err(CompletionError::Transport)? {
            None => return Ok(buf),
            Some(chunk) => {
                if chunk.len() > cap - buf.len() {
                    body.cancel();
                    return Err(CompletionError::TooLarge);
                }
                buf.extend_from_slice(&chunk);
            }
        }
    }
    if let Ok(Some(_)) = body.read().await {
        body.cancel();
        return Err(CompletionError::TooLarge);
    }
    Ok(buf)
}
