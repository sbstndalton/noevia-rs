//! POST /api/workspace-ops replayed against the recorded Python replies (queue row 31): every
//! case of tests/workspace-ops-fixtures.json (made by generate_workspace_ops_fixtures.py from the
//! frozen noevia-services app over a synthetic QA tenant) runs in order against one database built
//! from the recorded "before" rows. The status, the reply text and the database afterwards (files,
//! Trash capsules, directories, the index outbox, the generation / due / snapshot_time) must match
//! byte for byte, under the recorded clock and ids.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use noevia_diary::corpus::Layout;
use noevia_diary::server::{route, Route};
use noevia_diary::workspace_ops::{named, operate, Fail};
use rusqlite::{params, Connection};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

fn hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}

fn fixture() -> Value {
    serde_json::from_str(include_str!("workspace-ops-fixtures.json")).unwrap()
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap()
}

fn build(before: &Value, bulk: usize) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("managed-diary.db");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE files(path TEXT PRIMARY KEY, data BLOB NOT NULL, version TEXT NOT NULL, updated REAL NOT NULL);
         CREATE TABLE directories(path TEXT PRIMARY KEY);
         CREATE TABLE workspace_imports(fingerprint TEXT PRIMARY KEY, destination TEXT NOT NULL);
         CREATE TABLE workspace_index_outbox(path TEXT PRIMARY KEY);
         CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
         CREATE TABLE backups(destination TEXT PRIMARY KEY, generation INTEGER NOT NULL DEFAULT -1,
             last_success REAL, retry_at REAL NOT NULL DEFAULT 0, failures INTEGER NOT NULL DEFAULT 0, error TEXT);",
    )
    .unwrap();
    for row in before["files"].as_array().unwrap() {
        let data: Vec<u8> = (0..text(&row[1]).len() / 2)
            .map(|i| u8::from_str_radix(&text(&row[1])[2 * i..2 * i + 2], 16).unwrap())
            .collect();
        db.execute(
            "INSERT INTO files VALUES (?,?,?,?)",
            params![text(&row[0]), data, text(&row[2]), row[3].as_f64().unwrap()],
        )
        .unwrap();
    }
    for n in 0..bulk {
        let data = format!("# {n}\n");
        db.execute(
            "INSERT INTO files VALUES (?,?,?,1.0)",
            params![
                format!("bulk/f{n:03}.md"),
                data.as_bytes(),
                format!("{:x}", Sha256::digest(data.as_bytes()))
            ],
        )
        .unwrap();
    }
    for d in before["directories"].as_array().unwrap() {
        db.execute("INSERT INTO directories VALUES (?)", [text(d)])
            .unwrap();
    }
    for (k, v) in before["meta"].as_object().unwrap() {
        db.execute("INSERT INTO meta VALUES (?,?)", [k.as_str(), text(v)])
            .unwrap();
    }
    (dir, path)
}

/// The recorded snapshot shape of the database now.
fn snapshot(path: &std::path::Path, outbox: &mut Vec<String>) -> Value {
    let db = Connection::open(path).unwrap();
    let mut files = Vec::new();
    let mut trash = Vec::new();
    let mut stmt = db
        .prepare("SELECT path,data,version,updated FROM files ORDER BY path")
        .unwrap();
    for r in stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Vec<u8>>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, f64>(3)?,
            ))
        })
        .unwrap()
    {
        let (p, d, v, u) = r.unwrap();
        if p.starts_with("bulk/") {
            continue;
        }
        let row = json!([p, hex(&d), v, u]);
        if p.starts_with(".noevia-trash/") {
            trash.push(row);
        } else {
            files.push(row);
        }
    }
    let directories: Vec<String> = db
        .prepare("SELECT path FROM directories ORDER BY path")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let meta: BTreeMap<String, String> = db
        .prepare("SELECT key,value FROM meta WHERE key IN ('generation','due','snapshot_time')")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    outbox.sort();
    json!({"files": files, "trash": trash, "directories": directories,
           "outbox": outbox, "meta": meta})
}

#[test]
fn recorded_replies_and_database_states_replay_byte_for_byte() {
    let f = fixture();
    let layout = Layout {
        daily: true,
        monthly_prefix: text(&f["layout"]["monthly_prefix"]).into(),
        entries_prefix: text(&f["layout"]["entries_prefix"]).into(),
        index_file: text(&f["layout"]["index_file"]).into(),
        month_file_template: text(&f["layout"]["month_file_template"]).into(),
    };
    let (_dir, path) = build(&f["before"], f["bulk"].as_u64().unwrap() as usize);
    let mut native = 0;
    for case in f["cases"].as_array().unwrap() {
        let label = text(&case["case"]);
        let status = case["status"].as_u64().unwrap() as u16;
        // The 200 reply carries Cache-Control: no-store (the server adds it), refusals none.
        assert_eq!(
            case["cache_control"].as_str(),
            (status == 200).then_some("no-store"),
            "{label}: cache-control"
        );
        let Some(body) = case["request"]
            .as_object()
            .filter(|_| case["native"] == true)
        else {
            // Not served here: a non-object body (422), a missing token (401), another method
            // (405) and an `op` Python cannot hash (500) stay with Python.
            if case["method"] == "GET" {
                assert!(route(&axum::http::Method::GET, "/api/workspace-ops").is_none());
            }
            if label == "op list" {
                assert!(named(case["request"].as_object().unwrap()).is_none());
            }
            continue;
        };
        native += 1;
        let mut ids = case["ids"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| text(v).to_owned());
        let mut next_id = || {
            Ok(ids
                .next()
                .unwrap_or_else(|| panic!("{label}: more ids than recorded")))
        };
        let result = operate(
            &path,
            &layout,
            body,
            case["now"].as_f64().unwrap(),
            &mut next_id,
        );
        let (got_status, got_reply) = match result {
            Ok(bytes) => (200, String::from_utf8(bytes).unwrap()),
            Err(Fail::Op(s, message)) => (s, json!({ "detail": message }).to_string()),
            Err(other) => panic!("{label}: {other:?}"),
        };
        assert_eq!(got_status, status, "{label}: status");
        assert_eq!(got_reply, text(&case["reply"]), "{label}: reply");
        assert!(ids.next().is_none(), "{label}: fewer ids than recorded");
        // The app transfers the outbox after a non-stat success; compare it as it stood.
        let db = Connection::open(&path).unwrap();
        let mut outbox: Vec<String> = db
            .prepare("SELECT path FROM workspace_index_outbox")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        db.execute("DELETE FROM workspace_index_outbox", [])
            .unwrap();
        drop(db);
        assert_eq!(
            snapshot(&path, &mut outbox),
            case["after"],
            "{label}: database afterwards"
        );
    }
    assert!(native >= 95, "{native} native cases replayed");
}

#[test]
fn the_route_is_a_post_write_route() {
    use axum::http::Method;
    assert_eq!(
        route(&Method::POST, "/api/workspace-ops"),
        Some(Route::WorkspaceOps)
    );
    assert!(Route::WorkspaceOps.write());
    for method in [Method::GET, Method::PUT, Method::DELETE] {
        assert_eq!(route(&method, "/api/workspace-ops"), None);
    }
    let body: Map<String, Value> = serde_json::from_str(r#"{"op":"copy"}"#).unwrap();
    assert_eq!(named(&body), Some("copy"));
}
