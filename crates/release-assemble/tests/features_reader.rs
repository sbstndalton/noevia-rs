//! The strict FEATURES readers (`src/features_reader.rs`) against the shell functions they port, read verbatim
//! from `$ASSEMBLE_RELEASE_SH` (noevia's deploy/tools/assemble-release.sh) and run with bash and node over
//! generated lib.rs files: every reader's verdict must be equal on every file, and each reader must reach
//! `none`, `invalid` and its versions.
//!
//! Without `ASSEMBLE_RELEASE_SH`, bash or node the comparison is skipped (a failure under
//! `FEATURES_READER_ORACLE_REQUIRED=1` or `RELEASE_ASSEMBLE_ORACLES_REQUIRED=1`).
//! `FEATURES_READER_ROUNDS` sets the number of files (default 160; each costs ten node runs).

#![cfg(unix)]
#![allow(clippy::indexing_slicing, clippy::expect_used)]

mod common;

use release_assemble::features_reader::{self, Reader, ALL};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::process::Command;

fn required() -> bool {
    [
        "FEATURES_READER_ORACLE_REQUIRED",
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
    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        xs[self.below(xs.len())]
    }
}

const MARKS: &[&str] = &[
    "rust-mcp-discovery",
    "rust-mcp-discovery-v2",
    "rust-auto-roles-write",
    "auto-roles",
    "noevia-maintenance-lease-authority/1",
    "noevia-maintenance-lease-authority/2",
    "noevia-maintenance-lease-authority/3",
    "noevia-inference-admission-authority/1",
    "noevia-inference-admission-authority/2",
    "rust-chat-mirror-v1",
    "rust-chat-mirror-v2",
    "rust-residual-fallbacks-v1",
    "rust-residual-fallbacks",
    "rust-source-startup-v1",
    "rust-dav-listener-v1",
    "rust-dav-listener-v0",
    "rust-index-outbox-v1",
    "rust-index-outbox-v3",
    "rust-index-outbox-v4",
    "rust-media-background-v1",
    "rust-media-background-v",
    "rust-chat-edge",
];

const PREFIXES: &[&str] = &[
    "",
    "//! The front.\n",
    "#![forbid(unsafe_code)]\n",
    "#![cfg(test)]\n",
    "#![cfg_attr(docsrs, feature(doc_cfg))]\n",
    "#![cfg_attrs]\n",
    "#![doc = \"x\"]\n",
    "pub mod a;\n",
    "mod m {\n",
    "fn f() { let _ = 'x'; let _ = '\\''; let _ = \"}\"; }\n",
    "/* nested /* comment */ \"rust-mcp-discovery\" */\n",
    "/* open comment\n",
    "const ALIAS: &str = \"@MARK@\";\n",
    "static FEATURES_NOTE: &str = \"FEATURES\";\n",
    "fn g<'a>(x: &'a str) -> &'a str { x }\n",
    "let r = r#\"raw \"@MARK@\" text\"#;\n",
    "let b = b\"@MARK@\";\n",
    "(\n",
    "fn h() { let _ = ('😀', '\"'); }\n",
    "\u{FEFF}\u{A0}\r\n",
    "\u{85}#![forbid(unsafe_code)]\u{2028}\n",
    "const Z: &str = \"\u{0}0\u{0}\";\n",
    "\u{0}7\u{0}\n",
];

const ATTRS: &[&str] = &[
    "",
    "",
    "",
    "/// The capabilities.\n",
    "#[doc = \"list\"]\n",
    "#[allow(dead_code)]\n",
    "#[allow(a(b))]\n",
    "#[allow(x)] #![y]\n",
    "#[inline]\n",
    "#[cfg(feature = \"x\")]\n",
    "# [doc = \"spaced\"]\n",
];

const HEADS: &[&str] = &[
    "pub const FEATURES: &[&str] = &[",
    "pub const FEATURES: &[&str] = &[",
    "pub  const\tFEATURES : & [ & str ] = & [",
    "pub const FEATURES: &[&'static str] = &[",
    "pub static FEATURES: &[&str] = &[",
    "const FEATURES: &[&str] = &[",
];

fn entry(rng: &mut Rng) -> String {
    let mark = rng.pick(MARKS);
    match rng.below(16) {
        0 => format!("r\"{mark}\""),
        1 => format!("b\"{mark}\""),
        2 => format!("#[cfg(x)] \"{mark}\""),
        3 => "crate::CAPABILITY".to_string(),
        4 => "server_projects :: source_jobs::SOURCE_JOBS_STORE_MARKER".to_string(),
        5 => "server_projects::research_jobs::RESEARCH_JOBS_STORE_MARKER".to_string(),
        6 => format!("/* \"{mark}\" */ \"rust-other\""),
        7 => format!("\"{}\"", mark.replacen('-', "\\x2d", 1)),
        8 => format!("\"{}\"", mark.replacen('-', "\\u{2_d}", 1)),
        9 => "\"bad \\q escape\"".to_string(),
        10 => format!("concat!(\"{mark}\", \"\")"),
        11 => "\"rust-plain\"".to_string(),
        12 => format!("\"{mark}\\\n    \""),
        _ => format!("\"{mark}\""),
    }
}

fn generate(rng: &mut Rng) -> String {
    let mut s = String::new();
    for _ in 0..rng.below(3) {
        s.push_str(rng.pick(PREFIXES));
    }
    let decls = match rng.below(10) {
        0 => 0,
        1 => 2,
        _ => 1,
    };
    for _ in 0..decls {
        s.push_str(rng.pick(ATTRS));
        s.push_str(rng.pick(HEADS));
        let n = rng.below(5);
        let entries: Vec<String> = (0..n).map(|_| entry(rng)).collect();
        s.push_str(&entries.join(", "));
        if rng.below(3) == 0 {
            s.push(',');
        }
        match rng.below(12) {
            0 => {}
            1 => s.push_str("];\n}\n"),
            _ => s.push_str("];\n"),
        }
    }
    if rng.below(4) == 0 {
        s.push_str(rng.pick(PREFIXES));
    }
    let alias = rng.pick(MARKS);
    s.replace("@MARK@", alias)
}

#[test]
fn features_readers_match_the_shell() {
    let Ok(script_path) = std::env::var("ASSEMBLE_RELEASE_SH") else {
        return skip("features_readers_match_the_shell: ASSEMBLE_RELEASE_SH not set");
    };
    if !tool("bash") || !tool("node") {
        return skip("features_readers_match_the_shell: bash or node missing");
    }
    let script = fs::read_to_string(&script_path).expect("read ASSEMBLE_RELEASE_SH");
    let mut defs = String::new();
    for r in ALL {
        let text = function_text(&script, r.shell_name());
        assert!(
            text.is_some(),
            "{} not found in {script_path}",
            r.shell_name()
        );
        let text = text.unwrap_or_default();
        defs.push_str(&text);
    }
    let rounds: usize = std::env::var("FEATURES_READER_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(160);
    let dir = tempfile::tempdir().expect("tempdir");
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut files = Vec::new();
    for k in 0..rounds {
        let path = dir.path().join(format!("lib{k}.rs"));
        fs::write(&path, generate(&mut rng)).expect("write");
        files.push(path);
    }
    // A missing file and a directory are none on both sides.
    // One known-good file per reader, so every reader's version path is compared too.
    let good: &[(&str, &str)] = &[
        ("", "\"rust-mcp-discovery\""),
        ("", "\"rust-auto-roles-write\""),
        ("", "\"noevia-maintenance-lease-authority/2\""),
        ("", "\"noevia-inference-admission-authority/1\""),
        ("", "\"rust-chat-mirror-v1\""),
        ("", "server_projects::source_jobs::SOURCE_JOBS_STORE_MARKER, \"rust-residual-fallbacks-v1\""),
        ("/// list\n#[allow(dead_code)]\n", "\"rust-source-startup-v1\""),
        ("#[doc = \"x\"]\n", "\"rust-dav-listener-v1\""),
        ("", "\"rust-index-outbox-v3\""),
        ("", "\"rust-media-background-v1\", crate::OTHER"),
    ];
    for (k, (attr, entry)) in good.iter().enumerate() {
        let path = dir.path().join(format!("good{k}.rs"));
        let text = format!("#![forbid(unsafe_code)]\nmod a;\n{attr}pub const FEATURES: &[&str] = &[\"rust-x\", {entry},];\n");
        fs::write(&path, text).expect("write");
        files.push(path);
    }
    files.push(dir.path().join("missing.rs"));
    files.push(dir.path().to_path_buf());
    let mut body = String::from("set -u\nexport LC_ALL=C\n");
    body.push_str(&defs);
    body.push_str("for f in \"$@\"; do\n");
    for r in ALL {
        body.push_str(&format!(
            "  printf '%s\\n' \"$({} \"$f\")\"\n",
            r.shell_name()
        ));
    }
    body.push_str("done\n");
    let script_file = dir.path().join("readers.sh");
    fs::write(&script_file, body).expect("write script");
    let out = Command::new("bash")
        .arg(&script_file)
        .args(&files)
        .output()
        .expect("run bash");
    assert!(
        out.status.success(),
        "bash: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).expect("utf8");
    let shell: Vec<&str> = text.lines().collect();
    assert_eq!(
        shell.len(),
        files.len() * ALL.len(),
        "one verdict per file and reader"
    );
    let mut seen: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    let mut diffs = Vec::new();
    for (fi, f) in files.iter().enumerate() {
        for (ri, r) in ALL.iter().enumerate() {
            let want = shell[fi * ALL.len() + ri];
            let got = features_reader::read(*r, f);
            seen.entry(r.name()).or_default().insert(want.to_string());
            if want != got {
                let src = fs::read_to_string(f).unwrap_or_default();
                diffs.push(format!(
                    "{} on {}: shell {want}, rust {got}\n{src}",
                    r.name(),
                    f.display()
                ));
            }
        }
    }
    for (name, verdicts) in &seen {
        println!("COUNTS features_reader {name}: {verdicts:?}");
    }
    assert!(
        diffs.is_empty(),
        "{} differences, first:\n{}",
        diffs.len(),
        diffs[0]
    );
    for r in ALL {
        let got = &seen[r.name()];
        assert!(
            got.contains("none") && got.contains("invalid") && got.len() > 2,
            "{} reached {got:?}",
            r.name()
        );
    }
}

#[test]
fn cli_prints_one_verdict() {
    let dir = tempfile::tempdir().expect("tempdir");
    let lib = dir.path().join("lib.rs");
    fs::write(
        &lib,
        "pub const FEATURES: &[&str] = &[\"noevia-maintenance-lease-authority/2\"];\n",
    )
    .expect("write");
    let bin = env!("CARGO_BIN_EXE_release-assemble");
    let run = |reader: &str| {
        Command::new(bin)
            .args(["features-version", reader])
            .arg(&lib)
            .output()
            .expect("run")
    };
    let out = run("maintenance-lease");
    assert!(out.status.success());
    assert_eq!(out.stdout, b"v2");
    let out = run("lease_rs_version");
    assert_eq!(out.stdout, b"v2");
    let out = run("discovery");
    assert_eq!(out.stdout, b"none");
    let out = run("bogus");
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        Reader::by_name("media_rs_version"),
        Some(Reader::MediaBackground)
    );
}

fn tree_with(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    for (rel, text) in files {
        let path = dir.path().join(rel);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, text).expect("write");
    }
    dir
}

const INDEX: &str = "core/server/index.cjs";
const LIB: &str = "rs/bins/noevia-server/src/lib.rs";
const CORE_REQUIRE: &str =
    "const d = require('./mcp-native-discovery.cjs');\ncreateChatFactsPublisher();\n";
const FRONT_V1: &str = "pub const FEATURES: &[&str] = &[\"rust-mcp-discovery\"];\n";

#[test]
fn discovery_pairing_follows_the_script() {
    use features_reader::{discovery_deferred, discovery_pairing, Discovery};
    let empty = tree_with(&[]);
    assert_eq!(discovery_pairing(empty.path()), Ok(Discovery::default()));
    let moved = tree_with(&[
        (INDEX, CORE_REQUIRE),
        (LIB, FRONT_V1),
        (
            "core/server/mcp-native-discovery.cjs",
            "module.exports = {};\n",
        ),
    ]);
    let d = discovery_pairing(moved.path()).expect("moved pair passes");
    assert!(d.rs_owner && !d.deferred_invalid);
    let core_only = tree_with(&[(INDEX, CORE_REQUIRE)]);
    assert_eq!(
        discovery_pairing(core_only.path()),
        Err("MCP discovery ownership pairing: Core and Rust must move together".to_string())
    );
    let gated = tree_with(&[(
        LIB,
        "pub const FEATURES: &[&str] = &[#[cfg(x)] \"rust-mcp-discovery\"];\n",
    )]);
    assert_eq!(
        discovery_pairing(gated.path()),
        Err("MCP discovery ownership pairing: invalid Rust capability".to_string())
    );
    // An unprovable declaration that never names the capability is deferred, then refused.
    let deferred = tree_with(&[(
        LIB,
        "#![cfg(test)]\npub const FEATURES: &[&str] = &[\"rust-x\"];\n",
    )]);
    let d = discovery_pairing(deferred.path()).expect("deferred");
    assert!(d.deferred_invalid && !d.rs_owner);
    assert!(discovery_deferred(d).is_err());
    let missing_client = tree_with(&[(INDEX, CORE_REQUIRE), (LIB, FRONT_V1)]);
    assert_eq!(
        discovery_pairing(missing_client.path()),
        Err("MCP discovery ownership pairing: missing the discovery client".to_string())
    );
    let still = tree_with(&[
        (INDEX, CORE_REQUIRE),
        (LIB, FRONT_V1),
        ("core/server/mcp-native-discovery.cjs", ""),
        (
            "core/server/mcp-wiring.cjs",
            "async function discoverOneServer() {}\n",
        ),
    ]);
    assert_eq!(
        discovery_pairing(still.path()),
        Err("MCP discovery ownership pairing: Core still discovers".to_string())
    );
    let bridge = tree_with(&[
        (INDEX, CORE_REQUIRE),
        (LIB, FRONT_V1),
        ("core/server/mcp-native-discovery.cjs", ""),
        ("core/server/rust-toolbox-picker-facts.cjs", ""),
    ]);
    assert_eq!(
        discovery_pairing(bridge.path()),
        Err("MCP discovery ownership pairing: the picker facts bridge is gone".to_string())
    );
}

#[test]
fn cli_mcp_discovery_and_auto_verdicts() {
    let bin = env!("CARGO_BIN_EXE_release-assemble");
    let core_only = tree_with(&[(INDEX, CORE_REQUIRE)]);
    let out = Command::new(bin)
        .args(["pairing", "mcp-discovery"])
        .arg(core_only.path())
        .output()
        .expect("run");
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr).trim_end(),
        "assemble-release: MCP discovery ownership pairing: Core and Rust must move together"
    );
    let empty = tree_with(&[]);
    for args in [
        ["pairing", "mcp-discovery"].as_slice(),
        ["pairing", "toolbox-picker"].as_slice(),
    ] {
        let mut cmd = Command::new(bin);
        cmd.args(args).arg(empty.path());
        if args[1] == "toolbox-picker" {
            cmd.arg("auto");
        }
        let out = cmd.output().expect("run");
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let out = Command::new(bin)
        .args(["pairing", "mcp-views"])
        .arg(core_only.path())
        .arg("auto")
        .output()
        .expect("run");
    assert_eq!(
        out.status.code(),
        Some(1),
        "the discovery refusal comes first"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stderr).trim_end(),
        "assemble-release: MCP discovery ownership pairing: Core and Rust must move together"
    );
    // An unknown or non-route name with auto is bad usage, not the discovery refusal.
    for name in ["bogus", "mcp-discovery"] {
        let out = Command::new(bin)
            .args(["pairing", name])
            .arg(core_only.path())
            .arg("auto")
            .output()
            .expect("run");
        assert_eq!(out.status.code(), Some(2), "{name}");
    }
}

const GUARDS: &str = include_str!("../fixtures/assemble-release-guards-excerpt.sh");
const DEFERRED_LINE: &str =
    "[ \"$md_rs_deferred\" != invalid ] || die \"MCP discovery ownership pairing: invalid Rust capability\"\n";

/// The script's discovery block: from its `# Row T` comment up to the Diary backup pair that follows it.
fn discovery_block(script: &str) -> Option<String> {
    let start = script.find("# Row T: MCP tool discovery is native")?;
    let len = script
        .get(start..)?
        .find("# Diary backup must move as a pair")?;
    script.get(start..start + len).map(str::to_string)
}

fn pick_file(rng: &mut Rng, root: &std::path::Path, rel: &str, variants: &[&str]) {
    let k = rng.below(variants.len() + 1);
    if let Some(text) = variants.get(k) {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, text).expect("write");
    }
}

#[test]
fn discovery_pairing_matches_the_shell() {
    let Ok(script_path) = std::env::var("ASSEMBLE_RELEASE_SH") else {
        return skip("discovery_pairing_matches_the_shell: ASSEMBLE_RELEASE_SH not set");
    };
    if !tool("bash") || !tool("node") {
        return skip("discovery_pairing_matches_the_shell: bash or node missing");
    }
    let script = fs::read_to_string(&script_path).expect("read ASSEMBLE_RELEASE_SH");
    let block = discovery_block(&script);
    assert!(
        block.is_some(),
        "the discovery block is not in {script_path}"
    );
    assert!(
        script.contains(DEFERRED_LINE),
        "the deferred refusal is not in {script_path}"
    );
    let reader = function_text(&script, "discovery_rs_version");
    assert!(
        reader.is_some(),
        "discovery_rs_version is not in {script_path}"
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let prims = dir.path().join("primitives.sh");
    fs::write(&prims, format!("{GUARDS}{}", reader.unwrap_or_default())).expect("primitives");
    let body = format!(
        "set -euo pipefail\ndie() {{ echo \"assemble-release: $*\" >&2; exit 1; }}\n. \"$0\"\ntree=\"$1\"\n{}{DEFERRED_LINE}echo PASS\n",
        block.unwrap_or_default()
    );
    let rounds: usize = std::env::var("FEATURES_READER_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(160);
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for round in 0..rounds {
        let root = dir.path().join(format!("t{round}"));
        fs::create_dir_all(&root).expect("mkdir");
        pick_file(&mut rng, &root, INDEX, &[
            "const d = require('./mcp-native-discovery.cjs');\ncreateChatFactsPublisher();\n",
            "const d = require('./mcp-native-discovery.cjs');\n",
            "// require('./mcp-native-discovery.cjs')\ncreateChatFactsPublisher();\n",
            "const d = require('./mcp-native-discovery.cjs');\ncreateChatFactsPublisher();\ncreateMcpDiscoveryPublisher();\n",
            "const d = require('./mcp-native-discovery.cjs');\ncreateChatFactsPublisher();\n// createMcpDiscoveryPublisher();\n",
            "createChatFactsPublisher();\n",
        ]);
        pick_file(&mut rng, &root, LIB, &[
            FRONT_V1,
            FRONT_V1,
            "pub const FEATURES: &[&str] = &[\"rust-x\"];\n",
            "pub const FEATURES: &[&str] = &[#[cfg(x)] \"rust-mcp-discovery\"];\n",
            "#![cfg(test)]\npub const FEATURES: &[&str] = &[\"rust-x\"];\n",
            "// rust-mcp-discovery\n#![cfg(test)]\npub const FEATURES: &[&str] = &[\"rust-x\"];\n",
            "pub const FEATURES: &[&str] = &[\"rust-mcp-discovery-v2\"];\n",
            "fn main() {}\n",
        ]);
        pick_file(
            &mut rng,
            &root,
            "core/server/mcp-native-discovery.cjs",
            &["", ""],
        );
        pick_file(
            &mut rng,
            &root,
            "core/server/mcp-wiring.cjs",
            &[
                "async function discoverOneServer() {}\n",
                "function  discoverOneServer() {}\n",
                "// function discoverOneServer() {}\n",
                "function other() {}\n",
            ],
        );
        pick_file(
            &mut rng,
            &root,
            "core/server/rust-toolbox-picker-facts.cjs",
            &[""],
        );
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
        let rust = match features_reader::discovery_pairing(&root).and_then(|d| {
            features_reader::discovery_deferred(d)?;
            Ok(())
        }) {
            Ok(()) => "PASS".to_string(),
            Err(m) => format!("assemble-release: {m}"),
        };
        assert_eq!(shell, rust, "tree {}", root.display());
        *seen.entry(shell).or_default() += 1;
    }
    for (v, n) in &seen {
        println!("COUNTS discovery_pairing {n} x {v}");
    }
    assert!(
        seen.contains_key("PASS") && seen.len() >= 6,
        "verdicts reached: {seen:?}"
    );
}
