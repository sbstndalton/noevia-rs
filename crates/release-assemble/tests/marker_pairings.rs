//! The Core marker readers (`src/core_marker.rs`) and the marker pairings (`src/marker_pairings.rs`) against
//! the shell they port, read verbatim from `$ASSEMBLE_RELEASE_SH` (noevia's deploy/tools/assemble-release.sh):
//! (1) the ten `*_core_version` / `auto_roles_core_owner` functions over generated Core modules, run with bash
//! and node; (2) the seven pairing blocks (from `X_core_owner="$(…)"` to their last refusal) over generated
//! trees, refusal text included.
//!
//! Without `ASSEMBLE_RELEASE_SH`, bash or node the comparison is skipped (a failure under
//! `MARKER_PAIRINGS_ORACLE_REQUIRED=1` or `RELEASE_ASSEMBLE_ORACLES_REQUIRED=1`).
//! `MARKER_PAIRINGS_ROUNDS` sets the number of generated inputs per reader or pairing (default 40).

#![cfg(unix)]
#![allow(clippy::indexing_slicing, clippy::expect_used)]

mod common;

use release_assemble::core_marker::{self, Spec};

#[path = "support/node_vm.rs"]
mod node_vm;
use release_assemble::marker_pairings::{self, MarkerPairing};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::Command;

fn required() -> bool {
    [
        "MARKER_PAIRINGS_ORACLE_REQUIRED",
        "RELEASE_ASSEMBLE_ORACLES_REQUIRED",
    ]
    .iter()
    .any(|k| std::env::var(k).is_ok_and(|v| v == "1"))
}

fn skip(what: &str) {
    assert!(!required(), "{what} (required by the environment)");
    common::skip(what);
}

fn tool(name: &str) -> bool {
    Command::new(name)
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn rounds() -> usize {
    std::env::var("MARKER_PAIRINGS_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(40)
}

/// `NAME() {` up to the first line that is exactly `}`, as the script defines it.
fn function_text(script: &str, name: &str) -> Option<String> {
    let head = format!("{name}() {{\n");
    let at = if script.starts_with(&head) {
        0
    } else {
        script.find(&format!("\n{head}"))? + 1
    };
    let rest = &script[at..];
    let end = rest.find("\n}\n")? + 3;
    Some(rest[..end].to_string())
}

/// The script, or why the comparison cannot run.
fn script() -> Option<(String, String)> {
    let Ok(path) = std::env::var("ASSEMBLE_RELEASE_SH") else {
        skip("marker pairings oracle: ASSEMBLE_RELEASE_SH not set");
        return None;
    };
    if !tool("bash") || !tool("node") {
        skip("marker pairings oracle: bash or node missing");
        return None;
    }
    let text = fs::read_to_string(&path).expect("read ASSEMBLE_RELEASE_SH");
    Some((path, text))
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

/// The values a spec accepts, plus lookalikes.
fn values(spec: &Spec) -> Vec<String> {
    let mut out: Vec<String> = match spec.values {
        core_marker::Values::Table(t) => t.iter().map(|(v, _)| (*v).to_string()).collect(),
        core_marker::Values::AutoRoles => vec!["rust-auto-roles-write".into()],
    };
    let first = out[0].clone();
    out.push(format!("{first} "));
    out.push(format!("{first}9"));
    out.push(
        first
            .trim_end_matches(|c: char| c.is_ascii_alphanumeric())
            .to_string(),
    );
    out.push("legacy".into());
    out
}

/// One generated Core module for `spec`.
fn core_module(rng: &mut Rng, spec: &Spec) -> String {
    let vals = values(spec);
    let val = &vals[rng.below(vals.len())];
    let name = spec.export;
    let lit_word = match spec.absent {
        core_marker::Absent::NoneUnlessLiteral(l) => l.to_string(),
        core_marker::Absent::Invalid => "rust-auto-roles-write".into(),
    };
    let head = [
        "",
        "'use strict';\n",
        "const x = require('./other.cjs');\nx.y().z;\n",
        "const { a } = require('node:fs');\na();\n",
        "// a comment\n",
        "/* block */\n",
    ][rng.below(6)];
    let body = match rng.below(14) {
        0 => format!("module.exports.{name} = '{val}';\n"),
        1 => format!("exports.{name} = \"{val}\";\n"),
        2 => format!("module.exports = {{ other: 1, {name}: '{val}' }};\n"),
        3 => {
            let (a, b) = val.split_at(val.len() / 2);
            format!("const p = '{a}';\nmodule.exports.{name} = p + '{b}';\n")
        }
        4 => format!("module.exports.{name} = 1;\n// {val}\n"),
        5 => format!("throw new Error('no');\nmodule.exports.{name} = '{val}';\n"),
        6 => format!("module.exports.{name} = '{val}'\n}}\n"),
        7 => format!("// {lit_word}1\nmodule.exports.other = 1;\n"),
        8 => "module.exports.other = 1;\n".into(),
        9 => format!("module.exports.{name} = undefined;\n"),
        10 => format!("module.exports.{name} = `{val}`;\nconst q = '{val}';\n"),
        11 => format!("module.exports.{name} = process.env.X || '{val}';\n"),
        12 => format!("const s = '{val}';\n"),
        _ => format!("module.exports.{name} = ['{val}'][0];\nmodule.exports.{name}2 = '{val}';\n"),
    };
    format!("{head}{body}")
}

#[test]
fn core_markers_match_the_shell() {
    let Some((path, script)) = script() else {
        return;
    };
    let mut defs = String::new();
    for spec in core_marker::ALL {
        let text = function_text(&script, spec.shell_name);
        assert!(text.is_some(), "{} not found in {path}", spec.shell_name);
        defs.push_str(&text.unwrap_or_default());
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let mut rng = Rng(0x51ed_270b_27a9_3c4f);
    let mut files: Vec<(Spec, std::path::PathBuf)> = Vec::new();
    for spec in core_marker::ALL {
        for k in 0..rounds() {
            let p = dir.path().join(format!("{}-{k}.cjs", spec.name));
            fs::write(&p, core_module(&mut rng, spec)).expect("write");
            files.push((*spec, p));
        }
        // One known-good module per reader, a missing file and a directory.
        let good = dir.path().join(format!("{}-good.cjs", spec.name));
        fs::write(
            &good,
            format!("module.exports.{} = '{}';\n", spec.export, values(spec)[0]),
        )
        .expect("write");
        files.push((*spec, good));
        files.push((*spec, dir.path().join("missing.cjs")));
        files.push((*spec, dir.path().to_path_buf()));
    }
    let mut body = String::from("set -u\nexport LC_ALL=C\n");
    body.push_str(&defs);
    body.push_str("while [ $# -gt 0 ]; do printf '%s\\n' \"$(\"$1\" \"$2\")\"; shift 2; done\n");
    let sh = dir.path().join("core.sh");
    fs::write(&sh, body).expect("write script");
    let mut cmd = Command::new("bash");
    cmd.arg(&sh);
    for (spec, f) in &files {
        cmd.arg(spec.shell_name).arg(f);
    }
    let out = cmd.output().expect("run bash");
    assert!(
        out.status.success(),
        "bash: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).expect("utf8");
    let shell: Vec<&str> = text.lines().collect();
    assert_eq!(shell.len(), files.len(), "one verdict per file");
    let mut seen: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    let mut diffs = Vec::new();
    for ((spec, f), want) in files.iter().zip(&shell) {
        let got = core_marker::version_with(spec, f, &node_vm::evaluate);
        let ours = core_marker::version(spec, f);
        assert!(ours == *want || ours == "invalid", "static reader looser than the shell: {} on {}: shell {want}, static {ours}", spec.name, f.display());
        seen.entry(spec.name)
            .or_default()
            .insert((*want).to_string());
        if *want != got {
            diffs.push(format!(
                "{} on {}: shell {want}, rust {got}\n{}",
                spec.name,
                f.display(),
                fs::read_to_string(f).unwrap_or_default()
            ));
        }
    }
    for (name, v) in &seen {
        println!("COUNTS core_marker {name}: {v:?}");
    }
    assert!(
        diffs.is_empty(),
        "{} differences, first:\n{}",
        diffs.len(),
        diffs[0]
    );
    for spec in core_marker::ALL {
        let got = &seen[spec.name];
        assert!(
            got.contains("invalid") && got.len() >= 3,
            "{} reached {got:?}",
            spec.name
        );
    }
}

/// An evaluation that never ends is cut by the 2 s vm limit on both sides.
#[test]
fn a_looping_getter_is_invalid() {
    let Some((path, script)) = script() else {
        return;
    };
    let spec = core_marker::LEASE;
    let def = function_text(&script, spec.shell_name);
    assert!(def.is_some(), "{} not found in {path}", spec.shell_name);
    let dir = tempfile::tempdir().expect("tempdir");
    let f = dir.path().join("loop.cjs");
    fs::write(
        &f,
        "Object.defineProperty(module.exports, 'LEASE_CLIENT_MARKER', { get() { for (;;) {} } });\n",
    )
    .expect("write");
    let out = Command::new("bash")
        .arg("-c")
        .arg(format!(
            "{}{} \"$1\"",
            def.unwrap_or_default(),
            spec.shell_name
        ))
        .arg("x")
        .arg(&f)
        .output()
        .expect("bash");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), "invalid");
    assert_eq!(core_marker::version_with(&spec, &f, &node_vm::evaluate), "invalid");
    assert_eq!(core_marker::version(&spec, &f), "invalid");
}

/// Shell prefix, Core values, front markers and the line that ends the block, per pairing.
struct Shape {
    pairing: MarkerPairing,
    prefix: &'static str,
    rust: &'static [&'static str],
    end: &'static str,
}

const SHAPES: &[Shape] = &[
    Shape {
        pairing: marker_pairings::LEASE,
        prefix: "lease",
        rust: &[
            "noevia-maintenance-lease-authority/1",
            "noevia-maintenance-lease-authority/2",
            "noevia-maintenance-lease-authority/3",
        ],
        end: "must move together (core=$lease_core_owner rust=$lease_rs_owner)\"\n",
    },
    Shape {
        pairing: marker_pairings::ADMISSION,
        prefix: "admission",
        rust: &[
            "noevia-inference-admission-authority/1",
            "noevia-inference-admission-authority/2",
        ],
        end: "must move together (core=$admission_core_owner rust=$admission_rs_owner)\"\n",
    },
    Shape {
        pairing: marker_pairings::RESIDUAL,
        prefix: "residual",
        rust: &["rust-residual-fallbacks-v1", "rust-residual-fallbacks-v2"],
        end: "|| die \"residual fallback pairing: Core and Rust must move together\"\n",
    },
    Shape {
        pairing: marker_pairings::SOURCE_STARTUP,
        prefix: "source_startup",
        rust: &["rust-source-startup-v1", "rust-source-startup-v2"],
        end: "|| die \"source startup ownership pairing: Core and Rust must move together\"\n",
    },
    Shape {
        pairing: marker_pairings::DAV_LISTENER,
        prefix: "dav_listener",
        rust: &["rust-dav-listener-v1", "rust-dav-listener-v2"],
        end: "\nfi\n",
    },
    Shape {
        pairing: marker_pairings::OUTBOX,
        prefix: "outbox",
        rust: &[
            "rust-index-outbox-v1",
            "rust-index-outbox-v2",
            "rust-index-outbox-v3",
            "rust-index-outbox-v4",
        ],
        end: "Core and Rust capability versions must match\"\n",
    },
    Shape {
        pairing: marker_pairings::MEDIA,
        prefix: "media",
        rust: &["rust-media-background-v1", "rust-media-background-v2"],
        end: "must move together (core=$media_core_owner rust=$media_rs_owner)\"\n",
    },
];

fn block(script: &str, s: &Shape) -> Option<String> {
    let start = script.find(&format!("\n{}_core_owner=\"$(", s.prefix))? + 1;
    let len = script.get(start..)?.find(s.end)? + s.end.len();
    script.get(start..start + len).map(str::to_string)
}

fn put(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
    fs::write(p, text).expect("write");
}

fn maybe(rng: &mut Rng, root: &Path, rel: &str, variants: &[&str]) {
    if let Some(text) = variants.get(rng.below(variants.len() + 1)) {
        put(root, rel, text);
    }
}

#[test]
fn marker_pairings_match_the_shell() {
    let Some((path, script)) = script() else {
        return;
    };
    let code_lines = function_text(&script, "code_lines")
        .or_else(|| {
            script
                .lines()
                .find(|l| l.starts_with("code_lines() {"))
                .map(|l| format!("{l}\n"))
        })
        .expect("code_lines in the script");
    let dir = tempfile::tempdir().expect("tempdir");
    let mut rng = Rng(0x6a09_e667_f3bc_c908);
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for s in SHAPES {
        let p = &s.pairing;
        let blk = block(&script, s);
        assert!(
            blk.is_some(),
            "the {} pairing block is not in {path}",
            p.name
        );
        let core_def = function_text(&script, p.core.shell_name).expect("core reader");
        let rs_def =
            function_text(&script, &format!("{}_rs_version", s.prefix)).expect("rs reader");
        let prims = dir.path().join(format!("{}.sh", p.name));
        fs::write(&prims, format!("{code_lines}{core_def}{rs_def}")).expect("primitives");
        let body = format!(
            "set -euo pipefail\ndie() {{ echo \"assemble-release: $*\" >&2; exit 1; }}\n. \"$0\"\ntree=\"$1\"\n{}echo PASS\n",
            blk.unwrap_or_default()
        );
        let core_vals = values(&p.core);
        for round in 0..rounds() {
            let root = dir.path().join(format!("{}-{round}", p.name));
            fs::create_dir_all(&root).expect("mkdir");
            // Every other DAV round is a v1/v1 pair, so the moved-file refusals are compared too.
            let forced = p.name == "dav-listener" && round % 2 == 0;
            // Core: absent, a value (good or lookalike), or a module without the export.
            match if forced { 2 } else { rng.below(4) } {
                0 => {}
                1 => put(&root, p.core.file, "module.exports.other = 1;\n"),
                _ => {
                    let v = if forced || rng.below(2) == 0 {
                        &core_vals[0]
                    } else {
                        &core_vals[rng.below(core_vals.len())]
                    };
                    put(
                        &root,
                        p.core.file,
                        &format!("module.exports.{} = '{v}';\n", p.core.export),
                    );
                }
            }
            // Front: no file, no entry, a marker, or a malformed entry.
            let lib = match if forced { 2 } else { rng.below(5) } {
                0 => None,
                1 => Some("pub const FEATURES: &[&str] = &[\"rust-x\"];\n".to_string()),
                4 => Some(format!(
                    "pub const FEATURES: &[&str] = &[concat!(\"{}\")];\n",
                    s.rust[0]
                )),
                _ => {
                    let m = if forced || rng.below(2) == 0 {
                        s.rust[0]
                    } else {
                        s.rust[rng.below(s.rust.len())]
                    };
                    Some(format!(
                        "pub const FEATURES: &[&str] = &[\"rust-x\", \"{m}\"];\n"
                    ))
                }
            };
            if let Some(lib) = lib {
                put(&root, "rs/bins/noevia-server/src/lib.rs", &lib);
            }
            if p.name == "dav-listener" {
                maybe(
                    &mut rng,
                    &root,
                    "core/server/index.cjs",
                    &[
                        "const a = 1;\n",
                        "  // davServer\n",
                        "const h = createDavHandler();\n",
                        "if (davConfig.available) {}\n",
                        "if (davConfigXavailable) {}\n",
                    ],
                );
                maybe(&mut rng, &root, "core/server/dav.cjs", &[""]);
                maybe(&mut rng, &root, "core/server/dav-ops.cjs", &[""]);
                maybe(
                    &mut rng,
                    &root,
                    "rs/bins/noevia-server/src/main.rs",
                    &[
                        "fn main() { dav::start(c); }\n",
                        "fn main() { dav::start(c); }\n",
                        "// dav::start(c)\n",
                        "fn main() { dav::start (c); }\n",
                    ],
                );
                maybe(
                    &mut rng,
                    &root,
                    "noevia/build/web-supervisor.sh",
                    &[
                        "want=rust-dav-listener-v1\n",
                        "want=rust-dav-listener-v1\n",
                        "# rust-dav-listener-v1\n",
                    ],
                );
            }
            let out = Command::new("bash")
                .env("LC_ALL", "C")
                .arg("-c")
                .arg(&body)
                .arg(&prims)
                .arg(&root)
                .output()
                .expect("bash runs");
            let shell = if out.status.success() {
                String::from_utf8_lossy(&out.stdout).trim_end().to_string()
            } else {
                String::from_utf8_lossy(&out.stderr)
                    .lines()
                    .last()
                    .unwrap_or_default()
                    .to_string()
            };
            let rust = match marker_pairings::pairing_with(&root, p, &node_vm::evaluate) {
                Ok(()) => "PASS".to_string(),
                Err(m) => format!("assemble-release: {m}"),
            };
            assert_eq!(shell, rust, "{} tree {}", p.name, root.display());
            *seen.entry(format!("{}: {shell}", p.name)).or_default() += 1;
        }
    }
    for (v, n) in &seen {
        println!("COUNTS marker_pairing {n} x {v}");
    }
    for s in SHAPES {
        let name = s.pairing.name;
        let reached = seen
            .keys()
            .filter(|k| k.starts_with(&format!("{name}: ")))
            .count();
        assert!(
            seen.contains_key(&format!("{name}: PASS")) && reached >= 3,
            "{name} reached {reached} verdicts"
        );
    }
    let dav_moved = seen
        .keys()
        .filter(|k| {
            k.starts_with("dav-listener: assemble-release: DAV listener ownership pairing: ")
                && (k.ends_with("remains") || k.ends_with("absent"))
        })
        .count();
    assert!(
        dav_moved >= 2,
        "DAV moved-file refusals reached: {dav_moved}"
    );
}

#[test]
fn cli_core_marker_and_pairing() {
    let bin = env!("CARGO_BIN_EXE_release-assemble");
    let dir = tempfile::tempdir().expect("tempdir");
    // A missing Core file and no front file: none on both sides, the pairing passes (no node needed).
    let out = Command::new(bin)
        .args(["core-marker", "lease"])
        .arg(dir.path().join("missing.cjs"))
        .output()
        .expect("run");
    assert!(out.status.success());
    assert_eq!(out.stdout, b"none");
    let out = Command::new(bin)
        .args(["core-marker", "nope", "x"])
        .output()
        .expect("run");
    assert_eq!(out.status.code(), Some(2));
    let out = Command::new(bin)
        .args(["pairing", "dav-listener"])
        .arg(dir.path())
        .output()
        .expect("run");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    put(
        dir.path(),
        "rs/bins/noevia-server/src/lib.rs",
        "pub const FEATURES: &[&str] = &[\"rust-index-outbox-v2\"];\n",
    );
    let out = Command::new(bin)
        .args(["pairing", "index-outbox"])
        .arg(dir.path())
        .output()
        .expect("run");
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr).trim_end(),
        "assemble-release: index outbox ownership pairing: Core and Rust capability versions must match"
    );
}

#[test]
fn auto_roles_write_pairing_matches_the_shell() {
    let Some((path, script)) = script() else {
        return;
    };
    let start = script.find("\nauto_roles_write_owner=\"$(");
    assert!(
        start.is_some(),
        "the auto-roles write block is not in {path}"
    );
    let start = start.unwrap_or_default() + 1;
    let len = script[start..].find("\nfi\n").expect("block end") + 4;
    let blk = &script[start..start + len];
    let mut prims = String::new();
    for name in ["code_has", "auto_roles_core_owner", "auto_roles_rs_owner"] {
        let text = function_text(&script, name);
        assert!(text.is_some(), "{name} not found in {path}");
        prims.push_str(&text.unwrap_or_default());
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let prims_file = dir.path().join("auto-roles.sh");
    fs::write(&prims_file, prims).expect("primitives");
    let body = format!(
        "set -euo pipefail\ndie() {{ echo \"assemble-release: $*\" >&2; exit 1; }}\n. \"$0\"\ntree=\"$1\"\n{blk}echo \"PASS $auto_roles_write_owner\"\n"
    );
    let mut rng = Rng(0xbb67_ae85_84ca_a73b);
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let ok_bridge = "module.exports.RUST_AUTO_ROLES_WRITE_OWNED = 'rust-auto-roles-write';\n";
    for round in 0..rounds() * 2 {
        let root = dir.path().join(format!("ar-{round}"));
        fs::create_dir_all(&root).expect("mkdir");
        maybe(&mut rng, &root, core_marker::AUTO_ROLES_WRITE.file, &[
            ok_bridge,
            ok_bridge,
            ok_bridge,
            "module.exports.RUST_AUTO_ROLES_WRITE_OWNED = 'rust-auto-roles-write';\n// 'rust-auto-roles-write'\n",
            "module.exports.other = 1;\n",
            "module.exports.RUST_AUTO_ROLES_WRITE_OWNED = 'rust-auto-roles-write-v2';\n",
        ]);
        maybe(
            &mut rng,
            &root,
            "rs/bins/noevia-server/src/lib.rs",
            &[
                "pub const FEATURES: &[&str] = &[\"rust-x\", \"rust-auto-roles-write\"];\n",
                "pub const FEATURES: &[&str] = &[\"rust-x\", \"rust-auto-roles-write\"];\n",
                "pub const FEATURES: &[&str] = &[\"rust-x\"];\n",
                "pub const FEATURES: &[&str] = &[\"rust-x\"];\n// auto-roles\n",
            ],
        );
        maybe(&mut rng, &root, "core/server/index.cjs", &[
            "await PROJECT_STORE.autoRolesReady();\nif (autoRolesWriteBridge(req, res)) return;\n",
            "await PROJECT_STORE.autoRolesReady();\nif (autoRolesWriteBridge(req, res)) return;\n",
            "// await PROJECT_STORE.autoRolesReady();\nif (autoRolesWriteBridge(req, res)) return;\n",
            "await PROJECT_STORE.autoRolesReady();\nif (autoRolesWriteBridge(req,res)) return;\n",
        ]);
        maybe(
            &mut rng,
            &root,
            "core/server/models.cjs",
            &[
                "saveAutoRoles(x);\n",
                "/* saveAutoRoles(x); */\n",
                "const a = 1;\n",
            ],
        );
        maybe(
            &mut rng,
            &root,
            "core/server/workspace.cjs",
            &["saveAutoRoles (x);\n", "saveAutoRoles(x);\n"],
        );
        // Round 0 is one fully moved tree, so `PASS rust` is reached whatever the seed gives.
        if round == 0 {
            put(&root, core_marker::AUTO_ROLES_WRITE.file, ok_bridge);
            put(
                &root,
                "rs/bins/noevia-server/src/lib.rs",
                "pub const FEATURES: &[&str] = &[\"rust-x\", \"rust-auto-roles-write\"];\n",
            );
            put(
                &root,
                "core/server/index.cjs",
                "await PROJECT_STORE.autoRolesReady();\nif (autoRolesWriteBridge(req, res)) return;\n",
            );
            let _ = fs::remove_file(root.join("core/server/models.cjs"));
            let _ = fs::remove_file(root.join("core/server/workspace.cjs"));
        }
        let out = Command::new("bash")
            .env("LC_ALL", "C")
            .arg("-c")
            .arg(&body)
            .arg(&prims_file)
            .arg(&root)
            .output()
            .expect("bash runs");
        let shell = if out.status.success() {
            String::from_utf8_lossy(&out.stdout).trim_end().to_string()
        } else {
            String::from_utf8_lossy(&out.stderr)
                .lines()
                .last()
                .unwrap_or_default()
                .to_string()
        };
        let rust = match marker_pairings::auto_roles_write_pairing_with(&root, &node_vm::evaluate) {
            Ok(true) => "PASS rust".to_string(),
            Ok(false) => "PASS none".to_string(),
            Err(m) => format!("assemble-release: {m}"),
        };
        assert_eq!(shell, rust, "tree {}", root.display());
        *seen.entry(shell).or_default() += 1;
    }
    for (v, n) in &seen {
        println!("COUNTS auto_roles_write_pairing {n} x {v}");
    }
    assert!(
        seen.contains_key("PASS rust") && seen.contains_key("PASS none") && seen.len() >= 5,
        "verdicts reached: {seen:?}"
    );
}

/// One generated lib.rs/main.rs for `chat_mirror_start_enabled`.
fn start_source(rng: &mut Rng) -> String {
    let heads = [
        "",
        "#![forbid(unsafe_code)]\n",
        "#![cfg(test)]\n",
        "#[cfg(test)]\nmod t;\n",
        "#[cfg(x)]\nfn a() {}\n",
        "/* c */ // d\n",
        "/* open\n",
        "fn f() { let _ = '{'; let _ = \"}\"; }\n",
        "fn g<'a>(x: &'a str) {}\n",
        "const S: &str = r#\"pub mod chat_mirror;\"#;\n",
        "fn h() { let _ = '\\''; }\n",
    ];
    let items = [
        "pub mod chat_mirror;\n",
        "pub  mod\tchat_mirror ;\n",
        "pub\u{a0}mod chat_mirror;\n",
        "pub mod chat_mirror_x;\n",
        "#[cfg(test)]\npub mod chat_mirror;\n",
        "# [ cfg(x) ] pub mod chat_mirror;\n",
        "// pub mod chat_mirror;\n",
        "fn main() { let h = ChatMirror::start(c); }\n",
        "fn main() { ChatMirror :: start (c); }\n",
        "fn main() {\n #[cfg(x)]\n { ChatMirror::start(c); } }\n",
        "fn main() { if x { #[cfg(x)] f(); } ChatMirror::start(c); }\n",
        "mod m { #![cfg(x)] }\nfn main() { ChatMirror::start(c); }\n",
        "fn main() { ChatMirror::start; }\n",
        "fn main() { let s = \"ChatMirror::start(\"; }\n",
    ];
    let mut out = heads[rng.below(heads.len())].to_string();
    for _ in 0..1 + rng.below(2) {
        out.push_str(items[rng.below(items.len())]);
    }
    out
}

#[test]
fn chat_mirror_start_enabled_matches_the_shell() {
    use release_assemble::features_reader::{start_enabled, StartTarget};
    let Some((path, script)) = script() else {
        return;
    };
    let def = function_text(&script, "chat_mirror_start_enabled");
    assert!(
        def.is_some(),
        "chat_mirror_start_enabled not found in {path}"
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let mut rng = Rng(0x3c6e_f372_fe94_f82b);
    let targets = [
        (r"pub\s+mod\s+chat_mirror\s*;", StartTarget::ModChatMirror),
        (
            r"ChatMirror\s*::\s*start\s*\(",
            StartTarget::ChatMirrorStart,
        ),
    ];
    let mut files = Vec::new();
    for k in 0..rounds() * 3 {
        let f = dir.path().join(format!("s{k}.rs"));
        fs::write(&f, start_source(&mut rng)).expect("write");
        files.push(f);
    }
    files.push(dir.path().join("missing.rs"));
    let sh = dir.path().join("start.sh");
    fs::write(
        &sh,
        format!(
            "set -u\nexport LC_ALL=C\n{}while [ $# -gt 0 ]; do printf '%s\\n' \"$(chat_mirror_start_enabled \"$1\" \"$2\")\"; shift 2; done\n",
            def.unwrap_or_default()
        ),
    )
    .expect("script");
    let mut cmd = Command::new("bash");
    cmd.arg(&sh);
    let mut want_rows = Vec::new();
    for f in &files {
        for (pat, t) in &targets {
            cmd.arg(f).arg(pat);
            want_rows.push((f.clone(), *t));
        }
    }
    let out = cmd.output().expect("bash");
    assert!(
        out.status.success(),
        "bash: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).expect("utf8");
    let shell: Vec<&str> = text.lines().collect();
    assert_eq!(shell.len(), want_rows.len());
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for ((f, t), want) in want_rows.iter().zip(&shell) {
        let got = start_enabled(f, *t);
        assert_eq!(
            *want,
            got,
            "{t:?} on {}:\n{}",
            f.display(),
            fs::read_to_string(f).unwrap_or_default()
        );
        *seen.entry(format!("{t:?} {want}")).or_default() += 1;
    }
    for (v, n) in &seen {
        println!("COUNTS chat_mirror_start_enabled {n} x {v}");
    }
    assert!(seen.len() >= 5, "verdicts reached: {seen:?}");
}

#[test]
fn chat_mirror_pairing_matches_the_shell() {
    let Some((path, script)) = script() else {
        return;
    };
    let start = script.find("\nchat_mirror_core_owner=\"\"\n");
    assert!(start.is_some(), "the chat mirror block is not in {path}");
    let start = start.unwrap_or_default() + 1;
    let end_mark = "# End of chat mirror pairing.\n";
    let len = script[start..].find(end_mark).expect("block end") + end_mark.len();
    let blk = &script[start..start + len];
    let mut prims = String::new();
    for name in [
        "move_capability",
        "chat_mirror_core_version",
        "chat_mirror_rs_version",
        "chat_mirror_start_enabled",
    ] {
        let text = function_text(&script, name);
        assert!(text.is_some(), "{name} not found in {path}");
        prims.push_str(&text.unwrap_or_default());
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let prims_file = dir.path().join("chat-mirror.sh");
    fs::write(&prims_file, prims).expect("primitives");
    let body = format!(
        "set -euo pipefail\ndie() {{ echo \"assemble-release: $*\" >&2; exit 1; }}\n. \"$0\"\ntree=\"$1\"\nchat_mirror_paired=\"\"\n{blk}echo \"PASS ${{chat_mirror_paired:-none}}\"\n"
    );
    let lib_ok = "pub mod chat_mirror;\npub const FEATURES: &[&str] = &[\"rust-x\", \"rust-chat-mirror-v1\"];\n";
    let mut rng = Rng(0xa54f_f53a_5f1d_36f1);
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for round in 0..rounds() * 2 {
        let root = dir.path().join(format!("cm-{round}"));
        fs::create_dir_all(&root).expect("mkdir");
        maybe(
            &mut rng,
            &root,
            "core/server/index.cjs",
            &[
                "const m = require('./rust-chat-mirror.cjs');\n",
                "const m = require('./rust-chat-mirror.cjs');\n",
                "const m = require(\"./rust-chat-mirror.cjs\");\n",
            ],
        );
        maybe(
            &mut rng,
            &root,
            core_marker::CHAT_MIRROR.file,
            &[
                "module.exports.RUST_CHAT_MIRROR_OWNED = 'rust-chat-mirror-v1';\n",
                "module.exports.RUST_CHAT_MIRROR_OWNED = 'rust-chat-mirror-v1';\n",
                "module.exports.RUST_CHAT_MIRROR_OWNED = 'rust-chat-mirror-v2';\n",
            ],
        );
        maybe(&mut rng, &root, "rs/bins/noevia-server/src/lib.rs", &[
            lib_ok,
            lib_ok,
            lib_ok,
            "pub const FEATURES: &[&str] = &[\"rust-chat-mirror-v1\"];\n",
            "#[cfg(test)]\npub mod chat_mirror;\npub const FEATURES: &[&str] = &[\"rust-chat-mirror-v1\"];\n",
            "pub const FEATURES: &[&str] = &[\"rust-x\"];\n",
            "pub const FEATURES: &[&str] = &[\"rust-chat-mirror-v2\"];\n",
        ]);
        maybe(
            &mut rng,
            &root,
            "core/server/chat-change-journal.cjs",
            &[""],
        );
        if rng.below(4) == 0 {
            let _ = fs::remove_file(root.join("core/server/chat-change-journal.cjs"));
        }
        maybe(
            &mut rng,
            &root,
            "rs/crates/chat-mirror-sched/src/lib.rs",
            &[
                "pub const MARKER: &str = \"noevia-chat-mirror-scheduler/1\";\n",
                "pub const MARKER: &str = \"noevia-chat-mirror-scheduler/1\";\n",
                "pub const MARKER: &str = \"noevia-chat-mirror-scheduler/2\";\n",
            ],
        );
        maybe(
            &mut rng,
            &root,
            "rs/bins/noevia-server/src/main.rs",
            &[
                "fn main() { ChatMirror::start(c); }\n",
                "fn main() { ChatMirror::start(c); }\n",
                "#[cfg(test)]\nfn main() { ChatMirror::start(c); }\n",
            ],
        );
        // Round 0 is one fully moved tree, so `PASS rust` is reached whatever the seed gives.
        if round == 0 {
            put(
                &root,
                "core/server/index.cjs",
                "const m = require('./rust-chat-mirror.cjs');\n",
            );
            put(
                &root,
                core_marker::CHAT_MIRROR.file,
                "module.exports.RUST_CHAT_MIRROR_OWNED = 'rust-chat-mirror-v1';\n",
            );
            put(&root, "rs/bins/noevia-server/src/lib.rs", lib_ok);
            let _ = fs::remove_file(root.join("core/server/chat-change-journal.cjs"));
            put(
                &root,
                "rs/crates/chat-mirror-sched/src/lib.rs",
                "pub const MARKER: &str = \"noevia-chat-mirror-scheduler/1\";\n",
            );
            put(
                &root,
                "rs/bins/noevia-server/src/main.rs",
                "fn main() { ChatMirror::start(c); }\n",
            );
        }
        let out = Command::new("bash")
            .env("LC_ALL", "C")
            .arg("-c")
            .arg(&body)
            .arg(&prims_file)
            .arg(&root)
            .output()
            .expect("bash runs");
        let shell = if out.status.success() {
            String::from_utf8_lossy(&out.stdout).trim_end().to_string()
        } else {
            String::from_utf8_lossy(&out.stderr)
                .lines()
                .last()
                .unwrap_or_default()
                .to_string()
        };
        let rust = match marker_pairings::chat_mirror_pairing_with(&root, &node_vm::evaluate) {
            Ok(true) => "PASS rust".to_string(),
            Ok(false) => "PASS none".to_string(),
            Err(m) => format!("assemble-release: {m}"),
        };
        assert_eq!(shell, rust, "tree {}", root.display());
        *seen.entry(shell).or_default() += 1;
    }
    for (v, n) in &seen {
        println!("COUNTS chat_mirror_pairing {n} x {v}");
    }
    assert!(
        seen.contains_key("PASS rust") && seen.contains_key("PASS none") && seen.len() >= 5,
        "verdicts reached: {seen:?}"
    );
}

/// `auto` runs the auto-roles write pairing only before the pairings that follow it in the script.
#[test]
fn cli_auto_runs_auto_roles_only_where_the_script_does() {
    let bin = env!("CARGO_BIN_EXE_release-assemble");
    let dir = tempfile::tempdir().expect("tempdir");
    // A bridge without its FEATURES entry: the auto-roles write pairing refuses (node or not).
    put(
        dir.path(),
        core_marker::AUTO_ROLES_WRITE.file,
        "const x = 1;\n",
    );
    let out = Command::new(bin)
        .args(["pairing", "toolbox-picker"])
        .arg(dir.path())
        .arg("auto")
        .output()
        .expect("run");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = Command::new(bin)
        .args(["pairing", "close-out"])
        .arg(dir.path())
        .arg("auto")
        .output()
        .expect("run");
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr).trim_end(),
        "assemble-release: auto-roles write ownership pairing: ambiguous or unknown capability marker"
    );
}
