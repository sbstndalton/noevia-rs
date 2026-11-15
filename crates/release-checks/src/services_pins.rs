//! noevia `deploy/tools/check-services-rs-pins.sh <assembled-tree> <lock> [<base-lock>]` (CI "Assembled
//! release"): every `services/{model-manager,ocr,diary,docling,laya}/Dockerfile` of an assembled tree must
//! carry the lock's Rust pin in its `ARG NOEVIA_RS_REF=` / `ARG NOEVIA_RS_SHA256=` lines.
//!
//! The pin wanted is the lock's `NOEVIA_SERVICES_RS_REF` / `NOEVIA_SERVICES_RS_SHA256` when either is set
//! (both must then be well formed, must not merely repeat `NOEVIA_RS_*`, and are allowed only while
//! `NOEVIA_SERVICES_REF` is unchanged against the base lock), else `NOEVIA_RS_REF` / `NOEVIA_RS_SHA256`.
//!
//! Same answers as the script, byte for byte: the same refusal text (printed as `::error::<text>` on
//! stdout, exit 1) and the same pass line. One shell quirk is kept on purpose, because CI's verdict must not
//! move: a Dockerfile's ARG value is everything `$(sed -n 's/^ARG NOEVIA_RS_REF=//p')` prints, so several
//! matching lines join with newlines and trailing empty ones vanish (a second, empty `ARG NOEVIA_RS_REF=`
//! line after the right one passes; noevia#2894). A lock or base lock the script cannot read (its `val` pipeline
//! fails under `pipefail`) is an [`Error::Io`], the script's exit 2; an unreadable Dockerfile reads as empty, as in
//! the script.

use crate::text::{is_lower_hex, lock_value, sed_output, show};
use std::path::{Path, PathBuf};

/// The sidecar Dockerfiles the script reads, in its order.
pub const SERVICES: [&str; 5] = ["model-manager", "ocr", "diary", "docling", "laya"];

/// A finished check.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The pass line (stdout, exit 0).
    Pass(String),
    /// A refusal: the text after `::error::` (stdout, exit 1).
    Refused(String),
}

/// The check could not read its input (the script's sed exits 2 under `set -e`/`pipefail`).
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Io(PathBuf),
}

/// Reads files for the check. The CLI uses [`Disk`]; tests may serve memory.
pub trait Files {
    /// The file's bytes; `Ok(None)` when it is not a regular file (`[ -f ]` is false).
    fn read(&self, path: &Path) -> Result<Option<Vec<u8>>, Unreadable>;
}

/// A regular file that could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unreadable;

/// The file system, with bash `[ -f ]` semantics (a symlink to a regular file counts).
pub struct Disk;

impl Files for Disk {
    fn read(&self, path: &Path) -> Result<Option<Vec<u8>>, Unreadable> {
        match std::fs::metadata(path) {
            Ok(m) if m.is_file() => std::fs::read(path).map(Some).map_err(|_| Unreadable),
            _ => Ok(None),
        }
    }
}

/// The lock's text, as sed reads it: a missing or unreadable lock is an error, not an empty lock.
fn must_read(files: &impl Files, path: &Path) -> Result<Vec<u8>, Error> {
    match files.read(path) {
        Ok(Some(b)) => Ok(b),
        _ => Err(Error::Io(path.to_path_buf())),
    }
}

/// `check-services-rs-pins.sh tree lock [base]`. `base` is `None` when the argument is absent or empty.
pub fn check(
    files: &impl Files,
    tree: &Path,
    lock: &Path,
    base: Option<&Path>,
) -> Result<Outcome, Error> {
    let lock_text = must_read(files, lock)?;
    let rs_ref = lock_value(&lock_text, "NOEVIA_RS_REF");
    let rs_sum = lock_value(&lock_text, "NOEVIA_RS_SHA256");
    let s_ref = lock_value(&lock_text, "NOEVIA_SERVICES_RS_REF");
    let s_sum = lock_value(&lock_text, "NOEVIA_SERVICES_RS_SHA256");

    let (mut want_ref, mut want_sum, mut src) = (rs_ref.clone(), rs_sum.clone(), "NOEVIA_RS");
    if !s_ref.is_empty() || !s_sum.is_empty() {
        if !(is_lower_hex(&s_ref, 40, 40) && is_lower_hex(&s_sum, 64, 64)) {
            return Ok(refused(
                "NOEVIA_SERVICES_RS_REF and NOEVIA_SERVICES_RS_SHA256 must both be set (40-hex ref, 64-hex sha256) or both absent",
            ));
        }
        if s_ref == rs_ref && s_sum == rs_sum {
            return Ok(refused(
                "NOEVIA_SERVICES_RS_REF/SHA256 equal NOEVIA_RS_REF/SHA256: remove the redundant services rs keys",
            ));
        }
        let base_text = match base {
            Some(b) => match files.read(b) {
                Ok(Some(t)) => Some(t),
                Ok(None) => None,
                Err(Unreadable) => return Err(Error::Io(b.to_path_buf())),
            },
            None => None,
        };
        let Some(base_text) = base_text else {
            return Ok(refused(
                "services rs keys declared drift but the base branch lock is unavailable, so an unchanged NOEVIA_SERVICES_REF cannot be shown",
            ));
        };
        let cur = lock_value(&lock_text, "NOEVIA_SERVICES_REF");
        let old = lock_value(&base_text, "NOEVIA_SERVICES_REF");
        if cur.is_empty() || cur != old {
            return Ok(refused(&format!(
                "services rs keys declare drift, which is only for releases that leave the Services pin alone, but NOEVIA_SERVICES_REF moved ({} -> {}): drop NOEVIA_SERVICES_RS_REF/SHA256 and bump the Services Dockerfiles to NOEVIA_RS_REF",
                show(&old),
                show(&cur)
            )));
        }
        (want_ref, want_sum, src) = (s_ref, s_sum, "NOEVIA_SERVICES_RS");
    }

    for svc in SERVICES {
        let df = tree.join("services").join(svc).join("Dockerfile");
        let text = match files.read(&df) {
            Ok(Some(t)) => t,
            Ok(None) => {
                return Ok(refused(&format!(
                    "services/{svc}/Dockerfile missing from the assembled tree"
                )))
            }
            // `[ "$(sed … "$df")" = … ]`: no pipeline, so a sed failure is just an empty value (a refusal
            // unless the wanted pin is empty too).
            Err(Unreadable) => Vec::new(),
        };
        if sed_output(&text, b"ARG NOEVIA_RS_REF=") != want_ref {
            return Ok(refused(&format!(
                "noevia-services {svc}/Dockerfile NOEVIA_RS_REF != release/versions.lock {src}_REF ({})",
                show(&want_ref)
            )));
        }
        if sed_output(&text, b"ARG NOEVIA_RS_SHA256=") != want_sum {
            return Ok(refused(&format!(
                "noevia-services {svc}/Dockerfile NOEVIA_RS_SHA256 != release/versions.lock {src}_SHA256"
            )));
        }
    }
    Ok(Outcome::Pass(format!(
        "services Dockerfile rs pins match {src} keys ({})",
        show(&want_ref)
    )))
}

fn refused(text: &str) -> Outcome {
    Outcome::Refused(text.to_owned())
}
