//! check-mains-assemble.sh's Services pin rewrite against the script's own loop: the verbatim lines from
//! `lagging=""` to its `done` (fixtures/check-mains-assemble.sh) run under bash on one copy of a generated
//! Services tree, `rewrite_tree` on another; the trees must be byte-equal afterwards and the lagging services the
//! same. Skips with a note without bash.
#![cfg(unix)]

use release_checks::mains::{rewrite_tree, SERVICES};
use std::fs;
use std::path::Path;
use std::process::Command;

fn excerpt() -> Option<String> {
    let text = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/check-mains-assemble.sh"),
    )
    .ok()?;
    let start = text.find("lagging=\"\"\n")?;
    let rest = text.get(start..)?;
    let end = rest.find("\ndone\n")?;
    rest.get(..end + 6).map(str::to_owned)
}

fn has_bash() -> bool {
    Command::new("bash")
        .arg("-c")
        .arg("true")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn rep(c: char, n: usize) -> String {
    std::iter::repeat_n(c, n).collect()
}

fn write_tree(root: &Path, bodies: &[Option<String>]) {
    let _ = fs::remove_dir_all(root);
    for (svc, body) in SERVICES.iter().zip(bodies) {
        fs::create_dir_all(root.join(svc)).ok();
        if let Some(b) = body {
            fs::write(root.join(svc).join("Dockerfile"), b).ok();
        }
    }
}

fn read_tree(root: &Path) -> Vec<Option<Vec<u8>>> {
    SERVICES
        .iter()
        .map(|s| fs::read(root.join(s).join("Dockerfile")).ok())
        .collect()
}

#[test]
fn excerpt_is_the_loop() {
    let e = excerpt().unwrap_or_default();
    assert!(
        e.contains("for svc in model-manager ocr diary docling laya; do"),
        "loop excerpt not found"
    );
    assert!(e.contains("sed -i.bak"));
}

#[test]
fn differential_against_the_scripts_loop() {
    if !has_bash() {
        eprintln!("note: bash not installed, mains differential skipped");
        return;
    }
    let (Some(e), Ok(d)) = (excerpt(), tempfile::tempdir()) else {
        return;
    };
    let (rs, sum) = (rep('b', 40), rep('2', 64));
    let a = rep('a', 40);
    let variants: Vec<Option<String>> = vec![
        None,
        Some(format!("FROM rust\nARG NOEVIA_RS_REF={a}\nARG NOEVIA_RS_SHA256=old\nRUN cargo build\n")),
        Some(format!("FROM rust\nARG NOEVIA_RS_REF={rs}\nARG NOEVIA_RS_SHA256=old\n")),
        Some("FROM rust\nRUN true\n".to_owned()),
        Some(format!("ARG NOEVIA_RS_REF={a}\nARG NOEVIA_RS_REF={rs}\nARG NOEVIA_RS_SHA256=x\nARG NOEVIA_RS_SHA256=y")),
        Some(format!("ARG NOEVIA_RS_REF=\nARG NOEVIA_RS_REF={a}\n")),
        Some(format!("  ARG NOEVIA_RS_REF={a}\nARG NOEVIA_RS_REF={a}\r\nARG NOEVIA_RS_SHA256=z\r\n")),
        Some(format!("ARG NOEVIA_RS_REF={a} # trailing\nX ARG NOEVIA_RS_SHA256=keep\n")),
    ];
    let mut n = 0;
    // Each service takes a variant by a rotating index, so every variant meets every position.
    for shift in 0..variants.len() {
        let bodies: Vec<Option<String>> = (0..SERVICES.len())
            .map(|i| {
                variants
                    .get((i + shift) % variants.len())
                    .cloned()
                    .flatten()
            })
            .collect();
        let (sh_dir, rs_dir) = (d.path().join("sh"), d.path().join("rs"));
        write_tree(&sh_dir, &bodies);
        write_tree(&rs_dir, &bodies);
        let script = format!(
            "set -euo pipefail\nsdir=\"$1\"; rs=\"$2\"; rs_sum=\"$3\"; patched=no\n{e}\nprintf '%s' \"$lagging\"\n"
        );
        let Ok(out) = Command::new("bash")
            .arg("-c")
            .arg(&script)
            .arg("excerpt")
            .arg(&sh_dir)
            .arg(&rs)
            .arg(&sum)
            .env("LC_ALL", "C")
            .output()
        else {
            return;
        };
        assert!(
            out.status.success(),
            "excerpt failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rewritten = rewrite_tree(&rs_dir, &rs, &sum);
        assert!(rewritten.is_ok(), "rewrite_tree failed: {rewritten:?}");
        let lagging = rewritten.unwrap_or_default();
        let theirs = String::from_utf8_lossy(&out.stdout).into_owned();
        let mut ours = String::new();
        for s in &lagging {
            ours.push(' ');
            ours.push_str(s);
        }
        assert_eq!(ours, theirs, "shift {shift}");
        assert_eq!(read_tree(&rs_dir), read_tree(&sh_dir), "shift {shift}");
        n += 1;
    }
    eprintln!("mains differential: {n} trees equal");
}
