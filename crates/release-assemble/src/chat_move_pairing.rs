//! The chat move pairings of assemble-release.sh (council p25): script lines 4310-4330 inside the
//! `if [ -f "$tree/rs/contracts/http/routes.toml" ]` block (noevia main df816a8a = 02a649bc for this script).
//! Once any part of the move stack is there (the front owning `POST /api/chats/{chatId}/move`, Core refusing
//! it, the front's move foundation or journal, Core's move client, enforcement or legacy reader), the whole
//! stack must be: no non-POST move route on either side, the front's foundation, journal and shared start,
//! Core's exported client, final-dispatch enforcement, move-journal reader and change-journal consumer with
//! a front that serves the change journal, and Core's `CHAT_MOVE_PUBLIC_OWNER` declaration agreeing with
//! who answers the POST.
//!
//! `chat_mirror_paired` is the chat mirror pairing's verdict (the script's `chat_mirror_paired = rust`): a
//! paired front tails the journal and reads the move events itself.
//!
//! Refusal texts are the script's `die` arguments, without the `assemble-release: ` prefix. Inert: nothing
//! in the release path calls it (the `ASSEMBLE_RS_BIN` seam is the root's).
use crate::guard::{
    move_capability, project_routes_core, project_routes_rs_shell, read_file, routes_toml_file, MoveKind,
};
use crate::model_pairings::grep_rs_files;
use std::path::Path;

pub const MOVE_POST: &str = "chat move POST ownership pairing";
pub const MOVE_CAPABILITY: &str = "chat move capability pairing";
/// The script's one move refusal without a pairing label.
pub const MOVE_CONTRADICTION: &str = "chat move owner/handler contradiction";

const MOVE_ROUTE: &[u8] = b"POST /api/chats/{}/move";
const MOVE_PATH: &[u8] = b"/api/chats/{}/move";

fn cap(tree: &Path, rel: &str, name: &str, value: &str, kind: MoveKind) -> bool {
    move_capability(read_file(&tree.join(rel)).as_deref(), name, value, kind)
}

/// awk's default field split: runs of space, tab and newline, leading ones ignored.
fn awk_fields(line: &[u8]) -> Vec<&[u8]> {
    line.split(|c| matches!(c, b' ' | b'\t' | b'\n'))
        .filter(|f| !f.is_empty())
        .collect()
}

/// What the script's move helpers answer on a tree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MoveFacts {
    pub rust_owns: bool,
    pub core_refuses: bool,
    pub foundation: bool,
    pub start: bool,
    pub journal: bool,
    pub client: bool,
    pub enforcement: bool,
    pub reader_legacy: bool,
    pub tails_legacy: bool,
    pub serves_change_journal: bool,
    pub owner_rust: bool,
    pub owner_node: bool,
    pub handler: bool,
    /// Some line of `project_routes_rs` or `project_routes_core` names the move path with another method.
    pub other_methods: bool,
}

/// The helpers (`rust_owns_chat_move`, `core_refuses_chat_move`, `rs_move_*`, `core_move_*`,
/// `core_tails_change_journal_legacy`, `rs_serves_change_journal`) on an assembled tree.
pub fn move_facts(tree: &Path) -> MoveFacts {
    let rt = routes_toml_file(&tree.join("rs/contracts/http/routes.toml"));
    // project_routes_rs prints what it read also after a refusal (the script's 4174 check stops first).
    let rs = project_routes_rs_shell(&rt);
    let core = project_routes_core(
        read_file(&tree.join("core/server/rust-projects.cjs")).as_deref(),
        "OWNED_ROUTES",
    );
    let other_methods = rs.iter().chain(core.iter()).any(|l| {
        let f = awk_fields(l);
        f.get(1).is_some_and(|p| *p == MOVE_PATH) && f.first().is_some_and(|m| *m != b"POST")
    });
    let owner = |v: &str| {
        cap(tree, "core/server/rust-projects.cjs", "CHAT_MOVE_PUBLIC_OWNER", v, MoveKind::Js)
    };
    MoveFacts {
        rust_owns: rs.iter().any(|l| l == MOVE_ROUTE),
        core_refuses: core.iter().any(|l| l == MOVE_ROUTE),
        foundation: cap(
            tree,
            "rs/crates/server-projects/src/chat_move.rs",
            "MOVE_MARKER",
            "noevia-chat-move-foundation/1",
            MoveKind::Rust,
        ),
        start: cap(tree, "rs/bins/noevia-server/src/lib.rs", "FEATURES", "start-id", MoveKind::Features),
        journal: cap(
            tree,
            "rs/crates/server-projects/src/journal.rs",
            "CHAT_MOVE_JOURNAL_MARKER",
            "noevia-chat-move-journal/1",
            MoveKind::Rust,
        ),
        client: cap(
            tree,
            "core/server/project-store-client.cjs",
            "CHAT_MOVE_CLIENT_MARKER",
            "noevia-chat-move-client/1",
            MoveKind::Js,
        ),
        enforcement: cap(
            tree,
            "core/server/chat.cjs",
            "CHAT_MOVE_ENFORCEMENT_MARKER",
            "noevia-chat-move-enforcement/1",
            MoveKind::Js,
        ),
        reader_legacy: cap(
            tree,
            "core/server/chat-change-journal.cjs",
            "CHAT_MOVE_READER_MARKER",
            "noevia-chat-move-reader/1",
            MoveKind::Js,
        ),
        // grep -q "'noevia-chat-change-journal-reader/1'" chat-change-journal.cjs 2>/dev/null
        tails_legacy: read_file(&tree.join("core/server/chat-change-journal.cjs")).is_some_and(|s| {
            let n: &[u8] = b"'noevia-chat-change-journal-reader/1'";
            s.windows(n.len()).any(|w| w == n)
        }),
        serves_change_journal: grep_rs_files(&tree.join("rs/bins"), "/v1/changes/read"),
        owner_rust: owner("rust"),
        owner_node: owner("node"),
        handler: cap(tree, "core/server/routes/chat-lists.cjs", "chatMoveRoute", "-", MoveKind::Function),
        other_methods,
    }
}

/// The script's die at the top of the `routes.toml` block (line 4174), which every route read after it relies
/// on; [`chat_move_pairing`] refuses with it too, so the step run alone is never looser than the script.
pub const UNREADABLE_ROUTES: &str =
    "noevia-rs: routes.toml cannot be read safely, so the switch checks would not be trustworthy (#2096)";

/// The chat move pairings on an assembled tree; nothing to check without `routes.toml` (the script's block
/// is not entered), and a table `routes_toml` refuses is the block's first refusal.
pub fn chat_move_pairing(tree: &Path, chat_mirror_paired: bool) -> Result<(), String> {
    let contract = tree.join("rs/contracts/http/routes.toml");
    if !contract.is_file() {
        return Ok(());
    }
    if routes_toml_file(&contract).error.is_some() {
        return Err(UNREADABLE_ROUTES.to_string());
    }
    decide(&move_facts(tree), chat_mirror_paired)
}

/// The block's decisions over the helpers' answers.
pub fn decide(f: &MoveFacts, chat_mirror_paired: bool) -> Result<(), String> {
    let touched = f.rust_owns
        || f.core_refuses
        || f.foundation
        || f.journal
        || f.client
        || f.enforcement
        || f.reader_legacy;
    if !touched {
        return Ok(());
    }
    if f.other_methods {
        return Err(format!(
            "{MOVE_POST}: non-POST move ownership/refusal would remove its existing fallback"
        ));
    }
    if !(f.foundation && f.journal && f.start) {
        return Err(format!("{MOVE_CAPABILITY}: Rust needs canonical foundation, live/recovery journal and shared start support"));
    }
    let reader = f.reader_legacy || chat_mirror_paired;
    let tails = f.tails_legacy || chat_mirror_paired;
    if !(f.client && f.enforcement && reader && tails && f.serves_change_journal) {
        return Err(format!("{MOVE_CAPABILITY}: Node needs exported client, final-dispatch enforcement and move journal reader"));
    }
    if f.owner_rust {
        if !(f.rust_owns && f.core_refuses) {
            return Err(format!(
                "{MOVE_POST}: declared rust requires exact native POST and Node POST refusal"
            ));
        }
        if f.handler {
            return Err(format!(
                "{MOVE_CONTRADICTION}: declared rust retains an exported Node move handler"
            ));
        }
        Ok(())
    } else if f.owner_node {
        if f.rust_owns || f.core_refuses || !f.handler {
            return Err(format!("{MOVE_POST}: declared node requires a real exported delegation handler and no native/refused POST"));
        }
        Ok(())
    } else {
        Err(format!(
            "{MOVE_CAPABILITY}: missing, unknown or unexported CHAT_MOVE_PUBLIC_OWNER declaration"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn whole() -> MoveFacts {
        MoveFacts {
            rust_owns: true,
            core_refuses: true,
            foundation: true,
            start: true,
            journal: true,
            client: true,
            enforcement: true,
            reader_legacy: true,
            tails_legacy: true,
            serves_change_journal: true,
            owner_rust: true,
            ..MoveFacts::default()
        }
    }

    #[test]
    fn untouched_passes_whatever_else_is_there() {
        let f = MoveFacts {
            start: true,
            owner_rust: true,
            handler: true,
            other_methods: true,
            serves_change_journal: true,
            ..MoveFacts::default()
        };
        assert_eq!(decide(&f, false), Ok(()));
    }

    #[test]
    fn the_whole_stack_passes_both_ways() {
        assert_eq!(decide(&whole(), false), Ok(()));
        let node = MoveFacts {
            rust_owns: false,
            core_refuses: false,
            owner_rust: false,
            owner_node: true,
            handler: true,
            ..whole()
        };
        assert_eq!(decide(&node, false), Ok(()));
        // Paired with the chat mirror, the front reads the journal: no legacy reader needed.
        let paired = MoveFacts {
            reader_legacy: false,
            tails_legacy: false,
            ..whole()
        };
        assert_eq!(decide(&paired, true), Ok(()));
        assert!(decide(&paired, false).is_err_and(|m| m.starts_with(MOVE_CAPABILITY)));
    }

    #[test]
    fn each_refusal() {
        let other = MoveFacts {
            other_methods: true,
            ..whole()
        };
        assert!(decide(&other, false).is_err_and(|m| m.contains("non-POST")));
        let no_start = MoveFacts {
            start: false,
            ..whole()
        };
        assert!(decide(&no_start, false).is_err_and(|m| m.contains("Rust needs")));
        let no_serve = MoveFacts {
            serves_change_journal: false,
            ..whole()
        };
        assert!(decide(&no_serve, false).is_err_and(|m| m.contains("Node needs")));
        let half = MoveFacts {
            core_refuses: false,
            ..whole()
        };
        assert!(decide(&half, false).is_err_and(|m| m.contains("declared rust requires")));
        let handler = MoveFacts {
            handler: true,
            ..whole()
        };
        assert!(decide(&handler, false).is_err_and(|m| m.starts_with(MOVE_CONTRADICTION)));
        let undeclared = MoveFacts {
            owner_rust: false,
            ..whole()
        };
        assert!(decide(&undeclared, false).is_err_and(|m| m.contains("CHAT_MOVE_PUBLIC_OWNER")));
        let node_native = MoveFacts {
            owner_rust: false,
            owner_node: true,
            handler: true,
            core_refuses: false,
            ..whole()
        };
        assert!(decide(&node_native, false).is_err_and(|m| m.contains("declared node requires")));
    }

    #[test]
    fn fields_are_awks() {
        assert_eq!(awk_fields(b"  GET\t/api/chats/{}/move x"), vec![&b"GET"[..], b"/api/chats/{}/move", b"x"]);
        assert_eq!(awk_fields(b" /api/chats/{}/move"), vec![&b"/api/chats/{}/move"[..]]);
        assert!(awk_fields(b"").is_empty());
    }
}
