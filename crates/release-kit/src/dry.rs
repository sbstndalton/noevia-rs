//! The dry-run gate (#2632): `kit_digest`, `kit_dry_record`, `kit_dry_check`. A DRY run records a
//! digest of exactly what the real run would write; the real run needs the digest's first 12
//! characters in CONFIRM_DRY, from a DRY 60 to 3600 seconds old, and a confirmation works once.

use sha2::{Digest, Sha256};
use std::path::Path;

pub const KIT_DRY_MIN_AGE: i64 = 60;
pub const KIT_DRY_MAX_AGE: i64 = 3600;

/// `kit_digest <files...>`: sha256 of the files' bytes one after the other, lowercase hex.
pub fn digest(parts: &[&[u8]]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p);
    }
    h.finalize().iter().fold(String::with_capacity(64), |mut s, b| {
        use std::fmt::Write;
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn prefix12(dg: &str) -> &str {
    dg.get(..12).unwrap_or(dg)
}

/// `kit_dry_record <state dir> <scope> <digest>` at `epoch`: writes `<dir>/dry/<scope>` (the
/// directory made 0700 when new) and returns the line the shell prints.
pub fn record(state: &Path, scope: &str, dg: &str, epoch: i64) -> std::io::Result<String> {
    let dir = state.join("dry");
    if !dir.is_dir() {
        std::fs::DirBuilder::new().recursive(true).create(&dir)?;
    }
    set_mode_0700(&dir)?;
    std::fs::write(dir.join(scope), format!("{epoch} {dg}\n"))?;
    Ok(format!(
        "DRY recorded at {}: to run it for real, read the diff above, wait at least {KIT_DRY_MIN_AGE} s, then run the same command again with CONFIRM_DRY={} in front (valid for {KIT_DRY_MAX_AGE} s while nothing changes)",
        crate::clock::kit_now(epoch),
        prefix12(dg)
    ))
}

#[cfg(unix)]
fn set_mode_0700(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn set_mode_0700(_dir: &Path) -> std::io::Result<()> {
    Ok(())
}

/// `kit_dry_check <state dir> <scope> <digest>` with `CONFIRM_DRY` = `confirm` at `epoch`, prefix
/// `KIT_PREFIX`. On success the record is removed (a confirmation works once). The error is the
/// line the shell prints.
///
/// Named difference: a record whose time is not a decimal number is refused as
/// `dry_run_record_unreadable` (the shell's arithmetic would fail or read a variable).
pub fn check(state: &Path, scope: &str, dg: &str, confirm: Option<&str>, epoch: i64, prefix: &str) -> Result<(), String> {
    let f = state.join("dry").join(scope);
    let Some(confirm) = confirm.filter(|c| !c.is_empty()) else {
        return Err(format!(
            "{prefix}_error=dry_run_first (run with DRY=1, read it, then CONFIRM_DRY=<digest>)"
        ));
    };
    if !f.is_file() {
        return Err(format!("{prefix}_error=no_dry_run_recorded"));
    }
    let text = std::fs::read(&f).map_err(|_| format!("{prefix}_error=no_dry_run_recorded"))?;
    let first = crate::records(&text).into_iter().next().unwrap_or_default();
    let fields = crate::read_fields(first, 2);
    let (at, rec_dg) = match fields.as_slice() {
        [a, d] => (a.clone(), d.clone()),
        _ => (Vec::new(), Vec::new()),
    };
    if rec_dg != dg.as_bytes() || confirm != prefix12(dg) {
        return Err(format!("{prefix}_error=dry_run_digest_differs (the files changed since the DRY, or another command): run DRY=1 again"));
    }
    let at: i64 = std::str::from_utf8(&at)
        .ok()
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("{prefix}_error=dry_run_record_unreadable"))?;
    let age = epoch - at;
    if age < KIT_DRY_MIN_AGE {
        return Err(format!("{prefix}_error=dry_run_too_recent_{age}s (read it first; at least {KIT_DRY_MIN_AGE} s)"));
    }
    if age > KIT_DRY_MAX_AGE {
        return Err(format!("{prefix}_error=dry_run_too_old_{age}s"));
    }
    let _ = std::fs::remove_file(&f);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_is_concatenation() {
        assert_eq!(digest(&[b"ab", b"c"]), digest(&[b"abc"]));
        assert_eq!(
            digest(&[b""]),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn gate() {
        let d = tempfile::tempdir().ok();
        let Some(d) = d else { return };
        let dg = digest(&[b"x"]);
        assert_eq!(check(d.path(), "s", &dg, None, 0, "switch").err().as_deref(), Some("switch_error=dry_run_first (run with DRY=1, read it, then CONFIRM_DRY=<digest>)"));
        assert_eq!(check(d.path(), "s", &dg, Some("x"), 0, "kit").err().as_deref(), Some("kit_error=no_dry_run_recorded"));
        assert!(record(d.path(), "s", &dg, 1000).is_ok());
        let c = dg.get(..12).unwrap_or_default();
        assert!(check(d.path(), "s", &dg, Some("bad"), 1100, "kit").is_err());
        assert_eq!(check(d.path(), "s", &dg, Some(c), 1059, "kit").err().as_deref(), Some("kit_error=dry_run_too_recent_59s (read it first; at least 60 s)"));
        assert_eq!(check(d.path(), "s", &dg, Some(c), 4601, "kit").err().as_deref(), Some("kit_error=dry_run_too_old_3601s"));
        assert_eq!(check(d.path(), "s", &dg, Some(c), 1060, "kit"), Ok(()));
        assert_eq!(check(d.path(), "s", &dg, Some(c), 1060, "kit").err().as_deref(), Some("kit_error=no_dry_run_recorded"));
    }
}
