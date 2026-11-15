//! The binary against the PHP file itself: tests/fixtures/check.php is a verbatim copy of noevia
//! deploy/preflight/check.php (noevia ad9329a6). Each generated config runs through
//! `php -n -d display_errors=0 check.php` and through the binary; stdout, stderr and the exit code
//! must be identical. Without a `php` on PATH the test only says so, unless
//! COMPOSE_PREFLIGHT_PHP_REQUIRED=1, where a missing php fails it (CI runners ship PHP 8).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

mod common;

use common::{a, egress, good_boundary, n, o, s, tok, TempDir, J};
use std::process::{Command, Output, Stdio};

fn php() -> Option<String> {
    let found = Command::new("php").arg("-n").arg("-r").arg("echo PHP_MAJOR_VERSION;").output().ok()?;
    let major = String::from_utf8(found.stdout).ok()?;
    (found.status.success() && major.trim().parse::<u32>().is_ok_and(|m| m >= 8)).then(|| "php".to_string())
}

fn fixture(name: &str) -> String {
    format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))
}

fn php_or_skip() -> Option<String> {
    let found = php();
    if found.is_none() {
        assert!(std::env::var("COMPOSE_PREFLIGHT_PHP_REQUIRED").as_deref() != Ok("1"), "COMPOSE_PREFLIGHT_PHP_REQUIRED=1 but no php 8 on PATH");
        eprintln!("php_differential: no php 8 on PATH; skipped (set COMPOSE_PREFLIGHT_PHP_REQUIRED=1 to require it)");
    }
    found
}

fn palette() -> Vec<J> {
    vec![
        J::Null,
        J::B(true),
        J::B(false),
        n("0"),
        n("1"),
        n("8040"),
        n("1.5"),
        n("-0.0"),
        n("-0"),
        n("1e400"),
        n("1e15"),
        n("12345678901234567890"),
        s(""),
        s("0"),
        s("x"),
        s(" "),
        s("8040"),
        s(" 8040 "),
        s("8040\n"),
        s("08040"),
        s("1006"),
        s("1006\n"),
        s("0\n"),
        s("4294967294"),
        s("4294967295"),
        s("1e10"),
        s("1e999"),
        s(" 99999999999999999999"),
        s(".5e10"),
        s("rust"),
        s("bind"),
        s("egress-rs-code"),
        s("/keys"),
        s("/run/noevia-egress-control"),
        s("host"),
        s("service:model-loader"),
        s("/boot"),
        s("/boot/x"),
        s("/"),
        s("/tmp/../boot/y"),
        s("relative"),
        s("/a\u{0}b"),
        s(&"a".repeat(64)),
        a(vec![]),
        a(vec![s("x")]),
        a(vec![s("1006")]),
        a(vec![n("1006")]),
        a(vec![s("egress-rs-code")]),
        a(vec![a(vec![])]),
        a(vec![J::Null, s("models")]),
        o(vec![("0", s("a"))]),
        o(vec![("1", s("a"))]),
        o(vec![("code", J::Null)]),
        o(vec![("models", J::Null)]),
        o(vec![("default", J::Null)]),
        o(vec![("aliases", a(vec![s("egress-rs-code")]))]),
        o(vec![("create_host_path", J::B(true))]),
        o(vec![("type", s("bind")), ("source", s("/keys")), ("target", s("/run/noevia-egress-control"))]),
        o(vec![("MODEL_LOADER_TOKEN", s(&"a".repeat(64)))]),
        a(vec![s(&format!("MODEL_LOADER_TOKEN={}", "a".repeat(64)))]),
        o(vec![("12", s("CODE_EGRESS_PORT=8040"))]),
    ]
}

fn egress_paths() -> Vec<Vec<&'static str>> {
    let mut paths: Vec<Vec<&'static str>> = Vec::new();
    for key in ["CODE_EGRESS_PORT", "CODE_EGRESS_IMPL", "CODE_EGRESS_RUST_HOST", "CODE_EGRESS_KEY_UID", "CODE_EGRESS_KEY_GID", "CODE_EGRESS_CONTROL_KEY_FILE"] {
        paths.push(vec!["services", "web", "environment", key]);
    }
    for key in ["CODE_EGRESS_PORT", "CODE_EGRESS_BIND", "CODE_EGRESS_CONTROL_KEY_UID", "CODE_EGRESS_CONTROL_KEY_GID", "CODE_EGRESS_CONTROL_KEY_FILE"] {
        paths.push(vec!["services", "egress-rs", "environment", key]);
    }
    for p in [
        &["services", "web", "environment"][..],
        &["services", "egress-rs", "environment"],
        &["services", "egress-rs", "group_add"],
        &["services", "egress-rs", "networks"],
        &["services", "egress-rs", "networks", "code"],
        &["services", "egress-rs", "networks", "code", "aliases"],
        &["services", "egress-rs", "ports"],
        &["services", "web", "networks"],
        &["services", "web", "volumes"],
        &["services", "web", "volumes", "0"],
        &["services", "web", "volumes", "0", "source"],
        &["services", "web", "volumes", "0", "type"],
        &["services", "web", "volumes", "0", "read_only"],
        &["services", "web", "volumes", "0", "target"],
        &["services", "web", "volumes", "0", "bind"],
        &["services", "web", "volumes", "0", "bind", "create_host_path"],
        &["services", "egress-rs", "volumes", "0", "source"],
        &["services", "egress-rs", "volumes", "0", "read_only"],
        &["services", "egress-rs", "volumes"],
        &["services", "web"],
        &["services", "egress-rs"],
        &["services", "other", "volumes"],
        &["services", "other"],
        &["services"],
        &["volumes"],
        &["volumes", "v", "driver_opts"],
    ] {
        paths.push(p.to_vec());
    }
    paths
}

fn boundary_paths() -> Vec<Vec<&'static str>> {
    [
        &["services", "model-loader"][..],
        &["services", "model-loader", "environment"],
        &["services", "model-loader", "environment", "MODEL_LOADER_TOKEN"],
        &["services", "model-loader", "networks"],
        &["services", "model-loader", "network_mode"],
        &["services", "web", "environment", "MODEL_LOADER_TOKEN"],
        &["services", "web"],
        &["services", "diary"],
        &["services", "diary", "networks"],
        &["services", "diary", "network_mode"],
    ]
    .iter()
    .map(|p| p.to_vec())
    .collect()
}

fn mount_base() -> J {
    o(vec![("services", o(vec![("web", o(vec![("volumes", a(vec![o(vec![("type", s("bind")), ("source", s("/tmp/noevia-preflight-none")), ("read_only", J::B(false))])]))]))]))])
}

fn mount_paths() -> Vec<Vec<&'static str>> {
    [&["services", "web", "volumes", "0", "source"][..], &["services", "web", "volumes", "0", "read_only"], &["services", "web", "volumes", "0", "type"], &["services", "web", "volumes"]]
        .iter()
        .map(|p| p.to_vec())
        .collect()
}

fn corpus() -> Vec<String> {
    let mut cases = vec![egress().text(), good_boundary().text(), mount_base().text()];
    let pal = palette();
    for (base, paths) in [(egress(), egress_paths()), (good_boundary(), boundary_paths()), (mount_base(), mount_paths())] {
        for p in &paths {
            for v in &pal {
                cases.push(base.clone().set(p, v.clone()).text());
            }
            cases.push(base.clone().unset(p).text());
        }
    }
    // Both checks at once, and raw documents that are not configs.
    let both = egress()
        .set(&["services", "model-loader"], good_boundary().text_value("model-loader"))
        .set(&["services", "web", "environment", "MODEL_LOADER_TOKEN"], s(&tok()));
    cases.push(both.text());
    for raw in ["", "{", "[]", "{}", "null", "{\"services\":{}}", "{\"services\":[1]}", "{\"services\":{\"web\":1},\"services\":{}}", "{\"a\":\"\\ud800\"}", "[[[[1]]]]", "[TRUE]", "{\"services\":{\"web\":NULL}}", "NuLl", "{\"services\":{\"web\":{\"environment\":{\"CODE_EGRESS_PORT\":-0}}}}"] {
        cases.push(raw.to_string());
    }
    cases
}

trait TextValue {
    fn text_value(&self, service: &str) -> J;
}

impl TextValue for J {
    /// `$this['services'][$service]` of a builder value (test helper).
    fn text_value(&self, service: &str) -> J {
        match self {
            J::O(pairs) => pairs
                .iter()
                .find(|(k, _)| k == "services")
                .and_then(|(_, v)| if let J::O(svcs) = v { svcs.iter().find(|(k, _)| k == service).map(|(_, v)| v.clone()) } else { None })
                .unwrap_or(J::Null),
            _ => J::Null,
        }
    }
}

fn run_php(php: &str, args: &[&str]) -> Output {
    Command::new(php).args(["-n", "-d", "display_errors=0", "-d", "log_errors=0"]).arg(fixture("check.php")).args(args).stdin(Stdio::null()).output().unwrap()
}

fn run_bin(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_compose-preflight")).args(args).stdin(Stdio::null()).output().unwrap()
}

#[test]
fn binary_matches_check_php() {
    let Some(php) = php_or_skip() else { return };
    let t = TempDir::new("diff");
    let keys = t.path("keys.txt");
    std::fs::write(&keys, "CODE_EGRESS_PORT\nMODEL_LOADER_TOKEN\nUI_PORT\n").unwrap();
    let cases = corpus();
    let mut failures = Vec::new();
    for (i, case) in cases.iter().enumerate() {
        let file = t.path(&format!("c{i}.json"));
        std::fs::write(&file, case).unwrap();
        let args: Vec<&str> = if i % 2 == 0 { vec!["--config-json", file.as_str()] } else { vec!["--config-json", file.as_str(), "--expect-env", keys.as_str()] };
        let (p, r) = (run_php(&php, &args), run_bin(&args));
        if (p.stdout != r.stdout || p.stderr != r.stderr || p.status.code() != r.status.code()) && failures.len() < 20 {
            failures.push(format!(
                "case {i}: {case}\n  php: {:?} {:?} {:?}\n  rs:  {:?} {:?} {:?}",
                p.status.code(),
                String::from_utf8_lossy(&p.stdout),
                String::from_utf8_lossy(&p.stderr),
                r.status.code(),
                String::from_utf8_lossy(&r.stdout),
                String::from_utf8_lossy(&r.stderr)
            ));
        }
        std::fs::remove_file(&file).unwrap();
    }
    assert!(failures.is_empty(), "{} of {} cases differ:\n{}", failures.len(), cases.len(), failures.join("\n"));
    eprintln!("php_differential: {} cases identical", cases.len());
}

#[test]
fn test_check_php_still_passes() {
    // The oracle's own tests, on the copy the corpus runs against.
    let Some(php) = php_or_skip() else { return };
    let out = Command::new(php).arg("-n").arg(fixture("test_check.php")).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("PASS: model-loader boundary"));
}
