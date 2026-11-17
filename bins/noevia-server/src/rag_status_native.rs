//! `NOEVIA_RUST_EMBED_OWNER=1` (read once; unset or any other value = today): the front publishes
//! `rag-status.json` itself, with the retrieval state core's `rust-health.cjs` / `published-snapshot.cjs`
//! publish, so `GET /api/health` stops saying retrieval is unavailable once Node is gone. The embedding
//! worker's ownership proof is the same switch (`embedding_worker::http::Http::with_native_owner`).
//!
//! Faithful to core: the file's shape and atomic write (`writeSnapshot`), the interval (`intervalFrom`,
//! `RAG_STATUS_PUBLISH_MS`, default 10 s), the four words (`ragState`), demand-driven publishing (only
//! while the front's demand marker is under a minute old), the build deadline of two intervals, and
//! `rag.cjs` `retrievalStatus` (embedding switch off, then a cached 45 s probe of the active target:
//! an embedding of a fixed synthetic string at a dedicated address, else the router's served list).
//! Not carried over: the router's maintenance hold (core reports the last probe while a human tunes the
//! model; the native probe is a plain `GET /v1/models`, which holds nothing) and the republish 50 ms
//! after an administrator's embedding change (the next tick shows it).
use crate::snapshot::{live, marker_age, DEMAND_FILE};
use embedding_worker::{http::Http, runtime, service::same_address, Config, Target};
use prompt_framing::embedding_input::{self, Kind, Profile};
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const SWITCH: &str = "NOEVIA_RUST_EMBED_OWNER";
pub const SNAPSHOT_FILE: &str = "rag-status.json";
pub const KIND: &str = "rag-status";
pub const DEFAULT_EVERY_MS: i64 = 10_000;
const PROBE_TEXT: &str = "noevia health probe";
const PROBE_TIMEOUT: Duration = Duration::from_millis(2500);
const PROBE_TTL: Duration = Duration::from_millis(45_000);
const DEMAND_POLL: Duration = Duration::from_secs(1);

/// Whether the switch is on (exactly `1`).
pub fn switch_on(get: &impl Fn(&str) -> Option<String>) -> bool {
    get(SWITCH).as_deref() == Some("1")
}

/// core `intervalFrom(value, fallback, 1000, 300000)`: `Number.parseInt`, so a leading integer counts.
pub fn interval_from(value: Option<&str>, fallback: i64) -> i64 {
    let t = value.unwrap_or_default().trim_start();
    let (sign, digits) = match t.strip_prefix('-') {
        Some(rest) => (-1, rest),
        None => (1, t.strip_prefix('+').unwrap_or(t)),
    };
    let end = digits
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(digits.len());
    match digits.get(..end).and_then(|d| d.parse::<i64>().ok()) {
        Some(n) if (1_000..=300_000).contains(&(sign * n)) => sign * n,
        _ => fallback,
    }
}

/// core `ragState`'s word check: one of the four, anything else is "unavailable".
pub fn word(w: &str) -> &'static str {
    match w {
        "available" => "available",
        "degraded" => "degraded",
        "off" => "off",
        _ => "unavailable",
    }
}

/// The file's text, as core's `writeSnapshot` renders it (header first, then the state).
pub fn snapshot_text(every_ms: i64, rag_available: bool, retrieval: &str, now_ms: i64) -> String {
    format!(
        "{{\"version\":1,\"kind\":\"{KIND}\",\"writtenAt\":{now_ms},\"everyMs\":{every_ms},\"ragAvailable\":{rag_available},\"retrieval\":\"{}\"}}",
        word(retrieval)
    )
}

/// Atomic write, as core: a temporary file in the same directory (mode 0600, exclusive), fsynced,
/// renamed over the old one, the directory fsynced. The old file stays when this fails.
pub fn write_snapshot(file: &Path, text: &str) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let dir = file.parent().unwrap_or_else(|| Path::new("."));
    let tmp = file.with_extension(format!("json.{}.{:08x}.tmp", std::process::id(), nonce()));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let done = f.write_all(text.as_bytes()).and_then(|()| f.sync_all());
    drop(f);
    let done = done.and_then(|()| std::fs::rename(&tmp, file));
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done?;
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

fn nonce() -> u32 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos())
}

pub fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

/// `retrievalStatus`'s cache: the last real probe's word and when it was taken.
#[derive(Default)]
pub struct Cache(Mutex<Option<(bool, Instant)>>);

/// core `retrievalStatus` for an installed index: "off" while the embedding service is switched off,
/// else the probe's word, cached for 45 s. `probe` runs only on a miss.
pub async fn retrieval_status<F: Future<Output = bool>>(
    cache: &Cache,
    off: bool,
    probe: impl FnOnce() -> F,
) -> &'static str {
    if off {
        return "off";
    }
    let hit = cache
        .0
        .lock()
        .ok()
        .and_then(|c| *c)
        .filter(|(_, at)| at.elapsed() < PROBE_TTL);
    let ok = match hit {
        Some((ok, _)) => ok,
        None => {
            let ok = probe().await;
            if let Ok(mut c) = cache.0.lock() {
                *c = Some((ok, Instant::now()));
            }
            ok
        }
    };
    if ok {
        "available"
    } else {
        "degraded"
    }
}

/// core `embeddingOff`: the service is managed, switched off, and is the target's address (or the
/// target has none).
pub fn embedding_off(
    service: Option<&serde_json::Value>,
    service_url: Option<&str>,
    target: &Target,
) -> bool {
    let Some(service) = service.filter(|s| !s.is_null()) else {
        return false;
    };
    if service.get("enabled") == Some(&serde_json::Value::Bool(true)) {
        return false;
    }
    match target.base_url.as_deref().filter(|b| !b.is_empty()) {
        None => true,
        Some(base) => service_url
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .is_some_and(|u| same_address(Some(base), Some(u))),
    }
}

/// core `probeEmbeddingEndpoint`, bounded to 2.5 s: an unknown profile is degraded; a dedicated
/// address must embed the fixed probe string; otherwise the router must list the model.
pub async fn probe(http: &Http, target: &Target) -> bool {
    let Ok(profile) = Profile::try_from(target.profile.as_str()) else {
        return false;
    };
    let run = async {
        if target.base_url.as_deref().is_some_and(|b| !b.is_empty()) {
            let framed = embedding_input::frame(
                profile,
                Kind::Query,
                &prompt_framing::js::units(PROBE_TEXT),
                None,
            );
            http.embed_query(target, &framed).await.is_ok()
        } else {
            http.served(target)
                .await
                .is_ok_and(|ids| ids.contains(&target.model))
        }
    };
    tokio::time::timeout(PROBE_TIMEOUT, run)
        .await
        .unwrap_or(false)
}

/// What the publisher reads each build.
pub struct Sources {
    pub root: PathBuf,
    pub seed: Config,
    pub http: Http,
    pub service_url: Option<String>,
}

/// One build: `(ragAvailable, retrieval)`. The index dependencies are the sqlite-vec loader the
/// worker already registered, so a front that got here has them; an unreadable configuration is
/// degraded, as core's unknown profile is.
async fn build(src: &Arc<Sources>, cache: &Cache) -> (bool, &'static str) {
    let s = Arc::clone(src);
    let read = tokio::task::spawn_blocking(move || {
        let config = runtime::load_config(&s.root, &s.seed);
        let status: Option<serde_json::Value> =
            std::fs::read(s.root.join("embedding-worker-status.json"))
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok());
        (config, status.and_then(|v| v.get("service").cloned()))
    })
    .await;
    let Ok((Ok(config), service)) = read else {
        return (true, "degraded");
    };
    let target = config.active;
    let off = embedding_off(service.as_ref(), src.service_url.as_deref(), &target);
    let http = src.http.clone();
    (
        true,
        retrieval_status(cache, off, || async move { probe(&http, &target).await }).await,
    )
}

/// Publishes while the front's demand marker is live, every `every_ms`; an idle installation never
/// probes the embedder. A build that takes more than two intervals writes nothing.
pub fn start(src: Sources, get: &impl Fn(&str) -> Option<String>) -> tokio::task::JoinHandle<()> {
    let every_ms = interval_from(get("RAG_STATUS_PUBLISH_MS").as_deref(), DEFAULT_EVERY_MS);
    let every = Duration::from_millis(u64::try_from(every_ms).unwrap_or(10_000));
    let file = src.root.join(SNAPSHOT_FILE);
    let marker = src.root.join(DEMAND_FILE);
    let src = Arc::new(src);
    tokio::spawn(async move {
        let cache = Cache::default();
        let mut last: Option<Instant> = None;
        loop {
            if live(marker_age(&marker, now_ms())) {
                if last.is_none_or(|at| at.elapsed() >= every) {
                    last = Some(Instant::now());
                    if let Ok((rag, word)) =
                        tokio::time::timeout(every * 2, build(&src, &cache)).await
                    {
                        let text = snapshot_text(every_ms, rag, word, now_ms());
                        if let Err(e) = write_snapshot(&file, &text) {
                            eprintln!("[rag-status] could not publish: {e}");
                        }
                    }
                }
            } else {
                last = None;
            }
            tokio::time::sleep(DEMAND_POLL).await;
        }
    })
}
