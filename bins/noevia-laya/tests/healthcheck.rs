#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]
//! The compiled launcher's `healthcheck [URL]` against scripted loopback servers, and each
//! scenario through the reference itself, the production image's
//! `python -c "import urllib.request; urllib.request.urlopen('URL',timeout=3)"`: the binary must
//! exit 0 exactly when the reference does. The reference runs when `LAYA_HEALTH_ORACLE_PYTHON`
//! names an interpreter (python3 3.12); `LAYA_HEALTH_ORACLE_REQUIRED=1` makes a missing one a
//! failure:
//!
//!     n5run -- 'LAYA_HEALTH_ORACLE_PYTHON=python3 LAYA_HEALTH_ORACLE_REQUIRED=1 \
//!       cargo test --locked -p noevia-laya --test healthcheck'
//!
//! The urllib rules themselves (redirect limits, header limits, status lines) are urlopen-probe's,
//! qualified by docling-service's 35-scenario oracle test; this file pins the launcher's wiring:
//! URL, 3 s timeout, exit codes, no server or worker start.
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    process::{Command, Output},
    thread,
    time::{Duration, Instant},
};

const BINARY: &str = env!("CARGO_BIN_EXE_noevia-laya");

#[derive(Clone)]
enum Reply {
    Bytes(String),
    Silent(Duration),
    Close,
}

fn read_head(stream: &mut TcpStream) {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        match stream.read(&mut byte) {
            Ok(1) => head.push(byte[0]),
            _ => break,
        }
    }
}

/// Serves `script` one connection per entry, in order; the last entry repeats.
fn serve(script: Vec<Reply>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for (index, stream) in listener.incoming().enumerate() {
            let Ok(mut stream) = stream else { return };
            let reply = script[index.min(script.len() - 1)].clone();
            thread::spawn(move || match reply {
                Reply::Close => drop(stream),
                Reply::Silent(hold) => {
                    read_head(&mut stream);
                    thread::sleep(hold);
                }
                Reply::Bytes(bytes) => {
                    read_head(&mut stream);
                    let _ = stream.write_all(bytes.replace("{port}", &port.to_string()).as_bytes());
                    let _ = stream.flush();
                    thread::sleep(Duration::from_millis(50));
                }
            });
        }
    });
    port
}

fn json(status: &str, body: &str) -> Reply {
    Reply::Bytes(format!(
        "HTTP/1.0 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    ))
}

fn redirect(location: &str) -> Reply {
    Reply::Bytes(format!(
        "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\n\r\n"
    ))
}

fn closed_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// (name, script or None for a refused port, healthy). The 200/503 bodies are the native
/// front's own answers (sensitivity-service: ready, loading/recovering).
fn scenarios() -> Vec<(&'static str, Option<Vec<Reply>>, bool)> {
    vec![
        (
            "ready",
            Some(vec![json("200 OK", r#"{"ready":true}"#)]),
            true,
        ),
        (
            "loading",
            Some(vec![json("503 Service Unavailable", r#"{"ready":false}"#)]),
            false,
        ),
        ("200 any body", Some(vec![json("200 OK", "not json")]), true),
        (
            "204",
            Some(vec![Reply::Bytes("HTTP/1.1 204 No Content\r\n\r\n".into())]),
            true,
        ),
        ("404", Some(vec![json("404 Not Found", "{}")]), false),
        (
            "500",
            Some(vec![json("500 Internal Server Error", "{}")]),
            false,
        ),
        (
            "redirect to ready",
            Some(vec![
                redirect("/ready"),
                json("200 OK", r#"{"ready":true}"#),
            ]),
            true,
        ),
        (
            "redirect to loading",
            Some(vec![
                redirect("http://127.0.0.1:{port}/x"),
                json("503 Service Unavailable", "{}"),
            ]),
            false,
        ),
        ("closed without answer", Some(vec![Reply::Close]), false),
        (
            "garbage",
            Some(vec![Reply::Bytes("nonsense\r\n\r\n".into())]),
            false,
        ),
        (
            "HTTP/2 status line",
            Some(vec![Reply::Bytes("HTTP/2.0 200 OK\r\n\r\n".into())]),
            false,
        ),
        ("refused", None, false),
    ]
}

fn healthcheck(args: &[&str]) -> Output {
    Command::new(BINARY)
        .arg("healthcheck")
        .args(args)
        .env_remove("NOEVIA_LAYA_IMPL")
        .output()
        .unwrap()
}

fn url_of(script: Option<Vec<Reply>>) -> String {
    let port = match script {
        Some(script) => serve(script),
        None => closed_port(),
    };
    format!("http://127.0.0.1:{port}/health")
}

#[test]
fn exit_codes_follow_urlopen() {
    for (name, script, healthy) in scenarios() {
        let output = healthcheck(&[&url_of(script)]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if healthy {
            assert_eq!(output.status.code(), Some(0), "{name}: {stderr}");
            assert!(stderr.is_empty(), "{name}: {stderr}");
        } else {
            assert_eq!(output.status.code(), Some(1), "{name}: {stderr}");
            assert!(
                stderr.starts_with("noevia-laya healthcheck: "),
                "{name}: {stderr}"
            );
            assert_eq!(stderr.lines().count(), 1, "{name}: {stderr}");
        }
        assert!(output.stdout.is_empty(), "{name}");
    }
}

#[test]
fn the_status_is_named_on_stderr() {
    let url = url_of(Some(vec![json("503 Service Unavailable", "{}")]));
    let output = healthcheck(&[&url]);
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "noevia-laya healthcheck: HTTP 503\n"
    );
}

#[test]
fn a_silent_server_fails_after_the_reference_timeout() {
    let url = url_of(Some(vec![Reply::Silent(Duration::from_secs(10))]));
    let started = Instant::now();
    let output = healthcheck(&[&url]);
    let elapsed = started.elapsed();
    assert_eq!(output.status.code(), Some(1));
    // timeout=3 per socket operation: the read waits about 3 s, well under the image's 5 s.
    assert!(elapsed >= Duration::from_millis(2_900), "{elapsed:?}");
    assert!(elapsed < Duration::from_millis(4_900), "{elapsed:?}");
}

/// services laya/Dockerfile's build step relies on this: only a launcher with the probe answers
/// `healthcheck usage-check extra` with 2 (an older one starts the server and exits 1 or hangs).
#[test]
fn usage_errors_exit_2() {
    let output = healthcheck(&["usage-check", "extra"]);
    assert_eq!(output.status.code(), Some(2));
    let output = healthcheck(&["http://127.0.0.1:9/health", "extra"]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "usage: noevia-laya [healthcheck [URL]]\n"
    );
}

#[test]
fn the_probe_never_starts_a_worker_or_reads_the_selector() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let marker = directory.path().join("spawned");
    let python = directory.path().join("python");
    std::fs::write(
        &python,
        format!(
            "#!/bin/sh\nprintf '%s' \"$*\" > '{}'\nexit 17\n",
            marker.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o700)).unwrap();
    let url = url_of(Some(vec![json("200 OK", r#"{"ready":true}"#)]));
    // A selector the server start refuses is irrelevant to the probe.
    let output = Command::new(BINARY)
        .args(["healthcheck", &url])
        .env("NOEVIA_LAYA_IMPL", "python")
        .env("PATH", directory.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(!marker.exists(), "the probe started an interpreter");
}

#[test]
fn the_default_url_is_port_8040() {
    // Probe the default only when 8040 is free here, with our own scripted answer on it.
    let Ok(listener) = TcpListener::bind("127.0.0.1:8040") else {
        eprintln!("skipped: 127.0.0.1:8040 is in use on this host");
        return;
    };
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if stream.read(&mut byte).unwrap() != 1 {
                break;
            }
            head.push(byte[0]);
        }
        let body = r#"{"ready":true}"#;
        let _ = stream.write_all(
            format!(
                "HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        );
        String::from_utf8(head).unwrap()
    });
    let output = healthcheck(&[]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let head = server.join().unwrap();
    assert!(head.starts_with("GET /health HTTP/1.1\r\n"), "{head}");
    assert!(head.contains("\r\nHost: 127.0.0.1:8040\r\n"), "{head}");
}

fn oracle() -> Option<String> {
    match std::env::var("LAYA_HEALTH_ORACLE_PYTHON") {
        Ok(python) if !python.is_empty() => Some(python),
        _ => {
            assert!(
                std::env::var("LAYA_HEALTH_ORACLE_REQUIRED").as_deref() != Ok("1"),
                "LAYA_HEALTH_ORACLE_REQUIRED=1 but LAYA_HEALTH_ORACLE_PYTHON is unset"
            );
            None
        }
    }
}

#[test]
fn every_scenario_matches_the_python_reference() {
    let Some(python) = oracle() else {
        eprintln!("skipped: LAYA_HEALTH_ORACLE_PYTHON unset");
        return;
    };
    let mut checked = 0;
    for (name, script, healthy) in scenarios() {
        // Fresh servers: each side gets the scripted sequence from its start.
        let rust = healthcheck(&[&url_of(script.clone())]);
        let url = url_of(script);
        // The production HEALTHCHECK's own program text with the URL substituted.
        let program = format!("import urllib.request; urllib.request.urlopen('{url}',timeout=3)");
        let mut reference = Command::new(&python);
        reference.args(["-I", "-c", &program]);
        for proxy in ["http_proxy", "https_proxy", "all_proxy", "no_proxy"] {
            reference
                .env_remove(proxy)
                .env_remove(proxy.to_ascii_uppercase());
        }
        let reference = reference.output().unwrap();
        assert_eq!(
            reference.status.success(),
            healthy,
            "{name}: reference disagrees with the hand verdict: {}",
            String::from_utf8_lossy(&reference.stderr)
        );
        assert_eq!(
            rust.status.success(),
            reference.status.success(),
            "{name}: rust {:?} reference {:?}",
            rust.status,
            reference.status
        );
        // Docker reads 0 healthy and 1 unhealthy; Python's uncaught exception is exit 1 too.
        assert_eq!(rust.status.code(), reference.status.code(), "{name}");
        checked += 1;
    }
    assert_eq!(checked, scenarios().len());
}
