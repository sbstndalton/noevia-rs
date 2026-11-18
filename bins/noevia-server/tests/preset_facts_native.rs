//! NOEVIA_RUST_PRESET_MACHINE_FACTS: native preset facts equal core's recorded
//! `/internal/preset-read/facts` answers (tools/record-preset-facts.cjs, synthetic preset files).
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]
use js_json::wtf16;
use noevia_server::preset_read_routes::native_facts;
use server_stats::Kind;

#[test]
fn preset_read_facts_match_recorded_node_answers() {
    let cases = wtf16::parse(include_str!("fixtures/preset-facts-node.json")).unwrap();
    let js_json::JValue::Arr(cases) = cases else {
        panic!("fixture is an array")
    };
    assert!(cases.len() >= 15);
    for case in &cases {
        let name = case.get("name").as_str().unwrap();
        let model = case.get("model").as_str().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("models.ini");
        let (kind, path) = match case.get("setup").as_str().unwrap() {
            "file" => {
                let text = case.get("text").as_str().unwrap_or("");
                let text = if name == "oversized" {
                    format!("[m]\n#{}\n", "x".repeat(1024 * 1024 + 10))
                } else {
                    text.to_owned()
                };
                std::fs::write(&file, text).unwrap();
                (Kind::LlamaCpp, Some(file))
            }
            "directory" => {
                std::fs::create_dir(&file).unwrap();
                (Kind::LlamaCpp, Some(file))
            }
            "symlink" => {
                let target = dir.path().join("t.ini");
                std::fs::write(&target, "[m]\nc=1\n").unwrap();
                std::os::unix::fs::symlink(&target, &file).unwrap();
                (Kind::LlamaCpp, Some(file))
            }
            "absent" => (Kind::LlamaCpp, Some(file)),
            "unconfigured" => (Kind::LlamaCpp, None),
            "unavailable" => (Kind::Lemonade, Some(file)),
            other => panic!("setup {other}"),
        };
        let got = native_facts(kind, path.as_deref(), model);
        let want = case.get("answer").get("body");
        assert_eq!(
            js_json::stringify(&got),
            js_json::stringify(want),
            "case {name}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_reads_are_admitted_and_deadlined() {
    use noevia_server::preset_read_routes::bounded_blocking;
    use std::sync::mpsc;
    use std::time::Duration;
    use tokio::sync::Semaphore;
    static ONE: Semaphore = Semaphore::const_new(1);
    // A read past its deadline answers None, and keeps its permit until it really ends.
    let (release, wait) = mpsc::channel::<()>();
    let slow = bounded_blocking(&ONE, Duration::from_millis(50), move || {
        wait.recv().ok();
        1
    })
    .await;
    assert_eq!(slow, None);
    assert_eq!(
        bounded_blocking(&ONE, Duration::from_secs(5), || 2).await,
        None,
        "no queue while the timed-out read still runs"
    );
    release.send(()).unwrap();
    let mut freed = None;
    for _ in 0..200 {
        freed = bounded_blocking(&ONE, Duration::from_secs(5), || 3).await;
        if freed.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(freed, Some(3));
}

#[cfg(target_os = "linux")]
#[test]
fn preset_reader_refuses_a_fifo_without_blocking() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("models.ini");
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &fifo,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::from_raw_mode(0o600),
        0,
    )
    .unwrap();
    // Opened non-blocking and refused by its descriptor type, not read.
    let got = native_facts(Kind::LlamaCpp, Some(&fifo), "m");
    assert_eq!(got.get("kind").as_str(), Some("nonregular"));
}
