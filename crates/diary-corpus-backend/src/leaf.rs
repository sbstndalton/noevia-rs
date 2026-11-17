//! The `json-v1` leaf protocol the Python Diary calls with `DIARY_CORPUS_BACKEND_IMPL=rust`
//! (diary/agent/leaf_native.py: one JSON request on stdin, one JSON reply on stdout).
//!
//! Requests: `{"op": "open", "root", "volume_identity", "reader_uid"}` (the constructor; replies
//! the resolved root), then per call `{"op": "get" | "get_bounded" | "put" | "create_directory"
//! | "exists" | "list_dir", "root": <resolved root>, "volume_identity", "reader_uid", "path", …}`;
//! `{"op": "tenant_volume", "volumes": <DIARY_LOCAL_VOLUMES or null>, "user_id"}` and
//! `{"op": "check_volume", "root", "identity"}`. File bytes travel as standard base64.
//! Replies: `{"value": …}` or `{"error": {"type", "message"?, "errno"?, "filename"?, …}}`; a
//! malformed request is a non-zero exit (the caller's `LeafUnavailable`).
//!
//! The caller's duties (each call is its own process, with only PATH in its environment):
//! - expand `~` in `open.root` itself (the leaf has no HOME and refuses a `~` root);
//! - keep the backend's state: the write lock around `put` and `create_directory` (two
//!   concurrent create-only puts would otherwise both see "missing") and the closed flag
//!   (a `put` after `close` must be refused before any call);
//! - stay within the transport's caps: 96 MiB each way (a 64 MiB file in base64); past them
//!   the call is unavailable.
//!
//! `if_none_match: null` means no precondition (as any value other than `"*"`).

use crate::volume::{check_volume, tenant_volume};
use crate::{CorpusBackend, Error, LocalBackend, Put};
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use serde_json::{json, Value};
use std::path::Path;

/// A request the leaf cannot read: the process exits non-zero.
#[derive(Debug)]
pub struct BadRequest(pub &'static str);

fn text<'a>(req: &'a Value, key: &'static str) -> Result<&'a str, BadRequest> {
    req.get(key).and_then(Value::as_str).ok_or(BadRequest(key))
}

fn opt_text<'a>(req: &'a Value, key: &'static str) -> Result<Option<&'a str>, BadRequest> {
    match req.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(BadRequest(key)),
    }
}

fn uid(req: &Value) -> Result<Option<u32>, BadRequest> {
    match req.get("reader_uid") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .map(Some)
            .ok_or(BadRequest("reader_uid")),
    }
}

fn file(read: Option<(Vec<u8>, Option<String>)>) -> Value {
    match read {
        None => json!({"b64": null, "version": null}),
        Some((data, version)) => json!({"b64": STANDARD.encode(data), "version": version}),
    }
}

fn backend(req: &Value) -> Result<LocalBackend, BadRequest> {
    Ok(LocalBackend::from_resolved(
        text(req, "root")?.as_bytes().to_vec(),
        opt_text(req, "volume_identity")?.map(str::to_owned),
        uid(req)?,
    ))
}

/// Answer one request.
pub fn handle(req: &Value) -> Result<Value, BadRequest> {
    let op = text(req, "op")?;
    let result: Result<Value, Error> = match op {
        "open" => LocalBackend::open(
            text(req, "root")?,
            opt_text(req, "volume_identity")?,
            uid(req)?,
        )
        .and_then(|b| String::from_utf8(b.root().to_vec()).map_err(|_| Error::Unencodable))
        .map(|root| json!({"root": root})),
        "get" => backend(req)?.get(text(req, "path")?).map(file),
        "get_bounded" => {
            let limit = req
                .get("limit")
                .and_then(Value::as_i64)
                .ok_or(BadRequest("limit"))?;
            backend(req)?
                .get_bounded(text(req, "path")?, limit)
                .map(file)
        }
        "put" => {
            let data = STANDARD
                .decode(text(req, "b64")?)
                .map_err(|_| BadRequest("b64"))?;
            let put = Put {
                if_match: opt_text(req, "if_match")?.map(str::to_owned),
                if_none_match: match req.get("if_none_match") {
                    None => "*".to_owned(),
                    Some(_) => opt_text(req, "if_none_match")?
                        .unwrap_or_default()
                        .to_owned(),
                },
                max_retries: 5,
            };
            backend(req)?
                .put(text(req, "path")?, &data, &put)
                .map(|o| json!({"ok": o.ok, "version": o.version, "status": o.status}))
        }
        "create_directory" => backend(req)?
            .create_directory(text(req, "path")?)
            .map(|()| Value::Null),
        "exists" => backend(req)?.exists(text(req, "path")?).map(Value::Bool),
        "list_dir" => backend(req)?
            .list_dir(text(req, "path")?)
            .map(|entries| serde_json::to_value(entries).unwrap_or(Value::Null)),
        "tenant_volume" => tenant_volume(opt_text(req, "volumes")?, text(req, "user_id")?)
            .map(|v| json!({"volume": v})),
        "check_volume" => check_volume(Path::new(text(req, "root")?), text(req, "identity")?)
            .map(|()| Value::Null),
        _ => return Err(BadRequest("op")),
    };
    Ok(match result {
        Ok(value) => json!({"value": value}),
        Err(err) => json!({"error": err.to_json()}),
    })
}
