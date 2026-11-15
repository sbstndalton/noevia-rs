//! The two pairings of assemble-release.sh whose front half is `rs_capability_version` ([`crate::rs_capability`],
//! council p22): reranker settings (script lines 3870-3904) and inference machines (4808-4855), each Core's
//! exported marker ([`crate::core_marker`], read without node) against the front's direct FEATURES literal.
//!
//! Refusal texts are the script's `die` arguments, without the `assemble-release: ` prefix.
use crate::bridged::code_has;
use crate::core_marker;
use crate::guard::{read_file, routes_toml_file, tab_fields};
use crate::rs_capability;
use std::path::Path;

const RERANKER: &str = "reranker settings ownership pairing";
const MACHINES: &str = "inference machines ownership pairing";

/// The front's literal for the reranker settings owner.
pub const RERANKER_LITERAL: &str = "reranker-settings-v1";
/// The front's literal for the inference machines owner.
pub const MACHINES_LITERAL: &str = "rust-inference-machines";
const MACHINES_PATH: &[u8] = b"/api/models/machines";

/// `case "$x" in invalid\(*\))`.
fn invalid_word(v: &str) -> bool {
    v.starts_with("invalid(") && v.ends_with(')')
}

/// The reranker settings pairing with the front's verdict given (`rs_capability_version` output).
pub fn reranker_decide(core: &str, rs: &str) -> Result<(), String> {
    let rs = if invalid_word(rs) {
        return Err(format!("{RERANKER}: {rs}"));
    } else if rs == "legacy" {
        "none"
    } else if rs == "v1" {
        "v1"
    } else {
        return Err(format!("{RERANKER}: invalid detector response"));
    };
    if core == "invalid" {
        return Err(format!(
            "{RERANKER}: ambiguous or unrecognized Core capability marker"
        ));
    }
    if core != rs {
        return Err(format!(
            "{RERANKER}: Core and Rust capability versions must match"
        ));
    }
    Ok(())
}

/// The reranker settings pairing on an assembled tree.
pub fn reranker_pairing(tree: &Path) -> Result<(), String> {
    let core = core_marker::tree_version(&core_marker::RERANKER, tree);
    let rs = rs_capability::tree_version(tree, "FEATURES", RERANKER_LITERAL);
    reranker_decide(core, &rs)
}

/// `machines_rs_version`: `v1`, `none` (legacy) or `invalid`.
pub fn machines_rs_version(tree: &Path) -> &'static str {
    match rs_capability::tree_version(tree, "FEATURES", MACHINES_LITERAL).as_str() {
        "v1" => "v1",
        "legacy" => "none",
        _ => "invalid",
    }
}

/// The inference machines pairing with both verdicts given; the moved half reads the tree.
pub fn machines_decide(tree: &Path, core: &str, rs: &str) -> Result<(), String> {
    if core == "invalid" || rs == "invalid" || core != rs {
        return Err(format!("{MACHINES}: Core and Rust must move together"));
    }
    if rs != "v1" {
        return Ok(());
    }
    // machines_row="$(routes_toml … | awk '$1 == P { if ($2 != "rust" || $3 != "-" || $4 != "-") exit 1;
    // print $1 }')" || die: a refused or missing table fails the pipeline too (set -o pipefail).
    let rt = routes_toml_file(&tree.join("rs/contracts/http/routes.toml"));
    if rt.error.is_some() {
        return Err(format!("{MACHINES}: all methods must be native"));
    }
    let mut rows = 0usize;
    for r in &rt.routes {
        let [path, owner, switch, methods] = tab_fields(r);
        if path != MACHINES_PATH {
            continue;
        }
        if owner != b"rust" || switch != b"-" || methods != b"-" {
            return Err(format!("{MACHINES}: all methods must be native"));
        }
        rows += 1;
    }
    // [ "$machines_row" = /api/models/machines ]: exactly one row (two print two lines).
    if rows != 1 {
        return Err(format!("{MACHINES}: missing route"));
    }
    let im = read_file(&tree.join("core/server/inference-machines.cjs"));
    let mt = read_file(&tree.join("core/server/machine-tune.cjs"));
    if !(code_has(im.as_deref(), "native-machines-client[.]cjs")
        && code_has(mt.as_deref(), "native-machines-client[.]cjs"))
    {
        return Err(format!("{MACHINES}: missing native owner clients"));
    }
    if code_has(im.as_deref(), "function readState|function save")
        || code_has(mt.as_deref(), "async function script|function save")
    {
        return Err(format!("{MACHINES}: obsolete Node executors remain"));
    }
    Ok(())
}

/// The inference machines pairing on an assembled tree.
pub fn machines_pairing(tree: &Path) -> Result<(), String> {
    let core = core_marker::tree_version(&core_marker::MACHINES, tree);
    let rs = machines_rs_version(tree);
    machines_decide(tree, core, rs)
}

/// CLI names, in the script's order.
pub const NAMES: &[&str] = &["reranker", "inference-machines"];

/// A pairing by its CLI name.
pub fn by_name(tree: &Path, name: &str) -> Option<Result<(), String>> {
    match name {
        "reranker" => Some(reranker_pairing(tree)),
        "inference-machines" => Some(machines_pairing(tree)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reranker_verdicts() {
        assert_eq!(reranker_decide("none", "legacy"), Ok(()));
        assert_eq!(reranker_decide("v1", "v1"), Ok(()));
        assert_eq!(
            reranker_decide("v1", "invalid(visibility)"),
            Err("reranker settings ownership pairing: invalid(visibility)".to_string())
        );
        assert_eq!(
            reranker_decide("v1", "v2"),
            Err("reranker settings ownership pairing: invalid detector response".to_string())
        );
        assert_eq!(
            reranker_decide("invalid", "v1"),
            Err("reranker settings ownership pairing: ambiguous or unrecognized Core capability marker".to_string())
        );
        // The front's refusal is reported before Core's.
        assert_eq!(
            reranker_decide("invalid", "invalid(input)"),
            Err("reranker settings ownership pairing: invalid(input)".to_string())
        );
        assert_eq!(
            reranker_decide("none", "v1"),
            Err("reranker settings ownership pairing: Core and Rust capability versions must match".to_string())
        );
        assert_eq!(
            reranker_decide("v1", "legacy"),
            Err("reranker settings ownership pairing: Core and Rust capability versions must match".to_string())
        );
    }

    #[test]
    fn machines_verdicts_before_the_tree() {
        let t = Path::new("/nonexistent-release-tree");
        let pair = Err("inference machines ownership pairing: Core and Rust must move together".to_string());
        assert_eq!(machines_decide(t, "none", "none"), Ok(()));
        assert_eq!(machines_decide(t, "v1", "none"), pair);
        assert_eq!(machines_decide(t, "none", "v1"), pair);
        assert_eq!(machines_decide(t, "invalid", "invalid"), pair);
        assert_eq!(
            machines_decide(t, "v1", "v1"),
            Err("inference machines ownership pairing: all methods must be native".to_string())
        );
    }
}
