//! sbstndalton/noevia#2976 part 2: with NOEVIA_RUST_APPROVAL_REVOKE set, a chat or project delete's approval
//! revocation completes without Node; unset, it still needs Node's acknowledgement and answers "pending"
//! while Node is stopped. Synthetic users and chats only; the dead peer is an unbound loopback port.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use noevia_server::config::Config;
use std::collections::HashMap;
use std::sync::Arc;

async fn app(switch: Option<&str>) -> Arc<noevia_server::App> {
    // Bind then drop: a port nothing listens on, as with Node stopped.
    let dead = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = dead.local_addr().unwrap();
    drop(dead);
    let dir = tempfile::tempdir().unwrap();
    let mut env: HashMap<&str, String> = HashMap::new();
    env.insert("NOEVIA_LEGACY_UPSTREAM", format!("http://{addr}"));
    env.insert("NOEVIA_PROJECT_STORE_TOKEN", "synthetic-store-token".into());
    env.insert("UI_PORT", "1".into());
    env.insert("UI_DATA_DIR", dir.path().display().to_string());
    env.insert(
        "NOEVIA_WEB_DIST",
        dir.path().join("dist").display().to_string(),
    );
    env.insert("PUBLIC_ORIGIN", "http://127.0.0.1:18021".into());
    env.insert("NOEVIA_START_ID", "0123456789abcdef0123456789abcdef".into());
    if let Some(v) = switch {
        env.insert("NOEVIA_RUST_APPROVAL_REVOKE", v.into());
    }
    noevia_server::App::new(Config::from_lookup(|k| env.get(k).cloned()).unwrap())
}

#[tokio::test]
async fn approval_revoke_unset_needs_node() {
    let a = app(None).await;
    assert!(a.revoke_approvals("qa-owner", "qa-c1").await.is_err());
    assert!(a
        .revoke_deleted_chat_approvals("qa-owner", "qa-c1")
        .await
        .is_err());
    assert!(a
        .revoke_project_approvals("qa-owner", "qa-p")
        .await
        .is_err());
}

#[tokio::test]
async fn approval_revoke_native_completes_without_node() {
    for v in ["1", "true"] {
        let a = app(Some(v)).await;
        // Nothing to revoke (the recorded case): not an error, and false / zero.
        assert_eq!(
            a.revoke_deleted_chat_approvals("qa-owner", "qa-c1")
                .await
                .ok(),
            Some(false)
        );
        assert_eq!(
            a.revoke_project_approvals("qa-owner", "qa-p").await.ok(),
            Some(0)
        );
        // A foreign account's id never errors either.
        assert_eq!(
            a.revoke_deleted_chat_approvals("qa-other", "qa-c1")
                .await
                .ok(),
            Some(false)
        );
        // A move or standalone revoke is not a delete: it still needs Node (review of 8d74247b).
        assert!(a.revoke_approvals("qa-owner", "qa-c1").await.is_err());
    }
}

#[tokio::test]
async fn approval_revoke_other_values_keep_node() {
    let a = app(Some("0")).await;
    assert!(a
        .revoke_deleted_chat_approvals("qa-owner", "qa-c1")
        .await
        .is_err());
}
