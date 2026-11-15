//! The executor pairings (council p26) on assembled trees, their helpers, and against the shell they port:
//! the script's block from `code_body() {` to the model writes comment (`ex_front_files`, `ex_front_named`,
//! `ex_front_grep`, `ex_core_serves`, `ex_set_has` and both pairings), with its own `code_has` and the
//! node-backed `core_requires`, run by bash over generated trees, refusal text included.
//!
//! Without `ASSEMBLE_RELEASE_SH`, bash or node the comparison is skipped (a failure under
//! `EXECUTOR_ORACLE_REQUIRED=1` or `RELEASE_ASSEMBLE_ORACLES_REQUIRED=1`).
#![cfg(unix)]
#![allow(clippy::expect_used, clippy::indexing_slicing, clippy::panic, clippy::unwrap_used)]

mod common;

use release_assemble::executor_pairings::{
    bridge_literals, chat_executor_pairing, code_executor_pairing, core_serves, front_files, front_grep,
    front_named, sed_capture, set_has, CHAT, CODE,
};
use release_assemble::model_pairings::code_body;
use release_assemble::order;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

const CHAT_NATIVE: &str = "rs/bins/noevia-server/src/chat_native.rs";
const CHAT_RELAY: &str = "rs/bins/noevia-server/src/chat_relay.rs";
const PREPARED: &str = "rs/crates/chat-turn/src/prepared.rs";
const CODE_ROUTES: &str = "rs/bins/noevia-server/src/code_routes.rs";
const PIPELINE: &str = "rs/crates/code-pipeline/src/lib.rs";
const INDEX: &str = "core/server/index.cjs";
const CORE_CHAT: &str = "core/server/rust-chat-native.cjs";
const CORE_RELAY: &str = "core/server/chat-relay.cjs";
const CORE_CODE: &str = "core/server/rust-code-executor.cjs";
const CORE_CODE_RELAY: &str = "core/server/routes/code-relay.cjs";

const FRONT_CHAT: &str = r#"use crate::x;
pub const HANDOFF_HEADER: &str = "x-noevia-handoff";
const TURN: &str = "/internal/chat/turn";
const TOOL_USED: &str = "/internal/chat/native/tool-used";
const SKILLS: &str = "/internal/chat/skills/list";
"#;
const FRONT_RELAY: &str = r#"const RELAY: &str = "/internal/chat/relay";
#[cfg(test)]
#[allow(clippy::unwrap_used)]

mod tests {
    const ONLY_IN_A_TEST: &str = "/internal/chat/only-in-a-test";
}
"#;
const FRONT_PREPARED: &str = "pub const VERSION: f64 = 3.0;\n";
const FRONT_CODE: &str = r#"const ENGINE_PATH: &str = "/internal/code/engine";
pub const SWITCH: &str = "NOEVIA_CODE_EXECUTOR";
fn on(env: &Env) -> bool {
    env.get(SWITCH).as_deref() == Some("rust")
}
const RELAY: &str = "/internal/code/relay";
"#;
const FRONT_PIPELINE: &str = "pub fn role_endpoint(facts: &Facts) -> Option<String> {\n    None\n}\n";
const CORE_INDEX: &str = "'use strict';
const native = require('./rust-chat-native.cjs');
const codeEngineBridge = require('./rust-code-executor.cjs').bridge;
const facts = { role: codeRoleEndpoint };
function handle(req, res) {
  if (codeEngineBridge(req, res)) return;
}
";
const CORE_CHAT_SRC: &str = "'use strict';
const HANDOFF_HEADER = 'x-noevia-handoff';
const PREPARED_VERSION = 3;
const TURN = '/internal/chat/turn';
const PREFIX = '/internal/chat/native/';
const NATIVE_OPS = new Set([
  'tool-used',
  'usage',
]);
const SKILLS = '/internal/chat/skills/';
const SKILL_OPS = new Set(['list']);
";
const CORE_RELAY_SRC: &str = "const PATH = '/internal/chat/relay';\n";
const CORE_CODE_SRC: &str = "'use strict';
const PATH = '/internal/code/engine';
const frontOwnsCode = () => process.env.NOEVIA_CODE_EXECUTOR === 'rust';
function roleFacts(role) {
  return role;
}
";
const CORE_CODE_RELAY_SRC: &str = "router.post(\"/internal/code/relay\", relay);\n";

type Tree = BTreeMap<String, String>;

fn base() -> Tree {
    [
        (CHAT_NATIVE, FRONT_CHAT),
        (CHAT_RELAY, FRONT_RELAY),
        (PREPARED, FRONT_PREPARED),
        (CODE_ROUTES, FRONT_CODE),
        (PIPELINE, FRONT_PIPELINE),
        (INDEX, CORE_INDEX),
        (CORE_CHAT, CORE_CHAT_SRC),
        (CORE_RELAY, CORE_RELAY_SRC),
        (CORE_CODE, CORE_CODE_SRC),
        (CORE_CODE_RELAY, CORE_CODE_RELAY_SRC),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect()
}

fn write(root: &Path, tree: &Tree) {
    for (rel, text) in tree {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        fs::write(p, text).expect("write");
    }
}

fn edit(tree: &mut Tree, rel: &str, from: &str, to: &str) {
    let t = tree.get_mut(rel).expect("file in the tree");
    assert!(t.contains(from), "{rel} holds {from:?}");
    *t = t.replace(from, to);
}

fn verdict(root: &Path) -> Result<(), String> {
    chat_executor_pairing(root)?;
    code_executor_pairing(root)
}

/// Writes the tree into a fresh directory and answers both pairings.
fn answer(tree: &Tree) -> Result<(), String> {
    let dir = tempfile::tempdir().expect("tempdir");
    write(dir.path(), tree);
    verdict(dir.path())
}

#[test]
fn the_paired_tree_and_the_old_front_assemble() {
    assert_eq!(answer(&base()), Ok(()));
    // A front without either executor, beside the new Core.
    let mut t = base();
    t.remove(CHAT_NATIVE);
    t.remove(CODE_ROUTES);
    assert_eq!(answer(&t), Ok(()));
    // An empty tree.
    assert_eq!(answer(&Tree::new()), Ok(()));
}

#[test]
fn the_chat_executor_refusals() {
    let e = |t: &Tree| answer(t).expect_err("refused");
    let mut t = base();
    edit(&mut t, CHAT_NATIVE, "pub const HANDOFF_HEADER", "pub const HANDOFF_NAME");
    assert_eq!(e(&t), format!("{CHAT}: the Rust front's chat_native.rs names no HANDOFF_HEADER"));
    // An upper-case header is not captured either.
    let mut t = base();
    edit(&mut t, CHAT_NATIVE, "x-noevia-handoff", "X-Noevia");
    assert_eq!(e(&t), format!("{CHAT}: the Rust front's chat_native.rs names no HANDOFF_HEADER"));
    let mut t = base();
    edit(&mut t, INDEX, "const native = require", "// const native = require");
    assert_eq!(e(&t), format!("{CHAT}: the Rust front carries the native executor (chat_native.rs, NOEVIA_CHAT_EXECUTOR) but Core does not load server/rust-chat-native.cjs (no turn would ever be handed off)"));
    let mut t = base();
    t.remove(CORE_CHAT);
    assert!(e(&t).contains("Core does not load server/rust-chat-native.cjs"));
    let mut t = base();
    edit(&mut t, CORE_CHAT, "'x-noevia-handoff'", "'x-other'");
    assert_eq!(e(&t), format!("{CHAT}: the Rust front asks for the hand-off with x-noevia-handoff but Core's rust-chat-native.cjs reads another header (no turn would ever be handed off)"));
    let mut t = base();
    edit(&mut t, PREPARED, "3.0", "4.0");
    assert_eq!(e(&t), format!("{CHAT}: the Rust front reads prepared frames of version '4' but Core's rust-chat-native.cjs writes version '3'"));
    let mut t = base();
    t.remove(PREPARED);
    assert_eq!(e(&t), format!("{CHAT}: the Rust front reads prepared frames of version 'unreadable' but Core's rust-chat-native.cjs writes version '3'"));
    let mut t = base();
    edit(&mut t, CORE_CHAT, "const PREPARED_VERSION = 3;", "const PREPARED_VERSION = '3';");
    assert_eq!(e(&t), format!("{CHAT}: the Rust front reads prepared frames of version '3' but Core's rust-chat-native.cjs writes version 'unreadable'"));
    // `3` without `.0` is read the same.
    let mut t = base();
    edit(&mut t, PREPARED, "3.0", "3");
    assert_eq!(answer(&t), Ok(()));
    let mut t = base();
    for p in ["\"/internal/chat/turn\"", "\"/internal/chat/native/tool-used\"", "\"/internal/chat/skills/list\""] {
        edit(&mut t, CHAT_NATIVE, p, "\"/v1/x\"");
    }
    assert_eq!(e(&t), format!("{CHAT}: the Rust front's chat_native.rs names no /internal/chat bridge path"));
    let mut t = base();
    edit(&mut t, CHAT_NATIVE, "/internal/chat/turn", "/internal/chat/Turn_X");
    assert_eq!(e(&t), format!("{CHAT}: the Rust front's chat_native.rs names a bridge path this guard cannot read: /internal/chat/Turn_X"));
    let mut t = base();
    edit(&mut t, CHAT_NATIVE, "/internal/chat/turn", "/internal/chat/a/b/c");
    assert!(e(&t).ends_with("cannot read: /internal/chat/a/b/c"));
    let mut t = base();
    edit(&mut t, CORE_CHAT, "  'tool-used',\n", "");
    assert_eq!(e(&t), format!("{CHAT}: the Rust front's executor calls /internal/chat/native/tool-used but Core's rust-chat-native.cjs does not serve it (a Core from before the bridge: the call would answer 404)"));
    // The op must be in its own prefix's list.
    let mut t = base();
    edit(&mut t, CHAT_NATIVE, "/internal/chat/skills/list", "/internal/chat/skills/usage");
    assert!(e(&t).contains("calls /internal/chat/skills/usage but Core's rust-chat-native.cjs does not serve it"));
    // A prefix without an op list.
    let mut t = base();
    edit(&mut t, CHAT_NATIVE, "/internal/chat/turn", "/internal/chat/other/list");
    assert!(e(&t).contains("calls /internal/chat/other/list but Core's"));
    // The prefix itself must be quoted in Core.
    let mut t = base();
    edit(&mut t, CORE_CHAT, "const PREFIX = '/internal/chat/native/';", "const PREFIX = `/internal/chat/native/`;");
    assert!(e(&t).contains("calls /internal/chat/native/tool-used but"));
    // A whole path literal serves an op path without the list.
    let mut t = base();
    edit(&mut t, CORE_CHAT, "  'tool-used',\n", "");
    edit(&mut t, CORE_CHAT, "'use strict';\n", "'use strict';\nconst T = '/internal/chat/native/tool-used';\n");
    assert_eq!(answer(&t), Ok(()));
    // A sibling module's bridge.
    let mut t = base();
    t.remove(CORE_RELAY);
    assert_eq!(e(&t), format!("{CHAT}: the Rust front calls /internal/chat/relay (bins/noevia-server/src/chat_relay.rs) but no Core server module serves it (a Core from before the bridge: the call would answer 404)"));
    // Served only by a test or a fixture: not served.
    for rel in ["core/server/chat-relay.test.cjs", "core/server/fixtures/relay.cjs"] {
        let mut t = base();
        t.remove(CORE_RELAY);
        t.insert(rel.to_string(), CORE_RELAY_SRC.to_string());
        assert!(e(&t).contains("calls /internal/chat/relay"), "{rel}");
    }
    // Served in a comment: not served.
    let mut t = base();
    edit(&mut t, CORE_RELAY, "const PATH", "// const PATH");
    assert!(e(&t).contains("calls /internal/chat/relay"));
    // Double quotes and a second-level module serve.
    let mut t = base();
    t.remove(CORE_RELAY);
    t.insert("core/server/routes/relay.cjs".to_string(), "x(\"/internal/chat/relay\");\n".to_string());
    assert_eq!(answer(&t), Ok(()));
}

#[test]
fn the_chat_executor_moved() {
    let mut t = base();
    t.remove(CHAT_NATIVE);
    assert_eq!(answer(&t), Ok(()));
    t.insert("rs/crates/chat-exec/src/config.rs".to_string(), "pub const S: &str = \"NOEVIA_CHAT_EXECUTOR\";\n".to_string());
    assert_eq!(
        answer(&t),
        Err(format!("{CHAT}: the Rust front names NOEVIA_CHAT_EXECUTOR but has no bins/noevia-server/src/chat_native.rs (the executor moved: update this guard)"))
    );
    // A test file or another binary naming it is not the front.
    for rel in [
        "rs/crates/chat-exec/src/tests.rs",
        "rs/crates/chat-exec/src/a/tests/b.rs",
        "rs/crates/chat-exec/tests/it.rs",
        "rs/bins/other/src/main.rs",
        "rs/bins/noevia-server/src/config.txt",
    ] {
        let mut t = base();
        t.remove(CHAT_NATIVE);
        t.insert(rel.to_string(), "NOEVIA_CHAT_EXECUTOR\n".to_string());
        assert_eq!(answer(&t), Ok(()), "{rel}");
    }
    // A comment names it too (grep -F of the whole file).
    let mut t = base();
    t.remove(CHAT_NATIVE);
    t.insert("rs/bins/noevia-server/src/lib.rs".to_string(), "// NOEVIA_CHAT_EXECUTOR\n".to_string());
    assert!(answer(&t).is_err_and(|m| m.contains("names NOEVIA_CHAT_EXECUTOR")));
}

#[test]
fn the_code_executor_refusals() {
    let e = |t: &Tree| answer(t).expect_err("refused");
    let mut t = base();
    edit(&mut t, CODE_ROUTES, "const ENGINE_PATH: &str = \"/internal/code/engine\";", "const ENGINE_PATH: &str = \"/v1/engine\";");
    assert_eq!(e(&t), format!("{CODE}: the Rust front's code_routes.rs names no ENGINE_PATH"));
    let mut t = base();
    edit(&mut t, INDEX, "const codeEngineBridge = require('./rust-code-executor.cjs')", "const codeEngineBridge = require('./other.cjs')");
    assert_eq!(e(&t), format!("{CODE}: the Rust front runs Code tasks (code_routes.rs, NOEVIA_CODE_EXECUTOR=rust) but Core does not load server/rust-code-executor.cjs (no engine facts: every start would fail)"));
    let mut t = base();
    t.remove(CORE_CODE);
    assert!(e(&t).contains("Core does not load server/rust-code-executor.cjs"));
    let mut t = base();
    edit(&mut t, CORE_CODE, "const PATH = '/internal/code/engine';", "const PATH = '/internal/code/facts';");
    assert_eq!(e(&t), format!("{CODE}: the Rust front asks for engine facts at /internal/code/engine but Core's rust-code-executor.cjs serves another path"));
    let mut t = base();
    edit(&mut t, INDEX, "if (codeEngineBridge(req, res)) return;", "if (codeEngineBridge(req)) return;");
    assert_eq!(e(&t), format!("{CODE}: Core's index.cjs does not mount the engine facts bridge the Rust front asks"));
    let switch = format!("{CODE}: the Rust front's NOEVIA_CODE_EXECUTOR=rust and Core's frontOwnsCode do not read the same switch value (Code tasks would run in both, or in neither)");
    let mut t = base();
    edit(&mut t, CODE_ROUTES, "\"NOEVIA_CODE_EXECUTOR\"", "\"NOEVIA_CODE\"");
    assert_eq!(e(&t), switch);
    let mut t = base();
    edit(&mut t, CODE_ROUTES, "Some(\"rust\")", "Some(\"1\")");
    assert_eq!(e(&t), switch);
    let mut t = base();
    edit(&mut t, CORE_CODE, "=== 'rust'", "=== 'on'");
    assert_eq!(e(&t), switch);
    let mut t = base();
    edit(&mut t, CORE_CODE, "NOEVIA_CODE_EXECUTOR === 'rust'", "NOEVIA_CODE_EXECUTOR\t===  'rust'");
    assert_eq!(answer(&t), Ok(()));
    let mut t = base();
    t.remove(CORE_CODE_RELAY);
    assert_eq!(e(&t), format!("{CODE}: the Rust front calls /internal/code/relay (bins/noevia-server/src/code_routes.rs) but no Core server module serves it (a Core from before the bridge: the call would answer 404)"));
    // A crate's literal is a front call too.
    let mut t = base();
    edit(&mut t, PIPELINE, "None", "Some(\"/internal/code/review\".into())");
    assert_eq!(e(&t), format!("{CODE}: the Rust front calls /internal/code/review (crates/code-pipeline/src/lib.rs) but no Core server module serves it (a Core from before the bridge: the call would answer 404)"));
    let role = format!("{CODE}: the Rust front's Planner pipeline and review gate (role_endpoint) need the role engine's endpoint in Core's engine facts but Core has no roleFacts (a Core from before noevia-core#378: every Planner start is refused)");
    let mut t = base();
    edit(&mut t, CORE_CODE, "function roleFacts(", "const roleFacts = (");
    assert_eq!(e(&t), role);
    let mut t = base();
    edit(&mut t, INDEX, "role: codeRoleEndpoint", "role: endpoint");
    assert_eq!(e(&t), role);
    // Without role_endpoint in the front, no roleFacts is needed.
    let mut t = base();
    edit(&mut t, PIPELINE, "fn role_endpoint(", "fn role_endpoints(");
    edit(&mut t, CORE_CODE, "function roleFacts(", "const roleFacts = (");
    assert_eq!(answer(&t), Ok(()));
    // An indented `pub(crate) fn role_endpoint` counts; one in a test module does not.
    let mut t = base();
    edit(&mut t, PIPELINE, "pub fn role_endpoint", "    pub(crate) fn role_endpoint");
    edit(&mut t, CORE_CODE, "function roleFacts(", "const roleFacts = (");
    assert_eq!(e(&t), role);
    let mut t = base();
    t.insert(PIPELINE.to_string(), format!("pub fn x() {{}}\n#[cfg(test)]\nmod tests {{\n{FRONT_PIPELINE}}}\n"));
    edit(&mut t, CORE_CODE, "function roleFacts(", "const roleFacts = (");
    assert_eq!(answer(&t), Ok(()));
}

#[test]
fn the_code_executor_moved() {
    let mut t = base();
    t.remove(CODE_ROUTES);
    assert_eq!(answer(&t), Ok(()));
    t.insert("rs/bins/noevia-server/src/config.rs".to_string(), "NOEVIA_CODE_EXECUTOR\n".to_string());
    assert_eq!(
        answer(&t),
        Err(format!("{CODE}: the Rust front names NOEVIA_CODE_EXECUTOR but has no bins/noevia-server/src/code_routes.rs (the executor moved: update this guard)"))
    );
}

#[test]
fn a_two_line_capture_is_two_patterns() {
    // Two HANDOFF_HEADER lines: sed prints both, and code_has reads them as two patterns, so Core naming
    // either one passes (the script's reading, kept).
    let mut t = base();
    edit(&mut t, CHAT_NATIVE, "use crate::x;\n", "use crate::x;\npub const HANDOFF_HEADER: &str = \"x-second\";\n");
    assert_eq!(answer(&t), Ok(()));
    edit(&mut t, CORE_CHAT, "'x-noevia-handoff'", "'x-third'");
    assert_eq!(
        answer(&t),
        Err(format!("{CHAT}: the Rust front asks for the hand-off with x-second\nx-noevia-handoff but Core's rust-chat-native.cjs reads another header (no turn would ever be handed off)"))
    );
    // Two ENGINE_PATH lines: Core's PATH matches the first pattern, and the path is never one literal, so
    // each literal is checked as a bridge: the engine path is served (Core's PATH), the second is not.
    let mut t = base();
    edit(&mut t, CODE_ROUTES, "pub const SWITCH", "const ENGINE_PATH: &str = \"/internal/code/engine\";\npub const SWITCH");
    assert_eq!(answer(&t), Ok(()));
    let mut t = base();
    edit(&mut t, CODE_ROUTES, "pub const SWITCH", "const ENGINE_PATH: &str = \"/internal/code/other\";\npub const SWITCH");
    assert_eq!(
        answer(&t),
        Err(format!("{CODE}: the Rust front calls /internal/code/other (bins/noevia-server/src/code_routes.rs) but no Core server module serves it (a Core from before the bridge: the call would answer 404)"))
    );
}

#[test]
fn the_steps_follow_the_autotune_pairing() {
    let at = |n: &str| order::ORDER.iter().position(|s| s.name == n).expect("step");
    assert_eq!(at("autotune") + 1, at("chat-executor"));
    assert_eq!(at("chat-executor") + 1, at("code-executor"));
    assert_eq!(at("code-executor") + 1, at("model-writes"));
    assert!(!order::NOT_PORTED.contains(&CHAT) && !order::NOT_PORTED.contains(&CODE));
}

#[test]
fn the_helpers() {
    let dir = tempfile::tempdir().expect("tempdir");
    let t = dir.path();
    let mut tree = Tree::new();
    for rel in [
        "rs/bins/noevia-server/src/b.rs",
        "rs/bins/noevia-server/src/a/c.rs",
        "rs/bins/noevia-server/src/tests.rs",
        "rs/bins/noevia-server/src/x/tests/y.rs",
        "rs/bins/noevia-server/src/contests/z.rs",
        "rs/bins/noevia-server/src/n.txt",
        "rs/bins/other/src/main.rs",
        "rs/crates/k/src/lib.rs",
        "rs/crates/k/tests/t.rs",
        "rs/crates/.hidden/src/lib.rs",
        "rs/crates/a/src/m.rs",
    ] {
        tree.insert(rel.to_string(), "x\n".to_string());
    }
    write(t, &tree);
    let files: Vec<String> = front_files(t)
        .iter()
        .map(|p| p.strip_prefix(t).expect("in the tree").to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        files,
        [
            "rs/bins/noevia-server/src/a/c.rs",
            "rs/bins/noevia-server/src/b.rs",
            "rs/crates/a/src/m.rs",
            "rs/crates/k/src/lib.rs",
        ]
    );
    // find does not follow a link, but the glob reaches crates/<link>/src.
    std::os::unix::fs::symlink(t.join("rs/crates/k"), t.join("rs/crates/l")).expect("symlink");
    std::os::unix::fs::symlink(t.join("rs/crates/k/src/lib.rs"), t.join("rs/crates/a/src/link.rs")).expect("symlink");
    let files = front_files(t);
    assert!(files.iter().any(|p| p.ends_with("rs/crates/l/src/lib.rs")));
    assert!(!files.iter().any(|p| p.ends_with("link.rs")));
    assert!(front_named(t, "x") && !front_named(t, "y"));
    assert!(!front_grep(t, "^y"));

    assert!(set_has(b"a\nconst OPS = new Set([\n  'a',\n  'b',\n]);\n", "OPS", "b"));
    assert!(!set_has(b"const OPS = new Set([\n  'a',\n", "OPS", "a"), "a list that never closes");
    assert!(!set_has(b"  const OPS = new Set(['a']);\n", "OPS", "a"), "indented");
    assert!(!set_has(b"const OPS = new Set(['a']);\nconst OPS = new Set(['b']);\n", "OPS", "b"), "the first list only");
    assert!(set_has(b"const OPS = new Set(['a', 'b']);\n", "OPS", "b"));
    assert!(!set_has(b"const OPS = new Set(['a']); 'b'\n", "OPS", "c"));

    assert_eq!(
        bridge_literals(b"x(\"/internal/chat/b\", \"/internal/chat/a\")\n\"/internal/chat/a\" \"/internal/chat/open\n", "chat"),
        vec![b"/internal/chat/a".to_vec(), b"/internal/chat/b".to_vec()]
    );
    assert_eq!(bridge_literals(b"\"/internal/chat/\"", "chat"), vec![b"/internal/chat/".to_vec()]);
    assert!(bridge_literals(b"'/internal/chat/a' \"/internal/code/a\"", "chat").is_empty());

    let digits = |c: u8| c.is_ascii_digit();
    assert_eq!(sed_capture(b"v = 1;\nv = 22;\nv = 3x;\n v = 4;\n", "v = ", 1, digits, &[";"]), b"1\n22".to_vec());
    assert!(sed_capture(b"v = ;\n", "v = ", 1, digits, &[";"]).is_empty());

    // code_body keeps a #[cfg(test)] pending across attributes and blank lines.
    assert_eq!(code_body(Some(b"a\n#[cfg(test)]\n#[allow(x)]\n\nmod tests {\nb\n}\n")), b"a".to_vec());
    assert_eq!(code_body(Some(b"a\n#[cfg(test)]\nfn f() {}\nb\n")), b"a\nfn f() {}\nb".to_vec());

    let mut core = Tree::new();
    core.insert("core/server/a.cjs".to_string(), "const P = '/p';\n".to_string());
    core.insert("core/server/r/b.cjs".to_string(), "x(\"/q\");\n".to_string());
    core.insert("core/server/r/c/d.cjs".to_string(), "x('/deep');\n".to_string());
    core.insert("core/server/.e.cjs".to_string(), "x('/dot');\n".to_string());
    core.insert("core/server/f.js".to_string(), "x('/js');\n".to_string());
    write(t, &core);
    assert!(core_serves(t, "/p") && core_serves(t, "/q"));
    assert!(!core_serves(t, "/deep") && !core_serves(t, "/dot") && !core_serves(t, "/js"));
}

fn required() -> bool {
    ["EXECUTOR_ORACLE_REQUIRED", "RELEASE_ASSEMBLE_ORACLES_REQUIRED"]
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

/// One random change to a paired tree (a no-op when its text is already gone).
fn mutate(t: &mut Tree, rng: &mut Rng) {
    let swap = |t: &mut Tree, rel: &str, from: &str, to: &str| {
        if let Some(s) = t.get_mut(rel) {
            *s = s.replace(from, to);
        }
    };
    let put = |t: &mut Tree, rel: &str, text: &str| {
        t.insert(rel.to_string(), text.to_string());
    };
    match rng.below(30) {
        0 => swap(t, CORE_CHAT, "'x-noevia-handoff'", "'x-other'"),
        1 => swap(t, CHAT_NATIVE, "pub const HANDOFF_HEADER", "const HANDOFF_HEADER"),
        2 => swap(t, CHAT_NATIVE, "use crate::x;\n", "use crate::x;\npub const HANDOFF_HEADER: &str = \"x-second\";\n"),
        3 => swap(t, INDEX, "const native = require", "// const native = require"),
        4 => {
            t.remove(CORE_CHAT);
        }
        5 => swap(t, PREPARED, "3.0", ["4.0", "3", "3.5", "x"][rng.below(4)]),
        6 => {
            t.remove(PREPARED);
        }
        7 => swap(t, CORE_CHAT, "  'tool-used',\n", ""),
        8 => swap(t, CHAT_NATIVE, "/internal/chat/turn", ["/internal/chat/native/new-op", "/internal/chat/other/x", "/internal/chat/Bad_Path", "/internal/chat/skills/list", "/internal/chat/a/b/c"][rng.below(5)]),
        9 => {
            for p in ["/internal/chat/turn", "/internal/chat/native/tool-used", "/internal/chat/skills/list"] {
                swap(t, CHAT_NATIVE, p, "/v1/x");
            }
        }
        10 => {
            t.remove(CORE_RELAY);
        }
        11 => {
            t.remove(CORE_RELAY);
            put(t, ["core/server/relay.test.cjs", "core/server/fixtures/r.cjs", "core/server/routes/r.cjs", "core/server/a/b/r.cjs"][rng.below(4)], CORE_RELAY_SRC);
        }
        12 => {
            t.remove(CHAT_NATIVE);
        }
        13 => put(t, ["rs/crates/z/src/cfg.rs", "rs/crates/z/src/tests.rs", "rs/bins/noevia-server/src/t/tests/a.rs", "rs/bins/x/src/a.rs"][rng.below(4)], "pub const A: &str = \"NOEVIA_CHAT_EXECUTOR\";\npub const B: &str = \"NOEVIA_CODE_EXECUTOR\";\npub const C: &str = \"/internal/chat/unserved\";\npub const D: &str = \"/internal/code/unserved\";\n"),
        14 => swap(t, CODE_ROUTES, "\"/internal/code/engine\";", "\"/v1/engine\";"),
        15 => swap(t, CORE_CODE, "'/internal/code/engine'", "'/internal/code/facts'"),
        16 => swap(t, INDEX, "codeEngineBridge(req, res)", "codeEngineBridge(req)"),
        17 => swap(t, CORE_CODE, "=== 'rust'", "=== 'on'"),
        18 => swap(t, CODE_ROUTES, "\"NOEVIA_CODE_EXECUTOR\"", "\"NOEVIA_CODE\""),
        19 => {
            t.remove(CORE_CODE_RELAY);
        }
        20 => swap(t, CORE_CODE, "function roleFacts(", "const roleFacts = ("),
        21 => swap(t, PIPELINE, "fn role_endpoint(", ["fn role_endpoints(", "fn role_endpoint_x(", "fn role_endpoint ("][rng.below(3)]),
        22 => {
            t.remove(CODE_ROUTES);
        }
        23 => swap(t, INDEX, "const codeEngineBridge = require('./rust-code-executor.cjs')", "const codeEngineBridge = require('./x.cjs')"),
        24 => swap(t, CORE_CHAT, "const SKILL_OPS = new Set(['list']);", "const SKILL_OPS = new Set([\n  'list',\n"),
        25 => swap(t, CHAT_RELAY, "const RELAY", "// const RELAY"),
        26 => swap(t, PIPELINE, "None", "Some(\"/internal/code/relay\".into())"),
        27 => swap(t, CORE_CHAT, "'/internal/chat/native/'", "\"/internal/chat/native/\""),
        28 => swap(t, INDEX, "role: codeRoleEndpoint", "role:codeRoleEndpoint"),
        _ => swap(t, CODE_ROUTES, "pub const SWITCH", "const ENGINE_PATH: &str = \"/internal/code/\";\npub const SWITCH"),
    }
}

#[test]
fn the_executor_pairings_match_the_shell() {
    let Ok(path) = std::env::var("ASSEMBLE_RELEASE_SH") else {
        return skip("executor oracle: ASSEMBLE_RELEASE_SH not set");
    };
    for tool in ["bash", "node"] {
        if !Command::new(tool).arg("--version").output().is_ok_and(|o| o.status.success()) {
            return skip(&format!("executor oracle: {tool} missing"));
        }
    }
    let script = fs::read_to_string(&path).expect("read ASSEMBLE_RELEASE_SH");
    let start = script.find("\ncode_body() {\n").expect("the executor block") + 1;
    let len = script[start..].find("# Rust port R11: the inference budget").expect("block end");
    let blk = &script[start..start + len];
    assert!(blk.contains("native chat executor pairing") && blk.contains("Code executor pairing"));
    let mut prims = String::new();
    for f in ["code_has", "core_requires"] {
        prims.push_str(&function_text(&script, f));
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let prims_path = dir.path().join("prims.sh");
    fs::write(&prims_path, prims).expect("prims");
    let body = format!(
        "set -euo pipefail\ndie() {{ echo \"assemble-release: $*\" >&2; exit 1; }}\n. \"$0\"\ntree=\"$1\"\n{blk}echo PASS\n"
    );
    let mut rng = Rng(0x6a09_e667_f3bc_c908);
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for round in 0..500 {
        let root = dir.path().join(format!("c{round}"));
        let mut t = base();
        for _ in 0..rng.below(4) {
            mutate(&mut t, &mut rng);
        }
        write(&root, &t);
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
            // A refusal is the die line; a message may hold a newline (a two-line capture).
            match stderr.find("assemble-release: ") {
                Some(at) => stderr[at..].trim_end().to_string(),
                None => format!("exit {:?}: {}", out.status.code(), stderr.trim_end()),
            }
        };
        let rust = match verdict(&root) {
            Ok(()) => "PASS".to_string(),
            Err(m) => format!("assemble-release: {m}"),
        };
        assert_eq!(shell, rust, "tree {}", root.display());
        let label = shell.lines().next().unwrap_or_default().chars().take(90).collect::<String>();
        *seen.entry(label).or_default() += 1;
    }
    for (v, n) in &seen {
        println!("COUNTS executor_pairings {n} x {v}");
    }
    assert!(seen.contains_key("PASS") && seen.len() >= 12, "verdicts reached: {seen:?}");
}
