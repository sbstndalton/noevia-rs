//! CPython 3.12's `posixpath.realpath(path, strict=False)` and `pathlib.Path.resolve()`, on
//! bytes. The local backend decides "inside the corpus root" on these results, so they follow
//! Python step for step: missing components are kept literally, `..` is applied after the
//! symlinks before it are followed, a symlink loop stops the walk with the rest appended, and
//! `resolve()` turns a final ELOOP into `RuntimeError("Symlink loop from '…'")`.

use crate::py::str_repr;
use crate::Error;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

fn os(p: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(p))
}

/// `posixpath.join(a, b)`.
pub(crate) fn join(a: &[u8], b: &[u8]) -> Vec<u8> {
    if b.first() == Some(&b'/') {
        return b.to_vec();
    }
    let mut out = a.to_vec();
    if !(out.is_empty() || out.ends_with(b"/")) {
        out.push(b'/');
    }
    out.extend_from_slice(b);
    out
}

/// `posixpath.split(p)`.
pub(crate) fn split(p: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let i = p.iter().rposition(|&b| b == b'/').map_or(0, |i| i + 1);
    let (head, tail) = p.split_at(i);
    let mut head = head.to_vec();
    if !head.is_empty() && head.iter().any(|&b| b != b'/') {
        while head.last() == Some(&b'/') {
            head.pop();
        }
    }
    (head, tail.to_vec())
}

/// `posixpath.normpath(p)`.
pub(crate) fn normpath(p: &[u8]) -> Vec<u8> {
    if p.is_empty() {
        return b".".to_vec();
    }
    let initial = if p.starts_with(b"//") && !p.starts_with(b"///") {
        2
    } else {
        usize::from(p.starts_with(b"/"))
    };
    let mut comps: Vec<&[u8]> = Vec::new();
    for comp in p.split(|&b| b == b'/') {
        if comp.is_empty() || comp == b"." {
            continue;
        }
        if comp != b".."
            || (initial == 0 && comps.is_empty())
            || comps.last() == Some(&b"..".as_slice())
        {
            comps.push(comp);
        } else if !comps.is_empty() {
            comps.pop();
        }
    }
    let mut out = vec![b'/'; initial];
    out.extend_from_slice(&comps.join(&b'/'));
    if out.is_empty() {
        out.push(b'.');
    }
    out
}

fn lstat_is_link(p: &[u8]) -> Result<bool, Error> {
    if p.contains(&0) {
        // os.lstat raises ValueError for an embedded NUL ("lstat: embedded null character in
        // path" in the recorded CPython 3.12); realpath does not catch it.
        return Err(Error::Value(
            "lstat: embedded null character in path".into(),
        ));
    }
    Ok(std::fs::symlink_metadata(os(p)).is_ok_and(|m| m.file_type().is_symlink()))
}

fn join_real(
    mut path: Vec<u8>,
    rest: &[u8],
    seen: &mut HashMap<Vec<u8>, Option<Vec<u8>>>,
) -> Result<(Vec<u8>, bool), Error> {
    let mut rest = rest.to_vec();
    if rest.first() == Some(&b'/') {
        rest.remove(0);
        path = b"/".to_vec();
    }
    while !rest.is_empty() {
        let (name, tail) = match rest.iter().position(|&b| b == b'/') {
            Some(i) => {
                let (head, tail) = rest.split_at(i);
                (head.to_vec(), tail.get(1..).unwrap_or_default().to_vec())
            }
            None => (rest.clone(), Vec::new()),
        };
        rest = tail;
        if name.is_empty() || name == b"." {
            continue;
        }
        if name == b".." {
            if path.is_empty() {
                path = b"..".to_vec();
            } else {
                let (head, last) = split(&path);
                path = if last == b".." {
                    join(&join(&head, b".."), b"..")
                } else {
                    head
                };
            }
            continue;
        }
        let newpath = join(&path, &name);
        if !lstat_is_link(&newpath)? {
            path = newpath;
            continue;
        }
        if let Some(known) = seen.get(&newpath) {
            match known {
                Some(resolved) => {
                    path = resolved.clone();
                    continue;
                }
                None => return Ok((join(&newpath, &rest), false)),
            }
        }
        seen.insert(newpath.clone(), None);
        let target = std::fs::read_link(os(&newpath)).map_err(|e| Error::io(&e, &newpath))?;
        let (resolved, ok) = join_real(path, target.as_os_str().as_bytes(), seen)?;
        if !ok {
            return Ok((join(&resolved, &rest), false));
        }
        seen.insert(newpath, Some(resolved.clone()));
        path = resolved;
    }
    Ok((path, true))
}

/// `os.path.realpath(p)` (non-strict).
pub fn realpath(p: &[u8]) -> Result<Vec<u8>, Error> {
    let (path, _) = join_real(Vec::new(), p, &mut HashMap::new())?;
    // abspath: a relative result is taken from the working directory.
    let path = if path.first() == Some(&b'/') {
        path
    } else {
        let cwd = std::env::current_dir().map_err(|e| Error::io(&e, b"."))?;
        join(cwd.as_os_str().as_bytes(), &path)
    };
    Ok(normpath(&path))
}

/// `pathlib.Path(p).resolve()` (non-strict): realpath, then a stat that only reports a loop.
pub fn resolve(p: &[u8]) -> Result<Vec<u8>, Error> {
    let s = realpath(p)?;
    if let Err(e) = std::fs::metadata(os(&s)) {
        if e.raw_os_error() == Some(40) {
            return Err(Error::Runtime(format!(
                "Symlink loop from {}",
                str_repr(&String::from_utf8_lossy(&s))
            )));
        }
    }
    Ok(s)
}

/// `candidate == root or root in candidate.parents` for two resolved paths.
pub(crate) fn within(root: &[u8], candidate: &[u8]) -> bool {
    if candidate == root {
        return true;
    }
    if root == b"/" {
        return candidate.first() == Some(&b'/');
    }
    candidate.starts_with(root) && candidate.get(root.len()) == Some(&b'/')
}

/// `str(pathlib.PurePosixPath(p))` for the paths the backends build: repeated and trailing
/// slashes and `.` components dropped (two leading slashes kept), `..` kept.
pub(crate) fn pure(p: &[u8]) -> Vec<u8> {
    if p.is_empty() {
        return b".".to_vec();
    }
    let initial = if p.starts_with(b"//") && !p.starts_with(b"///") {
        2
    } else {
        usize::from(p.starts_with(b"/"))
    };
    let comps: Vec<&[u8]> = p
        .split(|&b| b == b'/')
        .filter(|c| !c.is_empty() && *c != b".")
        .collect();
    let mut out = vec![b'/'; initial];
    out.extend_from_slice(&comps.join(&b'/'));
    if out.is_empty() {
        out.push(b'.');
    }
    out
}

/// `Path.parent` of a pure path.
pub(crate) fn parent(p: &[u8]) -> Vec<u8> {
    let p = pure(p);
    match p.iter().rposition(|&b| b == b'/') {
        Some(0) => b"/".to_vec(),
        Some(1) if p.starts_with(b"//") => b"//".to_vec(),
        Some(i) => p.get(..i).unwrap_or_default().to_vec(),
        None => b".".to_vec(),
    }
}

/// `Path.name` of a pure path.
pub(crate) fn name(p: &[u8]) -> Vec<u8> {
    let p = pure(p);
    match p.iter().rposition(|&b| b == b'/') {
        Some(i) => p.get(i + 1..).unwrap_or_default().to_vec(),
        None if p == b"." => Vec::new(),
        None => p,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn posixpath_helpers() {
        assert_eq!(join(b"/a", b"b"), b"/a/b");
        assert_eq!(join(b"/a/", b"b"), b"/a/b");
        assert_eq!(join(b"/a", b""), b"/a/");
        assert_eq!(join(b"/a", b"/b"), b"/b");
        assert_eq!(split(b"/a/b"), (b"/a".to_vec(), b"b".to_vec()));
        assert_eq!(split(b"/"), (b"/".to_vec(), b"".to_vec()));
        assert_eq!(split(b"a"), (b"".to_vec(), b"a".to_vec()));
        assert_eq!(normpath(b"/a//b/../c/./"), b"/a/c");
        assert_eq!(normpath(b"//a"), b"//a");
        assert_eq!(normpath(b"///a/.."), b"/");
        assert_eq!(normpath(b"../a"), b"../a");
        assert_eq!(pure(b"/a//b/./c/"), b"/a/b/c");
        assert_eq!(pure(b"a/../b"), b"a/../b");
        assert_eq!(parent(b"/a/b"), b"/a");
        assert_eq!(parent(b"/a"), b"/");
        assert_eq!(parent(b"/"), b"/");
        assert_eq!(name(b"/a/b.md"), b"b.md");
        assert_eq!(name(b"/"), b"");
        assert!(within(b"/r", b"/r/x"));
        assert!(!within(b"/r", b"/rx"));
        assert!(within(b"/", b"/x"));
    }

    #[test]
    fn resolve_keeps_missing_components_and_applies_dotdot_lexically() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let b = base.as_os_str().as_bytes();
        assert_eq!(resolve(&join(b, b"none/../x")).unwrap(), join(b, b"x"));
        std::fs::create_dir(base.join("real")).unwrap();
        std::os::unix::fs::symlink(base.join("real"), base.join("link")).unwrap();
        assert_eq!(
            resolve(&join(b, b"link/sub")).unwrap(),
            join(b, b"real/sub")
        );
        std::os::unix::fs::symlink(base.join("loop"), base.join("loop")).unwrap();
        let err = resolve(&join(b, b"loop")).unwrap_err();
        assert!(
            matches!(err, Error::Runtime(ref m) if m.starts_with("Symlink loop from '")),
            "{err:?}"
        );
        assert_eq!(
            resolve(&join(b, b"a\0b")).unwrap_err(),
            Error::Value("lstat: embedded null character in path".into())
        );
    }
}
