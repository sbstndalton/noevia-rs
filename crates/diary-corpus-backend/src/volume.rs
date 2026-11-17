//! `dedicated_storage.py`: operator-owned tenant volumes (`DIARY_LOCAL_VOLUMES`) and the
//! volume identity marker.

use crate::error::{ignorable, INVALID, UNAVAILABLE};
use crate::realpath::{resolve, within};
use crate::{py, Error};
use serde_json::{Map, Value};
use std::ffi::OsStr;
use std::path::Path;

/// The marker file whose text names the tenant a dedicated volume belongs to.
pub const MARKER: &str = ".noevia-diary-volume";

/// `check_volume(root, identity)`: the root is a directory whose marker (not a symlink) holds
/// exactly `identity` once surrounding whitespace is stripped. Every failure is the same
/// `StorageUnavailable`.
pub fn check_volume(root: &Path, identity: &str) -> Result<(), Error> {
    let unavailable = || Error::StorageUnavailable(UNAVAILABLE.into());
    match std::fs::metadata(root) {
        Ok(m) if m.is_dir() => {}
        _ => return Err(unavailable()),
    }
    let marker = root.join(MARKER);
    match std::fs::symlink_metadata(&marker) {
        Ok(m) if m.file_type().is_symlink() => return Err(unavailable()),
        Ok(_) => {}
        Err(e) if ignorable(&e) => {}
        Err(_) => return Err(unavailable()),
    }
    let bytes = std::fs::read(&marker).map_err(|_| unavailable())?;
    let text = String::from_utf8(bytes).map_err(|_| unavailable())?;
    // read_text() reads with universal newlines.
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    if py::strip(&text) != identity {
        return Err(unavailable());
    }
    Ok(())
}

fn canonical_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, &c)| match i {
            8 | 13 | 18 | 23 => c == b'-',
            _ => c.is_ascii_digit() || (b'a'..=b'f').contains(&c),
        })
}

fn valid_prefix(prefix: &str) -> bool {
    prefix.is_empty()
        || !(prefix.starts_with('/')
            || prefix
                .split('/')
                .any(|p| p.is_empty() || p == "." || p == "..")
            || prefix.contains('\\'))
}

/// `tenant_volume(user_id)` with the value of `DIARY_LOCAL_VOLUMES` passed in: every entry is
/// validated (canonical lower-case UUID keys, an absolute string `root`, a string `prefix` of
/// plain relative parts, an optional non-negative integer `reader_uid`, roots that do not
/// overlap once resolved); then the caller's volume, if any, has its marker checked. Returns the
/// volume object as configured.
///
/// Named differences (README D5): JSON Python accepts but serde_json refuses (`NaN`,
/// `Infinity`, integers beyond 64 bits) makes the whole configuration invalid here; when an
/// invalid entry and a symlink-loop root are both present, which of the two errors is raised
/// can differ (Python walks the entries in file order, this port in key order).
pub fn tenant_volume(volumes: Option<&str>, user_id: &str) -> Result<Option<Value>, Error> {
    let invalid = || Error::StorageUnavailable(INVALID.into());
    let raw = volumes.filter(|s| !s.is_empty()).unwrap_or("{}");
    let parsed: Value = serde_json::from_str(raw).map_err(|_| invalid())?;
    let Value::Object(map) = parsed else {
        return Err(invalid());
    };
    let mut roots: Vec<Vec<u8>> = Vec::new();
    for (tenant, volume) in &map {
        let Value::Object(volume) = volume else {
            return Err(invalid());
        };
        if !canonical_uuid(tenant) {
            return Err(invalid());
        }
        let resolved = validate_entry(volume).map_err(|e| match e {
            Error::Runtime(_) => e,
            _ => invalid(),
        })?;
        if roots
            .iter()
            .any(|other| within(other, &resolved) || within(&resolved, other))
        {
            return Err(invalid());
        }
        roots.push(resolved);
    }
    let Some(volume) = map.get(user_id) else {
        return Ok(None);
    };
    let root = volume
        .get("root")
        .and_then(Value::as_str)
        .unwrap_or_default();
    check_volume(Path::new(OsStr::new(root)), user_id)?;
    Ok(Some(volume.clone()))
}

/// One entry's checks in Python's order; returns its resolved root.
fn validate_entry(volume: &Map<String, Value>) -> Result<Vec<u8>, Error> {
    let bad = || Error::Value(String::new());
    let root = match volume.get("root") {
        Some(Value::String(root)) => root,
        _ => return Err(bad()),
    };
    let prefix = volume.get("prefix").ok_or_else(bad)?;
    match volume.get("reader_uid") {
        None | Some(Value::Null) => {}
        Some(Value::Number(n)) if n.is_u64() => {}
        Some(_) => return Err(bad()),
    }
    let Value::String(prefix) = prefix else {
        return Err(bad());
    };
    if !root.starts_with('/') || !valid_prefix(prefix) {
        return Err(bad());
    }
    resolve(root.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid_and_prefix_rules() {
        assert!(canonical_uuid("0f8e2d1c-3b4a-4c5d-9e6f-a1b2c3d4e5f6"));
        assert!(!canonical_uuid("0F8E2D1C-3B4A-4C5D-9E6F-A1B2C3D4E5F6"));
        assert!(!canonical_uuid("{0f8e2d1c-3b4a-4c5d-9e6f-a1b2c3d4e5f6}"));
        assert!(valid_prefix(""));
        assert!(valid_prefix("a/b c"));
        for bad in ["/a", "a//b", "a/./b", "a/../b", "a/", "a\\b"] {
            assert!(!valid_prefix(bad), "{bad}");
        }
    }
}
