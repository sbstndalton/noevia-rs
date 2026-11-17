//! `POST /v1/retrieval/files-context` on the store listener (council p19, retrieval area): core
//! `rag.cjs` `filesContext` asking the front through `rust-retrieval.cjs`, under a switch of its own,
//! `NOEVIA_RUST_FILES_CONTEXT` (`shadow` or `on`; unset = off), which counts only while
//! `NOEVIA_RUST_RETRIEVAL` (the search's, `/v1/retrieval/search`) is not off and never goes further
//! than it (noevia#2844). Token `rust-files-context-v1`.
//!
//! Body: `{user, projectId, query, files, external, attached, images, versions?, hits?}`.
//! - `files`: the readable sources as Node holds them, each with its `content` read (an external
//!   source's getter resolved by the client) and every other field as stored;
//! - `external`: per file, `source-text.cjs` `isExternal(f)` (its text is in its own file), so
//!   `lengthOf` reads the saved `chars` as Node does;
//! - `versions` (optional): Node's wanted versions of the project's files (`fileVersions`, a
//!   string or `null` each), as `/v1/retrieval/search` takes them;
//! - `hits` (optional): the excerpts Node's own search found. With it the front only composes
//!   (Node's shadow compare: no second embed of the question); without it the front searches
//!   natively when a file is large, as `filesContext` does.
//!
//! `images: true` is chat.cjs's multimodal turn (`{ images: true, onImages }`, production's
//! `NOEVIA_MULTIMODAL_RAG`): the front runs `searchProjectWithImages` natively (whenever sqlite-vec
//! registers, large files or not, as `filesContext` does), answers the permitted image hits and
//! indexed rows as `images: {hits, indexed}` for `onImages`, and composes over the text half when a
//! file is large ([`answer_images`]). Compose-only (`hits`) never asks images.
//!
//! Answer, always 200 for a well-formed body:
//! - `{text, placed, injected, images?}`: what `filesContext` returns (`text` `null` for no files, and then
//!   no `placed`/`injected`: `onSources` was not called) and what it gives `onSources`, with Node's
//!   key order;
//! - `{threw: true}`: Node's `filesContext` would throw reading these files (a nullish file);
//! - `{defer: reason}`: Node answers (the reasons of [`super::answer`], and `off` when the front's
//!   switch is off). A malformed body is a 400 `{error}`.
//!
//! The caller has checked the per-start secret. Nothing calls the route unless core's
//! `NOEVIA_RUST_FILES_CONTEXT` is `on` or `shadow`; with it unset the route defers every request
//! (`off`), and in `shadow` a request without `hits` (`shadow`): no search, no embed.
use std::collections::HashSet;
use std::sync::Arc;

use chat_prepare::retrieval::{Answer, Request, Source as ReadableFile};
use js_json::JValue;
use project_retrieval::context::{self, Input};
use project_retrieval::hits::Hit;
use project_retrieval::search::{ImageRow, Versions, WithImages};

use super::{answer_versions, answer_with, entries, files, max_chars, searchable, Native, Unread};
use crate::native_retrieval::{Inputs, Mode, Outcome, STORE_DEADLINE};

/// The largest body the route reads: every readable source's text travels in it (a source is at
/// most `store_api::TEXT_LIMIT`); the client sends nothing larger than its own, smaller cap.
pub const BODY_LIMIT: usize = crate::project_store::BODY_LIMIT;

/// The capability token the front names for this route.
pub const FEATURE: &str = "rust-files-context-v1";

/// A parsed body.
#[derive(Debug, Clone, PartialEq)]
pub struct Body {
    pub user: String,
    pub project_id: JValue,
    pub query: String,
    pub files: Vec<ReadableFile>,
    pub attached: bool,
    pub images: bool,
    /// Node's wanted versions (`versions`).
    pub versions: Versions,
    /// Node's own excerpts: compose only.
    pub hits: Option<Vec<Hit>>,
}

impl Body {
    /// The request [`super::answer_with`] takes.
    pub fn request(&self) -> Request<'_> {
        Request {
            project_id: &self.project_id,
            readable: (0..self.files.len()).collect(),
            files: self.files.clone(),
            query: &self.query,
            user: &self.user,
            attached: self.attached,
            images: self.images,
        }
    }
}

/// `false`, `true`, or missing/`null` (`false`): anything else is malformed.
fn flag(v: &JValue, what: &str) -> Result<bool, String> {
    match v {
        JValue::Undefined | JValue::Null => Ok(false),
        JValue::Bool(b) => Ok(*b),
        _ => Err(format!("{what} must be a boolean")),
    }
}

/// One hit as `rust-retrieval.cjs` `hitsOf` accepts it: string file and body, finite score.
fn hit_of(v: &JValue) -> Option<Hit> {
    let file = v.get("file").as_str()?.to_owned();
    let body = v.get("body").as_str()?.to_owned();
    let score = v.get("score").as_num().filter(|s| s.is_finite())?;
    Some(Hit { file, body, score })
}

/// Parses the body. `user` `null` (or missing) is the shared index's request (an empty user,
/// which [`super::answer`] defers); `query` is Node's `String(query || '')`-free value: the
/// client sends a string.
pub fn parse(raw: &[u8]) -> Result<Body, String> {
    let text = std::str::from_utf8(raw).map_err(|_| "invalid JSON".to_owned())?;
    let body = js_json::parse(text).map_err(|_| "invalid JSON".to_owned())?;
    if !body.is_object() {
        return Err("invalid JSON".to_owned());
    }
    let user = match body.get("user") {
        JValue::Undefined | JValue::Null => String::new(),
        JValue::Str(u) if !u.is_empty() => u.clone(),
        _ => return Err("user must be a non-empty string or null".to_owned()),
    };
    let project_id = body.get("projectId").clone();
    if project_id.is_nullish() {
        return Err("projectId required".to_owned());
    }
    let query = match body.get("query") {
        JValue::Str(q) => q.clone(),
        _ => return Err("query must be a string".to_owned()),
    };
    let JValue::Arr(files) = body.get("files") else {
        return Err("files must be an array".to_owned());
    };
    let external = match body.get("external") {
        JValue::Undefined | JValue::Null => vec![JValue::Bool(false); files.len()],
        JValue::Arr(e) if e.len() == files.len() => e.clone(),
        _ => return Err("external must be an array as long as files".to_owned()),
    };
    let mut sources = Vec::with_capacity(files.len());
    for (file, ext) in files.iter().zip(&external) {
        sources.push(ReadableFile {
            file: file.clone(),
            external: flag(ext, "external")?,
        });
    }
    let mut versions = Versions::new();
    match body.get("versions") {
        JValue::Undefined | JValue::Null => {}
        JValue::Obj(pairs) => {
            for (file, want) in pairs {
                let want = match want {
                    JValue::Str(v) => Some(v.clone()),
                    JValue::Null => None,
                    _ => return Err("versions must be strings or null".to_owned()),
                };
                versions.insert(file.clone(), want);
            }
        }
        _ => return Err("versions must be an object".to_owned()),
    }
    let hits = match body.get("hits") {
        JValue::Undefined | JValue::Null => None,
        JValue::Arr(list) => Some(
            list.iter()
                .map(hit_of)
                .collect::<Option<Vec<Hit>>>()
                .ok_or_else(|| "hits must be {file, body, score} each".to_owned())?,
        ),
        _ => return Err("hits must be an array".to_owned()),
    };
    Ok(Body {
        user,
        project_id,
        query,
        files: sources,
        attached: flag(body.get("attached"), "attached")?,
        images: flag(body.get("images"), "images")?,
        versions,
        hits,
    })
}

/// What `onImages({ hits, indexed })` is given: the image half's rows of the request's files.
#[derive(Debug, Clone, PartialEq)]
pub struct Images {
    pub found: WithImages,
}

/// One image row as `rust-retrieval.cjs` `withImagesOf` reads it: `{file, kind: 'image', meta}`,
/// the meta parsed back from the JS text `mediaRow` wrote (key order kept); `None` if unreadable.
fn row_value(row: &ImageRow) -> Option<Vec<(&'static str, JValue)>> {
    Some(vec![
        ("file", JValue::Str(row.file.clone())),
        ("kind", JValue::Str("image".to_owned())),
        ("meta", js_json::parse(&row.meta).ok()?),
    ])
}

impl Images {
    /// `{hits, indexed}` with Node's keys (`label`/`hash` `null` only for a damaged row, which the
    /// client refuses as it refuses it from the search route).
    fn value(&self) -> JValue {
        let hits = self
            .found
            .images
            .iter()
            .filter_map(|i| {
                let mut pairs = row_value(&i.row)?;
                pairs.push(("label", i.label.clone().map_or(JValue::Null, JValue::Str)));
                pairs.push(("hash", i.hash.clone().map_or(JValue::Null, JValue::Str)));
                pairs.push(("score", JValue::Num(i.score)));
                Some(JValue::obj(pairs))
            })
            .collect();
        let indexed = self
            .found
            .indexed
            .iter()
            .filter_map(|r| row_value(r).map(JValue::obj))
            .collect();
        JValue::obj([
            ("hits", JValue::Arr(hits)),
            ("indexed", JValue::Arr(indexed)),
        ])
    }
}

/// The answer's JSON text (Node's key order).
pub fn reply(native: &Native) -> String {
    reply_with(native, None)
}

/// [`reply`], with the image half when `onImages` is to be called.
pub fn reply_with(native: &Native, images: Option<&Images>) -> String {
    let value = match native {
        Native::Defer(why) => JValue::obj([("defer", JValue::Str((*why).to_owned()))]),
        Native::Answer(Answer::Threw) => JValue::obj([("threw", JValue::Bool(true))]),
        Native::Answer(Answer::Answered { block, reported }) => {
            let mut pairs = vec![("text", block.clone().map_or(JValue::Null, JValue::Str))];
            if let Some((placed, injected)) = reported {
                pairs.push(("placed", placed.clone()));
                pairs.push(("injected", injected.clone()));
            }
            if let Some(images) = images {
                pairs.push(("images", images.value()));
            }
            JValue::obj(pairs)
        }
    };
    js_json::stringify(&value).unwrap_or_else(|| "{\"defer\":\"encoding\"}".to_owned())
}

/// Compose only, over Node's own excerpts: `filesContext` with `searchProject` answered by
/// `hits` (asked only when a file is large and the index runs, as Node asked its own).
pub async fn compose(body: &Body, hits: Vec<Hit>) -> Native {
    let request = body.request();
    answer_with(&request, true, max_chars(), move |_| async move {
        Outcome::Hits(hits)
    })
    .await
}

/// `filesContext` with `withImages` (`images === true` and an `onImages` hook), with its
/// `searchProjectWithImages` given: asked once, whenever `rag_available` (large files or not);
/// `None` (no index can run) calls no `onImages`. Its image rows are kept for the request's own
/// files (`named`), and its text half is the excerpts only when a file is large.
pub async fn answer_images_with<S, F>(
    body: &Body,
    rag_available: bool,
    max_chars: usize,
    search: S,
) -> (Native, Option<Images>)
where
    S: FnOnce(String) -> F,
    F: std::future::Future<Output = Outcome<WithImages>>,
{
    let empty = Native::Answer(Answer::Answered {
        block: None,
        reported: None,
    });
    if body.files.is_empty() {
        return (empty, None);
    }
    let Some(project) = body.project_id.as_str() else {
        return (Native::Defer("project id"), None);
    };
    let files = match files(&body.files) {
        Ok(f) => f,
        Err(Unread::Threw) => return (Native::Answer(Answer::Threw), None),
        Err(Unread::Defer(why)) => return (Native::Defer(why), None),
    };
    let mut images = None;
    let mut excerpts = Vec::new();
    if rag_available {
        let found = match search(project.to_owned()).await {
            Outcome::Hits(found) => found,
            Outcome::Defer(why) => return (Native::Defer(why), None),
        };
        let named: HashSet<&str> = files.files.iter().map(|f| f.name.as_str()).collect();
        let kept = WithImages {
            text: Vec::new(),
            images: found
                .images
                .iter()
                .filter(|i| named.contains(i.row.file.as_str()))
                .cloned()
                .collect(),
            indexed: found
                .indexed
                .iter()
                .filter(|r| named.contains(r.file.as_str()))
                .cloned()
                .collect(),
        };
        images = Some(Images { found: kept });
        if files.large {
            excerpts = found.text;
        }
    }
    let Some(ctx) = context::files_context(&Input {
        query: &body.query,
        files: &files.files,
        excerpts: &excerpts,
        attached: body.attached,
        max_chars,
    }) else {
        return (empty, images);
    };
    (
        Native::Answer(Answer::Answered {
            block: Some(ctx.text),
            reported: Some((entries(&ctx.placed), entries(&ctx.injected))),
        }),
        images,
    )
}

/// [`answer_images_with`] in this process: `searchProjectWithImages` natively, past the account and
/// tombstone guards (`searchProjectWithImagesNow`'s: a removed account or a tombstoned project has
/// the empty answer), with Node's wanted versions and the front's image settings.
pub async fn answer_images(app: Arc<crate::App>, body: &Body) -> (Native, Option<Images>) {
    if app.config.retrieval.mode == Mode::Off {
        return (Native::Defer("off"), None);
    }
    let Some(data_dir) = app.config.data_dir.clone() else {
        return (Native::Defer("off"), None);
    };
    if body.user.is_empty() {
        return (Native::Defer("shared index"), None);
    }
    let rag_available = embedding_worker::sqlite_vec_loader::register().is_ok();
    let (user, question, versions) = (body.user.clone(), body.query.clone(), body.versions.clone());
    let search = |project: String| async move {
        let (dir, u, p) = (data_dir.clone(), user.clone(), project.clone());
        let open = tokio::task::spawn_blocking(move || searchable(&dir, &u, &p))
            .await
            .unwrap_or(false);
        if !open {
            return Outcome::Hits(WithImages::default());
        }
        let a = Arc::clone(&app);
        let rerank_env =
            tokio::task::spawn_blocking(move || crate::reranker_routes::effective_env(&a).ok())
                .await
                .ok()
                .flatten();
        let held = || app.config.maint.maintenance_held();
        let run = app.config.retrieval.retrieve_images(
            Inputs {
                data_dir: &data_dir,
                user: &user,
                project: &project,
                question: &question,
                start: app.config.start_id.as_deref().unwrap_or_default(),
                now_ms: crate::identity::now_ms() as f64,
                maintenance_held: &held,
                rerank_env: rerank_env.as_ref(),
                versions,
                limit: usize::MAX,
                until: Some(
                    std::time::Instant::now() + STORE_DEADLINE - std::time::Duration::from_secs(1),
                ),
            },
            Some(app.config.retrieval.images),
        );
        match tokio::time::timeout(STORE_DEADLINE, run).await {
            Ok(outcome) => outcome,
            Err(_) => Outcome::Defer("deadline"),
        }
    };
    answer_images_with(body, rag_available, max_chars(), search).await
}

/// The whole route after the secret check: `(status, JSON text)`.
pub async fn store_answer(app: Arc<crate::App>, raw: &[u8]) -> (u16, String) {
    let bad = |why: String| {
        (
            400,
            js_json::stringify(&JValue::obj([("error", JValue::Str(why))]))
                .unwrap_or_else(|| "{}".to_owned()),
        )
    };
    let body = match parse(raw) {
        Ok(b) => b,
        Err(why) => return bad(why),
    };
    // `NOEVIA_RUST_FILES_CONTEXT` under the retrieval switch (noevia#2844): unset, every request is
    // deferred, so nothing is composed, searched or embedded here; in shadow only Node's own
    // excerpts are composed (`hits`), never a native search.
    match app.config.retrieval.files_context {
        Mode::Off => return (200, reply(&Native::Defer("off"))),
        Mode::Shadow if body.hits.is_none() => return (200, reply(&Native::Defer("shadow"))),
        _ => {}
    }
    if body.images && body.hits.is_none() {
        let run = answer_images(app, &body);
        return match tokio::time::timeout(STORE_DEADLINE, run).await {
            Ok((native, images)) => (200, reply_with(&native, images.as_ref())),
            Err(_) => (200, reply(&Native::Defer("deadline"))),
        };
    }
    let native = match body.hits.clone() {
        Some(hits) => compose(&body, hits).await,
        None => {
            let request = body.request();
            let run = answer_versions(app, &request, body.versions.clone());
            match tokio::time::timeout(STORE_DEADLINE, run).await {
                Ok(native) => native,
                Err(_) => Native::Defer("deadline"),
            }
        }
    };
    (200, reply(&native))
}

#[cfg(test)]
#[path = "route_tests.rs"]
mod tests;
