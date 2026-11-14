//! The in-app MCP server's `project_search` tool answered by this front (council p21, MCP client
//! area): core `mcp-internal-tools.cjs` `project_search` as core's `mcp-internal.cjs` `createHandler`
//! answers it, with `rag.cjs` `searchProject` as the native search of `native_retrieval.rs`. It sits
//! beside track R13's read hook and track R14's write hook in the front's MCP call path
//! (mcp_call.rs `Backend::inapp_search`), so with the three switches on, core's loopback server keeps
//! only the Diary tools.
//!
//! Switch: `NOEVIA_RUST_INAPP_SEARCH=1` (read once; off by default). Off, every `project_search` call
//! goes to core's server as before.
//!
//! The handler, check by check (core's order):
//!
//! 1. `requireProject`: no project in the call (the token's `pid`), or none of that id in the
//!    account's store, is the error `this chat is not in a project, so there are no project files`;
//! 2. `String(args.query || '').trim()`; empty is the error `a query is required` (`args` is
//!    `params.arguments` when it is a plain object, else `{}`);
//! 3. `ragAvailable()` false is the text (not an error) [`NO_RETRIEVAL`];
//! 4. `searchProject(project.id, query, uid)`: no index, a removed account or a project the front
//!    deleted (an outbox tombstone) find nothing; else the native search's text hits, all of them
//!    (the cosine top `TOP_K`, or the reranker's keep);
//! 5. hits whose file is no longer in the project's file list are dropped; none left is the text
//!    `Nothing in this project matched "<query>".`;
//! 6. otherwise `[from <file>] <body>` per hit, joined by a blank line, cut by `clip` (8 000 UTF-16
//!    units, then `\n…[truncated]`).
//!
//! A throw is `ERROR: <message>` as an error result (`isError: true`), a return a plain text result.
//!
//! Leaves the call to core's server (answers `None`), so nothing is guessed:
//!
//! - core sent no `searchVersions` with the call (an older core): its in-process wanted versions
//!   (`rag.cjs` `fileVersions`, a re-index it runs itself) are what its search filters by, and only
//!   core knows them;
//! - `NOEVIA_RUST_RETRIEVAL` is not `on` (core's `searchProject` then searches itself, or compares in
//!   shadow), or the native search defers (shared engine target, unreadable configuration or
//!   reranker settings) or passes its deadline;
//! - this process cannot load the vector extension (core's `ragAvailable` is about core's own);
//! - a `query` that is not a string and not falsy (core's `String(x)` of a number, `true`, an object
//!   or an array), a call holding a character of U+10F800..=U+10FFFF, ids core's token would refuse,
//!   a body core's listener would refuse, an account that is gone or disabled (core's `runAs` and
//!   `userActive` decide those), an unreadable outbox;
//! - a `clip` cut through a surrogate pair (core's text then ends in a lone surrogate, which the
//!   front's MCP client refuses: a different answer).
use crate::native_retrieval::{Inputs, Mode, Outcome, STORE_DEADLINE};
use crate::App;
use js_json::{wtf16, JValue};
use project_retrieval::search::Versions;
use prompt_framing::js::{trim, units};
use std::path::Path;
use std::sync::{Arc, OnceLock};

/// The tool's name on core's in-app server.
pub const NAME: &str = "project_search";
/// mcp-internal-tools.cjs `clip`'s cap: `ports.cap`, core's `TOOL_RESULT_CAP`.
pub const CAP: usize = 8000;
/// core's text when its retrieval dependencies did not load.
pub const NO_RETRIEVAL: &str = "Retrieval is not available on this deployment, so the project could not be searched. Read a file by name instead.";
/// `requireProject`'s throw, as core's handler answers it.
pub const NO_PROJECT: &str =
    "ERROR: this chat is not in a project, so there are no project files";
/// The empty query's throw, as core's handler answers it.
pub const NO_QUERY: &str = "ERROR: a query is required";

/// `NOEVIA_RUST_INAPP_SEARCH=1`, read once.
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("NOEVIA_RUST_INAPP_SEARCH").as_deref() == Ok("1"))
}

/// core mcp-internal.cjs `textResult(text, isError)`.
pub fn text_result(text: String, is_error: bool) -> JValue {
    let mut items = vec![(
        "content".to_string(),
        JValue::Arr(vec![JValue::Obj(vec![
            ("type".to_string(), JValue::Str("text".into())),
            ("text".to_string(), JValue::Str(text)),
        ])]),
    )];
    if is_error {
        items.push(("isError".to_string(), JValue::Bool(true)));
    }
    JValue::Obj(items)
}

/// What the handler does before it searches.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// core's answer, already decided (a refusal as an error result).
    Answer(JValue),
    /// Search for this (trimmed) query.
    Search(String),
    /// Leave the call to core's server.
    Core,
}

/// Whether a string anywhere in `v` holds a character of U+10F800..=U+10FFFF (the front reads the
/// call with `js_json::parse`, where those are real characters, not the lone surrogates [`wtf16`]
/// keeps there).
fn reserved_in(v: &JValue) -> bool {
    let reserved = |s: &str| s.chars().any(|c| u32::from(c) >= wtf16::LONE_BASE);
    match v {
        JValue::Str(s) => reserved(s),
        JValue::Arr(items) => items.iter().any(reserved_in),
        JValue::Obj(items) => items.iter().any(|(k, v)| reserved(k) || reserved_in(v)),
        _ => false,
    }
}

/// Steps 1 and 2: `project` is the call's project as stored now (`None`: no project in the call or
/// none of that id).
pub fn prepare(project: Option<&JValue>, arguments: &JValue) -> Step {
    if reserved_in(arguments) {
        return Step::Core;
    }
    if project.is_none() {
        return Step::Answer(text_result(NO_PROJECT.into(), true));
    }
    // createHandler: a plain object, else `{}`.
    let query = if arguments.is_object() {
        arguments.get("query")
    } else {
        &JValue::Undefined
    };
    // `String(args.query || '')`: every falsy value is ''; a string is itself; anything else is
    // String()'s rendering, which is core's.
    let text = match query {
        JValue::Undefined | JValue::Null | JValue::Bool(false) => String::new(),
        JValue::Num(n) if *n == 0.0 || n.is_nan() => String::new(),
        JValue::Str(s) => s.clone(),
        _ => return Step::Core,
    };
    let u = units(&text);
    let trimmed = trim(&u);
    if trimmed.is_empty() {
        return Step::Answer(text_result(NO_QUERY.into(), true));
    }
    match String::from_utf16(trimmed) {
        Ok(q) => Step::Search(q),
        Err(_) => Step::Core,
    }
}

/// The names of the project's files now (`project.files[].name`; a name that is not a string can
/// match no hit).
pub fn present_files(project: &JValue) -> Vec<String> {
    match project.get("files") {
        JValue::Arr(files) => files
            .iter()
            .filter_map(|f| f.get("name").as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

/// mcp-internal-tools.cjs `clip`, or `None` when the cut would split a surrogate pair.
pub fn clip(text: &str) -> Option<String> {
    let u = units(text);
    if u.len() <= CAP {
        return Some(text.to_string());
    }
    let head = u.get(..CAP)?;
    // A high surrogate last: core's text would end in half a character.
    if head.last().is_some_and(|&c| (0xD800..0xDC00).contains(&c)) {
        return None;
    }
    let head = String::from_utf16(head).ok()?;
    Some(format!("{head}\n…[truncated]"))
}

/// Steps 5 and 6 over the search's hits, `(file, body)` in the search's order.
pub fn finish(query: &str, present: &[String], hits: &[(String, String)]) -> Option<JValue> {
    let usable: Vec<String> = hits
        .iter()
        .filter(|(file, _)| present.iter().any(|p| p == file))
        .map(|(file, body)| format!("[from {file}] {body}"))
        .collect();
    if usable.is_empty() {
        return Some(text_result(
            format!("Nothing in this project matched \"{query}\"."),
            false,
        ));
    }
    Some(text_result(clip(&usable.join("\n\n"))?, false))
}

/// core's in-app listener reads at most 256 KiB of request body (mcp-internal.cjs MAX_BODY_BYTES, a
/// 400 past it): a call whose JSON-RPC message would come near that is core's.
fn body_fits(arguments: &JValue) -> bool {
    const LISTENER_BYTES: usize = 256 * 1024;
    const ENVELOPE: usize = 1024;
    let args = js_json::stringify(arguments).map_or(usize::MAX, |a| a.len());
    args.saturating_add(NAME.len()).saturating_add(ENVELOPE) <= LISTENER_BYTES
}

/// The bytes of a JSON string as the token carries it (escapes included).
fn json_len(v: &str) -> usize {
    wtf16::stringify(&JValue::Str(v.to_string())).map_or(usize::MAX, |q| q.len())
}

/// The account's directory and the call's project as stored now, read on the blocking pool, or
/// `None` for core (no such account directory, an unreadable store).
fn lookup(data_dir: &Path, uid: &str, pid: Option<&str>) -> Option<(std::path::PathBuf, Option<JValue>)> {
    let (dir, project) = match pid {
        Some(id) => {
            let ctx = server_projects::Ctx {
                data_dir,
                user_id: uid,
                switch: server_store::RustProjects::owned(),
                now_ms: crate::identity::now_ms(),
            };
            server_projects::originals::project(ctx, id).ok()?
        }
        None => (server_projects::store::user_dir(data_dir, uid).ok()?, None),
    };
    dir.is_dir().then_some((dir, project))
}

/// The in-app server's JSON-RPC `result` for `project_search` called as `uid` in project `pid` (the
/// capability token's claims), or `None` to leave the call to core's server (module doc).
pub async fn answer(
    app: Arc<App>,
    uid: &str,
    pid: Option<&str>,
    name: &str,
    arguments: &JValue,
    versions: Option<&Versions>,
) -> Option<JValue> {
    if !enabled() || name != NAME {
        return None;
    }
    let versions = versions?.clone();
    // core's verifyToken refuses a token over 4 096 characters (a 401): a long id is core's.
    if uid.is_empty()
        || uid.len() > 200
        || pid.is_some_and(|p| json_len(p) > 2048)
        || !body_fits(arguments)
        || app.config.retrieval.mode != Mode::On
    {
        return None;
    }
    let data_dir = app.config.data_dir.clone()?;
    let (d, u, p) = (data_dir.clone(), uid.to_string(), pid.map(str::to_string));
    let (dir, project) = tokio::task::spawn_blocking(move || {
        if !crate::project_file_read::account_active(&d, &u) {
            return None;
        }
        lookup(&d, &u, p.as_deref())
    })
    .await
    .ok()
    .flatten()?;
    let query = match prepare(project.as_ref(), arguments) {
        Step::Answer(result) => return Some(result),
        Step::Core => return None,
        Step::Search(q) => q,
    };
    let project = project?;
    let project_id = project.get("id").as_str()?.to_string();
    // `ragAvailable()`: this process must be able to read an index at all; if not, core decides.
    embedding_worker::sqlite_vec_loader::register().ok()?;
    let present = present_files(&project);
    // `deletedByFront`: a project the front deleted finds nothing. An unreadable outbox is core's.
    let (probe, pid_probe) = (dir.clone(), project_id.clone());
    let tombstoned = tokio::task::spawn_blocking(move || {
        server_projects::outbox::tombstoned(&probe, &pid_probe)
    })
    .await
    .ok()?
    .ok()?;
    if tombstoned.is_some() {
        return finish(&query, &present, &[]);
    }
    let a = Arc::clone(&app);
    let rerank_env =
        tokio::task::spawn_blocking(move || crate::reranker_routes::effective_env(&a).ok())
            .await
            .ok()
            .flatten();
    let held = || app.config.maint.authority.held();
    let search = app.config.retrieval.retrieve(Inputs {
        data_dir: &data_dir,
        user: uid,
        project: &project_id,
        question: &query,
        start: app.config.start_id.as_deref().unwrap_or_default(),
        now_ms: crate::identity::now_ms() as f64,
        maintenance_held: &held,
        rerank_env: rerank_env.as_ref(),
        versions,
        limit: usize::MAX,
        until: Some(std::time::Instant::now() + STORE_DEADLINE - std::time::Duration::from_secs(1)),
    });
    let hits = match tokio::time::timeout(STORE_DEADLINE, search).await {
        Ok(Outcome::Hits(hits)) => hits,
        Ok(Outcome::Defer(_)) | Err(_) => return None,
    };
    let hits: Vec<(String, String)> = hits.into_iter().map(|h| (h.file, h.body)).collect();
    finish(&query, &present, &hits)
}

#[cfg(test)]
#[path = "inapp_search_tests.rs"]
mod tests;
