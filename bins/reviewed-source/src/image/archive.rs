//! The code-sandbox image recipe's source stages (`sandbox-bridge-src`, `native-supervisor-src`) without
//! Node: there a `node -e 'fetch(...)'` downloads the codeload export of noevia-rs at a commit, `sha256sum -c`
//! checks the archive's own sha256 against the pin, and `tar -xzf --strip-components=1` unpacks it.
//!
//! Here the recipe downloads (Docker `ADD`), and [`extract_pinned`] does the rest: the reference's format
//! checks on the pins (`^[0-9a-f]{40}$`, `^[0-9a-f]{64}$`), then the sha256 of the archive bytes, and only
//! for a matching archive the crate's own bounded reader ([`crate::inspect`]) and writer. Nothing is written
//! before the pin matched and the whole archive validated.
//!
//! Named differences from `tar --strip-components=1` (all on the one archive the pin allows):
//! - the root must be the codeload root `noevia-rs-<ref>`, and every member must pass [`crate::inspect`]
//!   (regular files, directories and in-tree symlinks; `tar` would also take hard links, devices, or
//!   members outside the root);
//! - files are written 0644 or 0755 by their executable bits, directories 0755, the destination 0700, with
//!   the extraction time (`tar` as root restores the header modes and times); the build reads none of these;
//! - the reference's `NOEVIA_RS_REF=[0-9a-f]+` lock line accepts a short ref; a full commit id is required.
//!
//! [`ARCHIVE_LIMITS`] are larger than the reviewed-export defaults: today's noevia-rs export expands to
//! about 287 MB (noevia#2847), and the reference has no bound at all.

use crate::{inspect, is_digest, is_ref, read_bounded, write_tree, Error, Limits, Refused};
use sha2::{Digest, Sha256};
use std::path::Path;

/// Bounds for a whole-repository source archive.
pub const ARCHIVE_LIMITS: Limits = Limits {
    max_archive: 256 * 1024 * 1024,
    max_expanded: 768 * 1024 * 1024,
    max_entries: 100_000,
    max_content: 768 * 1024 * 1024,
};

/// The archive root a codeload export of noevia-rs at `reference` has.
pub fn root_of(reference: &str) -> String {
    format!("noevia-rs-{reference}")
}

/// Check `data` against the pins and return its validated entries (nothing written).
pub fn verify(data: &[u8], reference: &str, sha256: &str, limits: &Limits) -> Result<crate::Inspected, Refused> {
    if !is_ref(reference) {
        return Err(Refused("invalid source ref".into()));
    }
    if !is_digest(sha256) {
        return Err(Refused("invalid source checksum".into()));
    }
    if data.len() as u64 > limits.max_archive {
        return Err(Refused("source size limit".into()));
    }
    let actual: String = Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect();
    if actual != sha256 {
        return Err(Refused("source archive checksum mismatch".into()));
    }
    inspect(data, &root_of(reference), limits)
}

/// Read `file` (bounded), [`verify`] it, then write its tree into the fresh directory `destination`.
pub fn extract_pinned(file: &Path, reference: &str, sha256: &str, destination: &Path) -> Result<(), Error> {
    let limits = ARCHIVE_LIMITS;
    let data = read_bounded(std::fs::File::open(file)?, limits.max_archive)?;
    let inspected = verify(&data, reference, sha256, &limits)?;
    write_tree(&inspected.entries, destination)?;
    Ok(())
}
