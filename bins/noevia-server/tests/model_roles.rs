//! sbstndalton/noevia#3516 (the noevia-rs port of monorepo #3544), review finding 1: the
//! assignments are read source by source and united. One that cannot be read never drops the names
//! the others gave. Synthetic data only.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use noevia_server::config::Config;
use noevia_server::model_roles::Assigned;
use noevia_server::App;
use std::collections::HashMap;

fn app(data: &std::path::Path, extra: &[(&str, &str)]) -> std::sync::Arc<App> {
    let mut env: HashMap<String, String> = [("UI_DATA_DIR", data.display().to_string())]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
    for (k, v) in extra {
        env.insert((*k).to_owned(), (*v).to_owned());
    }
    App::new(Config::from_lookup(|k| env.get(k).cloned()).unwrap())
}

/// The settings store is unreadable (there is no database in the data directory): the model named
/// only in `embedding-config.json`, the embedding and decision environments and the reranker seed
/// environment are still assigned. Before the fix the whole set fell back to the embedding
/// environment alone, and the config file's model became a chat model.
#[test]
fn an_unreadable_store_never_drops_the_other_sources() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(
        d.path().join("embedding-config.json"),
        r#"{"active":{"model":"syn-cfg-active"},"next":{"model":" syn-cfg-next "},"previous":{"model":"default"}}"#,
    )
    .unwrap();
    let app = app(
        d.path(),
        &[
            ("EMBEDDING_MODEL", "syn-env-embed"),
            ("NOEVIA_FEATURE_RAG_RERANK", "1"),
            ("RERANK_MODEL", "syn-env-rerank"),
        ],
    );
    let assigned = Assigned::read(&app);
    for name in [
        "syn-cfg-active",
        "syn-cfg-next",
        "syn-env-embed",
        "syn-env-rerank",
    ] {
        assert!(assigned.is_non_chat(name), "{name}");
    }
    assert!(!assigned.is_non_chat("default"));
    assert!(!assigned.is_non_chat("syn-chat"));
}
