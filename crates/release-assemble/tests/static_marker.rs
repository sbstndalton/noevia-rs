//! The node-free Core marker reader (council p20, noevia#2836) against (1) the ten Core modules as they are on
//! noevia-core main 55e007d (copied under tests/fixtures/static-marker; two engine ids inside one function body
//! renamed), (2) hostile shapes that must refuse, and (3) the shell's own node:vm evaluation as the oracle: the
//! reader's verdict is the shell's or `invalid`, never another. The oracle needs node and skips without it,
//! unless STATIC_MARKER_ORACLE_REQUIRED=1 or RELEASE_ASSEMBLE_ORACLES_REQUIRED=1.

#![allow(clippy::indexing_slicing, clippy::expect_used)]

use release_assemble::core_marker::{self, Spec, ALL};
use release_assemble::static_marker::{read, version, version_of, Read};
use std::path::Path;

#[path = "support/node_vm.rs"]
mod node_vm;

fn fixture(spec: &Spec) -> std::path::PathBuf {
    let name = Path::new(spec.file).file_name().unwrap_or_default();
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/static-marker").join(name)
}

const REAL: &[(&str, &str)] = &[
    ("auto-roles-write", "rust"),
    ("lease", "v2"),
    ("admission", "v1"),
    ("reranker", "v1"),
    ("chat-mirror", "v1"),
    ("residual", "v1"),
    ("source-startup", "v1"),
    ("dav-listener", "v1"),
    ("machines", "v1"),
    ("index-outbox", "v3"),
    ("media", "v1"),
];

#[test]
fn the_core_modules_read_without_node() {
    assert_eq!(REAL.len(), ALL.len());
    for (name, want) in REAL {
        let spec = core_marker::by_name(name).expect("spec");
        let v = version(&spec, &fixture(&spec));
        assert_eq!((v.word, v.reason.as_deref()), (*want, None), "{name}");
    }
}

#[test]
fn missing_file_is_none() {
    let v = version(&core_marker::LEASE, Path::new("/nonexistent/x.cjs"));
    assert_eq!(v.word, "none");
}

const DAV: &str = "RUST_DAV_LISTENER_OWNED";

fn r(src: &str) -> Read {
    read(src, DAV)
}

fn refused(src: &str) -> bool {
    matches!(r(src), Read::Refused(_))
}

fn str_of(src: &str) -> Option<String> {
    match r(src) {
        Read::Decided(core_marker::Eval::Str(v)) => Some(v),
        _ => None,
    }
}

#[test]
fn accepted_shapes() {
    let lit = "rust-dav-listener-v1";
    for src in [
        "'use strict';\nconst RUST_DAV_LISTENER_OWNED = 'rust-dav-listener-v1';\nmodule.exports = { RUST_DAV_LISTENER_OWNED };\n",
        "module.exports = { RUST_DAV_LISTENER_OWNED: \"rust-dav-listener-v1\" }",
        "module.exports.RUST_DAV_LISTENER_OWNED = `rust-dav-listener-v1`;",
        "exports.RUST_DAV_LISTENER_OWNED = 'rust-dav-listener-v1'",
        "module.exports['RUST_DAV_LISTENER_OWNED'] = 'rust-dav-listener-v1';",
        "const A = 'rust-dav-listener-v1'; module.exports = { other: 1, RUST_DAV_LISTENER_OWNED: A, f() { return process.x; } };",
        "const fs = require('node:fs');\nconst { join } = require('node:path');\nconst X = new Set([1, 2]);\nconst Y = Object.freeze({ a: 'b' });\nconst f = (a) => process.env[a];\nfunction g() { return h(); }\nclass C { m() {} }\nconst N = 60 * 60 * 1000;\nlet s = null;\nmodule.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1', g, C, N };",
        "module.exports = { ...{}, RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' };",
        "module.exports.RUST_DAV_LISTENER_OWNED = 'x'; module.exports.RUST_DAV_LISTENER_OWNED = 'rust-dav-listener-v1';",
        "module.exports = {}; exports.RUST_DAV_LISTENER_OWNED = 'stale'; module.exports.RUST_DAV_LISTENER_OWNED = 'rust-dav-listener-v1';",
        "const RUST_DAV_LISTENER_OWNED = 'rust-dav-listener-\\x761';\nmodule.exports = { RUST_DAV_LISTENER_OWNED };",
    ] {
        assert_eq!(str_of(src).as_deref(), Some(lit), "{src}");
    }
    // Absent: the export is not there (decide() then applies the literal test).
    for src in ["", "module.exports = { a: 1 };", "const x = 'rust-dav-listener-v1'; module.exports = { x };",
        "module.exports = {}; exports.RUST_DAV_LISTENER_OWNED = 'rust-dav-listener-v1';"] {
        assert_eq!(r(src), Read::Decided(core_marker::Eval::Undefined), "{src}");
    }
    assert_eq!(r("module.exports = { RUST_DAV_LISTENER_OWNED() {} };"), Read::Decided(core_marker::Eval::NotString));
    assert_eq!(r("module.exports = { RUST_DAV_LISTENER_OWNED: 1 };"), Read::Decided(core_marker::Eval::NotString));
}

#[test]
fn hostile_shapes_refuse() {
    for src in [
        // Computed values (the accepted tightening).
        "module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-' + 'listener-v1' };",
        "const p = 'v1'; module.exports = { RUST_DAV_LISTENER_OWNED: `rust-dav-listener-${p}` };",
        // Names the reader cannot see.
        "const o = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' }; module.exports = { ...o };",
        "module.exports = { ['RUST_DAV_' + 'LISTENER_OWNED']: 'rust-dav-listener-v1' };",
        "module.exports = { __proto__: { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' } };",
        "module.exports = { get RUST_DAV_LISTENER_OWNED() { return 'rust-dav-listener-v1'; } };",
        "Object.assign(module.exports, { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' });",
        "module.exports[k] = 'rust-dav-listener-v1';",
        "module.exports = make();",
        // Load-time code that may throw in the shell's vm.
        "const x = process.env.X; module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' };",
        "function f() {} f(); module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' };",
        "const a = f(); function f() { throw 1; } module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' };",
        "module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' }; null.x;",
        "module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' }; throw new Error('x');",
        "if (true) {} module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' };",
        "const s = require('x'); const n = s + 1; module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' };",
        "const s = require('x'); const t = `${s}`; module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' };",
        "let n = null; const y = n.z; module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' };",
        "class C { static x = boom(); } module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' };",
        "module.exports = { RUST_DAV_LISTENER_OWNED };\nconst RUST_DAV_LISTENER_OWNED = 'rust-dav-listener-v1';",
        "const module = {}; module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' };",
        "const x = new Set(5); module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' };",
        "const x = new Map([1]); module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' };",
        "const x = Object.nope.x; module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' };",
        "function f() {} const o = { [f()]: 1 }; module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' };",
        "function f() {} class C { [f()]() {} } module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' };",
        "const s = 1; class C extends s {} module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' };",
        "class C extends Math {} module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' };",
        "const o = { toString() { throw 1; } }; const t = o + ''; module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' };",
        "const a = [{ valueOf() { throw 1; } }] * 1; module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' };",
        "const o = Object.assign({}, { get x() { throw 1; } }); module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' };",
        "const s = require('x'); const e = Error(s); module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' };",
        "const s = require('x'); const m = Math.min(s, 1); module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' };",
        "const RUST_DAV_LISTENER_OWNED = 'rust-dav-listener-v1'; module.exports = { 'RUST_DAV_LISTENER_OWNED' };",
        "module.exports = { RUST_DAV_LISTENER_OWNED: undefined };",
        // Review (p20) fail-opens.
        "const x = Object.freeze({}); function Object() {} module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' };",
        "const x = new Set([1]); const Set = 1; module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' };",
        "#!/usr/bin/env node\nmodule.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' };",
        "module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' }; // c\rthrow 1;",
        "module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' }; // c\u{2028}throw 1;",
        "module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' }\n`use strict`",
        "module.exports = { ...{ get x() { throw 1; } }, RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' };",
        "module.exports = { get RUST_DAV_LISTENER_OWNED() { return 'x'; } }; module.exports.RUST_DAV_LISTENER_OWNED = 'rust-dav-listener-v1';",
        "module.exports = { __proto__: { set RUST_DAV_LISTENER_OWNED(v) {} } }; module.exports.RUST_DAV_LISTENER_OWNED = 'rust-dav-listener-v1';",
        "const a = require('x')[require('y')]; module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' };",
        "const a = new Object.freeze({}); module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' };",
        "const x; module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1' };",
        // Tokenizer refusals and strict-mode octal.
        "module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v1 };",
        "/* open",
        "'use strict'; module.exports = { RUST_DAV_LISTENER_OWNED: 'rust-dav-listener-v\\61' };",
    ] {
        assert!(refused(src), "should refuse: {src} -> {:?}", r(src));
    }
}

#[test]
fn deep_nesting_refuses_without_overflow() {
    let deep = format!("const x = {}1{};\nmodule.exports = {{ {DAV}: 'rust-dav-listener-v1' }};", "(".repeat(50_000), ")".repeat(50_000));
    assert!(refused(&deep));
    let bangs = format!("const x = {}1;\nmodule.exports = {{ {DAV}: 'rust-dav-listener-v1' }};", "!".repeat(50_000));
    assert!(refused(&bangs));
    let ok = format!("const x = {}1{};\nmodule.exports = {{ {DAV}: 'rust-dav-listener-v1' }};", "(".repeat(20), ")".repeat(20));
    assert_eq!(str_of(&ok).as_deref(), Some("rust-dav-listener-v1"));
}

#[test]
fn refusal_carries_a_reason_and_is_invalid() {
    let v = version_of(&core_marker::DAV_LISTENER, b"module.exports = make();");
    assert_eq!(v.word, "invalid");
    let why = v.reason.unwrap_or_default();
    assert!(why.contains("core/server/rust-dav-listener.cjs") && why.contains(DAV), "{why}");
}

fn oracle_required() -> bool {
    ["STATIC_MARKER_ORACLE_REQUIRED", "RELEASE_ASSEMBLE_ORACLES_REQUIRED"]
        .iter()
        .any(|k| std::env::var(k).is_ok_and(|v| v == "1"))
}

/// The shell's verdict, from the node:vm evaluation kept in core_marker as the oracle (tests only).
fn shell(spec: &Spec, dir: &Path, src: &str) -> &'static str {
    let f = dir.join("m.cjs");
    std::fs::write(&f, src).expect("write");
    core_marker::version_with(spec, &f, &node_vm::evaluate)
}

#[test]
fn never_looser_than_the_shell() {
    let node_ok = std::process::Command::new("node").arg("-e").arg("0").status().is_ok_and(|s| s.success());
    if !node_ok {
        assert!(!oracle_required(), "node is required for the oracle");
        eprintln!("static_marker oracle skipped: no node");
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let mut agree = 0;
    let mut stricter = 0;
    // The real modules: exact agreement.
    for spec in ALL {
        let src = std::fs::read_to_string(fixture(spec)).expect("fixture");
        let s = shell(spec, dir.path(), &src);
        assert_eq!(version_of(spec, src.as_bytes()).word, s, "{}", spec.name);
        agree += 1;
    }
    // Generated modules: heads x bodies x tails, every spec.
    let heads = ["", "'use strict';\n", "const fs = require('node:fs');\n", "const x = process.env.X;\n",
        "const { a } = require('y');\nconst S = new Set([1]);\n", "function f() { return 1; }\nf();\n", "null.x;\n",
        "const s = require('z'); const n = s + 1;\n", "let u = undefined;\n"];
    let tails = ["", "\nthrow new Error('t');\n", "\nfunction later() {}\n", "\nexports.EXTRA = 1;\n", "\nmodule.exports = {};\n"];
    for spec in ALL {
        let good = match spec.values {
            core_marker::Values::Table(t) => t.first().map(|p| p.0).unwrap_or(""),
            core_marker::Values::AutoRoles => "rust-auto-roles-write",
        };
        let e = spec.export;
        let bodies = [
            format!("const {e} = '{good}';\nmodule.exports = {{ {e} }};"),
            format!("module.exports = {{ {e}: '{good}' }};"),
            format!("module.exports.{e} = \"{good}\";"),
            format!("exports.{e} = `{good}`;"),
            format!("module.exports = {{ {e}: '{good}x' }};"),
            format!("module.exports = {{ {e}: 7 }};"),
            format!("module.exports = {{ {e}: '{good}'.slice(0) }};"),
            format!("module.exports = {{ get {e}() {{ return '{good}'; }} }};"),
            format!("const o = {{ {e}: '{good}' }}; module.exports = {{ ...o }};"),
            format!("module.exports = {{ other: 1 }}; // {good}"),
            "module.exports = { other: 1 };".to_string(),
            format!("module.exports = {{ {e} }};\nconst {e} = '{good}';"),
        ];
        for h in heads {
            for b in &bodies {
                for t in tails {
                    let src = format!("{h}{b}{t}");
                    let s = shell(spec, dir.path(), &src);
                    let ours = version_of(spec, src.as_bytes()).word;
                    assert!(ours == s || ours == "invalid", "{}: shell {s}, static {ours}:\n{src}", spec.name);
                    if ours == s { agree += 1 } else { stricter += 1 }
                }
            }
        }
    }
    eprintln!("COUNTS static_marker oracle: agree {agree}, stricter {stricter}");
    assert!(agree > 1000, "agree {agree}");
}

#[test]
fn cli_reads_without_node_and_auto_does_not_mix_with_words() {
    let bin = env!("CARGO_BIN_EXE_release-assemble");
    let dir = tempfile::tempdir().expect("tempdir");
    let f = dir.path().join("m.cjs");
    std::fs::write(&f, "module.exports = make();").expect("write");
    let out = std::process::Command::new(bin)
        .args(["core-marker", "dav-listener"])
        .arg(&f)
        .env("PATH", "/nonexistent")
        .output()
        .expect("run");
    assert!(out.status.success());
    assert_eq!(out.stdout, b"invalid");
    assert!(String::from_utf8_lossy(&out.stderr).contains("static reader cannot decide"));
    let fixture = fixture(&core_marker::LEASE);
    let out = std::process::Command::new(bin)
        .args(["core-marker", "lease"])
        .arg(&fixture)
        .env("PATH", "/nonexistent")
        .output()
        .expect("run");
    assert_eq!((out.stdout.as_slice(), out.stderr.as_slice()), (b"v2".as_slice(), b"".as_slice()));
    // noevia#2836 item 1: `auto` beside an explicit verdict word is a usage error.
    for v in ["auto,auto-roles-write", "auto-roles-write,auto", "auto,discovery"] {
        let out = std::process::Command::new(bin)
            .args(["pairing", "close-out"])
            .arg(dir.path())
            .arg(v)
            .output()
            .expect("run");
        assert_eq!(out.status.code(), Some(2), "{v}");
    }
}
