//! Port of noevia deploy/tools/seed-search-trusted.sh (verbatim copy in tests/oracle/, noevia ad9329a6): seed the
//! model manager's trusted publisher sets (`<config-dir>/search-trusted.json`, #1318 step 1c) from the verified
//! previous image that still has the Python services source (#2073). The image runs read-only, without network,
//! capabilities or privilege gain, in 256 MiB; its output is checked before anything is written, then moved into
//! place. Not wired: nothing calls it.
//!
//! Behaviour is the script's where `tests/differential.rs` can see it (bash + jq through the script beside this
//! binary, the same PATH stub for docker): options, refusals and their order, the docker call, every stdout/stderr
//! line the script writes, exit statuses, the target's bytes and mode, and no temporary file left behind. `mv -f`
//! onto a target that is a directory moves the file INTO it and reports success (noevia#2928; kept for parity).
//!
//! Named differences:
//! - jq is not needed, so "jq is required" cannot happen; the output check is `js_json::parse` + the same shape
//!   rules as the script's `jq -se` filter (one value; an object whose keys are exactly `labs` and `quantisers`,
//!   a later duplicate key replacing the earlier one; each a non-empty array of non-empty strings). It is stricter
//!   than jq on purpose for: bytes that are not UTF-8, lone surrogate escapes, numbers out of the f64 range and
//!   nesting deeper than 128 (jq replaces or accepts them; here the output is refused, nothing is written);
//! - stderr texts that other programs write (mktemp, chmod, mv, bash's command-not-found) are this program's own;
//! - the temporary file name is `.search-trusted.XXXXXX` from /dev/urandom (same pattern and mode 0600).

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use js_json::JValue;

pub const USAGE: &[u8] = b"usage: seed-search-trusted.sh <image> <config-dir> [--force]\n";
const ME: &[u8] = b"seed-search-trusted.sh: ";
/// The Python run inside the previous image: both sets non-empty text, and the printed JSON parses back to the
/// same value.
pub const CODE: &str = "import json, sys
sys.path.insert(0, \"/srv\")
from app import discover
q, l = discover.TRUSTED_QUANTISERS, discover.TRUSTED_LABS
assert q and l, \"empty trusted set\"
assert all(isinstance(x, str) and x for x in q | l), \"non-text entry\"
value = {\"quantisers\": sorted(q), \"labs\": sorted(l)}
text = json.dumps(value, indent=1)
assert json.loads(text) == value
print(text)";

/// `^[A-Za-z0-9][A-Za-z0-9_.:/@-]*$` over the whole reference.
pub fn is_image_ref(s: &[u8]) -> bool {
    match s.split_first() {
        Some((first, rest)) => {
            first.is_ascii_alphanumeric()
                && rest
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.:/@-".contains(b))
        }
        None => false,
    }
}

/// The `docker run` arguments.
pub fn docker_args(image: &[u8]) -> Vec<Vec<u8>> {
    let mut a: Vec<Vec<u8>> = [
        "run",
        "--rm",
        "--pull",
        "never",
        "--network",
        "none",
        "--read-only",
        "--cap-drop",
        "ALL",
        "--security-opt",
        "no-new-privileges",
        "--memory",
        "256m",
        "--entrypoint",
        "python",
    ]
    .iter()
    .map(|w| w.as_bytes().to_vec())
    .collect();
    a.push(image.to_vec());
    a.extend([b"-I".to_vec(), b"-c".to_vec(), CODE.as_bytes().to_vec()]);
    a
}

/// The script's `jq -se` filter: exactly one JSON value, an object whose keys are exactly `labs` and
/// `quantisers`, each a non-empty array of non-empty strings.
pub fn lists_ok(output: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(output) else {
        return false;
    };
    let Ok(JValue::Obj(items)) = js_json::parse(text) else {
        return false;
    };
    let mut keys: Vec<&str> = items.iter().map(|(k, _)| k.as_str()).collect();
    keys.sort_unstable();
    keys == ["labs", "quantisers"]
        && items.iter().all(|(_, v)| match v {
            JValue::Arr(xs) => {
                !xs.is_empty()
                    && xs
                        .iter()
                        .all(|x| matches!(x, JValue::Str(s) if !s.is_empty()))
            }
            _ => false,
        })
}

/// Runs docker with stdout into `out`; the shell's `$?` (127 when docker cannot be started).
pub trait Docker {
    fn run(&mut self, args: &[Vec<u8>], out: File) -> i32;
}

/// Docker from PATH, stderr passed through.
pub struct CliDocker;

impl Docker for CliDocker {
    fn run(&mut self, args: &[Vec<u8>], out: File) -> i32 {
        let status = Command::new("docker")
            .args(args.iter().map(|a| OsString::from_vec(a.clone())))
            .stdin(Stdio::inherit())
            .stdout(out)
            .stderr(Stdio::inherit())
            .status();
        match status {
            Ok(s) => s.code().unwrap_or_else(|| 128 + s.signal().unwrap_or(0)),
            Err(e) => {
                let _ = writeln!(std::io::stderr(), "seed-search-trusted.sh: docker: {e}");
                127
            }
        }
    }
}

fn os(b: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(b))
}

/// `mktemp "$dir/.search-trusted.XXXXXX"`: a new file, mode 0600.
fn mktemp(dir: &[u8]) -> Option<(PathBuf, File)> {
    const ALNUM: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    for _ in 0..100 {
        let mut raw = [0u8; 6];
        std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut raw))
            .ok()?;
        let mut path = [dir, b"/.search-trusted."].concat();
        path.extend(raw.iter().map(|b| {
            ALNUM
                .get(usize::from(*b) % ALNUM.len())
                .copied()
                .unwrap_or(b'X')
        }));
        let path = PathBuf::from(OsString::from_vec(path));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(f) => return Some((path, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}

/// `mv -f TMP TARGET`: into TARGET when it is a directory (following a symlink), else over it.
fn mv(tmp: &Path, target: &Path) -> std::io::Result<()> {
    if target.is_dir() {
        let leaf = tmp.file_name().unwrap_or_default();
        return std::fs::rename(tmp, target.join(leaf));
    }
    std::fs::rename(tmp, target)
}

/// What the run wrote: the exit status and both streams.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Run {
    pub status: u8,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

fn line(parts: &[&[u8]]) -> Vec<u8> {
    let mut v = ME.to_vec();
    for p in parts {
        v.extend_from_slice(p);
    }
    v.push(b'\n');
    v
}

/// The script run as a program.
pub fn program(args: &[Vec<u8>], docker: &mut dyn Docker) -> Run {
    let usage = || Run {
        status: 2,
        stderr: USAGE.to_vec(),
        ..Run::default()
    };
    let (image, dir, force) = match args {
        [i, d] => (i, d, &[][..]),
        [i, d, f] => (i, d, f.as_slice()),
        _ => return usage(),
    };
    if !force.is_empty() && force != b"--force" {
        return usage();
    }
    if !is_image_ref(image) {
        return Run {
            status: 2,
            stderr: line(&[b"bad image reference"]),
            ..Run::default()
        };
    }
    if !os(dir).is_dir() {
        return Run {
            status: 2,
            stderr: line(&[dir, b" is not a directory"]),
            ..Run::default()
        };
    }
    let target = [dir.as_slice(), b"/search-trusted.json"].concat();
    if os(&target).exists() && force != b"--force" {
        return Run {
            status: 0,
            stdout: line(&[&target, b" exists; left unchanged (use --force to replace)"]),
            ..Run::default()
        };
    }
    let fail = |msg: Vec<u8>| Run {
        status: 1,
        stderr: msg,
        ..Run::default()
    };
    let Some((tmp, file)) = mktemp(dir) else {
        return fail(line(&[b"cannot create a temporary file in ", dir]));
    };
    let result = (|| {
        if docker.run(&docker_args(image), file) != 0 {
            return Err(line(&[
                b"reading the lists from ",
                image,
                b" failed; nothing written",
            ]));
        }
        let ok = std::fs::read(&tmp).map(|b| lists_ok(&b)).unwrap_or(false);
        if !ok {
            return Err(line(&[
                b"unexpected output from ",
                image,
                b"; nothing written",
            ]));
        }
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644))
            .and_then(|()| mv(&tmp, os(&target)))
            .map_err(|_| line(&[b"could not write ", &target, b"; nothing written"]))
    })();
    match result {
        Ok(()) => Run {
            status: 0,
            stdout: line(&[
                b"wrote ",
                &target,
                b"; restart the model manager to load it",
            ]),
            ..Run::default()
        },
        Err(msg) => {
            let _ = std::fs::remove_file(&tmp);
            fail(msg)
        }
    }
}
