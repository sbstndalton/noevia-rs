//! Two worker pairings of assemble-release.sh (council p25), noevia main df816a8a = 02a649bc for this script:
//! - budget watch (script lines 1616-1630): Core's `BUDGET_WATCH_OWNER` generation (`noevia-budget-watch-rust/1`
//!   to `/3`) and the front's `rust-budget-watch[-v2|-v3]` capability name the same generation (the last match
//!   wins, as the script's successive assignments do), and a moved watchdog needs the web supervisor's
//!   prelaunch comparison;
//! - calibration worker (1632-1657): Core's `CALIBRATION_WORKER_OWNER` generation and the front's
//!   `rust-calibration-worker[-v2]` match, generation 1 is refused outright, and a moved worker needs the
//!   native start/read and cancellation routes (the front's `rust-calibration-routes` and
//!   `rust-calibration-cancel`, which their own pairings have already held to Core's) and the supervisor's
//!   comparison.
//!
//! Refusal texts are the script's `die` arguments, without the `assemble-release: ` prefix. Inert: nothing
//! in the release path calls it.
use crate::guard::{grep_fixed, move_capability, read_file, MoveKind};
use std::path::Path;

pub const BUDGET_WATCH: &str = "budget watch pairing";
pub const CALIBRATION_WORKER: &str = "calibration worker pairing";

const LIB: &str = "rs/bins/noevia-server/src/lib.rs";
const SUPERVISOR: &str = "noevia/build/web-supervisor.sh";

/// The last of `(value, generation)` whose `move_capability` holds (the script assigns in order, so a later
/// match overwrites an earlier one); `""` for none.
fn last_generation(src: Option<&[u8]>, name: &str, kind: MoveKind, table: &[(&str, &'static str)]) -> &'static str {
    let mut g = "";
    for &(value, generation) in table {
        if move_capability(src, name, value, kind) {
            g = generation;
        }
    }
    g
}

/// The budget watch pairing on an assembled tree.
pub fn budget_watch_pairing(tree: &Path) -> Result<(), String> {
    let core = last_generation(
        read_file(&tree.join("core/server/rust-budget-watch.cjs")).as_deref(),
        "BUDGET_WATCH_OWNER",
        MoveKind::Js,
        &[
            ("noevia-budget-watch-rust/1", "v1"),
            ("noevia-budget-watch-rust/2", "v2"),
            ("noevia-budget-watch-rust/3", "v3"),
        ],
    );
    let rs = last_generation(
        read_file(&tree.join(LIB)).as_deref(),
        "FEATURES",
        MoveKind::Features,
        &[("rust-budget-watch", "v1"), ("rust-budget-watch-v2", "v2"), ("rust-budget-watch-v3", "v3")],
    );
    if core != rs {
        return Err(format!("{BUDGET_WATCH}: Core and Rust must move the watchdog together"));
    }
    if !rs.is_empty() {
        let sup = tree.join(SUPERVISOR);
        if !(grep_fixed(&sup, "BUDGET_WATCH_OWNER") && grep_fixed(&sup, "rust-budget-watch")) {
            return Err(format!(
                "{BUDGET_WATCH}: web supervisor lacks a prelaunch capability comparison"
            ));
        }
    }
    Ok(())
}

/// The calibration worker pairing on an assembled tree.
pub fn calibration_worker_pairing(tree: &Path) -> Result<(), String> {
    let lib = read_file(&tree.join(LIB));
    let core = last_generation(
        read_file(&tree.join("core/server/rust-calibration-routes.cjs")).as_deref(),
        "CALIBRATION_WORKER_OWNER",
        MoveKind::Js,
        &[("noevia-calibration-worker-rust/1", "1"), ("noevia-calibration-worker-rust/2", "2")],
    );
    let rs = last_generation(
        lib.as_deref(),
        "FEATURES",
        MoveKind::Features,
        &[("rust-calibration-worker", "1"), ("rust-calibration-worker-v2", "2")],
    );
    let none = |g: &str| if g.is_empty() { "none".to_string() } else { g.to_string() };
    if core != rs {
        return Err(format!(
            "{CALIBRATION_WORKER}: Core (generation {}) and Rust (generation {}) must move the calibration job together, at one generation",
            none(core),
            none(rs)
        ));
    }
    if rs == "1" {
        return Err(format!("{CALIBRATION_WORKER}: generation 1 sends calibration loads without Core's load decision; pair noevia-calibration-worker-rust/2 with rust-calibration-worker-v2"));
    }
    if !rs.is_empty() {
        let feature = |f: &str| move_capability(lib.as_deref(), "FEATURES", f, MoveKind::Features);
        // cr_rs_owner / cc_rs_owner: the front halves of the start/read and cancellation pairings.
        if !(feature("rust-calibration-routes") && feature("rust-calibration-cancel")) {
            return Err(format!(
                "{CALIBRATION_WORKER}: the native worker needs the native start/read and cancellation routes"
            ));
        }
        let sup = tree.join(SUPERVISOR);
        if !(grep_fixed(&sup, "noevia-calibration-worker-rust/2") && grep_fixed(&sup, "rust-calibration-worker-v2")) {
            return Err(format!(
                "{CALIBRATION_WORKER}: web supervisor lacks a prelaunch capability comparison"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_match_wins() {
        let src: &[u8] = b"pub const FEATURES: &[&str] = &[\"rust-budget-watch\", \"rust-budget-watch-v3\"];\n";
        let g = last_generation(
            Some(src),
            "FEATURES",
            MoveKind::Features,
            &[("rust-budget-watch", "v1"), ("rust-budget-watch-v2", "v2"), ("rust-budget-watch-v3", "v3")],
        );
        assert_eq!(g, "v3");
        assert_eq!(last_generation(None, "FEATURES", MoveKind::Features, &[("x", "1")]), "");
    }
}
