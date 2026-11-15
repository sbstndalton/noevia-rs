//! Council p26-1: the chat brain's gates answered over this process's account store
//! (chat_brain_front.rs `AccountGates`, server-account `Account::brain_runner_enabled` /
//! `brain_builder_enabled`), against core index.cjs's composition:
//!
//!   runner  enabled(userId) = features.enabled('framingReasoner') && features.enabled('chatFraming')
//!                             && authService.diaryEnabled(userId) && readPreferences(dir).enabled
//!   builder enabled()       = features.enabled('framingReasoner') && features.enabled('chatFraming')
//!
//! Synthetic SQLite only (the same harness as tests/vault_mirror.rs). Linux-only like that one.
#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use noevia_server::chat_brain_front::{AccountGates, Gates};
use noevia_server::{config::Config, identity, App};
use server_store::rusqlite::Connection;
use std::{collections::HashMap, io, sync::Arc};
type Error = Box<dyn std::error::Error>;
const UID: &str = "00000000-0000-4000-8000-000000000001";
const ORIGIN: &str = "https://brain.example.test";

struct Harness {
    dir: tempfile::TempDir,
    db: Connection,
    app: Arc<App>,
}

impl Harness {
    fn new() -> Result<Self, Error> {
        let dir = tempfile::tempdir()?;
        let db = Connection::open(server_store::db_path(dir.path()))?;
        db.execute_batch(include_str!(
            "../../../crates/server-store/tests/fixtures/node-schema.sql"
        ))?;
        let now = identity::now_ms();
        db.execute("INSERT INTO users(id,username,username_norm,display_name,role,password_hash,webauthn_user_id,created_at,updated_at) VALUES(?1,'Synthetic','synthetic','Synthetic','admin','unused','wa',?2,?2)",(UID,now))?;
        db.execute("INSERT INTO settings VALUES('public_origin',?1)", [ORIGIN])?;
        let vars = HashMap::from([
            ("NOEVIA_LEGACY_UPSTREAM", "http://127.0.0.1:9".to_string()),
            ("UI_DATA_DIR", dir.path().display().to_string()),
            ("PUBLIC_ORIGIN", ORIGIN.to_string()),
            ("WEBAUTHN_RP_ID", "example.test".to_string()),
            (
                "NOEVIA_START_ID",
                "11111111111111111111111111111111".to_string(),
            ),
        ]);
        let config = Config::from_lookup(|key| vars.get(key).cloned()).map_err(io::Error::other)?;
        Ok(Self {
            dir,
            db,
            app: App::new(config),
        })
    }

    fn set(&self, key: &str, value: &str) -> Result<(), Error> {
        self.db.execute(
            "INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            (key, value),
        )?;
        Ok(())
    }

    fn preference(&self, text: &str) -> Result<(), Error> {
        let dir = self.dir.path().join("users").join(UID);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("chat-vault-mirror.json"), text)?;
        Ok(())
    }

    /// tests/vault_mirror.rs `register`: the feature runtime context, ready.
    fn register(&self) -> Result<(), Error> {
        use server_account::feature_context::{
            source_fingerprint, BootFacts, BrowserFact, Cancellation, ContextSource, Control,
            Registration, Reply, Snapshot,
        };
        let controller = self
            .app
            .feature_context
            .as_ref()
            .ok_or("missing runtime")?
            .controller();
        let writer = self.app.writes.writer()?;
        let snapshot = writer.read(|r| {
            Ok(Snapshot {
                decision: source_fingerprint(r, ContextSource::Decision)?,
                machines: source_fingerprint(r, ContextSource::InferenceMachines)?,
                choice: None,
                system_one_unconfigured: true,
            })
        })?;
        let facts = BootFacts {
            env: [None; 23],
            restart: [false, false],
            browser: BrowserFact::Available,
            code: false,
            trust_proxy: false,
        };
        let cancel = Cancellation::default();
        let control = Control {
            request: "00000000-0000-4000-8000-000000000003".parse()?,
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(30),
            cancelled: cancel.signal(),
        };
        let result = controller.register(
            &writer,
            &control,
            Registration {
                boot: "00000000-0000-4000-8000-000000000001".parse()?,
                session: "00000000-0000-4000-8000-000000000002".parse()?,
                facts: facts.clone(),
                snapshot,
            },
            |tx| {
                server_account::feature_context::startup::initialize(tx, &facts, identity::now_ms())
            },
        )?;
        assert!(matches!(result, Reply::Ready(_)));
        Ok(())
    }
}

/// core's two gates over the same four inputs, as a table: (framingReasoner, chatFraming, diary, preference).
fn core_gates(reasoner: bool, framing: bool, diary: bool, preference: bool) -> (bool, bool) {
    (
        reasoner && framing && diary && preference,
        reasoner && framing,
    )
}

#[test]
fn the_gates_throw_while_the_feature_runtime_is_unavailable() -> Result<(), Error> {
    let h = Harness::new()?;
    let gates = AccountGates::new(&h.app);
    assert!(gates.runner(UID).is_err(), "core's features.enabled throws");
    assert!(gates.builder().is_err());
    Ok(())
}

#[test]
fn the_gates_follow_core_over_every_combination() -> Result<(), Error> {
    let h = Harness::new()?;
    h.register()?;
    let gates = AccountGates::new(&h.app);
    assert_eq!((gates.runner(UID)?, gates.builder()?), (false, false));
    h.db.execute(
        "INSERT INTO user_features(user_id,diary_enabled,updated_at) VALUES(?1,0,0)",
        [UID],
    )?;
    for bits in 0u8..16 {
        let (reasoner, framing, diary, preference) =
            (bits & 1 != 0, bits & 2 != 0, bits & 4 != 0, bits & 8 != 0);
        h.set("feature:framingReasoner", if reasoner { "true" } else { "false" })?;
        h.set("feature:chatFraming", if framing { "true" } else { "false" })?;
        h.db.execute(
            "UPDATE user_features SET diary_enabled=?2 WHERE user_id=?1",
            (UID, i64::from(diary)),
        )?;
        h.preference(if preference {
            r#"{"enabled":true}"#
        } else {
            r#"{"enabled":"true"}"#
        })?;
        assert_eq!(
            (gates.runner(UID)?, gates.builder()?),
            core_gates(reasoner, framing, diary, preference),
            "framingReasoner={reasoner} chatFraming={framing} diary={diary} preference={preference}"
        );
    }
    // A missing or unreadable preference file is off (readPreferences).
    h.set("feature:framingReasoner", "true")?;
    h.set("feature:chatFraming", "true")?;
    h.db.execute("UPDATE user_features SET diary_enabled=1 WHERE user_id=?1", [UID])?;
    h.preference(r#"{"enabled":true}"#)?;
    assert!(gates.runner(UID)?);
    h.preference("not json")?;
    assert!(!gates.runner(UID)?);
    std::fs::remove_file(h.dir.path().join("users").join(UID).join("chat-vault-mirror.json"))?;
    assert!(!gates.runner(UID)?);
    // Another account (no diary row) is off while this one is on.
    h.preference(r#"{"enabled":true}"#)?;
    assert!(gates.runner(UID)?);
    assert!(!gates.runner("00000000-0000-4000-8000-000000000009")?);
    Ok(())
}

#[test]
fn the_reasoner_model_is_core_framing_settings_get_as_the_builder_reads_it() -> Result<(), Error> {
    let h = Harness::new()?;
    let gates = AccountGates::new(&h.app);
    assert_eq!(gates.reasoner_model()?, "", "no row");
    let lone = js_json::wtf16::lone_char(0xd800).expect("surrogate");
    for (row, want) in [
        (r#"{"framingRouterModel":"qa-router","framingReasonerModel":"qa-reasoner"}"#, "qa-reasoner".to_string()),
        (r#"{"framingReasonerModel":" qa-reasoner "}"#, " qa-reasoner ".to_string()),
        (r#"{"framingReasonerModel":""}"#, String::new()),
        (r#"{"framingRouterModel":"qa-router"}"#, String::new()),
        // String(x) of a truthy non-string, as the builder's `String(model() || '')` makes it.
        (r#"{"framingReasonerModel":5}"#, "5".to_string()),
        (r#"{"framingReasonerModel":0}"#, String::new()),
        (r#"{"framingReasonerModel":true}"#, "true".to_string()),
        (r#"{"framingReasonerModel":[1,"a"]}"#, "1,a".to_string()),
        (r#"{"framingReasonerModel":{}}"#, "[object Object]".to_string()),
        // JSON.parse: the last duplicate wins; a lone surrogate is kept.
        (r#"{"framingReasonerModel":"qa-a","framingReasonerModel":"qa-b"}"#, "qa-b".to_string()),
        (r#"{"framingReasonerModel":"qa-\ud800"}"#, format!("qa-{lone}")),
        // Not an object with the key, or not JSON: ''.
        (r#"[{"framingReasonerModel":"qa-a"}]"#, String::new()),
        (r#""qa-reasoner""#, String::new()),
        ("null", String::new()),
        ("not json", String::new()),
        ("", String::new()),
    ] {
        h.set("framing:roles", row)?;
        assert_eq!(gates.reasoner_model()?, want, "{row}");
    }
    // A row this port cannot hold is an error, never a guessed model.
    h.set("framing:roles", "{\"framingReasonerModel\":\"qa-\u{10f800}\"}")?;
    assert!(gates.reasoner_model().is_err());
    Ok(())
}

#[test]
fn the_gates_end_with_the_server() -> Result<(), Error> {
    let h = Harness::new()?;
    let gates = AccountGates::new(&h.app);
    drop(h);
    assert!(gates.runner(UID).is_err());
    Ok(())
}
