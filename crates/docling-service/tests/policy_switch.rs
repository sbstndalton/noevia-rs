#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
//! NOEVIA_DOCLING_POLICY: off asks the worker for extract.py's `extract` and returns its reply untouched;
//! `rust` asks for engine_raw.py's `raw` and applies crates/docling-extract to the raw results.
use docling_service::{Config, Failure, Policy, Worker};
use serde_json::json;
use std::time::Duration;
use tokio::time::Instant;

fn fixture(policy: Policy) -> (tempfile::TempDir, Config) {
    let directory = tempfile::tempdir().unwrap();
    // Test collaborator: answers by the target it was started with, without importing any engine.
    std::fs::write(directory.path().join("isolated_worker.py"), r#"
import json,struct,sys
def send(v):
 b=json.dumps(v).encode();sys.stdout.buffer.write(struct.pack('>I',len(b))+b);sys.stdout.buffer.flush()
target=sys.argv[2]
send({'ready':True})
for line in sys.stdin:
 r=json.loads(line);d=open(r['path'],'rb').read()
 if target!='engine_raw:raw':send({'ok':{'target':target,'request':r}})
 elif d==b'notraw':send({'ok':{'pages':[]}})
 else:send({'ok':{'page_count':2,'converted_pages':[1,2],'grouped':{'1':['Title','Body'],'2':[' ']},
  'native':{'2':'word '*60},'pictures':[{'page':1,'png':'AQID','caption':' Chart ','text':''}]}})
"#).unwrap();
    let mut config = Config::production(directory.path().to_owned());
    config.python = "python3".into();
    config.ready_timeout = Duration::from_secs(2);
    config.policy = policy;
    (directory, config)
}

#[test]
fn switch_values() {
    assert_eq!(Policy::from_value(None), Policy::Python);
    for value in ["", "python", "Rust", "rust ", "1"] {
        assert_eq!(Policy::from_value(Some(value)), Policy::Python, "{value:?}");
    }
    assert_eq!(Policy::from_value(Some("rust")), Policy::Rust);
    assert_eq!(Policy::Python.target(), "extract:extract");
    assert_eq!(Policy::Rust.target(), "engine_raw:raw");
}

#[tokio::test]
async fn off_is_todays_worker_and_reply() {
    let (directory, config) = fixture(Policy::Python);
    let path = directory.path().join("input.pdf");
    std::fs::write(&path, "x").unwrap();
    let mut worker = Worker::new(config);
    let reply = worker
        .convert_range(
            &path,
            "a.pdf",
            true,
            Some((1, 2)),
            Instant::now() + Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert_eq!(reply["target"], "extract:extract");
    assert_eq!(
        reply["request"],
        json!({"path": path, "name": "a.pdf", "figures": true, "pages": [1, 2]})
    );
    worker.stop().await;
}

#[tokio::test]
async fn rust_applies_the_policy_to_raw_results() {
    let (directory, config) = fixture(Policy::Rust);
    let path = directory.path().join("input.pdf");
    std::fs::write(&path, "x").unwrap();
    let mut worker = Worker::new(config);
    let deadline = || Instant::now() + Duration::from_secs(5);
    let reply = worker
        .convert_with(&path, "a.pdf", true, deadline())
        .await
        .unwrap();
    assert_eq!(
        reply,
        json!({
            "pages": [
                {"number": 1, "text": "Title\n\nBody", "status": "native", "method": "docling", "truncated": false, "ocr": true},
                {"number": 2, "text": "word ".repeat(60).trim_end(), "status": "degraded", "method": "pdfium",
                 "truncated": false, "reason": "native-fallback", "ocr": false},
            ],
            "total": 2,
            "truncatedPages": false,
            "figures": [],
        })
    );
    // Page 1 has engine text but no text layer: read by OCR, so its figure is not returned. Without
    // figures the same raw reply has no OCR marks and no figures key.
    let plain = worker.convert(&path, "a.pdf", deadline()).await.unwrap();
    assert!(plain.get("figures").is_none() && plain["pages"][0].get("ocr").is_none());
    // A reply that is not the raw shape is a conversion failure, and the warm worker stays usable.
    std::fs::write(&path, "notraw").unwrap();
    assert_eq!(
        worker.convert(&path, "a.pdf", deadline()).await,
        Err(Failure::Conversion)
    );
    std::fs::write(&path, "x").unwrap();
    assert_eq!(
        worker.convert(&path, "a.pdf", deadline()).await.unwrap(),
        plain
    );
    // Refusals of the policy (a range on anything but a PDF) are conversion failures too.
    assert_eq!(
        worker
            .convert_range(&path, "a.docx", false, Some((1, 1)), deadline())
            .await,
        Err(Failure::Conversion)
    );
    worker.stop().await;
}
