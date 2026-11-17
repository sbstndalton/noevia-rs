//! `local_storage.py`: the local-folder corpus backend (legacy tenants, dedicated volumes).

use crate::beneath::{is_symlink, lstat, open_dir, Walk};
use crate::error::ignorable;
use crate::realpath::{join, name, parent, resolve, within};
use crate::trace::{note, show};
use crate::volume::check_volume;
use crate::{CorpusBackend, Entry, Error, Put, PutOutcome};
use rustix::fs::{
    fsync, mkdirat, openat, renameat, unlinkat, AtFlags, Dir, FileType, Mode, OFlags, Stat,
};
use rustix::io::Errno;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::hash_map::RandomState;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::hash::{BuildHasher, Hasher};
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

fn os(p: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(p))
}

/// The content version a local file reports: `"sha256:<hex>"` with the quotes.
pub fn version(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut hex = String::with_capacity(64);
    for b in digest {
        hex.push_str(&format!("{b:02x}"));
    }
    format!("\"sha256:{hex}\"")
}

/// A local corpus folder.
///
/// Named difference (README D3): Python serialises writes with one lock per resolved path;
/// this port uses one lock per backend for every write, which is stricter.
#[derive(Debug)]
pub struct LocalBackend {
    root: Vec<u8>,
    volume_identity: Option<String>,
    reader_uid: Option<u32>,
    closed: AtomicBool,
    write_lock: Mutex<()>,
}

/// `os.path.expanduser` for the forms a configuration uses: `~` and `~/…` from `HOME`.
/// `~name` is refused (Python looks the user up in the password database).
fn expanduser(root: &str) -> Result<Vec<u8>, Error> {
    let Some(rest) = root.strip_prefix('~') else {
        return Ok(root.as_bytes().to_vec());
    };
    if !(rest.is_empty() || rest.starts_with('/')) {
        return Err(Error::Runtime("Could not determine home directory.".into()));
    }
    let home = std::env::var_os("HOME")
        .ok_or_else(|| Error::Runtime("Could not determine home directory.".into()))?;
    let mut home = home.as_bytes().to_vec();
    while home.len() > 1 && home.ends_with(b"/") {
        home.pop();
    }
    let mut out = if home == b"/" && !rest.is_empty() {
        Vec::new()
    } else {
        home
    };
    out.extend_from_slice(rest.as_bytes());
    if out.is_empty() {
        out.push(b'/');
    }
    Ok(out)
}

/// pathlib's `Path.mkdir(mode, parents, exist_ok)`, error precedence included: a missing
/// parent is created first (with `exist_ok=True`), and any other failure is forgiven only
/// for `exist_ok` when the path is a directory afterwards.
///
/// Beyond Python (README D13): the parent of every directory this call makes is synced before
/// it returns, so a root made here (and its new ancestors) survives a crash; a directory that
/// exists already gets the same sync, since its creator may not have reached its own yet.
pub(crate) fn mkdir(path: &[u8], mode: u32, parents: bool, exist_ok: bool) -> Result<(), Error> {
    match fs::DirBuilder::new().mode(mode).create(os(path)) {
        Ok(()) => {
            note(|| format!("mkdir {}", show(path)));
            sync_parent(path, true)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let up = parent(path);
            if !parents || up == crate::realpath::pure(path) {
                return Err(Error::io(&e, path));
            }
            mkdir(&up, 0o777, true, true)?;
            mkdir(path, mode, false, exist_ok)
        }
        Err(e) => {
            if !exist_ok || !is_dir(path)? {
                return Err(Error::io(&e, path));
            }
            if e.kind() == io::ErrorKind::AlreadyExists {
                sync_parent(path, false)?;
            }
            Ok(())
        }
    }
}

/// Sync the directory that holds `path`. `made`: this call created `path`, so the sync must
/// succeed; otherwise a parent this user may not open (an existing root under a folder it cannot
/// read) is left alone, as it cannot be synced by this user at all.
fn sync_parent(path: &[u8], made: bool) -> Result<(), Error> {
    let up = parent(path);
    match File::open(os(&up)) {
        Ok(dir) => {
            dir.sync_all().map_err(|e| Error::fd(&e))?;
            note(|| format!("sync-dir {}", show(&up)));
            Ok(())
        }
        Err(e) if !made && e.kind() == io::ErrorKind::PermissionDenied => Ok(()),
        Err(e) => Err(Error::io(&e, &up)),
    }
}

/// `Path.is_dir()` / `is_file()` / `exists()`: stat following symlinks, `False` for the
/// errnos pathlib ignores, the error otherwise.
fn stat_follow(path: &[u8]) -> Result<Option<fs::Metadata>, Error> {
    match fs::metadata(os(path)) {
        Ok(m) => Ok(Some(m)),
        Err(e) if ignorable(&e) => Ok(None),
        Err(e) => Err(Error::io(&e, path)),
    }
}

fn is_dir(path: &[u8]) -> Result<bool, Error> {
    Ok(stat_follow(path)?.is_some_and(|m| m.is_dir()))
}

/// Python's `open(path, "rb")`: io.FileIO refuses a directory at open time.
fn open_read(path: &[u8]) -> io::Result<File> {
    let file = File::open(os(path))?;
    if file.metadata()?.is_dir() {
        return Err(io::Error::from_raw_os_error(21));
    }
    Ok(file)
}

fn fsync_dir(path: &[u8]) -> Result<(), Error> {
    let dir = File::open(os(path)).map_err(|e| Error::io(&e, path))?;
    dir.sync_all().map_err(|e| Error::fd(&e))
}

const TEMP_CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789_";

fn temp_name(state: &RandomState, counter: u64) -> String {
    let mut hasher = state.build_hasher();
    hasher.write_u64(counter);
    let mut bits = hasher.finish();
    (0..8)
        .map(|_| {
            let index = usize::try_from(bits % TEMP_CHARS.len() as u64).unwrap_or(0);
            let c = char::from(TEMP_CHARS.get(index).copied().unwrap_or(b'a'));
            bits /= TEMP_CHARS.len() as u64;
            c
        })
        .collect()
}

/// `tempfile.mkstemp(prefix=…, suffix=…, dir=…)` in the open directory `dir` (named `dir_path`
/// in errors): a new file, mode 0600, never an existing one. Returns the file and its name.
fn mkstemp(
    dir: &OwnedFd,
    dir_path: &[u8],
    prefix: &[u8],
    suffix: &[u8],
) -> Result<(File, Vec<u8>), Error> {
    let state = RandomState::new();
    for attempt in 0..10_000u64 {
        let mut leaf = prefix.to_vec();
        leaf.extend_from_slice(temp_name(&state, attempt).as_bytes());
        leaf.extend_from_slice(suffix);
        let flags =
            OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        match openat(dir, leaf.as_slice(), flags, Mode::RUSR | Mode::WUSR) {
            Ok(file) => return Ok((File::from(file), leaf)),
            Err(Errno::EXIST) => continue,
            Err(e) => return Err(Error::io(&e.into(), &join(dir_path, &leaf))),
        }
    }
    Err(Error::Os {
        errno: 17,
        filename: None,
        filename2: None,
    })
}

fn escape(relative: &str) -> Error {
    Error::Value(format!(
        "corpus path escapes configured root: {}",
        crate::py::str_repr(relative)
    ))
}

/// A failed walk as the error of a call on `filename`: a component that turned into a symlink
/// is the escape refusal, a directory that could not be made names that directory.
fn walk_error(walk: Walk, relative: &str, filename: &[u8]) -> Error {
    match walk {
        Walk::Escaped => escape(relative),
        Walk::Open { err, .. } => Error::io(&err.into(), filename),
        Walk::Create { err, at } => Error::io(&err.into(), &at),
    }
}

fn is_kind(st: &Stat, kind: FileType) -> bool {
    FileType::from_raw_mode(st.st_mode) == kind
}

impl LocalBackend {
    /// `LocalCorpusBackend(root, volume_identity, reader_uid)`: the root is expanded and
    /// resolved; with an identity the volume is checked, otherwise the root is created.
    pub fn open(
        root: &str,
        volume_identity: Option<&str>,
        reader_uid: Option<u32>,
    ) -> Result<Self, Error> {
        let resolved = resolve(&expanduser(root)?)?;
        let identity = volume_identity.filter(|i| !i.is_empty()).map(str::to_owned);
        match &identity {
            Some(identity) => check_volume(os(&resolved), identity)?,
            None => mkdir(&resolved, 0o777, true, true)?,
        }
        Ok(Self::from_resolved(resolved, identity, reader_uid))
    }

    /// A backend over an already opened (resolved) root, without the constructor's checks:
    /// the leaf protocol opens once and then names the resolved root in every call.
    pub fn from_resolved(
        root: Vec<u8>,
        volume_identity: Option<String>,
        reader_uid: Option<u32>,
    ) -> Self {
        Self {
            root,
            volume_identity: volume_identity.filter(|i| !i.is_empty()),
            reader_uid,
            closed: AtomicBool::new(false),
            write_lock: Mutex::new(()),
        }
    }

    pub fn root(&self) -> &[u8] {
        &self.root
    }

    /// `_path(relative)`: re-check the volume, resolve under the root, refuse an escape.
    fn path(&self, relative: &str) -> Result<Vec<u8>, Error> {
        if let Some(identity) = &self.volume_identity {
            check_volume(os(&self.root), identity)?;
        }
        let candidate = resolve(&join(
            &self.root,
            relative.trim_start_matches('/').as_bytes(),
        ))?;
        if !within(&self.root, &candidate) {
            return Err(escape(relative));
        }
        Ok(candidate)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Python's `open(target, "rb")` for a resolved `target`, `None` when it does not exist.
    /// Opened from the root's descriptor without following a symlink (see `beneath`).
    fn open_file(&self, relative: &str, target: &[u8]) -> Result<Option<File>, Error> {
        let opened = if target == self.root.as_slice() {
            open_read(target)
        } else {
            let dir = match open_dir(&self.root, &parent(target), false) {
                Ok(dir) => dir,
                Err(Walk::Open {
                    err: Errno::NOENT, ..
                }) => return Ok(None),
                Err(walk) => return Err(walk_error(walk, relative, target)),
            };
            Self::open_in(&dir, &name(target), relative)?
        };
        match opened {
            Ok(file) => Ok(Some(file)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(Error::io(&e, target)),
        }
    }

    /// `open(…, "rb")` of `leaf` in the open directory `dir`; a symlink there is an escape.
    fn open_in(dir: &OwnedFd, leaf: &[u8], relative: &str) -> Result<io::Result<File>, Error> {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        match openat(dir, leaf, flags, Mode::empty()) {
            Ok(fd) => {
                let file = File::from(fd);
                Ok(match file.metadata() {
                    // io.FileIO refuses a directory at open time.
                    Ok(meta) if meta.is_dir() => Err(io::Error::from_raw_os_error(21)),
                    Ok(_) => Ok(file),
                    Err(e) => Err(e),
                })
            }
            Err(_) if is_symlink(dir, leaf) => Err(escape(relative)),
            Err(e) => Ok(Err(e.into())),
        }
    }

    fn read_all(file: Option<File>) -> Result<Option<Vec<u8>>, Error> {
        let Some(mut file) = file else {
            return Ok(None);
        };
        let mut data = Vec::new();
        file.read_to_end(&mut data).map_err(|e| Error::fd(&e))?;
        Ok(Some(data))
    }

    /// Write `data` to `leaf` in the open directory `dir` (path `dir_path`) through a temporary
    /// file renamed into place; the rename replaces a symlink at `leaf`, it never follows one.
    fn replace_file(
        &self,
        dir: &OwnedFd,
        dir_path: &[u8],
        leaf: &[u8],
        data: &[u8],
    ) -> Result<(), Error> {
        let target = join(dir_path, leaf);
        let mut prefix = b".".to_vec();
        prefix.extend_from_slice(leaf);
        prefix.push(b'.');
        let (mut file, temp_leaf) = mkstemp(dir, dir_path, &prefix, b".tmp")?;
        let temp = join(dir_path, &temp_leaf);
        let result = (|| {
            if let Some(uid) = self.reader_uid {
                std::os::unix::fs::fchown(&file, Some(uid), None).map_err(|e| Error::fd(&e))?;
            }
            file.write_all(data).map_err(|e| Error::fd(&e))?;
            file.flush().map_err(|e| Error::fd(&e))?;
            file.sync_all().map_err(|e| Error::fd(&e))?;
            note(|| "sync-file".to_owned());
            drop(file);
            renameat(dir, temp_leaf.as_slice(), dir, leaf)
                .map_err(|e| Error::io2(&e.into(), &temp, Some(&target)))?;
            note(|| format!("rename {}", show(&target)));
            fsync(dir).map_err(|e| Error::fd(&e.into()))?;
            note(|| format!("sync-dir {}", show(dir_path)));
            Ok(())
        })();
        // Python's `finally: os.unlink(temp)`: an unlink failure other than "not found"
        // replaces whatever the write raised.
        match unlinkat(dir, temp_leaf.as_slice(), AtFlags::empty()) {
            Err(e) if e != Errno::NOENT => Err(Error::io(&e.into(), &temp)),
            _ => result,
        }
    }

    /// `stat` of a listed child's resolved path, reached from the root without following a
    /// symlink. `Ok(None)`: the path is a symlink or left the root since it was resolved.
    fn stat_resolved(&self, resolved: &[u8]) -> Result<Option<Stat>, Errno> {
        if resolved == self.root.as_slice() {
            return rustix::fs::stat(resolved).map(Some);
        }
        let dir = match open_dir(&self.root, &parent(resolved), false) {
            Ok(dir) => dir,
            Err(Walk::Escaped) => return Ok(None),
            Err(Walk::Open { err, .. } | Walk::Create { err, .. }) => return Err(err),
        };
        let st = lstat(&dir, &name(resolved))?;
        Ok((!is_kind(&st, FileType::Symlink)).then_some(st))
    }
}

impl CorpusBackend for LocalBackend {
    fn get(&self, path: &str) -> Result<Option<(Vec<u8>, Option<String>)>, Error> {
        let target = self.path(path)?;
        let file = self.open_file(path, &target)?;
        Ok(Self::read_all(file)?.map(|data| {
            let v = version(&data);
            (data, Some(v))
        }))
    }

    fn bounded(&self) -> bool {
        true
    }

    fn get_bounded(
        &self,
        path: &str,
        limit: i64,
    ) -> Result<Option<(Vec<u8>, Option<String>)>, Error> {
        let target = self.path(path)?;
        let Some(mut file) = self.open_file(path, &target)? else {
            return Ok(None);
        };
        // read(limit + 1): -1 reads everything, zero nothing, below -1 is refused by io.
        let mut data = Vec::new();
        let want = limit.saturating_add(1);
        if want < -1 {
            return Err(Error::Value(
                "read length must be non-negative or -1".into(),
            ));
        }
        if want == -1 {
            file.read_to_end(&mut data).map_err(|e| Error::fd(&e))?;
        } else {
            file.take(want as u64)
                .read_to_end(&mut data)
                .map_err(|e| Error::fd(&e))?;
        }
        if i64::try_from(data.len()).unwrap_or(i64::MAX) > limit {
            return Err(Error::Value("Import file exceeds its safety limit".into()));
        }
        let v = version(&data);
        Ok(Some((data, Some(v))))
    }

    fn put(&self, path: &str, data: &[u8], put: &Put) -> Result<PutOutcome, Error> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(Error::StoreClosed);
        }
        let target = self.path(path)?;
        if target == self.root {
            // The root itself is a directory: Python fails reading it before it writes.
            self.get(path)?;
            return Err(Error::Os {
                errno: 21,
                filename: Some(String::from_utf8_lossy(&target).into_owned()),
                filename2: None,
            });
        }
        let (dir_path, leaf) = (parent(&target), name(&target));
        // Under the write lock from here (Python locks after its mkdir): a writer of this
        // process never sees a directory another one is still making.
        let _guard = self.lock();
        // `target.parent.mkdir(parents=True, exist_ok=True)`, every ancestor's entry synced.
        let dir = match open_dir(&self.root, &dir_path, true) {
            Ok(dir) => dir,
            Err(Walk::Open {
                err: Errno::NOENT,
                last: true,
            }) if dir_path == self.root => {
                mkdir(&dir_path, 0o777, true, true)?;
                open_dir(&self.root, &dir_path, true)
                    .map_err(|walk| walk_error(walk, path, &dir_path))?
            }
            // mkdir() of a path that is a file: EEXIST, and it is not a directory afterwards.
            Err(Walk::Open {
                err: Errno::NOTDIR,
                last: true,
            }) => return Err(Error::io(&io::Error::from_raw_os_error(17), &dir_path)),
            Err(walk) => return Err(walk_error(walk, path, &dir_path)),
        };
        let current = match Self::open_in(&dir, &leaf, path)? {
            Ok(file) => Self::read_all(Some(file))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(Error::io(&e, &target)),
        };
        let current_version = current.as_deref().map(version);
        if let Some(expected) = put.if_match.as_deref() {
            if current_version.as_deref() != Some(expected) {
                return Ok(PutOutcome {
                    ok: false,
                    version: None,
                    status: 412,
                });
            }
        } else if put.if_none_match == "*" && current.is_some() {
            return Ok(PutOutcome {
                ok: false,
                version: None,
                status: 412,
            });
        }
        self.replace_file(&dir, &dir_path, &leaf, data)?;
        Ok(PutOutcome {
            ok: true,
            version: Some(version(data)),
            status: if current.is_none() { 201 } else { 204 },
        })
    }

    fn can_create_directory(&self) -> bool {
        true
    }

    fn create_directory(&self, path: &str) -> Result<(), Error> {
        let target = self.path(path)?;
        let _guard = self.lock();
        if target == self.root {
            fs::DirBuilder::new()
                .mode(0o755)
                .create(os(&target))
                .map_err(|e| Error::io(&e, &target))?;
            return fsync_dir(&parent(&target));
        }
        let dir = open_dir(&self.root, &parent(&target), false)
            .map_err(|walk| walk_error(walk, path, &target))?;
        let mode = Mode::RWXU | Mode::RGRP | Mode::XGRP | Mode::ROTH | Mode::XOTH;
        mkdirat(&dir, name(&target).as_slice(), mode).map_err(|e| Error::io(&e.into(), &target))?;
        note(|| format!("mkdir {}", show(&target)));
        fsync(&dir).map_err(|e| Error::fd(&e.into()))?;
        note(|| format!("sync-dir {}", show(&parent(&target))));
        Ok(())
    }

    fn exists(&self, path: &str) -> Result<bool, Error> {
        let target = self.path(path)?;
        if target == self.root {
            return Ok(stat_follow(&target)?.is_some_and(|m| m.is_file()));
        }
        let dir = match open_dir(&self.root, &parent(&target), false) {
            Ok(dir) => dir,
            Err(Walk::Open { err, .. }) if ignorable(&io::Error::from(err)) => return Ok(false),
            Err(walk) => return Err(walk_error(walk, path, &target)),
        };
        // A symlink here appeared after the path was resolved: not a file of the corpus.
        match lstat(&dir, &name(&target)) {
            Ok(st) => Ok(is_kind(&st, FileType::RegularFile)),
            Err(e) if ignorable(&io::Error::from(e)) => Ok(false),
            Err(e) => Err(Error::io(&e.into(), &target)),
        }
    }

    fn list_dir(&self, path: &str) -> Result<Vec<Entry>, Error> {
        let directory = self.path(path)?;
        let dir = match open_dir(&self.root, &directory, false) {
            Ok(dir) => dir,
            Err(Walk::Open {
                err: Errno::NOTDIR,
                last: true,
            }) => return Err(Error::NotADirectory(path.to_owned())),
            Err(Walk::Open { err, .. }) if ignorable(&io::Error::from(err)) => {
                return Ok(Vec::new())
            }
            Err(walk) => return Err(walk_error(walk, path, &directory)),
        };
        let mut names = Vec::new();
        for item in Dir::read_from(&dir).map_err(|e| Error::io(&e.into(), &directory))? {
            let item = item.map_err(|e| Error::io(&e.into(), &directory))?;
            let name = item.file_name().to_bytes();
            if name == b"." || name == b".." {
                continue;
            }
            names.push(String::from_utf8(name.to_vec()).map_err(|_| Error::Unencodable)?);
        }
        // sorted(key=name.lower()) is stable: equal keys keep the directory's own order.
        names.sort_by_cached_key(|n| n.to_lowercase());
        let base = path.trim_matches('/');
        let mut entries = Vec::with_capacity(names.len());
        for child_name in names {
            let child = join(&directory, child_name.as_bytes());
            let resolved = resolve(&child)?;
            if !within(&self.root, &resolved) {
                continue;
            }
            // `child.stat()`, through the descriptors: a symlinked child is read at the path it
            // resolved to, and skipped when that path changed under the listing.
            let stat = if resolved == child {
                lstat(&dir, child_name.as_bytes()).map(Some)
            } else {
                self.stat_resolved(&resolved)
            };
            let st = match stat {
                Ok(Some(st)) if !is_kind(&st, FileType::Symlink) => st,
                Ok(_) => continue,
                Err(e) => return Err(Error::io(&e.into(), &child)),
            };
            let child_is_dir = is_kind(&st, FileType::Directory);
            // The field types differ between targets.
            #[allow(clippy::unnecessary_cast, clippy::cast_possible_wrap)]
            let (secs, nanos) = (st.st_mtime as i64, st.st_mtime_nsec as i64);
            let mtime_ns = i128::from(secs) * 1_000_000_000 + i128::from(nanos);
            let lastmod = secs as f64 + nanos as f64 * 1e-9;
            let rel = [base, child_name.as_str()]
                .iter()
                .filter(|p| !p.is_empty())
                .copied()
                .collect::<Vec<_>>()
                .join("/");
            entries.push(Entry {
                path: rel,
                etag: if child_is_dir {
                    None
                } else {
                    Some(format!("\"stat:{mtime_ns}-{}\"", st.st_size))
                },
                lastmod: serde_json::Number::from_f64(lastmod).map_or(Value::Null, Value::Number),
                is_dir: child_is_dir,
                name: child_name,
            });
        }
        Ok(entries)
    }

    fn close(&self) {
        // Later writes are refused: put() would otherwise recreate a deleted tenant's tree.
        self.closed.store(true, Ordering::SeqCst);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn expanduser_forms() {
        assert_eq!(expanduser("/a").unwrap(), b"/a");
        assert_eq!(expanduser("data/corpus").unwrap(), b"data/corpus");
        assert!(matches!(expanduser("~other/x"), Err(Error::Runtime(_))));
    }

    fn steps(root: &std::path::Path) -> Vec<String> {
        let prefix = format!("{}/", root.display());
        let whole = root.display().to_string();
        crate::trace::take()
            .into_iter()
            .map(|step| step.replace(&prefix, "").replace(&whole, "<root>"))
            .collect()
    }

    /// The order that decides what survives a crash: a directory's entry is synced into its
    /// parent before anything is made inside it, the file's bytes before the rename, the
    /// rename before success is reported.
    #[test]
    fn a_first_nested_write_syncs_every_new_entry_in_order() {
        let tmp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(tmp.path()).unwrap();
        let root = base.join("new/root");
        let backend = LocalBackend::open(root.to_str().unwrap(), None, None).unwrap();
        // The root and its missing ancestor, each synced into its parent as it is made.
        assert_eq!(
            steps(&base),
            [
                "mkdir new",
                "sync-dir <root>",
                "mkdir new/root",
                "sync-dir new"
            ]
        );
        backend.put("a/b/f.md", b"x", &Put::default()).unwrap();
        assert_eq!(
            steps(&root),
            [
                "mkdir a",
                "sync-dir <root>",
                "mkdir a/b",
                "sync-dir a",
                "sync-file",
                "rename a/b/f.md",
                "sync-dir a/b"
            ]
        );
    }

    /// A directory that already exists may have been made a moment ago by a writer that has
    /// not synced it yet: a later write syncs every entry on its path again before it reports.
    #[test]
    fn a_write_into_existing_directories_still_syncs_their_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(tmp.path()).unwrap();
        let root = base.join("root");
        fs::create_dir_all(root.join("a/b")).unwrap();
        let backend = LocalBackend::open(root.to_str().unwrap(), None, None).unwrap();
        // The root exists: its entry is synced all the same (its creator may not have).
        assert_eq!(steps(&base), ["sync-dir <root>"]);
        backend.put("a/b/f.md", b"x", &Put::default()).unwrap();
        let expected = [
            "sync-dir <root>",
            "sync-dir a",
            "sync-file",
            "rename a/b/f.md",
            "sync-dir a/b",
        ];
        assert_eq!(steps(&root), expected);
        // An overwrite: the same order.
        let again = Put {
            if_none_match: String::new(),
            ..Put::default()
        };
        backend.put("a/b/f.md", b"y", &again).unwrap();
        assert_eq!(steps(&root), expected);
        // A refused precondition writes and renames nothing.
        assert!(!backend.put("a/b/f.md", b"z", &Put::default()).unwrap().ok);
        assert_eq!(steps(&root), ["sync-dir <root>", "sync-dir a"]);
        // A file in the root, and a new collection.
        backend.put("top.md", b"x", &Put::default()).unwrap();
        assert_eq!(
            steps(&root),
            ["sync-file", "rename top.md", "sync-dir <root>"]
        );
        backend.create_directory("a/c").unwrap();
        assert_eq!(steps(&root), ["mkdir a/c", "sync-dir a"]);
    }

    #[test]
    fn temp_names_use_mkstemp_alphabet() {
        let state = RandomState::new();
        let n = temp_name(&state, 0);
        assert_eq!(n.len(), 8);
        assert!(n.bytes().all(|b| TEMP_CHARS.contains(&b)));
    }
}
