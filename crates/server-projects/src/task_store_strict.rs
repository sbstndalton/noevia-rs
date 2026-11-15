//! jobs.cjs `list({ kind, strict: true, cap })` (#1391, noevia-core#99): the job enumeration a
//! release idle gate can trust, over one [`Store`]'s `jobs/` directory. Only an absent jobs
//! directory is "no jobs"; anything else that cannot be read exactly is refused, never read as
//! empty:
//!
//! - the jobs path is not a plain directory (a symbolic link, a file), or cannot be read;
//! - it holds more than `cap` entries (every entry counts, not only journals);
//! - an entry named `*.jsonl` is not a regular file, or its name is not a job id;
//! - a journal is unreadable ([`Store::get`]'s 409), or exists and yields no event (0 bytes, one
//!   torn line).
//!
//! The same order as jobs.cjs: the whole directory is checked before any journal is read, and the
//! journals are read in the order Node's `readdirSync` lists them (byte order). A journal removed
//! between the directory read and its own read is skipped, as in Node.
//!
//! What a journal reads as is [`Store::get`]'s, so the reader's own stricter rules apply here
//! (task_store.rs differences 5 and 6: a journal over the size cap, or with a row that is not an
//! object, is unreadable): a strict list refuses where jobs.cjs might have counted such a journal.
//! The direction is always "refuse", never "fewer jobs".

use crate::task_journals::{valid_id, Job};
use crate::task_store::{Refusal, Store};
use std::fs;
use std::io;

/// jobs.cjs `list`'s default `cap` (entries in one jobs directory).
pub const DEFAULT_CAP: usize = 4096;

/// Why a strict list is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StrictFault {
    /// jobs.cjs's `JOBS_UNKNOWN` (status 503): the job state cannot be known. The text after
    /// "Job state unknown: ".
    Unknown(String),
    /// Any other error a journal read threw (jobs.cjs `getSafe` rethrows what is not a 409).
    Failed(Refusal),
}

impl StrictFault {
    /// jobs.cjs's `e.code === 'JOBS_UNKNOWN'`.
    pub fn is_unknown(&self) -> bool {
        matches!(self, StrictFault::Unknown(_))
    }

    /// The error's message as jobs.cjs words it.
    pub fn message(&self) -> String {
        match self {
            StrictFault::Unknown(why) => format!("Job state unknown: {why}"),
            StrictFault::Failed(refusal) => refusal.message.clone(),
        }
    }

    /// The HTTP status a route answers with (503 for unknown state).
    pub fn http_status(&self) -> u16 {
        match self {
            StrictFault::Unknown(_) => 503,
            StrictFault::Failed(refusal) => refusal.http_status(),
        }
    }
}

fn unknown(why: impl Into<String>) -> StrictFault {
    StrictFault::Unknown(why.into())
}

/// Node's `e.code` for the errors a directory read can meet; `error` for the rest (jobs.cjs's
/// `e.code || 'error'`). Only ever part of a message, which no caller prints.
pub fn errno_code(error: &io::Error) -> &'static str {
    match error.raw_os_error() {
        Some(libc::EACCES) => "EACCES",
        Some(libc::EPERM) => "EPERM",
        Some(libc::ENOTDIR) => "ENOTDIR",
        Some(libc::ELOOP) => "ELOOP",
        Some(libc::ENAMETOOLONG) => "ENAMETOOLONG",
        Some(libc::EIO) => "EIO",
        Some(libc::EMFILE) => "EMFILE",
        Some(libc::ENFILE) => "ENFILE",
        Some(libc::ENOMEM) => "ENOMEM",
        Some(libc::EINVAL) => "EINVAL",
        Some(libc::ENOENT) => "ENOENT",
        _ => "error",
    }
}

/// One directory entry: its name as Node decodes it (UTF-8, invalid bytes as U+FFFD), the raw
/// bytes it sorts by, and whether it is a regular file (the entry itself, never a link's target).
struct Entry {
    name: String,
    bytes: Vec<u8>,
    file: bool,
}

/// `fs.readdirSync(dir, { withFileTypes: true })`, in libuv's order (strcmp of the names).
fn read_entries(dir: &std::path::Path) -> io::Result<Vec<Entry>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let raw = entry.file_name();
        let file = entry.file_type()?.is_file();
        out.push(Entry {
            name: raw.to_string_lossy().into_owned(),
            bytes: raw.as_encoded_bytes().to_vec(),
            file,
        });
    }
    out.sort_by(|a, b| a.bytes.cmp(&b.bytes));
    Ok(out)
}

/// jobs.cjs `strictIds(cap)`: the job ids in the store's directory, or why they cannot be known.
pub fn strict_ids(store: &Store, cap: usize) -> Result<Vec<String>, StrictFault> {
    let root = store.jobs_root();
    let meta = match fs::symlink_metadata(root) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(unknown(format!("jobs directory ({})", errno_code(&e)))),
    };
    if !meta.file_type().is_dir() {
        return Err(unknown("the jobs path is not a plain directory"));
    }
    let entries =
        read_entries(root).map_err(|e| unknown(format!("jobs directory ({})", errno_code(&e))))?;
    if entries.len() > cap {
        return Err(unknown(format!("more than {cap} entries")));
    }
    let mut out = Vec::new();
    for entry in entries {
        let Some(id) = entry.name.strip_suffix(".jsonl") else {
            continue;
        };
        if !entry.file {
            return Err(unknown("a job journal that is not a regular file"));
        }
        if !valid_id(id) {
            return Err(unknown("a job journal whose name is not a job id"));
        }
        out.push(id.to_string());
    }
    Ok(out)
}

/// jobs.cjs `list({ kind, strict: true, cap })`: every job of `kind` (`None`: every kind), newest
/// first, or why the store's job state cannot be known. A journal yielding no event that still
/// exists is unknown state; one gone since the directory read is skipped.
///
/// Order: by numeric `createdAt`, newest first (a missing or non-number `createdAt` counts as 0),
/// ties in id order. jobs.cjs's comparator coerces a string `createdAt`; neither store writes one.
pub fn list_strict(
    store: &Store,
    kind: Option<&str>,
    cap: usize,
) -> Result<Vec<Job>, StrictFault> {
    let mut out = Vec::new();
    for id in strict_ids(store, cap)? {
        match store.get(&id) {
            Err(refusal) if refusal.status == Some(409) => {
                return Err(unknown("an unreadable job journal"));
            }
            Err(refusal) => return Err(StrictFault::Failed(refusal)),
            Ok(None) => {
                let path = store.jobs_root().join(format!("{id}.jsonl"));
                match fs::metadata(&path) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    _ => return Err(unknown("a job journal with no readable events")),
                }
            }
            Ok(Some(job)) => {
                if kind.is_none_or(|want| job.kind.as_str() == Some(want)) {
                    out.push(job);
                }
            }
        }
    }
    let created = |j: &Job| j.created_at.as_num().unwrap_or(0.0);
    out.sort_by(|a, b| created(b).total_cmp(&created(a)));
    Ok(out)
}

/// jobs.cjs's `TERMINAL`: a job with one of these statuses has ended.
pub fn ended(job: &Job) -> bool {
    matches!(
        job.status.as_str(),
        Some("completed" | "failed" | "cancelled" | "interrupted")
    )
}
