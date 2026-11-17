//! The qualification client (`code_verify::qualify`, core `native-verifier-client.cjs`):
//!
//! * the acceptance gates against core's own `native-verifier-assertions.cjs`, run by Node over the
//!   same cases (`CODE_VERIFY_QUALIFY_ORACLE=<core checkout>`, `_REQUIRED=1` makes a missing oracle
//!   a failure), plus the hand-read expected verdict of every case;
//! * raw and measured cases against a scripted fake verifier on a temporary unix socket, with a
//!   receipt and witness tree in a temporary directory (owner = the test's own uid/gid);
//! * the binary's context gate.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use code_verify::qualify::{
    self, assert_final_admission, assert_not_admitted, assert_refusal, measured_nonce, raw_request,
    Paths,
};
use js_json::{wtf16, JValue};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

fn parse(text: &str) -> JValue {
    wtf16::parse(text).unwrap()
}

// ---------------------------------------------------------------------------------------------
// Acceptance gates: hand verdicts and the Node oracle.

struct Case {
    json: JValue,
    rust: Result<(), String>,
    expect_ok: bool,
}

fn refusal_case(mode: &str, result: &str, expect_ok: bool) -> Case {
    Case {
        json: JValue::obj([
            ("fn", JValue::Str("refusal".into())),
            ("mode", JValue::Str(mode.into())),
            ("result", JValue::Str(result.into())),
        ]),
        rust: assert_refusal(mode, &parse(result)).map_err(|f| f.message),
        expect_ok,
    }
}

fn final_case(receipt: &str, nonce: &str, count: f64, expect_ok: bool) -> Case {
    Case {
        json: JValue::obj([
            ("fn", JValue::Str("final".into())),
            ("receipt", JValue::Str(receipt.into())),
            ("nonce", JValue::Str(nonce.into())),
            ("count", JValue::Num(count)),
        ]),
        rust: assert_final_admission(&parse(receipt), nonce, count).map_err(|f| f.message),
        expect_ok,
    }
}

fn not_admitted_case(dir: &Path, expect_ok: bool) -> Case {
    Case {
        json: JValue::obj([
            ("fn", JValue::Str("notAdmitted".into())),
            ("dir", JValue::Str(dir.display().to_string())),
        ]),
        rust: assert_not_admitted(dir).map_err(|f| f.message),
        expect_ok,
    }
}

fn receipt_text(nonce: &str, complete: &str, spawned: &str) -> String {
    format!(
        r#"{{"noevia":"verify-admission/1","nonce":"{nonce}","complete":{complete},"testHelpersSpawned":{spawned}}}"#
    )
}

#[test]
fn acceptance_gates_match_hand_verdicts_and_node() {
    let n = measured_nonce();
    let tree = tempfile::tempdir().unwrap();
    let empty = tree.path().join("empty");
    fs::create_dir(&empty).unwrap();
    let admitted = tree.path().join("admitted");
    fs::create_dir(&admitted).unwrap();
    fs::write(admitted.join("operator-started"), "{}").unwrap();
    let dangling = tree.path().join("dangling");
    fs::create_dir(&dangling).unwrap();
    std::os::unix::fs::symlink(
        tree.path().join("nowhere"),
        dangling.join("operator-started"),
    )
    .unwrap();
    let file = tree.path().join("file");
    fs::write(&file, "x").unwrap();
    let linked = tree.path().join("linked");
    std::os::unix::fs::symlink(&empty, &linked).unwrap();

    let ok = |s, c| {
        format!(r#"{{"status":"{s}","report":null,"error":{{"code":"{c}","message":"m"}}}}"#)
    };
    let cases = vec![
        refusal_case("bad-head", &ok("error", "checkout"), true),
        refusal_case("unconfigured", &ok("unavailable", "not_configured"), true),
        refusal_case("hostile-config", &ok("error", "hostile_source"), true),
        refusal_case("copy-deadline", &ok("error", "checkout"), true),
        refusal_case("bad-head", &ok("unavailable", "checkout"), false),
        refusal_case("bad-head", &ok("error", "busy"), false),
        refusal_case("pass", &ok("error", "checkout"), false),
        refusal_case("__proto__", &ok("error", "checkout"), false),
        refusal_case(
            "bad-head",
            r#"{"status":"error","error":{"code":"checkout"}}"#,
            false,
        ),
        refusal_case(
            "bad-head",
            r#"{"status":"error","report":{},"error":{"code":"checkout"}}"#,
            false,
        ),
        refusal_case(
            "bad-head",
            r#"{"status":"error","report":null,"error":null}"#,
            false,
        ),
        refusal_case("bad-head", r#"{"status":"error","report":null}"#, false),
        refusal_case(
            "bad-head",
            r#"{"status":"error","report":null,"error":"checkout"}"#,
            false,
        ),
        refusal_case(
            "bad-head",
            r#"{"status":"error","report":null,"error":{"code":["checkout"]}}"#,
            false,
        ),
        final_case(&receipt_text(&n, "true", "1"), &n, 1.0, true),
        final_case(&receipt_text(&n, "true", "0"), &n, 0.0, true),
        final_case(&receipt_text(&n, "true", "1"), &n, 0.0, false),
        final_case(&receipt_text(&n, "true", "0"), &n, 1.0, false),
        final_case(&receipt_text(&n, "true", "2"), &n, 2.0, false),
        final_case(&receipt_text(&n, "true", "1.0"), &n, 1.0, true),
        final_case(&receipt_text(&n, "true", "\"1\""), &n, 1.0, false),
        final_case(&receipt_text(&n, "true", "-0"), &n, 0.0, false),
        final_case(&receipt_text(&n, "true", "-0.0"), &n, 0.0, false),
        final_case(&receipt_text(&n, "true", "true"), &n, 1.0, false),
        final_case(&receipt_text(&n, "1", "1"), &n, 1.0, false),
        final_case(&receipt_text(&n, "\"true\"", "1"), &n, 1.0, false),
        final_case(&receipt_text(&n, "false", "1"), &n, 1.0, false),
        final_case(&receipt_text(&"ab".repeat(16), "true", "1"), &n, 1.0, false),
        final_case(
            &receipt_text(&n.to_uppercase(), "true", "1"),
            &n,
            1.0,
            false,
        ),
        final_case(
            &format!(
                r#"{{"noevia":"verify-admission/2","nonce":"{n}","complete":true,"testHelpersSpawned":1}}"#
            ),
            &n,
            1.0,
            false,
        ),
        final_case(
            &format!(r#"{{"nonce":"{n}","complete":true,"testHelpersSpawned":1}}"#),
            &n,
            1.0,
            false,
        ),
        final_case(
            &format!(
                r#"{{"noevia":"verify-admission/1","noevia":"x","nonce":"{n}","complete":true,"testHelpersSpawned":1}}"#
            ),
            &n,
            1.0,
            false,
        ),
        final_case(
            &format!(
                r#"{{"noevia":"x","noevia":"verify-admission/1","nonce":"{n}","complete":true,"testHelpersSpawned":1,"extra":[1]}}"#
            ),
            &n,
            1.0,
            true,
        ),
        final_case("null", &n, 1.0, false),
        final_case("[]", &n, 1.0, false),
        final_case("[1]", &n, 1.0, false),
        final_case("\"verify-admission/1\"", &n, 1.0, false),
        final_case("1", &n, 1.0, false),
        final_case("{}", &n, 0.0, false),
        not_admitted_case(&empty, true),
        not_admitted_case(&admitted, false),
        not_admitted_case(&dangling, true),
        not_admitted_case(&linked, true),
        not_admitted_case(&file, false),
        not_admitted_case(&tree.path().join("missing"), false),
    ];
    for (i, c) in cases.iter().enumerate() {
        assert_eq!(
            c.rust.is_ok(),
            c.expect_ok,
            "case {i} {}: rust {:?}",
            wtf16::stringify(&c.json).unwrap(),
            c.rust
        );
    }
    // The explicit messages of the assertion module, kept.
    assert_eq!(
        cases[40].rust.as_ref().unwrap_err(),
        "operator command was admitted"
    );
    assert_eq!(
        cases[43].rust.as_ref().unwrap_err(),
        "independent witness mount must exist"
    );
    assert_eq!(
        cases[16].rust.as_ref().unwrap_err(),
        "actual test-helper creation count"
    );

    let Some(core) = oracle_core() else { return };
    let file = tree.path().join("cases.json");
    let list = JValue::Arr(cases.iter().map(|c| c.json.clone()).collect());
    fs::write(&file, wtf16::stringify(&list).unwrap()).unwrap();
    let out = Command::new("node")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/qualify-assertions-oracle.cjs"
        ))
        .arg(core)
        .arg(file)
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let verdicts = parse(&String::from_utf8(out.stdout).unwrap());
    let JValue::Arr(verdicts) = verdicts else {
        panic!("oracle answer")
    };
    assert_eq!(verdicts.len(), cases.len());
    for (i, (c, v)) in cases.iter().zip(&verdicts).enumerate() {
        assert_eq!(
            v.get("ok").as_bool(),
            Some(c.rust.is_ok()),
            "case {i} {}: node {} rust {:?}",
            wtf16::stringify(&c.json).unwrap(),
            wtf16::stringify(v).unwrap(),
            c.rust
        );
    }
    // Node's own explicit messages are the ones kept.
    for i in [16, 40, 43] {
        assert_eq!(
            verdicts[i].get("message").as_str(),
            cases[i].rust.as_ref().err().map(String::as_str),
            "case {i}"
        );
    }
}

fn oracle_core() -> Option<PathBuf> {
    match std::env::var_os("CODE_VERIFY_QUALIFY_ORACLE") {
        Some(p) if !p.is_empty() => Some(PathBuf::from(p)),
        _ => {
            assert!(
                std::env::var_os("CODE_VERIFY_QUALIFY_ORACLE_REQUIRED").is_none(),
                "CODE_VERIFY_QUALIFY_ORACLE_REQUIRED is set but CODE_VERIFY_QUALIFY_ORACLE is not"
            );
            eprintln!("CODE_VERIFY_QUALIFY_ORACLE unset: Node oracle skipped");
            None
        }
    }
}

#[test]
fn raw_request_is_nodes_line() {
    assert_eq!(
        raw_request(Some(SHA), qualify::SOURCE),
        format!(
            "{{\"noevia\":\"verify\",\"repo\":\"synthetic\",\"source\":\"/workspaces/synthetic\",\"headSha\":\"{SHA}\",\"nonce\":\"{}\"}}\n",
            "ab".repeat(16)
        )
    );
    // `headSha: undefined` is left out by JSON.stringify.
    assert_eq!(
        raw_request(None, qualify::SOURCE),
        format!(
            "{{\"noevia\":\"verify\",\"repo\":\"synthetic\",\"source\":\"/workspaces/synthetic\",\"nonce\":\"{}\"}}\n",
            "ab".repeat(16)
        )
    );
}

// ---------------------------------------------------------------------------------------------
// The client against a scripted fake verifier.

struct Tree {
    dir: tempfile::TempDir,
    paths: Paths,
}

fn tree() -> Tree {
    let dir = tempfile::tempdir().unwrap();
    let proof = dir.path().join("proof");
    fs::create_dir(&proof).unwrap();
    let me = fs::metadata(dir.path()).unwrap();
    let paths = Paths {
        socket: dir.path().join("verify.sock"),
        receipt: dir.path().join("receipt.json"),
        proof,
        source: "/workspaces/synthetic".into(),
        receipt_owner: (me.uid(), me.gid()),
    };
    Tree { dir, paths }
}

fn write_receipt(paths: &Paths, text: &str, mode: u32) {
    let _ = fs::remove_file(&paths.receipt);
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&paths.receipt)
        .unwrap();
    f.write_all(text.as_bytes()).unwrap();
    // The umask may have cleared bits; set exactly.
    fs::set_permissions(&paths.receipt, fs::Permissions::from_mode(mode)).unwrap();
}

fn good_receipt(paths: &Paths, spawned: u32) {
    write_receipt(
        paths,
        &receipt_text(&measured_nonce(), "true", &spawned.to_string()),
        0o600,
    );
}

/// A verifier that serves one connection: `serve` gets the request line (or what came before
/// EOF/close) and the stream, and answers as it likes.
fn verifier(
    socket: &Path,
    serve: impl FnOnce(String, &mut UnixStream) + Send + 'static,
) -> thread::JoinHandle<()> {
    let listener = UnixListener::bind(socket).unwrap();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        let _ = reader.read_line(&mut line);
        serve(line, &mut stream);
    })
}

fn answer(request: &str, fields: &str) -> String {
    let req = parse(request.trim_end());
    format!(
        "{{\"noevia\":\"verify-result\",\"nonce\":\"{}\",{fields}}}\n",
        req.get("nonce").as_str().unwrap()
    )
}

/// A measured answer for the request's commit: ok, exit 0, not timed out, tail "ok\n"; each
/// override replaces its field (raw JSON value) or adds one, so no key is written twice.
fn passed(request: &str, overrides: &[(&str, &str)]) -> String {
    let head = parse(request.trim_end())
        .get("headSha")
        .as_str()
        .unwrap()
        .to_string();
    let mut fields: Vec<(String, String)> = [
        ("ok", "true".to_string()),
        ("headSha", format!("\"{head}\"")),
        ("exitCode", "0".to_string()),
        ("timedOut", "false".to_string()),
        ("tail", "\"ok\\n\"".to_string()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    for (k, v) in overrides {
        match fields.iter_mut().find(|(fk, _)| fk == k) {
            Some(field) => field.1 = v.to_string(),
            None => fields.push((k.to_string(), v.to_string())),
        }
    }
    let body: Vec<String> = fields.iter().map(|(k, v)| format!("\"{k}\":{v}")).collect();
    answer(request, &body.join(","))
}

fn no_stdin() -> Box<dyn Read + Send> {
    Box::new(std::io::empty())
}

fn run_case(
    t: &Tree,
    mode: &str,
    stdin: Box<dyn Read + Send>,
) -> (Result<(), qualify::Failure>, String) {
    let mut out = Vec::new();
    let r = qualify::run(Some(mode), Some(SHA), &t.paths, stdin, &mut out);
    (r, String::from_utf8(out).unwrap())
}

fn last_line(out: &str) -> JValue {
    parse(out.trim_end().lines().last().unwrap())
}

#[test]
fn measured_pass_fail_and_timeout() {
    type Case<'a> = (&'a str, &'a [(&'a str, &'a str)], &'a str);
    let cases: [Case; 4] = [
        ("pass", &[], "passed"),
        (
            "identity",
            &[("tail", "\"x IDENTITY_AND_ISOLATION_OK\\n\"")],
            "passed",
        ),
        ("fail", &[("exitCode", "7")], "failed"),
        (
            "timeout",
            &[
                ("exitCode", "null"),
                ("signal", "\"SIGKILL\""),
                ("timedOut", "true"),
            ],
            "failed",
        ),
    ];
    for (mode, fields, status) in cases {
        let t = tree();
        good_receipt(&t.paths, 1);
        let server = verifier(&t.paths.socket, move |req, s| {
            let r = parse(req.trim_end());
            assert_eq!(r.get("repo").as_str(), Some("synthetic"));
            assert_eq!(r.get("source").as_str(), Some("/workspaces/synthetic"));
            assert_eq!(r.get("headSha").as_str(), Some(SHA));
            assert_eq!(r.get("nonce").as_str(), Some(measured_nonce().as_str()));
            let line = passed(&req, fields);
            s.write_all(line.as_bytes()).unwrap();
        });
        let (r, out) = run_case(&t, mode, no_stdin());
        server.join().unwrap();
        r.unwrap_or_else(|f| panic!("{mode}: {f}"));
        let line = last_line(&out);
        assert_eq!(line.get("case").as_str(), Some(mode));
        assert_eq!(line.get("status").as_str(), Some(status), "{mode}");
        assert_eq!(
            line.get("report").get("measuredBy").as_str(),
            Some("verifier")
        );
        assert_eq!(
            line.get("report").get("taskId").as_str(),
            Some(qualify::TASK_ID)
        );
        assert!(matches!(line.get("error"), JValue::Null));
        // Node's key order: case, status, report, error.
        let JValue::Obj(items) = &line else { panic!() };
        let keys: Vec<&str> = items.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["case", "status", "report", "error"]);
    }
}

#[test]
fn measured_refusals_need_a_zero_count_receipt() {
    for (mode, code, status, repo, head) in [
        ("bad-head", "checkout", "error", "synthetic", "1".repeat(40)),
        (
            "unconfigured",
            "not_configured",
            "unavailable",
            "other",
            SHA.to_string(),
        ),
        (
            "hostile-config",
            "hostile_source",
            "error",
            "synthetic",
            SHA.to_string(),
        ),
    ] {
        for spawned in [0, 1] {
            let t = tree();
            good_receipt(&t.paths, spawned);
            let head = head.clone();
            let server = verifier(&t.paths.socket, move |req, s| {
                let r = parse(req.trim_end());
                assert_eq!(r.get("repo").as_str(), Some(repo));
                assert_eq!(r.get("headSha").as_str(), Some(head.as_str()));
                let line = answer(
                    &req,
                    &format!("\"ok\":false,\"error\":\"{code}\",\"message\":\"no\""),
                );
                s.write_all(line.as_bytes()).unwrap();
            });
            let (r, out) = run_case(&t, mode, no_stdin());
            server.join().unwrap();
            if spawned == 0 {
                r.unwrap_or_else(|f| panic!("{mode}: {f}"));
                let line = last_line(&out);
                assert_eq!(line.get("status").as_str(), Some(status));
                assert_eq!(line.get("error").get("code").as_str(), Some(code));
                assert!(matches!(line.get("report"), JValue::Null));
            } else {
                let f = r.unwrap_err();
                assert_eq!(f.message, "actual test-helper creation count", "{mode}");
                assert!(out.is_empty());
            }
        }
    }
}

#[test]
fn measured_receipt_must_be_the_verifiers() {
    // mode, symlink, extra link: each refused although the run passed.
    for (what, setup) in [
        ("mode", 0u8),
        ("symlink", 1),
        ("hard link", 2),
        ("missing", 3),
        ("not JSON", 4),
        ("too big", 5),
    ] {
        let t = tree();
        match setup {
            0 => write_receipt(
                &t.paths,
                &receipt_text(&measured_nonce(), "true", "1"),
                0o644,
            ),
            1 => {
                let real = t.dir.path().join("real.json");
                fs::write(&real, receipt_text(&measured_nonce(), "true", "1")).unwrap();
                fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
                std::os::unix::fs::symlink(real, &t.paths.receipt).unwrap();
            }
            2 => {
                good_receipt(&t.paths, 1);
                fs::hard_link(&t.paths.receipt, t.dir.path().join("second")).unwrap();
            }
            3 => {}
            4 => write_receipt(&t.paths, "{\"noevia\":", 0o600),
            _ => write_receipt(&t.paths, &" ".repeat(1025), 0o600),
        }
        let server = verifier(&t.paths.socket, |req, s| {
            s.write_all(passed(&req, &[]).as_bytes()).unwrap();
        });
        let (r, _) = run_case(&t, "pass", no_stdin());
        server.join().unwrap();
        let f = r.expect_err(what);
        match setup {
            1 => assert_eq!(f.code.as_deref(), Some("ELOOP"), "{f}"),
            3 => assert_eq!(f.code.as_deref(), Some("ENOENT"), "{f}"),
            4 => assert_eq!(f.name, "SyntaxError"),
            _ => assert_eq!(f.code.as_deref(), Some("ERR_ASSERTION"), "{what}: {f}"),
        }
    }
}

#[test]
fn measured_report_must_exist_and_match() {
    // An answer for another commit is not a measurement: no report, the case fails.
    let t = tree();
    good_receipt(&t.paths, 1);
    let server = verifier(&t.paths.socket, |req, s| {
        let line = answer(
            &req,
            &format!(
                "\"ok\":true,\"headSha\":\"{}\",\"exitCode\":0",
                "2".repeat(40)
            ),
        );
        s.write_all(line.as_bytes()).unwrap();
    });
    let (r, out) = run_case(&t, "pass", no_stdin());
    server.join().unwrap();
    let f = r.unwrap_err();
    assert!(f.message.contains("bad_answer"), "{f}");
    assert!(out.is_empty());

    // A passing case whose run failed.
    let t = tree();
    good_receipt(&t.paths, 1);
    let server = verifier(&t.paths.socket, |req, s| {
        s.write_all(passed(&req, &[("exitCode", "3")]).as_bytes())
            .unwrap();
    });
    let (r, _) = run_case(&t, "pass", no_stdin());
    server.join().unwrap();
    assert!(r.is_err());

    // An answered exit code of -0: Verify counts it as passed (`=== 0`), the client's strict
    // `assert.equal(exitCode, 0)` does not.
    let t = tree();
    good_receipt(&t.paths, 1);
    let server = verifier(&t.paths.socket, |req, s| {
        s.write_all(passed(&req, &[("exitCode", "-0")]).as_bytes())
            .unwrap();
    });
    let (r, _) = run_case(&t, "pass", no_stdin());
    server.join().unwrap();
    assert_eq!(r.unwrap_err().message, "passing exit code");

    // identity without its marker.
    let t = tree();
    good_receipt(&t.paths, 1);
    let server = verifier(&t.paths.socket, |req, s| {
        s.write_all(passed(&req, &[]).as_bytes()).unwrap();
    });
    let (r, _) = run_case(&t, "identity", no_stdin());
    server.join().unwrap();
    assert_eq!(r.unwrap_err().message, "identity marker");
}

#[test]
fn measured_tail_and_saturation() {
    let t = tree();
    good_receipt(&t.paths, 1);
    let server = verifier(&t.paths.socket, |req, s| {
        let tail = format!("\"{}\\u001b[31m\\u0000END\\n\"", "x".repeat(2000));
        let line = passed(
            &req,
            &[
                ("tail", tail.as_str()),
                ("totalBytes", "2097160"),
                ("truncated", "true"),
            ],
        );
        s.write_all(line.as_bytes()).unwrap();
    });
    let (r, out) = run_case(&t, "tail", no_stdin());
    server.join().unwrap();
    r.unwrap_or_else(|f| panic!("{f}"));
    let report = last_line(&out).get("report").clone();
    assert!(report.get("tailBytes").as_num().unwrap() <= 1024.0);
    assert_eq!(report.get("truncated").as_bool(), Some(true));

    // Without a total the tail case fails.
    let t = tree();
    good_receipt(&t.paths, 1);
    let server = verifier(&t.paths.socket, |req, s| {
        s.write_all(passed(&req, &[("truncated", "true")]).as_bytes())
            .unwrap();
    });
    let (r, _) = run_case(&t, "tail", no_stdin());
    server.join().unwrap();
    assert_eq!(r.unwrap_err().message, "tail total bytes");

    // Saturation must not pass; the receipt is not read.
    for (exit, ok) in [("1", true), ("0", false)] {
        let t = tree();
        let server = verifier(&t.paths.socket, move |req, s| {
            s.write_all(passed(&req, &[("exitCode", exit)]).as_bytes())
                .unwrap();
        });
        let (r, _) = run_case(&t, "saturation", no_stdin());
        server.join().unwrap();
        assert_eq!(r.is_ok(), ok, "saturation exit {exit}: {r:?}");
    }
}

#[test]
fn measured_witnessed_cases() {
    // admission-witness-control: the witness must be clean before and tripped after.
    let t = tree();
    good_receipt(&t.paths, 1);
    let proof = t.paths.proof.clone();
    let server = verifier(&t.paths.socket, move |req, s| {
        fs::write(proof.join("operator-started"), r#"{"uid":1003,"pid":77}"#).unwrap();
        s.write_all(passed(&req, &[]).as_bytes()).unwrap();
    });
    let (r, _) = run_case(&t, "admission-witness-control", no_stdin());
    server.join().unwrap();
    r.unwrap_or_else(|f| panic!("{f}"));

    // Already tripped before the run: refused before any connect.
    let t = tree();
    fs::write(t.paths.proof.join("operator-started"), "{}").unwrap();
    let (r, _) = run_case(&t, "admission-witness-control", no_stdin());
    assert_eq!(r.unwrap_err().message, "operator command was admitted");

    // Never tripped: the control fails.
    let t = tree();
    good_receipt(&t.paths, 1);
    let server = verifier(&t.paths.socket, |req, s| {
        s.write_all(passed(&req, &[]).as_bytes()).unwrap();
    });
    let (r, _) = run_case(&t, "admission-witness-control", no_stdin());
    server.join().unwrap();
    assert_eq!(r.unwrap_err().message, "witness did not see the admission");

    // copy-descendant: the git-uid proof.
    for (proof_text, ok) in [
        (r#"{"uid":1002,"pid":42}"#, true),
        (r#"{"uid":1003,"pid":42}"#, false),
        (r#"{"uid":1002,"pid":0}"#, false),
        (r#"{"uid":1002,"pid":4.5}"#, false),
        (r#"{"uid":"1002","pid":42}"#, false),
    ] {
        let t = tree();
        good_receipt(&t.paths, 1);
        let proof = t.paths.proof.clone();
        let server = verifier(&t.paths.socket, move |req, s| {
            fs::write(proof.join("copy-started"), proof_text).unwrap();
            s.write_all(passed(&req, &[]).as_bytes()).unwrap();
        });
        let (r, _) = run_case(&t, "copy-descendant", no_stdin());
        server.join().unwrap();
        assert_eq!(r.is_ok(), ok, "{proof_text}: {r:?}");
    }

    // admission-early-control: exit 1, witness clean, receipt count 1.
    for (spawned, ok) in [(1, true), (0, false)] {
        let t = tree();
        good_receipt(&t.paths, spawned);
        let server = verifier(&t.paths.socket, |req, s| {
            s.write_all(passed(&req, &[("exitCode", "1")]).as_bytes())
                .unwrap();
        });
        let (r, _) = run_case(&t, "admission-early-control", no_stdin());
        server.join().unwrap();
        assert_eq!(r.is_ok(), ok, "early control count {spawned}: {r:?}");
    }

    // copy-deadline: refused, zero count, witness still clean afterwards.
    let t = tree();
    good_receipt(&t.paths, 0);
    let server = verifier(&t.paths.socket, |req, s| {
        s.write_all(answer(&req, "\"ok\":false,\"error\":\"checkout\"").as_bytes())
            .unwrap();
    });
    let (r, _) = run_case(&t, "copy-deadline", no_stdin());
    server.join().unwrap();
    r.unwrap_or_else(|f| panic!("{f}"));
}

#[test]
fn raw_cases_need_a_close_without_an_answer() {
    for mode in ["malformed", "partial", "oversized"] {
        let t = tree();
        let (seen_tx, seen) = mpsc::channel();
        let server = verifier(&t.paths.socket, move |line, s| {
            let mut rest = Vec::new();
            let _ = s.read_to_end(&mut rest); // until the read timeout or the client's close
            seen_tx
                .send(format!("{line}{}", String::from_utf8_lossy(&rest)))
                .unwrap();
        });
        let (r, out) = run_case(&t, mode, no_stdin());
        server.join().unwrap();
        r.unwrap_or_else(|f| panic!("{mode}: {f}"));
        assert_eq!(out, format!("{{\"case\":\"{mode}\",\"noAnswer\":true}}\n"));
        let sent = seen.recv().unwrap();
        match mode {
            "malformed" => assert_eq!(sent, "{not-json}\n"),
            "partial" => assert_eq!(sent, raw_request(Some(SHA), qualify::SOURCE).trim_end()),
            _ => assert!(sent.bytes().all(|b| b == b'x') && !sent.is_empty()),
        }
    }

    // Any answer byte fails the case and is shown with the receipt state.
    let t = tree();
    let server = verifier(&t.paths.socket, |_, s| {
        s.write_all(b"{\"ok\":true}\n").unwrap();
    });
    let (r, out) = run_case(&t, "malformed", no_stdin());
    server.join().unwrap();
    let f = r.unwrap_err();
    assert!(f.message.starts_with("refusal/cancellation cannot return a passing measurement; received=\"{\\\"ok\\\":true}\\n\"; admission={\"unavailable\":\"ENOENT\"}"), "{f}");
    assert!(out.is_empty());
}

#[test]
fn raw_shutdown_prints_the_marker_first() {
    let t = tree();
    let server = verifier(&t.paths.socket, |line, _| {
        assert_eq!(line, raw_request(Some(SHA), qualify::SOURCE));
    });
    let (r, out) = run_case(&t, "shutdown", no_stdin());
    server.join().unwrap();
    r.unwrap_or_else(|f| panic!("{f}"));
    assert_eq!(
        out,
        "SHUTDOWN_REQUEST_SENT\n{\"case\":\"shutdown\",\"noAnswer\":true}\n"
    );
}

struct ChanRead(mpsc::Receiver<Vec<u8>>);

impl Read for ChanRead {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self.0.recv() {
            Ok(bytes) => {
                let n = bytes.len().min(buf.len());
                buf[..n].copy_from_slice(&bytes[..n]);
                Ok(n)
            }
            Err(_) => Ok(0),
        }
    }
}

#[test]
fn raw_disconnect_hangs_up_after_the_release() {
    let t = tree();
    let (release, stdin) = mpsc::channel::<Vec<u8>>();
    let (hung_up_tx, hung_up) = mpsc::channel();
    let server = verifier(&t.paths.socket, move |line, s| {
        assert_eq!(line, raw_request(Some(SHA), qualify::SOURCE));
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        // The command is "admitted": the host releases the cancel; the client must hang up.
        release.send(b"cancel\n".to_vec()).unwrap();
        let mut rest = Vec::new();
        let n = s.read_to_end(&mut rest).unwrap();
        hung_up_tx.send(n).unwrap();
    });
    let (r, out) = run_case(&t, "disconnect", Box::new(ChanRead(stdin)));
    server.join().unwrap();
    r.unwrap_or_else(|f| panic!("{f}"));
    assert_eq!(hung_up.recv().unwrap(), 0);
    assert_eq!(out, "{\"case\":\"disconnect\",\"noAnswer\":true}\n");

    // A verifier that closes before the release fails the case.
    let t = tree();
    let (_keep, stdin) = mpsc::channel::<Vec<u8>>();
    let server = verifier(&t.paths.socket, |_, _| {});
    let (r, _) = run_case(&t, "disconnect", Box::new(ChanRead(stdin)));
    server.join().unwrap();
    let f = r.unwrap_err();
    assert!(
        f.message
            .starts_with("verifier closed before observed command cancellation; received=\"\""),
        "{f}"
    );
}

#[test]
fn raw_connect_waits_for_the_verifier() {
    let t = tree();
    let socket = t.paths.socket.clone();
    let late = thread::spawn(move || {
        thread::sleep(Duration::from_millis(300));
        verifier(&socket, |_, _| {}).join().unwrap();
    });
    let (r, _) = run_case(&t, "malformed", no_stdin());
    late.join().unwrap();
    r.unwrap_or_else(|f| panic!("{f}"));
}

#[test]
fn binary_refuses_outside_the_qualification_context() {
    let out = Command::new(env!("CARGO_BIN_EXE_code-verify-qualify-client"))
        .args(["pass", SHA])
        .env_remove("NOEVIA_NATIVE_VERIFIER_QUALIFICATION")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "Error: isolated qualification context required\n"
    );
    let out = Command::new(env!("CARGO_BIN_EXE_code-verify-qualify-client"))
        .args(["pass", SHA])
        .env("NOEVIA_NATIVE_VERIFIER_QUALIFICATION", "true")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
}
