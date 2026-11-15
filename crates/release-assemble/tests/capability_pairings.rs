//! The reranker settings and inference machines pairings (council p22) on assembled trees: each verdict pair,
//! the moved half of the machines pairing, the retention PUT pairing, and where the ordered driver stops.
#![allow(clippy::expect_used)]
use release_assemble::account_pairings::{retention_pairing, CORE_ROW};
use release_assemble::capability_pairings::{machines_pairing, reranker_pairing};
use release_assemble::order;
use std::path::Path;

fn write(path: &Path, data: &str) {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).expect("mkdir");
    }
    std::fs::write(path, data).expect("write");
}

const LIB: &str = "rs/bins/noevia-server/src/lib.rs";

fn front(t: &Path, literals: &[&str]) {
    let body: String = literals.iter().map(|l| format!("    \"{l}\",\n")).collect();
    write(&t.join(LIB), &format!("//! front\npub const FEATURES: &[&str] = &[\n{body}];\n"));
}

fn reranker_core(t: &Path, value: Option<&str>) {
    let src = match value {
        Some(v) => format!("'use strict';\nconst RERANKER_SETTINGS_OWNER = '{v}';\nmodule.exports = {{ RERANKER_SETTINGS_OWNER }};\n"),
        None => "'use strict';\nmodule.exports = {};\n".to_string(),
    };
    write(&t.join("core/server/rerank-settings.cjs"), &src);
}

const R: &str = "reranker settings ownership pairing";
const M: &str = "inference machines ownership pairing";

#[test]
fn reranker_pairs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let t = dir.path();
    // Neither side exists: none = legacy.
    assert_eq!(reranker_pairing(t), Ok(()));
    reranker_core(t, Some("reranker-settings-v1"));
    assert_eq!(reranker_pairing(t), Err(format!("{R}: Core and Rust capability versions must match")));
    front(t, &["other", "reranker-settings-v1"]);
    assert_eq!(reranker_pairing(t), Ok(()));
    reranker_core(t, None);
    assert_eq!(reranker_pairing(t), Err(format!("{R}: Core and Rust capability versions must match")));
    reranker_core(t, Some("reranker-settings-v2"));
    assert_eq!(reranker_pairing(t), Err(format!("{R}: ambiguous or unrecognized Core capability marker")));
    // A module naming the family without exporting it is ambiguous too.
    write(&t.join("core/server/rerank-settings.cjs"), "// reranker-settings-v1 moved\nmodule.exports = {};\n");
    assert_eq!(reranker_pairing(t), Err(format!("{R}: ambiguous or unrecognized Core capability marker")));
    // The front's refusal carries the reader's reason and comes first.
    write(&t.join(LIB), "const FEATURES: &[&str] = &[\"reranker-settings-v1\"];\n");
    assert_eq!(reranker_pairing(t), Err(format!("{R}: invalid(visibility)")));
    // An alias is not the literal.
    write(&t.join(LIB), "const A: &str = \"reranker-settings-v1\";\npub const FEATURES: &[&str] = &[A];\n");
    reranker_core(t, None);
    assert_eq!(reranker_pairing(t), Ok(()));
}

fn machines_core(t: &Path, moved: bool) {
    let p = t.join("core/server/rust-inference-machines.cjs");
    if moved {
        write(&p, "'use strict';\nconst MACHINES_CLIENT_MARKER = 'noevia-inference-machines-client/1';\nconst ROUTE_REFUSAL = Object.freeze({ error: 'x', code: 'Y' });\nmodule.exports = { MACHINES_CLIENT_MARKER, ROUTE_REFUSAL };\n");
    } else {
        let _ = std::fs::remove_file(p);
    }
}

fn machines_moved_tree(t: &Path) {
    machines_core(t, true);
    front(t, &["rust-inference-machines"]);
    write(&t.join("rs/contracts/http/routes.toml"), "[[route]]\npath = \"/api/models/machines\"\nowner = \"rust\"\n\n[[route]]\npath = \"/api/other\"\nowner = \"node\"\n");
    write(&t.join("core/server/inference-machines.cjs"), "'use strict';\nconst client = require('./native-machines-client.cjs');\nmodule.exports = { client };\n");
    write(&t.join("core/server/machine-tune.cjs"), "'use strict';\nconst c = require('./native-machines-client.cjs');\n// function save() was here\nmodule.exports = { c };\n");
}

#[test]
fn machines_pairs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let t = dir.path();
    let pair = Err(format!("{M}: Core and Rust must move together"));
    assert_eq!(machines_pairing(t), Ok(()));
    front(t, &["rust-inference-machines"]);
    assert_eq!(machines_pairing(t), pair);
    machines_core(t, true);
    front(t, &[]);
    assert_eq!(machines_pairing(t), pair);
    // A front the reader refuses is invalid: never a pair.
    write(&t.join(LIB), "pub const FEATURES: &[&str] = &[\"rust-inference-machines\", \"rust-inference-machines\"];\n");
    assert_eq!(machines_pairing(t), pair);
    machines_moved_tree(t);
    assert_eq!(machines_pairing(t), Ok(()));
}

#[test]
fn machines_moved_half() {
    let dir = tempfile::tempdir().expect("tempdir");
    let t = dir.path();
    machines_moved_tree(t);
    assert_eq!(machines_pairing(t), Ok(()));
    let toml = t.join("rs/contracts/http/routes.toml");
    write(&toml, "[[route]]\npath = \"/api/models/machines\"\nowner = \"rust\"\nmethods = [\"GET\"]\n");
    assert_eq!(machines_pairing(t), Err(format!("{M}: all methods must be native")));
    write(&toml, "[[route]]\npath = \"/api/models/machines\"\nowner = \"node\"\n");
    assert_eq!(machines_pairing(t), Err(format!("{M}: all methods must be native")));
    write(&toml, "[[route]]\npath = \"/api/other\"\nowner = \"rust\"\n");
    assert_eq!(machines_pairing(t), Err(format!("{M}: missing route")));
    std::fs::remove_file(&toml).expect("rm");
    assert_eq!(machines_pairing(t), Err(format!("{M}: all methods must be native")));
    machines_moved_tree(t);
    write(&t.join("core/server/machine-tune.cjs"), "'use strict';\nmodule.exports = {};\n");
    assert_eq!(machines_pairing(t), Err(format!("{M}: missing native owner clients")));
    machines_moved_tree(t);
    write(&t.join("core/server/inference-machines.cjs"), "const c = require('./native-machines-client.cjs');\nfunction readState() {}\n");
    assert_eq!(machines_pairing(t), Err(format!("{M}: obsolete Node executors remain")));
    machines_moved_tree(t);
    write(&t.join("core/server/machine-tune.cjs"), "const c = require('./native-machines-client.cjs');\nasync function script() {}\n");
    assert_eq!(machines_pairing(t), Err(format!("{M}: obsolete Node executors remain")));
}

#[test]
fn the_driver_runs_them_in_the_script_order() {
    let at = |n: &str| order::ORDER.iter().position(|s| s.name == n).expect("step");
    assert!(at("admission") < at("reranker") && at("reranker") < at("chat-mirror"));
    assert_eq!(at("mcp-discovery-deferred") + 1, at("inference-machines"));
    assert!(!order::NOT_PORTED.contains(&R) && !order::NOT_PORTED.contains(&M));
    assert_eq!(order::NOT_PORTED.len(), 24);
    assert!(at("autotune-resume") < at("retention-put") && at("retention-put") < at("autotune-cancel"));
}

const RT: &str = "retention PUT ownership pairing";

#[test]
fn retention_pairs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let t = dir.path();
    let pair = Err(format!("{RT}: Core and Rust must move together"));
    assert_eq!(retention_pairing(t), Ok(()));
    let toml = t.join("rs/contracts/http/routes.toml");
    let auth = t.join("core/server/rust-auth.cjs");
    let account = t.join("core/server/routes/account.cjs");
    write(&toml, "[[route]]\npath = \"/api/account/retention\"\nowner = \"rust\"\nmethods = [\"GET\", \"PUT\"]\n");
    assert_eq!(retention_pairing(t), pair);
    write(&auth, &format!("const OWNED_ROUTES = [\n{CORE_ROW}\n];\n"));
    assert_eq!(retention_pairing(t), Err(format!("{RT}: Core must refuse the moved writer")));
    write(&account, "json(res, 403, { error: 'Retention settings are owned by the Rust front.' });\nretention.write(dir, body);\n");
    assert_eq!(retention_pairing(t), Err(format!("{RT}: Core still writes retention settings")));
    write(&account, "json(res, 403, { error: 'Retention settings are owned by the Rust front.' });\n// retention.write(dir, body) moved\n");
    assert_eq!(retention_pairing(t), Ok(()));
    // GET alone in Rust's row: Core moved, the front did not.
    write(&toml, "[[route]]\npath = \"/api/account/retention\"\nowner = \"rust\"\nmethods = [\"GET\"]\n");
    assert_eq!(retention_pairing(t), pair);
    // Two rows print two lines: never equal to Core's one.
    write(&toml, "[[route]]\npath = \"/api/account/retention\"\nowner = \"rust\"\n\n[[route]]\npath = \"/api/account/retention\"\nowner = \"rust\"\n");
    assert_eq!(retention_pairing(t), pair);
    // A refused table reads as empty.
    write(&toml, "[[route]]\npath = \"/api/account/retention\"\nmethods = [\"GET\"\n");
    assert_eq!(retention_pairing(t), pair);
    write(&auth, "const OWNED_ROUTES = [];\n");
    assert_eq!(retention_pairing(t), Ok(()));
}
