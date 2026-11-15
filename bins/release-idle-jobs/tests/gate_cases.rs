//! The release-idle-jobs binary against every case of noevia deploy/tools/test-release-idle-jobs.sh
//! that is about the gate itself (the docker wrapper's cases are the wrapper's), plus the option,
//! order and probe rules of release-idle-jobs.cjs, and the named differences (lib.rs). Synthetic
//! state roots only (QA ids, project `qa-synthetic-project`).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use server_projects::task_store::{NewJob, Options, Store};
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

const USER: &str = "11111111-2222-4333-8444-555555555555";
const OTHER: &str = "22222222-2222-4333-8444-555555555555";

struct Run {
    status: i32,
    stdout: String,
    stderr: String,
}

fn run_with(args: &[&str], ui_data_dir: Option<&str>, tmp: &Path) -> Run {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_release-idle-jobs"));
    cmd.args(args).env("TMPDIR", tmp).env_remove("UI_DATA_DIR");
    if let Some(dir) = ui_data_dir {
        cmd.env("UI_DATA_DIR", dir);
    }
    let out = cmd.output().unwrap();
    Run {
        status: out.status.code().unwrap(),
        stdout: String::from_utf8(out.stdout).unwrap(),
        stderr: String::from_utf8(out.stderr).unwrap(),
    }
}

struct Work {
    dir: tempfile::TempDir,
    tmp: tempfile::TempDir,
}

impl Work {
    fn new() -> Self {
        Work {
            dir: tempfile::tempdir().unwrap(),
            tmp: tempfile::tempdir().unwrap(),
        }
    }

    /// The script's `mkroot`: `<name>/users/<user>`.
    fn root(&self, name: &str) -> PathBuf {
        let r = self.dir.path().join(name);
        fs::create_dir_all(r.join("users").join(USER)).unwrap();
        r
    }

    fn gate(&self, root: &Path, extra: &[&str]) -> Run {
        let root = root.to_str().unwrap();
        let mut args = vec!["--state-root", root];
        args.extend_from_slice(extra);
        let r = run_with(&args, None, self.tmp.path());
        // Whatever the answer, the probe left nothing behind.
        assert_eq!(fs::read_dir(self.tmp.path()).unwrap().count(), 0);
        r
    }
}

/// One line, the status, nothing on stderr.
fn expect(r: &Run, status: i32, line: &str) {
    assert_eq!(
        (r.status, r.stdout.as_str()),
        (status, format!("{line}\n").as_str()),
        "stderr: {}",
        r.stderr
    );
    assert_eq!(r.stderr, "");
}

/// The script's `addjob`: one new (queued) job of `kind` in an account directory.
fn add_job(account: &Path, kind: &str) -> String {
    Store::new(
        account,
        Options {
            kinds: Some(vec![kind.to_string()]),
            ..Options::default()
        },
    )
    .create(NewJob {
        kind,
        project_id: Some("qa-synthetic-project"),
        parent_id: None,
        capabilities: &[],
    })
    .unwrap()
}

fn finish(account: &Path, id: &str, end: &str) {
    let s = Store::new(account, Options::default());
    s.append(id, "job.started", js_json_undefined()).unwrap();
    s.append(id, end, js_json_undefined()).unwrap();
}

fn js_json_undefined() -> js_json::JValue {
    js_json::JValue::Undefined
}

/// Mode 000 makes a directory unreadable, unless this user is root.
fn unreadable(path: &Path) -> bool {
    fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read_dir(path).is_ok() {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        eprintln!("skip unreadable case: running as root");
        return false;
    }
    true
}

#[test]
fn no_jobs_directory_anywhere_is_idle() {
    let w = Work::new();
    expect(
        &w.gate(&w.root("empty"), &[]),
        0,
        "jobs_gate=idle accounts=1",
    );
}

#[test]
fn an_active_queued_coding_job_is_busy() {
    let w = Work::new();
    let root = w.root("active");
    add_job(&root.join("users").join(USER), "code");
    expect(&w.gate(&root, &[]), 2, "jobs_gate=busy active=1");
}

#[test]
fn an_unreadable_account_jobs_directory_is_busy_not_empty() {
    let w = Work::new();
    let root = w.root("unreadable");
    let jobs = root.join("users").join(USER).join("jobs");
    fs::create_dir_all(&jobs).unwrap();
    if !unreadable(&jobs) {
        return;
    }
    let r = w.gate(&root, &[]);
    fs::set_permissions(&jobs, fs::Permissions::from_mode(0o700)).unwrap();
    expect(&r, 2, "jobs_gate=busy reason=job-state-unknown");
}

#[test]
fn an_unreadable_users_directory_is_busy() {
    let w = Work::new();
    let root = w.root("users-unreadable");
    let users = root.join("users");
    if !unreadable(&users) {
        return;
    }
    let r = w.gate(&root, &[]);
    fs::set_permissions(&users, fs::Permissions::from_mode(0o700)).unwrap();
    expect(&r, 2, "jobs_gate=busy reason=users-unreadable");
}

#[test]
fn a_symlinked_jobs_directory_is_busy() {
    let w = Work::new();
    let root = w.root("symlinked");
    let elsewhere = w.dir.path().join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    symlink(&elsewhere, root.join("users").join(USER).join("jobs")).unwrap();
    expect(
        &w.gate(&root, &[]),
        2,
        "jobs_gate=busy reason=job-state-unknown",
    );
}

#[test]
fn an_account_entry_that_is_a_symlink_or_a_file_is_busy() {
    let w = Work::new();
    let root = w.root("linked-account");
    let elsewhere = w.dir.path().join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    symlink(&elsewhere, root.join("users").join(OTHER)).unwrap();
    expect(
        &w.gate(&root, &[]),
        2,
        "jobs_gate=busy reason=account-not-a-directory",
    );
    let root = w.root("file-account");
    fs::write(root.join("users").join(OTHER), b"").unwrap();
    expect(
        &w.gate(&root, &[]),
        2,
        "jobs_gate=busy reason=account-not-a-directory",
    );
}

#[test]
fn an_empty_job_journal_is_busy() {
    let w = Work::new();
    let root = w.root("corrupt");
    let jobs = root.join("users").join(USER).join("jobs");
    fs::create_dir_all(&jobs).unwrap();
    fs::write(jobs.join("33333333-2222-4333-8444-555555555555.jsonl"), b"").unwrap();
    expect(
        &w.gate(&root, &[]),
        2,
        "jobs_gate=busy reason=job-state-unknown",
    );
}

#[test]
fn more_accounts_than_the_cap_is_busy() {
    let w = Work::new();
    let root = w.root("many");
    fs::create_dir_all(root.join("users").join(OTHER)).unwrap();
    expect(
        &w.gate(&root, &["--cap", "1"]),
        2,
        "jobs_gate=busy reason=too-many-accounts",
    );
    expect(
        &w.gate(&root, &["--cap", "2"]),
        0,
        "jobs_gate=idle accounts=2",
    );
}

#[test]
fn a_missing_state_root_is_busy() {
    let w = Work::new();
    expect(
        &w.gate(&w.dir.path().join("no-such-root"), &[]),
        2,
        "jobs_gate=busy reason=state-root-unreadable",
    );
}

#[test]
fn a_state_root_or_users_that_is_not_a_directory_is_busy() {
    let w = Work::new();
    let file = w.dir.path().join("a-file");
    fs::write(&file, b"").unwrap();
    expect(
        &w.gate(&file, &[]),
        2,
        "jobs_gate=busy reason=state-root-not-a-directory",
    );
    let real = w.root("real");
    let link = w.dir.path().join("link");
    symlink(&real, &link).unwrap();
    expect(
        &w.gate(&link, &[]),
        2,
        "jobs_gate=busy reason=state-root-not-a-directory",
    );
    let plain = w.dir.path().join("plain");
    fs::create_dir_all(&plain).unwrap();
    fs::write(plain.join("users"), b"").unwrap();
    expect(
        &w.gate(&plain, &[]),
        2,
        "jobs_gate=busy reason=users-not-a-directory",
    );
    // No users/ at all: the state root alone, zero accounts.
    let alone = w.dir.path().join("alone");
    fs::create_dir_all(&alone).unwrap();
    expect(&w.gate(&alone, &[]), 0, "jobs_gate=idle accounts=0");
}

#[test]
fn only_unfinished_coding_jobs_count_summed_over_every_account() {
    let w = Work::new();
    let root = w.root("sum");
    let user = root.join("users").join(USER);
    let other = root.join("users").join(OTHER);
    fs::create_dir_all(&other).unwrap();
    for end in [
        "job.completed",
        "job.failed",
        "job.cancelled",
        "job.interrupted",
    ] {
        let id = add_job(&user, "code");
        finish(&user, &id, end);
    }
    add_job(&user, "browser");
    add_job(&other, "research");
    expect(&w.gate(&root, &[]), 0, "jobs_gate=idle accounts=2");
    add_job(&root, "code"); // legacy single-user data in the state root itself
    let waiting = add_job(&other, "code");
    Store::new(&other, Options::default())
        .append(&waiting, "job.started", js_json_undefined())
        .unwrap();
    add_job(&user, "code");
    expect(&w.gate(&root, &[]), 2, "jobs_gate=busy active=3");
}

#[test]
fn a_users_fault_is_reported_before_any_job_is_read() {
    let w = Work::new();
    let root = w.root("order");
    let jobs = root.join("jobs");
    fs::create_dir_all(&jobs).unwrap();
    fs::write(jobs.join("33333333-2222-4333-8444-555555555555.jsonl"), b"").unwrap();
    symlink(w.dir.path(), root.join("users").join(OTHER)).unwrap();
    expect(
        &w.gate(&root, &[]),
        2,
        "jobs_gate=busy reason=account-not-a-directory",
    );
}

#[test]
fn the_state_root_comes_from_the_option_or_ui_data_dir() {
    let w = Work::new();
    let root = w.root("env");
    let r = run_with(&[], None, w.tmp.path());
    expect(&r, 3, "jobs_gate=error reason=no-state-root");
    let r = run_with(&[], Some(""), w.tmp.path());
    expect(&r, 3, "jobs_gate=error reason=no-state-root");
    let r = run_with(
        &["--state-root", ""],
        Some(root.to_str().unwrap()),
        w.tmp.path(),
    );
    expect(&r, 3, "jobs_gate=error reason=no-state-root");
    let r = run_with(&[], Some(root.to_str().unwrap()), w.tmp.path());
    expect(&r, 0, "jobs_gate=idle accounts=1");
    // A name with no value after it is not given: the environment's root is used.
    let r = run_with(
        &["--state-root"],
        Some(root.to_str().unwrap()),
        w.tmp.path(),
    );
    expect(&r, 0, "jobs_gate=idle accounts=1");
    // `-` (node's stdin script marker) is dropped wherever it stands; the first occurrence wins;
    // unknown arguments and --jobs-module are ignored.
    let missing = w.dir.path().join("missing");
    let args = [
        "-",
        "--jobs-module",
        "/app/server/jobs.cjs",
        "--state-root",
        "-",
        root.to_str().unwrap(),
        "--state-root",
        missing.to_str().unwrap(),
        "--verbose",
    ];
    expect(
        &run_with(&args, None, w.tmp.path()),
        0,
        "jobs_gate=idle accounts=1",
    );
}

#[test]
fn the_cap_is_a_whole_number_of_at_least_one() {
    let w = Work::new();
    let root = w.root("cap");
    for bad in [
        "0", "-1", "1.5", "abc", "", "Infinity", "NaN", "1e400", "0x", "-0",
    ] {
        expect(
            &w.gate(&root, &["--cap", bad]),
            3,
            "jobs_gate=error reason=bad-cap",
        );
    }
    for good in [" 2 ", "0x2", "1e1", "1.0", "+3", "0b1", "\u{a0}1\u{feff}"] {
        expect(
            &w.gate(&root, &["--cap", good]),
            0,
            "jobs_gate=idle accounts=1",
        );
    }
    // The state root is checked first.
    expect(
        &run_with(&["--cap", "0"], None, w.tmp.path()),
        3,
        "jobs_gate=error reason=no-state-root",
    );
}

#[test]
fn a_probe_that_cannot_run_prints_no_line() {
    let w = Work::new();
    let root = w.root("probe");
    let r = run_with(
        &["--state-root", root.to_str().unwrap()],
        None,
        &w.dir.path().join("no-such-tmp"),
    );
    assert_eq!(r.status, 1);
    assert_eq!(r.stdout, "");
    assert!(r.stderr.contains("strictness probe"), "{}", r.stderr);
}

#[test]
fn state_root_paths_are_joined_as_node_joins_them() {
    let w = Work::new();
    let root = w.root("joined");
    add_job(&root.join("users").join(USER), "code");
    // `<root>/x/..` names the root through a directory that exists; trailing and doubled slashes.
    fs::create_dir_all(root.join("x")).unwrap();
    for spelled in [
        format!("{}/x/..", root.display()),
        format!("{}/", root.display()),
        format!("{}//", root.display()),
    ] {
        expect(
            &w.gate(Path::new(&spelled), &[]),
            2,
            "jobs_gate=busy active=1",
        );
    }
}

#[test]
fn difference_2_a_non_utf8_account_name_is_read_under_its_real_name() {
    use std::os::unix::ffi::OsStrExt;
    let w = Work::new();
    let root = w.root("bytes");
    let odd = root
        .join("users")
        .join(std::ffi::OsStr::from_bytes(b"qa-account-\xff"));
    fs::create_dir_all(&odd).unwrap();
    add_job(&odd, "code");
    // The script read "qa-account-\u{fffd}", which does not exist: idle accounts=2.
    expect(&w.gate(&root, &[]), 2, "jobs_gate=busy active=1");
}

#[test]
fn difference_3_a_journal_row_that_is_not_an_object_refuses() {
    let w = Work::new();
    let root = w.root("rows");
    let jobs = root.join("users").join(USER).join("jobs");
    fs::create_dir_all(&jobs).unwrap();
    fs::write(
        jobs.join("33333333-2222-4333-8444-555555555555.jsonl"),
        b"5\n",
    )
    .unwrap();
    expect(
        &w.gate(&root, &[]),
        2,
        "jobs_gate=busy reason=job-state-unknown",
    );
}

#[test]
fn an_unreadable_journal_file_is_busy() {
    let w = Work::new();
    let root = w.root("unreadable-journal");
    let account = root.join("users").join(USER);
    let id = add_job(&account, "code");
    let journal = account.join("jobs").join(format!("{id}.jsonl"));
    fs::set_permissions(&journal, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read(&journal).is_ok() {
        eprintln!("skip unreadable case: running as root");
        return;
    }
    let r = w.gate(&root, &[]);
    fs::set_permissions(&journal, fs::Permissions::from_mode(0o600)).unwrap();
    expect(&r, 2, "jobs_gate=busy reason=job-state-unknown");
}
