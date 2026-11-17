//! `NOEVIA_RUST_EMBED_OWNER` (#2988): the front's own `rag-status.json` and embedding-worker ownership
//! replayed against core's (`tests/fixtures/rag-status-owner-node.v1.json`, recorded by
//! `record-rag-status-owner-node.cjs` from core `rust-health.cjs`, `published-snapshot.cjs` and
//! `rust-embedding-background.cjs` on the N5 builder, synthetic values only).
//!
//! Then what only the native side has: the probe's cache and the embedding switch, the file the front's
//! own health route accepts, and an ownership proof that needs no Core to answer.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
use embedding_worker::http::{owner_reply, Http};
use embedding_worker::Target;
use noevia_server::health_routes::retrieval_checked;
use noevia_server::rag_status_native::{
    embedding_off, interval_from, retrieval_status, snapshot_text, switch_on, word, write_snapshot,
    Cache, SNAPSHOT_FILE,
};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};

const FIXTURE: &str = include_str!("fixtures/rag-status-owner-node.v1.json");

fn fixture() -> Value {
    serde_json::from_str(FIXTURE).unwrap()
}

#[test]
fn the_snapshot_text_is_core_s_byte_for_byte() {
    for s in fixture()["snapshots"].as_array().unwrap() {
        let (every, now) = (s["everyMs"].as_i64().unwrap(), s["now"].as_i64().unwrap());
        // Core's header wins over a state naming the same keys; only these two state keys survive.
        let rag = s["state"]["ragAvailable"].as_bool().unwrap();
        let retrieval = s["state"]["retrieval"].as_str().unwrap();
        assert_eq!(
            snapshot_text(every, rag, retrieval, now),
            s["body"].as_str().unwrap(),
            "{}",
            s["name"]
        );
    }
}

#[test]
fn the_file_is_written_atomically_private_and_the_front_reads_it_back() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(SNAPSHOT_FILE);
    let now = noevia_server::rag_status_native::now_ms();
    write_snapshot(&file, &snapshot_text(10_000, true, "degraded", now)).unwrap();
    let mode =
        std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&file).unwrap().permissions());
    assert_eq!(
        format!("{:o}", mode & 0o777),
        fixture()["snapshots"][0]["mode"]
    );
    assert_eq!(retrieval_checked(dir.path(), now), Some((true, "degraded")));
    // A renewal replaces it, and leaves no temporary file behind.
    write_snapshot(&file, &snapshot_text(10_000, true, "available", now)).unwrap();
    assert_eq!(
        retrieval_checked(dir.path(), now),
        Some((true, "available"))
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    // Older than two intervals is not trusted, as for Node's file.
    assert_eq!(retrieval_checked(dir.path(), now + 21_000), None);
}

#[test]
fn the_words_and_the_interval_are_core_s() {
    for c in fixture()["ragState"].as_array().unwrap() {
        let name = c["name"].as_str().unwrap();
        let expect = c["state"]["retrieval"].as_str().unwrap();
        let given = match name {
            "available" | "degraded" | "off" => name,
            "unavailable word" => "unavailable",
            "unknown word" => "bogus",
            _ => "", // a probe that throws
        };
        assert_eq!(word(given), expect, "{name}");
    }
    for c in fixture()["intervals"].as_array().unwrap() {
        assert_eq!(
            interval_from(c["input"].as_str(), 10_000),
            c["every"].as_i64().unwrap(),
            "{c}"
        );
    }
}

#[tokio::test]
async fn the_owner_reply_is_core_s_and_the_front_confirms_it_without_core() {
    let f = fixture();
    let start = f["start"].as_str().unwrap();
    for (name, busy) in [("idle owner", false), ("foreground busy", true)] {
        let want = f["owner"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["name"] == name)
            .unwrap();
        let (status, body) = owner_reply(start, busy);
        assert_eq!(
            (json!(status), body),
            (
                want["reply"]["status"].clone(),
                want["reply"]["body"].clone()
            ),
            "{name}"
        );
    }
    assert_eq!(f["protocol"], "rust-embedding-worker-v1");
    // Nothing listens at the Core address: the native proof never asks.
    let http = Http::new("", None, "http://127.0.0.1:9", None)
        .unwrap()
        .with_native_owner();
    let core = "http://127.0.0.1:9";
    assert!(http.ownership(core, "t", start).await.is_ok());
    assert!(http.outbox_ready(core, "t", start).await.unwrap());
    assert!(http.media_ready(core, "t", start, true).await.unwrap());
    // A foreground read in progress holds the outbox and the foreground media pass, as Core's reply says.
    let _busy = embedding_worker::foreground::enter();
    assert!(!http.outbox_ready(core, "t", start).await.unwrap());
    assert!(!http.media_ready(core, "t", start, true).await.unwrap());
    assert!(http.media_ready(core, "t", start, false).await.unwrap());
    // Without the switch the proof still goes to Core (nothing answers here, so it is refused).
    let plain = Http::new("", None, "http://127.0.0.1:9", None).unwrap();
    assert!(plain.ownership(core, "t", start).await.is_err());
}

#[test]
fn the_switch_is_exactly_one() {
    let on = |v: Option<&str>| {
        switch_on(&|k: &str| {
            (k == "NOEVIA_RUST_EMBED_OWNER")
                .then(|| v.map(str::to_owned))
                .flatten()
        })
    };
    assert!(on(Some("1")));
    for v in [None, Some(""), Some("0"), Some("true"), Some("node")] {
        assert!(!on(v), "{v:?}");
    }
}

#[tokio::test]
async fn the_probe_is_cached_and_the_switch_off_is_not_probed() {
    let (cache, calls) = (Cache::default(), AtomicUsize::new(0));
    let probe = |ok: bool| {
        let calls = &calls;
        move || async move {
            calls.fetch_add(1, Ordering::SeqCst);
            ok
        }
    };
    assert_eq!(retrieval_status(&cache, true, probe(true)).await, "off");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        retrieval_status(&cache, false, probe(false)).await,
        "degraded"
    );
    // Within the window the answer is the cached one, whatever the endpoint would say now.
    assert_eq!(
        retrieval_status(&cache, false, probe(true)).await,
        "degraded"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        retrieval_status(&Cache::default(), false, probe(true)).await,
        "available"
    );
}

#[test]
fn the_embedding_switch_is_off_only_for_the_managed_service_s_own_address() {
    let t = |base: Option<&str>| Target {
        profile: "nomic-v1".into(),
        model: "m".into(),
        base_url: base.map(str::to_owned),
    };
    let off = json!({"managed": true, "enabled": false});
    let on = json!({"managed": true, "enabled": true});
    let url = Some("http://embed:8080/v1/");
    assert!(embedding_off(Some(&off), url, &t(None)));
    assert!(embedding_off(
        Some(&off),
        url,
        &t(Some("http://embed:8080"))
    ));
    assert!(!embedding_off(
        Some(&off),
        url,
        &t(Some("http://elsewhere:8080"))
    ));
    assert!(!embedding_off(
        Some(&off),
        None,
        &t(Some("http://embed:8080"))
    ));
    assert!(!embedding_off(Some(&on), url, &t(None)));
    assert!(!embedding_off(None, url, &t(None)));
    assert!(!embedding_off(Some(&Value::Null), url, &t(None)));
}
