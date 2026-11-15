//! noevia#2798: one rule for every cleanup (prune) of a project's stored originals, in the front and in
//! core. A cleanup removes the files of `project-uploads/<sha256 id>`, `project-documents/<sha256 id>`
//! and `project-assets/<id>` that the project's list does not name. An operation that writes such a
//! file before it records it (an upload while the document processor runs, a sync, a text write, a
//! research report, a re-extraction, an image) would lose it to a cleanup that ran in between, and
//! the front's source lock is not seen by core (another process), nor held by every front cleanup.
//!
//! So an operation that may write originals holds a marker from before its first write until its
//! record is saved: an empty file `<user dir>/project-operations/<sha256 id>/<by>-<boot>-<n>`
//! ([`hold`]; core writes `core-…` ones, core server/project-operations.cjs). A cleanup:
//! 1. lists the files it may remove,
//! 2. skips the whole cleanup while [`busy`]: a marker of ANOTHER operation of the project exists,
//! 3. only then takes the list it keeps against: under the projects.json lock it held since before
//!    step 1 (`store::update`), or read after step 2 (`store::read`),
//! 4. removes what that list does not name through [`remove_unless_busy`]: the files are moved aside
//!    first, the markers are checked again (and a list read without the lock must still be the one on
//!    disk, [`ListStamp`]: an operation may have started and ended in between), and only then are the
//!    files deleted (else put back).
//!
//! A file listed in step 1 was written after its operation's marker; at step 2 that marker is either
//! still there (skip) or gone, which happens only after the record is on disk, and so in the list of
//! step 3. Originals are content-addressed, so an operation may also take up a file that was there
//! before it (an orphan of the same bytes) without writing it: its marker came before it looked, so
//! step 4's second check sees it, or it looked after the file was moved aside and wrote its own.
//! A skipped cleanup is run by the holder at its end (uploads, syncs, text writes, research reports,
//! document uploads and re-extraction prune fully at their end); one skipped for an image upload or
//! a new project's files waits for the project's next operation (disk only).
//!
//! Markers held by this thread are the thread's own operation (its end cleanup runs while it still
//! holds the lock and the marker). A `front-` marker of another start of this process kind was left by
//! a front that is gone and is removed; a `core-` marker counts for [`STALE_MS`] after it was written
//! (core removes its own from an earlier start the same way). A marker that cannot be written is
//! logged and the operation goes on: its originals sit in the same user folder, which then cannot be
//! written either.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

/// The folder below the user folder (core project-operations.cjs `DIR`).
pub const DIR: &str = "project-operations";
/// How long a core marker counts after it was written: longer than any core source operation
/// (a text write waits at most 330 s for the front).
pub const STALE_MS: u64 = 6 * 60 * 60 * 1000;

thread_local! {
    static HELD: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}
static SEQ: AtomicU64 = AtomicU64::new(0);

/// This process's start: hex, unique per start of the front.
fn boot() -> &'static str {
    static BOOT: OnceLock<String> = OnceLock::new();
    BOOT.get_or_init(|| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        format!("{:x}{:x}", std::process::id(), nanos)
    })
}

/// The marker folder of `project` in the user folder `dir`.
pub fn folder(dir: &Path, project: &str) -> PathBuf {
    crate::lifecycle::operations_dir(dir, project)
}

/// A marker held by this thread's operation; dropping it removes the marker.
#[must_use = "the marker is removed when this is dropped"]
pub struct Hold {
    path: Option<PathBuf>,
}

impl Hold {
    /// Whether the marker file was written.
    pub fn written(&self) -> bool {
        self.path.is_some()
    }
}

/// Writes this operation's marker for `project` (the user folder `dir` must exist: it is never made
/// here). Call it before the operation's first write of an original, and keep it until the record
/// is saved.
pub fn hold(dir: &Path, project: &str) -> Hold {
    let name = format!("front-{}-{}", boot(), SEQ.fetch_add(1, Ordering::Relaxed));
    let at = folder(dir, project);
    let path = at.join(&name);
    let made = write_marker(dir, &at, &path);
    match made {
        Ok(()) => {
            HELD.with(|h| h.borrow_mut().push(name));
            Hold { path: Some(path) }
        }
        Err(e) => {
            eprintln!(
                "noevia-server: a project operation's marker could not be written: {}",
                e.kind()
            );
            Hold { path: None }
        }
    }
}

fn write_marker(dir: &Path, at: &Path, path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut attempt = 0;
    loop {
        if !dir.is_dir() {
            return Err(std::io::ErrorKind::NotFound.into());
        }
        let made = crate::store::create_dirs_below(dir, at).and_then(|()| {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(path)
                .map(drop)
        });
        match made {
            Ok(()) => return Ok(()),
            // A folder was tidied away by another operation's end in between ([`tidy`]): again (the
            // marker's name is unique, so AlreadyExists is a folder that vanished, never the marker).
            Err(e) if retry_after_tidy(&e) && attempt < 3 => attempt += 1,
            Err(e) => return Err(e),
        }
    }
}

/// A folder creation or open that lost a race with [`tidy`] (the folder vanished between two steps).
fn retry_after_tidy(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::AlreadyExists
    )
}

/// Removes `project`'s marker folder and `project-operations` when they are empty, so a user folder
/// with no operation running looks as it did before markers (the recorded states, Node's folders).
fn tidy(dir: &Path, project: &str) {
    if std::fs::remove_dir(folder(dir, project)).is_ok() {
        let _ = std::fs::remove_dir(dir.join(DIR));
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        let Some(path) = self.path.take() else {
            return;
        };
        if let Err(e) = std::fs::remove_file(&path) {
            if e.kind() != std::io::ErrorKind::NotFound {
                eprintln!(
                    "noevia-server: a project operation's marker could not be removed: {}",
                    e.kind()
                );
            }
        }
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            HELD.with(|h| h.borrow_mut().retain(|n| n != name));
        }
        // <user dir>/project-operations/<sha256 id>/<name>: the folder and its parent, when empty.
        if let Some(at) = path.parent() {
            if std::fs::remove_dir(at).is_ok() {
                if let Some(ops) = at.parent() {
                    let _ = std::fs::remove_dir(ops);
                }
            }
        }
    }
}

/// What projects.json is on disk now (device, inode, size, modification time): every save replaces
/// the file, so a cleanup that read its list without the lock can tell that a record landed since.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListStamp(Result<Option<FileId>, u64>);

/// Device, inode, size, modification seconds and nanoseconds.
type FileId = (u64, u64, u64, i64, i64);

/// The [`ListStamp`] of `dir/projects.json`; take it BEFORE reading the list.
pub fn list_stamp(dir: &Path) -> ListStamp {
    use std::os::unix::fs::MetadataExt;
    // A file that cannot be looked at never matches (each such stamp is unique): files go back.
    ListStamp(
        match std::fs::symlink_metadata(dir.join(crate::store::PROJECTS_FILE)) {
            Ok(m) => Ok(Some((
                m.dev(),
                m.ino(),
                m.size(),
                m.mtime(),
                m.mtime_nsec(),
            ))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(SEQ.fetch_add(1, Ordering::Relaxed)),
        },
    )
}

/// Which of the project's three original folders a file is in, by the tag its set-aside name keeps.
fn origin_folder(dir: &Path, project: &str, tag: &str) -> Option<PathBuf> {
    match tag {
        "d" => Some(crate::lifecycle::documents_dir(dir, project)),
        "u" => Some(crate::lifecycle::uploads_dir(dir, project)),
        "a" => Some(crate::store::asset_dir(dir, project)),
        _ => None,
    }
}

/// Back at `from` unless something was written there meanwhile (never overwritten); `false` when it
/// could not be put back (it then stays where it is, to be put back after a restart).
fn put_back(aside: &Path, from: &Path) -> bool {
    match std::fs::hard_link(aside, from) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => true,
        Err(e) => {
            eprintln!(
                "[documents] a file of a cleanup could not be put back: {}",
                e.kind()
            );
            false
        }
    }
}

/// Puts back what a cleanup of an earlier start of the front left set aside (it stopped between its
/// move and its end): `.pruning-front-<boot>-<n>/<i>.<tag>.<name>`.
fn recover(dir: &Path, project: &str) {
    let Ok(read) = std::fs::read_dir(folder(dir, project)) else {
        return;
    };
    for entry in read.flatten() {
        let name = entry.file_name();
        let Some(rest) = name
            .to_str()
            .and_then(|n| n.strip_prefix(".pruning-front-"))
        else {
            continue;
        };
        if rest.split('-').next() == Some(boot()) {
            continue; // a cleanup of this start, still running
        }
        // Only a real folder of a cleanup (never one reached through a link).
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let at = entry.path();
        if let Ok(files) = std::fs::read_dir(&at) {
            for f in files.flatten() {
                let file = f.file_name();
                let Some(file) = file.to_str() else {
                    continue;
                };
                let mut parts = file.splitn(3, '.');
                let (_, tag, original) = (parts.next(), parts.next(), parts.next());
                let to = tag
                    .and_then(|t| origin_folder(dir, project, t))
                    .zip(original.filter(|o| !o.is_empty() && !o.contains('/')))
                    .map(|(folder, o)| folder.join(o));
                // An entry that cannot be placed is left where it is (this code makes none).
                let Some(to) = to else {
                    continue;
                };
                if put_back(&f.path(), &to) {
                    let _ = std::fs::remove_file(f.path());
                }
            }
        }
        let _ = std::fs::remove_dir(&at);
    }
}

/// Step 4 of the module rule: removes `victims` (files of `project`'s original folders a cleanup listed
/// and found unnamed) unless an operation of the project began meanwhile. Each is moved into a folder of
/// this cleanup's own below the marker folder, the markers are checked again (and, for a cleanup that
/// read its list without the projects.json lock, `read_at`: the list's [`ListStamp`] taken before it
/// was read must still be the file's), and the moved files are then deleted, or linked back where
/// nothing took their place (a file written there meanwhile is never overwritten). A file that cannot
/// be moved aside is left as it is; one that cannot be put back is put back after a restart.
pub fn remove_unless_busy(
    dir: &Path,
    project: &str,
    victims: Vec<PathBuf>,
    read_at: Option<&ListStamp>,
) {
    if victims.is_empty() || !dir.is_dir() {
        return;
    }
    recover(dir, project);
    let aside = folder(dir, project).join(format!(
        ".pruning-front-{}-{}",
        boot(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let mut attempt = 0;
    let made = loop {
        match crate::store::create_dirs_below(dir, &aside) {
            Err(e) if retry_after_tidy(&e) && attempt < 3 => attempt += 1,
            other => break other,
        }
    };
    if made.is_err() {
        return;
    }
    let tags = [
        ("d", crate::lifecycle::documents_dir(dir, project)),
        ("u", crate::lifecycle::uploads_dir(dir, project)),
        ("a", crate::store::asset_dir(dir, project)),
    ];
    let mut moved = Vec::new();
    for (n, from) in victims.into_iter().enumerate() {
        let (Some(parent), Some(name)) = (from.parent(), from.file_name().and_then(|f| f.to_str()))
        else {
            continue;
        };
        let Some((tag, _)) = tags.iter().find(|(_, folder)| folder.as_path() == parent) else {
            continue; // not in one of the project's original folders: never removed here
        };
        let to = aside.join(format!("{n}.{tag}.{name}"));
        match std::fs::rename(&from, &to) {
            Ok(()) => moved.push((from, to)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => eprintln!("[documents] cleanup failed: {}", e.kind()),
        }
    }
    let keep = busy(dir, project) || read_at.is_some_and(|at| *at != list_stamp(dir));
    for (from, to) in moved {
        if keep && !put_back(&to, &from) {
            continue;
        }
        if let Err(e) = std::fs::remove_file(&to) {
            eprintln!("[documents] cleanup failed: {}", e.kind());
        }
    }
    let _ = std::fs::remove_dir(&aside);
    tidy(dir, project);
}

/// Whether another operation of `project` may hold originals it has not recorded yet: a cleanup of
/// the project then removes nothing (step 2 of the module rule). Unreadable means busy.
pub fn busy(dir: &Path, project: &str) -> bool {
    busy_at(dir, project, now_ms())
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn busy_at(dir: &Path, project: &str, now: u64) -> bool {
    let at = folder(dir, project);
    let read = match std::fs::read_dir(&at) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    for entry in read {
        let Ok(entry) = entry else {
            return true;
        };
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if name.starts_with('.') || HELD.with(|h| h.borrow().iter().any(|n| n == name)) {
            continue;
        }
        let mut parts = name.splitn(3, '-');
        let (by, from) = (parts.next(), parts.next());
        match (by, from) {
            (Some("front"), Some(b)) if b == boot() => return true,
            (Some("front"), Some(_)) => {
                // Left by an earlier start of the front: that operation is gone.
                let _ = std::fs::remove_file(entry.path());
            }
            (Some("core"), Some(_)) => {
                let written = entry
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
                match written {
                    Some(w) if now.saturating_sub(w) >= STALE_MS => {}
                    _ => return true,
                }
            }
            _ => {}
        }
    }
    false
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_marker_of_another_thread_or_of_core_makes_the_project_busy_until_it_goes() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        assert!(!busy(dir, "p"), "no marker folder: not busy");
        let own = hold(dir, "p");
        assert!(own.written());
        assert!(!busy(dir, "p"), "this thread's own marker does not count");
        let other = std::thread::spawn({
            let dir = dir.to_path_buf();
            move || busy(&dir, "p")
        })
        .join()
        .unwrap();
        assert!(other, "another thread sees this thread's marker");
        assert!(!busy(dir, "q"), "markers are per project");
        drop(own);
        assert!(!busy(dir, "p"));
        assert!(
            !dir.join(DIR).exists(),
            "the empty marker folders go with the last marker"
        );

        std::fs::create_dir_all(folder(dir, "p")).unwrap();
        std::fs::write(folder(dir, "p").join("core-abc-0"), "").unwrap();
        assert!(busy(dir, "p"), "a fresh core marker counts");
        assert!(
            !busy_at(dir, "p", now_ms() + STALE_MS + 1000),
            "a core marker counts for STALE_MS only"
        );
        std::fs::remove_file(folder(dir, "p").join("core-abc-0")).unwrap();

        let earlier = folder(dir, "p").join("front-0-7");
        std::fs::write(&earlier, "").unwrap();
        assert!(
            !busy(dir, "p"),
            "a marker of an earlier start of the front is stale"
        );
        assert!(!earlier.exists(), "and it is removed");
        std::fs::write(folder(dir, "p").join("notes.txt"), "").unwrap();
        assert!(!busy(dir, "p"), "other names are not markers");
    }

    #[test]
    fn a_cleanup_puts_its_files_back_when_an_operation_began() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let docs = crate::lifecycle::documents_dir(dir, "p");
        std::fs::create_dir_all(&docs).unwrap();
        let (a, b) = (docs.join("a.pdf"), docs.join("b.json"));
        std::fs::write(&a, "QA a").unwrap();
        std::fs::write(&b, "QA b").unwrap();
        remove_unless_busy(dir, "p", vec![a.clone(), docs.join("gone.pdf")], None);
        assert!(!a.exists(), "nothing in progress: removed");
        assert!(b.exists(), "only what was listed");
        std::fs::write(&a, "QA a").unwrap();
        // Another thread's operation holds a marker: put back.
        let other = std::thread::spawn({
            let (dir, a) = (dir.to_path_buf(), a.clone());
            move || {
                let _op = hold(&dir, "p");
                std::thread::spawn(move || remove_unless_busy(&dir, "p", vec![a], None))
                    .join()
                    .unwrap();
            }
        });
        other.join().unwrap();
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "QA a", "put back");
        assert!(
            !dir.join(DIR).exists(),
            "no cleanup folder or marker is left"
        );
    }

    #[test]
    fn a_list_saved_since_it_was_read_puts_the_files_back() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        std::fs::write(dir.join("projects.json"), "{}").unwrap();
        let read_at = list_stamp(dir);
        let docs = crate::lifecycle::documents_dir(dir, "p");
        std::fs::create_dir_all(&docs).unwrap();
        let a = docs.join("a.pdf");
        std::fs::write(&a, "QA a").unwrap();
        remove_unless_busy(dir, "p", vec![a.clone()], Some(&read_at));
        assert!(!a.exists(), "the list is still the one read: removed");
        std::fs::write(&a, "QA a").unwrap();
        // A record lands: the store replaces projects.json.
        std::fs::write(dir.join("projects.json.qa-tmp"), r#"{"projects":[]}"#).unwrap();
        std::fs::rename(dir.join("projects.json.qa-tmp"), dir.join("projects.json")).unwrap();
        remove_unless_busy(dir, "p", vec![a.clone()], Some(&read_at));
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "QA a", "put back");
    }

    #[test]
    fn a_list_that_cannot_be_looked_at_never_matches() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(
            list_stamp(root.path()),
            list_stamp(root.path()),
            "no file: equal"
        );
        let file = root.path().join("not-a-folder");
        std::fs::write(&file, "").unwrap();
        assert_ne!(
            list_stamp(&file),
            list_stamp(&file),
            "unreadable: never equal"
        );
    }

    #[test]
    fn what_an_earlier_start_left_set_aside_is_put_back() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let docs = crate::lifecycle::documents_dir(dir, "p");
        let left = folder(dir, "p").join(".pruning-front-0-1");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&docs).unwrap();
        std::fs::write(left.join("0.d.b.pdf"), "QA b").unwrap();
        std::fs::write(left.join("1.zz.c.pdf"), "QA c").unwrap();
        // A link named like a cleanup's folder is never followed.
        let elsewhere = dir.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("0.d.keep.pdf"), "QA keep").unwrap();
        std::os::unix::fs::symlink(&elsewhere, folder(dir, "p").join(".pruning-front-0-2"))
            .unwrap();
        let other = docs.join("other.pdf");
        std::fs::write(&other, "QA other").unwrap();
        remove_unless_busy(dir, "p", vec![other.clone()], None);
        assert_eq!(std::fs::read_to_string(docs.join("b.pdf")).unwrap(), "QA b");
        assert!(!other.exists());
        assert!(!left.join("0.d.b.pdf").exists(), "put back, then removed");
        assert!(
            left.join("1.zz.c.pdf").exists(),
            "one it cannot place stays"
        );
        assert!(
            elsewhere.join("0.d.keep.pdf").exists(),
            "a link is not followed"
        );
        assert!(!docs.join("keep.pdf").exists());
    }

    /// Markers are written while other operations end and tidy the folders away (bounded stress).
    #[test]
    fn a_marker_is_always_written_while_folders_are_tidied_away() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().to_path_buf();
        let workers: Vec<_> = ["p", "q", "p"]
            .into_iter()
            .map(|project| {
                let dir = dir.clone();
                std::thread::spawn(move || {
                    let mut missed = 0;
                    for _ in 0..300 {
                        let h = hold(&dir, project);
                        if !h.written() {
                            missed += 1;
                        }
                        drop(h);
                        remove_unless_busy(&dir, project, vec![dir.join("none")], None);
                    }
                    missed
                })
            })
            .collect();
        let missed: u32 = workers.into_iter().map(|w| w.join().unwrap()).sum();
        assert_eq!(missed, 0, "every marker was written");
        assert!(
            !dir.join(DIR).exists(),
            "and every folder tidied at the end"
        );
    }

    #[test]
    fn a_marker_is_never_written_into_a_missing_user_folder() {
        let root = tempfile::tempdir().unwrap();
        let gone = root.path().join("users").join("gone");
        let h = hold(&gone, "p");
        assert!(!h.written());
        drop(h);
        assert!(!gone.exists(), "the account folder is not re-created");
    }
}
