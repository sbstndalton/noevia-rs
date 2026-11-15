//! The binary end to end on small hand trees (no bash needed).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::path::Path;
use std::process::{Command, Stdio};

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_release-kit"))
}

fn fixtures() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}

fn write(p: &Path, t: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, t).unwrap();
}

#[test]
fn check_switch_rows_on_a_hand_tree() {
    let d = tempfile::tempdir().unwrap();
    let t = d.path().join("tree");
    write(&t.join("rs/bins/noevia-server/src/code_routes.rs"), "pub const SWITCH: &str = \"NOEVIA_CODE_EXECUTOR\";\n#[cfg(test)]\nmod tests {\n    const X: &str = \"NOEVIA_RUST_HIDDEN\";\n}\n");
    write(&t.join("core/server/rust-code-executor.cjs"), "const k = process.env.NOEVIA_CODE_EXECUTOR;\n// 'NOEVIA_RUST_HIDDEN'\n");
    write(&d.path().join("ws.txt"), "# t\nNOEVIA_CODE_EXECUTOR ^rust$ both\nNOEVIA_RUST_HIDDEN ^1$ front\n");
    write(&d.path().join("sc.txt"), "NOEVIA_CODE_EXECUTOR rs/bins/noevia-server/src/code_routes.rs pub const SWITCH: &str = \"NOEVIA_CODE_EXECUTOR\";\nNOEVIA_CODE_EXECUTOR core/server/rust-code-executor.cjs NOEVIA_CODE_EXECUTOR\n");
    let o = bin()
        .args(["check-switch-rows", t.to_str().unwrap()])
        .env("KIT_WEB_SWITCHES", d.path().join("ws.txt"))
        .env("KIT_SWITCH_CODE", d.path().join("sc.txt"))
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&o.stdout);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(out.contains("row ok NOEVIA_CODE_EXECUTOR side=both\n"), "{out}");
    assert!(out.contains("ROW_WRONG NOEVIA_RUST_HIDDEN declared=front code_reads=none (a key nothing reads"), "{out}");
    assert!(out.contains("code rows ok NOEVIA_CODE_EXECUTOR\n"), "{out}");
    assert!(out.ends_with(&format!("rows=refused web_switch_rows=2 switch_code_rows=2 tree={}\n", t.display())), "{out}");

    let o = bin().args(["check-switch-rows", "/nonexistent"]).env_remove("KIT_WEB_SWITCHES").env_remove("KIT_SWITCH_CODE").output().unwrap();
    assert_eq!(o.status.code(), Some(64));
    assert_eq!(String::from_utf8_lossy(&o.stdout), "rows_error=tables_missing\n");
    let o = bin().args(["check-switch-rows", "/nonexistent", "--kit", fixtures().to_str().unwrap()]).output().unwrap();
    assert_eq!(o.status.code(), Some(64));
    assert_eq!(String::from_utf8_lossy(&o.stdout), "rows_error=tree_unreadable:/nonexistent\n");
    let o = bin().arg("check-switch-rows").output().unwrap();
    assert_eq!(o.status.code(), Some(127));
}

#[test]
fn switch_plan_flip_and_rollback() {
    let d = tempfile::tempdir().unwrap();
    let p = |n: &str| d.path().join(n).display().to_string();
    write(&d.path().join(".env"), "COWORK_VERSION=abc\n");
    write(&d.path().join("ovr.yml"), "services:\n  web:\n    environment:\n      NOEVIA_RUST_STATS: ${NOEVIA_RUST_STATS:-}\n");
    write(&d.path().join("base.yml"), "services:\n  web:\n    image: x\n");
    let table = fixtures().join("web-switches.txt").display().to_string();
    let o = bin()
        .args(["switch-plan", "NOEVIA_RUST_MCP_CALLS", "1", "-", "--table", &table, "--env", &p(".env"), "--override", &p("ovr.yml"), "--base", &p("base.yml"), "--container", "-", "--write-env", &p("new.env"), "--write-override", &p("new.yml")])
        .env_remove("ROLLBACK")
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&o.stdout);
    assert_eq!(o.status.code(), Some(0), "{out}");
    assert!(out.starts_with("switch_plan=ok NOEVIA_RUST_MCP_CALLS=[1] from [-] override_lines=1 digest="), "{out}");
    assert_eq!(std::fs::read_to_string(p("new.env")).unwrap(), "COWORK_VERSION=abc\nNOEVIA_RUST_MCP_CALLS=1\n");
    assert!(std::fs::read_to_string(p("new.yml")).unwrap().ends_with("${NOEVIA_RUST_STATS:-}\n      NOEVIA_RUST_MCP_CALLS: ${NOEVIA_RUST_MCP_CALLS:-}\n"));
    // the rollback of exactly that edit gives the original bytes back
    let o = bin()
        .args(["switch-plan", "NOEVIA_RUST_MCP_CALLS", "-", "1", "--table", &table, "--env", &p("new.env"), "--override", &p("new.yml"), "--base", &p("base.yml"), "--container", "1", "--write-env", &p("back.env"), "--write-override", &p("back.yml")])
        .env("ROLLBACK", "1")
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", String::from_utf8_lossy(&o.stdout));
    assert_eq!(std::fs::read(p("back.env")).unwrap(), std::fs::read(p(".env")).unwrap());
    assert_eq!(std::fs::read(p("back.yml")).unwrap(), std::fs::read(p("ovr.yml")).unwrap());
    // a forward removal is refused with the script's text and status
    let o = bin()
        .args(["switch-plan", "NOEVIA_RUST_MCP_CALLS", "-", "1", "--table", &table, "--env", &p("new.env"), "--override", &p("new.yml"), "--base", &p("base.yml")])
        .env_remove("ROLLBACK")
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(64));
    assert_eq!(String::from_utf8_lossy(&o.stdout), "switch_error=removal_needs_rollback\n");
}

#[test]
fn stamp_writes_once_and_appends() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("GO.txt");
    let run = |args: &[&str], body: &str| {
        let mut c = bin().arg("stamp").args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        {
            use std::io::Write;
            let mut i = c.stdin.take().unwrap();
            let _ = i.write_all(body.as_bytes());
        }
        c.wait_with_output().unwrap()
    };
    let fs = f.to_str().unwrap();
    let o = run(&[fs, "GO"], "go now\n\n");
    assert_eq!(o.status.code(), Some(0));
    let o = run(&[fs, "GO"], "again");
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&o.stdout), "stamp_error=exists (use --append)\n");
    let o = run(&[fs, "AMEND1", "--append"], "more");
    assert_eq!(o.status.code(), Some(0));
    let text = std::fs::read_to_string(&f).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].starts_with("GO written 20") && lines[0].contains("Z on "), "{text}");
    assert_eq!(lines[1], "go now");
    assert!(lines[2].starts_with("---- AMEND1 appended 20") && lines[2].ends_with(" ----"), "{text}");
    assert_eq!(lines[3], "more");
    assert_eq!(lines.len(), 4);
    let o = run(&[fs, "nope"], "");
    assert_eq!(o.status.code(), Some(64));
    let o = bin().args(["stamp", "--check", fs]).output().unwrap();
    assert_eq!(o.status.code(), Some(0), "{}", String::from_utf8_lossy(&o.stdout));
}

#[test]
fn conf_prints_names_only() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("kit.conf");
    write(&f, "APPDATA=/secret/path\nWEB=w\n");
    let o = bin().args(["conf", f.to_str().unwrap()]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&o.stdout), "conf=ok keys=APPDATA,WEB\n");
    write(&f, "NOPE=1\n");
    let o = bin().args(["conf", f.to_str().unwrap()]).output().unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&o.stdout), "kit_error=conf_key_unknown:NOPE\n");
}
