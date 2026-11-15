//! The chat turn pairings of assemble-release.sh (council p25): script lines 946-978 (chat port S5,
//! noevia#2508; noevia main df816a8a = 02a649bc for this script). The public `POST /api/chat` is the front's or
//! Node's, never both and never neither: Core refuses it (`rust-chat-turn.cjs` `OWNED_ROUTES`, its
//! `refuseOwned` wired in `index.cjs`) exactly when the front owns it (the `rust-chat-turn` capability and
//! one `routes.toml` row of `/api/chat` owned by Rust for POST alone with no switch). An unreadable
//! `routes.toml` is left to the script's switch check (#2096), as there.
//!
//! Refusal texts are the script's `die` arguments, without the `assemble-release: ` prefix. Inert: nothing
//! in the release path calls it.
use crate::bridged::{code_has, ere};
use crate::guard::{code_lines, move_capability, read_file, records, routes_toml_file, tab_fields, MoveKind};
use std::path::Path;

pub const TURN_OWNERSHIP: &str = "chat turn ownership pairing";
pub const TURN: &str = "chat turn pairing";

/// `ct_rs_route`: what `routes.toml` says about `/api/chat`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Node,
    Rust,
    Bad,
    Unreadable,
}

/// The awk over the table: the last row's owner, `Bad` for more than one row or a Rust row that is not POST
/// alone without a switch; `Unreadable` when `routes_toml` refuses (pipefail).
pub fn route(tree: &Path) -> Route {
    let contract = tree.join("rs/contracts/http/routes.toml");
    if !contract.is_file() {
        return Route::Node;
    }
    let rt = routes_toml_file(&contract);
    if rt.error.is_some() {
        return Route::Unreadable;
    }
    let mut n = 0usize;
    let mut own = Route::Node;
    for r in &rt.routes {
        let [path, owner, switch, methods] = tab_fields(r);
        if path != b"/api/chat" {
            continue;
        }
        n += 1;
        own = if owner == b"rust" {
            if switch == b"-" && methods == b"POST" {
                Route::Rust
            } else {
                Route::Bad
            }
        } else {
            Route::Node
        };
    }
    if n > 1 || own == Route::Bad {
        Route::Bad
    } else if n == 0 {
        Route::Node
    } else {
        own
    }
}

/// `ct_core_refuses`: Core's refusal module and its wiring in `index.cjs`.
pub fn core_refuses(tree: &Path) -> bool {
    let module = read_file(&tree.join("core/server/rust-chat-turn.cjs"));
    let wired = || {
        let Some(re) = ere(r"require[(]'[.]/rust-chat-turn[.]cjs'[)][.]refuseOwned[(]req, res") else {
            return false;
        };
        let code = code_lines(read_file(&tree.join("core/server/index.cjs")).as_deref());
        records(&code).iter().any(|l| re.is_match(l))
    };
    code_has(
        module.as_deref(),
        r"^const OWNED_ROUTES = Object[.]freeze[(]new Set[(][[]'POST /api/chat'[]][)][)];$",
    ) && code_has(module.as_deref(), r"^function refuseOwned[(]")
        && code_has(module.as_deref(), "RUST_CHAT_TURN_OWNED")
        && wired()
}

/// The chat turn pairings on an assembled tree.
pub fn chat_turn_pairing(tree: &Path) -> Result<(), String> {
    let refuses = core_refuses(tree);
    let feature = move_capability(
        read_file(&tree.join("rs/bins/noevia-server/src/lib.rs")).as_deref(),
        "FEATURES",
        "rust-chat-turn",
        MoveKind::Features,
    );
    let route = route(tree);
    if route == Route::Unreadable {
        return Ok(());
    }
    if route == Route::Bad {
        return Err(format!(
            "{TURN_OWNERSHIP}: Rust's /api/chat must be POST alone, with no switch, and one row"
        ));
    }
    let mut owns = false;
    if feature || route == Route::Rust {
        if !(feature && route == Route::Rust) {
            return Err(format!("{TURN_OWNERSHIP}: the rust-chat-turn capability and routes.toml's /api/chat owner must move together"));
        }
        owns = true;
    }
    if refuses && !owns {
        return Err(format!("{TURN}: Core refuses the public POST /api/chat but the Rust front does not own it (every chat would answer 503 RUST_CHAT_TURN_OWNED)"));
    }
    if owns && !refuses {
        return Err(format!(
            "{TURN}: the Rust front owns POST /api/chat but Core does not refuse it (a double answer)"
        ));
    }
    Ok(())
}
