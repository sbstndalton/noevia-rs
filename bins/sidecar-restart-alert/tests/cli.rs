//! The binary as a program: noevia's own shell suite (tests/oracle/test-sidecar-restart-alert.sh, verbatim) run
//! against it and against the script, help and usage errors beside the script, and the shell text rules the port
//! re-implements (bash `read`, bash integers, `cut | awk`, `dirname`, `read -a`) checked against bash itself. Needs
//! bash >= 4; without it the tests say so and skip, except with CI or SIDECAR_ALERT_ORACLE_REQUIRED=1 set.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic)]

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

use sidecar_restart_alert::{bash_int, dirname, log_tail, parse_args, read_fields, which, Env, Parsed, USAGE};

const BIN: &str = env!("CARGO_BIN_EXE_sidecar-restart-alert");
const ORACLE_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/oracle");

fn have_bash() -> bool {
    let ok = Command::new("bash").arg("-c").arg("[ ${BASH_VERSINFO[0]} -ge 4 ]").status().is_ok_and(|s| s.success());
    if !ok {
        assert!(
            std::env::var_os("CI").is_none() && std::env::var_os("SIDECAR_ALERT_ORACLE_REQUIRED").is_none(),
            "these tests need bash >= 4 on PATH"
        );
        eprintln!("skip - these tests need bash >= 4 on PATH");
    }
    ok
}

fn bash(script: &str, args: &[&[u8]]) -> Output {
    let mut cmd = Command::new("bash");
    cmd.env("LC_ALL", "C").arg("-c").arg(script).arg("_");
    for a in args {
        cmd.arg(OsString::from_vec(a.to_vec()));
    }
    cmd.output().unwrap()
}

/// Runs the verbatim shell suite with `sidecar-restart-alert.sh` next to it being `target` (the binary or the script).
fn shell_suite(target: Option<&str>) -> String {
    let dir = tempfile::tempdir().unwrap();
    let suite = dir.path().join("test-sidecar-restart-alert.sh");
    std::fs::copy(Path::new(ORACLE_DIR).join("test-sidecar-restart-alert.sh"), &suite).unwrap();
    let script = dir.path().join("sidecar-restart-alert.sh");
    match target {
        Some(bin) => std::fs::write(&script, format!("#!/bin/bash\nexec '{bin}' \"$@\"\n")).unwrap(),
        None => {
            std::fs::copy(Path::new(ORACLE_DIR).join("sidecar-restart-alert.sh"), &script).unwrap();
        }
    }
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = Command::new("bash")
        .env("LC_ALL", "C")
        .env("TMPDIR", dir.path())
        .env_remove("NOEVIA_ONESHOT_SERVICES")
        .env_remove("NOEVIA_REMOTE_SERVICES")
        .env_remove("NOEVIA_REMOTE_ENV_FILE")
        .arg(&suite)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success(), "shell suite failed ({target:?}):\n{text}\n{}", String::from_utf8_lossy(&out.stderr));
    text
}

#[test]
fn noevia_shell_suite_passes_on_the_binary_and_the_script() {
    if !have_bash() {
        return;
    }
    let script = shell_suite(None);
    let binary = shell_suite(Some(BIN));
    assert!(script.contains("24 passed, 0 failed"), "{script}");
    assert_eq!(binary, script, "the suite's lines differ");
}

#[test]
fn help_is_the_script_header() {
    let header: String = std::fs::read_to_string(Path::new(ORACLE_DIR).join("sidecar-restart-alert.sh"))
        .unwrap()
        .lines()
        .skip(1)
        .take(17)
        .map(|l| {
            let l = l.strip_prefix('#').unwrap_or(l);
            let l = l.strip_prefix(' ').unwrap_or(l);
            format!("{l}\n")
        })
        .collect();
    assert_eq!(USAGE, header);
    let out = Command::new(BIN).arg("--help").output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), USAGE);
}

#[test]
fn usage_errors_and_help_match_the_script() {
    if !have_bash() {
        return;
    }
    // Every list stops at a usage error or help before docker runs; PATH holds no docker, so a list that got past
    // the options would show as a difference ("docker ps failed").
    let lists: Vec<Vec<&[u8]>> = vec![
        vec![b"--bogus"],
        vec![b"--prefix"],
        vec![b"--state"],
        vec![b"--oneshot"],
        vec![b"--oneshot-max"],
        vec![b"--oneshot-max", b"x"],
        vec![b"--oneshot-max", b""],
        vec![b"--oneshot-max", b"-1"],
        vec![b"--oneshot-max=3"],
        vec![b"--oneshot=web"],
        vec![b"--ack", b"--dry-run", b"-x"],
        vec![b"-h"],
        vec![b"--help", b"--bogus"],
        vec![b"--bogus", b"--help"],
        vec![b"--state", b"/nonexistent/x", b"--help"],
        vec![b"--ack=1"],
        vec![b""],
        vec![b"--prefix", b"a", b"--prefix"],
    ];
    // PATH holds only sed (the script's usage text is `sed -n '2,18p' "$0"`); bash is run by its absolute path,
    // since a child's PATH is also where Command looks the program up.
    let bin = tempfile::tempdir().unwrap();
    let path = sidecar_restart_alert::path_var();
    std::os::unix::fs::symlink(which(&path, "sed").expect("sed on PATH"), bin.path().join("sed")).unwrap();
    let bash_bin = which(&path, "bash").expect("bash on PATH");
    let script = Path::new(ORACLE_DIR).join("sidecar-restart-alert.sh");
    for args in lists {
        let mut b = Command::new(&bash_bin);
        b.env_clear().env("PATH", bin.path()).arg(&script);
        let mut r = Command::new(BIN);
        r.env_clear().env("PATH", bin.path());
        for a in &args {
            b.arg(OsString::from_vec(a.to_vec()));
            r.arg(OsString::from_vec(a.to_vec()));
        }
        let (b, r) = (b.output().unwrap(), r.output().unwrap());
        assert_eq!(b.status.code(), r.status.code(), "{args:?}");
        assert_eq!(b.stdout, r.stdout, "{args:?}");
        assert_eq!(String::from_utf8_lossy(&b.stderr), String::from_utf8_lossy(&r.stderr), "{args:?}");
    }
}

#[test]
fn oneshot_names_split_as_read_a_does() {
    if !have_bash() {
        return;
    }
    let values: [&[u8]; 9] = [b"", b"code-verify", b"a,b", b",a,,b,", b"a,,", b",", b"a b,c", b"x\ny,z", b"\\a,b\\"];
    for v in values {
        let out = bash(r#"IFS=',' read -r -a o <<< "$1"; for x in "${o[@]}"; do printf '%s\0' "$x"; done"#, &[v]);
        let mut want: Vec<Vec<u8>> = out.stdout.split(|b| *b == 0).map(<[u8]>::to_vec).collect();
        want.pop(); // the split after the last NUL
        let env = Env::from_pairs([("NOEVIA_ONESHOT_SERVICES", v.to_vec())]);
        let Parsed::Run(o) = parse_args(&[], &env) else { panic!("no options") };
        assert_eq!(o.oneshot, want, "{:?}", String::from_utf8_lossy(v));
    }
    let Parsed::Run(o) = parse_args(&[], &Env::default()) else { panic!("no options") };
    assert_eq!(o.oneshot, vec![b"code-verify".to_vec()]);
}

#[test]
fn tab_fields_follow_bash_read() {
    if !have_bash() {
        return;
    }
    let lines: [&[u8]; 14] = [
        b"a\tb\tc\td\te\tf\tg",
        b"a\tb\tc\td\te\tf\tg\th\ti",
        b"\ta\tb",
        b"a\t\tb\t\t\tc",
        b"a\tb\tc\td\te\tf\tg\t\t",
        b"a\tb\tc\td\te\tf\tg\t\th\t",
        b"",
        b"\t\t",
        b"a b\tc  d\t e ",
        b"a\tb\tc\td\te\tf\t",
        b"x\\ty\tz",
        b"only",
        b"a\tb\tc\td\te\tf\tg h\ti\tj",
        b"\tlead\ttab\tthen\tmore\tfields\there\tand\tmore",
    ];
    for l in lines {
        for n in [4usize, 7] {
            let vars: Vec<String> = (0..n).map(|i| format!("v{i}")).collect();
            let script = format!(
                "IFS=$'\\t' read -r {} <<< \"$1\"; for x in {}; do printf '%s\\0' \"$x\"; done",
                vars.join(" "),
                vars.iter().map(|v| format!("\"${v}\"")).collect::<Vec<_>>().join(" ")
            );
            let out = bash(&script, &[l]);
            let mut want: Vec<Vec<u8>> = out.stdout.split(|b| *b == 0).map(<[u8]>::to_vec).collect();
            want.pop();
            let mut got = read_fields(l, n);
            got.resize(n, Vec::new());
            assert_eq!(got, want, "{:?} into {n}", String::from_utf8_lossy(l));
        }
    }
}

#[test]
fn integers_follow_bash_arithmetic() {
    if !have_bash() {
        return;
    }
    let values: [&[u8]; 12] =
        [b"0", b"7", b"10", b"010", b"0777", b"08", b"09", b"00", b"123456789", b"9223372036854775807", b"", b"1x"];
    for v in values {
        let out = bash(r#"[[ "$1" =~ ^[0-9]+$ ]] || exit 9; echo $(( $1 + 0 ))"#, &[v]);
        let want = match out.status.code() {
            Some(0) => Some(String::from_utf8_lossy(&out.stdout).trim().parse::<i64>().unwrap()),
            _ => None,
        };
        assert_eq!(bash_int(v), want, "{:?}", String::from_utf8_lossy(v));
    }
}

#[test]
fn log_tail_is_cut_and_awk() {
    if !have_bash() {
        return;
    }
    let long = "y".repeat(230);
    let inputs: Vec<Vec<u8>> = vec![
        b"".to_vec(),
        b"\n".to_vec(),
        b"one".to_vec(),
        b"one\n".to_vec(),
        b"one\ntwo\nthree\n".to_vec(),
        b"one\n\nthree".to_vec(),
        b"a\n\n".to_vec(),
        format!("{long}\nshort\n{long}").into_bytes(),
        b"tab\there \r\n".to_vec(),
        "\u{e9}".repeat(150).into_bytes(),
    ];
    for i in inputs {
        let out = bash(
            r#"x="$(printf '%s' "$1" | cut -c1-200 | awk 'NR>1{printf " | "} {printf "%s", $0}')"; printf '%s' "$x""#,
            &[&i],
        );
        assert_eq!(log_tail(&i), out.stdout, "{:?}", String::from_utf8_lossy(&i));
    }
}

#[test]
fn dirname_is_dirname() {
    if !have_bash() {
        return;
    }
    let paths: [&[u8]; 12] =
        [b"state.tsv", b"/a/b/c.tsv", b"/a", b"/", b"//", b"a/", b"a//b", b"/a//b//", b"./x", b"../", b"a/b/", b""];
    for p in paths {
        let out = bash(r#"dirname -- "$1""#, &[p]);
        let mut want = out.stdout;
        want.pop();
        assert_eq!(dirname(p), want, "{:?}", String::from_utf8_lossy(p));
    }
}
