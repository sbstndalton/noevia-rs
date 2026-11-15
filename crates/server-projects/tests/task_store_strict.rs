//! crates/server-projects task_store_strict: core jobs.cjs `list({ strict: true })` (#1391) cases,
//! each against a synthetic jobs directory (QA ids only). The whole gate, and a differential
//! against core's own jobs.cjs, are in bins/release-idle-jobs/tests.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use js_json::JValue;
use server_projects::task_store::{NewJob, Options, Store};
use server_projects::task_store_strict::{
    ended, list_strict, strict_ids, StrictFault, DEFAULT_CAP,
};
use std::fs;
use std::path::Path;

const A: &str = "33333333-2222-4333-8444-555555555555";
const B: &str = "44444444-2222-4333-8444-555555555555";
const C: &str = "aaaaaaaa-2222-4333-8444-55555555555b";

fn store(dir: &Path) -> Store {
    Store::new(dir, Options::default())
}

fn new_job(store: &Store, kind: &str) -> String {
    store
        .create(NewJob {
            kind,
            project_id: Some("qa-synthetic-project"),
            parent_id: None,
            capabilities: &[],
        })
        .unwrap()
}

fn unknown(r: Result<Vec<server_projects::task_journals::Job>, StrictFault>) -> String {
    match r {
        Err(StrictFault::Unknown(why)) => why,
        Err(other) => panic!("not JOBS_UNKNOWN: {other:?}"),
        Ok(jobs) => panic!("listed {} jobs", jobs.len()),
    }
}

#[test]
fn an_absent_jobs_directory_is_no_jobs() {
    let dir = tempfile::tempdir().unwrap();
    assert!(list_strict(&store(dir.path()), None, DEFAULT_CAP)
        .unwrap()
        .is_empty());
    // Not even the account directory: still nothing to list, nothing created.
    let gone = dir.path().join("no-such-account");
    assert!(list_strict(&store(&gone), Some("code"), DEFAULT_CAP)
        .unwrap()
        .is_empty());
    assert!(!gone.exists());
}

#[test]
fn jobs_of_the_kind_newest_first_and_their_status() {
    let dir = tempfile::tempdir().unwrap();
    let s = store(dir.path());
    let code = new_job(&s, "code");
    let browser = new_job(&s, "browser");
    let done = new_job(&s, "code");
    s.append(&done, "job.started", JValue::Undefined).unwrap();
    s.append(&done, "job.completed", JValue::Undefined).unwrap();
    let all = list_strict(&s, None, DEFAULT_CAP).unwrap();
    assert_eq!(all.len(), 3);
    let code_jobs = list_strict(&s, Some("code"), DEFAULT_CAP).unwrap();
    let ids: Vec<_> = code_jobs
        .iter()
        .map(|j| j.id.as_str().unwrap().to_string())
        .collect();
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&code) && ids.contains(&done) && !ids.contains(&browser));
    let open: Vec<_> = code_jobs.iter().filter(|j| !ended(j)).collect();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].id.as_str(), Some(code.as_str()));
    assert_eq!(open[0].status.as_str(), Some("queued"));
    let created: Vec<f64> = all.iter().map(|j| j.created_at.as_num().unwrap()).collect();
    assert!(created.windows(2).all(|w| w[0] >= w[1]), "{created:?}");
}

#[test]
fn every_terminal_status_has_ended() {
    let dir = tempfile::tempdir().unwrap();
    let s = store(dir.path());
    for (end, data) in [
        ("job.completed", JValue::Undefined),
        ("job.failed", JValue::Undefined),
        ("job.cancelled", JValue::Undefined),
        ("job.interrupted", JValue::Undefined),
    ] {
        let id = new_job(&s, "code");
        s.append(&id, "job.started", JValue::Undefined).unwrap();
        s.append(&id, end, data).unwrap();
    }
    let waiting = new_job(&s, "code");
    s.append(&waiting, "job.started", JValue::Undefined)
        .unwrap();
    let jobs = list_strict(&s, Some("code"), DEFAULT_CAP).unwrap();
    let statuses: Vec<_> = jobs
        .iter()
        .filter(|j| !ended(j))
        .map(|j| j.status.as_str().unwrap().to_string())
        .collect();
    assert_eq!(statuses, ["running"]);
}

#[test]
fn a_jobs_path_that_is_not_a_plain_directory_is_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), dir.path().join("jobs")).unwrap();
    assert_eq!(
        unknown(list_strict(&store(dir.path()), None, DEFAULT_CAP)),
        "the jobs path is not a plain directory"
    );
    let file_dir = tempfile::tempdir().unwrap();
    fs::write(file_dir.path().join("jobs"), b"").unwrap();
    assert_eq!(
        unknown(list_strict(&store(file_dir.path()), None, DEFAULT_CAP)),
        "the jobs path is not a plain directory"
    );
}

#[test]
fn an_unreadable_jobs_directory_is_unknown() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let jobs = dir.path().join("jobs");
    fs::create_dir(&jobs).unwrap();
    fs::set_permissions(&jobs, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read_dir(&jobs).is_ok() {
        fs::set_permissions(&jobs, fs::Permissions::from_mode(0o700)).unwrap();
        eprintln!("skip: this user reads mode-000 directories (root)");
        return;
    }
    let why = unknown(list_strict(&store(dir.path()), None, DEFAULT_CAP));
    fs::set_permissions(&jobs, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(why, "jobs directory (EACCES)");
}

#[test]
fn journals_that_are_not_regular_files_or_not_ids_are_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let jobs = dir.path().join("jobs");
    fs::create_dir_all(jobs.join(format!("{A}.jsonl"))).unwrap();
    assert_eq!(
        unknown(list_strict(&store(dir.path()), None, DEFAULT_CAP)),
        "a job journal that is not a regular file"
    );

    let dir = tempfile::tempdir().unwrap();
    let jobs = dir.path().join("jobs");
    fs::create_dir_all(&jobs).unwrap();
    let target = dir.path().join("target.jsonl");
    fs::write(&target, b"").unwrap();
    std::os::unix::fs::symlink(&target, jobs.join(format!("{A}.jsonl"))).unwrap();
    assert_eq!(
        unknown(list_strict(&store(dir.path()), None, DEFAULT_CAP)),
        "a job journal that is not a regular file"
    );

    let dir = tempfile::tempdir().unwrap();
    let jobs = dir.path().join("jobs");
    fs::create_dir_all(&jobs).unwrap();
    fs::write(jobs.join("notes.jsonl"), b"{}\n").unwrap();
    assert_eq!(
        unknown(list_strict(&store(dir.path()), None, DEFAULT_CAP)),
        "a job journal whose name is not a job id"
    );
    // Upper-case hex is not a job id either (jobs.cjs's /^[0-9a-f-]{36}$/).
    fs::remove_file(jobs.join("notes.jsonl")).unwrap();
    fs::write(jobs.join(format!("{}.jsonl", C.to_uppercase())), b"").unwrap();
    assert_eq!(
        unknown(list_strict(&store(dir.path()), None, DEFAULT_CAP)),
        "a job journal whose name is not a job id"
    );
}

#[test]
fn other_entries_are_left_alone_but_counted_against_the_cap() {
    let dir = tempfile::tempdir().unwrap();
    let s = store(dir.path());
    new_job(&s, "code");
    let jobs = dir.path().join("jobs");
    fs::write(jobs.join("notes.txt"), b"x").unwrap();
    fs::create_dir(jobs.join("sub")).unwrap();
    assert_eq!(list_strict(&s, None, DEFAULT_CAP).unwrap().len(), 1);
    assert_eq!(list_strict(&s, None, 3).unwrap().len(), 1);
    assert_eq!(unknown(list_strict(&s, None, 2)), "more than 2 entries");
    assert_eq!(strict_ids(&s, 2).unwrap_err().http_status(), 503);
}

#[test]
fn the_directory_is_judged_before_any_journal() {
    // An unreadable journal sorts first, a directory named like a journal after it: the directory
    // fault is the one reported, as jobs.cjs's strictIds runs to the end before list() reads.
    let dir = tempfile::tempdir().unwrap();
    let jobs = dir.path().join("jobs");
    fs::create_dir_all(jobs.join(format!("{B}.jsonl"))).unwrap();
    fs::write(jobs.join(format!("{A}.jsonl")), b"not json\nnot json\n").unwrap();
    assert_eq!(
        unknown(list_strict(&store(dir.path()), None, DEFAULT_CAP)),
        "a job journal that is not a regular file"
    );
}

#[test]
fn journals_without_events_or_unreadable_are_unknown() {
    for (raw, why) in [
        (&b""[..], "a job journal with no readable events"),
        (
            &b"{\"job\":\"torn"[..],
            "a job journal with no readable events",
        ),
        (&b"\n\n"[..], "a job journal with no readable events"),
        (&b"not json\n{\"a\":1}\n"[..], "an unreadable job journal"),
        (&b"null\n"[..], "an unreadable job journal"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let jobs = dir.path().join("jobs");
        fs::create_dir_all(&jobs).unwrap();
        fs::write(jobs.join(format!("{A}.jsonl")), raw).unwrap();
        let fault = list_strict(&store(dir.path()), Some("code"), DEFAULT_CAP).unwrap_err();
        assert!(fault.is_unknown(), "{raw:?}");
        assert_eq!(
            fault.message(),
            format!("Job state unknown: {why}"),
            "{raw:?}"
        );
    }
}

#[test]
fn a_torn_last_line_after_events_still_lists_the_job() {
    let dir = tempfile::tempdir().unwrap();
    let s = store(dir.path());
    let id = new_job(&s, "code");
    let path = dir.path().join("jobs").join(format!("{id}.jsonl"));
    let mut raw = fs::read(&path).unwrap();
    raw.extend_from_slice(b"{\"job\":\"");
    fs::write(&path, raw).unwrap();
    let jobs = list_strict(&s, Some("code"), DEFAULT_CAP).unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].status.as_str(), Some("queued"));
}

#[test]
fn a_broken_hash_chain_is_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::new(
        dir.path(),
        Options {
            durable: true,
            ..Options::default()
        },
    );
    let id = new_job(&s, "code");
    let path = dir.path().join("jobs").join(format!("{id}.jsonl"));
    let text = String::from_utf8(fs::read(&path).unwrap()).unwrap();
    assert!(text.contains("\"hash\":\""), "{text}");
    fs::write(
        &path,
        text.replace("qa-synthetic-project", "qa-synthetic-projecu"),
    )
    .unwrap();
    // A plain store reads it too: the first row's hash makes the journal chained.
    assert_eq!(
        unknown(list_strict(&store(dir.path()), None, DEFAULT_CAP)),
        "an unreadable job journal"
    );
}

#[test]
fn the_jobs_root_is_the_store_directory() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(store(dir.path()).jobs_root(), dir.path().join("jobs"));
}
