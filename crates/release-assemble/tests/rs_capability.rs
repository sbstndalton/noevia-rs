//! The capability reader against the helper's own recorded fixtures (noevia df816a8a
//! deploy/tools/fixtures/rs-capability/cases.json and branch-markers.json, copied unchanged), expanded the
//! way test-rs-capability.cjs expands them, and the shell adapter's cases (test-rs-capability.sh) on files.
#![allow(clippy::indexing_slicing, clippy::expect_used)]
#[path = "support/mini_json.rs"]
mod mini_json;

use release_assemble::rs_capability::{detect, tree_version, version};
use std::collections::BTreeSet;
use std::path::Path;

const CASES: &str = include_str!("fixtures/rs-capability/cases.json");
const MARKERS: &str = include_str!("fixtures/rs-capability/branch-markers.json");

struct Case {
    name: String,
    source: String,
    declaration: String,
    capability: String,
    origin: String,
    expected: String,
    features: Option<BTreeSet<String>>,
}

fn cases() -> Vec<Case> {
    let all = mini_json::parse(CASES).expect("cases.json");
    let field = |c: &mini_json::Json, k: &str| c.get(k).and_then(|v| v.str()).unwrap_or_default().to_string();
    all.arr()
        .expect("an array")
        .iter()
        .map(|c| Case {
            name: field(c, "name"),
            source: field(c, "source"),
            declaration: field(c, "declaration"),
            capability: field(c, "capability"),
            origin: field(c, "origin"),
            expected: field(c, "expected"),
            features: c.get("features").and_then(|f| f.arr()).map(|a| {
                a.iter().filter_map(|x| x.str().map(str::to_string)).collect()
            }),
        })
        .collect()
}

/// test-rs-capability.cjs: each `new` case (but the two lifetime ones) once more per branch marker.
fn expanded() -> Vec<Case> {
    let mut all = cases();
    let markers = mini_json::parse(MARKERS).expect("branch-markers.json");
    let matrix: Vec<(String, String, String, String, Option<BTreeSet<String>>)> = all
        .iter()
        .filter(|c| c.origin == "new" && c.name != "new:static-lifetime" && c.name != "new:char-lifetime")
        .map(|c| (c.name.clone(), c.source.clone(), c.declaration.clone(), c.expected.clone(), c.features.clone()))
        .collect();
    for m in markers.arr().expect("an array") {
        let marker = m.str().expect("a string");
        let first = marker.chars().next().expect("non-empty") as u32;
        let rest: String = marker.chars().skip(1).collect();
        for (name, source, declaration, expected, features) in &matrix {
            let source = source
                .replace("cap", marker)
                .replace("c\\x61p", &format!("\\x{first:x}{rest}"))
                .replace("c\\u{61}p", &format!("\\u{{{first:x}}}{rest}"));
            all.push(Case {
                name: format!("branch-matrix:{marker}:{name}"),
                source,
                declaration: declaration.clone(),
                capability: marker.to_string(),
                origin: "matrix".to_string(),
                expected: expected.clone(),
                features: features.clone(),
            });
        }
    }
    all
}

#[test]
fn every_recorded_case_matches_the_helper() {
    let all = expanded();
    assert!(all.len() > 448, "the matrix expanded ({} cases)", all.len());
    let mut failures = Vec::new();
    for c in &all {
        let got = detect(&c.source, &c.declaration, &c.capability, c.features.as_ref());
        if got.split('(').next() != Some(c.expected.as_str()) {
            failures.push(format!("{}: expected {} got {got}: {:?}", c.name, c.expected, c.source));
        }
    }
    assert!(failures.is_empty(), "{} of {} differ:\n{}", failures.len(), all.len(), failures.join("\n"));
}

#[test]
fn the_recorded_fixture_is_the_one_copied() {
    let all = cases();
    assert_eq!(all.len(), 448);
    let count = |e: &str| all.iter().filter(|c| c.expected == e).count();
    assert_eq!((count("v1"), count("legacy"), count("invalid")), (183, 141, 124));
}

fn write(path: &Path, text: &str) {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).expect("mkdir");
    }
    std::fs::write(path, text).expect("write");
}

#[test]
fn shell_adapter_cases() {
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("source.rs");
    let build = dir.path().join("missing.Dockerfile");
    write(&src, "mod unrelated { #![cfg(test)] fn helper() {} }\npub const FEATURES: &[&str] = &[\"cap\"];\n");
    assert_eq!(version(&src, "FEATURES", "cap", &build), "v1");
    assert_eq!(version(&src, "FEATURES", "absent", &build), "legacy");
    write(&src, "const ALIAS: &str = \"cap\"; pub const FEATURES: &[&str] = &[ALIAS];\n");
    assert_eq!(version(&src, "FEATURES", "cap", &build), "legacy");
    assert_eq!(version(&dir.path().join("absent"), "FEATURES", "cap", &build), "legacy");
    // A queried cfg with no derivable build is never absence.
    write(&src, "pub const FEATURES: &[&str] = &[#[cfg(feature = \"rust-storage-reads\")] \"cap\"];\n");
    assert_eq!(version(&src, "FEATURES", "cap", &build), "invalid(production-features-underivable)");
    // Unreadable (a directory) is invalid, not legacy.
    let as_dir = dir.path().join("dir.rs");
    std::fs::create_dir(&as_dir).expect("mkdir");
    assert_eq!(version(&as_dir, "FEATURES", "cap", &build), "invalid(read)");
    #[cfg(unix)]
    {
        let link = dir.path().join("dangling.rs");
        std::os::unix::fs::symlink(dir.path().join("nowhere"), &link).expect("symlink");
        assert_eq!(version(&link, "FEATURES", "cap", &build), "legacy");
    }
}

#[test]
fn tree_version_reads_the_front_lib() {
    let dir = tempfile::tempdir().expect("tempdir");
    let t = dir.path();
    assert_eq!(tree_version(t, "FEATURES", "reranker-settings-v1"), "legacy");
    write(
        &t.join("rs/bins/noevia-server/src/lib.rs"),
        "pub const FEATURES: &[&str] = &[\n    \"reranker-settings-v1\",\n    \"rust-inference-machines\",\n];\n",
    );
    assert_eq!(tree_version(t, "FEATURES", "reranker-settings-v1"), "v1");
    assert_eq!(tree_version(t, "FEATURES", "rust-inference-machines"), "v1");
    assert_eq!(tree_version(t, "FEATURES", "rust-model-downloads-read"), "legacy");
}
