//! Node's `atomicJson` (core server/workspace.cjs) and the inline write-then-rename copies in
//! account-preferences.cjs, chat-lists.cjs and evidence.cjs:
//!
//! ```js
//! fs.mkdirSync(path.dirname(file), { recursive: true, mode: 0o700 });
//! const tmp = `${file}.${process.pid}.tmp`;
//! fs.writeFileSync(tmp, JSON.stringify(value, null, 2), { mode: 0o600 });
//! fs.renameSync(tmp, file);
//! ```
//!
//! Same directory mode, temp name, file mode (on create), truncation and rename, and the same
//! bytes as `JSON.stringify` ([`Format::Pretty`] = `(value, null, 2)`, [`Format::Compact`] =
//! `(value)`). Differences, all stricter: the temp file is fsynced before the rename, writers of
//! one file in this process are serialised (Node is single-threaded, threads here would share the
//! temp name) with a bounded wait ([`JsonError::Busy`]; writes of other files never wait), and
//! numbers `JSON.stringify` would print in exponent form (|x| < 1e-6 or >= 1e21) are refused
//! rather than formatted. Object keys are written in the `serde_json::Map` order.

use serde_json::Value;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// `JSON.stringify(value, null, 2)` (atomicJson).
    Pretty,
    /// `JSON.stringify(value)` (account-preferences.cjs, chat-lists.cjs).
    Compact,
}

#[derive(Debug)]
pub enum JsonError {
    /// The file is not in [`crate::OWNED_JSON_FILES`] or is not a plain file name.
    NotOwned(String),
    /// A number `JSON.stringify` would write in exponent form.
    Unsupported,
    /// A checked write's check, asked holding the writer lock, said no: nothing written.
    Refused,
    /// Another write of the same file held it for the whole bounded wait, or too many were already
    /// waiting for it: nothing written, the caller may retry.
    Busy,
    Io(std::io::Error),
}

impl std::fmt::Display for JsonError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            JsonError::NotOwned(n) => write!(f, "Rust does not own {n}"),
            JsonError::Unsupported => write!(f, "number out of the supported range"),
            JsonError::Refused => write!(f, "write refused"),
            JsonError::Busy => write!(f, "file busy"),
            JsonError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for JsonError {}

impl From<std::io::Error> for JsonError {
    fn from(e: std::io::Error) -> Self {
        JsonError::Io(e)
    }
}

/// How long a write waits for another write of the same file (noevia-rs#566 review: a checked
/// write holds its file over core's fence round trip, up to 6 s; nobody queues behind it unbounded).
pub const WRITE_WAIT: Duration = Duration::from_millis(1500);
/// At most this many writes wait for one file; one more is [`JsonError::Busy`] at once.
pub const MAX_WRITES_WAITING: usize = 4;

/// The writer lock, per destination file: writes of different files (other accounts', other pages)
/// never wait for each other.
static WRITES: crate::keyed::KeyedLocks =
    crate::keyed::KeyedLocks::new(WRITE_WAIT, MAX_WRITES_WAITING);

#[cfg(feature = "test-hooks")]
static QUEUE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Holds every owned write before it takes its file's lock (a test hook: the write queues while the
/// guard lives, then asks its check once it holds its file).
#[cfg(feature = "test-hooks")]
pub fn hold_writes() -> std::sync::MutexGuard<'static, ()> {
    QUEUE.lock().unwrap_or_else(|p| p.into_inner())
}

/// Holds `file`'s writer lock (a test hook: another write of it waits, then is [`JsonError::Busy`]).
#[cfg(feature = "test-hooks")]
pub fn hold_file(file: &Path) -> Result<crate::keyed::KeyGuard<'static>, JsonError> {
    WRITES.lock(file).map_err(|_| JsonError::Busy)
}

fn lock_file(file: &Path) -> Result<crate::keyed::KeyGuard<'static>, JsonError> {
    #[cfg(feature = "test-hooks")]
    drop(QUEUE.lock().unwrap_or_else(|p| p.into_inner()));
    WRITES.lock(file).map_err(|_| JsonError::Busy)
}

/// `JSON.stringify` of `value`, see the module docs.
pub fn stringify(value: &Value, format: Format) -> Result<String, JsonError> {
    let mut out = String::new();
    emit(&mut out, value, format, 0)?;
    Ok(out)
}

fn number(out: &mut String, n: &serde_json::Number) -> Result<(), JsonError> {
    if let Some(i) = n.as_i64() {
        let _ = write!(out, "{i}");
        return Ok(());
    }
    if let Some(u) = n.as_u64() {
        let _ = write!(out, "{u}");
        return Ok(());
    }
    let f = n.as_f64().ok_or(JsonError::Unsupported)?;
    if !f.is_finite() {
        // JSON.stringify writes null; serde_json cannot hold these anyway.
        out.push_str("null");
        return Ok(());
    }
    if f == 0.0 {
        out.push('0'); // -0 too, as JS
        return Ok(());
    }
    let a = f.abs();
    if !(1e-6..1e21).contains(&a) {
        return Err(JsonError::Unsupported);
    }
    // Rust's Display is the shortest round-trip decimal, which is what JS prints in this range.
    let _ = write!(out, "{f}");
    Ok(())
}

fn indent(out: &mut String, depth: usize) {
    out.push('\n');
    for _ in 0..depth {
        out.push_str("  ");
    }
}

fn emit(out: &mut String, value: &Value, format: Format, depth: usize) -> Result<(), JsonError> {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => number(out, n)?,
        Value::String(s) => out.push_str(&quote(s)),
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return Ok(());
            }
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                if format == Format::Pretty {
                    indent(out, depth + 1);
                }
                emit(out, item, format, depth + 1)?;
            }
            if format == Format::Pretty {
                indent(out, depth);
            }
            out.push(']');
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return Ok(());
            }
            out.push('{');
            for (i, (k, v)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                if format == Format::Pretty {
                    indent(out, depth + 1);
                }
                out.push_str(&quote(k));
                out.push(':');
                if format == Format::Pretty {
                    out.push(' ');
                }
                emit(out, v, format, depth + 1)?;
            }
            if format == Format::Pretty {
                indent(out, depth);
            }
            out.push('}');
        }
    }
    Ok(())
}

/// JSON.stringify's string quoting: `"` `\` and the C0 controls (`\b \t \n \f \r`, else
/// `\u00xx` lowercase); everything else, including U+2028/9 and DEL, as is.
fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The write itself; callers outside this crate go through [`write_owned`].
pub(crate) fn write_atomic(file: &Path, value: &Value, format: Format) -> Result<(), JsonError> {
    let text = stringify(value, format)?;
    write_text_atomic(file, &text, Parent::Create, || true)
}

/// Whether a write may create the directory it writes into.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Parent {
    /// `fs.mkdirSync(dir, { recursive: true, mode: 0o700 })` first, as Node's writers do.
    Create,
    /// The directory must exist already: a missing one fails the write (NotFound) and is never
    /// made, so a write racing an account's removal cannot bring the removed directory back.
    MustExist,
}

/// The write, after `check` (asked holding `file`'s writer lock, so nothing it allowed is overtaken
/// while queued there) said yes; no is [`JsonError::Refused`] with nothing written. Only this file
/// is held over the check: a slow check delays other writes of it (bounded, [`JsonError::Busy`]),
/// never writes of other files.
fn write_text_atomic(
    file: &Path,
    text: &str,
    parent: Parent,
    check: impl FnOnce() -> bool,
) -> Result<(), JsonError> {
    let _guard = lock_file(file)?;
    if !check() {
        return Err(JsonError::Refused);
    }
    if let Some(dir) = file
        .parent()
        .filter(|d| !d.as_os_str().is_empty() && parent == Parent::Create)
    {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(dir)?;
    }
    let mut tmp = file.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = std::path::PathBuf::from(tmp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let result = (|| -> std::io::Result<()> {
        let mut f = options.open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, file)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    } else {
        sync_parent(file);
    }
    Ok(result?)
}

#[cfg(test)]
thread_local! {
    /// The directories [`sync_parent`] synced on this thread (tests only).
    static SYNCED: std::cell::RefCell<Vec<std::path::PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Best effort (#2999): the rename is made durable by fsyncing the folder that holds `file`, so a
/// write reported as done survives a crash. Some filesystems refuse a directory fsync (EINVAL,
/// ENOTSUP on some network mounts); the write has already landed, so a failure is logged and never
/// fails the save (the transcript writer does the same).
pub(crate) fn sync_parent(file: &Path) {
    let Some(parent) = file.parent() else { return };
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    #[cfg(test)]
    SYNCED.with(|s| s.borrow_mut().push(parent.to_path_buf()));
    if let Err(e) = std::fs::File::open(parent).and_then(|d| d.sync_all()) {
        #[allow(clippy::print_stderr)]
        {
            eprintln!(
                "[json-store] could not fsync {} after a write (the write itself landed): {e}",
                parent.display()
            );
        }
    }
}

/// Writes `dir/name` atomically, only when `name` is in [`crate::OWNED_JSON_FILES`] and is a
/// plain file name; the switch must be on ([`crate::RustAuth`]).
pub fn write_owned(
    dir: &Path,
    name: &str,
    value: &Value,
    format: Format,
    _switch: crate::RustAuth,
) -> Result<(), JsonError> {
    write_owned_from(crate::OWNED_JSON_FILES, dir, name, value, format)
}

/// [`write_owned`] for text the caller already serialised (with `JSON.stringify`'s key order,
/// which `serde_json::Map` does not keep).
pub fn write_owned_text(
    dir: &Path,
    name: &str,
    text: &str,
    switch: crate::RustAuth,
) -> Result<(), JsonError> {
    write_owned_text_checked(dir, name, text, switch, || true)
}

/// [`write_owned_text`] that asks `check` holding the file's writer lock, right before writing:
/// `false` is [`JsonError::Refused`], nothing written.
pub fn write_owned_text_checked(
    dir: &Path,
    name: &str,
    text: &str,
    _switch: crate::RustAuth,
    check: impl FnOnce() -> bool,
) -> Result<(), JsonError> {
    owned_name(crate::OWNED_JSON_FILES, name)?;
    write_text_atomic(&dir.join(name), text, Parent::Create, check)
}

/// Writes `dir/name` (a [`crate::SHARED_PROJECT_FILES`] name) atomically with text the caller
/// serialised (`JSON.stringify(value, null, 2)`, js-json `stringify_pretty`). Only with M4's
/// ownership token; the caller holds the file's shared lock (crates/server-projects), which this does not
/// take. `dir` (the user's directory) must exist: it is never created here, so a save racing the
/// account's removal (core workspace.cjs `remove`) fails instead of recreating it
/// (sbstndalton/noevia#1425).
pub fn write_shared_projects(
    dir: &Path,
    name: &str,
    text: &str,
    _switch: crate::RustProjects,
) -> Result<(), JsonError> {
    owned_name(crate::SHARED_PROJECT_FILES, name)?;
    write_text_atomic(&dir.join(name), text, Parent::MustExist, || true)
}

/// A role save whose bytes and fsync are prepared before entering the commit fence.
/// Only the atomic rename remains at publication. Unpublished files are removed on drop.
pub struct PreparedAutoRoles {
    temporary: std::path::PathBuf,
    destination: std::path::PathBuf,
}
impl PreparedAutoRoles {
    pub fn publish(&self) -> Result<(), JsonError> {
        std::fs::rename(&self.temporary, &self.destination)?;
        sync_parent(&self.destination);
        Ok(())
    }
}
impl Drop for PreparedAutoRoles {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.temporary);
    }
}
pub fn prepare_auto_roles(dir: &Path, text: &str) -> Result<PreparedAutoRoles, JsonError> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    let temporary = dir.join(format!(
        "auto-roles.json.{}.{}.tmp",
        std::process::id(),
        sequence
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary)?;
    let staged = PreparedAutoRoles {
        temporary,
        destination: dir.join("auto-roles.json"),
    };
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    Ok(staged)
}

/// Writes [`crate::ROOT_PROVIDER_FILE`] in `data_dir` (which must exist) atomically with text the
/// caller serialised; the caller holds the file's shared lock (crates/server-projects).
pub fn write_root_shared_providers(
    data_dir: &Path,
    text: &str,
    _switch: crate::RustProjects,
) -> Result<(), JsonError> {
    write_text_atomic(
        &data_dir.join(crate::ROOT_PROVIDER_FILE),
        text,
        Parent::MustExist,
        || true,
    )
}

/// Writes [`crate::ROOT_MODEL_PREFS_FILE`] in `data_dir` (which must exist) atomically with text
/// the caller serialised; the caller holds the file's shared lock (crates/server-projects).
pub fn write_root_shared_model_prefs(
    data_dir: &Path,
    text: &str,
    _switch: crate::RustProjects,
) -> Result<(), JsonError> {
    write_text_atomic(
        &data_dir.join(crate::ROOT_MODEL_PREFS_FILE),
        text,
        Parent::MustExist,
        || true,
    )
}

/// Writes [`crate::ROOT_DEFAULT_ROLES_FILE`] in `data_dir` (which must exist) atomically (temp file,
/// fsync, rename) with text the caller serialised (noevia-rs#991).
pub fn write_root_default_roles(data_dir: &Path, text: &str) -> Result<(), JsonError> {
    write_text_atomic(
        &data_dir.join(crate::ROOT_DEFAULT_ROLES_FILE),
        text,
        Parent::MustExist,
        || true,
    )
}

/// Removes [`crate::ROOT_DEFAULT_ROLES_FILE`] from `data_dir` under the same writer lock as
/// [`write_root_default_roles`]; a file that is not there is not an error (noevia-rs#991).
pub fn remove_root_default_roles(data_dir: &Path) -> Result<(), JsonError> {
    let file = data_dir.join(crate::ROOT_DEFAULT_ROLES_FILE);
    let _guard = lock_file(&file)?;
    match std::fs::remove_file(&file) {
        Ok(()) => {
            sync_parent(&file);
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Whether `name` is `<uuid>.md` with a lowercase hyphenated UUID: the only page file name.
fn page_file_name(name: &str) -> bool {
    let Some(id) = name.strip_suffix(".md") else {
        return false;
    };
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
        })
}

/// Writes a Space's page (`dir/<uuid>.md`, sbstndalton/noevia#2446) atomically with the same temp
/// file, fsync and rename as the JSON files. `dir` is the Space's directory; the caller holds the
/// account's specialists lock.
pub fn write_owned_page(
    dir: &Path,
    name: &str,
    text: &str,
    switch: crate::RustAuth,
) -> Result<(), JsonError> {
    write_owned_page_checked(dir, name, text, switch, || true)
}

/// [`write_owned_page`] that asks `check` holding the file's writer lock, right before writing:
/// `false` is [`JsonError::Refused`], nothing written.
pub fn write_owned_page_checked(
    dir: &Path,
    name: &str,
    text: &str,
    _switch: crate::RustAuth,
    check: impl FnOnce() -> bool,
) -> Result<(), JsonError> {
    if !page_file_name(name) {
        return Err(JsonError::NotOwned(name.chars().take(64).collect()));
    }
    write_text_atomic(&dir.join(name), text, Parent::Create, check)
}

/// `fs.rmSync(dir/<uuid>.md, { force: true })`: a missing page is not an error.
pub fn remove_owned_page(
    dir: &Path,
    name: &str,
    _switch: crate::RustAuth,
) -> Result<(), JsonError> {
    if !page_file_name(name) {
        return Err(JsonError::NotOwned(name.chars().take(64).collect()));
    }
    let file = dir.join(name);
    let _guard = lock_file(&file)?;
    match std::fs::remove_file(&file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(JsonError::Io(e)),
        _ => Ok(()),
    }
}

/// `fs.rmSync(dir/name, { force: true })` for an owned file: a missing file is not an error.
pub fn remove_owned(dir: &Path, name: &str, _switch: crate::RustAuth) -> Result<(), JsonError> {
    owned_name(crate::OWNED_JSON_FILES, name)?;
    let file = dir.join(name);
    let _guard = lock_file(&file)?;
    match std::fs::remove_file(&file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(JsonError::Io(e)),
        _ => Ok(()),
    }
}

fn owned_name(owned: &[&str], name: &str) -> Result<(), JsonError> {
    let plain =
        !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', '\0']);
    if !plain || !owned.contains(&name) {
        return Err(JsonError::NotOwned(name.chars().take(64).collect()));
    }
    Ok(())
}

fn write_owned_from(
    owned: &[&str],
    dir: &Path,
    name: &str,
    value: &Value,
    format: Format,
) -> Result<(), JsonError> {
    owned_name(owned, name)?;
    write_atomic(&dir.join(name), value, format)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn stringify_matches_js_shapes() {
        let v = json!({"a": 1, "b": [true, null, "x\u{1}\n\"\\\u{2028}\u{7f}é"], "c": {}, "d": [], "e": {"f": -0.0, "g": 0.5, "h": 1234.5}});
        assert_eq!(
            stringify(&v, Format::Compact).unwrap(),
            "{\"a\":1,\"b\":[true,null,\"x\\u0001\\n\\\"\\\\\u{2028}\u{7f}é\"],\"c\":{},\"d\":[],\"e\":{\"f\":0,\"g\":0.5,\"h\":1234.5}}"
        );
        assert_eq!(
            stringify(&json!({"a": [1, {"b": 2}], "c": {}}), Format::Pretty).unwrap(),
            "{\n  \"a\": [\n    1,\n    {\n      \"b\": 2\n    }\n  ],\n  \"c\": {}\n}"
        );
        assert!(matches!(
            stringify(&json!(1e-7), Format::Compact),
            Err(JsonError::Unsupported)
        ));
        assert!(matches!(
            stringify(&json!(1e21), Format::Compact),
            Err(JsonError::Unsupported)
        ));
        assert_eq!(
            stringify(&json!(1e20), Format::Compact).unwrap(),
            "100000000000000000000"
        );
    }

    #[test]
    fn writes_atomically_with_node_modes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("nested/deeper/prefs.json");
        write_atomic(&file, &json!({"k": "v"}), Format::Pretty).unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "{\n  \"k\": \"v\"\n}"
        );
        // Overwrite replaces whole; no temp file is left behind.
        write_atomic(&file, &json!([1]), Format::Compact).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "[1]");
        let names: Vec<_> = std::fs::read_dir(file.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, vec!["prefs.json".to_string()]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&file), 0o600);
            assert_eq!(mode(&dir.path().join("nested")), 0o700);
            assert_eq!(mode(&dir.path().join("nested/deeper")), 0o700);
        }
    }

    /// #2999: a write is made durable by fsyncing the directory that holds the renamed file.
    #[test]
    fn a_write_fsyncs_the_directory_that_holds_the_renamed_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("nested").join("a.json");
        SYNCED.with(|s| s.borrow_mut().clear());
        write_atomic(&file, &json!({"a": 1}), Format::Compact).unwrap();
        let synced = SYNCED.with(|s| s.borrow().clone());
        assert_eq!(synced, vec![dir.path().join("nested")]);
        // A write that failed made nothing durable.
        SYNCED.with(|s| s.borrow_mut().clear());
        assert!(write_atomic(&file, &json!(1e-9), Format::Compact).is_err());
        assert!(SYNCED.with(|s| s.borrow().is_empty()));
        // The staged role save syncs at publication.
        let staged = prepare_auto_roles(dir.path(), "{}").unwrap();
        staged.publish().unwrap();
        assert_eq!(
            SYNCED.with(|s| s.borrow().clone()),
            vec![dir.path().to_path_buf()]
        );
    }

    #[test]
    fn a_failed_write_keeps_the_old_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.json");
        write_atomic(&file, &json!({"old": true}), Format::Compact).unwrap();
        assert!(write_atomic(&file, &json!(1e-9), Format::Compact).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{\"old\":true}");
        // The rename target is a directory: the write fails and no temp file is left.
        let target = dir.path().join("d.json");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("x"), "x").unwrap();
        assert!(write_atomic(&target, &json!(1), Format::Compact).is_err());
        let left: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn a_shared_project_file_is_never_written_into_a_missing_directory() {
        // sbstndalton/noevia#1425: the user's directory was removed (the account was deleted)
        // while a save was in flight; the save fails and the directory stays gone.
        let root = tempfile::tempdir().unwrap();
        let user = root
            .path()
            .join("users/11111111-2222-4333-8444-555555555555");
        let projects = crate::RustProjects::owned();
        for name in crate::SHARED_PROJECT_FILES {
            assert!(matches!(
                write_shared_projects(&user, name, "[]", projects),
                Err(JsonError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound
            ));
        }
        assert!(!root.path().join("users").exists());
    }

    #[test]
    fn only_owned_plain_names_are_written() {
        let dir = tempfile::tempdir().unwrap();
        // Only the account files are owned, never the workspace's own files.
        let on = crate::RustAuth::for_tests();
        assert!(matches!(
            write_owned(
                dir.path(),
                "preferences.json",
                &json!({}),
                Format::Pretty,
                on
            ),
            Err(JsonError::NotOwned(_))
        ));
        write_owned_text(dir.path(), "account-memory.json", "{\"b\":1,\"a\":2}", on).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("account-memory.json")).unwrap(),
            "{\"b\":1,\"a\":2}"
        );
        remove_owned(dir.path(), "account-memory.json", on).unwrap();
        remove_owned(dir.path(), "account-memory.json", on).unwrap();
        assert!(!dir.path().join("account-memory.json").exists());
        assert!(remove_owned(dir.path(), "projects.json", on).is_err());
        // projects.json is M4's, with its own ownership token, and only by that name.
        let projects = crate::RustProjects::owned();
        write_shared_projects(dir.path(), "projects.json", "{}", projects).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("projects.json")).unwrap(),
            "{}"
        );
        for bad in [
            "account-memory.json",
            "../projects.json",
            "shared-providers.json",
        ] {
            assert!(
                write_shared_projects(dir.path(), bad, "{}", projects).is_err(),
                "{bad}"
            );
        }
        // providers.json is the same kind of file since sbstndalton/noevia#2190 round 6; the
        // shared rows live at the data directory's root, written by their own function.
        write_shared_projects(dir.path(), "providers.json", "{}", projects).unwrap();
        write_root_shared_providers(dir.path(), "{}", projects).unwrap();
        assert!(dir.path().join("shared-providers.json").exists());
        assert!(write_root_shared_providers(&dir.path().join("missing"), "{}", projects).is_err());
        // The per-model choices (noevia-rs#958) are files of their own, never the key files.
        write_shared_projects(dir.path(), "provider-model-prefs.json", "{}", projects).unwrap();
        write_root_shared_model_prefs(dir.path(), "{}", projects).unwrap();
        assert!(dir.path().join("shared-provider-model-prefs.json").exists());
        let owned = ["mine.json"];
        for bad in ["../mine.json", "a/mine.json", "", ".", "..", "theirs.json"] {
            assert!(
                write_owned_from(&owned, dir.path(), bad, &json!(1), Format::Compact).is_err(),
                "{bad}"
            );
        }
        write_owned_from(&owned, dir.path(), "mine.json", &json!(1), Format::Compact).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("mine.json")).unwrap(),
            "1"
        );
    }
}
