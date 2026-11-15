//! The model downloads read ownership pairing of assemble-release.sh (council p25): script lines 2218-2274
//! (noevia main df816a8a = 02a649bc for this script). Core's `rust-model-downloads-read.cjs` refusal and the
//! front's `rust-model-downloads-read` capability move together; every `routes.toml` row of
//! `/api/models/downloads` is Node's until then and exactly Rust's GET after; then Core refuses exactly this
//! GET, keeps only the legacy methods (its own guard in `routes/models.cjs`, or the residual fallback
//! module's `refuseOwned`), and mounts the facts bridge with the front's captured secret.
//!
//! The residual fallback half (`mdr_residual_core`) runs Core's `refuseOwned` under `node:vm` in the script.
//! The port takes that probe as an argument ([`model_downloads_pairing_with`]); [`model_downloads_pairing`]
//! answers it `no` without running anything, so where only the residual module would keep the legacy methods
//! it refuses a tree the script with node passes (never looser). The tests run the script's own probe under
//! node.
//!
//! Refusal texts are the script's `die` arguments, without the `assemble-release: ` prefix. Inert: nothing
//! in the release path calls it.
use crate::bridged::{captured_secret, code_has, secret_near};
use crate::core_requires::{core_requires_file, Requires};
use crate::guard::{code_lines, grep_fixed, move_capability, read_file, routes_toml_file, tab_fields, MoveKind};
use std::path::Path;

pub const DOWNLOADS: &str = "model downloads read ownership pairing";
const PATH: &[u8] = b"/api/models/downloads";
pub const RESIDUAL: &str = "core/server/rust-residual-fallbacks.cjs";
/// `code_has rust-model-downloads-read.cjs …`: Core's refusal set is exactly this GET.
pub const OWNED_ERE: &str =
    r"^const OWNED_ROUTES = Object[.]freeze[(]new Set[(][[]'GET /api/models/downloads'[]][)][)];$";
/// `code_has routes/models.cjs …`: Core's own guard keeps the other methods.
pub const LEGACY_ERE: &str = r"^[[:space:]]*if [(]p === '/api/models/downloads' && req[.]method !== 'GET'[)] [{]$";

/// The script's `mdr_residual_core` with the `node -e` probe supplied: Core requires the residual module,
/// `routes/models.cjs` does not name the path in code (`code_has` status 1: also a missing file), and the
/// module exists for the probe.
pub fn residual_core(tree: &Path, probe: &dyn Fn(&Path) -> bool) -> bool {
    if core_requires_file(&tree.join("core/server/index.cjs"), "./rust-residual-fallbacks.cjs") != Requires::Yes {
        return false;
    }
    let models = tree.join("core/server/routes/models.cjs");
    let src = read_file(&models);
    if models.is_file() && src.is_none() {
        // code_has's awk fails on an unreadable file: status 2, not 1.
        return false;
    }
    if code_has(src.as_deref(), "/api/models/downloads") {
        return false;
    }
    let residual = tree.join(RESIDUAL);
    residual.is_file() && probe(&residual)
}

/// The pairing without node: the residual probe answers `no`.
pub fn model_downloads_pairing(tree: &Path) -> Result<(), String> {
    model_downloads_pairing_with(tree, &|_| false)
}

/// The pairing with the residual fallback probe (`node -e` over Core's `refuseOwned` in the script).
pub fn model_downloads_pairing_with(tree: &Path, probe: &dyn Fn(&Path) -> bool) -> Result<(), String> {
    let core = grep_fixed(&tree.join("core/server/index.cjs"), "require('./rust-model-downloads-read.cjs')");
    let rs = move_capability(
        read_file(&tree.join("rs/bins/noevia-server/src/lib.rs")).as_deref(),
        "FEATURES",
        "rust-model-downloads-read",
        MoveKind::Features,
    );
    if core != rs {
        return Err(format!("{DOWNLOADS}: Core and Rust must move together"));
    }
    // mdr_rows: the printed paths, one per line (the substitution drops the last newline).
    let mut rows: Vec<&[u8]> = Vec::new();
    let contract = tree.join("rs/contracts/http/routes.toml");
    if contract.is_file() {
        // `routes_toml … 2>/dev/null || mdr_table=""`: a refused table has no rows.
        let rt = routes_toml_file(&contract);
        if rt.error.is_none() {
            for r in &rt.routes {
                let [path, owner, switch, methods] = tab_fields(r);
                if path != PATH {
                    continue;
                }
                let bad = if rs {
                    owner != b"rust" || switch != b"-" || methods != b"GET"
                } else {
                    owner != b"node"
                };
                if bad {
                    return Err(format!("{DOWNLOADS}: GET only; other methods stay Node"));
                }
                rows.push(PATH);
            }
        }
    }
    if !rs {
        return Ok(());
    }
    if rows != [PATH] {
        return Err(format!("{DOWNLOADS}: incomplete route ownership"));
    }
    let read = |rel: &str| read_file(&tree.join(rel));
    if !code_has(read("core/server/rust-model-downloads-read.cjs").as_deref(), OWNED_ERE) {
        return Err(format!("{DOWNLOADS}: Core must refuse exactly this GET"));
    }
    if !code_has(read("core/server/routes/models.cjs").as_deref(), LEGACY_ERE) && !residual_core(tree, probe) {
        return Err(format!("{DOWNLOADS}: Core must retain only the legacy methods"));
    }
    if !tree.join("core/server/rust-model-downloads-read-facts.cjs").is_file() {
        return Err(format!("{DOWNLOADS}: missing facts bridge"));
    }
    let index = code_lines(read("core/server/index.cjs").as_deref());
    let mount: &[u8] = b"modelDownloadsFacts(req, res)";
    if !index.windows(mount.len()).any(|w| w == mount) {
        return Err(format!("{DOWNLOADS}: missing facts bridge mount"));
    }
    match captured_secret(&index) {
        Some(secret) if !secret.is_empty() && secret_near(&index, r"createModelDownloadsFacts\(\{", &secret) => Ok(()),
        _ => Err(format!("{DOWNLOADS}: facts bridge needs the front captured secret")),
    }
}
