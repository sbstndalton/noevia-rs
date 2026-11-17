//! Descriptor-relative access under the corpus root.
//!
//! The local backend decides "inside the corpus root" on a resolved path (`realpath`), which is
//! a check of names at one moment. Opening that path by name afterwards would follow whatever
//! the names mean by then: a writer inside the corpus could swap a checked directory for a
//! symlink that leads outside. So every access walks from a descriptor of the root, one
//! component at a time, never following a symlink (`O_NOFOLLOW`): the resolved path has none,
//! and one that appears afterwards is refused instead of followed.

use crate::realpath::join;
use crate::trace::{note, show};
use rustix::fs::{fsync, mkdirat, open, openat, statat, AtFlags, FileType, Mode, OFlags, Stat};
use rustix::io::Errno;
use std::os::fd::{AsFd, OwnedFd};

/// Why a walk did not reach its directory.
#[derive(Debug)]
pub(crate) enum Walk {
    /// A component is a symlink (swapped in after the containment check), or the path is
    /// not under the root at all.
    Escaped,
    /// Opening a component failed; `last` when it is the directory asked for itself.
    Open { err: Errno, last: bool },
    /// Creating the directory `at` (or syncing its parent) failed.
    Create { err: Errno, at: Vec<u8> },
}

fn dir_flags() -> OFlags {
    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

/// The components of `path` below `root`; `None` when it is not under the root or names a
/// dot segment (a resolved path never does).
pub(crate) fn components<'a>(root: &[u8], path: &'a [u8]) -> Option<Vec<&'a [u8]>> {
    let rest: &[u8] = if path == root {
        &[]
    } else if root == b"/" {
        path.strip_prefix(b"/")?
    } else {
        path.strip_prefix(root)?.strip_prefix(b"/")?
    };
    let parts: Vec<&[u8]> = rest
        .split(|&b| b == b'/')
        .filter(|c| !c.is_empty())
        .collect();
    if parts.iter().any(|c| *c == b"." || *c == b"..") {
        return None;
    }
    Some(parts)
}

/// Whether `name` in `dir` is a symlink right now.
pub(crate) fn is_symlink(dir: impl AsFd, name: &[u8]) -> bool {
    lstat(dir, name).is_ok_and(|st| FileType::from_raw_mode(st.st_mode) == FileType::Symlink)
}

/// `lstat` of `name` in `dir`.
pub(crate) fn lstat(dir: impl AsFd, name: &[u8]) -> Result<Stat, Errno> {
    statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)
}

fn refused(dir: &OwnedFd, name: &[u8], err: Errno, last: bool) -> Walk {
    if is_symlink(dir, name) {
        Walk::Escaped
    } else {
        Walk::Open { err, last }
    }
}

/// A descriptor of the directory `dir` (a resolved path under `root`), reached from the root
/// without following a symlink. With `create`, missing directories are made (mode 0777 before
/// the umask, as `Path.mkdir(parents=True)` does) and the parent of EVERY component is synced
/// before the walk goes on, whether this call made the component or found it: another writer
/// (another process: there is no lock across processes) may have made it a moment ago and not
/// synced it yet, and this call cannot tell. So when a write through the returned descriptor is
/// reported, every directory entry between the root and the file is on disk.
pub(crate) fn open_dir(root: &[u8], dir: &[u8], create: bool) -> Result<OwnedFd, Walk> {
    let parts = components(root, dir).ok_or(Walk::Escaped)?;
    // The root is the operator's configured (and resolved) folder: its own name is trusted.
    let mut fd = open(
        root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|err| Walk::Open {
        err,
        last: parts.is_empty(),
    })?;
    let mut at = root.to_vec();
    let count = parts.len();
    for (index, part) in parts.into_iter().enumerate() {
        let last = index + 1 == count;
        let above = at.clone();
        at = join(&at, part);
        let next = match openat(&fd, part, dir_flags(), Mode::empty()) {
            Ok(next) => next,
            Err(Errno::NOENT) if create => {
                match mkdirat(&fd, part, Mode::RWXU | Mode::RWXG | Mode::RWXO) {
                    Ok(()) => note(|| format!("mkdir {}", show(&at))),
                    // Made by another writer in the meantime: `exist_ok`.
                    Err(Errno::EXIST) => {}
                    Err(err) => return Err(Walk::Create { err, at }),
                }
                openat(&fd, part, dir_flags(), Mode::empty())
                    .map_err(|err| refused(&fd, part, err, last))?
            }
            Err(err) => return Err(refused(&fd, part, err, last)),
        };
        if create {
            fsync(&fd).map_err(|err| Walk::Create {
                err,
                at: at.clone(),
            })?;
            note(|| format!("sync-dir {}", show(&above)));
        }
        fd = next;
    }
    Ok(fd)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::ffi::OsStrExt;

    fn bytes(p: &std::path::Path) -> Vec<u8> {
        p.as_os_str().as_bytes().to_vec()
    }

    #[test]
    fn components_are_relative_to_the_root() {
        assert_eq!(components(b"/r", b"/r").unwrap(), Vec::<&[u8]>::new());
        assert_eq!(components(b"/r", b"/r/a/b").unwrap(), [b"a", b"b"]);
        assert_eq!(components(b"/", b"/a").unwrap(), [b"a"]);
        assert!(components(b"/r", b"/rx/a").is_none());
        assert!(components(b"/r", b"/other").is_none());
        assert!(components(b"/r", b"/r/a/../b").is_none());
    }

    #[test]
    fn a_directory_swapped_for_a_symlink_is_refused_not_followed() {
        let tmp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(tmp.path()).unwrap();
        let (root, outside) = (base.join("root"), base.join("outside"));
        fs::create_dir_all(root.join("a/b")).unwrap();
        fs::create_dir_all(outside.join("b")).unwrap();
        let (root_b, dir) = (bytes(&root), bytes(&root.join("a/b")));
        assert!(open_dir(&root_b, &dir, false).is_ok());
        // The swap a concurrent writer could make after `a/b` was resolved and checked.
        fs::rename(root.join("a"), root.join("a-real")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("a")).unwrap();
        assert!(matches!(open_dir(&root_b, &dir, false), Err(Walk::Escaped)));
        assert!(matches!(open_dir(&root_b, &dir, true), Err(Walk::Escaped)));
        // The last component too.
        let link = root.join("a-real/l");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        assert!(matches!(
            open_dir(&root_b, &bytes(&link), true),
            Err(Walk::Escaped)
        ));
        assert_eq!(fs::read_dir(outside.join("b")).unwrap().count(), 0);
    }

    #[test]
    fn missing_directories_are_made_only_when_asked() {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let dir = bytes(&root.join("x/y/z"));
        assert!(matches!(
            open_dir(&bytes(&root), &dir, false),
            Err(Walk::Open {
                err: Errno::NOENT,
                last: false
            })
        ));
        open_dir(&bytes(&root), &dir, true).unwrap();
        assert!(root.join("x/y/z").is_dir());
        fs::write(root.join("x/f"), b"").unwrap();
        assert!(matches!(
            open_dir(&bytes(&root), &bytes(&root.join("x/f")), true),
            Err(Walk::Open {
                err: Errno::NOTDIR,
                last: true
            })
        ));
        assert!(matches!(
            open_dir(&bytes(&root), &bytes(&root.join("x/f/g")), true),
            Err(Walk::Open {
                err: Errno::NOTDIR,
                last: false
            })
        ));
    }
}
