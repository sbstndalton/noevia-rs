//! The local backend against a concurrent writer inside the corpus that swaps a directory for a
//! symlink leading outside the root, between the containment check and the access. Every access
//! goes through descriptors opened without following a symlink (src/beneath.rs), so nothing may
//! be read from, written to or created in the outside folder, however the swap is timed.
#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use diary_corpus_backend::local::LocalBackend;
use diary_corpus_backend::{CorpusBackend, Put};
use rustix::fs::{renameat_with, RenameFlags, CWD};
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[test]
fn a_swapped_directory_never_leads_outside_the_root() {
    let tmp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    let (root, outside) = (base.join("root"), base.join("outside"));
    fs::create_dir_all(root.join("d")).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(root.join("d/secret.md"), b"inside").unwrap();
    fs::write(outside.join("secret.md"), b"OUTSIDE").unwrap();
    std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
    let (d, link) = (root.join("d"), root.join("link"));
    // One atomic exchange of the directory and the symlink; a file system without it cannot
    // run this test.
    if let Err(e) = renameat_with(CWD, &d, CWD, &link, RenameFlags::EXCHANGE) {
        eprintln!("SKIPPED: no atomic exchange here ({e})");
        return;
    }
    renameat_with(CWD, &d, CWD, &link, RenameFlags::EXCHANGE).unwrap();

    let backend = LocalBackend::open(root.to_str().unwrap(), None, None).unwrap();
    let unconditional = Put {
        if_none_match: String::new(),
        ..Put::default()
    };
    let stop = AtomicBool::new(false);
    let (mut reads, mut writes, mut refusals) = (0u32, 0u32, 0u32);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !stop.load(Ordering::Relaxed) {
                let _ = renameat_with(CWD, &d, CWD, &link, RenameFlags::EXCHANGE);
            }
        });
        let end = Instant::now() + Duration::from_secs(3);
        let mut round = 0u32;
        while Instant::now() < end {
            round += 1;
            match backend.get("d/secret.md") {
                Ok(Some((data, _))) => {
                    assert_eq!(data, b"inside", "read a file outside the root");
                    reads += 1;
                }
                Ok(None) => panic!("the file exists on both sides of the swap"),
                Err(_) => refusals += 1,
            }
            match backend.put(&format!("d/w{}.md", round % 8), b"written", &unconditional) {
                Ok(_) => writes += 1,
                Err(_) => refusals += 1,
            }
            let _ = backend.put(
                &format!("d/new{}/w.md", round % 8),
                b"written",
                &unconditional,
            );
            let _ = backend.create_directory(&format!("d/made{}", round % 8));
            assert!(!backend.exists("d/only-outside.md").unwrap_or(false));
            if let Ok(rows) = backend.list_dir("d") {
                assert!(
                    rows.iter().all(|row| row.name != "only-outside.md"),
                    "listed the outside folder"
                );
            }
            if round % 64 == 1 {
                // Planted late so the listing and exists checks above have something to leak.
                fs::write(outside.join("only-outside.md"), b"OUTSIDE").unwrap();
            }
        }
        stop.store(true, Ordering::Relaxed);
    });
    let mut left: Vec<String> = fs::read_dir(&outside)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    assert_eq!(
        left,
        ["only-outside.md", "secret.md"],
        "something was written outside the root"
    );
    assert_eq!(fs::read(outside.join("secret.md")).unwrap(), b"OUTSIDE");
    assert!(
        reads > 0 && writes > 0,
        "reads {reads} writes {writes} refusals {refusals}"
    );
    eprintln!("swap race: {reads} reads, {writes} writes, {refusals} refusals");
}
