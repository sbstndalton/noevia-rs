//! The real probe (reqwest) against loopback sockets, and the binary end to end. Loopback only: nothing leaves the
//! machine. Plus the named differences from the script, pinned.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use remote_services::{header_lines, host_allowed, probe_timeout, services, url_host, Env, Http, Network, HEADER_LINES};

/// Serves `answers` (raw bytes, one per connection, then an optional pause and close) and reports each request head.
fn serve(answers: Vec<(Vec<u8>, Duration)>) -> (String, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for (answer, pause) in answers {
            let Ok((mut s, _)) = listener.accept() else { return };
            let mut head = Vec::new();
            let mut buf = [0u8; 1024];
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                match s.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => head.extend_from_slice(&buf[..n]),
                }
            }
            let _ = tx.send(String::from_utf8_lossy(&head).into_owned());
            let _ = s.write_all(&answer);
            std::thread::sleep(pause);
        }
    });
    (format!("http://{addr}"), rx)
}

fn answer(status: &str, extra: &str, body: &str) -> Vec<u8> {
    format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n{body}", body.len()).into_bytes()
}

const T: Duration = Duration::from_secs(2);

#[test]
fn statuses_come_back_and_redirects_are_not_followed() {
    for (status, code) in [("200 OK", 200), ("204 No Content", 204), ("401 Unauthorized", 401), ("503 Busy", 503)] {
        let body = if code == 204 { "" } else { "ok" };
        let (base, rx) = serve(vec![(answer(status, "", body), Duration::ZERO)]);
        let got = Network.status(format!("{base}/health").as_bytes(), &[], T);
        assert_eq!(got, Some(code), "{status}");
        assert!(rx.recv().unwrap().starts_with("GET /health HTTP/1.1\r\n"));
    }
    let (base, rx) = serve(vec![
        (answer("301 Moved", "Location: /elsewhere\r\n", ""), Duration::ZERO),
        (answer("200 OK", "", "x"), Duration::ZERO),
    ]);
    assert_eq!(Network.status(format!("{base}/health").as_bytes(), &[], T), Some(301));
    assert!(rx.recv().unwrap().starts_with("GET /health "));
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "the redirect was followed");
}

#[test]
fn the_validated_lines_are_sent_as_headers() {
    let (base, rx) = serve(vec![(answer("200 OK", "", ""), Duration::ZERO)]);
    let lines = header_lines(b"Authorization: Bearer qa-key-3\r\nX-QA:   two words  \n").unwrap();
    assert_eq!(Network.status(base.as_bytes(), &lines, T), Some(200));
    let head = rx.recv().unwrap().to_ascii_lowercase();
    assert!(head.contains("\r\nauthorization: bearer qa-key-3\r\n"), "{head}");
    assert!(head.contains("\r\nx-qa: two words\r\n"), "{head}");
}

#[test]
fn no_answer_in_time_or_a_cut_answer_is_no_answer() {
    // Headers, then the body stalls past the bound: curl's --max-time fails the same way.
    let stall = b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nab".to_vec();
    let (base, _rx) = serve(vec![(stall, Duration::from_secs(4))]);
    let start = Instant::now();
    assert_eq!(Network.status(base.as_bytes(), &[], Duration::from_secs(1)), None);
    assert!(start.elapsed() < Duration::from_secs(3));
    // The connection closes before the announced body.
    let cut = b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nab".to_vec();
    let (base, _rx) = serve(vec![(cut, Duration::ZERO)]);
    assert_eq!(Network.status(base.as_bytes(), &[], T), None);
    // Nobody listening.
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    assert_eq!(Network.status(format!("http://127.0.0.1:{port}/").as_bytes(), &[], T), None);
}

fn bin(args: &[&str], vars: &[(&str, &str)]) -> (i32, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_remote-services"));
    cmd.env_clear().args(args);
    for (k, v) in vars {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn the_binary_lists_reports_and_answers_the_sourced_functions() {
    let (base, _rx) = serve(vec![
        (answer("204 No Content", "", ""), Duration::ZERO),
        (answer("403 Forbidden", "", ""), Duration::ZERO),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let envf = dir.path().join("env");
    std::fs::write(
        &envf,
        format!(
            "NOEVIA_REMOTE_SERVICES=embed,laya,nope\nNOEVIA_REMOTE_EMBED_HEALTH_URL=\"{base}/health\"\nNOEVIA_REMOTE_EMBED_MACHINE=qa-pi\n"
        ),
    )
    .unwrap();
    let envs = envf.to_str().unwrap();
    let vars = [("NOEVIA_REMOTE_ENV_FILE", envs)];
    let (rc, out, err) = bin(&["--list"], &vars);
    assert_eq!((rc, out.as_str()), (0, "embedding\nsensitivity\n"));
    assert!(err.contains("unknown service 'nope' ignored (known: decision, sensitivity, embedding, reranker)"), "{err}");
    let (rc, out, _) = bin(&["--probe-one", "embedding"], &vars);
    assert_eq!((rc, out.as_str()), (0, "healthy|HTTP 204\n"));
    let (rc, out, _) = bin(&[], &vars);
    assert_eq!(rc, 0);
    assert_eq!(
        out,
        "PASS: embedding runs on machine qa-pi (HTTP 403 (needs auth))\nINFO: sensitivity is assigned to machine remote; \
         the local sidecar is not required. Not probed: no NOEVIA_REMOTE_SENSITIVITY_HEALTH_URL set\n"
    );
    assert_eq!(bin(&["--machine", "embedding"], &vars).1, "qa-pi\n");
    assert_eq!(bin(&["--local-service", "sensitivity"], &[]).1, "laya\n");
    assert_eq!(bin(&["--local-service", "nope"], &[]).1, "");
    assert_eq!(bin(&["--legacy-name", "decision"], &[]).1, "kev\n");
    let bads: [&[&str]; 4] = [&["--nope"], &[""], &["--probe-one"], &["--machine"]];
    for bad in bads {
        let (rc, out, err) = bin(bad, &[]);
        assert_eq!((rc, out.as_str()), (64, ""), "{bad:?}");
        assert!(err.starts_with("usage: remote-services "), "{err}");
    }
    // Unset services: nothing at all.
    assert_eq!(bin(&["--probe"], &[]), (0, String::new(), String::new()));
}

#[test]
fn an_auth_file_problem_names_the_variable_never_the_path_or_key() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let key = dir.path().join("key");
    std::fs::write(&key, "Authorization: Bearer qa-secret-4\n").unwrap();
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).unwrap();
    let vars = [
        ("NOEVIA_REMOTE_SERVICES", "rerank"),
        ("NOEVIA_REMOTE_RERANK_HEALTH_URL", "http://127.0.0.1:9/health"),
        ("NOEVIA_REMOTE_RERANK_AUTH_FILE", key.to_str().unwrap()),
    ];
    let (rc, out, err) = bin(&[], &vars);
    assert_eq!(rc, 0);
    assert_eq!(out, "WARN: reranker on machine remote is unhealthy (NOEVIA_REMOTE_RERANKER_AUTH_FILE unusable)\n");
    assert_eq!(
        err,
        "warning: NOEVIA_REMOTE_RERANKER_AUTH_FILE must have mode 0600 or stricter (chmod 600); the service is \
         reported unhealthy until it is fixed\n"
    );
    assert!(!format!("{out}{err}").contains("qa-secret") && !err.contains(key.to_str().unwrap()));
}

#[test]
fn named_differences_from_the_script() {
    // A timeout past the shell's integer range: the script keeps it (its [ -lt ] errors); here it is 3.
    for big in ["99999999999999999999", "9223372036854775808"] {
        let env = Env::from_pairs([("NOEVIA_REMOTE_PROBE_TIMEOUT", big)]);
        assert_eq!(probe_timeout(&env), (b"3".to_vec(), 3));
    }
    let env = Env::from_pairs([("NOEVIA_REMOTE_PROBE_TIMEOUT", "007")]);
    assert_eq!(probe_timeout(&env), (b"007".to_vec(), 7));
    // Items are never pathname-expanded: `*` is one unknown item wherever this runs.
    let (roles, warnings) = services(&Env::from_pairs([("NOEVIA_REMOTE_SERVICES", "*,embed")]));
    assert_eq!(roles, vec!["embedding"]);
    assert_eq!(warnings.len(), 1);
    assert!(String::from_utf8_lossy(&warnings[0]).contains("unknown service '*' ignored"));
    // A control byte in a header value: a header line by the script's rule, refused here before anything is sent.
    assert_eq!(header_lines(b"X-QA: a\x01b\n"), Err(HEADER_LINES));
    assert_eq!(header_lines(b"X-QA: a\tb\n").map(|l| l.len()), Ok(1));
    // A URL path with a space matches the script's rule (curl then refuses the URL; reqwest encodes it).
    assert_eq!(url_host(b"http://pi5.lan/a b"), Some(&b"pi5.lan"[..]));
    assert!(host_allowed(b"pi5.lan"));
}

#[test]
fn a_variable_read_drops_trailing_newlines_as_the_scripts_command_substitution_does() {
    let env = Env::from_pairs([("NOEVIA_REMOTE_EMBED_HEALTH_URL", "http://pi5.lan/h\n\n")]);
    assert_eq!(remote_services::var(&env, b"embedding", "HEALTH_URL"), b"http://pi5.lan/h".to_vec());
    let env = Env::from_pairs([("NOEVIA_REMOTE_EMBEDDING_HEALTH_URL", "\n")]);
    assert_eq!(remote_services::var(&env, b"embedding", "HEALTH_URL"), Vec::<u8>::new());
}
