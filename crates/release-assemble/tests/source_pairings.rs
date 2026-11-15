//! The source pairings (council p25: large-document lock, project source work, source jobs and the source job
//! store) on assembled trees, and against the shell they port: the block of `$ASSEMBLE_RELEASE_SH` (noevia's
//! deploy/tools/assemble-release.sh, from `large_lock_core_owner=""` to the line before the maintenance lease
//! pairing) with the script's own `move_capability`, `code_lines`, `routes_toml`, `core_source_client` and
//! `rs_source_store`, run by bash over generated trees, refusal text included.
//!
//! Without `ASSEMBLE_RELEASE_SH` or bash the comparison is skipped (a failure under
//! `SOURCE_PAIRINGS_ORACLE_REQUIRED=1` or `RELEASE_ASSEMBLE_ORACLES_REQUIRED=1`). `SOURCE_PAIRINGS_ROUNDS` sets
//! the number of generated trees (default 600).
#![cfg(unix)]
#![allow(clippy::expect_used, clippy::indexing_slicing, clippy::panic)]

mod common;

use release_assemble::order;
use release_assemble::source_pairings::{
    large_lock_pairing, sed_abort, source_jobs_pairing, source_work_pairing, LARGE_LOCK, SOURCE_JOBS,
    SOURCE_JOB_STORE, SOURCE_WORK, STORE_ROUTES,
};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

fn put(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
    fs::write(p, text).expect("write");
}

const LIB: &str = "rs/bins/noevia-server/src/lib.rs";
const INDEX: &str = "core/server/index.cjs";

fn features(items: &[&str]) -> String {
    let body: String = items.iter().map(|l| format!("    {l},\n")).collect();
    format!("//! front\npub const FEATURES: &[&str] = &[\n{body}];\n")
}

fn q(s: &str) -> String {
    format!("\"{s}\"")
}

const LOCK_CORE: &str = "'use strict';\nconst LOCK_FILE = 'large-document.lock';\nfunction take(db) {\n  db.exec('BEGIN IMMEDIATE');\n}\nmodule.exports = { take };\n";
const LOCK_RS: &str = "pub const LARGE_LOCK_FILE: &str = \"large-document.lock\";\nfn take(c: &Connection) { c.execute_batch(\"BEGIN IMMEDIATE\").ok(); }\n";
const OPS_CORE: &str = "'use strict';\nconst FILE = 'source-file-ops.json';\nmodule.exports = { FILE };\n";
const OPS_RS: &str = "pub const FILE: &str = \"source-file-ops.json\";\n";
const LATCH_CORE: &str = "'use strict';\nfunction change(db) { db.exec('BEGIN IMMEDIATE'); }\n";
const LATCH_RS: &str = "pub const FILE: &str = \"storage-latch.db\";\nfn change(c: &Connection) { c.execute_batch(\"BEGIN IMMEDIATE\").ok(); }\n";

fn route_rows(rows: &[(&str, &str)]) -> String {
    rows.iter()
        .map(|(p, m)| format!("[[route]]\npath = \"{p}\"\nowner = \"rust\"\nmethods = [\"{m}\"]\n\n"))
        .collect()
}

/// A tree where every source pairing has moved and agrees.
fn moved(t: &Path) {
    put(t, "core/server/large-document-lock.cjs", "const f = require('./large-document-file-lock.cjs');\n");
    put(t, "core/server/large-document-file-lock.cjs", LOCK_CORE);
    put(t, "rs/crates/server-projects/src/extract.rs", LOCK_RS);
    put(
        t,
        LIB,
        &features(&[
            &q("rust-large-document-host-lock"),
            &q("rust-project-source-work"),
            &q("rust-source-jobs"),
            &q("rust-document-extraction"),
        ]),
    );
    put(
        t,
        INDEX,
        "const w = require('./rust-project-source-work.cjs');\nconst j = require('./rust-source-jobs.cjs');\n",
    );
    put(t, "core/server/rust-source-ops.cjs", OPS_CORE);
    put(t, "rs/crates/server-projects/src/source_ops.rs", OPS_RS);
    put(
        t,
        "rs/contracts/http/routes.toml",
        &route_rows(&[
            ("/api/projects/{id}/upload", "POST"),
            ("/api/projects/{id}/sources/sync", "POST"),
            ("/api/projects/{id}/folder-import/plan", "POST"),
            ("/api/projects/{id}/source-jobs/{jobId}", "GET"),
        ]),
    );
}

#[test]
fn nothing_moved_passes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let t = dir.path();
    assert_eq!(large_lock_pairing(t), Ok(()));
    assert_eq!(source_work_pairing(t), Ok(()));
    assert_eq!(source_jobs_pairing(t), Ok(()));
}

#[test]
fn a_whole_move_passes_and_each_half_alone_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let t = dir.path();
    moved(t);
    assert_eq!(large_lock_pairing(t), Ok(()));
    assert_eq!(source_work_pairing(t), Ok(()));
    assert_eq!(source_jobs_pairing(t), Ok(()));

    // Core's lock module without the file lock beside it.
    fs::remove_file(t.join("core/server/large-document-file-lock.cjs")).expect("rm");
    assert_eq!(
        large_lock_pairing(t),
        Err(format!("{LARGE_LOCK}: Core and Rust must share the host lock"))
    );
    put(t, "core/server/large-document-file-lock.cjs", LOCK_CORE);

    put(t, INDEX, "const j = require('./rust-source-jobs.cjs');\n");
    assert_eq!(
        source_work_pairing(t),
        Err(format!("{SOURCE_WORK}: Core and Rust must move together"))
    );
    put(t, INDEX, "const w = require('./rust-project-source-work.cjs');\n");
    assert_eq!(
        source_jobs_pairing(t),
        Err(format!("{SOURCE_JOBS}: Core and Rust must move together"))
    );
}

#[test]
fn the_lock_halves_must_name_and_take_the_same_lock() {
    let dir = tempfile::tempdir().expect("tempdir");
    let t = dir.path();
    moved(t);
    put(t, "rs/crates/server-projects/src/extract.rs", &LOCK_RS.replace("large-document.lock", "other.lock"));
    assert_eq!(
        large_lock_pairing(t),
        Err(format!(
            "{LARGE_LOCK}: Core and Rust must name the same lock file (Core 'large-document.lock', Rust 'other.lock')"
        ))
    );
    put(t, "rs/crates/server-projects/src/extract.rs", &LOCK_RS.replace("BEGIN IMMEDIATE", "BEGIN"));
    assert_eq!(
        large_lock_pairing(t),
        Err(format!("{LARGE_LOCK}: Core and Rust must both take the lock with BEGIN IMMEDIATE"))
    );
    // An empty name on both sides is no name.
    put(t, "core/server/large-document-file-lock.cjs", &LOCK_CORE.replace("large-document.lock", ""));
    put(t, "rs/crates/server-projects/src/extract.rs", &LOCK_RS.replace("large-document.lock", ""));
    assert_eq!(
        large_lock_pairing(t),
        Err(format!("{LARGE_LOCK}: Core and Rust must name the same lock file (Core '', Rust '')"))
    );
    // The front's extract.rs gone: the script's sed assignment stops it without a message.
    fs::remove_file(t.join("rs/crates/server-projects/src/extract.rs")).expect("rm");
    assert_eq!(
        large_lock_pairing(t),
        Err(sed_abort("rs/crates/server-projects/src/extract.rs"))
    );
}

#[test]
fn source_work_needs_its_capabilities_and_no_worker_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    let t = dir.path();
    moved(t);
    put(t, LIB, &features(&[&q("rust-project-source-work"), &q("rust-source-jobs")]));
    assert_eq!(
        source_work_pairing(t),
        Err(format!("{SOURCE_WORK}: needs the rust-document-extraction capability"))
    );
    moved(t);
    put(t, "core/server/pdf-reduce.cjs", "");
    assert_eq!(
        source_work_pairing(t),
        Err(format!("{SOURCE_WORK}: Core still carries the worker path"))
    );
    fs::remove_file(t.join("core/server/pdf-reduce.cjs")).expect("rm");
    put(t, "core/server/routes/projects.cjs", "if (req.headers['X-Noevia-Source-Work']) {}\n");
    assert_eq!(
        source_work_pairing(t),
        Err(format!("{SOURCE_WORK}: Core still carries the worker path"))
    );
    fs::remove_file(t.join("core/server/routes/projects.cjs")).expect("rm");
    fs::remove_file(t.join("core/server/rust-source-ops.cjs")).expect("rm");
    assert_eq!(
        source_work_pairing(t),
        Err(format!("{SOURCE_WORK}: Core lacks its readers of the front's file operations"))
    );
    // A shorter name is no name: the script's capture is exactly source-file-ops.json.
    put(t, "core/server/rust-source-ops.cjs", "const FILE = 'source';\n");
    assert_eq!(
        source_work_pairing(t),
        Err(format!(
            "{SOURCE_WORK}: Core and Rust must name the same file-operation list (Core '', Rust 'source-file-ops.json')"
        ))
    );
    put(t, "core/server/rust-source-ops.cjs", OPS_CORE);
    fs::remove_file(t.join("rs/crates/server-projects/src/source_ops.rs")).expect("rm");
    assert_eq!(
        source_work_pairing(t),
        Err(sed_abort("rs/crates/server-projects/src/source_ops.rs"))
    );
}

#[test]
fn a_core_storage_latch_must_be_whole_and_the_same() {
    let dir = tempfile::tempdir().expect("tempdir");
    let t = dir.path();
    moved(t);
    // Named in the index without the module.
    put(
        t,
        INDEX,
        "const w = require('./rust-project-source-work.cjs');\nconst j = require('./rust-source-jobs.cjs');\nconst latch = open('storage-latch.db');\n",
    );
    assert_eq!(
        source_work_pairing(t),
        Err(format!("{SOURCE_WORK}: Core lacks its reader of the storage latch it names"))
    );
    put(t, "core/server/storage-latch.cjs", LATCH_CORE);
    put(t, "rs/crates/server-projects/src/storage_latch.rs", LATCH_RS);
    assert_eq!(source_work_pairing(t), Ok(()));
    // A BEGIN IMMEDIATE only in a comment is not taken.
    put(t, "core/server/storage-latch.cjs", "// db.exec('BEGIN IMMEDIATE');\n");
    assert_eq!(
        source_work_pairing(t),
        Err(format!(
            "{SOURCE_WORK}: Core and Rust must both change the storage latch with BEGIN IMMEDIATE"
        ))
    );
    // The module without the index naming the file: Core names '' and the front names the latch.
    put(t, "core/server/storage-latch.cjs", LATCH_CORE);
    put(
        t,
        INDEX,
        "const w = require('./rust-project-source-work.cjs');\nconst j = require('./rust-source-jobs.cjs');\n// storage-latch.db\n",
    );
    assert_eq!(
        source_work_pairing(t),
        Err(format!(
            "{SOURCE_WORK}: Core and Rust must name the same storage latch file (Core '', Rust 'storage-latch.db')"
        ))
    );
}

#[test]
fn the_routes_must_be_exactly_rusts() {
    let dir = tempfile::tempdir().expect("tempdir");
    let t = dir.path();
    moved(t);
    let rows = |extra: &str| {
        format!(
            "{}{extra}",
            route_rows(&[
                ("/api/projects/{id}/upload", "POST"),
                ("/api/projects/{id}/sources/sync", "POST"),
                ("/api/projects/{id}/source-jobs/{jobId}", "GET"),
            ])
        )
    };
    put(t, "rs/contracts/http/routes.toml", &rows(""));
    assert_eq!(
        source_work_pairing(t),
        Err(format!("{SOURCE_WORK}: incomplete route ownership"))
    );
    put(
        t,
        "rs/contracts/http/routes.toml",
        &rows("[[route]]\npath = \"/api/projects/{id}/folder-import/plan\"\nowner = \"rust\"\nmethods = [\"GET\", \"POST\"]\n"),
    );
    assert_eq!(
        source_work_pairing(t),
        Err(format!(
            "{SOURCE_WORK}: exactly POST of the upload, the sync and the folder import's plan must belong to Rust"
        ))
    );
    put(
        t,
        "rs/contracts/http/routes.toml",
        &rows("[[route]]\npath = \"/api/projects/{id}/folder-import/plan\"\nowner = \"rust\"\nswitch = \"NOEVIA_X\"\nmethods = [\"POST\"]\n"),
    );
    assert!(source_work_pairing(t).is_err());
    // A refused table (an escape sequence) fails the pipeline.
    put(t, "rs/contracts/http/routes.toml", "[[route]]\npath = \"/a\\\\b\"\nowner = \"rust\"\n");
    assert_eq!(
        source_jobs_pairing(t),
        Err(format!(
            "{SOURCE_JOBS}: exactly POST of the upload and the sync and GET of the poll must belong to Rust"
        ))
    );
    fs::remove_file(t.join("rs/contracts/http/routes.toml")).expect("rm");
    assert_eq!(source_jobs_pairing(t), Err(format!("{SOURCE_JOBS}: missing route contract")));
}

fn store(t: &Path, routes: &[&str]) {
    put(
        t,
        "rs/crates/server-projects/src/source_jobs.rs",
        "pub const SOURCE_JOBS_STORE_MARKER: &str = \"noevia-source-jobs-store/1\";\n",
    );
    put(t, "rs/crates/server-projects/src/lib.rs", "pub mod extract;\npub mod source_jobs;\n");
    let body: String = routes
        .iter()
        .map(|r| format!("        .route(\"/v1/source-jobs/{r}\", source_route(h))\n"))
        .collect();
    put(
        t,
        "rs/bins/noevia-server/src/project_store.rs",
        &format!("use server_projects::source_jobs as jobs;\nfn routes() {{\n    Router::new()\n{body}}}\n"),
    );
}

#[test]
fn moved_source_jobs_leave_no_journal_on_either_side() {
    let dir = tempfile::tempdir().expect("tempdir");
    let t = dir.path();
    moved(t);
    put(t, "core/server/project-store-client.cjs", "async function sourceJobsFor(id) {}\n");
    assert_eq!(
        source_jobs_pairing(t),
        Err(format!("{SOURCE_JOBS}: Core still carries a source journal client"))
    );
    fs::remove_file(t.join("core/server/project-store-client.cjs")).expect("rm");
    store(t, &STORE_ROUTES);
    assert_eq!(
        source_jobs_pairing(t),
        Err(format!("{SOURCE_JOBS}: the front still serves the internal source store"))
    );
}

#[test]
fn an_unmoved_journal_needs_the_whole_store() {
    let dir = tempfile::tempdir().expect("tempdir");
    let t = dir.path();
    let refused = Err(format!(
        "{SOURCE_JOB_STORE}: core needs an exported source client and Rust needs the compiled source store capability and six internal routes"
    ));
    put(t, "core/server/source-jobs.cjs", "const j = workspace.sourceJobs;\n");
    assert_eq!(source_jobs_pairing(t), refused);
    put(
        t,
        "core/server/project-store-client.cjs",
        "const SOURCE_JOBS_CLIENT_MARKER = 'noevia-source-jobs-client/1';\nmodule.exports = { SOURCE_JOBS_CLIENT_MARKER };\n",
    );
    store(t, &STORE_ROUTES);
    put(t, LIB, &features(&["server_projects::source_jobs::SOURCE_JOBS_STORE_MARKER"]));
    assert_eq!(source_jobs_pairing(t), Ok(()));
    store(t, &STORE_ROUTES[..5]);
    assert_eq!(source_jobs_pairing(t), refused);
    store(t, &STORE_ROUTES);
    put(t, "rs/crates/server-projects/src/lib.rs", "pub mod source_jobs; // the store\n");
    assert_eq!(source_jobs_pairing(t), refused);
}

#[test]
fn the_driver_runs_the_source_steps_in_script_order() {
    let names: Vec<&str> = order::ORDER.iter().map(|s| s.name).collect();
    let at = |n: &str| names.iter().position(|s| *s == n).expect("step");
    assert_eq!(at("web-address-no-routes") + 1, at("large-document-lock"));
    assert_eq!(at("large-document-lock") + 1, at("source-work"));
    assert_eq!(at("source-work") + 1, at("source-jobs"));
    assert_eq!(at("source-jobs") + 1, at("lease"));
    for l in [LARGE_LOCK, SOURCE_WORK, SOURCE_JOBS, SOURCE_JOB_STORE] {
        assert!(!order::NOT_PORTED.contains(&l), "{l} still listed as not ported");
    }
}

// ---- the shell oracle ----

fn required() -> bool {
    ["SOURCE_PAIRINGS_ORACLE_REQUIRED", "RELEASE_ASSEMBLE_ORACLES_REQUIRED"]
        .iter()
        .any(|k| std::env::var(k).is_ok_and(|v| v == "1"))
}

fn skip(what: &str) {
    assert!(!required(), "{what} (required by the environment)");
    common::skip(what);
}

/// `NAME() {` up to the first line that is exactly `}` (or the one-line form), as the script defines it.
fn function_text(script: &str, name: &str) -> Option<String> {
    let head = format!("\n{name}() {{");
    let at = script.find(&head)? + 1;
    let rest = &script[at..];
    let first = rest.find('\n')?;
    if rest[..first].trim_end().ends_with('}') {
        return Some(format!("{}\n", &rest[..first]));
    }
    let end = rest.find("\n}\n")? + 3;
    Some(rest[..end].to_string())
}

/// The pairing block: from `large_lock_core_owner=""` to the line before `# Port contract row J`.
fn block(script: &str) -> Option<String> {
    let start = script.find("\nlarge_lock_core_owner=\"\"\n")? + 1;
    let len = script.get(start..)?.find("\n# Port contract row J")? + 1;
    script.get(start..start + len).map(str::to_string)
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn chance(&mut self, of: usize) -> bool {
        self.below(of) == 0
    }
}

/// Mostly the good text, sometimes another variant or nothing.
fn pick<'a>(rng: &mut Rng, good: Option<&'a str>, others: &[Option<&'a str>]) -> Option<&'a str> {
    if others.is_empty() || !rng.chance(4) {
        good
    } else {
        others[rng.below(others.len())]
    }
}

fn maybe_put(root: &Path, rel: &str, text: Option<&str>) {
    if let Some(text) = text {
        put(root, rel, text);
    }
}

fn generate(rng: &mut Rng, root: &Path) {
    let lock_core = LOCK_CORE.replace("large-document.lock", "other.lock");
    let lock_core_plain = LOCK_CORE.replace("BEGIN IMMEDIATE", "BEGIN");
    let lock_rs = LOCK_RS.replace("large-document.lock", "other.lock");
    let lock_rs_comment = LOCK_RS.replace("c.execute_batch", "// c.execute_batch");
    let lock_rs_empty = LOCK_RS.replace("large-document.lock", "");
    maybe_put(
        root,
        "core/server/large-document-lock.cjs",
        pick(rng, Some("const f = require('./large-document-file-lock.cjs');\n"), &[None, Some("const f = 1;\n")]),
    );
    maybe_put(
        root,
        "core/server/large-document-file-lock.cjs",
        pick(rng, Some(LOCK_CORE), &[None, Some(&lock_core), Some(&lock_core_plain)]),
    );
    maybe_put(
        root,
        "rs/crates/server-projects/src/extract.rs",
        pick(rng, Some(LOCK_RS), &[None, Some(&lock_rs), Some(&lock_rs_comment), Some(&lock_rs_empty)]),
    );
    // The front's FEATURES: each capability usually there.
    let mut caps: Vec<String> = Vec::new();
    for c in [
        "rust-large-document-host-lock",
        "rust-project-source-work",
        "rust-source-jobs",
        "rust-document-extraction",
    ] {
        if !rng.chance(5) {
            caps.push(q(c));
        }
    }
    if rng.chance(4) {
        caps.push("server_projects::source_jobs::SOURCE_JOBS_STORE_MARKER".into());
    }
    if !rng.chance(12) {
        let refs: Vec<&str> = caps.iter().map(String::as_str).collect();
        put(root, LIB, &features(&refs));
    }
    // Core's index.
    let mut index = String::new();
    if !rng.chance(5) {
        index.push_str("const w = require('./rust-project-source-work.cjs');\n");
    }
    if !rng.chance(5) {
        index.push_str("const j = require('./rust-source-jobs.cjs');\n");
    }
    match rng.below(10) {
        0 => index.push_str("const latch = open('storage-latch.db');\n"),
        1 => index.push_str("// open('storage-latch.db')\n"),
        2 => index.push_str("if (req.headers['X-NOEVIA-SOURCE-WORK']) {}\n"),
        _ => {}
    }
    put(root, INDEX, &index);
    if rng.chance(12) {
        put(root, "core/server/routes/projects.cjs", "res.setHeader('x-noevia-source-work', '1');\n");
    }
    for f in ["source-work.cjs", "folder-import.cjs", "pdf-reduce.cjs", "source-jobs.cjs"] {
        if rng.chance(14) {
            put(root, &format!("core/server/{f}"), "const j = workspace.sourceJobs;\n");
        }
    }
    maybe_put(
        root,
        "core/server/rust-source-ops.cjs",
        pick(
            rng,
            Some(OPS_CORE),
            &[None, Some("const FILE = 'source';\n"), Some("const FILE = 'source-file-ops.jsonx';\n")],
        ),
    );
    maybe_put(
        root,
        "rs/crates/server-projects/src/source_ops.rs",
        pick(rng, Some(OPS_RS), &[None, Some("pub const FILE: &str = \"source-file-ops.json\"; // x\n")]),
    );
    if rng.chance(4) {
        put(
            root,
            "core/server/storage-latch.cjs",
            [LATCH_CORE, "// db.exec('BEGIN IMMEDIATE');\n"][rng.below(2)],
        );
    }
    if !rng.chance(3) {
        put(
            root,
            "rs/crates/server-projects/src/storage_latch.rs",
            [LATCH_RS, "pub const FILE: &str = \"storage-latch.db\";\n", "pub const FILE: &str = \"latch.db\";\n"]
                [rng.below(3)],
        );
    }
    // routes.toml.
    if !rng.chance(10) {
        let mut text = String::new();
        for (p, m) in [
            ("/api/projects/{id}/upload", "POST"),
            ("/api/projects/{id}/sources/sync", "POST"),
            ("/api/projects/{id}/folder-import/plan", "POST"),
            ("/api/projects/{id}/source-jobs/{jobId}", "GET"),
        ] {
            match rng.below(14) {
                0 => {}
                1 => text.push_str(&format!("[[route]]\npath = \"{p}\"\nowner = \"node\"\nmethods = [\"{m}\"]\n\n")),
                2 => text.push_str(&format!("[[route]]\npath = \"{p}\"\nowner = \"rust\"\nmethods = [\"GET\", \"POST\"]\n\n")),
                3 => text.push_str(&format!("[[route]]\npath = \"{p}\"\nowner = \"rust\"\nswitch = \"NOEVIA_X\"\nmethods = [\"{m}\"]\n\n")),
                4 => text.push_str(&format!("[[route]]\npath = \"{p}\"\nowner = \"rust\"\n\n")),
                5 => text.push_str(&route_rows(&[(p, m), (p, m)])),
                _ => text.push_str(&route_rows(&[(p, m)])),
            }
        }
        if rng.chance(30) {
            text.push_str("[[route]]\npath = \"/a\\\\b\"\nowner = \"rust\"\n");
        }
        put(root, "rs/contracts/http/routes.toml", &text);
    }
    // The source journal and store.
    match rng.below(6) {
        0 => put(root, "core/server/project-store-client.cjs", "async function sourceJobsFor(id) {}\n"),
        1 => put(
            root,
            "core/server/project-store-client.cjs",
            "const SOURCE_JOBS_CLIENT_MARKER = 'noevia-source-jobs-client/1';\nmodule.exports = { SOURCE_JOBS_CLIENT_MARKER };\n",
        ),
        _ => {}
    }
    if rng.chance(3) {
        let n = if rng.chance(3) { 5 } else { 6 };
        store(root, &STORE_ROUTES[..n]);
        if rng.chance(4) {
            put(root, "rs/crates/server-projects/src/lib.rs", " pub mod source_jobs;\n");
        }
    }
}

fn rust_block(root: &Path) -> String {
    let r = large_lock_pairing(root)
        .and_then(|()| source_work_pairing(root))
        .and_then(|()| source_jobs_pairing(root));
    match r {
        Ok(()) => "PASS".into(),
        Err(m) if m.starts_with("exit 2 without a message") => "ABORT 2".into(),
        Err(m) => format!("assemble-release: {m}"),
    }
}

#[test]
fn the_source_pairings_match_the_shell() {
    let Ok(path) = std::env::var("ASSEMBLE_RELEASE_SH") else {
        return skip("source pairings oracle: ASSEMBLE_RELEASE_SH not set");
    };
    let bash_ok = Command::new("bash").arg("-c").arg("true").status().is_ok_and(|s| s.success());
    if !bash_ok {
        return skip("source pairings oracle: bash missing");
    }
    let script = fs::read_to_string(&path).expect("read ASSEMBLE_RELEASE_SH");
    let blk = block(&script).expect("the source pairings block");
    for l in [LARGE_LOCK, SOURCE_WORK, SOURCE_JOBS, SOURCE_JOB_STORE] {
        assert!(blk.contains(&format!("die \"{l}: ")), "{l} not in the block");
    }
    let mut prims = String::new();
    for f in ["move_capability", "code_lines", "routes_toml", "core_source_client", "rs_source_store"] {
        prims.push_str(&function_text(&script, f).unwrap_or_else(|| panic!("{f} in the script")));
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let prims_path = dir.path().join("prims.sh");
    fs::write(&prims_path, prims).expect("prims");
    let body = format!(
        "set -euo pipefail\ndie() {{ echo \"assemble-release: $*\" >&2; exit 1; }}\n. \"$0\"\ntree=\"$1\"\n{blk}echo PASS\n"
    );
    let rounds: usize = std::env::var("SOURCE_PAIRINGS_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(600);
    let mut rng = Rng(0xbb67_ae85_84ca_a73b);
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for round in 0..rounds {
        let root = dir.path().join(format!("t{round}"));
        fs::create_dir_all(&root).expect("mkdir");
        generate(&mut rng, &root);
        let out = Command::new("bash")
            .env("LC_ALL", "C")
            .arg("-c")
            .arg(&body)
            .arg(&prims_path)
            .arg(&root)
            .output()
            .expect("bash runs");
        let stderr = String::from_utf8_lossy(&out.stderr);
        let last = stderr.lines().last().unwrap_or_default().to_string();
        let shell = if out.status.success() {
            String::from_utf8_lossy(&out.stdout).trim_end().to_string()
        } else if last.starts_with("assemble-release: ") && out.status.code() == Some(1) {
            last
        } else {
            format!("ABORT {}", out.status.code().unwrap_or(-1))
        };
        let rust = rust_block(&root);
        assert_eq!(shell, rust, "tree {} (stderr: {stderr})", root.display());
        *seen.entry(shell).or_default() += 1;
    }
    for (v, n) in &seen {
        println!("COUNTS source_pairings {n} x {v}");
    }
    assert!(seen.contains_key("PASS"), "no generated tree passed");
    assert!(seen.len() >= 12, "only {} verdicts reached", seen.len());
}
