//! Retrieval (pool 4): the in-app MCP server's `project_search` tool answered by this front in its
//! MCP call path (mcp_call.rs `inapp_read`) instead of core's loopback server, behind
//! `NOEVIA_RUST_INAPP_SEARCH=1` (off by default: unset, every call goes to core's server as before).
//!
//! Core's tool (mcp-internal-tools.cjs `project_search`) searches with `rag.cjs` `searchProject`,
//! which with `NOEVIA_RUST_RETRIEVAL=on` already asks this front's native search
//! (`/v1/retrieval/search`, native_retrieval.rs `store_answer`). So the front answers only while its
//! own retrieval switch is `on` too: then the hop through core and back is all that is removed, and
//! the search is the one core would have asked for. With retrieval `off` or `shadow` core searches
//! itself, and so does this call. The tool's steps around the search are
//! `server_projects::inapp_search`.
//!
//! Left to core's server (`None`): the switch off, retrieval not `on`, no data directory, the claims
//! or the body past core's caps, an account core's `runAs` would refuse, a project read that fails,
//! every case `inapp_search` leaves to core, a search that defers ([`native_retrieval::Outcome::Defer`])
//! or that does not finish within [`DEADLINE`] (core then searches as it always does: through this
//! front's search route, then its own on a deferral).
//!
//! Named differences from core:
//! - core's `searchProject` sends this process's search Node's in-process wanted versions
//!   (`rag.cjs` `wantedVersions`: a file Node is re-indexing right now, or deleting). They are not
//!   visible here, as for research (native_retrieval.rs): while Node re-indexes a file, its rows of
//!   the old text can be hits here where core shows none of that file. A deleted file is not one of
//!   the project's files any more, so its rows are filtered as core filters them.
//! - `ragAvailable()` is always true here (the index reader is compiled in); core's "Retrieval is
//!   not available on this deployment" text is a core whose native index modules did not load.
use std::future::Future;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use js_json::JValue;
use server_projects::inapp_search::{begin, finish, Step};

use crate::native_retrieval::{Inputs, Mode, Outcome, STORE_DEADLINE};

pub use server_projects::inapp_search::NAME;

/// How long the call waits for the native search: the search route's own bound, so a slow
/// embedding service ends here as it ends there.
pub const DEADLINE: std::time::Duration = STORE_DEADLINE;

/// `NOEVIA_RUST_INAPP_SEARCH=1`, read once.
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("NOEVIA_RUST_INAPP_SEARCH").as_deref() == Ok("1"))
}

/// The tool's result for this call, the search given: `search(project, query)` is the account's
/// native search of that project (`rag.cjs` `searchProject`'s hits as `(file, body)`).
/// `active(user)` is core's account check (project_file_read.rs `account_active`).
pub async fn answer_with<A, S, F>(
    data_dir: &Path,
    uid: &str,
    pid: Option<&str>,
    arguments: &JValue,
    active: A,
    search: S,
) -> Option<JValue>
where
    A: FnOnce(&str) -> bool + Send + 'static,
    S: FnOnce(String, String) -> F,
    F: Future<Output = Outcome>,
{
    let (data, user, project_id, args) = (
        data_dir.to_path_buf(),
        uid.to_string(),
        pid.map(str::to_string),
        arguments.clone(),
    );
    // The account, the project and the steps before the search, on the blocking pool.
    let (project, step) = tokio::task::spawn_blocking(move || {
        let (_, project) = crate::project_file_read::inapp_project(
            &data,
            &user,
            project_id.as_deref(),
            NAME,
            &args,
            active,
        )?;
        let step = begin(project.as_ref(), &args);
        Some((project, step))
    })
    .await
    .ok()
    .flatten()?;
    let query = match step {
        Step::Answer(result) => return Some(result),
        Step::Core => return None,
        Step::Search { query } => query,
    };
    // `begin` searches only for a project it found.
    let project = project?;
    let pid = pid?;
    let hits = match tokio::time::timeout(DEADLINE, search(pid.to_string(), query.clone())).await {
        Ok(Outcome::Hits(hits)) => hits,
        Ok(Outcome::Defer(_)) | Err(_) => return None,
    };
    let pairs: Vec<(String, String)> = hits.into_iter().map(|h| (h.file, h.body)).collect();
    finish(&project, &query, &pairs)
}

/// [`answer_for`] behind the switch ([`enabled`]): mcp_call.rs's hook.
pub async fn answer(
    app: &Arc<crate::App>,
    uid: &str,
    pid: Option<&str>,
    arguments: &JValue,
) -> Option<JValue> {
    if !enabled() {
        return None;
    }
    answer_for(app, uid, pid, arguments).await
}

/// [`answer_with`] over this front's native search while its retrieval switch is `on`, or `None`
/// for core's server.
pub async fn answer_for(
    app: &Arc<crate::App>,
    uid: &str,
    pid: Option<&str>,
    arguments: &JValue,
) -> Option<JValue> {
    if app.config.retrieval.mode != Mode::On {
        return None;
    }
    let data = app.config.data_dir.clone()?;
    let (check, dir) = (data.clone(), data.clone());
    let user = uid.to_string();
    answer_with(
        &data,
        uid,
        pid,
        arguments,
        move |u| crate::project_file_read::account_active(&check, u),
        move |project, query| async move { search(app, &dir, &user, &project, &query).await },
    )
    .await
}

/// `rag.cjs` `searchProject` for one account's project, natively: the cosine top or the reranker's
/// keep (no cut: the tool filters and clips), no wanted versions (above).
async fn search(
    app: &Arc<crate::App>,
    data_dir: &Path,
    user: &str,
    project: &str,
    query: &str,
) -> Outcome {
    let a = Arc::clone(app);
    let rerank_env =
        tokio::task::spawn_blocking(move || crate::reranker_routes::effective_env(&a).ok())
            .await
            .ok()
            .flatten();
    let held = || app.config.maint.authority.held();
    app.config
        .retrieval
        .retrieve(Inputs {
            data_dir,
            user,
            project,
            question: query,
            start: app.config.start_id.as_deref().unwrap_or_default(),
            now_ms: crate::identity::now_ms() as f64,
            maintenance_held: &held,
            rerank_env: rerank_env.as_ref(),
            versions: Default::default(),
            limit: usize::MAX,
            until: Some(std::time::Instant::now() + DEADLINE - std::time::Duration::from_secs(1)),
        })
        .await
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]
mod tests {
    use super::*;
    use project_retrieval::hits::Hit;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const USER: &str = "0000aaaa-1111-2222-3333-444455557777";

    fn data_dir(tag: &str) -> std::path::PathBuf {
        let data =
            std::env::temp_dir().join(format!("qa-p21-inapp-search-{tag}-{}", std::process::id()));
        let dir = data.join("users").join(USER);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("projects.json"),
            r#"{"projects":[{"id":"qa-proj","name":"QA","files":[{"name":"QA-notes.md","content":"QA notes text"},{"name":"QA-plan.md","content":"QA plan"}]},{"id":"qa-bad","name":"QA bad","files":"QA-notes.md"}]}"#,
        )
        .unwrap();
        data
    }

    fn hit(file: &str, body: &str) -> Hit {
        Hit {
            file: file.into(),
            body: body.into(),
            score: 0.5,
        }
    }

    fn text(v: &JValue) -> (String, bool) {
        let t = match v.get("content") {
            JValue::Arr(items) => items[0].get("text").as_str().unwrap().to_string(),
            _ => panic!("no content"),
        };
        (t, matches!(v.get("isError"), JValue::Bool(true)))
    }

    fn args(json: &str) -> JValue {
        js_json::parse(json).unwrap()
    }

    fn yes(_: &str) -> bool {
        true
    }

    /// A search that must not run.
    fn never(_: String, _: String) -> std::future::Ready<Outcome> {
        panic!("searched")
    }

    #[tokio::test]
    async fn answers_from_the_search_with_cores_filter() {
        let data = data_dir("hits");
        let asked = AtomicUsize::new(0);
        let r = answer_with(
            &data,
            USER,
            Some("qa-proj"),
            &args(r#"{"query":"  QA budget "}"#),
            yes,
            |project, query| {
                asked.fetch_add(1, Ordering::SeqCst);
                assert_eq!((project.as_str(), query.as_str()), ("qa-proj", "QA budget"));
                async {
                    Outcome::Hits(vec![
                        hit("QA-plan.md", "plan excerpt"),
                        hit("QA-removed.md", "stale row"),
                        hit("QA-notes.md", "notes excerpt"),
                    ])
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(
            text(&r),
            (
                "[from QA-plan.md] plan excerpt\n\n[from QA-notes.md] notes excerpt".to_string(),
                false
            )
        );
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        let none = answer_with(&data, USER, Some("qa-proj"), &args(r#"{"query":"qa"}"#), yes, |_, _| async {
            Outcome::Hits(vec![hit("QA-removed.md", "stale row")])
        })
        .await
        .unwrap();
        assert_eq!(
            text(&none),
            ("Nothing in this project matched \"qa\".".to_string(), false)
        );
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn answers_cores_errors_without_a_search() {
        let data = data_dir("errors");
        // No project in the call, a project of another id: core's requireProject error.
        for pid in [None, Some("qa-other")] {
            let r = answer_with(&data, USER, pid, &args(r#"{"query":"qa"}"#), yes, never)
                .await
                .unwrap();
            assert_eq!(
                text(&r),
                (
                    "ERROR: this chat is not in a project, so there are no project files".into(),
                    true
                )
            );
        }
        let r = answer_with(&data, USER, Some("qa-proj"), &args(r#"{"query":" "}"#), yes, never)
            .await
            .unwrap();
        assert_eq!(text(&r), ("ERROR: a query is required".into(), true));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn leaves_the_rest_to_core() {
        let data = data_dir("core");
        let q = args(r#"{"query":"qa"}"#);
        // A disabled or removed account, an account without a directory, a long id.
        assert_eq!(answer_with(&data, USER, Some("qa-proj"), &q, |_| false, never).await, None);
        assert_eq!(
            answer_with(&data, "0000aaaa-1111-2222-3333-444455550000", Some("qa-proj"), &q, yes, never).await,
            None
        );
        assert_eq!(
            answer_with(&data, &"u".repeat(201), Some("qa-proj"), &q, yes, never).await,
            None
        );
        // core's TypeError on a files value that is not an array.
        assert_eq!(answer_with(&data, USER, Some("qa-bad"), &q, yes, never).await, None);
        // A body past core's listener's 256 KiB.
        let big = JValue::obj([("query", JValue::Str("q".repeat(300 * 1024)))]);
        assert_eq!(answer_with(&data, USER, Some("qa-proj"), &big, yes, never).await, None);
        // A search that defers.
        assert_eq!(
            answer_with(&data, USER, Some("qa-proj"), &q, yes, |_, _| async {
                Outcome::Defer("shared engine")
            })
            .await,
            None
        );
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test(start_paused = true)]
    async fn a_search_past_the_deadline_is_cores() {
        let data = data_dir("slow");
        let r = answer_with(&data, USER, Some("qa-proj"), &args(r#"{"query":"qa"}"#), yes, |_, _| async {
            tokio::time::sleep(DEADLINE + std::time::Duration::from_secs(1)).await;
            Outcome::Hits(vec![hit("QA-notes.md", "late")])
        })
        .await;
        assert_eq!(r, None);
        let _ = std::fs::remove_dir_all(&data);
    }
}
