//! Review of #3525 (B1), switch ON (`NOEVIA_RUST_DECISION_STATE=1`, Rust decision state): a
//! Settings save rewrites the old TypeSafe id `kev-0.8b` to `typesafe`. The outgoing TypeSafe
//! request must still name the model the old setting sent while the deployment names the old id,
//! and an explicit served-model setting still wins. With nothing to resolve the body carries
//! `"model": null` and a startup/save warning names the missing setting. The switch-OFF (Node)
//! half is core/server/decision-resave-served-model-2026-12-01.test.cjs. Every key is synthetic.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]
use js_json::JValue;
use noevia_server::chat_decision_native as native;
use noevia_server::decision_settings_routes::Deployment;
use noevia_server::decision_state::{DecisionEnv, DecisionState};
use server_store::{rusqlite::Connection, Store};
use std::sync::{Arc, Mutex};

const LEGACY_SERVED: &str = "ollaya.dev/library/kev:0.8b";

async fn stub() -> (String, Arc<Mutex<Vec<String>>>) {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let s = Arc::clone(&seen);
    let app = axum::Router::new().fallback(move |req: axum::extract::Request| {
        let s = Arc::clone(&s);
        async move {
            let bytes = axum::body::to_bytes(req.into_body(), 1 << 20)
                .await
                .unwrap();
            s.lock()
                .unwrap()
                .push(String::from_utf8(bytes.to_vec()).unwrap());
            axum::response::Response::builder()
                .status(200)
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    r#"{"answers":{"d":{"probabilities":{"a":0.8,"b":0.2}}}}"#,
                ))
                .unwrap()
        }
    });
    tokio::spawn(async move { axum::serve(listener, app).await });
    (format!("http://127.0.0.1:{port}"), seen)
}

/// The body the TypeSafe server receives after Settings saved `typesafe` over `url`.
async fn sent_after_resave(env: &[(&str, &str)]) -> serde_json::Value {
    let (url, seen) = stub().await;
    let dir = tempfile::tempdir().unwrap();
    let db = Connection::open(dir.path().join("cowork.db")).unwrap();
    db.execute_batch(include_str!(
        "../../../crates/server-store/tests/fixtures/node-schema.sql"
    ))
    .unwrap();
    db.execute(
        "INSERT INTO settings(key,value) VALUES('decision:configuration',?1)",
        [format!(
            r#"{{"url":"{url}","timeoutMs":3000,"model":"typesafe"}}"#
        )],
    )
    .unwrap();
    drop(db);
    let store = Store::open(dir.path()).unwrap();
    let env: Vec<(String, String)> = env
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.replace("{url}", &url)))
        .collect();
    let state = DecisionState::new(DecisionEnv::from_lookup(&|k| {
        env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone())
    }));
    let backend = store.read(|r| state.backend(r)).unwrap().unwrap();
    assert_eq!(backend.model, "typesafe");
    let option = |id: &str| JValue::obj([("id", JValue::from(id)), ("label", JValue::from(id))]);
    let request = JValue::obj([
        ("question", JValue::from("QA synthetic: which?")),
        (
            "context",
            JValue::obj([("stateText", JValue::from("QA synthetic"))]),
        ),
        ("options", JValue::Arr(vec![option("a"), option("b")])),
        (
            "constraints",
            JValue::obj([("deadlineMs", JValue::Num(3000.0))]),
        ),
    ]);
    let _ = native::system_one_decide(&backend, &request).await;
    let body = seen
        .lock()
        .unwrap()
        .last()
        .cloned()
        .expect("a request went out");
    serde_json::from_str(&body).unwrap()
}

#[tokio::test]
async fn a_resave_keeps_the_old_served_model_while_the_deployment_names_the_old_id() {
    let body = sent_after_resave(&[
        ("COWORK_DECISION_URL", "{url}"),
        ("COWORK_DECISION_MODEL", "kev-0.8b"),
    ])
    .await;
    assert_eq!(body["model"], LEGACY_SERVED, "{body}");
}

#[tokio::test]
async fn an_explicit_served_model_still_wins_after_a_resave() {
    let body = sent_after_resave(&[
        ("COWORK_DECISION_URL", "{url}"),
        ("COWORK_DECISION_MODEL", "kev-0.8b"),
        ("NOEVIA_DECISION_SERVED_MODEL", "syn/served"),
    ])
    .await;
    assert_eq!(body["model"], "syn/served", "{body}");
}

#[tokio::test]
async fn with_nothing_to_resolve_the_body_has_no_model_and_a_warning_says_so() {
    let env = [
        ("COWORK_DECISION_URL", "{url}"),
        ("COWORK_DECISION_MODEL", "typesafe"),
    ];
    let body = sent_after_resave(&env).await;
    assert_eq!(body["model"], serde_json::Value::Null, "{body}");
    let get = |k: &str| match k {
        "COWORK_DECISION_URL" => Some("http://10.1.0.5:8040".to_owned()),
        "COWORK_DECISION_MODEL" => Some("typesafe".to_owned()),
        _ => None,
    };
    let d = Deployment::from_lookup(&get);
    assert!(d
        .served_model_warning("")
        .unwrap()
        .contains("NOEVIA_DECISION_SERVED_MODEL"));
    // A save of `typesafe` warns the same way; a save of the system-one profile does not.
    assert!(d.served_model_warning("typesafe").is_some());
    assert!(d.served_model_warning("system-one").is_none());
    // The deployment's old id resolves a served model: no warning, before or after a save.
    let old = |k: &str| match k {
        "COWORK_DECISION_MODEL" => Some("kev-0.8b".to_owned()),
        k => get(k),
    };
    let d = Deployment::from_lookup(&old);
    assert_eq!(d.served_model.as_deref(), Some(LEGACY_SERVED));
    assert!(d.served_model_warning("").is_none());
    assert!(d.served_model_warning("typesafe").is_none());
}
