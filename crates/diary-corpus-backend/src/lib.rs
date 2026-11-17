//! The Diary's corpus storage backends for tenants that are not on app-managed storage, ported
//! from noevia-services `diary/agent/`: the backend contract and factory (`storage.py`),
//! dedicated tenant volumes (`dedicated_storage.py`), the local-folder backend
//! (`local_storage.py`), and the storage import (`diary_migration.py`: `snapshot`,
//! `corpus_settings`, `LegacyWriteGuard`).
//!
//! Nothing here chooses an implementation: the Python Diary uses it only with
//! `DIARY_CORPUS_BACKEND_IMPL=rust` (through the `diary-corpus-backend json-v1` leaf), and the
//! Rust Diary process does not call it yet. Every behaviour is recorded from the Python on
//! synthetic tenants in temporary directories (tests/generate_fixtures.py).

mod beneath;
pub mod error;
pub mod factory;
pub mod guard;
pub mod http;
pub mod leaf;
pub mod local;
pub mod py;
pub mod realpath;
pub mod s3;
pub mod snapshot;
pub mod tenant;
mod trace;
pub mod volume;
pub mod webdav;

pub use error::Error;
pub use local::LocalBackend;
use serde::Serialize;
use serde_json::Value;

/// A file read: `None` when the file does not exist, else its bytes and version.
pub type FileRead = Option<(Vec<u8>, Option<String>)>;

/// One `list_dir` row, in the Python dictionary's key order.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Entry {
    pub name: String,
    pub path: String,
    pub etag: Option<String>,
    /// A float of seconds for local files, the server's text for S3, null when unknown.
    pub lastmod: Value,
    pub is_dir: bool,
}

/// The preconditions of one `put` (`if_match=None, if_none_match="*", max_retries=5`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Put {
    pub if_match: Option<String>,
    pub if_none_match: String,
    pub max_retries: u32,
}

impl Default for Put {
    fn default() -> Self {
        Self {
            if_match: None,
            if_none_match: "*".into(),
            max_retries: 5,
        }
    }
}

/// `put`'s `(ok, new_version, status)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PutOutcome {
    pub ok: bool,
    pub version: Option<String>,
    pub status: u16,
}

/// The versioned file-store contract `CorpusStore` uses (`storage.CorpusBackend`).
pub trait CorpusBackend {
    /// The bytes and version of a file, `None` when it does not exist.
    fn get(&self, path: &str) -> Result<FileRead, Error>;

    /// `get_text`: the file decoded as UTF-8 with replacement characters.
    fn get_text(&self, path: &str) -> Result<Option<(String, Option<String>)>, Error> {
        Ok(self
            .get(path)?
            .map(|(data, version)| (String::from_utf8_lossy(&data).into_owned(), version)))
    }

    /// Whether `get_bounded` exists (the import reads through it when it does).
    fn bounded(&self) -> bool {
        false
    }

    /// `get_bounded(path, limit)`: refuses a file longer than `limit` bytes.
    fn get_bounded(&self, path: &str, _limit: i64) -> Result<FileRead, Error> {
        self.get(path)
    }

    fn put(&self, path: &str, data: &[u8], put: &Put) -> Result<PutOutcome, Error>;

    /// Whether `create_directory` exists (only server-local storage has it; callers answer
    /// 405 otherwise).
    fn can_create_directory(&self) -> bool {
        false
    }

    /// Create exactly one directory: no missing ancestors, never a replacement.
    fn create_directory(&self, path: &str) -> Result<(), Error> {
        let _ = path;
        Err(Error::Runtime(
            "create_directory is not supported by this backend".into(),
        ))
    }

    fn exists(&self, path: &str) -> Result<bool, Error>;

    fn list_dir(&self, path: &str) -> Result<Vec<Entry>, Error>;

    fn close(&self);
}
