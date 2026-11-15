//! The Dockerfile feature proof (council p23) against the helper's own tests: every probe of noevia
//! deploy/tools/test-rs-feature-proof.cjs and the `featureCases` of test-rs-capability.cjs (noevia df816a8a),
//! on the copied fixtures (production.Dockerfile, production-Cargo.toml, build/web.Dockerfile as web.Dockerfile).
//! Then a node differential when `ASSEMBLE_RELEASE_SH` names the real script (its lib/rs-capability.cjs is the
//! oracle): the helper's `deriveFeatures` and ours over the probes plus line-level mutations of both real
//! Dockerfiles (skipped without node, failed under `RELEASE_ASSEMBLE_ORACLES_REQUIRED=1`).
#![allow(clippy::expect_used, clippy::indexing_slicing, clippy::panic)]
mod common;
#[path = "support/mini_json.rs"]
mod mini_json;

use release_assemble::dockerfile_features::{instructions, prove_features};
use release_assemble::rs_capability::{derive_features, detect};
use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

const ACTUAL: &str = include_str!("fixtures/rs-capability/production.Dockerfile");
const PRODUCTION_CARGO: &str = include_str!("fixtures/rs-capability/production-Cargo.toml");
const WEB: &str = include_str!("fixtures/rs-capability/web.Dockerfile");
const MINIMAL: &str = "[features]\nrust-reasoning-settings=[]\nrust-routing-mode=[]\n";
const BUILD: &str = "cargo build --release --locked -p noevia-server --features rust-reasoning-settings,rust-routing-mode";

fn cargo() -> String {
    format!("{MINIMAL}default=[\"default-only\"]\ndefault-only=[]\n")
}

struct Df<'a> {
    build: &'a str,
    extra: &'a str,
    runtime_extra: &'a str,
    copy: &'a str,
    tail: &'a str,
}

impl Default for Df<'_> {
    fn default() -> Self {
        Df {
            build: BUILD,
            extra: "",
            runtime_extra: "",
            copy: "COPY --from=front /out/ /usr/local/bin/",
            tail: "FROM runtime AS production",
        }
    }
}

/// The test's `df({...})`.
fn df(o: Df<'_>) -> String {
    [
        "FROM rust:1.99-slim-bookworm AS front",
        "ENV RUSTUP_TOOLCHAIN=1.99.0 CARGO_TERM_COLOR=never",
        "COPY rs/ /src/",
        "WORKDIR /src",
        &format!("RUN mkdir -p /out && {} && cp target/release/noevia-server /out/noevia-server", o.build),
        o.extra,
        "FROM node:22-bookworm AS runtime",
        "WORKDIR /app",
        o.copy,
        o.runtime_extra,
        o.tail,
        "",
    ]
    .join("\n")
}

fn d() -> String {
    df(Df::default())
}

/// `null` or a set holding every `yes` and none of the `no` features.
enum Want<'a> {
    Null,
    Set { yes: &'a [&'a str], no: &'a [&'a str] },
}

fn set<'a>(yes: &'a [&'a str], no: &'a [&'a str]) -> Want<'a> {
    Want::Set { yes, no }
}

/// Every (build, manifest) pair the probes use, for the node differential.
#[derive(Default)]
struct Probes {
    seen: Vec<(String, String)>,
    count: usize,
    failures: Vec<String>,
}

impl Probes {
    fn check(&mut self, name: &str, text: &str, want: Want<'_>, manifest: &str) {
        let got = derive_features(text, manifest);
        let ok = match (&want, &got) {
            (Want::Null, None) => true,
            (Want::Set { yes, no }, Some(set)) => {
                yes.iter().all(|f| set.contains(*f)) && no.iter().all(|f| !set.contains(*f))
            }
            _ => false,
        };
        if !ok {
            self.failures.push(format!("{name}: got {got:?}"));
        }
        self.seen.push((text.to_string(), manifest.to_string()));
        self.count += 1;
    }
}

fn feature_proof_probes() -> Probes {
    let mut p = Probes::default();
    let c = cargo();
    p.check("plain literal build", &d(), set(&["rust-reasoning-settings", "default-only"], &[]), &c);
    p.check(
        "active comment/continuation",
        &df(Df {
            build: "cargo  build --release \\\n # --features imaginary\n -p noevia-server \\\n --features rust-routing-mode",
            ..Df::default()
        }),
        set(&["rust-routing-mode", "default-only"], &["imaginary", "rust-reasoning-settings"]),
        &c,
    );
    p.check(
        "no-feature build uses only defaults",
        &df(Df { build: "cargo build --release -p noevia-server", ..Df::default() }),
        set(&["default-only"], &["rust-routing-mode"]),
        &c,
    );
    p.check(
        "no defaults uses only listed features",
        &df(Df {
            build: "cargo build --release --package=noevia-server --bin noevia-server -F noevia-server/rust-routing-mode --no-default-features",
            ..Df::default()
        }),
        set(&["rust-routing-mode"], &["default", "default-only", "rust-reasoning-settings"]),
        &c,
    );
    p.check("absent default never invented", &d(), set(&[], &["default"]), MINIMAL);
    p.check(
        "explicit empty default exists",
        &d(),
        set(&["default"], &["default-only"]),
        &format!("{MINIMAL}default=[]\n"),
    );
    for extra in [
        "RUN cargo build --release -p noevia-server --no-default-features",
        "RUN cargo  build --release -p noevia-server --features rust-routing-mode",
        "RUN cargo\tbuild --release -p noevia-server",
        "RUN cargo build --release",
        "RUN cargo install --path bins/noevia-server",
        "COPY patched /src/target/release/noevia-server",
        "COPY rogue /out/",
        "RUN rm /out/noevia-server",
        "SHELL [\"/bin/bash\",\"-c\"]",
        "ONBUILD RUN true",
    ] {
        p.check(&format!("extra producer or rewrite {extra}"), &df(Df { extra, ..Df::default() }), Want::Null, &c);
    }
    let unsupported = [
        format!("{BUILD}; cargo  build --release -p noevia-server --no-default-features"),
        format!("{BUILD} && cargo\tbuild --release -p noevia-server"),
        format!("{BUILD} && cp /legacy/noevia-server target/release/noevia-server"),
        "cargo build --release -p noevia-server --features ${FRONT_FEATURES}".to_string(),
        "cargo build --release -p noevia-server --features rust-routing-mode,${FRONT_FEATURES}".to_string(),
        "cargo build --release -p noevia-server --features \"rust-routing-mode,$FRONT_FEATURES\"".to_string(),
        "cargo build --release -p noevia-server --features `echo rust-routing-mode`".to_string(),
        "cargo build --release -p noevia-server --features rust-*".to_string(),
        "cargo build --release=true -p noevia-server".to_string(),
        "cargo build --release -p noevia-server --no-default-features=true".to_string(),
        "cargo build --release -p noevia-server --target x86_64-unknown-linux-musl".to_string(),
        "cargo build --release --workspace".to_string(),
        "cargo build --release -p noevia-server --all-features".to_string(),
        "cargo +nightly build --release -p noevia-server".to_string(),
        "cargo xtask build".to_string(),
        "cargo build --release".to_string(),
        "cargo install --path bins/noevia-server".to_string(),
        format!("sh -c \"{BUILD}\""),
        "make build".to_string(),
        format!("false || {BUILD}"),
        format!("({BUILD})"),
        format!("if true; then {BUILD}; fi"),
        format!("{BUILD} || true"),
        format!("{BUILD} &"),
        format!("true; {BUILD}"),
        format!("{BUILD} > target/release/noevia-server"),
    ];
    for build in &unsupported {
        p.check(&format!("unsupported build {build}"), &df(Df { build, ..Df::default() }), Want::Null, &c);
    }
    for runtime_extra in [
        "COPY --from=front /out/ /usr/local/bin/",
        "ADD rogue /usr/local/bin/",
        "COPY rogue /usr/local/",
        "RUN cp /bin/true /usr/local/bin/noevia-server",
        "RUN ln -sf /bin/true /usr/local/bin/noevia-server",
        "ONBUILD COPY x y",
        "SHELL [\"/bin/sh\",\"-c\"]",
    ] {
        p.check(
            &format!("runtime overwrite {runtime_extra}"),
            &df(Df { runtime_extra, ..Df::default() }),
            Want::Null,
            &c,
        );
    }
    for copy in [
        "COPY --from=legacy-builder /out/ /usr/local/bin/",
        "COPY --from=0 /out/ /usr/local/bin/",
        "COPY /out/noevia-server /usr/local/bin/noevia-server",
        "COPY --from=front /legacy/noevia-server /usr/local/bin/noevia-server",
        "COPY --from=front /out/other /usr/local/bin/noevia-server",
        "COPY --from=${BUILDER} /out/ /usr/local/bin/",
    ] {
        p.check(&format!("unproven copy {copy}"), &df(Df { copy, ..Df::default() }), Want::Null, &c);
    }
    p.check(
        "final stage does not inherit runtime",
        &df(Df { tail: "FROM node:22-bookworm AS production", ..Df::default() }),
        Want::Null,
        &c,
    );
    p.check("unresolved final base", &df(Df { tail: "FROM ${RUNTIME} AS production", ..Df::default() }), Want::Null, &c);
    p.check(
        "unknown front base",
        &d().replacen("FROM rust:1.99-slim-bookworm AS front", "FROM ${FRONT_BASE} AS front", 1),
        Want::Null,
        &c,
    );
    p.check("unresolved platform", &d().replacen("FROM rust:", "FROM --platform=$PLATFORM rust:", 1), Want::Null, &c);
    p.check("renamed source", &d().replacen("AS front", "AS renamed", 1), Want::Null, &c);
    p.check("escape directive", &format!("# escape=`\n{}", d()), Want::Null, &c);
    p.check("unfinished continuation", &format!("{}RUN true \\", d()), Want::Null, &c);
    p.check(
        "ancestor rebuild",
        &d().replacen(
            "FROM node:22-bookworm AS runtime",
            "FROM front AS copied\nRUN cargo build --release -p noevia-server\nFROM node:22-bookworm AS runtime",
            1,
        )
        .replacen("COPY --from=front", "COPY --from=copied", 1),
        Want::Null,
        &c,
    );
    p.check(
        "inherited producer without rebuild",
        &d().replacen("FROM node:22-bookworm AS runtime", "FROM front AS copied\nFROM node:22-bookworm AS runtime", 1)
            .replacen("COPY --from=front", "COPY --from=copied", 1),
        set(&["rust-routing-mode"], &[]),
        &c,
    );
    p.check(
        "commented enabled build is not evidence",
        &df(Df { build: "cargo build --release -p noevia-server --no-default-features", ..Df::default() })
            .replacen("RUN mkdir", &format!("# RUN {BUILD}\nRUN mkdir"), 1),
        set(&[], &["rust-routing-mode", "default"]),
        &c,
    );
    let unused_tail = "FROM node:22-bookworm AS unused\nCOPY --from=front /out/ /usr/local/bin/\nFROM runtime AS production";
    p.check(
        "unused valid copy does not prove runtime",
        &df(Df { copy: "COPY --from=legacy-builder /out/ /usr/local/bin/", tail: unused_tail, ..Df::default() }),
        Want::Null,
        &c,
    );
    p.check(
        "actual output replacement",
        &ACTUAL.replacen(
            "cp target/release/noevia-server /out/noevia-server;",
            "cp /legacy/noevia-server /out/noevia-server;",
            1,
        ),
        Want::Null,
        MINIMAL,
    );
    p.check(
        "actual whitespace second build",
        &ACTUAL.replacen(
            "cp target/release/noevia-server",
            "cargo  build --release --locked -p noevia-server --features rust-routing-mode; cp target/release/noevia-server",
            1,
        ),
        Want::Null,
        MINIMAL,
    );
    p.check(
        "actual runtime legacy copy while build-stage copy survives",
        &ACTUAL.replacen("COPY --from=front /out/ /usr/local/bin/", "COPY --from=legacy-builder /out/ /usr/local/bin/", 1),
        Want::Null,
        MINIMAL,
    );
    let legacy_stage = [
        "FROM rust:1.99-slim-bookworm AS legacy-builder",
        "ENV RUSTUP_TOOLCHAIN=1.99.0 CARGO_TERM_COLOR=never",
        "COPY rs/ /src/",
        "WORKDIR /src",
        "RUN mkdir -p /out && cargo build --release -p noevia-server --no-default-features --features rust-routing-mode && cp target/release/noevia-server /out/noevia-server",
        "",
    ]
    .join("\n");
    p.check(
        "trace a real alternate producer rather than unused evidence",
        &df(Df { copy: "COPY --from=legacy-builder /out/ /usr/local/bin/", tail: unused_tail, ..Df::default() })
            .replacen("FROM node:22-bookworm AS runtime", &format!("{legacy_stage}FROM node:22-bookworm AS runtime"), 1),
        set(&["rust-routing-mode"], &["rust-reasoning-settings", "default-only"]),
        &c,
    );
    p
}

/// test-rs-feature-proof.cjs, whole: `Shipped binary feature proof: N passed`.
#[test]
fn the_feature_proof_probes_answer_as_the_helper() {
    let mut p = feature_proof_probes();
    let c = cargo();
    assert!(p.failures.is_empty(), "{} probes differ:\n{}", p.failures.len(), p.failures.join("\n"));
    assert_eq!(
        instructions("# RUN bogus\nRUN cargo \\\n# continued comment\n build").expect("instructions")[0].args,
        "cargo  build"
    );
    let absent_default = derive_features(&d(), MINIMAL);
    assert_eq!(
        detect(
            "pub const FEATURES: &[&str] = &[#[cfg(feature = \"default\")] \"cap\"];",
            "FEATURES",
            "cap",
            absent_default.as_ref()
        ),
        "legacy"
    );
    for text in [
        df(Df { copy: "COPY <<'EOF' /tmp/example\nCOPY --from=front /out/ /usr/local/bin/\nEOF", ..Df::default() }),
        df(Df { copy: "RUN cat <<'EOF' > /tmp/example\nCOPY --from=front /out/ /usr/local/bin/\nEOF", ..Df::default() }),
        df(Df { copy: "ADD <<'EOF' /tmp/example\nCOPY --from=front /out/ /usr/local/bin/\nEOF", ..Df::default() }),
        format!(
            "FROM debian AS unrelated\nRUN cat <<'EOF' > /tmp/example\nFROM scratch AS fake\nCOPY --from=front /out/ /usr/local/bin/\nEOF\n{}",
            d()
        ),
    ] {
        p.check("heredoc data is never an active binary copy", &text, Want::Null, &c);
        assert_eq!(
            detect(
                "pub const FEATURES: &[&str] = &[#[cfg(feature = \"rust-routing-mode\")] \"cap\"];",
                "FEATURES",
                "cap",
                derive_features(&text, &c).as_ref()
            ),
            "invalid(production-features-underivable)"
        );
    }
    assert!(p.failures.is_empty(), "{}", p.failures.join("\n"));
    // The helper prints count + 2: 74 checks, the instructions assertion and the absent-default detect.
    assert_eq!(p.count + 2, 76, "probe count");
}

/// test-rs-capability.cjs `featureCases`: `Production feature derivation: N passed`.
#[test]
fn the_production_feature_cases_answer_as_the_helper() {
    let build = ACTUAL;
    let cargo = PRODUCTION_CARGO;
    let has = |s: &Option<BTreeSet<String>>, f: &str| s.as_ref().is_some_and(|x| x.contains(f));
    let derived = derive_features(build, cargo);
    let no_default_build = build.replacen("cargo build --release", "cargo build --no-default-features --release", 1);
    let mut cases: Vec<(String, bool)> = vec![
        (
            "actual production features".into(),
            has(&derived, "rust-storage-reads") && has(&derived, "rust-project-chats") && derived.as_ref().is_some_and(|s| !s.contains("absent")),
        ),
        ("current production build".into(), has(&derive_features(WEB, cargo), "rust-storage-reads")),
        (
            "no default flag excludes default".into(),
            derive_features(&no_default_build, cargo).is_some_and(|s| !s.contains("default")),
        ),
        (
            "all features flag refuses".into(),
            derive_features(&build.replacen("cargo build --release", "cargo build --all-features --release", 1), cargo).is_none(),
        ),
        (
            "unknown selector refuses".into(),
            derive_features(&build.replacen("features=rust-reasoning-settings", "features=$CUSTOM", 1), cargo).is_none(),
        ),
        (
            "extra assignment refuses".into(),
            derive_features(&build.replacen("cargo build --release", "features=other; cargo build --release", 1), cargo).is_none(),
        ),
        (
            "extra env refuses".into(),
            derive_features(&build.replace("ENV RUSTUP_TOOLCHAIN", "ENV CARGO_ENCODED_RUSTFLAGS=custom\nENV RUSTUP_TOOLCHAIN"), cargo).is_none(),
        ),
        (
            "unknown build flags refuse".into(),
            derive_features(&build.replacen("--locked -p", "--locked --config other -p", 1), cargo).is_none(),
        ),
        (
            "duplicate features table refuses".into(),
            derive_features(build, &format!("{cargo}\n[features]\ndefault=[]\n")).is_none(),
        ),
        ("malformed manifest refuses".into(), derive_features(build, "[features]\ndefault = [broken]").is_none()),
        ("missing build refuses".into(), derive_features("", cargo).is_none()),
        ("missing manifest refuses".into(), derive_features(build, "").is_none()),
    ];
    let graph = "[features]\ndefault = [\"via-default\"]\nvia-default = [\"transitive\"]\ntransitive = []\nrust-reasoning-settings=[]\nrust-routing-mode=[]\n";
    let transitive = derive_features(build, graph);
    cases.push(("default feature closure".into(), has(&transitive, "transitive")));
    // `!x?.has(...)`: true when the set lacks it and when there is no set.
    cases.push((
        "disabled default feature".into(),
        !has(&derive_features(build, &graph.replacen("[\"via-default\"]", "[]", 1)), "transitive"),
    ));
    let src = "pub const FEATURES: &[&str] = &[#[cfg(feature = \"transitive\")] \"cap\"];";
    cases.push(("derived default queried cfg".into(), detect(src, "FEATURES", "cap", transitive.as_ref()) == "v1"));
    cases.push((
        "underivable queried cfg".into(),
        detect(src, "FEATURES", "cap", derive_features("", cargo).as_ref()) == "invalid(production-features-underivable)",
    ));
    let no_default = derive_features(&no_default_build, graph);
    cases.push((
        "no-default excludes default transitive closure".into(),
        no_default.is_some_and(|s| !s.contains("default") && !s.contains("transitive")),
    ));
    for manifest in [MINIMAL.to_string(), format!("{MINIMAL}default=[]\n")] {
        let set = derive_features(build, &manifest);
        let declared = manifest.contains("default=");
        let default_src = "pub const FEATURES: &[&str] = &[#[cfg(feature = \"default\")] \"cap\"];";
        let expected = if declared { "v1" } else { "legacy" };
        cases.push((
            format!("default declaration presence {}", manifest.len()),
            set.as_ref().is_some_and(|s| s.contains("default") == declared),
        ));
        cases.push((
            format!("queried default declaration {}", manifest.len()),
            detect(default_src, "FEATURES", "cap", set.as_ref()) == expected,
        ));
    }
    cases.push((
        "undeclared explicit feature refuses".into(),
        derive_features(&build.replacen("features=rust-reasoning-settings,", "features=undeclared-feature,", 1), MINIMAL).is_none(),
    ));
    let failed: Vec<&str> = cases.iter().filter(|(_, ok)| !ok).map(|(n, _)| n.as_str()).collect();
    assert!(failed.is_empty(), "feature derivation: {failed:?}");
    assert_eq!(cases.len(), 22, "the helper's featureCases count");
}

/// The `Cargo.toml` dot of the production program is literal here (noevia#2872: the helper leaves it unescaped
/// and proves a build whose `[ -f ]` test names another file). Never looser: an astral character, which the
/// helper refuses too (two UTF-16 units), and a BMP one, which it accepts, are both refused.
#[test]
fn the_cargo_toml_dot_is_literal() {
    for odd in ["Cargo\u{1F600}toml", "Cargo\u{10000}toml", "Cargo\u{e9}toml", "CargoXtoml"] {
        let text = ACTUAL.replacen("bins/noevia-server/Cargo.toml ]", &format!("bins/noevia-server/{odd} ]"), 1);
        assert_ne!(text, ACTUAL);
        assert!(prove_features(&text, PRODUCTION_CARGO).is_err(), "{odd}");
    }
}

/// The named difference of the differential: we refuse, the helper proves, and the build file's
/// `[ -f ]` test does not name `bins/noevia-server/Cargo.toml` (noevia#2872).
fn named_difference(build: &str, got: &Option<Vec<String>>, want: &Option<Vec<String>>) -> bool {
    got.is_none()
        && want.is_some()
        && build.contains("if [ -f bins/noevia-server/Cargo")
        && !build.contains("if [ -f bins/noevia-server/Cargo.toml ]")
}

#[test]
fn the_real_dockerfiles_prove_their_front_stage() {
    for (name, text) in [("production.Dockerfile", ACTUAL), ("web.Dockerfile", WEB)] {
        let proof = prove_features(text, PRODUCTION_CARGO).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(proof.build_stage, "front", "{name}");
        assert!(!proof.no_default, "{name}");
        assert!(proof.features.iter().any(|f| f == "rust-storage-reads"), "{name}: {:?}", proof.features);
    }
}

// ---- node differential ---------------------------------------------------------------------------------------

/// Line-level mutations of a real Dockerfile: each line removed, doubled, and swapped with the next, plus
/// whitespace and spelling changes on every line holding the front build.
fn mutations(text: &str) -> Vec<String> {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out = vec![text.to_string()];
    for k in 0..lines.len() {
        let mut v: Vec<&str> = lines.clone();
        v.remove(k);
        out.push(v.join("\n"));
        let mut v: Vec<&str> = lines.clone();
        v.insert(k, lines[k]);
        out.push(v.join("\n"));
        if k + 1 < lines.len() {
            let mut v: Vec<&str> = lines.clone();
            v.swap(k, k + 1);
            out.push(v.join("\n"));
        }
        for (from, to) in [
            ("; ", ";  "),
            (" ", "\t"),
            ("-q", "-qx"),
            ("-qx", "-q"),
            ("--release", "--release --release"),
            ("--locked ", ""),
            ("\\", ""),
            ("noevia-server", "noevia-server2"),
            ("/out/", "/out"),
            ("AS ", "as "),
            ("= ", "="),
            // The `Cargo.toml` dot: two UTF-16 units (the helper refuses too) and one (noevia#2872).
            ("Cargo.toml ]", "Cargo\u{1F600}toml ]"),
            ("Cargo.toml ]", "Cargo\u{e9}toml ]"),
        ] {
            if lines[k].contains(from) {
                let mut v: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
                v[k] = lines[k].replacen(from, to, 1);
                out.push(v.join("\n"));
            }
        }
    }
    out
}

const ORACLE_JS: &str = r"
const {deriveFeatures} = require(process.argv[1]);
const fs = require('node:fs'), path = require('node:path');
const dir = process.argv[2], n = Number(process.argv[3]), out = [];
for (let i = 0; i < n; i++) {
  const s = deriveFeatures(fs.readFileSync(path.join(dir, i + '.build'), 'utf8'), fs.readFileSync(path.join(dir, i + '.cargo'), 'utf8'));
  out.push(s instanceof Set ? [...s].sort() : null);
}
process.stdout.write(JSON.stringify(out));
";

#[test]
fn derive_features_matches_the_helper_under_node() {
    let Ok(script) = std::env::var("ASSEMBLE_RELEASE_SH") else {
        common::skip("dockerfile features oracle: ASSEMBLE_RELEASE_SH not set");
        return;
    };
    let helper = Path::new(&script).with_file_name("lib").join("rs-capability.cjs");
    // require() needs an absolute path.
    let helper = std::fs::canonicalize(&helper).unwrap_or(helper);
    let node_ok = Command::new("node").arg("-e").arg("0").status().is_ok_and(|s| s.success());
    if !node_ok || !helper.is_file() {
        common::skip("dockerfile features oracle: node or lib/rs-capability.cjs missing");
        return;
    }
    let mut corpus = feature_proof_probes().seen;
    let graph = "[features]\ndefault = [\"via-default\"]\nvia-default = [\"transitive\"]\ntransitive = []\nrust-reasoning-settings=[]\nrust-routing-mode=[]\n";
    for text in [ACTUAL, WEB] {
        for m in mutations(text) {
            for manifest in [PRODUCTION_CARGO, MINIMAL, graph] {
                corpus.push((m.clone(), manifest.to_string()));
            }
        }
    }
    let dir = tempfile::tempdir().expect("tempdir");
    for (k, (build, manifest)) in corpus.iter().enumerate() {
        std::fs::write(dir.path().join(format!("{k}.build")), build).expect("write");
        std::fs::write(dir.path().join(format!("{k}.cargo")), manifest).expect("write");
    }
    let out = Command::new("node")
        .arg("-e")
        .arg(ORACLE_JS)
        .arg(&helper)
        .arg(dir.path())
        .arg(corpus.len().to_string())
        .output()
        .expect("node");
    assert!(out.status.success(), "node: {}", String::from_utf8_lossy(&out.stderr));
    let answers = mini_json::parse(&String::from_utf8_lossy(&out.stdout)).expect("node output");
    let answers = answers.arr().expect("an array");
    assert_eq!(answers.len(), corpus.len());
    let mut differ = Vec::new();
    let (mut proven, mut refused, mut named) = (0usize, 0usize, 0usize);
    for ((build, manifest), want) in corpus.iter().zip(answers) {
        let want: Option<Vec<String>> =
            want.arr().map(|a| a.iter().filter_map(|x| x.str().map(str::to_string)).collect());
        let got: Option<Vec<String>> = derive_features(build, manifest).map(|s| s.into_iter().collect());
        if got.is_some() {
            proven += 1;
        } else {
            refused += 1;
        }
        if got != want && named_difference(build, &got, &want) {
            named += 1;
        } else if got != want {
            differ.push(format!("want {want:?} got {got:?}\n--- build\n{build}\n--- cargo\n{manifest}"));
        }
    }
    eprintln!(
        "COUNTS dockerfile features oracle: {} cases, {proven} proven, {refused} refused, {named} named (noevia#2872)",
        corpus.len()
    );
    // The BMP mutation of the dot is the one named difference each real Dockerfile produces (x 3 manifests,
    // where the helper proves it).
    assert!(named > 0, "the named difference is exercised");
    assert!(proven > 0 && refused > 0, "the corpus exercises both answers");
    assert!(differ.is_empty(), "{} of {} differ from the helper:\n{}", differ.len(), corpus.len(), differ.join("\n"));
}
