//! `diary_migration.py`: the bounded copy-and-verify read of a legacy corpus that
//! `POST /api/storage-import` previews and activates, and the corpus settings it carries over.

use crate::factory::config_get;
use crate::py::dumps_sorted;
use crate::{CorpusBackend, Error};
use serde::Serialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};

pub const SETTING_KEYS: [&str; 6] = [
    "monthly_prefix",
    "entry_layout",
    "entries_prefix",
    "index_file",
    "month_file_template",
    "index_enabled",
];

const MAX_FILE: usize = 64 * 1024 * 1024;
const MAX_TOTAL: usize = 256 * 1024 * 1024;
const MAX_FILES: usize = 5000;
const MAX_DIRS: usize = 5000;

/// `corpus_settings(cfg)`: the corpus layout keys that are set (not null) in the configuration.
pub fn corpus_settings(cfg: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    for key in SETTING_KEYS {
        if let Some(v) = config_get(cfg, &format!("corpus.{key}")) {
            if !v.is_null() {
                out.insert(key.into(), v.clone());
            }
        }
    }
    out
}

/// `managed_storage.safe_key(path)`: a relative key of plain parts.
pub fn safe_key(path: &str) -> bool {
    !(path.starts_with('/')
        || path.contains('\\')
        || path.contains('\0')
        || path
            .split('/')
            .any(|p| p.is_empty() || p == "." || p == ".."))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileRow {
    pub path: String,
    pub bytes: usize,
    pub sha256: String,
}

/// The import preview: the reviewed fingerprint and what it covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub fingerprint: String,
    pub files: Vec<FileRow>,
    pub directories: Vec<String>,
    pub file_count: usize,
    pub bytes: usize,
}

impl Report {
    /// The reply object, keys as Python names them.
    pub fn to_json(&self) -> Value {
        json!({
            "fingerprint": self.fingerprint,
            "files": self.files,
            "directories": self.directories,
            "fileCount": self.file_count,
            "bytes": self.bytes,
        })
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn invalid(message: &str) -> Error {
    Error::Value(message.into())
}

/// `snapshot(backend, prefix, allow_empty=...)`: walk the corpus under `prefix` (depth first,
/// the last listed directory next), skip the top-level `noevia-backups`, refuse any listing
/// row that is not a plain direct child, and read every file within the limits (5,000 files,
/// 64 MiB each, 256 MiB together; 5,000 directories). Returns the files by path relative to
/// the prefix and the report whose fingerprint the apply step must match.
pub fn snapshot(
    backend: &dyn CorpusBackend,
    prefix: &str,
    allow_empty: bool,
) -> Result<(BTreeMap<String, Vec<u8>>, Report), Error> {
    let prefix = prefix.trim_matches('/');
    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut directories = vec![prefix.to_owned()];
    let mut seen: HashSet<String> = HashSet::new();
    let mut folders: Vec<String> = Vec::new();
    let mut total = 0usize;
    let relative = |path: &str| -> String {
        if prefix.is_empty() {
            path.to_owned()
        } else {
            path.get(prefix.len() + 1..).unwrap_or_default().to_owned()
        }
    };
    while let Some(directory) = directories.pop() {
        if seen.contains(&directory) || seen.len() > MAX_DIRS {
            return Err(invalid(
                "Import contains too many directories or a directory cycle",
            ));
        }
        seen.insert(directory.clone());
        let mut names: HashSet<String> = HashSet::new();
        for row in backend.list_dir(&directory)? {
            let name = row.name.as_str();
            if name.is_empty()
                || name.contains('/')
                || name == "."
                || name == ".."
                || name.contains('\\')
                || names.contains(name)
            {
                return Err(invalid("Invalid import listing"));
            }
            names.insert(name.to_owned());
            // Backup history is outside the original corpus; never import it recursively.
            if directory == prefix && name == "noevia-backups" {
                continue;
            }
            let path = if directory.is_empty() {
                name.to_owned()
            } else {
                format!("{directory}/{name}")
            };
            if row.path.trim_end_matches('/') != path {
                return Err(invalid("Import listing escaped its directory"));
            }
            if !safe_key(&path) {
                return Err(invalid("Invalid corpus path"));
            }
            if row.is_dir {
                folders.push(relative(&path));
                directories.push(path);
                continue;
            }
            let read = if backend.bounded() {
                let limit = MAX_FILE.min(MAX_TOTAL - total);
                backend.get_bounded(&path, i64::try_from(limit).unwrap_or(i64::MAX))?
            } else {
                backend.get(&path)?
            };
            let Some((data, _)) = read else {
                return Err(invalid("A source file changed during import"));
            };
            total += data.len();
            if data.len() > MAX_FILE || total > MAX_TOTAL || files.len() >= MAX_FILES {
                return Err(invalid(
                    "Import exceeds the 5,000 file / 256 MiB safety limit",
                ));
            }
            files.insert(relative(&path), data);
        }
    }
    if files.is_empty() && !allow_empty {
        return Err(invalid(
            "No source files found. Verify the original connection and folder before importing.",
        ));
    }
    let listing: Vec<FileRow> = files
        .iter()
        .map(|(path, data)| FileRow {
            path: path.clone(),
            bytes: data.len(),
            sha256: hex(&Sha256::digest(data)),
        })
        .collect();
    folders.sort();
    let covered = json!({"files": listing, "directories": folders});
    let fingerprint = hex(&Sha256::digest(dumps_sorted(&covered).as_bytes()));
    let report = Report {
        fingerprint,
        file_count: files.len(),
        bytes: total,
        files: listing,
        directories: folders,
    };
    Ok((files, report))
}
