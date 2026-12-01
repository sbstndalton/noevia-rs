//! noevia#3551 part 2: a model whose projector cannot fit is refused BEFORE any gate lease is taken, so the
//! gate never unloads the resident model for a load that cannot succeed. `POST /api/models/load` over a scripted
//! router and gate on ephemeral ports (never a live port); synthetic QA-named files only.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]
mod maint_support;
use maint_support::*;
use serde_json::{json, Value};
use std::sync::Arc;

mod gg {
    fn s(t: &str) -> Vec<u8> {
        let mut o = (t.len() as u64).to_le_bytes().to_vec();
        o.extend_from_slice(t.as_bytes());
        o
    }
    fn kv_str(k: &str, v: &str) -> Vec<u8> {
        let mut o = s(k);
        o.extend(8u32.to_le_bytes());
        o.extend(s(v));
        o
    }
    fn kv_u32(k: &str, v: u32) -> Vec<u8> {
        let mut o = s(k);
        o.extend(4u32.to_le_bytes());
        o.extend(v.to_le_bytes());
        o
    }
    fn file(kvs: &[Vec<u8>], infos: &[Vec<u8>]) -> Vec<u8> {
        let mut o = b"GGUF".to_vec();
        o.extend(3u32.to_le_bytes());
        o.extend((infos.len() as u64).to_le_bytes());
        o.extend((kvs.len() as u64).to_le_bytes());
        kvs.iter().for_each(|k| o.extend(k));
        infos.iter().for_each(|i| o.extend(i));
        o
    }
    pub fn text(embd: u32) -> Vec<u8> {
        file(
            &[
                kv_str("general.architecture", "qwen35"),
                kv_u32("qwen35.embedding_length", embd),
            ],
            &[],
        )
    }
    pub fn projector(out: u64) -> Vec<u8> {
        let mut info = s("mm.1.bias");
        info.extend(1u32.to_le_bytes());
        info.extend(out.to_le_bytes());
        info.extend(0u32.to_le_bytes());
        info.extend(0u64.to_le_bytes());
        file(
            &[
                kv_str("general.architecture", "clip"),
                kv_str("clip.projector_type", "qwen3vl_merger"),
            ],
            &[info],
        )
    }
}

fn scripted_core() -> Handler {
    Arc::new(|req: &Req| {
        let t = req.target.as_str();
        if t == "/internal/models/facts" {
            return Answer::Reply(
                200,
                json!({"sidecarNames": [], "sidecarLoaded": [], "scan": []}).to_string(),
            );
        }
        if t == "/internal/model-maintenance/load-refusal" {
            return Answer::Reply(200, r#"{"refusal":null}"#.into());
        }
        if t.starts_with("/internal/") {
            return Answer::Reply(200, r#"{"ok":true}"#.into());
        }
        Answer::Reply(200, "{}".into())
    })
}

/// A router + gate: `resident` is loaded, every preset is unloaded until `/models/load`, which loads it.
fn scripted_router(names: Vec<(String, Vec<String>)>, resident: &'static str) -> Handler {
    let loaded = Arc::new(std::sync::Mutex::new(vec![resident.to_owned()]));
    Arc::new(move |req: &Req| {
        let t = req.target.as_str();
        if t == "/gate/v1/leases" && req.method == "POST" {
            return Answer::Events(
                std::time::Duration::ZERO,
                "event: granted\ndata: {\"lease\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"}\n\n"
                    .to_owned(),
            );
        }
        if t.starts_with("/gate/v1/leases/") && req.method == "DELETE" {
            return Answer::Reply(204, String::new());
        }
        if t.starts_with("/gate/v1/") {
            return Answer::Reply(404, "{}".into());
        }
        if req.method == "GET" && (t == "/v1/models" || t == "/models") {
            let on = loaded.lock().unwrap().clone();
            let rows: Vec<Value> = names
                .iter()
                .map(|(n, args)| {
                    let v = if on.contains(n) { "loaded" } else { "unloaded" };
                    json!({"id": n, "source": "preset", "status": {"value": v, "args": args}})
                })
                .collect();
            return Answer::Reply(200, json!({"data": rows}).to_string());
        }
        if req.method == "POST" && t == "/models/load" {
            let b: Value = serde_json::from_str(&req.body).unwrap();
            let mut on = loaded.lock().unwrap();
            on.clear();
            on.push(b["model"].as_str().unwrap().to_owned());
            return Answer::Reply(200, "{}".into());
        }
        if req.method == "POST" && t == "/models/unload" {
            loaded.lock().unwrap().clear();
            return Answer::Reply(200, "{}".into());
        }
        Answer::Reply(404, "{}".into())
    })
}

struct Ran {
    status: u16,
    body: Value,
    gate_leases: usize,
    loads: usize,
    unloads: usize,
}

/// Load `target` while `qa-resident` is resident; `mmproj` is the preset line of the target (None: no projector).
async fn load_with(mmproj: Option<&str>, target: &str) -> Ran {
    load_with_args(mmproj, target, &[]).await
}

async fn load_with_args(mmproj: Option<&str>, target: &str, extra: &[&str]) -> Ran {
    let d = tempfile::tempdir().unwrap();
    let _db = seed_database(d.path());
    let models = d.path().join("models");
    std::fs::create_dir_all(&models).unwrap();
    std::fs::write(models.join("text.gguf"), gg::text(2560)).unwrap();
    std::fs::write(models.join("bad.gguf"), gg::projector(2048)).unwrap();
    std::fs::write(models.join("good.gguf"), gg::projector(2560)).unwrap();
    let ini = d.path().join("models.ini");
    let line = mmproj
        .map(|m| format!("mmproj = {m}\n"))
        .unwrap_or_default();
    std::fs::write(
        &ini,
        format!(
            "version = 1\n[qa-resident]\nmodel = /models/text.gguf\n[qa-vision]\nmodel = /models/text.gguf\n{line}"
        ),
    )
    .unwrap();
    let args = |name: &str| -> Vec<String> {
        if name == "qa-vision" {
            let mut a = vec!["--model".to_owned(), "/models/text.gguf".to_owned()];
            if let Some(m) = mmproj {
                a.extend(["--mmproj".to_owned(), m.to_owned()]);
            }
            a.extend(extra.iter().map(|e| (*e).to_owned()));
            a
        } else {
            vec!["--model".to_owned(), "/models/text.gguf".to_owned()]
        }
    };
    let names = vec![
        ("qa-resident".to_owned(), args("qa-resident")),
        ("qa-vision".to_owned(), args("qa-vision")),
    ];
    let (core, _c) = engine(scripted_core()).await;
    let (router, seen) = engine(scripted_router(names, "qa-resident")).await;
    let env = vec![
        (
            "NOEVIA_LEGACY_UPSTREAM".to_owned(),
            format!("http://127.0.0.1:{core}"),
        ),
        (
            "NOEVIA_PROJECT_STORE_TOKEN".to_owned(),
            "synthetic-store-token-0123456789abcdef".to_owned(),
        ),
        (
            "NOEVIA_FEATURE_NATIVE_CLIENT_AUTH".to_owned(),
            "1".to_owned(),
        ),
        ("MODEL_MANAGER_KIND".to_owned(), "llamacpp".to_owned()),
        (
            "MODEL_MANAGER_BASE_URL".to_owned(),
            format!("http://127.0.0.1:{router}"),
        ),
        ("LLAMACPP_PRESET_PATH".to_owned(), ini.display().to_string()),
        (
            "LLAMACPP_MODELS_PATH".to_owned(),
            models.display().to_string(),
        ),
    ];
    let (addr, _stop) = start(d.path(), &env).await;
    let (status, _h, body) = call(
        addr,
        "POST",
        "/api/models/load",
        Some(ADMIN),
        json!({"name": target}).to_string().as_bytes(),
    )
    .await;
    let seen = seen.lock().unwrap().clone();
    let count = |method: &str, path: &str| {
        seen.iter()
            .filter(|r| r.method == method && r.target == path)
            .count()
    };
    Ran {
        status,
        body: serde_json::from_str(&body).unwrap_or(Value::Null),
        gate_leases: count("POST", "/gate/v1/leases"),
        loads: count("POST", "/models/load"),
        unloads: count("POST", "/models/unload"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mismatched_projector_is_refused_before_any_lease_or_unload() {
    let r = load_with(Some("/models/bad.gguf"), "qa-vision").await;
    assert_eq!(r.status, 409, "{:?}", r.body);
    assert_eq!(r.body["code"], "model_files_mismatch");
    assert_eq!(r.body["retryable"], false);
    // The gate was never asked, so the resident model was never unloaded, and nothing was loaded.
    assert_eq!(r.gate_leases, 0);
    assert_eq!(r.unloads, 0);
    assert_eq!(r.loads, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fitting_projector_and_no_projector_load_as_before() {
    for mmproj in [Some("/models/good.gguf"), None] {
        let r = load_with(mmproj, "qa-vision").await;
        assert_eq!(r.status, 200, "{mmproj:?}: {:?}", r.body);
        assert_eq!(r.gate_leases, 1, "{mmproj:?}");
        assert_eq!(r.loads, 1, "{mmproj:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_projector_the_front_cannot_see_loads_as_before() {
    // /library is not mounted in the front: Unknown, which never refuses.
    let r = load_with(Some("/library/held-models/x.gguf"), "qa-vision").await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.gate_leases, 1);
    assert_eq!(r.loads, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_mmproj_loads_text_only_even_with_a_mismatched_projector() {
    // The engine loads text-only under --no-mmproj, so there is nothing to refuse.
    let r = load_with_args(Some("/models/bad.gguf"), "qa-vision", &["--no-mmproj"]).await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.gate_leases, 1);
    assert_eq!(r.loads, 1);
}
