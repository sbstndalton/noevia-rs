//! The model downloads read pairing and the chat move pairings (council p25) on assembled trees, and against
//! the shell they port, read verbatim from `$ASSEMBLE_RELEASE_SH` (noevia's deploy/tools/assemble-release.sh):
//! (1) the downloads block (`mdr_core=""; mdr_rs=""` to the preset read pairing) with the script's
//! `move_capability`, `routes_toml`, `code_has`, `code_lines`, `core_requires` and `mdr_residual_core`, the
//! Rust side given the script's own residual `node -e` probe; (2) the chat move block (from
//! `if rust_owns_chat_move` to its `fi`) with the script's move helpers, for both chat mirror verdicts.
//!
//! Without `ASSEMBLE_RELEASE_SH`, bash or node the comparison is skipped (a failure under
//! `MOVE_DOWNLOADS_ORACLE_REQUIRED=1` or `RELEASE_ASSEMBLE_ORACLES_REQUIRED=1`). `MOVE_DOWNLOADS_ROUNDS` sets
//! the number of generated trees per block (default 400).
#![cfg(unix)]
#![allow(clippy::expect_used, clippy::indexing_slicing, clippy::panic)]

mod common;

use release_assemble::chat_move_pairing::{chat_move_pairing, MOVE_CAPABILITY, MOVE_CONTRADICTION, MOVE_POST};
use release_assemble::downloads_pairing::{model_downloads_pairing, model_downloads_pairing_with, DOWNLOADS};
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

fn features(items: &[&str]) -> String {
    let body: String = items.iter().map(|l| format!("    \"{l}\",\n")).collect();
    format!("//! front\npub const FEATURES: &[&str] = &[\n{body}];\n")
}

fn row(path: &str, owner: &str, methods: Option<&str>) -> String {
    let m = methods.map(|m| format!("methods = [{m}]\n")).unwrap_or_default();
    format!("[[route]]\npath = \"{path}\"\nowner = \"{owner}\"\n{m}\n")
}

fn js_marker(name: &str, value: &str) -> String {
    format!("'use strict';\nconst {name} = '{value}';\nmodule.exports = {{ {name} }};\n")
}

fn rs_marker(name: &str, value: &str) -> String {
    format!("pub const {name}: &str = \"{value}\";\n")
}

// ---- model downloads read ----

const DL_INDEX: &str = "'use strict';
const downloadsRead = require('./rust-model-downloads-read.cjs');
const STORE_SECRET = String(process.env.NOEVIA_PROJECT_STORE_TOKEN || '');
const modelDownloadsFacts = createModelDownloadsFacts({
  secret: STORE_SECRET,
});
if (p === '/api/models/downloads/facts') return modelDownloadsFacts(req, res);
";
const DL_OWNED: &str = "'use strict';\nconst OWNED_ROUTES = Object.freeze(new Set(['GET /api/models/downloads']));\nmodule.exports = { OWNED_ROUTES };\n";
const DL_LEGACY: &str = "function route(p, req, res) {\n  if (p === '/api/models/downloads' && req.method !== 'GET') {\n    return legacy(req, res);\n  }\n}\n";
const DL_RESIDUAL: &str = "'use strict';
function refuseOwned(req, res, ctx) {
  const u = ctx.parseRequestUrl(req);
  if (u.pathname === '/api/models/downloads' && req.method !== 'GET') { ctx.json(res, 409, { error: 'x' }); return true; }
  return false;
}
module.exports = { refuseOwned };
";

fn downloads_moved(t: &Path) {
    put(t, "core/server/index.cjs", DL_INDEX);
    put(t, LIB, &features(&["rust-model-downloads-read"]));
    put(t, ROUTES, &row("/api/models/downloads", "rust", Some("\"GET\"")));
    put(t, "core/server/rust-model-downloads-read.cjs", DL_OWNED);
    put(t, "core/server/routes/models.cjs", DL_LEGACY);
    put(t, "core/server/rust-model-downloads-read-facts.cjs", "module.exports = {};\n");
}

#[test]
fn downloads_pairs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let t = dir.path();
    assert_eq!(model_downloads_pairing(t), Ok(()));
    // Not moved: a Rust row of the path is refused all the same.
    put(t, ROUTES, &row("/api/models/downloads", "rust", Some("\"GET\"")));
    assert_eq!(
        model_downloads_pairing(t),
        Err(format!("{DOWNLOADS}: GET only; other methods stay Node"))
    );
    put(t, ROUTES, &row("/api/models/downloads", "node", None));
    assert_eq!(model_downloads_pairing(t), Ok(()));

    downloads_moved(t);
    assert_eq!(model_downloads_pairing(t), Ok(()));
    put(t, ROUTES, &row("/api/models/downloads", "rust", Some("\"GET\", \"POST\"")));
    assert_eq!(
        model_downloads_pairing(t),
        Err(format!("{DOWNLOADS}: GET only; other methods stay Node"))
    );
    put(t, ROUTES, "");
    assert_eq!(model_downloads_pairing(t), Err(format!("{DOWNLOADS}: incomplete route ownership")));
    put(t, ROUTES, &row("/api/models/downloads", "rust", Some("\"GET\"")).repeat(2));
    assert_eq!(model_downloads_pairing(t), Err(format!("{DOWNLOADS}: incomplete route ownership")));
    downloads_moved(t);
    put(t, "core/server/rust-model-downloads-read.cjs", &DL_OWNED.replace("]));", "], ));"));
    assert_eq!(model_downloads_pairing(t), Err(format!("{DOWNLOADS}: Core must refuse exactly this GET")));
    downloads_moved(t);
    fs::remove_file(t.join("core/server/rust-model-downloads-read-facts.cjs")).expect("rm");
    assert_eq!(model_downloads_pairing(t), Err(format!("{DOWNLOADS}: missing facts bridge")));
    downloads_moved(t);
    put(t, "core/server/index.cjs", &DL_INDEX.replace("if (p ===", "// if (p ==="));
    assert_eq!(model_downloads_pairing(t), Err(format!("{DOWNLOADS}: missing facts bridge mount")));
    put(t, "core/server/index.cjs", &DL_INDEX.replace("  secret: STORE_SECRET,\n", "\n\n\n  secret: STORE_SECRET,\n"));
    assert_eq!(
        model_downloads_pairing(t),
        Err(format!("{DOWNLOADS}: facts bridge needs the front captured secret"))
    );
    put(t, "core/server/index.cjs", &DL_INDEX.replace("|| ''", "|| 'x'"));
    assert_eq!(
        model_downloads_pairing(t),
        Err(format!("{DOWNLOADS}: facts bridge needs the front captured secret"))
    );
}

#[test]
fn the_residual_fallback_is_the_probes_answer() {
    let dir = tempfile::tempdir().expect("tempdir");
    let t = dir.path();
    downloads_moved(t);
    fs::remove_file(t.join("core/server/routes/models.cjs")).expect("rm");
    let legacy = Err(format!("{DOWNLOADS}: Core must retain only the legacy methods"));
    assert_eq!(model_downloads_pairing(t), legacy);
    // Core requiring the residual module and a probe that answers yes keep the legacy methods.
    put(t, "core/server/index.cjs", &format!("{DL_INDEX}const residual = require('./rust-residual-fallbacks.cjs');\n"));
    put(t, "core/server/rust-residual-fallbacks.cjs", DL_RESIDUAL);
    assert_eq!(model_downloads_pairing_with(t, &|_| true), Ok(()));
    // Without node the port answers no: stricter than the script.
    assert_eq!(model_downloads_pairing(t), legacy);
    // A models.cjs that still names the path in code is not the residual's case.
    put(t, "core/server/routes/models.cjs", "const p = '/api/models/downloads';\n");
    assert_eq!(model_downloads_pairing_with(t, &|_| true), legacy);
    // ... but a comment does not count.
    put(t, "core/server/routes/models.cjs", "// '/api/models/downloads'\n");
    assert_eq!(model_downloads_pairing_with(t, &|_| true), Ok(()));
}

// ---- chat move ----

const MOVE_ROWS_CORE: &str = "'use strict';\nconst OWNED_ROUTES = Object.freeze(new Set([\n  'POST /api/chats/{chatId}/move',\n]));\nconst CHAT_MOVE_PUBLIC_OWNER = 'rust';\nmodule.exports = { OWNED_ROUTES, CHAT_MOVE_PUBLIC_OWNER };\n";

fn move_whole(t: &Path) {
    put(t, ROUTES, &row("/api/chats/{chatId}/move", "rust", Some("\"POST\"")));
    put(t, "core/server/rust-projects.cjs", MOVE_ROWS_CORE);
    put(t, "rs/crates/server-projects/src/chat_move.rs", &rs_marker("MOVE_MARKER", "noevia-chat-move-foundation/1"));
    put(t, "rs/crates/server-projects/src/journal.rs", &rs_marker("CHAT_MOVE_JOURNAL_MARKER", "noevia-chat-move-journal/1"));
    put(t, LIB, &features(&["start-id"]));
    put(t, "core/server/project-store-client.cjs", &js_marker("CHAT_MOVE_CLIENT_MARKER", "noevia-chat-move-client/1"));
    put(t, "core/server/chat.cjs", &js_marker("CHAT_MOVE_ENFORCEMENT_MARKER", "noevia-chat-move-enforcement/1"));
    put(
        t,
        "core/server/chat-change-journal.cjs",
        "'use strict';\nconst CHAT_MOVE_READER_MARKER = 'noevia-chat-move-reader/1';\nconst R = 'noevia-chat-change-journal-reader/1';\nmodule.exports = { CHAT_MOVE_READER_MARKER };\n",
    );
    put(t, "rs/bins/noevia-server/src/changes.rs", "const OP: &str = \"/v1/changes/read\";\n");
}

#[test]
fn chat_move_pairs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let t = dir.path();
    // No routes.toml: the block is not entered.
    put(t, "core/server/rust-projects.cjs", MOVE_ROWS_CORE);
    assert_eq!(chat_move_pairing(t, false), Ok(()));
    move_whole(t);
    assert_eq!(chat_move_pairing(t, false), Ok(()));
    // Half the stack.
    fs::remove_file(t.join("rs/crates/server-projects/src/journal.rs")).expect("rm");
    assert_eq!(
        chat_move_pairing(t, false),
        Err(format!("{MOVE_CAPABILITY}: Rust needs canonical foundation, live/recovery journal and shared start support"))
    );
    move_whole(t);
    fs::remove_file(t.join("rs/bins/noevia-server/src/changes.rs")).expect("rm");
    assert_eq!(
        chat_move_pairing(t, false),
        Err(format!("{MOVE_CAPABILITY}: Node needs exported client, final-dispatch enforcement and move journal reader"))
    );
    // A link inside rs/bins is not followed by grep -r.
    put(t, "elsewhere/changes.rs", "const OP: &str = \"/v1/changes/read\";\n");
    std::os::unix::fs::symlink(t.join("elsewhere/changes.rs"), t.join("rs/bins/noevia-server/src/link.rs")).expect("ln");
    assert!(chat_move_pairing(t, false).is_err());
    move_whole(t);
    // Paired: the front reads the move events, so no legacy reader is needed.
    put(t, "core/server/chat-change-journal.cjs", "'use strict';\n");
    assert!(chat_move_pairing(t, false).is_err());
    assert_eq!(chat_move_pairing(t, true), Ok(()));
    move_whole(t);
    put(t, ROUTES, &row("/api/chats/{chatId}/move", "rust", None));
    assert_eq!(
        chat_move_pairing(t, false),
        Err(format!("{MOVE_POST}: non-POST move ownership/refusal would remove its existing fallback"))
    );
    move_whole(t);
    put(t, "core/server/routes/chat-lists.cjs", "async function chatMoveRoute(req, res) {}\nmodule.exports = { chatMoveRoute };\n");
    assert_eq!(
        chat_move_pairing(t, false),
        Err(format!("{MOVE_CONTRADICTION}: declared rust retains an exported Node move handler"))
    );
    // Declared node with the handler and no native POST.
    put(t, ROUTES, "");
    put(
        t,
        "core/server/rust-projects.cjs",
        "'use strict';\nconst CHAT_MOVE_PUBLIC_OWNER = 'node';\nmodule.exports = { CHAT_MOVE_PUBLIC_OWNER };\n",
    );
    assert_eq!(chat_move_pairing(t, false), Ok(()));
    put(
        t,
        "core/server/rust-projects.cjs",
        "'use strict';\nconst CHAT_MOVE_PUBLIC_OWNER = 'nodes';\nmodule.exports = { CHAT_MOVE_PUBLIC_OWNER };\n",
    );
    assert_eq!(
        chat_move_pairing(t, false),
        Err(format!("{MOVE_CAPABILITY}: missing, unknown or unexported CHAT_MOVE_PUBLIC_OWNER declaration"))
    );
}

#[test]
fn the_new_steps_sit_where_the_script_runs_them() {
    let names: Vec<&str> = order::ORDER.iter().map(|s| s.name).collect();
    let at = |n: &str| names.iter().position(|s| *s == n).expect("step");
    assert_eq!(at("model-assignments") + 1, at("model-downloads"));
    assert_eq!(at("model-downloads") + 1, at("preset-read"));
    assert_eq!(at("web-address") + 1, at("chat-move"));
    assert_eq!(at("chat-move") + 1, at("residual"));
    assert!(at("chat-mirror") < at("chat-move"));
}

// ---- the shell oracles ----

fn required() -> bool {
    ["MOVE_DOWNLOADS_ORACLE_REQUIRED", "RELEASE_ASSEMBLE_ORACLES_REQUIRED"]
        .iter()
        .any(|k| std::env::var(k).is_ok_and(|v| v == "1"))
}

fn skip(what: &str) {
    assert!(!required(), "{what} (required by the environment)");
    common::skip(what);
}

fn tool(name: &str) -> bool {
    Command::new(name).arg("--version").output().is_ok_and(|o| o.status.success())
}

fn script() -> Option<String> {
    let Ok(path) = std::env::var("ASSEMBLE_RELEASE_SH") else {
        skip("move/downloads oracle: ASSEMBLE_RELEASE_SH not set");
        return None;
    };
    if !tool("bash") || !tool("node") {
        skip("move/downloads oracle: bash or node missing");
        return None;
    }
    Some(fs::read_to_string(&path).expect("read ASSEMBLE_RELEASE_SH"))
}

/// `NAME() {` up to the first line that is exactly `}` (or the one-line form).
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

fn between(script: &str, from: &str, to: &str) -> String {
    let start = script.find(from).unwrap_or_else(|| panic!("{from:?} in the script"));
    let len = script[start..].find(to).unwrap_or_else(|| panic!("{to:?} after {from:?}"));
    script[start..start + len].to_string()
}

fn rounds() -> usize {
    std::env::var("MOVE_DOWNLOADS_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(400)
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
    fn chance(&mut self, of: usize) -> bool {
        self.below(of) == 0
    }
}

/// Runs `body` (with `prims` sourced) on `root`; the verdict as the Rust side spells it.
fn shell(body: &str, prims: &Path, root: &Path, extra: &str) -> String {
    let out = Command::new("bash")
        .env("LC_ALL", "C")
        .arg("-c")
        .arg(body)
        .arg(prims)
        .arg(root)
        .arg(extra)
        .output()
        .expect("bash runs");
    let stderr = String::from_utf8_lossy(&out.stderr);
    let last = stderr.lines().last().unwrap_or_default().to_string();
    if out.status.success() {
        String::from_utf8_lossy(&out.stdout).trim_end().to_string()
    } else if out.status.code() == Some(1) && last.starts_with("assemble-release: ") {
        last
    } else {
        format!("ABORT {} {stderr}", out.status.code().unwrap_or(-1))
    }
}

fn verdict(r: Result<(), String>) -> String {
    match r {
        Ok(()) => "PASS".into(),
        Err(m) => format!("assemble-release: {m}"),
    }
}

fn generate_downloads(rng: &mut Rng, root: &Path) {
    let mut index = String::from("'use strict';\n");
    if !rng.chance(4) {
        index.push_str("const downloadsRead = require('./rust-model-downloads-read.cjs');\n");
    }
    if rng.chance(2) {
        index.push_str("const residual = require('./rust-residual-fallbacks.cjs');\n");
    }
    if !rng.chance(6) {
        index.push_str("const STORE_SECRET = String(process.env.NOEVIA_PROJECT_STORE_TOKEN || '');\n");
    }
    match rng.below(6) {
        0 => {}
        1 => index.push_str("const modelDownloadsFacts = createModelDownloadsFacts({\n\n\n\n  secret: STORE_SECRET,\n});\n"),
        _ => index.push_str("const modelDownloadsFacts = createModelDownloadsFacts({\n  secret: STORE_SECRET,\n});\n"),
    }
    if !rng.chance(6) {
        index.push_str("if (p === '/x') return modelDownloadsFacts(req, res);\n");
    }
    put(root, "core/server/index.cjs", &index);
    if !rng.chance(4) {
        put(root, LIB, &features(&["rust-x", "rust-model-downloads-read"]));
    }
    if !rng.chance(8) {
        let rows = match rng.below(8) {
            0 => String::new(),
            1 => row("/api/models/downloads", "node", None),
            2 => row("/api/models/downloads", "rust", Some("\"GET\", \"POST\"")),
            3 => row("/api/models/downloads", "rust", Some("\"GET\"")).repeat(2),
            4 => row("/api/models/downloads", "rust", None),
            5 => "[[route]]\npath = \"/a\\\\b\"\nowner = \"rust\"\n".to_string(),
            _ => row("/api/models/downloads", "rust", Some("\"GET\"")),
        };
        put(root, ROUTES, &format!("{}{rows}", row("/api/other", "rust", None)));
    }
    match rng.below(5) {
        0 => {}
        1 => put(root, "core/server/rust-model-downloads-read.cjs", "// const OWNED_ROUTES = Object.freeze(new Set(['GET /api/models/downloads']));\n"),
        _ => put(root, "core/server/rust-model-downloads-read.cjs", DL_OWNED),
    }
    match rng.below(5) {
        0 => {}
        1 => put(root, "core/server/routes/models.cjs", "const p = '/api/models/downloads';\n"),
        2 => put(root, "core/server/routes/models.cjs", "// '/api/models/downloads'\n"),
        _ => put(root, "core/server/routes/models.cjs", DL_LEGACY),
    }
    match rng.below(5) {
        0 | 1 => {}
        2 => put(root, "core/server/rust-residual-fallbacks.cjs", &DL_RESIDUAL.replace("&& req.method !== 'GET'", "")),
        3 => put(root, "core/server/rust-residual-fallbacks.cjs", "'use strict';\nmodule.exports = {};\n"),
        _ => put(root, "core/server/rust-residual-fallbacks.cjs", DL_RESIDUAL),
    }
    if !rng.chance(5) {
        put(root, "core/server/rust-model-downloads-read-facts.cjs", "module.exports = {};\n");
    }
}

#[test]
fn the_downloads_pairing_matches_the_shell() {
    let Some(script) = script() else {
        return;
    };
    let blk = between(&script, "mdr_core=\"\"; mdr_rs=\"\"\n", "# Preset GET moves as a pair.");
    assert!(blk.contains(&format!("die \"{DOWNLOADS}: ")));
    let residual = function_text(&script, "mdr_residual_core");
    // The script's own probe program, for the Rust side.
    let js = between(&residual, "node -e '", "' \"$tree/core/server/rust-residual-fallbacks.cjs\"")
        .trim_start_matches("node -e '")
        .to_string();
    let mut prims = String::new();
    for f in ["move_capability", "routes_toml", "code_has", "code_lines", "core_requires"] {
        prims.push_str(&function_text(&script, f));
    }
    prims.push_str(&residual);
    let dir = tempfile::tempdir().expect("tempdir");
    let prims_path = dir.path().join("prims.sh");
    fs::write(&prims_path, prims).expect("prims");
    let body = format!(
        "set -euo pipefail\ndie() {{ echo \"assemble-release: $*\" >&2; exit 1; }}\n. \"$0\"\ntree=\"$1\"\n{blk}echo PASS\n"
    );
    let probe = |file: &Path| {
        Command::new("node")
            .arg("-e")
            .arg(&js)
            .arg(file)
            .output()
            .is_ok_and(|o| o.stdout == b"yes")
    };
    let mut rng = Rng(0x3c6e_f372_fe94_f82b);
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for round in 0..rounds() {
        let root = dir.path().join(format!("d{round}"));
        fs::create_dir_all(&root).expect("mkdir");
        generate_downloads(&mut rng, &root);
        let sh = shell(&body, &prims_path, &root, "");
        let rs = verdict(model_downloads_pairing_with(&root, &probe));
        assert_eq!(sh, rs, "downloads tree {}", root.display());
        *seen.entry(sh).or_default() += 1;
    }
    for (v, n) in &seen {
        println!("COUNTS downloads_pairing {n} x {v}");
    }
    assert!(seen.contains_key("PASS") && seen.len() >= 6, "verdicts reached: {seen:?}");
}

fn generate_move(rng: &mut Rng, root: &Path) {
    let mut rows = String::new();
    match rng.below(6) {
        0 => {}
        1 => rows.push_str(&row("/api/chats/{chatId}/move", "rust", None)),
        2 => rows.push_str(&row("/api/chats/{chatId}/move", "rust", Some("\"GET\", \"POST\""))),
        3 => rows.push_str(&row("/api/chats/{chatId}/move", "node", Some("\"POST\""))),
        _ => rows.push_str(&row("/api/chats/{chatId}/move", "rust", Some("\"POST\""))),
    }
    rows.push_str(&row("/api/chats/{chatId}/context", "rust", None));
    put(root, ROUTES, &rows);
    let mut owned = Vec::new();
    if !rng.chance(3) {
        owned.push("  'POST /api/chats/{chatId}/move',\n");
    }
    if rng.chance(8) {
        owned.push("  'GET /api/chats/{id}/move',\n");
    }
    let owner = ["rust", "rust", "node", "other"][rng.below(4)];
    let exported = if rng.chance(8) { "OWNED_ROUTES" } else { "OWNED_ROUTES, CHAT_MOVE_PUBLIC_OWNER" };
    if !rng.chance(8) {
        put(
            root,
            "core/server/rust-projects.cjs",
            &format!(
                "'use strict';\nconst OWNED_ROUTES = Object.freeze(new Set([\n{}]));\nconst CHAT_MOVE_PUBLIC_OWNER = '{owner}';\nmodule.exports = {{ {exported} }};\n",
                owned.concat()
            ),
        );
    }
    let maybe = |rng: &mut Rng, rel: &str, text: String| {
        if !rng.chance(4) {
            put(root, rel, &text);
        }
    };
    maybe(rng, "rs/crates/server-projects/src/chat_move.rs", rs_marker("MOVE_MARKER", "noevia-chat-move-foundation/1"));
    maybe(rng, "rs/crates/server-projects/src/journal.rs", rs_marker("CHAT_MOVE_JOURNAL_MARKER", "noevia-chat-move-journal/1"));
    maybe(rng, LIB, features(&["rust-x", "start-id"]));
    maybe(rng, "core/server/project-store-client.cjs", js_marker("CHAT_MOVE_CLIENT_MARKER", "noevia-chat-move-client/1"));
    maybe(rng, "core/server/chat.cjs", js_marker("CHAT_MOVE_ENFORCEMENT_MARKER", "noevia-chat-move-enforcement/1"));
    let journal = match rng.below(4) {
        0 => "'use strict';\nconst R = 'noevia-chat-change-journal-reader/1';\n".to_string(),
        1 => js_marker("CHAT_MOVE_READER_MARKER", "noevia-chat-move-reader/1"),
        _ => "'use strict';\nconst CHAT_MOVE_READER_MARKER = 'noevia-chat-move-reader/1';\nconst R = 'noevia-chat-change-journal-reader/1';\nmodule.exports = { CHAT_MOVE_READER_MARKER };\n".to_string(),
    };
    maybe(rng, "core/server/chat-change-journal.cjs", journal);
    maybe(rng, "rs/bins/noevia-server/src/store/changes.rs", "const OP: &str = \"/v1/changes/read\";\n".to_string());
    if rng.chance(3) {
        put(root, "core/server/routes/chat-lists.cjs", "async function chatMoveRoute(req, res) {}\nmodule.exports = { chatMoveRoute };\n");
    }
}

#[test]
fn the_chat_move_pairing_matches_the_shell() {
    let Some(script) = script() else {
        return;
    };
    let blk = between(
        &script,
        "  if rust_owns_chat_move \"$routes_file\" || core_refuses_chat_move",
        "  # sbstndalton/noevia#2153: a core that builds brains",
    );
    assert!(blk.contains(&format!("die \"{MOVE_POST}: ")) && blk.contains(&format!("die \"{MOVE_CAPABILITY}: ")));
    let mut prims = String::new();
    for f in [
        "move_capability",
        "routes_toml",
        "project_routes_rs",
        "project_routes_core",
        "rs_serves_change_journal",
        "core_tails_change_journal_legacy",
        "core_tails_change_journal",
        "rust_owns_chat_move",
        "core_refuses_chat_move",
        "rs_move_foundation",
        "rs_move_start",
        "rs_move_journal",
        "core_move_client",
        "core_move_enforcement",
        "core_move_reader_legacy",
        "core_move_reader",
        "core_move_owner",
        "core_move_handler",
    ] {
        prims.push_str(&function_text(&script, f));
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let prims_path = dir.path().join("prims.sh");
    fs::write(&prims_path, prims).expect("prims");
    let body = format!(
        "set -euo pipefail\ndie() {{ echo \"assemble-release: $*\" >&2; exit 1; }}\n. \"$0\"\ntree=\"$1\"\nchat_mirror_paired=\"$2\"\nroutes_file=\"$tree/rs/contracts/http/routes.toml\"\n{blk}echo PASS\n"
    );
    let mut rng = Rng(0xa54f_f53a_5f1d_36f1);
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for round in 0..rounds() {
        let root = dir.path().join(format!("m{round}"));
        fs::create_dir_all(&root).expect("mkdir");
        generate_move(&mut rng, &root);
        let paired = rng.chance(3);
        let sh = shell(&body, &prims_path, &root, if paired { "rust" } else { "" });
        let rs = verdict(chat_move_pairing(&root, paired));
        assert_eq!(sh, rs, "chat move tree {} (paired {paired})", root.display());
        *seen.entry(sh).or_default() += 1;
    }
    for (v, n) in &seen {
        println!("COUNTS chat_move_pairing {n} x {v}");
    }
    assert!(seen.contains_key("PASS") && seen.len() >= 6, "verdicts reached: {seen:?}");
}
