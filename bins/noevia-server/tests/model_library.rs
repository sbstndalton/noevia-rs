//! `LLAMACPP_LIBRARY_PATH`: the model library is read beside the models folder, read-only, so a preset whose
//! `model =` path is `/library/...` is present (not `missingFile`) when its file is in the library.
//! Synthetic temp dirs and loopback stubs only; no model run, no live port.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

#[path = "mcp_support/mod.rs"]
mod support;

use base64::Engine as _;
use serde_json::{json, Value};
use std::{fs, os::unix::fs::symlink, path::Path};
use support::*;

const SIZING_CASES: &str = include_str!("fixtures/model-sizing/cases.json");

/// A sparse file of `len` bytes (nothing is written).
fn sparse(path: &Path, len: u64) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::File::create(path).unwrap().set_len(len).unwrap();
}

/// The recorded sizing fixture's `models/good.gguf` (a valid header), laid at `path`.
fn good_gguf(path: &Path) {
    let cases: Value = serde_json::from_str(SIZING_CASES).unwrap();
    let f = cases["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == "models/good.gguf")
        .unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        path,
        base64::engine::general_purpose::STANDARD
            .decode(f["b64"].as_str().unwrap())
            .unwrap(),
    )
    .unwrap();
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_len(f["size"].as_u64().unwrap())
        .unwrap();
}

fn row(id: &str, file: &str) -> Value {
    json!({"id": id, "source": "preset", "status": {"value": "unloaded", "args": ["-m", file]}})
}

/// What the library holds: a library-only model, one the models folder also lists, a link out, and a `..` out.
fn lay_library(root: &Path) -> std::path::PathBuf {
    let lib = root.join("library");
    sparse(&lib.join("held/lib-only/lib-only.gguf"), 5_100_000_000);
    sparse(&lib.join("held/dup/dup.gguf"), 1_000_000_000);
    let outside = root.join("outside.gguf");
    sparse(&outside, 2_000_000_000);
    symlink(&outside, lib.join("escape.gguf")).unwrap();
    lib
}

const ROUTER_ROWS: [(&str, &str); 7] = [
    ("in-models", "/models/in-models.gguf"),
    ("lib-only", "/library/held/lib-only/lib-only.gguf"),
    ("dup", "/library/held/dup/dup.gguf"),
    ("escape", "/library/escape.gguf"),
    ("dotdot", "/library/../outside.gguf"),
    ("ghost", "/library/nope.gguf"),
    ("plain-gone", "/models/gone.gguf"),
];

/// `GET /api/models/installed` over [`ROUTER_ROWS`], the folder scan listing `in-models` and `dup` (4.5 GB each).
async fn installed(root: &Path, library: Option<&Path>) -> Vec<Value> {
    seed(root);
    let up = upstream().await;
    up.set(|_| reply("500 Internal Server Error", "{}"));
    let loader = upstream().await;
    loader.set(|r| {
        if r.path == "/api/v1/models" {
            return reply(
                "200 OK",
                &json!({"models": [
                    {"modelId": "in-models", "sections": ["in-models"], "bytes": 4_500_000_000u64, "shape": "Q4_K_M"},
                    {"modelId": "dup", "sections": ["dup"], "bytes": 4_500_000_000u64, "shape": "Q4_K_M"}
                ]})
                .to_string(),
            );
        }
        if r.path == "/api/v1/backends" {
            return reply("200 OK", r#"{"backends":[]}"#);
        }
        reply("404 Not Found", "{}")
    });
    let router = upstream().await;
    router.set(|r| {
        if r.path == "/models" {
            let rows: Vec<Value> = ROUTER_ROWS.iter().map(|(id, f)| row(id, f)).collect();
            return reply("200 OK", &json!({ "data": rows }).to_string());
        }
        reply("404 Not Found", "{}")
    });
    let mut env: Vec<(&str, String)> = vec![
        ("NOEVIA_LEGACY_UPSTREAM", up.base()),
        ("NOEVIA_PROJECT_STORE_TOKEN", STORE_TOKEN.into()),
        ("NOEVIA_RUST_MODEL_FACTS", "1".into()),
        ("MODEL_LOADER_URL", loader.base()),
        ("MODEL_MANAGER_KIND", "llamacpp".into()),
        ("MODEL_MANAGER_BASE_URL", router.base()),
    ];
    if let Some(lib) = library {
        env.push(("LLAMACPP_LIBRARY_PATH", lib.display().to_string()));
    }
    let f = front_env(root, true, &env).await;
    let (status, body) = get(f.addr, "/api/models/installed", ADMIN).await;
    assert_eq!(status, 200, "{body}");
    assert!(up.seen().is_empty(), "Node must receive 0 calls");
    body.as_array().unwrap().clone()
}

fn by<'a>(list: &'a [Value], name: &str) -> &'a Value {
    list.iter().find(|m| m["name"] == name).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unset_changes_nothing_and_a_library_path_is_missing() {
    let d = tempfile::tempdir().unwrap();
    lay_library(d.path());
    let list = installed(d.path(), None).await;
    assert_eq!(list.len(), ROUTER_ROWS.len());
    assert!(list.iter().all(|m| m.get("library").is_none()), "{list:?}");
    assert_eq!(by(&list, "in-models")["missingFile"], false);
    assert_eq!(by(&list, "dup")["missingFile"], false);
    for gone in ["lib-only", "escape", "dotdot", "ghost", "plain-gone"] {
        let m = by(&list, gone);
        assert_eq!(m["missingFile"], true, "{gone}");
        assert_eq!(m["status"], "missing", "{gone}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_library_only_model_is_present_and_a_duplicate_is_listed_once() {
    let d = tempfile::tempdir().unwrap();
    let lib = lay_library(d.path());
    let list = installed(d.path(), Some(&lib)).await;
    assert_eq!(list.len(), ROUTER_ROWS.len(), "one row per model: {list:?}");
    let names: std::collections::HashSet<&str> =
        list.iter().map(|m| m["name"].as_str().unwrap()).collect();
    assert_eq!(names.len(), list.len());

    let only = by(&list, "lib-only");
    assert_eq!(only["missingFile"], false, "{only}");
    assert_eq!(only["status"], "unloaded");
    assert_eq!(only["failed"], false);
    assert_eq!(only["sizeGB"], 5.1);
    assert_eq!(only["library"], true);
    assert_eq!(only["source"], "preset");

    // The models folder's scan wins for a model it lists: its size, no library mark.
    let dup = by(&list, "dup");
    assert_eq!(dup["missingFile"], false);
    assert_eq!(dup["sizeGB"], 4.5);
    assert!(dup.get("library").is_none(), "{dup}");

    let plain = by(&list, "in-models");
    assert_eq!(plain["sizeGB"], 4.5);
    assert!(plain.get("library").is_none());
    assert_eq!(by(&list, "plain-gone")["missingFile"], true);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_link_out_of_the_library_and_a_dotdot_are_refused() {
    let d = tempfile::tempdir().unwrap();
    let lib = lay_library(d.path());
    let list = installed(d.path(), Some(&lib)).await;
    for refused in ["escape", "dotdot", "ghost"] {
        let m = by(&list, refused);
        assert_eq!(m["missingFile"], true, "{refused}: {m}");
        assert_eq!(m["status"], "missing", "{refused}");
        assert!(m.get("library").is_none(), "{refused}");
        assert_eq!(m["sizeGB"], Value::Null, "{refused}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_empty_or_unreadable_library_answers_exactly_what_unset_answers() {
    let unset = {
        let d = tempfile::tempdir().unwrap();
        lay_library(d.path());
        installed(d.path(), None).await
    };

    // A library with no files in it.
    let d = tempfile::tempdir().unwrap();
    lay_library(d.path());
    let empty = d.path().join("empty-library");
    fs::create_dir_all(&empty).unwrap();
    assert_eq!(
        serde_json::to_string(&installed(d.path(), Some(&empty)).await).unwrap(),
        serde_json::to_string(&unset).unwrap()
    );

    // A library that is not there.
    let d = tempfile::tempdir().unwrap();
    lay_library(d.path());
    let absent = d.path().join("not-mounted");
    assert_eq!(
        serde_json::to_string(&installed(d.path(), Some(&absent)).await).unwrap(),
        serde_json::to_string(&unset).unwrap()
    );

    // A library the server may not read (skipped where permissions are not enforced, as for root).
    let d = tempfile::tempdir().unwrap();
    let lib = lay_library(d.path());
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&lib, fs::Permissions::from_mode(0o000)).unwrap();
    let enforced = fs::read_dir(&lib).is_err();
    let got = installed(d.path(), Some(&lib)).await;
    fs::set_permissions(&lib, fs::Permissions::from_mode(0o755)).unwrap();
    if enforced {
        assert_eq!(
            serde_json::to_string(&got).unwrap(),
            serde_json::to_string(&unset).unwrap()
        );
        assert_eq!(by(&got, "in-models")["sizeGB"], 4.5);
    }
}

/// The inference budget's table leaves out a model whose file is gone: a library-only model stays in it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_budget_table_keeps_a_library_only_model() {
    async fn names(with_library: bool) -> Vec<String> {
        let d = tempfile::tempdir().unwrap();
        seed(d.path());
        good_gguf(&d.path().join("models/good.gguf"));
        let lib = d.path().join("library");
        good_gguf(&lib.join("libm.gguf"));
        fs::write(
            d.path().join("models.ini"),
            "version = 1\n[good]\nmodel = /models/good.gguf\nctx-size = 16384\n[libm]\nmodel = /library/libm.gguf\nctx-size = 16384\n[libgone]\nmodel = /library/nope.gguf\n",
        )
        .unwrap();
        let up = upstream().await;
        up.set(|_| reply("503 Service Unavailable", r#"{"error":"node is off"}"#));
        let loader = upstream().await;
        loader.set(|r| {
            if r.path == "/api/v1/models" {
                return reply(
                    "200 OK",
                    &json!({"models": [{"modelId": "good", "sections": ["good"], "bytes": 4_831_838_208u64, "shape": {"arch": "llama"}}]})
                        .to_string(),
                );
            }
            if r.path == "/api/v1/backends" {
                return reply("200 OK", r#"{"backends":[]}"#);
            }
            reply("404 Not Found", "{}")
        });
        let router = upstream().await;
        router.set(|r| {
            if r.path == "/models" {
                let rows = [
                    row("good", "/models/good.gguf"),
                    row("libm", "/library/libm.gguf"),
                    row("libgone", "/library/nope.gguf"),
                ];
                return reply("200 OK", &json!({ "data": rows }).to_string());
            }
            reply("404 Not Found", "{}")
        });
        let mut env: Vec<(&str, String)> = vec![
            ("NOEVIA_LEGACY_UPSTREAM", up.base()),
            ("NOEVIA_PROJECT_STORE_TOKEN", STORE_TOKEN.into()),
            ("NOEVIA_RUST_INFERENCE_BUDGET", "1".into()),
            ("INFERENCE_MEMORY_BUDGET_GIB", "10".into()),
            ("MODEL_LOADER_URL", loader.base()),
            (
                "MODEL_LOADER_TOKEN",
                "synthetic-loader-token-0123456789".into(),
            ),
            ("MODEL_MANAGER_KIND", "llamacpp".into()),
            ("MODEL_MANAGER_BASE_URL", router.base()),
            (
                "LLAMACPP_PRESET_PATH",
                d.path().join("models.ini").display().to_string(),
            ),
            (
                "LLAMACPP_MODELS_PATH",
                d.path().join("models").display().to_string(),
            ),
        ];
        if with_library {
            env.push(("LLAMACPP_LIBRARY_PATH", lib.display().to_string()));
        }
        let f = front_env(d.path(), true, &env).await;
        let (status, body) = get(f.addr, "/api/models/inference-budget", ADMIN).await;
        assert_eq!(status, 200, "{body}");
        body["models"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m["model"].as_str().map(str::to_owned))
            .collect()
    }

    let with = names(true).await;
    assert!(with.contains(&"good".to_owned()), "{with:?}");
    assert!(
        with.contains(&"libm".to_owned()),
        "a library-only model stays in the table: {with:?}"
    );
    assert!(!with.contains(&"libgone".to_owned()), "{with:?}");
    let without = names(false).await;
    assert!(!without.contains(&"libm".to_owned()), "{without:?}");
}
