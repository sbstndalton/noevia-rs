//! Differential: the verbatim release-idle-jobs.cjs (tests/oracle, see SOURCE.txt) under node with
//! core's own jobs.cjs, against this binary, over generated synthetic state roots (account
//! layouts, jobs directories, journals of every kind and status, empty, torn, damaged and
//! hash-chained journals, stray entries, unreadable directories, caps). Exit status and stdout
//! must be equal for every tree.
//!
//! Needs node and a noevia-core checkout whose server/jobs.cjs loads (server/wasm/dav-parse.wasm
//! present, as test-release-idle-jobs.sh builds it): `RELEASE_IDLE_JOBS_CORE=<checkout>`. Without
//! it the test says so and passes, unless `RELEASE_IDLE_JOBS_ORACLE_REQUIRED=1`.
//! `RELEASE_IDLE_JOBS_ORACLE_TREES=<n>` changes the number of trees (default 240).
//!
//! The named differences (lib.rs) are not generated here: they are pinned in gate_cases.rs.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

const ORACLE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/oracle/release-idle-jobs.cjs"
);

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len() as u64) as usize]
    }
}

fn job_id(rng: &mut Rng) -> String {
    let hex = |rng: &mut Rng, n: usize| -> String {
        (0..n)
            .map(|_| char::from(b"0123456789abcdef"[rng.below(16) as usize]))
            .collect()
    };
    format!(
        "{}-{}-4{}-8{}-{}",
        hex(rng, 8),
        hex(rng, 4),
        hex(rng, 3),
        hex(rng, 3),
        hex(rng, 12)
    )
}

/// One event's `type` and `data` (JSON text, ASCII, object).
fn event(rng: &mut Rng) -> (&'static str, String) {
    match rng.below(12) {
        0 => ("job.started", "{}".into()),
        1 => ("progress", r#"{"stage":"qa-stage"}"#.into()),
        2 => ("step.started", r#"{"id":"tests","title":"QA step"}"#.into()),
        3 => ("step.completed", r#"{"id":"tests"}"#.into()),
        4 => (
            "approval.requested",
            r#"{"id":"qa-approval","tool":"qa-tool"}"#.into(),
        ),
        5 => ("approval.decided", r#"{"approved":true}"#.into()),
        6 => ("job.completed", r#"{"result":{"ok":true}}"#.into()),
        7 => ("job.failed", r#"{"error":"qa failure"}"#.into()),
        8 => ("job.cancelled", "{}".into()),
        9 => ("job.interrupted", r#"{"reason":"qa restart"}"#.into()),
        10 => ("tool.started", r#"{"name":"qa-tool"}"#.into()),
        _ => ("artifact.created", r#"{"name":"qa-artifact"}"#.into()),
    }
}

fn sha_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .fold(String::new(), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

/// A journal's bytes: `job.created` of a kind, then events; chained (each row's `previous` and
/// `hash` as jobs.cjs writes them) or not.
fn journal(rng: &mut Rng, id: &str, chained: bool) -> String {
    let kind = *rng.pick(&["code", "code", "code", "browser", "research", ""]);
    let created = if kind.is_empty() {
        r#"{"projectId":"qa-synthetic-project"}"#.to_string()
    } else {
        format!(
            r#"{{"kind":"{kind}","projectId":"qa-synthetic-project","parentId":null,"capabilities":[]}}"#
        )
    };
    let mut rows = vec![("job.created", created)];
    for _ in 0..rng.below(5) {
        rows.push(event(rng));
    }
    if rng.chance(8) {
        rows.push((
            "job.created",
            r#"{"kind":"code","projectId":"qa-synthetic-project","capabilities":[]}"#.into(),
        ));
    }
    let mut out = String::new();
    let mut previous: Option<String> = None;
    for (i, (kind, data)) in rows.iter().enumerate() {
        let at = 1_760_000_000_000u64 + i as u64 * 1000;
        let base = format!(
            r#"{{"job":"{id}","seq":{},"type":"{kind}","at":{at},"data":{data}"#,
            i + 1
        );
        if chained {
            let prev = previous
                .as_ref()
                .map_or("null".to_string(), |p| format!("\"{p}\""));
            let payload = format!(r#"{base},"previous":{prev}}}"#);
            let hash = sha_hex(&payload);
            out.push_str(&format!(r#"{base},"previous":{prev},"hash":"{hash}"}}"#));
            previous = Some(hash);
        } else {
            out.push_str(&base);
            out.push('}');
        }
        out.push('\n');
    }
    out
}

/// One jobs directory's content (`None` for none).
fn fill_jobs(rng: &mut Rng, account: &Path, locked: &mut Vec<PathBuf>) {
    let jobs = account.join("jobs");
    match rng.below(10) {
        0 | 1 => return,
        2 => {
            fs::write(&jobs, b"").unwrap();
            return;
        }
        3 if rng.chance(30) => {
            let elsewhere = account.join("elsewhere");
            fs::create_dir_all(&elsewhere).unwrap();
            symlink(&elsewhere, &jobs).unwrap();
            return;
        }
        _ => fs::create_dir_all(&jobs).unwrap(),
    }
    for _ in 0..rng.below(5) {
        let id = job_id(rng);
        let path = jobs.join(format!("{id}.jsonl"));
        match rng.below(20) {
            0 => fs::write(&path, b"").unwrap(),
            1 => fs::write(&path, br#"{"job":"torn"#).unwrap(),
            2 => fs::write(&path, b"not json\n{\"a\":1}\n").unwrap(),
            3 => {
                let mut j = journal(rng, &id, false);
                j.push_str(r#"{"job":"#);
                fs::write(&path, j).unwrap();
            }
            4 => {
                let mut j = journal(rng, &id, true);
                j.push_str(r#"{"job":"#);
                fs::write(&path, j).unwrap();
            }
            5 => {
                let j = journal(rng, &id, true).replace("qa-synthetic-project", "qa-other");
                fs::write(&path, j).unwrap();
            }
            6 => fs::create_dir_all(&path).unwrap(),
            7 => fs::write(jobs.join("notes.jsonl"), b"{}\n").unwrap(),
            8 => fs::write(jobs.join("notes.txt"), b"x").unwrap(),
            9 => {
                let target = account.join("target.jsonl");
                fs::write(&target, journal(rng, &id, false)).unwrap();
                symlink(&target, &path).unwrap();
            }
            10..=13 => fs::write(&path, journal(rng, &id, true)).unwrap(),
            _ => fs::write(&path, journal(rng, &id, false)).unwrap(),
        }
    }
    if rng.chance(4) {
        locked.push(jobs);
    }
}

/// One synthetic state root; the directories to make unreadable are returned.
fn tree(rng: &mut Rng, root: &Path) -> Vec<PathBuf> {
    let mut locked = Vec::new();
    fs::create_dir_all(root).unwrap();
    fill_jobs(rng, root, &mut locked);
    let users = root.join("users");
    match rng.below(8) {
        0 => {}
        1 => fs::write(&users, b"").unwrap(),
        _ => {
            fs::create_dir_all(&users).unwrap();
            for _ in 0..rng.below(4) {
                let account = users.join(job_id(rng));
                match rng.below(12) {
                    0 => symlink(root, &account).unwrap(),
                    1 => fs::write(&account, b"").unwrap(),
                    _ => {
                        fs::create_dir_all(&account).unwrap();
                        fill_jobs(rng, &account, &mut locked);
                    }
                }
            }
            if rng.chance(3) {
                locked.push(users);
            }
        }
    }
    locked
}

/// The directories made unreadable for one tree, given back their mode when dropped (also on a
/// panic, so the temporary directory can still be removed): outermost first, as users/ was locked
/// after the jobs directories inside it.
struct Unlock(Vec<PathBuf>);

impl Drop for Unlock {
    fn drop(&mut self) {
        for dir in self.0.iter().rev() {
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
    }
}

struct Answer {
    status: i32,
    stdout: String,
}

fn answer(mut cmd: Command, tmp: &Path) -> Answer {
    let out = cmd
        .env("TMPDIR", tmp)
        .env_remove("UI_DATA_DIR")
        .output()
        .unwrap();
    Answer {
        status: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
    }
}

#[test]
fn the_binary_answers_as_the_script_does_on_every_generated_tree() {
    let required = std::env::var("RELEASE_IDLE_JOBS_ORACLE_REQUIRED").as_deref() == Ok("1");
    let Some(core) = std::env::var_os("RELEASE_IDLE_JOBS_CORE").map(PathBuf::from) else {
        assert!(!required, "RELEASE_IDLE_JOBS_CORE is not set");
        eprintln!("skip: set RELEASE_IDLE_JOBS_CORE=<noevia-core checkout> to run the oracle");
        return;
    };
    let jobs_module = core.join("server").join("jobs.cjs");
    assert!(jobs_module.is_file(), "no {}", jobs_module.display());
    let node_ok = Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !node_ok {
        assert!(!required, "node is not on PATH");
        eprintln!("skip: node is not on PATH");
        return;
    }
    let trees: u64 = std::env::var("RELEASE_IDLE_JOBS_ORACLE_TREES")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(240);

    let work = tempfile::tempdir().unwrap();
    let probe_dir = work.path().join("probe");
    let rust_tmp = work.path().join("rust-tmp");
    fs::create_dir_all(&probe_dir).unwrap();
    fs::create_dir_all(&rust_tmp).unwrap();
    // A mode-000 directory is readable to root: the unreadable trees are then readable trees.
    let check = work.path().join("check");
    fs::create_dir(&check).unwrap();
    fs::set_permissions(&check, fs::Permissions::from_mode(0o000)).unwrap();
    let root_user = fs::read_dir(&check).is_ok();
    fs::set_permissions(&check, fs::Permissions::from_mode(0o700)).unwrap();

    let mut rng = Rng(0x5eed_1391_0000_0001);
    let mut seen = std::collections::BTreeMap::<String, usize>::new();
    let mut failures = Vec::new();
    for n in 0..trees {
        let root = work.path().join(format!("tree-{n}"));
        let locked = tree(&mut rng, &root);
        let cap = match rng.below(10) {
            0 => Some("1"),
            1 => Some("2"),
            2 => Some("0"),
            3 => Some("1.5"),
            _ => None,
        };
        let mut args = vec![
            "--state-root".to_string(),
            root.to_str().unwrap().to_string(),
        ];
        if let Some(cap) = cap {
            args.push("--cap".into());
            args.push(cap.into());
        }
        let mut guard = Unlock(Vec::new());
        if !root_user {
            for dir in &locked {
                if dir.is_dir() {
                    fs::set_permissions(dir, fs::Permissions::from_mode(0o000)).unwrap();
                    guard.0.push(dir.clone());
                }
            }
        }
        let mut node = Command::new("node");
        node.arg(ORACLE)
            .args(&args)
            .arg("--jobs-module")
            .arg(&jobs_module);
        let want = answer(node, &probe_dir);
        let mut ours = Command::new(env!("CARGO_BIN_EXE_release-idle-jobs"));
        ours.args(&args);
        let got = answer(ours, &rust_tmp);
        drop(guard);
        *seen.entry(want.stdout.trim_end().to_string()).or_default() += 1;
        if (want.status, &want.stdout) != (got.status, &got.stdout) {
            failures.push(format!(
                "tree-{n}: node {} {:?}, binary {} {:?}",
                want.status, want.stdout, got.status, got.stdout
            ));
        }
        if failures.is_empty() {
            fs::remove_dir_all(&root).unwrap();
        }
    }
    assert_eq!(
        fs::read_dir(&rust_tmp).unwrap().count(),
        0,
        "the binary's probe left a directory"
    );
    eprintln!("{trees} trees, answers: {seen:?}");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    // The generator must reach the outcomes that matter, or the comparison proves little.
    for line in [
        "jobs_gate=busy reason=job-state-unknown",
        "jobs_gate=busy reason=account-not-a-directory",
        "jobs_gate=error reason=bad-cap",
    ] {
        assert!(seen.contains_key(line), "no tree answered {line}: {seen:?}");
    }
    assert!(
        seen.keys().any(|k| k.starts_with("jobs_gate=busy active=")),
        "{seen:?}"
    );
    assert!(
        seen.keys().any(|k| k.starts_with("jobs_gate=idle")),
        "{seen:?}"
    );
}
