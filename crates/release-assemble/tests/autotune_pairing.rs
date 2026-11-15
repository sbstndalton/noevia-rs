//! The auto-tune read and runner pairings (council p25) on assembled trees, and against the shell they port:
//! the block of `$ASSEMBLE_RELEASE_SH` from `atr_core_owner=""; atr_rs_owner=""` to the executor pairings'
//! comment, with the script's `move_capability`, `routes_toml`, `code_has`, `code_lines` and
//! `project_routes_core`, run by bash over generated trees, refusal text included.
//!
//! Without `ASSEMBLE_RELEASE_SH` or bash the comparison is skipped (a failure under
//! `AUTOTUNE_PAIRING_ORACLE_REQUIRED=1` or `RELEASE_ASSEMBLE_ORACLES_REQUIRED=1`). `AUTOTUNE_PAIRING_ROUNDS`
//! sets the number of generated trees (default 500).
#![cfg(unix)]
#![allow(clippy::expect_used, clippy::indexing_slicing, clippy::panic)]

mod common;

use release_assemble::autotune_pairing::{autotune_pairing, READ, RUNNER};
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
const INDEX: &str = "core/server/index.cjs";

fn row(owner: &str, methods: Option<&str>) -> String {
    let m = methods.map(|m| format!("methods = [{m}]\n")).unwrap_or_default();
    format!("[[route]]\npath = \"/api/models/autotune\"\nowner = \"{owner}\"\n{m}\n")
}

fn lib(runner: bool) -> String {
    let module = if runner { "pub mod autotune_runner;\n" } else { "" };
    format!("{module}pub const FEATURES: &[&str] = &[\n    \"rust-autotune-read\",\n];\n")
}

const INDEX_READ: &str = "'use strict';
const read = require('./rust-autotune-read.cjs');
const STORE_SECRET = String(process.env.NOEVIA_PROJECT_STORE_TOKEN || '');
const autotuneReadBridge = createAutotuneReadBridge({
  secret: STORE_SECRET,
});
if (p === '/x') return autotuneReadBridge(req, res);
";
const RUNNER_LINE: &str = "const runner = require('./rust-autotune-runner.cjs');\n";
const REFUSAL: &str = "'use strict';\nconst OWNED_ROUTES = Object.freeze(new Set([\n  'GET /api/models/autotune',\n]));\nmodule.exports = { OWNED_ROUTES };\n";
const MODELS: &str = "function route(req, res) {\n  return modelManager.autotune.start(req.body);\n}\n";
const MANAGER: &str = "module.exports = { statusFacts: autotuner.statusFacts };\n";
const HANDLER: &str = "fn route(req: Request) {\n    if req.method() != Method::GET && !native_start {\n        return app.proxy.forward(req);\n    }\n}\n";
const DEPS: &str = "pub const IMPL_ENV: &str = \"AUTOTUNE_RUNNER_IMPL\";\n";
const CORE_RUNNER: &str = "'use strict';\nconst IMPL_ENV = 'AUTOTUNE_RUNNER_IMPL';\n";

fn read_moved(t: &Path) {
    put(t, INDEX, INDEX_READ);
    put(t, LIB, &lib(false));
    put(t, ROUTES, &row("rust", Some("\"GET\"")));
    put(t, "core/server/rust-autotune-read.cjs", REFUSAL);
    put(t, "core/server/routes/models.cjs", MODELS);
    put(t, "core/server/llamacpp-manager.cjs", MANAGER);
    put(t, "core/server/rust-autotune-read-bridge.cjs", "module.exports = {};\n");
}

fn runner_moved(t: &Path) {
    read_moved(t);
    put(t, INDEX, &format!("{INDEX_READ}{RUNNER_LINE}"));
    put(t, LIB, &lib(true));
    put(t, ROUTES, &row("rust", Some("\"POST\", \"GET\"")));
    put(t, "rs/bins/noevia-server/src/autotune_read_routes.rs", HANDLER);
    put(t, "rs/bins/noevia-server/src/model_maint/autotune_deps.rs", DEPS);
    put(t, "core/server/rust-autotune-runner.cjs", CORE_RUNNER);
}

#[test]
fn the_read_pair() {
    let dir = tempfile::tempdir().expect("tempdir");
    let t = dir.path();
    assert_eq!(autotune_pairing(t), Ok(()));
    put(t, ROUTES, &row("rust", Some("\"GET\"")));
    assert!(autotune_pairing(t).is_err_and(|m| m.starts_with(&format!("{READ}: GET only"))));
    read_moved(t);
    assert_eq!(autotune_pairing(t), Ok(()));
    put(t, ROUTES, &row("rust", Some("\"GET\", \"DELETE\"")));
    assert!(autotune_pairing(t).is_err_and(|m| m.starts_with(&format!("{READ}: GET only"))));
    put(t, ROUTES, "");
    assert_eq!(autotune_pairing(t), Err(format!("{READ}: incomplete route ownership")));
    read_moved(t);
    put(t, "core/server/rust-autotune-read.cjs", &REFUSAL.replace("'GET /api", "'GET /api/models/autotune',\n  'POST /api"));
    assert_eq!(autotune_pairing(t), Err(format!("{READ}: Core must refuse exactly GET status")));
    read_moved(t);
    put(t, "core/server/llamacpp-full-autotune.cjs", "const status = (model) => ({ model });\n");
    assert_eq!(autotune_pairing(t), Err(format!("{READ}: Core still carries the public status formatter")));
    // `$status` is a different identifier: the class excludes `$`.
    put(t, "core/server/llamacpp-full-autotune.cjs", "const $status = model => model;\n");
    assert_eq!(autotune_pairing(t), Ok(()));
    put(t, "core/server/routes/models.cjs", &format!("{MODELS}modelManager.autotune.status (m);\n"));
    assert_eq!(autotune_pairing(t), Err(format!("{READ}: Core still carries the public GET handler")));
    put(t, "core/server/routes/models.cjs", "// modelManager.autotune.start(x)\n");
    assert_eq!(autotune_pairing(t), Err(format!("{READ}: POST start must stay Node-owned")));
    read_moved(t);
    put(t, "core/server/llamacpp-manager.cjs", "module.exports = {};\n");
    assert_eq!(autotune_pairing(t), Err(format!("{READ}: Core does not expose raw status facts")));
    read_moved(t);
    fs::remove_file(t.join("core/server/rust-autotune-read-bridge.cjs")).expect("rm");
    assert_eq!(autotune_pairing(t), Err(format!("{READ}: missing facts bridge")));
    read_moved(t);
    put(t, INDEX, &INDEX_READ.replace("  secret: STORE_SECRET,", "  secret: OTHER,"));
    assert_eq!(autotune_pairing(t), Err(format!("{READ}: facts bridge needs the front captured secret")));
}

#[test]
fn the_runner_pair() {
    let dir = tempfile::tempdir().expect("tempdir");
    let t = dir.path();
    runner_moved(t);
    assert_eq!(autotune_pairing(t), Ok(()));
    // Core's runner module beside a GET-only row.
    put(t, ROUTES, &row("rust", Some("\"GET\"")));
    assert!(autotune_pairing(t).is_err_and(|m| m.starts_with(&format!("{RUNNER}: Core requires"))));
    // The GET+POST row beside a Core without the runner (a commented require is none).
    runner_moved(t);
    put(t, INDEX, &format!("{INDEX_READ}// {RUNNER_LINE}"));
    assert!(autotune_pairing(t).is_err_and(|m| m.starts_with(&format!("{RUNNER}: the Rust front's /api/models/autotune row lists GET and POST"))));
    runner_moved(t);
    put(t, "rs/bins/noevia-server/src/autotune_read_routes.rs", &HANDLER.replace("app.proxy.forward(", "forward("));
    assert!(autotune_pairing(t).is_err_and(|m| m.contains("does not forward POST")));
    runner_moved(t);
    put(t, LIB, &lib(false));
    assert!(autotune_pairing(t).is_err_and(|m| m.contains("carries no native runner")));
    runner_moved(t);
    put(t, "core/server/rust-autotune-runner.cjs", "const IMPL_ENV = \"AUTOTUNE_RUNNER_IMPL\";\n");
    assert!(autotune_pairing(t).is_err_and(|m| m.contains("does not read AUTOTUNE_RUNNER_IMPL")));
    // Two rows are no runner row and no read row.
    runner_moved(t);
    put(t, ROUTES, &row("rust", Some("\"GET\"")).repeat(2));
    assert!(autotune_pairing(t).is_err_and(|m| m.starts_with(&format!("{RUNNER}: Core requires"))));
}

#[test]
fn the_step_sits_after_the_toolbox_picker() {
    let names: Vec<&str> = order::ORDER.iter().map(|s| s.name).collect();
    let at = |n: &str| names.iter().position(|s| *s == n).expect("step");
    assert_eq!(at("toolbox-picker") + 1, at("autotune"));
    assert_eq!(at("autotune") + 1, at("model-writes"));
}

// ---- the shell oracle ----

fn required() -> bool {
    ["AUTOTUNE_PAIRING_ORACLE_REQUIRED", "RELEASE_ASSEMBLE_ORACLES_REQUIRED"]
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
    fn chance(&mut self, of: usize) -> bool {
        self.below(of) == 0
    }
}

fn generate(rng: &mut Rng, root: &Path) {
    if rng.chance(2) {
        runner_moved(root);
    } else {
        read_moved(root);
    }
    // Then break one or two things.
    for _ in 0..rng.below(3) {
        match rng.below(16) {
            0 => put(root, INDEX, "'use strict';\n"),
            1 => put(root, INDEX, &format!("{INDEX_READ}{RUNNER_LINE}")),
            2 => put(root, INDEX, &INDEX_READ.replace("  secret:", "\n\n\n  secret:")),
            3 => put(root, LIB, "pub const FEATURES: &[&str] = &[];\n"),
            4 => put(root, LIB, &lib(rng.chance(2))),
            5 => put(root, ROUTES, &row("rust", Some(["\"GET\"", "\"GET\", \"POST\"", "\"POST\"", "\"GET\",\"POST\""][rng.below(4)]))),
            6 => put(root, ROUTES, &row(["node", "rust"][rng.below(2)], None)),
            7 => put(root, ROUTES, &row("rust", Some("\"GET\"")).repeat(2)),
            8 => put(root, ROUTES, "[[route]]\npath = \"/a\\\\b\"\nowner = \"rust\"\n"),
            9 => {
                let _ = fs::remove_file(root.join(ROUTES));
            }
            10 => put(root, "core/server/rust-autotune-read.cjs", "module.exports = {};\n"),
            11 => put(root, "core/server/llamacpp-full-autotune.cjs", ["const status = model =>", "const  status=( model )=>", "x.const status = model =>"][rng.below(3)]),
            12 => put(root, "core/server/routes/models.cjs", ["// none\n", "modelManager.autotune.status(x);\nmodelManager.autotune.start(x);\n"][rng.below(2)]),
            13 => put(root, "rs/bins/noevia-server/src/autotune_read_routes.rs", "// req.method() != Method::GET && !native_start app.proxy.forward(\n"),
            14 => put(root, "core/server/rust-autotune-runner.cjs", "'use strict';\n"),
            _ => {
                let _ = fs::remove_file(root.join("core/server/rust-autotune-read-bridge.cjs"));
            }
        }
    }
}

#[test]
fn the_autotune_pairings_match_the_shell() {
    let Ok(path) = std::env::var("ASSEMBLE_RELEASE_SH") else {
        return skip("autotune pairing oracle: ASSEMBLE_RELEASE_SH not set");
    };
    if !Command::new("bash").arg("-c").arg("true").status().is_ok_and(|s| s.success()) {
        return skip("autotune pairing oracle: bash missing");
    }
    let script = fs::read_to_string(&path).expect("read ASSEMBLE_RELEASE_SH");
    let from = "atr_core_owner=\"\"; atr_rs_owner=\"\"\n";
    let start = script.find(from).expect("the auto-tune block");
    let len = script[start..].find("# Rust port R7/R8").expect("the block end");
    let blk = &script[start..start + len];
    assert!(blk.contains(&format!("die \"{READ}: ")) && blk.contains(&format!("die \"{RUNNER}: ")));
    let mut prims = String::new();
    for f in ["move_capability", "routes_toml", "code_has", "code_lines", "project_routes_core"] {
        prims.push_str(&function_text(&script, f));
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let prims_path = dir.path().join("prims.sh");
    fs::write(&prims_path, prims).expect("prims");
    let body = format!(
        "set -euo pipefail\ndie() {{ echo \"assemble-release: $*\" >&2; exit 1; }}\n. \"$0\"\ntree=\"$1\"\n{blk}echo PASS\n"
    );
    let rounds: usize = std::env::var("AUTOTUNE_PAIRING_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(500);
    let mut rng = Rng(0x510e_527f_ade6_82d1);
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for round in 0..rounds {
        let root = dir.path().join(format!("a{round}"));
        fs::create_dir_all(&root).expect("mkdir");
        generate(&mut rng, &root);
        let out = Command::new("bash")
            .env("LC_ALL", "C")
            .arg("-c")
            .arg(&body)
            .arg(&prims_path)
            .arg(&root)
            .output()
            .expect("bash runs");
        let stderr = String::from_utf8_lossy(&out.stderr);
        let last = stderr.lines().last().unwrap_or_default().to_string();
        let shell = if out.status.success() {
            String::from_utf8_lossy(&out.stdout).trim_end().to_string()
        } else if out.status.code() == Some(1) && last.starts_with("assemble-release: ") {
            last
        } else {
            format!("ABORT {} {stderr}", out.status.code().unwrap_or(-1))
        };
        let rust = match autotune_pairing(&root) {
            Ok(()) => "PASS".to_string(),
            Err(m) => format!("assemble-release: {m}"),
        };
        assert_eq!(shell, rust, "tree {}", root.display());
        *seen.entry(shell).or_default() += 1;
    }
    for (v, n) in &seen {
        println!("COUNTS autotune_pairing {n} x {v}");
    }
    assert!(seen.contains_key("PASS") && seen.len() >= 10, "verdicts reached: {seen:?}");
}
