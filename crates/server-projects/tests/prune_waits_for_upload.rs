//! noevia#2798 regression test: a cleanup (prune) that runs while a front document upload is still
//! extracting must not delete that upload's stored original, which is on disk before the record
//! that names it is saved.
//!
//! Thread A uploads a synthetic QA PDF through `project_documents::post` with an engine whose Docling
//! read blocks until the test releases it. While it blocks, the main thread saves the project config
//! with a `files` list (`config::post`, which prunes without the project's source lock). Without the
//! in-progress marker (`in_progress::hold` in the upload, `in_progress::busy` in the prunes) that
//! prune removes `project-documents/<sha256 id>/<byteHash>.pdf` and the step 3 assertion ("the
//! in-progress upload's original survives the prune") fails. Step 4 shows a prune still removes an
//! unlisted file once no marker is held (a stale marker of an earlier front start does not block it).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use js_json::JValue;
use server_projects::extract::{Engine, EngineError, Limits, OcrCaps};
use server_projects::{config, document_ingest, extract, in_progress, project_documents, store};
use server_projects::{Ctx, Reply};
use server_store::RustProjects;
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

const USER: &str = "0a0a0a0a-2798-4333-8444-555555555555";
const PROJECT: &str = "qa-prune-project";
const PROJECTS: &str = r#"{"projects":[{"id":"qa-prune-project","name":"QA prune project","goal":"g","instructions":"i","pinned":false,"archived":false,"sourceFolders":[],"memories":[],"files":[],"routing":"auto","modes":["chat"],"toolboxes":["core"],"toolsMode":"auto","chats":[],"createdAt":1,"updatedAt":2}]}"#;
/// "%PDF-1.4 synthetic", and the same bytes in base64 in the upload body.
const PDF: &[u8] = b"%PDF-1.4 synthetic";
const BODY: &[u8] = br#"{"name":"qa-prune.pdf","dataBase64":"JVBERi0xLjQgc3ludGhldGlj"}"#;
const LIMITS: Limits = Limits {
    read_bytes: 1 << 30,
    pages: 1000,
    text: 8_000_000,
    range_pages: 25,
};
/// Every wait of this test ends.
const WAIT: Duration = Duration::from_secs(30);

fn ctx(root: &Path) -> Ctx<'_> {
    Ctx {
        data_dir: root,
        user_id: USER,
        switch: RustProjects::owned(),
        now_ms: 1_700_000_000_000,
    }
}

/// Docling is configured; its first read says "started" and waits (at most [`WAIT`]) for the
/// release, then fails as an unreachable worker does (the upload is stored and queued).
struct Blocking {
    started: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
    blocked: Cell<bool>,
}

impl Engine for Blocking {
    fn docling_configured(&self) -> bool {
        true
    }
    fn docling(
        &self,
        _: &str,
        _: &[u8],
        _: bool,
        _: Option<(u32, u32)>,
    ) -> Result<JValue, EngineError> {
        if !self.blocked.replace(true) {
            let _ = self.started.send(());
            let _ = self.release.recv_timeout(WAIT);
        }
        Err(EngineError::new("fetch failed"))
    }
    fn docling_ranges(&self, _: usize) -> Option<bool> {
        None
    }
    fn ocr_configured(&self) -> bool {
        false
    }
    fn ocr_pages(
        &self,
        _: &[u8],
        _: &[u32],
        _: Option<u32>,
        _: Option<u64>,
    ) -> Result<Vec<JValue>, EngineError> {
        Err(EngineError::new("fetch failed"))
    }
    fn ocr_caps(&self) -> Option<OcrCaps> {
        None
    }
    fn multimodal(&self) -> bool {
        false
    }
    fn busy_waits(&self) -> Vec<Duration> {
        vec![Duration::ZERO, Duration::ZERO]
    }
}

/// POST /api/projects/{id}/config, which prunes after its save when the patch carries `files`.
fn save_config(root: &Path, patch: &str) -> Reply {
    let provider_known = |_: &str| false;
    let chat_model = |_: &str| true;
    let env = config::Env {
        catalogue: None,
        default_provider: "default",
        provider_known: &provider_known,
        chat_model: &chat_model,
    };
    config::post(ctx(root), PROJECT, patch.as_bytes(), false, &env)
}

fn files(dir: &Path) -> Vec<JValue> {
    let projects = store::read(dir).unwrap();
    match store::find(&projects, PROJECT).unwrap().get("files") {
        JValue::Arr(f) => f.clone(),
        other => panic!("no files list: {other:?}"),
    }
}

fn named(dir: &Path, name: &str) -> Option<JValue> {
    files(dir)
        .into_iter()
        .find(|f| f.get("name").as_str() == Some(name))
}

#[test]
fn a_prune_during_a_document_upload_keeps_its_original_and_later_prunes_still_run() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("users").join(USER);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(store::PROJECTS_FILE), PROJECTS).unwrap();
    let byte_hash = extract::sha_hex(PDF);
    let original: PathBuf =
        document_ingest::version_path(&dir, PROJECT, &byte_hash, ".pdf").expect("a valid hash");

    // 1. Thread A: the upload, blocked in its extraction.
    let (started_tx, started_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let upload_root = root.path().to_path_buf();
    let upload = std::thread::spawn(move || {
        let engine = Blocking {
            started: started_tx,
            release: release_rx,
            blocked: Cell::new(false),
        };
        project_documents::post(ctx(&upload_root), PROJECT, BODY, false, &engine, &LIMITS)
    });
    started_rx
        .recv_timeout(WAIT)
        .expect("the upload reached its extraction");
    assert!(
        original.is_file(),
        "the original is written before the extraction"
    );
    assert!(named(&dir, "qa-prune.pdf").is_none(), "and not listed yet");

    // 2. A config save carrying `files` (a change, so it saves and prunes), without the source lock.
    let r = save_config(
        root.path(),
        r#"{"goal":"QA goal during the upload","files":[{"name":"qa-note.md","content":"QA note"}]}"#,
    );
    assert_eq!(r.status, 200, "{r:?}");
    assert_eq!(
        files(&dir).len(),
        1,
        "the save went through: only the note is listed"
    );

    // 3. The in-progress upload's original survived the prune (fails without noevia#2798's fix).
    assert!(
        original.is_file(),
        "a prune during the upload deleted its original"
    );
    assert!(
        in_progress::busy(&dir, PROJECT),
        "the upload still holds its marker while it extracts"
    );
    release_tx.send(()).unwrap();
    let r = upload.join().expect("the upload thread ended");
    assert_eq!(r.status, 200, "{r:?}");
    let record = named(&dir, "qa-prune.pdf").expect("the upload is listed");
    assert_eq!(
        record.get("document").get("byteHash").as_str(),
        Some(byte_hash.as_str())
    );
    assert!(
        named(&dir, "qa-note.md").is_some(),
        "the config's note stays"
    );
    assert!(original.is_file(), "the listed upload's original is kept");
    assert!(
        !in_progress::busy(&dir, PROJECT),
        "the marker is gone once the record is saved"
    );

    // 4. No operation in progress (only a stale marker of an earlier front start): the next prune
    // removes an unlisted file and keeps the listed original.
    let junk = original.with_file_name("qa-junk.pdf");
    std::fs::write(&junk, b"QA junk").unwrap();
    let markers = in_progress::folder(&dir, PROJECT);
    std::fs::create_dir_all(&markers).unwrap();
    let stale = markers.join("front-0-1");
    std::fs::write(&stale, b"").unwrap();
    let r = save_config(
        root.path(),
        r#"{"goal":"QA goal after the upload","files":[{"name":"qa-note.md"},{"name":"qa-prune.pdf"}]}"#,
    );
    assert_eq!(r.status, 200, "{r:?}");
    assert!(!junk.exists(), "the unlisted file was pruned");
    assert!(!stale.exists(), "the stale marker was removed");
    assert!(original.is_file(), "the listed original is kept");
    assert_eq!(
        named(&dir, "qa-prune.pdf")
            .expect("still listed")
            .get("document")
            .get("byteHash")
            .as_str(),
        Some(byte_hash.as_str())
    );
}
