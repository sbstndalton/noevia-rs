#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

/// A scripted gate: grants or refuses, and records every model asked, every grant and every
/// give-back.
#[derive(Default)]
struct Script {
    refuse: bool,
    lose: Option<Cancel>,
    asked: Mutex<Vec<String>>,
    granted: Arc<AtomicUsize>,
    given_back: Arc<AtomicUsize>,
}

struct Ticket {
    lost: Cancel,
    given_back: Arc<AtomicUsize>,
}

impl Held for Ticket {
    fn until_lost(&self) -> impl Future<Output = ()> + Send + '_ {
        self.lost.cancelled()
    }
    fn give_back(self) -> impl Future<Output = ()> + Send {
        let n = Arc::clone(&self.given_back);
        async move {
            n.fetch_add(1, Ordering::SeqCst);
        }
    }
}

impl Gate for Script {
    type Held = Ticket;
    #[allow(clippy::manual_async_fn)]
    fn admit<'a>(&'a self, model: &'a str) -> impl Future<Output = Option<Ticket>> + Send + 'a {
        async move {
            self.asked.lock().unwrap().push(model.to_owned());
            if self.refuse {
                return None;
            }
            self.granted.fetch_add(1, Ordering::SeqCst);
            Some(Ticket {
                lost: self.lose.clone().unwrap_or_default(),
                given_back: Arc::clone(&self.given_back),
            })
        }
    }
}

#[test]
fn the_switch_is_off_unless_it_says_lease() {
    for off in [None, Some(""), Some("off"), Some(" OFF "), Some("Off")] {
        assert_eq!(Engine::parse(off), Ok(Engine::Off), "{off:?}");
    }
    for lease in [Some("lease"), Some("LEASE"), Some(" Lease\n")] {
        assert_eq!(Engine::parse(lease), Ok(Engine::Lease), "{lease:?}");
    }
    for bad in ["on", "1", "true", "shadow", "leased"] {
        assert_eq!(
            Engine::parse(Some(bad)),
            Err("NOEVIA_RUST_RETRIEVAL_ENGINE must be off or lease".to_owned()),
            "{bad}"
        );
    }
    assert_eq!(Engine::default(), Engine::Off);
}

#[test]
fn the_inference_key_is_nodes() {
    let env = |pairs: &'static [(&'static str, &'static str)]| {
        move |k: &str| {
            pairs
                .iter()
                .find(|(key, _)| *key == k)
                .map(|(_, v)| (*v).to_owned())
        }
    };
    assert_eq!(inference_key(&env(&[])), None);
    assert_eq!(
        inference_key(&env(&[("INFERENCE_API_KEY", "qa-key-1")])),
        Some("qa-key-1".to_owned())
    );
    // `INFERENCE_API_KEY || LEMONADE_API_KEY`: an empty first one falls through.
    assert_eq!(
        inference_key(&env(&[
            ("INFERENCE_API_KEY", ""),
            ("LEMONADE_API_KEY", "qa-key-2")
        ])),
        Some("qa-key-2".to_owned())
    );
    assert_eq!(
        inference_key(&env(&[
            ("INFERENCE_API_KEY", "qa-key-1"),
            ("LEMONADE_API_KEY", "qa-key-2")
        ])),
        Some("qa-key-1".to_owned())
    );
    // `local` sends no header, and does not fall through to the second key (Node picks it first).
    assert_eq!(
        inference_key(&env(&[
            ("INFERENCE_API_KEY", "local"),
            ("LEMONADE_API_KEY", "qa-key-2")
        ])),
        None
    );
    assert_eq!(inference_key(&env(&[("LEMONADE_API_KEY", "local")])), None);
}

#[tokio::test]
async fn a_granted_lease_covers_the_embed_and_is_given_back() {
    let gate = Script::default();
    let polled = AtomicUsize::new(0);
    let got = admitted(&gate, "qa-embed", async {
        // The lease is held while the embed runs.
        assert_eq!(gate.granted.load(Ordering::SeqCst), 1);
        assert_eq!(gate.given_back.load(Ordering::SeqCst), 0);
        polled.fetch_add(1, Ordering::SeqCst);
        Ok::<_, String>(vec![0.5_f32, 0.25])
    })
    .await;
    assert_eq!(got, Ok(vec![0.5, 0.25]));
    assert_eq!(polled.load(Ordering::SeqCst), 1);
    assert_eq!(*gate.asked.lock().unwrap(), vec!["qa-embed".to_owned()]);
    assert_eq!(gate.given_back.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_failed_embed_still_gives_the_lease_back() {
    let gate = Script::default();
    let got: Result<Vec<f32>, String> = admitted(&gate, "qa-embed", async {
        Err("embedding HTTP unavailable".to_owned())
    })
    .await;
    assert_eq!(got, Err("embedding HTTP unavailable".to_owned()));
    assert_eq!(gate.given_back.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_refused_lease_never_starts_the_embed() {
    let gate = Script {
        refuse: true,
        ..Script::default()
    };
    let polled = AtomicUsize::new(0);
    let got: Result<Vec<f32>, String> = admitted(&gate, "qa-embed", async {
        polled.fetch_add(1, Ordering::SeqCst);
        Ok(vec![1.0])
    })
    .await;
    assert_eq!(got, Err(REFUSED.to_owned()));
    assert_eq!(polled.load(Ordering::SeqCst), 0);
    assert_eq!(gate.given_back.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_lost_lease_stops_the_embed() {
    let lose = Cancel::new();
    let gate = Script {
        lose: Some(lose.clone()),
        ..Script::default()
    };
    let started = Arc::new(tokio::sync::Notify::new());
    let (signal, wait) = (Arc::clone(&started), Arc::clone(&started));
    let embed = async move {
        signal.notify_one();
        // An embed that would never answer: only the lost lease ends it.
        std::future::pending::<Result<Vec<f32>, String>>().await
    };
    let run = tokio::spawn({
        let gate = Arc::new(gate);
        let g = Arc::clone(&gate);
        async move { (admitted(&*g, "qa-embed", embed).await, gate) }
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), wait.notified())
        .await
        .expect("the embed started");
    lose.cancel();
    let (got, gate) = tokio::time::timeout(std::time::Duration::from_secs(5), run)
        .await
        .expect("the lost lease ended the embed")
        .unwrap();
    assert_eq!(got, Err(LOST.to_owned()));
    assert_eq!(gate.given_back.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_lease_lost_before_the_embed_answers_wins() {
    // `biased`: a lease already lost is seen first, even when the embed is ready at once.
    let lose = Cancel::new();
    lose.cancel();
    let gate = Script {
        lose: Some(lose),
        ..Script::default()
    };
    let got = admitted(&gate, "qa-embed", async { Ok::<_, String>(vec![1.0_f32]) }).await;
    assert_eq!(got, Err(LOST.to_owned()));
    assert_eq!(gate.given_back.load(Ordering::SeqCst), 1);
}

#[test]
fn paired_only_with_this_starts_current_snapshot() {
    use serde_json::json;
    let now = 1_800_000_000_000.0;
    let snap = |start: &str, at: f64| {
        json!({"protocol": "rust-embedding-worker-v1", "start": start, "at": at,
               "service": {"managed": true, "enabled": true}, "serviceAt": at,
               "ownershipStatus": "confirmed"})
    };
    let set = |snapshot: &mut serde_json::Value, key: &str, value: serde_json::Value| {
        snapshot
            .as_object_mut()
            .unwrap()
            .insert(key.to_owned(), value);
    };
    assert!(paired(
        Some(&snap("qa-start", now - 500.0)),
        "qa-start",
        now
    ));
    assert!(paired(
        Some(&snap("qa-start", now - 15_000.0)),
        "qa-start",
        now
    ));
    assert!(
        !paired(Some(&snap("qa-start", now - 15_001.0)), "qa-start", now),
        "stale"
    );
    assert!(
        !paired(Some(&snap("qa-start", now + 1.0)), "qa-start", now),
        "from the future"
    );
    assert!(
        !paired(Some(&snap("qa-other", now)), "qa-start", now),
        "another start"
    );
    assert!(!paired(Some(&snap("", now)), "", now), "no start id");
    let mut old = snap("qa-start", now);
    set(&mut old, "protocol", json!("rust-embedding-worker-v0"));
    assert!(!paired(Some(&old), "qa-start", now), "another protocol");
    assert!(!paired(None, "qa-start", now), "no file");
    let mut unconfirmed = snap("qa-start", now);
    set(
        &mut unconfirmed,
        "ownershipStatus",
        json!("ownership unconfirmed since 1799999990000"),
    );
    assert!(
        !paired(Some(&unconfirmed), "qa-start", now),
        "ownership unconfirmed"
    );
    unconfirmed
        .as_object_mut()
        .unwrap()
        .remove("ownershipStatus");
    assert!(
        !paired(Some(&unconfirmed), "qa-start", now),
        "before the first proof"
    );
}

#[tokio::test]
async fn paired_now_reads_the_workers_file() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let now = 1_800_000_000_000.0;
    assert!(!paired_now(dir.path(), "qa-start", now).await, "no file");
    std::fs::write(dir.path().join("embedding-worker-status.json"), "{damaged").unwrap();
    assert!(!paired_now(dir.path(), "qa-start", now).await, "unreadable");
    std::fs::write(
        dir.path().join("embedding-worker-status.json"),
        json!({"protocol": "rust-embedding-worker-v1", "start": "qa-start", "at": now - 1.0,
               "ownershipStatus": "confirmed"})
        .to_string(),
    )
    .unwrap();
    assert!(paired_now(dir.path(), "qa-start", now).await);
}
