//! The binary as up.sh calls it: arguments, stdin, the PASS/WARN/BLOCKED lines and exit codes of
//! check.php's preflightMain.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

mod common;

use common::{a, egress, good_boundary, o, s, TempDir, J};
use std::io::Write;
use std::process::{Command, Stdio};

const GENERIC: &str = "BLOCKED: could not validate Compose JSON. Run on the Docker host with --config-json FILE (or - for stdin).\n";
const PASS_MOUNTS: &str = "PASS: resolved writable mounts do not expose the protected boot directory/device.\n";
const PASS_LOADER: &str = "PASS: model-loader is token-gated and unreachable from the Diary sidecar.\n";
const PASS_ENV: &str = "PASS: the web service declares every env key the repository ships.\n";

fn run(args: &[&str], stdin: &str) -> (String, String, i32) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_compose-preflight"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The binary may exit before reading (argument errors): a broken pipe is fine.
    let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
    let out = child.wait_with_output().unwrap();
    (String::from_utf8(out.stdout).unwrap(), String::from_utf8(out.stderr).unwrap(), out.status.code().unwrap())
}

fn web_only() -> J {
    o(vec![("services", o(vec![("web", o(vec![("environment", o(vec![("UI_PORT", s("8021"))]))]))]))])
}

#[test]
fn arguments() {
    let good = web_only().text();
    for args in [
        vec![],
        vec!["--config-json"],
        vec!["--config", "-"],
        vec!["--config-json", "-", "--expect-env"],
        vec!["--config-json", "-", "--other", "x"],
        vec!["--config-json", "-", "--expect-env", "k", "extra"],
        vec!["-", "--config-json"],
    ] {
        assert_eq!(run(&args, &good), (String::new(), GENERIC.to_string(), 1), "{args:?}");
    }
    assert_eq!(run(&["--config-json", "-"], &good), (PASS_MOUNTS.to_string(), String::new(), 0));
    // An empty --expect-env value means no drift check.
    assert_eq!(run(&["--config-json", "-", "--expect-env", ""], &good), (PASS_MOUNTS.to_string(), String::new(), 0));
}

#[test]
fn input_that_is_not_a_service_map() {
    for raw in ["", "{", "null", "\"x\"", "1", "[]", "{}", "[{\"services\":{\"web\":{}}}]", "{\"services\":{}}", "{\"services\":[]}", "{\"services\":\"0\"}", "{\"services\":\"x\"}", "{\"services\":0}", "{\"services\":true}", "\u{feff}{\"services\":{\"web\":{}}}"] {
        assert_eq!(run(&["--config-json", "-"], raw), (String::new(), GENERIC.to_string(), 1), "{raw:?}");
    }
    // A list of services is an array: it is checked.
    assert_eq!(run(&["--config-json", "-"], "{\"services\":[1]}").2, 0);
}

#[test]
fn files_and_drift() {
    let t = TempDir::new("cli");
    let config = t.path("config.json");
    let keys = t.path("keys.txt");
    std::fs::write(config.as_str(), web_only().text()).unwrap();
    std::fs::write(&keys, "UI_PORT\nMCP_SERVERS\nTAVILY_API_KEY\n").unwrap();
    assert_eq!(
        run(&["--config-json", config.as_str(), "--expect-env", keys.as_str()], ""),
        (PASS_MOUNTS.to_string(), "WARN: web: missing env keys versus the repository: MCP_SERVERS, TAVILY_API_KEY\n".to_string(), 0)
    );
    std::fs::write(&keys, "UI_PORT\n").unwrap();
    assert_eq!(run(&["--config-json", config.as_str(), "--expect-env", keys.as_str()], ""), (format!("{PASS_MOUNTS}{PASS_ENV}"), String::new(), 0));
    // An unreadable expectation file is no drift, so check.php prints the env PASS line anyway.
    assert_eq!(run(&["--config-json", config.as_str(), "--expect-env", t.path("absent").as_str()], ""), (format!("{PASS_MOUNTS}{PASS_ENV}"), String::new(), 0));
    // A missing or directory config file is the generic refusal.
    assert_eq!(run(&["--config-json", t.path("absent").as_str()], ""), (String::new(), GENERIC.to_string(), 1));
    assert_eq!(run(&["--config-json", t.path("").as_str()], ""), (String::new(), GENERIC.to_string(), 1));
    assert_eq!(run(&["--config-json", ""], ""), (String::new(), GENERIC.to_string(), 1));
}

#[test]
fn verdicts() {
    let (out, err, code) = run(&["--config-json", "-"], &good_boundary().text());
    assert_eq!((out, err, code), (format!("{PASS_MOUNTS}{PASS_LOADER}"), String::new(), 0));
    assert_eq!(run(&["--config-json", "-"], &egress().text()), (PASS_MOUNTS.to_string(), String::new(), 0));
    // Every error of every check is printed, mounts first, then the boundary, then egress.
    let bad = egress()
        .set(&["services", "web", "volumes"], a(vec![s("/boot:/data")]))
        .set(&["services", "model-loader"], o(vec![("environment", o(vec![]))]))
        .set(&["services", "web", "environment", "CODE_EGRESS_IMPL"], s("node"));
    let (out, err, code) = run(&["--config-json", "-"], &bad.text());
    assert_eq!(out, "");
    assert_eq!(code, 1);
    assert_eq!(
        err,
        "BLOCKED: web: unresolved mount; use Compose config JSON.\n\
         BLOCKED: model-loader: MODEL_LOADER_TOKEN is unset or shorter than 32 characters (openssl rand -hex 32).\n\
         BLOCKED: CODE_EGRESS_IMPL must be rust.\n\
         BLOCKED: web and egress-rs must bind the same control key directory.\n"
    );
    // array_is_list's TypeError throws away the collected errors: only the generic line.
    let thrown = good_boundary().set(&["services", "model-loader", "networks"], s("x")).set(&["services", "web", "volumes"], a(vec![s("/boot:/data")]));
    assert_eq!(run(&["--config-json", "-"], &thrown.text()), (String::new(), GENERIC.to_string(), 1));
    // A null model-loader is not set (isset), so no PASS line for it.
    let null_loader = web_only().set(&["services", "model-loader"], J::Null);
    assert_eq!(run(&["--config-json", "-"], &null_loader.text()), (PASS_MOUNTS.to_string(), String::new(), 0));
    // A non-array model-loader is set but not checked: both PASS lines.
    let string_loader = web_only().set(&["services", "model-loader"], s("x"));
    assert_eq!(run(&["--config-json", "-"], &string_loader.text()), (format!("{PASS_MOUNTS}{PASS_LOADER}"), String::new(), 0));
}

#[test]
fn library_and_binary_agree() {
    let cfg = egress().set(&["services", "egress-rs", "ports"], a(vec![s("1:1")]));
    let lib = compose_preflight::run(&[b"--config-json".to_vec(), b"-".to_vec()], &mut cfg.text().as_bytes());
    let (out, err, code) = run(&["--config-json", "-"], &cfg.text());
    assert_eq!((lib.stdout, lib.stderr, lib.code), (out.into_bytes(), err.into_bytes(), code));
}
