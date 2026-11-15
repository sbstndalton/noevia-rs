//! The chat turn pairings (council p25) on assembled trees, and against the shell they port: the script's
//! block from `ct_core_refuses=0` to the Diary routes comment, with its own `move_capability`, `routes_toml`,
//! `code_has` and `code_lines`, run by bash over generated trees, refusal text included.
//!
//! Without `ASSEMBLE_RELEASE_SH` or bash the comparison is skipped (a failure under
//! `CHAT_TURN_ORACLE_REQUIRED=1` or `RELEASE_ASSEMBLE_ORACLES_REQUIRED=1`).
#![cfg(unix)]
#![allow(clippy::expect_used, clippy::indexing_slicing, clippy::panic)]

mod common;

use release_assemble::chat_turn_pairing::{chat_turn_pairing, TURN, TURN_OWNERSHIP};
use release_assemble::order;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

fn put(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
    fs::write(p, text).expect("write");
}

const LIB: &str = "rs/bins/noevia-server/src/lib.rs";
const ROUTES: &str = "rs/contracts/http/routes.toml";
const MODULE: &str = "'use strict';
const OWNED_ROUTES = Object.freeze(new Set(['POST /api/chat']));
function refuseOwned(req, res, ctx) {
  ctx.json(res, 503, { error: 'RUST_CHAT_TURN_OWNED' });
  return true;
}
module.exports = { OWNED_ROUTES, refuseOwned };
";
const INDEX: &str = "if (require('./rust-chat-turn.cjs').refuseOwned(req, res, ctx)) return;\n";
const LIB_TURN: &str = "pub const FEATURES: &[&str] = &[\n    \"rust-chat-turn\",\n];\n";

fn row(owner: &str, methods: Option<&str>, switch: Option<&str>) -> String {
    let m = methods.map(|m| format!("methods = [{m}]\n")).unwrap_or_default();
    let s = switch.map(|s| format!("switch = \"{s}\"\n")).unwrap_or_default();
    format!("[[route]]\npath = \"/api/chat\"\nowner = \"{owner}\"\n{s}{m}\n")
}

fn moved(t: &Path) {
    put(t, "core/server/rust-chat-turn.cjs", MODULE);
    put(t, "core/server/index.cjs", INDEX);
    put(t, LIB, LIB_TURN);
    put(t, ROUTES, &row("rust", Some("\"POST\""), None));
}

#[test]
fn the_chat_turn_pair() {
    let dir = tempfile::tempdir().expect("tempdir");
    let t = dir.path();
    assert_eq!(chat_turn_pairing(t), Ok(()));
    moved(t);
    assert_eq!(chat_turn_pairing(t), Ok(()));
    put(t, ROUTES, &row("rust", Some("\"POST\""), Some("NOEVIA_X")));
    assert_eq!(
        chat_turn_pairing(t),
        Err(format!("{TURN_OWNERSHIP}: Rust's /api/chat must be POST alone, with no switch, and one row"))
    );
    put(t, ROUTES, &format!("{}{}", row("node", None, None), row("node", None, None)));
    assert!(chat_turn_pairing(t).is_err_and(|m| m.contains("one row")));
    put(t, ROUTES, &row("node", None, None));
    assert_eq!(
        chat_turn_pairing(t),
        Err(format!("{TURN_OWNERSHIP}: the rust-chat-turn capability and routes.toml's /api/chat owner must move together"))
    );
    // An unreadable table is left to the switch check.
    put(t, ROUTES, "[[route]]\npath = \"/a\\\\b\"\nowner = \"rust\"\n");
    assert_eq!(chat_turn_pairing(t), Ok(()));
    moved(t);
    put(t, "core/server/index.cjs", &format!("// {INDEX}"));
    assert_eq!(
        chat_turn_pairing(t),
        Err(format!("{TURN}: the Rust front owns POST /api/chat but Core does not refuse it (a double answer)"))
    );
    // Core refusing beside a Node front.
    moved(t);
    put(t, LIB, "pub const FEATURES: &[&str] = &[];\n");
    put(t, ROUTES, "");
    assert!(chat_turn_pairing(t).is_err_and(|m| m.starts_with(&format!("{TURN}: Core refuses the public POST /api/chat"))));
}

#[test]
fn the_step_follows_the_feature_pairing() {
    let names: Vec<&str> = order::ORDER.iter().map(|s| s.name).collect();
    let at = |n: &str| names.iter().position(|s| *s == n).expect("step");
    assert_eq!(at("feature") + 1, at("chat-turn"));
    assert_eq!(at("chat-turn") + 1, at("model-reads"));
}

fn required() -> bool {
    ["CHAT_TURN_ORACLE_REQUIRED", "RELEASE_ASSEMBLE_ORACLES_REQUIRED"]
        .iter()
        .any(|k| std::env::var(k).is_ok_and(|v| v == "1"))
}

fn skip(what: &str) {
    assert!(!required(), "{what} (required by the environment)");
    common::skip(what);
}

fn function_text(script: &str, name: &str) -> String {
    let head = format!("\n{name}() {{");
    let at = script.find(&head).unwrap_or_else(|| panic!("{name} in the script")) + 1;
    let rest = &script[at..];
    let first = rest.find('\n').expect("line");
    if rest[..first].trim_end().ends_with('}') {
        return format!("{}\n", &rest[..first]);
    }
    let end = rest.find("\n}\n").expect("function end") + 3;
    rest[..end].to_string()
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

#[test]
fn the_chat_turn_pairing_matches_the_shell() {
    let Ok(path) = std::env::var("ASSEMBLE_RELEASE_SH") else {
        return skip("chat turn oracle: ASSEMBLE_RELEASE_SH not set");
    };
    if !Command::new("bash").arg("-c").arg("true").status().is_ok_and(|s| s.success()) {
        return skip("chat turn oracle: bash missing");
    }
    let script = fs::read_to_string(&path).expect("read ASSEMBLE_RELEASE_SH");
    let start = script.find("\nct_core_refuses=0\n").expect("chat turn block") + 1;
    let len = script[start..].find("# The rest of the Diary routes").expect("block end");
    let blk = &script[start..start + len];
    let mut prims = String::new();
    for f in ["move_capability", "routes_toml", "code_has", "code_lines"] {
        prims.push_str(&function_text(&script, f));
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let prims_path = dir.path().join("prims.sh");
    fs::write(&prims_path, prims).expect("prims");
    let body = format!(
        "set -euo pipefail\ndie() {{ echo \"assemble-release: $*\" >&2; exit 1; }}\n. \"$0\"\ntree=\"$1\"\n{blk}echo PASS\n"
    );
    let mut rng = Rng(0x1f83_d9ab_fb41_bd6b);
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for round in 0..400 {
        let root = dir.path().join(format!("c{round}"));
        fs::create_dir_all(&root).expect("mkdir");
        moved(&root);
        for _ in 0..rng.below(3) {
            match rng.below(10) {
                0 => put(&root, "core/server/rust-chat-turn.cjs", &MODULE.replace("RUST_CHAT_TURN_OWNED", "X")),
                1 => put(&root, "core/server/rust-chat-turn.cjs", &MODULE.replace("function refuseOwned(", "const refuseOwned = (")),
                2 => put(&root, "core/server/index.cjs", &format!("// {INDEX}")),
                3 => put(&root, "core/server/index.cjs", "if (require(\"./rust-chat-turn.cjs\").refuseOwned(req, res)) return;\n"),
                4 => put(&root, LIB, "pub const FEATURES: &[&str] = &[];\n"),
                5 => put(&root, ROUTES, &row(["node", "rust"][rng.below(2)], [None, Some("\"POST\""), Some("\"GET\", \"POST\"")][rng.below(3)], [None, Some("S")][rng.below(2)])),
                6 => put(&root, ROUTES, &row("rust", Some("\"POST\""), None).repeat(2)),
                7 => put(&root, ROUTES, "[[route]]\npath = \"/a\\\\b\"\nowner = \"rust\"\n"),
                8 => {
                    let _ = fs::remove_file(root.join(ROUTES));
                }
                _ => {
                    let _ = fs::remove_file(root.join("core/server/rust-chat-turn.cjs"));
                }
            }
        }
        let out = Command::new("bash")
            .env("LC_ALL", "C")
            .arg("-c")
            .arg(&body)
            .arg(&prims_path)
            .arg(&root)
            .output()
            .expect("bash runs");
        let stderr = String::from_utf8_lossy(&out.stderr);
        let shell = if out.status.success() {
            String::from_utf8_lossy(&out.stdout).trim_end().to_string()
        } else {
            stderr.lines().last().unwrap_or_default().to_string()
        };
        let rust = match chat_turn_pairing(&root) {
            Ok(()) => "PASS".to_string(),
            Err(m) => format!("assemble-release: {m}"),
        };
        assert_eq!(shell, rust, "tree {}", root.display());
        *seen.entry(shell).or_default() += 1;
    }
    for (v, n) in &seen {
        println!("COUNTS chat_turn_pairing {n} x {v}");
    }
    assert!(seen.contains_key("PASS") && seen.len() >= 5, "verdicts reached: {seen:?}");
}
