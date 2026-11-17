//! The Python exceptions the corpus backends raise, as data.

use serde_json::{json, Map, Value};
use std::io;

/// One backend failure, named after the Python exception it stands for. Callers in the Diary
/// map these classes to replies (`FileExistsError` → 405, `NotADirectoryError` → 409, …), so
/// the class and, for `OSError`, the errno are the contract; message text is Python's where
/// the Diary shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// `OSError` with an errno (Python picks the subclass from it) and the file name(s).
    Os {
        errno: i32,
        filename: Option<String>,
        filename2: Option<String>,
    },
    /// `ValueError(message)`.
    Value(String),
    /// `dedicated_storage.StorageUnavailable(message)` (an `OSError` without errno).
    StorageUnavailable(String),
    /// `RuntimeError(message)` (pathlib's symlink loop, the legacy write guard).
    Runtime(String),
    /// `NotADirectoryError(path)` as `list_dir` raises it: no errno, the caller's path.
    NotADirectory(String),
    /// `corpus_store.StoreClosed("storage is closed")`.
    StoreClosed,
    /// `TypeError(message)` (configuration values of the wrong type).
    Type(String),
    /// `storage_backoff.StorageReply(message)` (a ValueError): storage answered 2xx with an
    /// unusable reply (a listing that does not parse, a path outside its root).
    StorageReply(String),
    /// `AttributeError(message)` (a configuration node or descriptor that is not an object).
    Attribute(String),
    /// httpx's `HTTPStatusError` from `raise_for_status()`: a reply that is not 2xx.
    Http { status: u16 },
    /// `xml.etree.ElementTree.ParseError`: a listing that is not well-formed XML (the message
    /// is the parser's own and is not Python's).
    Xml(String),
    /// A file name that is not UTF-8. Python would carry it as surrogate escapes; this port
    /// refuses it (named difference D4 in the README).
    Unencodable,
}

pub const UNAVAILABLE: &str =
    "Dedicated Diary storage is unavailable; restore its configured volume.";
pub const INVALID: &str = "Dedicated Diary storage configuration is invalid.";

impl Error {
    pub(crate) fn io(err: &io::Error, filename: &[u8]) -> Self {
        Self::io2(err, filename, None)
    }

    pub(crate) fn io2(err: &io::Error, filename: &[u8], filename2: Option<&[u8]>) -> Self {
        match err.raw_os_error() {
            Some(errno) => Self::Os {
                errno,
                filename: Some(String::from_utf8_lossy(filename).into_owned()),
                filename2: filename2.map(|f| String::from_utf8_lossy(f).into_owned()),
            },
            // Rust-side failures with no errno (a NUL byte the caller should have refused).
            None => Self::Value("embedded null byte".into()),
        }
    }

    /// An error of a call on an open descriptor: Python reports no file name for those.
    pub(crate) fn fd(err: &io::Error) -> Self {
        match err.raw_os_error() {
            Some(errno) => Self::Os {
                errno,
                filename: None,
                filename2: None,
            },
            None => Self::Value(err.to_string()),
        }
    }

    /// The Python class name.
    pub fn py_type(&self) -> &'static str {
        match self {
            Self::Os { errno, .. } => os_class(*errno),
            Self::Value(_) => "ValueError",
            Self::StorageUnavailable(_) => "StorageUnavailable",
            Self::Runtime(_) => "RuntimeError",
            Self::NotADirectory(_) => "NotADirectoryError",
            Self::StoreClosed => "StoreClosed",
            Self::Type(_) => "TypeError",
            Self::Attribute(_) => "AttributeError",
            Self::Unencodable => "UnicodeEncodeError",
            Self::Http { .. } => "HTTPStatusError",
            Self::StorageReply(_) => "StorageReply",
            Self::Xml(_) => "ParseError",
        }
    }

    /// The message (`str(exc)`) for every class but `OSError`, whose text Python builds from
    /// the errno and file names.
    pub fn message(&self) -> Option<&str> {
        match self {
            Self::Value(m)
            | Self::StorageUnavailable(m)
            | Self::Runtime(m)
            | Self::NotADirectory(m)
            | Self::Type(m)
            | Self::Attribute(m) => Some(m),
            Self::StoreClosed => Some("storage is closed"),
            Self::Xml(m) | Self::StorageReply(m) => Some(m),
            Self::Os { .. } | Self::Unencodable | Self::Http { .. } => None,
        }
    }

    /// The leaf protocol's error object.
    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        out.insert("type".into(), json!(self.py_type()));
        if let Some(message) = self.message() {
            out.insert("message".into(), json!(message));
        }
        if let Self::Os {
            errno,
            filename,
            filename2,
        } = self
        {
            out.insert("type".into(), json!("OSError"));
            out.insert("errno".into(), json!(errno));
            out.insert("filename".into(), json!(filename));
            out.insert("filename2".into(), json!(filename2));
        }
        Value::Object(out)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Os {
                errno, filename, ..
            } => {
                write!(
                    f,
                    "[Errno {errno}] {}",
                    io::Error::from_raw_os_error(*errno)
                )?;
                if let Some(name) = filename {
                    write!(f, ": {}", crate::py::str_repr(name))?;
                }
                Ok(())
            }
            Self::Unencodable => f.write_str("file name is not UTF-8"),
            Self::Http { status } => write!(f, "storage replied HTTP {status}"),
            other => f.write_str(other.message().unwrap_or_default()),
        }
    }
}

impl std::error::Error for Error {}

/// The `OSError` subclass CPython chooses for an errno (Linux numbers).
pub fn os_class(errno: i32) -> &'static str {
    match errno {
        1 | 13 => "PermissionError",
        2 => "FileNotFoundError",
        3 => "ProcessLookupError",
        4 => "InterruptedError",
        10 => "ChildProcessError",
        11 | 114 | 115 => "BlockingIOError",
        17 => "FileExistsError",
        20 => "NotADirectoryError",
        21 => "IsADirectoryError",
        32 | 108 => "BrokenPipeError",
        103 => "ConnectionAbortedError",
        104 => "ConnectionResetError",
        110 => "TimeoutError",
        111 => "ConnectionRefusedError",
        _ => "OSError",
    }
}

/// pathlib's `_ignore_error`: the errnos `exists()` / `is_dir()` / `is_file()` /
/// `is_symlink()` answer `False` for instead of raising.
pub(crate) fn ignorable(err: &io::Error) -> bool {
    matches!(err.raw_os_error(), Some(2 | 20 | 9 | 40))
}
