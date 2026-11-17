//! Differential against noevia deploy/tools/seed-search-trusted.sh (verbatim copy in tests/oracle/, noevia
//! ad9329a6): every scenario runs through the script with bash and jq, and through the binary, each side in its own
//! config directory and with the same PATH stub for docker. Both must agree on the exit status, stdout, stderr (the
//! script's own lines), the docker call, the files left in the config directory with their bytes and modes, and no
//! temporary file left. Needs bash >= 4 and jq; without them the test says so and skips, except with CI or
//! SEED_TRUSTED_ORACLE_REQUIRED=1, where it fails.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use seed_search_trusted::{docker_args, is_image_ref, lists_ok, CODE};

const ORACLE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/oracle/seed-search-trusted.sh"
);
const BIN: &str = env!("CARGO_BIN_EXE_seed-search-trusted");

fn have_tools() -> bool {
    let bash = Command::new("bash")
        .arg("-c")
        .arg("[ ${BASH_VERSINFO[0]} -ge 4 ]")
        .status()
        .is_ok_and(|s| s.success());
    let jq = Command::new("jq")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !(bash && jq) {
        assert!(
            std::env::var_os("CI").is_none()
                && std::env::var_os("SEED_TRUSTED_ORACLE_REQUIRED").is_none(),
            "the differential needs bash >= 4 and jq on PATH"
        );
        eprintln!("skip - the differential needs bash >= 4 and jq on PATH");
    }
    bash && jq
}

/// docker: logs its arguments (one per line, then a separator), prints $STUB_FIX/out, exits with $STUB_FIX/status.
const DOCKER_STUB: &str = r#"#!/bin/bash
{ printf '%s\n' "$@"; echo '--'; } >> "$STUB_LOG"
[ -f "$STUB_FIX/err" ] && cat "$STUB_FIX/err" >&2
[ -f "$STUB_FIX/out" ] && cat "$STUB_FIX/out"
[ -f "$STUB_FIX/status" ] && exit "$(cat "$STUB_FIX/status")"
exit 0
"#;

#[derive(Clone, Debug, Default)]
struct Case {
    /// `{dir}` is replaced with the side's config directory.
    args: Vec<String>,
    out: Option<Vec<u8>>,
    status: Option<i32>,
    err: Option<&'static str>,
    /// Set up in the config directory: `file` = an existing search-trusted.json, `dir` = it is a directory,
    /// `dangling` = a dangling symlink, `nodir` = the config directory is missing.
    pre: &'static str,
}

#[derive(Debug, PartialEq, Eq)]
struct Seen {
    status: Option<i32>,
    stdout: String,
    stderr: String,
    calls: String,
    tree: Vec<(String, u32, Vec<u8>)>,
}

fn tree(dir: &Path, rel: &str, out: &mut Vec<(String, u32, Vec<u8>)>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.map(|e| e.unwrap()).collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = format!("{rel}{}", e.file_name().to_string_lossy());
        let meta = std::fs::symlink_metadata(e.path()).unwrap();
        // a temporary file's random suffix differs per side
        let shown = match name.find(".search-trusted.") {
            Some(i) => format!("{}.search-trusted.XXXXXX", &name[..i]),
            None => name.clone(),
        };
        if meta.is_dir() {
            out.push((
                format!("{shown}/"),
                meta.permissions().mode() & 0o7777,
                Vec::new(),
            ));
            tree(&e.path(), &format!("{name}/"), out);
        } else if meta.file_type().is_symlink() {
            out.push((
                shown,
                0,
                std::fs::read_link(e.path())
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
                    .into_bytes(),
            ));
        } else {
            out.push((
                shown,
                meta.permissions().mode() & 0o7777,
                std::fs::read(e.path()).unwrap(),
            ));
        }
    }
}

fn run_side(case: &Case, root: &Path, side: &str, stub: &Path, fix: &Path) -> Seen {
    let base = root.join(side);
    let dir = base.join("config");
    std::fs::create_dir_all(&base).unwrap();
    if case.pre != "nodir" {
        std::fs::create_dir_all(&dir).unwrap();
    }
    match case.pre {
        "file" => std::fs::write(dir.join("search-trusted.json"), b"{\"old\":1}\n").unwrap(),
        "dir" => std::fs::create_dir(dir.join("search-trusted.json")).unwrap(),
        "dangling" => {
            std::os::unix::fs::symlink("missing.json", dir.join("search-trusted.json")).unwrap()
        }
        _ => {}
    }
    let log = base.join("calls.log");
    let d = dir.to_string_lossy().into_owned();
    let args: Vec<String> = case.args.iter().map(|a| a.replace("{dir}", &d)).collect();
    let mut cmd = if side == "bash" {
        let mut c = Command::new("bash");
        c.arg(ORACLE);
        c
    } else {
        Command::new(BIN)
    };
    let path = format!(
        "{}:{}",
        stub.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    cmd.args(&args)
        .env_clear()
        .env("PATH", path)
        .env("LC_ALL", "C")
        .env("STUB_FIX", fix)
        .env("STUB_LOG", &log);
    let out = cmd.output().unwrap();
    let norm = |s: &[u8]| String::from_utf8_lossy(s).replace(&d, "{dir}");
    let mut t = Vec::new();
    tree(&dir, "", &mut t);
    Seen {
        status: out.status.code(),
        stdout: norm(&out.stdout),
        stderr: norm(&out.stderr),
        calls: std::fs::read_to_string(&log).unwrap_or_default(),
        tree: t,
    }
}

fn own(stderr: &str) -> String {
    // other programs' lines (mktemp, mv, chmod, bash) are a named difference
    stderr
        .lines()
        .filter(|l| {
            l.starts_with("seed-search-trusted.sh: ")
                || l.starts_with("usage: ")
                || l.starts_with("stub: ")
        })
        .filter(|l| !l.contains(": docker: "))
        .map(|l| format!("{l}\n"))
        .collect()
}

fn check(case: &Case) {
    let root = tempfile::tempdir().unwrap();
    let stub = root.path().join("bin");
    let fix = root.path().join("fix");
    std::fs::create_dir_all(&stub).unwrap();
    std::fs::create_dir_all(&fix).unwrap();
    std::fs::write(stub.join("docker"), DOCKER_STUB).unwrap();
    std::fs::set_permissions(stub.join("docker"), std::fs::Permissions::from_mode(0o755)).unwrap();
    if let Some(o) = &case.out {
        std::fs::write(fix.join("out"), o).unwrap();
    }
    if let Some(s) = case.status {
        std::fs::write(fix.join("status"), s.to_string()).unwrap();
    }
    if let Some(e) = case.err {
        std::fs::write(fix.join("err"), e).unwrap();
    }
    let bash = run_side(case, root.path(), "bash", &stub, &fix);
    let rust = run_side(case, root.path(), "rust", &stub, &fix);
    assert_eq!(
        rust.status, bash.status,
        "status, {case:?}\nbash: {}\nrust: {}",
        bash.stderr, rust.stderr
    );
    assert_eq!(rust.stdout, bash.stdout, "stdout, {case:?}");
    assert_eq!(own(&rust.stderr), own(&bash.stderr), "stderr, {case:?}");
    assert_eq!(rust.calls, bash.calls, "docker call, {case:?}");
    assert_eq!(rust.tree, bash.tree, "config directory, {case:?}");
}

const GOOD: &[u8] = b"{\n \"quantisers\": [\n  \"qa-quant\"\n ],\n \"labs\": [\n  \"qa-lab-a\",\n  \"qa-lab-b\"\n ]\n}\n";

fn case(args: &[&str]) -> Case {
    Case {
        args: args.iter().map(|s| s.to_string()).collect(),
        out: Some(GOOD.to_vec()),
        ..Case::default()
    }
}

#[test]
fn options_and_refusals() {
    if !have_tools() {
        return;
    }
    let mut cases = vec![
        case(&[]),
        case(&["img:qa"]),
        case(&["img:qa", "{dir}", "--force", "x"]),
        case(&["img:qa", "{dir}", "-f"]),
        case(&["img:qa", "{dir}", ""]),
        case(&["", "{dir}"]),
        case(&["-img", "{dir}"]),
        case(&["img qa", "{dir}"]),
        case(&["registry.local:5000/team/mm@sha256:00ff", "{dir}"]),
        case(&["img:qa", "{dir}/missing"]),
        case(&["img:qa", ""]),
        case(&["img:qa", "{dir}"]),
        case(&["img:qa", "{dir}/"]),
        case(&["img:qa", "{dir}", "--force"]),
    ];
    let mut with = |pre: &'static str, args: &[&str]| cases.push(Case { pre, ..case(args) });
    with("file", &["img:qa", "{dir}"]);
    with("file", &["img:qa", "{dir}", "--force"]);
    with("dangling", &["img:qa", "{dir}"]);
    with("dir", &["img:qa", "{dir}"]);
    with("dir", &["img:qa", "{dir}", "--force"]);
    with("nodir", &["img:qa", "{dir}"]);
    for c in &cases {
        check(c);
    }
}

#[test]
fn image_output() {
    if !have_tools() {
        return;
    }
    let outs: &[&[u8]] = &[
        GOOD,
        b"{\"labs\":[\"a\"],\"quantisers\":[\"b\"]}",
        b"{\"labs\":[\"a\"],\"quantisers\":[\"b\"]}\n{\"labs\":[\"a\"],\"quantisers\":[\"b\"]}",
        b"",
        b"   \n",
        b"[]",
        b"{\"labs\":[],\"quantisers\":[\"b\"]}",
        b"{\"labs\":[\"\"],\"quantisers\":[\"b\"]}",
        b"{\"labs\":[\"a\",1],\"quantisers\":[\"b\"]}",
        b"{\"labs\":[\"a\"],\"quantisers\":[\"b\"],\"x\":[\"c\"]}",
        b"{\"labs\":[\"a\"]}",
        b"{\"labs\":[\"a\"],\"quantisers\":\"b\"}",
        b"{\"labs\":[\"a\"],\"quantisers\":[\"b\"],\"labs\":[\"c\"]}",
        b"{\"labs\":[\"a\"],\"quantisers\":[\"b\"],\"labs\":[]}",
        b"{\"labs\":[\"a\"],\"quantisers\":[null]}",
        b"{\"labs\":[\"\\u00e9\"],\"quantisers\":[\"\\n\"]}",
        b"{\"labs\":[\"a\"],\"quantisers\":[\"b\"]",
        b"{'labs':['a'],'quantisers':['b']}",
        b"Traceback (most recent call last):\n",
    ];
    for o in outs {
        check(&Case {
            out: Some(o.to_vec()),
            ..case(&["img:qa", "{dir}"])
        });
    }
    for status in [1, 2, 125, 127] {
        check(&Case {
            status: Some(status),
            err: Some("stub: no such image\n"),
            ..case(&["img:qa", "{dir}"])
        });
    }
    check(&Case {
        status: Some(1),
        out: None,
        ..case(&["img:qa", "{dir}", "--force"])
    });
}

#[test]
fn shape_rules() {
    assert!(lists_ok(GOOD));
    assert!(lists_ok(b" {\"quantisers\":[\"b\"],\"labs\":[\"a\"]} \n"));
    assert!(!lists_ok(b""));
    assert!(!lists_ok(b"{} {}"));
    assert!(!lists_ok(
        b"{\"labs\":[\"a\"],\"quantisers\":[\"b\"],\"labs\":[]}"
    ));
    assert!(lists_ok(
        b"{\"labs\":[],\"quantisers\":[\"b\"],\"labs\":[\"a\"]}"
    ));
    assert!(!lists_ok(b"{\"labs\":[\"a\"],\"quantisers\":[\"\"]}"));
    assert!(!lists_ok(
        b"{\"labs\":[\"a\"],\"quantisers\":[\"b\"],\"0\":[\"c\"]}"
    ));
    assert!(!lists_ok(b"{\"labs\":[\"\xff\"],\"quantisers\":[\"b\"]}"));
    assert!(is_image_ref(b"a"));
    assert!(is_image_ref(b"registry.local:5000/team/mm@sha256:00ff"));
    assert!(!is_image_ref(b""));
    assert!(!is_image_ref(b"_a"));
    assert!(!is_image_ref(b"a b"));
    assert!(!is_image_ref(b"a\n"));
    let args = docker_args(b"img:qa");
    assert_eq!(args.len(), 19);
    assert_eq!(args[15], b"img:qa");
    assert_eq!(args[18], CODE.as_bytes());
}

#[test]
fn code_is_the_scripts() {
    let script = std::fs::read_to_string(ORACLE).unwrap();
    assert!(
        script.contains(&format!("code='{CODE}'")),
        "CODE differs from the script's code='...' block"
    );
}
