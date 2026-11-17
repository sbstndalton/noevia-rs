//! One chat meta changed or read by a chat turn after its long wait: core projects.cjs
//! `applyChatMeta` (#1426/#1785/#1917; the generated title's `setChatTitle`, the routing flags'
//! `setChatFlags`) and `chatAutoNamed`, for the front's native executor (council p31-1: its
//! `title-save` and `title-auto-named` answered here instead of by core's loopback ops).
//!
//! Core re-reads both coordinated files, changes that one meta in its view and saves the whole file
//! through this process's store (a compare-and-swap, merged again on a conflict). Here the change is
//! made under the file's own lock on the file as it is now ([`store::update`], [`store::update_free`]),
//! so it is applied to exactly what is on disk, which is what core's re-read is for.
//!
//! What core does on the way, kept:
//! - a project meta: `getProject(projectId)` first (its routing heal and skills reconcile, saved even
//!   when the meta is then left alone), then `saveProjects`' reconcile of every project;
//! - `list.find((c) => c && c.id === chatId)`: the first truthy entry with that exact id;
//! - a `null` project before the one asked for (`PROJECTS.find((p) => p.id === id)` throws in
//!   getProject): nothing is changed, and `chatAutoNamed` answers as its caller's catch does;
//! - a save that fails is tried once more on the file read again (core's retry on the fresh view).
//!
//! Named difference: `chatAutoNamed` reads the free list from the file, not from core's view of it
//! (which was read when the turn's workspace was loaded): the newer of the two.

use crate::chats::{self, get_project, get_project_effects, locate, Effects};
use crate::store::{self, StoreError};
use crate::{free_chats, skills, Ctx};
use js_json::JValue;
use std::path::Path;

/// Which list holds the chat: the free chats, or a project's (`listId`, core's `projectId`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum List<'a> {
    Free,
    Project(&'a str),
}

impl<'a> List<'a> {
    /// The bridge's `listId`: null is the free list.
    pub fn of(list_id: Option<&'a str>) -> Self {
        list_id.map_or(List::Free, List::Project)
    }
}

/// `list.find((c) => c && c.id === chatId)`.
fn position(list: &[JValue], chat: &str) -> Option<usize> {
    list.iter()
        .position(|c| c.truthy() && c.get("id").as_str() == Some(chat))
}

/// The `chats` array of a project, mutable (`Array.isArray(project.chats)`).
fn chats_mut(project: &mut JValue) -> Option<&mut Vec<JValue>> {
    match project {
        JValue::Obj(items) => match items.iter_mut().find(|(k, _)| k == "chats") {
            Some((_, JValue::Arr(list))) => Some(list),
            _ => None,
        },
        _ => None,
    }
}

/// `chatAutoNamed`'s lookup: the chat's meta as stored now (`Ok(None)`: no project, no chat list, or
/// no such chat). `Err` where core's lookup throws (its op answers `autoNamed: false`).
#[allow(clippy::result_unit_err)]
pub fn meta(ctx: Ctx<'_>, list: List<'_>, chat: &str) -> Result<Option<JValue>, ()> {
    let items = match list {
        // getProject(projectId)?.chats: its heal is saved as getProject saves it.
        List::Project(id) => match get_project(ctx, id) {
            Ok(Some(project)) => match project.get("chats") {
                JValue::Arr(items) => items.clone(),
                _ => return Ok(None),
            },
            Ok(None) => return Ok(None),
            Err(_) => return Err(()),
        },
        List::Free => {
            let dir = store::user_dir(ctx.data_dir, ctx.user_id).map_err(|_| ())?;
            store::existing(&dir).map_err(|_| ())?;
            let stored = store::read_json(&dir.join(chats::FREE_CHATS_FILE)).map_err(|_| ())?;
            free_chats::as_list(stored)
        }
    };
    Ok(position(&items, chat).and_then(|i| items.get(i).cloned()))
}

/// `applyChatMeta(projectId, chatId, change)`: whether `change` changed the meta (and it was saved).
/// `change` is called at most once per attempt, on the meta as stored now, and returns whether it
/// changed it; it is not called when there is no such chat.
pub fn apply(
    data_dir: &Path,
    user: &str,
    switch: server_store::RustProjects,
    list: List<'_>,
    chat: &str,
    change: &dyn Fn(&mut JValue) -> bool,
) -> Result<bool, StoreError> {
    let dir = store::user_dir(data_dir, user)?;
    match apply_once(&dir, switch, list, chat, change) {
        // The account is gone: there is no fresh view to try again on (#1919).
        Err(StoreError::Gone) => Err(StoreError::Gone),
        Err(_) => apply_once(&dir, switch, list, chat, change),
        done => done,
    }
}

fn apply_once(
    dir: &Path,
    switch: server_store::RustProjects,
    list: List<'_>,
    chat: &str,
    change: &dyn Fn(&mut JValue) -> bool,
) -> Result<bool, StoreError> {
    match list {
        List::Project(id) => store::update(dir, switch, |projects| {
            project_change(projects, id, chat, change)
        }),
        List::Free => store::update_free(dir, switch, |stored| {
            let mut items = free_chats::as_list(stored);
            let Some(meta) = position(&items, chat).and_then(|i| items.get_mut(i)) else {
                return (false, None);
            };
            if change(meta) {
                (true, Some(items))
            } else {
                (false, None)
            }
        }),
    }
}

/// The project half under the projects.json lock: (changed the meta, write the file).
fn project_change(
    projects: &mut Vec<JValue>,
    id: &str,
    chat: &str,
    change: &dyn Fn(&mut JValue) -> bool,
) -> (bool, bool) {
    // workspace.projects.find((p) => p && p.id === projectId), then getProject(projectId), whose
    // find has no null check: a null entry before the match throws there, before any save.
    let at = match locate(projects, id) {
        Ok(Some(at)) => at,
        Ok(None) | Err(()) => return (false, false),
    };
    let Some(Ok(Effects { memory, saved })) = projects.get(at).map(get_project_effects) else {
        return (false, false);
    };
    // getProject's own save stands whatever follows.
    let healed = saved.is_some();
    if let (Some(v), Some(slot)) = (saved, projects.get_mut(at)) {
        *slot = v;
    }
    let mut target = memory;
    let Some(meta) = chats_mut(&mut target).and_then(|items| {
        let i = position(items, chat)?;
        items.get_mut(i)
    }) else {
        return (false, healed);
    };
    if !change(meta) {
        return (false, healed);
    }
    // saveProjects: every project reconciled (planned for all before any is changed: a project Node
    // cannot reconcile throws there, and then nothing but getProject's save is written).
    let mut next = projects.clone();
    if let Some(slot) = next.get_mut(at) {
        *slot = target;
    }
    let mut plans = Vec::with_capacity(next.len());
    for p in &next {
        match skills::plan(p) {
            Ok(plan) => plans.push(plan),
            Err(_) => return (false, healed),
        }
    }
    for (p, plan) in next.iter_mut().zip(plans) {
        if let skills::Plan::Set { value, .. } = plan {
            store::set(p, "instructionSkills", value);
        }
    }
    *projects = next;
    (true, true)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]
mod tests {
    use super::*;

    const USER: &str = "11111111-2222-4333-8444-555555555555";

    fn on() -> server_store::RustProjects {
        server_store::RustProjects::owned()
    }

    fn ws(projects: &str, free: Option<&str>) -> (tempfile::TempDir, std::path::PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("users").join(USER);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(store::PROJECTS_FILE), projects).unwrap();
        if let Some(free) = free {
            std::fs::write(dir.join(chats::FREE_CHATS_FILE), free).unwrap();
        }
        (root, dir)
    }

    fn ctx(root: &Path) -> Ctx<'_> {
        Ctx {
            data_dir: root,
            user_id: USER,
            switch: on(),
            now_ms: 1_700_000_000_000,
        }
    }

    fn retitle(to: &'static str) -> impl Fn(&mut JValue) -> bool {
        move |meta| {
            store::set(meta, "title", JValue::Str(to.into()));
            true
        }
    }

    fn read(dir: &Path, name: &str) -> JValue {
        js_json::wtf16::parse(&std::fs::read_to_string(dir.join(name)).unwrap()).unwrap()
    }

    #[test]
    fn a_free_chat_meta_is_changed_on_the_file_as_it_is_now() {
        let free = r#"[{"id":"c0","title":"x"},null,{"id":"c1","title":"old","updatedAt":5},{"id":"c1","title":"second"}]"#;
        let (root, dir) = ws(r#"{"projects":[]}"#, Some(free));
        let done = apply(root.path(), USER, on(), List::Free, "c1", &retitle("New")).unwrap();
        assert!(done);
        let list = read(&dir, chats::FREE_CHATS_FILE);
        let JValue::Arr(items) = list else { panic!() };
        assert_eq!(items.len(), 4, "nothing else in the list changes");
        assert_eq!(items[1], JValue::Null);
        assert_eq!(items[2].get("title").as_str(), Some("New"));
        assert_eq!(items[2].get("updatedAt"), &JValue::Num(5.0));
        assert_eq!(
            items[3].get("title").as_str(),
            Some("second"),
            "only the first match"
        );
    }

    #[test]
    fn no_chat_or_no_change_writes_nothing() {
        let free = "[{\"id\":\"c1\",\"title\":\"old\"}]";
        let (root, dir) = ws(r#"{"projects":[]}"#, Some(free));
        assert!(!apply(root.path(), USER, on(), List::Free, "nope", &retitle("New")).unwrap());
        assert!(!apply(root.path(), USER, on(), List::Free, "c1", &|_| false).unwrap());
        assert_eq!(
            std::fs::read_to_string(dir.join(chats::FREE_CHATS_FILE)).unwrap(),
            free,
            "bytes untouched"
        );
        // No file, or a file that is not a list: core's view is [], so there is no meta.
        let (root2, dir2) = ws(r#"{"projects":[]}"#, Some("{\"id\":\"c1\"}"));
        assert!(!apply(root2.path(), USER, on(), List::Free, "c1", &retitle("New")).unwrap());
        assert_eq!(
            std::fs::read_to_string(dir2.join(chats::FREE_CHATS_FILE)).unwrap(),
            "{\"id\":\"c1\"}"
        );
    }

    #[test]
    fn a_project_meta_is_changed_and_every_project_reconciled() {
        let projects = r#"{"projects":[{"id":"proj-a","chats":[{"id":"c1","title":"old"}]},{"id":"proj-b","chats":[]}]}"#;
        let (root, dir) = ws(projects, None);
        assert!(apply(
            root.path(),
            USER,
            on(),
            List::Project("proj-a"),
            "c1",
            &retitle("New")
        )
        .unwrap());
        let file = read(&dir, store::PROJECTS_FILE);
        let JValue::Arr(ps) = file.get("projects") else {
            panic!()
        };
        assert_eq!(
            ps[0].get("chats"),
            &JValue::Arr(vec![JValue::obj([
                ("id", JValue::Str("c1".into())),
                ("title", JValue::Str("New".into()))
            ])])
        );
        for p in ps {
            assert!(
                !matches!(p.get("instructionSkills"), JValue::Undefined),
                "saveProjects reconciled {p:?}"
            );
        }
    }

    #[test]
    fn an_unknown_project_or_a_null_before_it_changes_nothing() {
        let projects = r#"{"projects":[null,{"id":"proj-a","chats":[{"id":"c1","title":"old"}]}]}"#;
        let (root, dir) = ws(projects, None);
        assert!(!apply(
            root.path(),
            USER,
            on(),
            List::Project("proj-a"),
            "c1",
            &retitle("New")
        )
        .unwrap());
        assert!(!apply(
            root.path(),
            USER,
            on(),
            List::Project("proj-z"),
            "c1",
            &retitle("New")
        )
        .unwrap());
        assert_eq!(
            std::fs::read_to_string(dir.join(store::PROJECTS_FILE)).unwrap(),
            projects
        );
        assert_eq!(
            meta(ctx(root.path()), List::Project("proj-a"), "c1"),
            Err(())
        );
    }

    #[test]
    fn get_projects_heal_is_saved_even_when_the_meta_is_left_alone() {
        let projects = r#"{"projects":[{"id":"cowork-chat-context-c9","routing":"manual","chats":[{"id":"c1","title":"mine"}],"instructionSkills":{}}]}"#;
        let (root, dir) = ws(projects, None);
        assert!(!apply(
            root.path(),
            USER,
            on(),
            List::Project("cowork-chat-context-c9"),
            "c1",
            &|_| false
        )
        .unwrap());
        let file = read(&dir, store::PROJECTS_FILE);
        let JValue::Arr(ps) = file.get("projects") else {
            panic!()
        };
        assert_eq!(
            ps[0].get("routing").as_str(),
            Some("auto"),
            "getProject's heal, saved"
        );
    }

    #[test]
    fn meta_reads_the_first_match_or_none() {
        let projects = r#"{"projects":[{"id":"proj-a","chats":"not a list"},{"id":"proj-b","chats":[0,{"id":"c2","title":"t"}]}]}"#;
        let (root, _dir) = ws(projects, Some("[{\"id\":\"f1\",\"title\":\"F\"}]"));
        let c = || ctx(root.path());
        assert_eq!(meta(c(), List::Project("proj-a"), "c1"), Ok(None));
        assert_eq!(meta(c(), List::Project("proj-x"), "c1"), Ok(None));
        assert_eq!(
            meta(c(), List::Project("proj-b"), "c2")
                .unwrap()
                .unwrap()
                .get("title")
                .as_str(),
            Some("t")
        );
        assert_eq!(
            meta(c(), List::Free, "f1")
                .unwrap()
                .unwrap()
                .get("title")
                .as_str(),
            Some("F")
        );
        assert_eq!(meta(c(), List::Free, "nope"), Ok(None));
    }

    #[test]
    fn a_removed_account_changes_and_reads_nothing() {
        let root = tempfile::tempdir().unwrap();
        assert!(matches!(
            apply(root.path(), USER, on(), List::Free, "c1", &retitle("New")),
            Err(StoreError::Gone)
        ));
        assert!(
            !root.path().join("users").join(USER).exists(),
            "the account's directory is never made"
        );
        assert_eq!(meta(ctx(root.path()), List::Free, "c1"), Err(()));
    }
}
