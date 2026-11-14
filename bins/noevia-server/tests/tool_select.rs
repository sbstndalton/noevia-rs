//! The toolbox and skill pickers' operations (council p18-4, tool_select.rs) on the real front's internal store
//! listener: with `NOEVIA_RUST_TOOL_SELECT` unset (this test binary never sets it) both are 404s after the
//! store secret, so Node keeps picking itself; a wrong secret is a 401 first, as for every operation.
#![cfg(feature = "rust-storage-reads")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]
mod mcp_support;

use mcp_support::*;

const TOOLS: &str = r#"{"selected":["files","calendar"],"message":"open the file"}"#;
const SKILLS: &str =
    r#"{"skills":[{"file":"a.md","name":"a","description":"d","content":"c"}],"message":"m"}"#;

#[tokio::test]
async fn both_operations_are_404s_while_the_switch_is_unset() {
    let d = tempfile::tempdir().unwrap();
    seed(d.path());
    let f = front_env(d.path(), true, &[]).await;
    for (op, body) in [("tool-select", TOOLS), ("skill-select", SKILLS)] {
        let (st, _) = store(f.store, op, STORE_TOKEN, body).await;
        assert_eq!(st, 404, "{op}");
        // Malformed bodies change nothing: the switch is read first.
        let (st, _) = store(f.store, op, STORE_TOKEN, "not json").await;
        assert_eq!(st, 404, "{op}");
        let (st, _) = store(f.store, op, "wrong-token-wrong-token-wrong-token", body).await;
        assert_eq!(st, 401, "{op}");
    }
}
