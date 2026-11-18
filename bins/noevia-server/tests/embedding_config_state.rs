//! Replays `fixtures/node-embedding-config-state.v1.json` (written by `embedding-config-state-record.cjs`
//! from noevia-core's `embedding-config.cjs`): `get()`, `active()`, `next()`, `previous()`, `version()`,
//! `modelNames()`, the damaged flag and the log lines after every step, over synthetic state files
//! (missing, damaged, seeded from the environment, next pending, re-read by file identity).
//! The file reason of JSON syntax and of I/O errors is Node's engine text there; the replay takes
//! the Rust reason (named difference, see `state.rs`) and compares everything around it.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use embedding_migration::state::{EmbedConfigState, Snapshot};
use embedding_migration::{Seeded, Source, Target};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const FIXTURE: &str = include_str!("fixtures/node-embedding-config-state.v1.json");

fn target_json(t: &Target) -> Value {
    json!({ "baseUrl": t.base_url, "model": t.model, "profile": t.profile })
}

fn opt(t: Option<Target>) -> Value {
    t.as_ref().map_or(Value::Null, target_json)
}

fn snapshot_json(s: &Snapshot) -> Value {
    json!({
        "active": target_json(&s.active), "next": opt(s.next.clone()), "previous": opt(s.previous.clone()),
        "source": match s.source { Source::Saved => "saved", Source::Environment => "environment" },
        "version": s.version,
    })
}

/// The reason inside "cannot be read (...)." when Node's own engine text is in it.
fn engine_reason(text: &str) -> Option<(usize, usize)> {
    let start = text.find("cannot be read (")? + "cannot be read (".len();
    let end = text.rfind("). Fix or delete it.")?;
    let why = &text[start..end];
    let node_engine = why.starts_with("Unexpected")
        || why.starts_with("Expected")
        || why.contains("in JSON")
        || why.contains("is not valid JSON")
        || why.starts_with("E") && why.contains(": ");
    node_engine.then_some((start, end))
}

fn blank(text: &str, range: Option<(usize, usize)>) -> String {
    range.map_or_else(
        || text.to_string(),
        |(a, b)| format!("{}*{}", &text[..a], &text[b..]),
    )
}

/// Equal, except that where the recorded reason is the engine's text the replay's reason is not compared.
fn same_text(recorded: &str, got: &str) -> bool {
    match engine_reason(recorded) {
        None => recorded == got,
        Some(r) => {
            let g = got
                .find("cannot be read (")
                .zip(got.rfind("). Fix or delete it."));
            blank(recorded, Some(r))
                == blank(got, g.map(|(a, b)| (a + "cannot be read (".len(), b)))
        }
    }
}

fn expect_text(want: &Value, got: Option<&str>, what: &str) {
    match (want.as_str(), got) {
        (None, None) => {}
        (Some(w), Some(g)) => assert!(same_text(w, g), "{what}: want {w:?}, got {g:?}"),
        (w, g) => panic!("{what}: want {w:?}, got {g:?}"),
    }
}

fn write(file: &Path, content: &str, tick: u64) {
    let tmp = file.with_extension("json.tmp");
    std::fs::write(&tmp, content).unwrap();
    std::fs::rename(&tmp, file).unwrap();
    let f = std::fs::File::options().append(true).open(file).unwrap();
    f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + tick))
        .unwrap();
}

fn run(sc: &Value, fixture_file: &str) {
    let name = sc["name"].as_str().unwrap();
    let dir = std::env::temp_dir().join(format!("qa-embed-state-replay-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("state")).unwrap();
    std::env::set_current_dir(&dir).unwrap();
    let file = PathBuf::from(fixture_file);
    if let Some(c) = sc["file"].as_str() {
        std::fs::write(&file, c).unwrap();
    }
    if sc["dirAtStart"].as_bool() == Some(true) {
        std::fs::create_dir(&file).unwrap();
    }
    let env = |k: &str| sc["env"].get(k).and_then(Value::as_str).map(str::to_string);
    let state_file = (sc["noFile"].as_bool() != Some(true)).then(|| file.clone());
    let (mut cfg, start_log) =
        EmbedConfigState::open(&env, state_file, sc["reread"].as_bool().unwrap());
    let mut logs = start_log;
    let mut tick = 0;
    for step in sc["steps"].as_array().unwrap() {
        let s = &step["step"];
        match s["op"].as_str().unwrap() {
            "write" => {
                tick += 1;
                write(&file, s["content"].as_str().unwrap(), tick);
            }
            "remove" => std::fs::remove_file(&file).unwrap(),
            "dir" => {
                std::fs::remove_file(&file).unwrap();
                std::fs::create_dir(&file).unwrap();
            }
            "rmdir" => std::fs::remove_dir(&file).unwrap(),
            "refuse" => {
                let r = |k: &str| s["reasons"].get(k).and_then(Value::as_str);
                cfg.refuse_seeded(r("active"), r("next"), s["transient"].as_bool().unwrap());
            }
            "release" => {
                let which = if s["which"] == "active" {
                    Seeded::Active
                } else {
                    Seeded::Next
                };
                cfg.release_seeded(which);
            }
            _ => {}
        }
        let after = &step["after"];
        let at = format!("{name} / {s}");
        let got = cfg.get();
        assert_eq!(snapshot_json(&got), after["get"], "{at}: get()");
        assert_eq!(
            target_json(&cfg.active()),
            after["active"],
            "{at}: active()"
        );
        assert_eq!(opt(cfg.next()), after["next"], "{at}: next()");
        assert_eq!(opt(cfg.previous()), after["previous"], "{at}: previous()");
        assert_eq!(cfg.version(), after["version"], "{at}: version()");
        assert_eq!(
            json!(cfg.model_names()),
            after["models"],
            "{at}: modelNames()"
        );
        expect_text(&after["damaged"], cfg.damaged(), &format!("{at}: damaged"));
        logs.extend(cfg.take_log());
        let want: Vec<&str> = after["logs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l.as_str().unwrap())
            .collect();
        assert_eq!(logs.len(), want.len(), "{at}: log lines {logs:?}");
        for (w, g) in want.iter().zip(&logs) {
            assert!(same_text(w, g), "{at}: log want {w:?}, got {g:?}");
        }
    }
}

#[test]
fn replays_the_recorded_node_reads() {
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    let file = fixture["file"].as_str().unwrap().to_string();
    let scenarios = fixture["scenarios"].as_array().unwrap();
    assert!(scenarios.len() >= 25);
    // One test: a scenario's relative state file lives under its own working directory.
    for sc in scenarios {
        run(sc, &file);
    }
}
