//! `framing-reasoner.cjs` `createEngineCompletion` with `plan-constrained-decoding.cjs`
//! `requestPlanArtifact`/`constrainedPayload`, as the brain builder's `complete`: one non-streaming chat
//! completion on the local default engine, constrained to the brain's JSON schema where the engine row
//! declares `jsonSchemaParam` and the model's reasoning channel can be switched off.
//!
//! The transport (the provider row's own headers, the HTTP call) is behind [`Post`]; everything else (URL,
//! body bytes, the one unconstrained retry after an engine rejection, the 4 MiB reply cap, the content
//! read) is here.

use js_json::JValue;

use crate::builder::{Completion, Message};
use crate::BoxFut;

/// `MAX_OUTPUT_TOKENS`.
pub const MAX_OUTPUT_TOKENS: f64 = 1200.0;
/// `readCappedJson(r, 4 * 1024 * 1024)`.
pub const MAX_REPLY_BYTES: usize = 4 * 1024 * 1024;
/// `REJECTED`: an engine that refuses the constraint fields; retried once without them.
pub const REJECTED: [u16; 3] = [400, 422, 501];
/// The `json_schema.name` core sends. It is the task packet's name also for a brain (core passes one
/// `complete` to both); the local engine ignores the name (noevia#2870 item 2).
pub const SCHEMA_NAME: &str = "task_packet";

/// The provider row `getProvider(providerId)` gives: its address and whether its capabilities declare
/// `jsonSchemaParam: true` (`supportsJsonSchema`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineRow {
    pub base_url: Option<String>,
    pub json_schema_param: bool,
}

/// One engine reply: the status and, for a 2xx, the body bytes as read (at most `MAX_REPLY_BYTES` + 1 kept,
/// so an over-long body is seen as such).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub status: u16,
    pub body: Vec<u8>,
}

/// The engine transport: `POST url` with `providerHeaders(row, { 'Content-Type': 'application/json' })` and
/// `body`. `Err` is a fetch that threw (network, abort).
pub trait Post: Send + Sync + 'static {
    /// The default provider row now (`None` = no row).
    fn row(&self) -> Option<EngineRow>;
    fn post(&self, url: String, body: Vec<u8>) -> BoxFut<Result<Reply, String>>;
}

/// `${String(baseUrl).replace(/\/+$/, '').replace(/\/v1$/, '')}/v1/chat/completions`.
pub fn completions_url(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    let base = base.strip_suffix("/v1").unwrap_or(base);
    format!("{base}/v1/chat/completions")
}

fn messages(messages: &[Message]) -> JValue {
    JValue::Arr(
        messages
            .iter()
            .map(|m| {
                JValue::obj([
                    ("role", JValue::from(m.role)),
                    ("content", JValue::Str(m.content.clone())),
                ])
            })
            .collect(),
    )
}

/// `{ model, messages, stream: false, temperature: 0, max_tokens: MAX_OUTPUT_TOKENS }`.
pub fn payload(req: &Completion) -> JValue {
    JValue::obj([
        ("model", JValue::Str(req.model.clone())),
        ("messages", messages(&req.messages)),
        ("stream", JValue::Bool(false)),
        ("temperature", JValue::Num(0.0)),
        ("max_tokens", JValue::Num(MAX_OUTPUT_TOKENS)),
    ])
}

/// `constrainedPayload(payload, constraint)` for the json_schema constraint: `response_format` added, and
/// `chat_template_kwargs` = the payload's (none here) with `enable_thinking: false`.
pub fn constrained_payload(req: &Completion) -> JValue {
    let JValue::Obj(mut o) = payload(req) else {
        return payload(req);
    };
    o.push((
        "response_format".to_string(),
        JValue::obj([
            ("type", JValue::from("json_schema")),
            (
                "json_schema",
                JValue::obj([
                    ("name", JValue::from(SCHEMA_NAME)),
                    ("strict", JValue::Bool(true)),
                    ("schema", req.schema.clone()),
                ]),
            ),
        ]),
    ));
    o.push((
        "chat_template_kwargs".to_string(),
        JValue::obj([("enable_thinking", JValue::Bool(false))]),
    ));
    JValue::Obj(o)
}

/// Whether the call is constrained: the row declares `jsonSchemaParam` and the model's reasoning channel can
/// be switched off by the template kwarg (`!hasHarmonyReasoning(model)`, `channel_reasoning` here).
pub fn constrained(row: &EngineRow, channel_reasoning: bool) -> bool {
    row.json_schema_param && !channel_reasoning
}

/// What one send came to (`send(body)` in core).
enum Sent {
    Ok(JValue),
    Status(u16),
}

async fn send<P: Post + ?Sized>(post: &P, url: &str, body: &JValue) -> Result<Sent, String> {
    // JSON.stringify: the transcript's lone surrogates (history is read lossless) go out as `\udxxx` escapes.
    let bytes = js_json::wtf16::stringify(body).ok_or("payload not serializable")?;
    let reply = post.post(url.to_string(), bytes.into_bytes()).await?;
    if !(200..=299).contains(&reply.status) {
        return Ok(Sent::Status(reply.status));
    }
    if reply.body.len() > MAX_REPLY_BYTES {
        return Err(format!(
            "reply exceeded the {} KB limit",
            MAX_REPLY_BYTES / 1024
        ));
    }
    // Buffer#toString('utf8'): invalid sequences become U+FFFD, a BOM is kept (and JSON.parse refuses it).
    // JSON.parse keeps a lone `\udxxx` escape in the content; so does wtf16::parse (council p26-1). Text that
    // already holds a character of the mapping's own range (U+10F800..) is refused: stricter only.
    let text = String::from_utf8_lossy(&reply.body);
    js_json::wtf16::parse(&text)
        .map(Sent::Ok)
        .map_err(|_| "reply is not JSON".to_string())
}

/// `body?.choices?.[0]?.message?.content` when it is a string (`[0]` of an object is its `"0"` key).
pub fn content_of(body: &JValue) -> Option<String> {
    let first = match body.get("choices") {
        JValue::Arr(choices) => choices.first()?,
        object @ JValue::Obj(_) => object.get("0"),
        _ => return None,
    };
    first
        .get("message")
        .get("content")
        .as_str()
        .map(str::to_string)
}

/// `complete({ model, messages, schema })`: the content text, or why there is none (core's rejection).
///
/// `channel_reasoning(model)` is `hasHarmonyReasoning` (role-engine's family table); it is a parameter so no
/// model family is named here.
pub async fn complete<P: Post + ?Sized>(
    post: &P,
    req: &Completion,
    channel_reasoning: impl Fn(&str) -> bool,
) -> Result<String, String> {
    let row = post.row().filter(|r| r.base_url.as_deref().is_some_and(|u| !u.is_empty()));
    let Some(row) = row else {
        return Err("no local engine".to_string());
    };
    let url = completions_url(row.base_url.as_deref().unwrap_or_default());
    let body = if constrained(&row, channel_reasoning(&req.model)) {
        // An engine rejection retries once unconstrained; anything else propagates.
        match send(post, &url, &constrained_payload(req)).await? {
            Sent::Ok(body) => body,
            Sent::Status(status) if REJECTED.contains(&status) => {
                unwrap(send(post, &url, &payload(req)).await?)?
            }
            Sent::Status(status) => return Err(format!("engine returned {status}")),
        }
    } else {
        unwrap(send(post, &url, &payload(req)).await?)?
    };
    content_of(&body).ok_or_else(|| "no content".to_string())
}

fn unwrap(sent: Sent) -> Result<JValue, String> {
    match sent {
        Sent::Ok(body) => Ok(body),
        Sent::Status(status) => Err(format!("engine returned {status}")),
    }
}
