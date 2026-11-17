//! The front's host for the seal-on-load migration of a plaintext provider key (crates/
//! provider-key-seal; core workspace.cjs `sealLegacyProviders`).
//!
//! Two doors, both inert on main:
//!
//! - the internal store op `POST /v1/providers/seal-legacy { user }` ([`seal_op`], project_store.rs),
//!   built only with the cargo feature `rust-provider-key-seal` (not a default feature) and
//!   advertised as the capability of the same name. A paired core (council/p17/opus-3.md CONTINUE)
//!   asks it in place of its own compare-and-swap write when its load finds a plaintext key, so the
//!   front stays the only writer of `providers.json`. Without the feature the op answers 404;
//! - [`maybe_seal`], a front-side trigger behind `NOEVIA_RUST_PROVIDER_KEY_SEAL=1` (default off),
//!   which nothing calls yet.
//!
//! With the feature and that switch, the internal store also refuses Node's own `providers.json`
//! write ([`refuses_node_write`]); the same switch turns core onto the op (core index.cjs
//! `frontKeySeal`), and a core whose op call meets a 404 front keeps its own write.
//!
//! While neither is called, core keeps sealing through the store.
//!
//! The front holds the file's own lock (server-projects `provider_rows::update_user`), so one
//! attempt is enough: no compare-and-swap, no conflict. The rows are sealed in place with
//! [`provider_key_seal::seal_rows`] under the current key (`enc:v1:`, never bound to an account,
//! as core's `secrets.encrypt(value)`); a file that is not rows is never rewritten (the writer's
//! `Corrupt`). Per account, a [`Gate`] keeps one migration at a time and stays quiet for 30 s after
//! a failure, as core does. No key, plaintext or ciphertext is logged: a failure is a fixed code.
//!
//! Named difference from core's write: the front writes the file the way all its provider writes
//! do (`provider_rows::serialise`, `{ "providers": [...] }` pretty-printed), so a top-level key other
//! than `providers` in a hand-edited file is dropped, as it already is by any provider edit made in
//! the app. Core's migration rewrote the whole parsed document.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use provider_key_seal::{seal_rows, Admit, Failure, Gate, Outcome, Plan, Sealer, Unparsed};
use server_auth::secrets::SecretKeys;
use server_projects::provider_rows;
use server_projects::store::StoreError;

/// The switch, read once.
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("NOEVIA_RUST_PROVIDER_KEY_SEAL").as_deref() == Ok("1"))
}

/// core `secrets.encrypt(value)` over the front's keys.
pub struct FrontSealer<'a>(pub &'a SecretKeys);

impl Sealer for FrontSealer<'_> {
    fn seal(&self, plaintext: &[u8]) -> Result<String, Failure> {
        // provider_key_seal hands over Node's UTF-8 (lone surrogates already U+FFFD): always valid.
        let plain = std::str::from_utf8(plaintext).map_err(|_| Failure::Seal)?;
        self.0
            .seal(plain, None, &crate::provider_routes::nonce())
            .map_err(|_| Failure::Seal)
    }
}

/// The row loop inside the file's lock: the number of keys sealed (0: nothing written), the
/// sealer's failure, or the writer's error.
fn seal_under_lock(
    dir: &Path,
    keys: &SecretKeys,
    switch: server_store::RustProjects,
) -> Result<Result<usize, Failure>, StoreError> {
    let sealer = FrontSealer(keys);
    provider_rows::update_user(dir, switch, |rows| match seal_rows(rows, &sealer) {
        Ok(n) => (Ok(n), n > 0),
        Err(f) => (Err(f), false),
    })
}

/// One migration of `dir/providers.json` under its lock. Blocking (file lock and I/O): call it
/// from a blocking task.
pub fn seal_user_file(
    dir: &Path,
    keys: Option<&SecretKeys>,
    switch: server_store::RustProjects,
) -> Outcome {
    // No credential store: nothing is read, written or logged, and the quiet window does not start
    // (the crate's and the fixed core's answer, noevia#2814 item 2).
    let Some(keys) = keys else {
        return Outcome::NoSealer;
    };
    match seal_under_lock(dir, keys, switch) {
        Ok(Ok(0)) => Outcome::Nothing {
            plan: Plan::NothingToSeal,
            attempts: 1,
        },
        Ok(Ok(sealed)) => Outcome::Sealed {
            sealed,
            attempts: 1,
        },
        Ok(Err(f)) => Outcome::Failed(f),
        // A file that is not rows: never overwritten, nothing to do (core: JSON.parse throws or
        // `providers` is not a list, and it returns).
        Err(StoreError::Corrupt) => Outcome::Nothing {
            plan: Plan::NotJson(Unparsed::Invalid),
            attempts: 1,
        },
        Err(_) => Outcome::Failed(Failure::StoreWrite),
    }
}

/// The 403's message for Node's `providers.json` write while the front seals the keys itself.
pub const NODE_WRITE_REFUSED: &str =
    "providers.json is written by the front alone while it seals provider keys (rust-provider-key-seal)";

/// Whether the internal store refuses a write by Node: only one of `providers.json`, and only with
/// the switch on (`NOEVIA_RUST_PROVIDER_KEY_SEAL=1`, read by core too, so core then asks
/// [`seal_op`] instead). Built only with the cargo feature `rust-provider-key-seal`.
pub fn refuses_node_write(providers_file: bool, switch_on: bool) -> bool {
    providers_file && switch_on
}

/// The answer of `POST /v1/providers/seal-legacy { user }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpReply {
    /// 200 `{ ok: true, sealed }`: the keys sealed by this call (0: none was left, the file is
    /// missing, or it is not rows and is never rewritten from here).
    Sealed(usize),
    /// 400: no JSON object with a string `user`.
    BadRequest(&'static str),
    /// 400 `invalid user`: not an id workspace.cjs `userDir` accepts.
    InvalidUser,
    /// 410 `account removed`: the user's directory is gone; nothing is written or recreated.
    Gone,
    /// 503 `credential store unavailable`: no usable keys; nothing is touched.
    NoKeys,
    /// 503 `busy`: the file's lock is held past its wait; core's quiet window then applies.
    Busy,
    /// 500 with a fixed code ([`Failure::code`]): the sealer or the write failed.
    Failed(Failure),
}

impl OpReply {
    /// The status and the JSON body. No key, plaintext or ciphertext is ever in it.
    pub fn status_body(&self) -> (u16, serde_json::Value) {
        use serde_json::json;
        match self {
            OpReply::Sealed(n) => (200, json!({ "ok": true, "sealed": n })),
            OpReply::BadRequest(why) => (400, json!({ "error": why })),
            OpReply::InvalidUser => (400, json!({ "error": "invalid user" })),
            OpReply::Gone => (410, json!({ "error": "account removed" })),
            OpReply::NoKeys => (503, json!({ "error": "credential store unavailable" })),
            OpReply::Busy => (503, json!({ "error": "busy" })),
            OpReply::Failed(f) => (500, json!({ "error": f.code() })),
        }
    }
}

/// The op's request body: `{ "user": "<id>" }`.
pub fn parse_op(raw: &[u8]) -> Result<String, OpReply> {
    let body: serde_json::Value =
        serde_json::from_slice(raw).map_err(|_| OpReply::BadRequest("invalid JSON"))?;
    match body.get("user") {
        Some(serde_json::Value::String(user)) => Ok(user.clone()),
        _ => Err(OpReply::BadRequest("user must be a string")),
    }
}

/// `POST /v1/providers/seal-legacy { user }` for one account: one pass over its `providers.json`
/// under the file's lock with the current key (see the header). Blocking.
pub fn seal_op(
    data_dir: &Path,
    user: &str,
    keys: Option<&SecretKeys>,
    switch: server_store::RustProjects,
) -> OpReply {
    let Ok(dir) = server_projects::store::user_dir(data_dir, user) else {
        return OpReply::InvalidUser;
    };
    let Some(keys) = keys else {
        return OpReply::NoKeys;
    };
    match seal_under_lock(&dir, keys, switch) {
        Ok(Ok(n)) => OpReply::Sealed(n),
        Ok(Err(f)) => OpReply::Failed(f),
        Err(StoreError::Corrupt) => OpReply::Sealed(0),
        Err(StoreError::Gone) => OpReply::Gone,
        Err(StoreError::Busy) => OpReply::Busy,
        Err(StoreError::InvalidUser) => OpReply::InvalidUser,
        Err(StoreError::Io(_) | StoreError::Write(_)) => OpReply::Failed(Failure::StoreWrite),
    }
}

fn gates() -> &'static Mutex<HashMap<String, Gate>> {
    static GATES: OnceLock<Mutex<HashMap<String, Gate>>> = OnceLock::new();
    GATES.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The migration for `user` at `now_ms`, through the account's gate: `None` when it did not run
/// (switch off, one already running, or the quiet window). Blocking, like [`seal_user_file`].
pub fn maybe_seal(
    data_dir: &Path,
    user: &str,
    keys: Option<&SecretKeys>,
    switch: server_store::RustProjects,
    now_ms: u64,
) -> Option<Outcome> {
    if !enabled() {
        return None;
    }
    run_gated(data_dir, user, keys, switch, now_ms)
}

/// [`maybe_seal`] without the switch (tests).
fn run_gated(
    data_dir: &Path,
    user: &str,
    keys: Option<&SecretKeys>,
    switch: server_store::RustProjects,
    now_ms: u64,
) -> Option<Outcome> {
    let dir = server_projects::store::user_dir(data_dir, user).ok()?;
    {
        let mut map = gates().lock().ok()?;
        if map.entry(user.to_owned()).or_default().begin(now_ms) != Admit::Run {
            return None;
        }
    }
    let outcome = seal_user_file(&dir, keys, switch);
    if let Ok(mut map) = gates().lock() {
        map.entry(user.to_owned())
            .or_default()
            .end(&outcome, now_ms);
    }
    if let Some(line) = outcome.warning() {
        eprintln!("{line}");
    }
    Some(outcome)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]
mod tests {
    use super::*;
    use js_json::JValue;

    const USER: &str = "cccccccc-3333-4333-8333-333333333333";

    fn setup() -> (tempfile::TempDir, std::path::PathBuf, SecretKeys) {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("secrets.key"), [7u8; 32]).unwrap();
        let keys = server_auth::secrets::load_existing(root.path(), None).unwrap();
        let dir = root.path().join("users").join(USER);
        std::fs::create_dir_all(&dir).unwrap();
        (root, dir, keys)
    }

    fn rows(dir: &Path) -> Vec<JValue> {
        let text = std::fs::read_to_string(dir.join("providers.json")).unwrap();
        match js_json::wtf16::parse(&text).unwrap().get("providers") {
            JValue::Arr(rows) => rows.clone(),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_plaintext_key_is_sealed_under_the_current_key_and_others_are_kept() {
        let (_root, dir, keys) = setup();
        let sealed = keys.seal("synthetic-sealed", None, &[1u8; 12]).unwrap();
        std::fs::write(
            dir.join("providers.json"),
            format!(
                r#"{{"providers":[{{"id":"p","apiKey":"synthetic-plain-key"}},null,{{"id":"s","apiKey":"{sealed}"}},{{"id":"e","apiKey":""}}]}}"#
            ),
        )
        .unwrap();
        let out = seal_user_file(&dir, Some(&keys), server_store::RustProjects::owned());
        assert_eq!(
            out,
            Outcome::Sealed {
                sealed: 1,
                attempts: 1
            }
        );
        let after = rows(&dir);
        let key = after[0].get("apiKey").as_str().unwrap().to_owned();
        assert!(key.starts_with("enc:v1:"), "unbound, as secrets.encrypt");
        assert_eq!(&*keys.open(&key, None).unwrap().0, "synthetic-plain-key");
        assert_eq!(after[1], JValue::Null, "a damaged row is kept");
        assert_eq!(after[2].get("apiKey").as_str(), Some(sealed.as_str()));
        assert_eq!(after[3].get("apiKey").as_str(), Some(""));
        // Nothing left: no write.
        let again = seal_user_file(&dir, Some(&keys), server_store::RustProjects::owned());
        assert_eq!(
            again,
            Outcome::Nothing {
                plan: Plan::NothingToSeal,
                attempts: 1
            }
        );
    }

    #[test]
    fn no_keys_or_a_corrupt_file_writes_nothing() {
        let (_root, dir, keys) = setup();
        let text = r#"{"providers":[{"id":"p","apiKey":"synthetic-plain-key"}]}"#;
        std::fs::write(dir.join("providers.json"), text).unwrap();
        let no_keys = seal_user_file(&dir, None, server_store::RustProjects::owned());
        assert_eq!(no_keys, Outcome::NoSealer);
        assert!(!no_keys.quiets() && no_keys.warning().is_none());
        assert_eq!(
            std::fs::read_to_string(dir.join("providers.json")).unwrap(),
            text
        );
        std::fs::write(dir.join("providers.json"), "{oops").unwrap();
        assert_eq!(
            seal_user_file(&dir, Some(&keys), server_store::RustProjects::owned()),
            Outcome::Nothing {
                plan: Plan::NotJson(Unparsed::Invalid),
                attempts: 1
            }
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("providers.json")).unwrap(),
            "{oops"
        );
    }

    #[test]
    fn the_gate_runs_once_and_the_switch_is_off_by_default() {
        let (root, dir, keys) = setup();
        std::fs::write(
            dir.join("providers.json"),
            r#"{"providers":[{"id":"p","apiKey":"synthetic-plain-key"}]}"#,
        )
        .unwrap();
        if std::env::var("NOEVIA_RUST_PROVIDER_KEY_SEAL").is_err() {
            assert_eq!(
                maybe_seal(
                    root.path(),
                    USER,
                    Some(&keys),
                    server_store::RustProjects::owned(),
                    0
                ),
                None,
                "off by default"
            );
            assert!(rows(&dir)[0].get("apiKey").as_str() == Some("synthetic-plain-key"));
        }
        let out = run_gated(
            root.path(),
            USER,
            Some(&keys),
            server_store::RustProjects::owned(),
            1,
        );
        assert_eq!(
            out,
            Some(Outcome::Sealed {
                sealed: 1,
                attempts: 1
            })
        );
        assert_eq!(
            run_gated(
                root.path(),
                "not-a-user",
                Some(&keys),
                server_store::RustProjects::owned(),
                2
            ),
            None
        );
    }

    #[test]
    fn the_op_seals_one_account_and_answers_with_the_count_only() {
        let (root, dir, keys) = setup();
        std::fs::write(
            dir.join("providers.json"),
            r#"{"providers":[{"id":"p","apiKey":"synthetic-plain-key"},{"id":"q","apiKey":"synthetic-other-key"},7]}"#,
        )
        .unwrap();
        let switch = server_store::RustProjects::owned();
        let reply = seal_op(root.path(), USER, Some(&keys), switch);
        assert_eq!(reply, OpReply::Sealed(2));
        let (status, body) = reply.status_body();
        assert_eq!(status, 200);
        assert_eq!(body, serde_json::json!({ "ok": true, "sealed": 2 }));
        let after = rows(&dir);
        for (i, plain) in [(0, "synthetic-plain-key"), (1, "synthetic-other-key")] {
            let key = after[i].get("apiKey").as_str().unwrap().to_owned();
            assert!(key.starts_with("enc:v1:"));
            assert_eq!(&*keys.open(&key, None).unwrap().0, plain);
        }
        assert_eq!(after[2], JValue::Num(7.0), "a damaged row is kept");
        let text = std::fs::read_to_string(dir.join("providers.json")).unwrap();
        assert!(!text.contains("synthetic-plain-key") && !text.contains("synthetic-other-key"));
        // A second call has nothing left and writes nothing.
        let before = std::fs::metadata(dir.join("providers.json"))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(
            seal_op(root.path(), USER, Some(&keys), switch),
            OpReply::Sealed(0)
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("providers.json")).unwrap(),
            text
        );
        assert_eq!(
            std::fs::metadata(dir.join("providers.json"))
                .unwrap()
                .modified()
                .unwrap(),
            before
        );
    }

    #[test]
    fn the_op_refuses_without_keys_or_a_valid_user_and_never_writes() {
        let (root, dir, keys) = setup();
        let text = r#"{"providers":[{"id":"p","apiKey":"synthetic-plain-key"}]}"#;
        std::fs::write(dir.join("providers.json"), text).unwrap();
        let switch = server_store::RustProjects::owned();
        let no_keys = seal_op(root.path(), USER, None, switch);
        assert_eq!(no_keys, OpReply::NoKeys);
        assert_eq!(
            no_keys.status_body(),
            (
                503,
                serde_json::json!({ "error": "credential store unavailable" })
            )
        );
        for user in [
            "",
            "not-a-user",
            "../../etc",
            "CCCCCCCC-3333-4333-8333-33333333333",
        ] {
            let reply = seal_op(root.path(), user, Some(&keys), switch);
            assert_eq!(reply, OpReply::InvalidUser, "{user:?}");
            assert_eq!(reply.status_body().0, 400);
        }
        assert_eq!(
            std::fs::read_to_string(dir.join("providers.json")).unwrap(),
            text
        );
    }

    #[test]
    fn the_op_never_recreates_a_removed_account_or_rewrites_a_file_that_is_not_rows() {
        let (root, dir, keys) = setup();
        let switch = server_store::RustProjects::owned();
        // No file: nothing to seal, and no file is made.
        assert_eq!(
            seal_op(root.path(), USER, Some(&keys), switch),
            OpReply::Sealed(0)
        );
        assert!(!dir.join("providers.json").exists());
        // Not rows: left exactly as it is.
        for bad in [
            "{oops",
            r#"{"providers":"synthetic-plain-key"}"#,
            r#"{"providers":{"0":{"apiKey":"synthetic-plain-key"}}}"#,
            "null",
        ] {
            std::fs::write(dir.join("providers.json"), bad).unwrap();
            assert_eq!(
                seal_op(root.path(), USER, Some(&keys), switch),
                OpReply::Sealed(0),
                "{bad}"
            );
            assert_eq!(
                std::fs::read_to_string(dir.join("providers.json")).unwrap(),
                bad
            );
        }
        // The account's directory is gone: 410, and it is not recreated.
        std::fs::remove_dir_all(&dir).unwrap();
        let gone = seal_op(root.path(), USER, Some(&keys), switch);
        assert_eq!(gone, OpReply::Gone);
        assert_eq!(
            gone.status_body(),
            (410, serde_json::json!({ "error": "account removed" }))
        );
        assert!(!dir.exists());
    }

    #[test]
    fn the_op_body_names_a_user_and_failures_are_fixed_codes() {
        assert_eq!(parse_op(br#"{"user":"u"}"#), Ok("u".to_owned()));
        let raws: [&[u8]; 6] = [
            b"{",
            b"[]",
            b"{}",
            br#"{"user":7}"#,
            br#"{"user":null}"#,
            b"",
        ];
        for raw in raws {
            let err = parse_op(raw).unwrap_err();
            assert_eq!(err.status_body().0, 400);
        }
        assert_eq!(
            parse_op(b"not json").unwrap_err().status_body().1,
            serde_json::json!({ "error": "invalid JSON" })
        );
        assert_eq!(
            OpReply::Failed(Failure::Seal).status_body(),
            (500, serde_json::json!({ "error": "seal_failed" }))
        );
        assert_eq!(
            OpReply::Failed(Failure::StoreWrite).status_body(),
            (500, serde_json::json!({ "error": "store_write_failed" }))
        );
        assert_eq!(
            OpReply::Busy.status_body(),
            (503, serde_json::json!({ "error": "busy" }))
        );
    }

    /// The op and the crate's `plan` (replayed against core's own migration in
    /// crates/provider-key-seal/tests/replay.rs) seal exactly the same keys: every plaintext key of
    /// an object row is sealed under the current key and opens to its old value, and every other
    /// row and key is left as it was.
    #[test]
    fn the_op_seals_exactly_the_keys_the_crates_plan_seals() {
        use provider_key_seal::{is_plaintext_key, plan};
        let (root, dir, keys) = setup();
        let switch = server_store::RustProjects::owned();
        for text in [
            r#"{"providers":[{"id":"a","apiKey":"synthetic-a"},{"id":"b","apiKey":"enc:v1:x"},{"id":"c","apiKey":""},{"id":"d","apiKey":5},{"id":"e"}]}"#,
            r#"{"providers":[null,"x",7,[],{"apiKey":"enc:v12:y"},{"apiKey":"enc:v:z"},{"apiKey":"enc:vx:z"}]}"#,
            r#"{"providers":[]}"#,
            r#"{"providers":[{"apiKey":"enc:V1:upper"},{"apiKey":"synthetic-é-😀"},{"apiKey":true}]}"#,
        ] {
            std::fs::write(dir.join("providers.json"), text).unwrap();
            let want = match plan(Some(text), Some(&FrontSealer(&keys))) {
                Ok(Plan::Write { sealed, .. }) => sealed,
                Ok(_) => 0,
                Err(f) => panic!("{text}: {f:?}"),
            };
            assert_eq!(
                seal_op(root.path(), USER, Some(&keys), switch),
                OpReply::Sealed(want),
                "{text}"
            );
            let before = match js_json::wtf16::parse(text).unwrap().get("providers") {
                JValue::Arr(rows) => rows.clone(),
                other => panic!("{other:?}"),
            };
            let after = rows(&dir);
            assert_eq!(after.len(), before.len(), "{text}");
            let mut seen = 0;
            for (b, a) in before.iter().zip(&after) {
                if matches!(b, JValue::Obj(_)) && is_plaintext_key(b.get("apiKey")) {
                    let key = a.get("apiKey").as_str().unwrap();
                    assert!(key.starts_with("enc:v1:"), "{text}");
                    assert_eq!(
                        &*keys.open(key, None).unwrap().0,
                        b.get("apiKey").as_str().unwrap()
                    );
                    seen += 1;
                } else {
                    assert_eq!(a, b, "{text}");
                }
            }
            assert_eq!(seen, want, "{text}");
        }
    }

    #[test]
    fn only_nodes_providers_write_is_refused_and_only_with_the_switch() {
        assert!(refuses_node_write(true, true));
        assert!(!refuses_node_write(true, false));
        assert!(!refuses_node_write(false, true));
        assert!(!refuses_node_write(false, false));
        assert!(!NODE_WRITE_REFUSED.contains("enc:"));
    }
}
