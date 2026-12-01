//! Tenant-rooted file access: every path is resolved under the canonical graph root, symlinks
//! are refused at every step, and writes are atomic (temp file in the same directory, fsync,
//! rename, directory fsync).
//!
//! Race hardening (best effort: no `openat`, which would need `unsafe`):
//!
//! - Files are opened with `O_NOFOLLOW` (and `O_NONBLOCK`, so a FIFO swapped in cannot block a
//!   read); the opened file must be a regular, singly linked file, and the path must still name
//!   it (same device and inode) right after the open.
//! - [`Root::replace`] compares the file on disk with what the caller read, right before the
//!   rename, and fails with [`GraphError::Conflict`] when it changed (the caller re-reads and
//!   retries). A new file is published with a hard link, which never replaces a file created
//!   concurrently at the destination; [`Root::rename_new`] works the same way.
//! - The folder is re-checked (not a symlink, inside the root) right before every rename. A
//!   folder swapped for a symlink between that check and the rename cannot be detected with
//!   path-based calls.
//! - [`Root::lock`] takes a per-graph advisory lock (`flock`) that serialises Noevia's own
//!   writers; other programs (the outliner, a sync client) are covered by the compare step.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use crate::names;
use crate::GraphError;

/// The largest existing page the writer will read (and so update). A bigger file is left alone.
pub const MAX_EXISTING_BYTES: u64 = 4 * 1024 * 1024;

pub(crate) const TEMP_MARK: &str = ".noevia-tmp-";
const TEMP_SUFFIX: &str = ".md.part";
/// A temp file older than this is a leftover of a crashed write; it is removed on open.
pub const STALE_TEMP_AGE: Duration = Duration::from_secs(3600);
/// The per-graph advisory lock file, in the graph root (hidden; the outliner ignores it).
pub const LOCK_FILE: &str = ".noevia-graph.lock";

/// The two graph sub-folders the writer touches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Folder {
    Pages,
    Journals,
}

impl Folder {
    pub fn as_str(self) -> &'static str {
        match self {
            Folder::Pages => "pages",
            Folder::Journals => "journals",
        }
    }
}

/// Points in an atomic write where a test can inject a failure or a concurrent change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stage {
    TempWritten,
    BeforeRename,
}

#[cfg(test)]
thread_local! {
    /// Test seam: the error [`Root::read_head`] returns for one relative path (this thread only).
    pub(crate) static READ_HEAD_FAULT: std::cell::RefCell<Option<(String, GraphError)>> =
        const { std::cell::RefCell::new(None) };
}

fn io_err(e: &io::Error) -> GraphError {
    GraphError::Io(e.kind())
}

#[cfg(unix)]
fn is_symlink_refusal(e: &io::Error) -> bool {
    e.raw_os_error() == Some(libc::ELOOP)
}

#[cfg(not(unix))]
fn is_symlink_refusal(_: &io::Error) -> bool {
    false
}

/// Open options that never follow a final-component symlink and never block on a FIFO.
fn no_follow(o: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    o
}

#[cfg(unix)]
fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev() && a.ino() == b.ino()
}

#[cfg(not(unix))]
fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    a.len() == b.len() && a.modified().ok() == b.modified().ok()
}

/// A relative path the writer may produce: `pages/<stem>.md` or `journals/<stem>.md`.
pub fn parse_rel(rel: &str) -> Result<(Folder, &str), GraphError> {
    let (dir, file) = rel.split_once('/').ok_or(GraphError::PathEscape)?;
    let folder = match dir {
        "pages" => Folder::Pages,
        "journals" => Folder::Journals,
        _ => return Err(GraphError::PathEscape),
    };
    let stem = file.strip_suffix(".md").ok_or(GraphError::PathEscape)?;
    if !names::valid_stem(stem) {
        return Err(GraphError::PathEscape);
    }
    Ok((folder, stem))
}

/// Holds the per-graph advisory lock until dropped.
#[derive(Debug)]
pub(crate) struct GraphLock {
    _file: File,
}

#[derive(Debug, Clone)]
pub(crate) struct Root {
    root: PathBuf,
}

impl Root {
    pub fn open(user_root: &Path) -> Result<Root, GraphError> {
        let meta = fs::symlink_metadata(user_root).map_err(|_| GraphError::RootInvalid)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(GraphError::RootInvalid);
        }
        let root = fs::canonicalize(user_root).map_err(|_| GraphError::RootInvalid)?;
        Ok(Root { root })
    }

    pub fn path(&self) -> &Path {
        &self.root
    }

    /// Take the per-graph advisory lock, waiting at most `wait` ([`GraphError::LockTimeout`]
    /// after that: the write is not made, never an unbounded wait). Every Noevia writer of this
    /// graph, in any thread or process, holds it for a whole read-merge-write.
    pub fn lock(&self, wait: Duration) -> Result<GraphLock, GraphError> {
        let p = self.root.join(LOCK_FILE);
        let f = no_follow(OpenOptions::new().read(true).write(true).create(true))
            .open(&p)
            .map_err(|e| {
                if is_symlink_refusal(&e) {
                    GraphError::PathEscape
                } else {
                    io_err(&e)
                }
            })?;
        let m = f.metadata().map_err(|e| io_err(&e))?;
        if !m.is_file() {
            return Err(GraphError::NotAFile);
        }
        let deadline = Instant::now() + wait;
        let mut pause = Duration::from_millis(2);
        loop {
            match f.try_lock() {
                Ok(()) => return Ok(GraphLock { _file: f }),
                Err(std::fs::TryLockError::WouldBlock) => {
                    let now = Instant::now();
                    if now >= deadline {
                        return Err(GraphError::LockTimeout);
                    }
                    std::thread::sleep(pause.min(deadline - now));
                    pause = (pause * 2).min(Duration::from_millis(50));
                }
                Err(std::fs::TryLockError::Error(e)) => return Err(io_err(&e)),
            }
        }
    }

    /// Remove temp files of crashed writes (older than [`STALE_TEMP_AGE`], or at any age when
    /// hard-linked to a published page). Best effort: a
    /// missing or unusable folder is skipped, and nothing but such temp files is touched.
    pub fn clean_stale_temps(&self) {
        let now = SystemTime::now();
        for f in [Folder::Pages, Folder::Journals] {
            let dir = self.root.join(f.as_str());
            if self.check_inside(&dir).is_err() {
                continue;
            }
            let Ok(rd) = fs::read_dir(&dir) else { continue };
            for e in rd.flatten() {
                let name = e.file_name();
                let Some(name) = name.to_str() else { continue };
                if !(name.starts_with(TEMP_MARK) && name.ends_with(TEMP_SUFFIX)) {
                    continue;
                }
                let p = dir.join(name);
                let Ok(m) = fs::symlink_metadata(&p) else {
                    continue;
                };
                let stale = m
                    .modified()
                    .ok()
                    .and_then(|t| now.duration_since(t).ok())
                    .is_some_and(|age| age > STALE_TEMP_AGE);
                // A temp file with a second name is a publish whose cleanup failed: the other
                // name is the real page, and every read refuses it while the temp name stays.
                if m.is_file() && (stale || hard_linked(&m)) {
                    let _ = fs::remove_file(&p);
                }
            }
        }
    }

    /// The sub-folder, created when missing; refused when it is a symlink, not a directory, or
    /// resolves outside the root.
    pub fn folder(&self, f: Folder) -> Result<PathBuf, GraphError> {
        self.folder_in(f, true)?.ok_or(GraphError::NotADirectory)
    }

    /// The sub-folder, never created: `None` when it does not exist (same refusals as
    /// [`Root::folder`]). The read-only reader uses this, so a read never writes.
    pub(crate) fn folder_existing(&self, f: Folder) -> Result<Option<PathBuf>, GraphError> {
        self.folder_in(f, false)
    }

    fn folder_in(&self, f: Folder, create: bool) -> Result<Option<PathBuf>, GraphError> {
        let p = self.root.join(f.as_str());
        match fs::symlink_metadata(&p) {
            Ok(m) if m.file_type().is_symlink() => return Err(GraphError::PathEscape),
            Ok(m) if !m.is_dir() => return Err(GraphError::NotADirectory),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound && !create => return Ok(None),
            Err(e) if e.kind() == io::ErrorKind::NotFound => match fs::create_dir(&p) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(io_err(&e)),
            },
            Err(e) => return Err(io_err(&e)),
        }
        self.check_inside(&p)?;
        Ok(Some(p))
    }

    fn check_inside(&self, dir: &Path) -> Result<(), GraphError> {
        let m = fs::symlink_metadata(dir).map_err(|e| io_err(&e))?;
        if m.file_type().is_symlink() {
            return Err(GraphError::PathEscape);
        }
        if !m.is_dir() {
            return Err(GraphError::NotADirectory);
        }
        let real = fs::canonicalize(dir).map_err(|e| io_err(&e))?;
        if real.parent() != Some(self.root.as_path()) {
            return Err(GraphError::PathEscape);
        }
        Ok(())
    }

    /// Absolute path of `rel` (see [`parse_rel`]) after every check.
    pub fn resolve(&self, rel: &str) -> Result<PathBuf, GraphError> {
        let (folder, stem) = parse_rel(rel)?;
        let dir = self.folder(folder)?;
        Self::checked_file(&dir, stem)
    }

    /// [`Root::resolve`] that never creates the folder: `None` when it does not exist.
    pub(crate) fn resolve_existing(&self, rel: &str) -> Result<Option<PathBuf>, GraphError> {
        let (folder, stem) = parse_rel(rel)?;
        match self.folder_existing(folder)? {
            Some(dir) => Self::checked_file(&dir, stem).map(Some),
            None => Ok(None),
        }
    }

    fn checked_file(dir: &Path, stem: &str) -> Result<PathBuf, GraphError> {
        let p = dir.join(format!("{stem}.md"));
        match fs::symlink_metadata(&p) {
            Ok(m) if m.file_type().is_symlink() => Err(GraphError::PathEscape),
            Ok(m) if !m.is_file() => Err(GraphError::NotAFile),
            Ok(m) if hard_linked(&m) => Err(GraphError::PathEscape),
            Ok(_) => Ok(p),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(p),
            Err(e) => Err(io_err(&e)),
        }
    }

    /// Open the existing file at the resolved path `p` for reading, without following a
    /// symlink; `None` when absent. The opened file must be a regular, singly linked file that
    /// the path still names.
    fn open_existing(&self, p: &Path) -> Result<Option<(File, fs::Metadata)>, GraphError> {
        let f = match no_follow(OpenOptions::new().read(true)).open(p) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) if is_symlink_refusal(&e) => return Err(GraphError::PathEscape),
            Err(e) => return Err(io_err(&e)),
        };
        let m = f.metadata().map_err(|e| io_err(&e))?;
        if !m.is_file() {
            return Err(GraphError::NotAFile);
        }
        if hard_linked(&m) {
            return Err(GraphError::PathEscape);
        }
        match fs::symlink_metadata(p) {
            Ok(l) if !l.file_type().is_symlink() && same_file(&m, &l) => Ok(Some((f, m))),
            Ok(_) => Err(GraphError::PathEscape),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Err(GraphError::Conflict),
            Err(e) => Err(io_err(&e)),
        }
    }

    /// The file's text, `None` when absent. Refuses files over [`MAX_EXISTING_BYTES`] and
    /// non-UTF-8 files (both are left untouched).
    pub fn read(&self, rel: &str) -> Result<Option<String>, GraphError> {
        let p = self.resolve(rel)?;
        match self.open_existing(&p)? {
            Some((f, _)) => read_bounded(f).map(Some),
            None => Ok(None),
        }
    }

    /// The first `max` bytes of the file as lossy UTF-8, cut after the last whole line when the
    /// file is longer; `None` when absent. Works on files of any size: it finds a page's
    /// properties without reading the whole page.
    pub fn read_head(&self, rel: &str, max: usize) -> Result<Option<String>, GraphError> {
        #[cfg(test)]
        if let Some(e) = READ_HEAD_FAULT.with(|f| match &*f.borrow() {
            Some((r, e)) if r == rel => Some(*e),
            _ => None,
        }) {
            return Err(e);
        }
        let p = self.resolve(rel)?;
        let Some((f, _)) = self.open_existing(&p)? else {
            return Ok(None);
        };
        let mut buf = Vec::with_capacity(max.min(64 * 1024));
        f.take(max as u64)
            .read_to_end(&mut buf)
            .map_err(|e| io_err(&e))?;
        if buf.len() >= max {
            let keep = buf.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
            buf.truncate(keep);
        }
        Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
    }

    /// The first `max` bytes of the file as strict UTF-8 (cut after the last whole line when
    /// the file is longer), without ever creating a folder; `None` when the file or its folder
    /// is absent. A file over `max_file` bytes is refused ([`GraphError::PageTooLarge`]) and a
    /// file that is not UTF-8 too ([`GraphError::NotUtf8`]). Used by the read-only reader.
    pub(crate) fn read_prefix(
        &self,
        rel: &str,
        max: usize,
        max_file: u64,
    ) -> Result<Option<Prefix>, GraphError> {
        let Some(p) = self.resolve_existing(rel)? else {
            return Ok(None);
        };
        let Some((f, m)) = self.open_existing(&p)? else {
            return Ok(None);
        };
        if m.len() > max_file {
            return Err(GraphError::PageTooLarge);
        }
        let mut buf = Vec::with_capacity(max.min(64 * 1024));
        f.take(max as u64)
            .read_to_end(&mut buf)
            .map_err(|e| io_err(&e))?;
        if m.len() > buf.len() as u64 {
            let keep = buf.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
            buf.truncate(keep);
        }
        let text = String::from_utf8(buf).map_err(|_| GraphError::NotUtf8)?;
        Ok(Some(Prefix { text }))
    }

    /// Like [`Root::stems`] for a reader: never creates the folder (missing: empty), and skips
    /// an entry it cannot list instead of failing. At most `max_entries` directory entries are
    /// read (valid or not); the flag is `true` when the folder had more, which are not read.
    pub(crate) fn stems_existing(
        &self,
        f: Folder,
        max_entries: usize,
    ) -> Result<(BTreeMap<String, Vec<String>>, bool), GraphError> {
        let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let Some(dir) = self.folder_existing(f)? else {
            return Ok((out, false));
        };
        let mut more = false;
        for (read, e) in fs::read_dir(&dir).map_err(|e| io_err(&e))?.enumerate() {
            if read >= max_entries {
                more = true;
                break;
            }
            let Ok(e) = e else { continue };
            let name = e.file_name();
            let Some(stem) = name.to_str().and_then(|n| n.strip_suffix(".md")) else {
                continue;
            };
            if names::valid_stem(stem) {
                out.entry(stem.to_lowercase())
                    .or_default()
                    .push(stem.to_string());
            }
        }
        for v in out.values_mut() {
            v.sort();
        }
        Ok((out, more))
    }

    /// Every `*.md` stem in the folder (temp and invalid names skipped; any file type, so a
    /// symlink or folder still holds its name), grouped by its lower-case form: the outliner
    /// treats page names case-insensitively.
    pub fn stems(&self, f: Folder) -> Result<BTreeMap<String, Vec<String>>, GraphError> {
        let dir = self.folder(f)?;
        let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for e in fs::read_dir(&dir).map_err(|e| io_err(&e))? {
            let e = e.map_err(|e| io_err(&e))?;
            let name = e.file_name();
            let Some(stem) = name.to_str().and_then(|n| n.strip_suffix(".md")) else {
                continue;
            };
            if !names::valid_stem(stem) {
                continue;
            }
            out.entry(stem.to_lowercase())
                .or_default()
                .push(stem.to_string());
        }
        for v in out.values_mut() {
            v.sort();
        }
        Ok(out)
    }

    /// Atomically replace the file the caller read as `expected` (`None`: it did not exist).
    pub fn replace(
        &self,
        rel: &str,
        expected: Option<&str>,
        bytes: &[u8],
    ) -> Result<(), GraphError> {
        self.replace_with(rel, expected, bytes, &|_| Ok(()))
    }

    /// [`Root::replace`] with a hook called at each [`Stage`]; an error from it aborts the
    /// write as a real I/O failure would.
    ///
    /// Right before the rename the file on disk is compared with `expected`; a difference
    /// (edited, created or removed meanwhile, or swapped for a link) aborts the write with
    /// [`GraphError::Conflict`] (or [`GraphError::PathEscape`]) and leaves the file as it is.
    /// The new file keeps the old file's permission bits. A new file is published with a hard
    /// link, which fails instead of replacing a file created meanwhile.
    pub(crate) fn replace_with(
        &self,
        rel: &str,
        expected: Option<&str>,
        bytes: &[u8],
        fault: &dyn Fn(Stage) -> io::Result<()>,
    ) -> Result<(), GraphError> {
        let target = self.resolve(rel)?;
        let dir = target.parent().ok_or(GraphError::PathEscape)?.to_path_buf();
        let tmp = dir.join(temp_name());
        let result = (|| -> Result<Placed, GraphError> {
            let mut f = no_follow(OpenOptions::new().write(true).create_new(true))
                .open(&tmp)
                .map_err(|e| io_err(&e))?;
            f.write_all(bytes).map_err(|e| io_err(&e))?;
            fault(Stage::TempWritten).map_err(|e| io_err(&e))?;
            fault(Stage::BeforeRename).map_err(|e| io_err(&e))?;
            // The folder and the target must still be ours, and the target unchanged.
            self.check_inside(&dir)?;
            match (expected, self.open_existing(&target)?) {
                (None, None) => {}
                (Some(want), Some((cur, meta))) => {
                    let now = read_bounded(cur).map_err(|e| match e {
                        GraphError::PageTooLarge | GraphError::NotUtf8 => GraphError::Conflict,
                        e => e,
                    })?;
                    if now != want {
                        return Err(GraphError::Conflict);
                    }
                    f.set_permissions(meta.permissions())
                        .map_err(|e| io_err(&e))?;
                }
                _ => return Err(GraphError::Conflict),
            }
            f.sync_all().map_err(|e| io_err(&e))?;
            drop(f);
            if expected.is_some() {
                fs::rename(&tmp, &target).map_err(|e| io_err(&e))?;
                Ok(Placed::Moved)
            } else {
                link_new(&tmp, &target)
            }
        })();
        match result {
            Ok(Placed::Moved) => {}
            Ok(Placed::Linked) => finish_link(&tmp, &target, &|p| fs::remove_file(p))?,
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                return Err(e);
            }
        }
        sync_dir(&dir)
    }

    /// Move `from` to `to` (both relative, same rules), never replacing an existing `to`, also
    /// not one created concurrently ([`GraphError::NameTaken`]).
    pub fn rename_new(&self, from: &str, to: &str) -> Result<(), GraphError> {
        let src = self.resolve(from)?;
        let dst = self.resolve(to)?;
        if self.open_existing(&src)?.is_none() {
            return Err(GraphError::Conflict);
        }
        match link_new(&src, &dst) {
            Ok(Placed::Linked) => finish_link(&src, &dst, &|p| fs::remove_file(p))?,
            Ok(Placed::Moved) => {}
            Err(GraphError::Conflict) => return Err(GraphError::NameTaken),
            Err(e) => return Err(e),
        }
        sync_dir(dst.parent().ok_or(GraphError::PathEscape)?)
    }
}

/// The start of a file, for a reader.
#[derive(Debug)]
pub(crate) struct Prefix {
    pub text: String,
}

/// How [`link_new`] placed the file.
enum Placed {
    /// Hard-linked: the source still exists and the caller removes it.
    Linked,
    /// Renamed: the source is gone.
    Moved,
}

/// Publish `src` at `dst` without replacing an existing `dst`: a hard link, which fails
/// atomically when `dst` exists ([`GraphError::Conflict`]). On a file system without hard links
/// it falls back to check-then-rename (the graph lock still serialises Noevia's writers).
fn link_new(src: &Path, dst: &Path) -> Result<Placed, GraphError> {
    match fs::hard_link(src, dst) {
        Ok(()) => Ok(Placed::Linked),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(GraphError::Conflict),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::Unsupported | io::ErrorKind::PermissionDenied
            ) =>
        {
            if fs::symlink_metadata(dst).is_ok() {
                return Err(GraphError::Conflict);
            }
            fs::rename(src, dst).map_err(|e| io_err(&e))?;
            Ok(Placed::Moved)
        }
        Err(e) => Err(io_err(&e)),
    }
}

/// Attempts at removing the source name after a hard link.
const UNLINK_ATTEMPTS: usize = 3;

/// Finish a [`link_new`] that returned [`Placed::Linked`]: remove the source name (`remove`,
/// retried; an already missing source counts as removed). The file must not be left under two
/// names, because every read refuses a hard-linked file and the page would be taken for lost
/// (and written again as a duplicate). So when the source cannot be removed, the destination
/// link (ours, checked by device and inode) is removed again, which leaves the source as it was
/// and the destination absent, and the error is returned; a temp name left that way is removed
/// on the next [`Root::clean_stale_temps`].
fn finish_link(
    src: &Path,
    dst: &Path,
    remove: &dyn Fn(&Path) -> io::Result<()>,
) -> Result<(), GraphError> {
    let mut last = None;
    for _ in 0..UNLINK_ATTEMPTS {
        match remove(src) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => last = Some(e),
        }
    }
    if let (Ok(a), Ok(b)) = (fs::symlink_metadata(src), fs::symlink_metadata(dst)) {
        if same_file(&a, &b) {
            let _ = fs::remove_file(dst);
        }
    }
    Err(last.map_or(GraphError::Io(io::ErrorKind::Other), |e| io_err(&e)))
}

fn read_bounded(f: File) -> Result<String, GraphError> {
    let mut buf = Vec::new();
    f.take(MAX_EXISTING_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| io_err(&e))?;
    if buf.len() as u64 > MAX_EXISTING_BYTES {
        return Err(GraphError::PageTooLarge);
    }
    String::from_utf8(buf).map_err(|_| GraphError::NotUtf8)
}

#[cfg(unix)]
fn hard_linked(m: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    m.nlink() > 1
}

#[cfg(not(unix))]
fn hard_linked(_: &fs::Metadata) -> bool {
    false
}

fn temp_name() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    format!(
        "{TEMP_MARK}{}-{nanos:08x}-{}{TEMP_SUFFIX}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    )
}

/// Persist a rename (folder fsync). A platform that cannot fsync a folder (`Unsupported`,
/// `InvalidInput`) is not an error; every other failure is reported.
fn sync_dir(dir: &Path) -> Result<(), GraphError> {
    match File::open(dir).and_then(|d| d.sync_all()) {
        Ok(()) => Ok(()),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::Unsupported | io::ErrorKind::InvalidInput
            ) =>
        {
            Ok(())
        }
        Err(e) => Err(io_err(&e)),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic, clippy::indexing_slicing)]
    use super::*;

    fn entries(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    fn put(root: &Root, rel: &str, bytes: &[u8]) -> Result<(), GraphError> {
        let old = root.read(rel)?;
        root.replace(rel, old.as_deref(), bytes)
    }

    #[test]
    fn failed_write_keeps_the_old_file_and_leaves_no_temp_file() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Root::open(tmp.path()).unwrap();
        put(&root, "pages/A.md", b"old\n").unwrap();
        let pages = tmp.path().join("pages");
        for stage in [Stage::TempWritten, Stage::BeforeRename] {
            let fault = move |s: Stage| {
                if s == stage {
                    Err(io::Error::other("injected"))
                } else {
                    Ok(())
                }
            };
            let big = vec![b'x'; 1 << 20];
            let r = root.replace_with("pages/A.md", Some("old\n"), &big, &fault);
            assert_eq!(r, Err(GraphError::Io(io::ErrorKind::Other)));
            assert_eq!(fs::read(pages.join("A.md")).unwrap(), b"old\n");
            assert_eq!(entries(&pages), vec!["A.md".to_string()], "{stage:?}");
        }
        // A failed first write leaves no file at all.
        let fail = |_: Stage| -> io::Result<()> { Err(io::Error::other("injected")) };
        assert!(root
            .replace_with("pages/B.md", None, b"new\n", &fail)
            .is_err());
        assert_eq!(entries(&pages), vec!["A.md".to_string()]);
    }

    #[test]
    fn successful_write_replaces_whole_file_and_leaves_no_temp_file() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Root::open(tmp.path()).unwrap();
        put(&root, "journals/2026_11_30.md", b"one\n").unwrap();
        put(&root, "journals/2026_11_30.md", b"two\n").unwrap();
        let j = tmp.path().join("journals");
        assert_eq!(fs::read(j.join("2026_11_30.md")).unwrap(), b"two\n");
        assert_eq!(entries(&j), vec!["2026_11_30.md".to_string()]);
    }

    #[test]
    fn hard_linked_file_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Root::open(tmp.path()).unwrap();
        put(&root, "pages/A.md", b"x\n").unwrap();
        let outside = tempfile::tempdir().unwrap();
        let other = outside.path().join("secret.md");
        fs::write(&other, b"secret\n").unwrap();
        if fs::hard_link(&other, tmp.path().join("pages/H.md")).is_ok() && cfg!(unix) {
            assert_eq!(
                put(&root, "pages/H.md", b"y\n"),
                Err(GraphError::PathEscape)
            );
            assert_eq!(fs::read(&other).unwrap(), b"secret\n");
        }
    }

    #[test]
    fn external_edit_between_read_and_rename_is_kept_and_reported() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Root::open(tmp.path()).unwrap();
        put(&root, "pages/A.md", b"v1\n").unwrap();
        let path = tmp.path().join("pages/A.md");
        let p2 = path.clone();
        let edit = move |s: Stage| {
            if s == Stage::BeforeRename {
                fs::write(&p2, b"edited by the outliner\n")?;
            }
            Ok(())
        };
        let r = root.replace_with("pages/A.md", Some("v1\n"), b"noevia\n", &edit);
        assert_eq!(r, Err(GraphError::Conflict));
        assert_eq!(fs::read(&path).unwrap(), b"edited by the outliner\n");
        assert_eq!(entries(&tmp.path().join("pages")), vec!["A.md".to_string()]);
    }

    #[test]
    fn new_file_never_replaces_one_created_concurrently() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Root::open(tmp.path()).unwrap();
        root.folder(Folder::Pages).unwrap();
        let path = tmp.path().join("pages/N.md");
        let p2 = path.clone();
        let race = move |s: Stage| {
            if s == Stage::BeforeRename {
                fs::write(&p2, b"theirs\n")?;
            }
            Ok(())
        };
        assert_eq!(
            root.replace_with("pages/N.md", None, b"ours\n", &race),
            Err(GraphError::Conflict)
        );
        assert_eq!(fs::read(&path).unwrap(), b"theirs\n");
        assert_eq!(entries(&tmp.path().join("pages")), vec!["N.md".to_string()]);
    }

    #[test]
    fn rename_new_never_replaces_the_destination() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Root::open(tmp.path()).unwrap();
        put(&root, "pages/A.md", b"a\n").unwrap();
        put(&root, "pages/B.md", b"b\n").unwrap();
        assert_eq!(
            root.rename_new("pages/A.md", "pages/B.md"),
            Err(GraphError::NameTaken)
        );
        assert_eq!(fs::read(tmp.path().join("pages/B.md")).unwrap(), b"b\n");
        root.rename_new("pages/A.md", "pages/C.md").unwrap();
        assert_eq!(
            entries(&tmp.path().join("pages")),
            vec!["B.md".to_string(), "C.md".to_string()]
        );
        // The moved file is singly linked again, so it stays writable.
        put(&root, "pages/C.md", b"c\n").unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn symlink_swapped_in_after_resolve_is_never_written_through() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let root = Root::open(tmp.path()).unwrap();
        put(&root, "pages/A.md", b"v1\n").unwrap();
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret.md");
        fs::write(&secret, b"v1\n").unwrap();
        let path = tmp.path().join("pages/A.md");
        let (p2, s2) = (path.clone(), secret.clone());
        let swap = move |s: Stage| {
            if s == Stage::BeforeRename {
                fs::remove_file(&p2)?;
                symlink(&s2, &p2)?;
            }
            Ok(())
        };
        let r = root.replace_with("pages/A.md", Some("v1\n"), b"noevia\n", &swap);
        assert_eq!(r, Err(GraphError::PathEscape));
        assert_eq!(fs::read(&secret).unwrap(), b"v1\n");
        assert!(fs::symlink_metadata(&path)
            .unwrap()
            .file_type()
            .is_symlink());
        // Reads refuse it too.
        assert_eq!(root.read("pages/A.md"), Err(GraphError::PathEscape));
        assert_eq!(entries(&tmp.path().join("pages")), vec!["A.md".to_string()]);
    }

    #[cfg(unix)]
    #[test]
    fn rewrite_keeps_the_file_mode() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let root = Root::open(tmp.path()).unwrap();
        put(&root, "pages/M.md", b"1\n").unwrap();
        let path = tmp.path().join("pages/M.md");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        put(&root, "pages/M.md", b"2\n").unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640);
    }

    #[test]
    fn a_source_name_that_cannot_be_removed_is_retried_then_rolled_back() {
        use std::cell::Cell;
        let tmp = tempfile::tempdir().unwrap();
        let root = Root::open(tmp.path()).unwrap();
        root.folder(Folder::Pages).unwrap();
        let src = tmp.path().join("pages/src.tmp");
        let dst = tmp.path().join("pages/A.md");
        fs::write(&src, b"page\n").unwrap();

        // The first removals fail, a later one works: the page ends under one name.
        fs::hard_link(&src, &dst).unwrap();
        let calls = Cell::new(0);
        let flaky = |p: &Path| {
            calls.set(calls.get() + 1);
            if calls.get() < UNLINK_ATTEMPTS {
                Err(io::Error::from(io::ErrorKind::PermissionDenied))
            } else {
                fs::remove_file(p)
            }
        };
        finish_link(&src, &dst, &flaky).unwrap();
        assert_eq!(calls.get(), UNLINK_ATTEMPTS);
        assert!(!src.exists());
        assert_eq!(root.read("pages/A.md").unwrap().as_deref(), Some("page\n"));
        fs::remove_file(&dst).unwrap();

        // Every removal fails: the destination link is taken back, nothing stays under two names.
        fs::write(&src, b"page\n").unwrap();
        fs::hard_link(&src, &dst).unwrap();
        let broken = |_: &Path| Err(io::Error::from(io::ErrorKind::PermissionDenied));
        assert_eq!(
            finish_link(&src, &dst, &broken),
            Err(GraphError::Io(io::ErrorKind::PermissionDenied))
        );
        assert!(!dst.exists());
        assert_eq!(fs::read(&src).unwrap(), b"page\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(fs::metadata(&src).unwrap().nlink(), 1);
        }

        // A destination that is another file (replaced meanwhile) is left alone.
        fs::hard_link(&src, &dst).unwrap();
        fs::remove_file(&dst).unwrap();
        fs::write(&dst, b"someone else's\n").unwrap();
        assert!(finish_link(&src, &dst, &broken).is_err());
        assert_eq!(fs::read(&dst).unwrap(), b"someone else's\n");

        // A source that is already gone counts as removed.
        let gone = |_: &Path| Err(io::Error::from(io::ErrorKind::NotFound));
        finish_link(&src, &dst, &gone).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_hard_linked_temp_file_is_removed_on_open_at_any_age() {
        use std::os::unix::fs::MetadataExt;
        let tmp = tempfile::tempdir().unwrap();
        let root = Root::open(tmp.path()).unwrap();
        put(&root, "pages/A.md", b"a\n").unwrap();
        let temp = tmp
            .path()
            .join(format!("pages/{TEMP_MARK}9-0-0{TEMP_SUFFIX}"));
        fs::hard_link(tmp.path().join("pages/A.md"), &temp).unwrap();
        assert_eq!(root.read("pages/A.md"), Err(GraphError::PathEscape));
        // A fresh temp file with one name (a write in progress) is kept.
        let fresh = tmp
            .path()
            .join(format!("pages/{TEMP_MARK}8-0-0{TEMP_SUFFIX}"));
        fs::write(&fresh, b"x").unwrap();
        root.clean_stale_temps();
        assert!(!temp.exists() && fresh.exists());
        assert_eq!(
            fs::metadata(tmp.path().join("pages/A.md")).unwrap().nlink(),
            1
        );
        assert_eq!(root.read("pages/A.md").unwrap().as_deref(), Some("a\n"));
    }

    #[test]
    fn a_reader_listing_stops_at_the_entry_cap() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Root::open(tmp.path()).unwrap();
        fs::create_dir_all(tmp.path().join("pages")).unwrap();
        for i in 0..20 {
            fs::write(tmp.path().join(format!("pages/P{i}.md")), "- x\n").unwrap();
        }
        let count = |m: &BTreeMap<String, Vec<String>>| m.values().map(Vec::len).sum::<usize>();
        let (m, more) = root.stems_existing(Folder::Pages, 5).unwrap();
        assert_eq!((count(&m), more), (5, true));
        let (m, more) = root.stems_existing(Folder::Pages, 0).unwrap();
        assert_eq!((count(&m), more), (0, true));
        let (m, more) = root.stems_existing(Folder::Pages, 20).unwrap();
        assert_eq!((count(&m), more), (20, false));
        let (m, more) = root.stems_existing(Folder::Pages, 1000).unwrap();
        assert_eq!((count(&m), more), (20, false));
        // A missing folder is empty, not truncated.
        let (m, more) = root.stems_existing(Folder::Journals, 5).unwrap();
        assert_eq!((count(&m), more), (0, false));
    }

    #[test]
    fn stale_temp_files_are_removed_on_open_and_fresh_ones_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let pages = tmp.path().join("pages");
        fs::create_dir(&pages).unwrap();
        let stale = pages.join(format!("{TEMP_MARK}1-0-0{TEMP_SUFFIX}"));
        let fresh = pages.join(format!("{TEMP_MARK}2-0-0{TEMP_SUFFIX}"));
        let other = pages.join("old note.md");
        for p in [&stale, &fresh, &other] {
            fs::write(p, b"x").unwrap();
        }
        let two_hours_ago = SystemTime::now() - Duration::from_secs(7200);
        for p in [&stale, &other] {
            File::options()
                .write(true)
                .open(p)
                .unwrap()
                .set_modified(two_hours_ago)
                .unwrap();
        }
        Root::open(tmp.path()).unwrap().clean_stale_temps();
        assert!(!stale.exists());
        assert!(fresh.exists() && other.exists());
    }
}
