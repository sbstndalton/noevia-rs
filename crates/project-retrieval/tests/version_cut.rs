#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

//! noevia#2518: the version filter in the SQL ([`VersionCut::InSql`], `NOEVIA_SEARCH_VERSIONS_IN_SQL=1`)
//! over the F2-F6 indexes Node wrote. The oracle is Node's own rule with an unbounded window: the
//! fixed answer is the first `pool` current hits in score order, which is what `rows.filter(
//! isCurrentVersion).slice(0, pool)` gives when the `LIMIT` cannot cut. Where the window does not
//! cut (every recorded search but one), the fixed answer is Node's recorded answer exactly.

use project_retrieval::hits::Hit;
use project_retrieval::search::{
    open_index, search, search_cut, search_with_images, search_with_images_cut, ImageSettings,
    Target, VersionCut, Versions, TOP_K,
};
use rusqlite::Connection;
use serde_json::Value;
use std::path::Path;

mod support;
use support::rebuild;

/// A pool no recorded index reaches: `LIMIT pool × 4` then holds every row above the floor.
const UNBOUNDED: usize = 100_000;

fn fixture() -> Value {
    let path = format!(
        "{}/tests/fixtures/F2-F6-search.json",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn versions(v: &Value) -> Versions {
    v.as_object()
        .unwrap()
        .iter()
        .map(|(file, want)| (file.clone(), want.as_str().map(str::to_owned)))
        .collect()
}

fn triples(hits: Vec<Hit>) -> Vec<(String, String, f64)> {
    hits.into_iter()
        .map(|h| (h.file, h.body, h.score))
        .collect()
}

fn want_of(q: &Value) -> Vec<(String, String, f64)> {
    q["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| {
            (
                h["file"].as_str().unwrap().to_owned(),
                h["body"].as_str().unwrap().to_owned(),
                h["score"].as_f64().unwrap(),
            )
        })
        .collect()
}

fn query_of(q: &Value) -> Vec<f32> {
    q["query_vector"]
        .as_array()
        .map(|a| a.iter().map(|x| x.as_f64().unwrap() as f32).collect())
        .unwrap_or_default()
}

fn target_of(q: &Value) -> Target<'_> {
    Target {
        profile: q["target"]["profile"].as_str().unwrap(),
        model: q["target"]["model"].as_str().unwrap(),
    }
}

fn recorded(f: &Value, scenario: &str, note: &str) -> Value {
    f["scenarios"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == scenario)
        .unwrap()["searches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["note"] == note)
        .unwrap()
        .clone()
}

fn open(dir: &Path, name: &str, dump: &Value) -> Connection {
    let file = dir.join(format!("{name}.db"));
    rebuild(&file, dump);
    open_index(&file).unwrap().unwrap()
}

/// Every recorded search with an index (the reranker's are the front's): the fixed answer is
/// Node's rule over an unbounded window, and it differs from today's answer exactly where the
/// `pool × 4` window cut current hits away (only the #2518 case among the recordings).
#[test]
fn in_sql_is_the_unbounded_window_and_changes_only_the_cut_case() {
    let f = fixture();
    let mut checked = 0;
    let mut changed = Vec::new();
    for s in f["scenarios"].as_array().unwrap() {
        let name = s["name"].as_str().unwrap();
        for q in s["searches"].as_array().unwrap() {
            let note = q["note"].as_str().unwrap();
            let Some(key) = q["index"].as_str() else {
                continue;
            };
            if q.get("rerank").is_some() {
                continue;
            }
            let dir = tempfile::tempdir().unwrap();
            let conn = open(dir.path(), "p", &f["snapshots"][key]);
            let (target, query, v) = (target_of(q), query_of(q), versions(&q["versions"]));
            let today = triples(search(&conn, target, &query, TOP_K, &v).unwrap());
            let unbounded: Vec<_> = triples(search(&conn, target, &query, UNBOUNDED, &v).unwrap())
                .into_iter()
                .take(TOP_K)
                .collect();
            let fixed =
                triples(search_cut(&conn, target, &query, TOP_K, &v, VersionCut::InSql).unwrap());
            assert_eq!(fixed, unbounded, "{name}/{note}");
            assert_eq!(
                search_cut(&conn, target, &query, TOP_K, &v, VersionCut::AfterLimit).unwrap(),
                search(&conn, target, &query, TOP_K, &v).unwrap(),
                "{name}/{note}: AfterLimit is today's search"
            );
            if fixed != today {
                changed.push(format!("{name}/{note}"));
            } else if !note.starts_with("difference:") {
                // Where the window does not cut, the fix is Node's recorded answer exactly.
                assert_eq!(fixed, want_of(q), "{name}/{note}");
            }
            checked += 1;
        }
    }
    assert_eq!(checked, 20);
    assert_eq!(changed, ["S2-versions/stale file filtered after the LIMIT"]);
}

/// The recorded #2518 case: 35 strong chunks of `qa-stale.md` (its wanted version changed) fill
/// the 24-row window and Node answers `[]`. Fixed, the four `qa-fresh.md` chunks above the floor
/// come back, best first (ids 37, 36, 38, 39; cosine worked by hand from the dump in f32).
#[test]
fn the_stale_window_case_returns_the_current_file() {
    let f = fixture();
    let q = recorded(&f, "S2-versions", "stale file filtered after the LIMIT");
    assert!(want_of(&q).is_empty(), "Node's recorded answer is the bug");
    let dump = &f["snapshots"][q["index"].as_str().unwrap()];
    let body = |id: i64| {
        dump["chunks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == id)
            .unwrap()["body"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let dir = tempfile::tempdir().unwrap();
    let conn = open(dir.path(), "p", dump);
    let got = triples(
        search_cut(
            &conn,
            target_of(&q),
            &query_of(&q),
            TOP_K,
            &versions(&q["versions"]),
            VersionCut::InSql,
        )
        .unwrap(),
    );
    let want: Vec<_> = [(37, 0.809), (36, 0.808), (38, 0.8), (39, 0.781)]
        .into_iter()
        .map(|(id, score)| ("qa-fresh.md".to_owned(), body(id), score))
        .collect();
    assert_eq!(got, want);
    // The text half of the images search takes the same cut; the image half has none.
    let settings = ImageSettings::from_env(None, None);
    let with = search_with_images_cut(
        &conn,
        target_of(&q),
        &query_of(&q),
        TOP_K,
        &versions(&q["versions"]),
        settings,
        VersionCut::InSql,
    )
    .unwrap();
    assert_eq!(triples(with.text), want);
    let today = search_with_images(
        &conn,
        target_of(&q),
        &query_of(&q),
        TOP_K,
        &versions(&q["versions"]),
        settings,
    )
    .unwrap();
    assert!(today.text.is_empty());
    assert_eq!(today.images, with.images);
    assert_eq!(today.indexed, with.indexed);
}

/// The SQL rule is `isCurrentVersion`: a pending delete (`null`) hides the file, a wanted version
/// keeps only that version's chunks, an unlisted file is always current; file names that need
/// JSON escapes (quote, backslash, non-ASCII, a `$.` path look-alike) match as names.
#[test]
fn the_sql_rule_is_is_current_version_for_any_file_name() {
    let f = fixture();
    let q = recorded(&f, "S2-versions", "before: every file current");
    let original = f["snapshots"][q["index"].as_str().unwrap()].clone();
    let real = |file: &str| {
        original["chunks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["file"] == file)
            .unwrap()["version"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let stale_version = real("qa-stale.md");
    let odd = "qa-\"stale\"\\ü $.x.md";
    let mut renamed = original.clone();
    for c in renamed["chunks"].as_array_mut().unwrap() {
        if c["file"] == "qa-stale.md" {
            c["file"] = Value::String(odd.to_owned());
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let plain = open(dir.path(), "plain", &original);
    let odd_conn = open(dir.path(), "odd", &renamed);
    let (target, query) = (target_of(&q), query_of(&q));
    let run = |conn: &Connection, v: &Versions| {
        triples(search_cut(conn, target, &query, TOP_K, v, VersionCut::InSql).unwrap())
    };
    let unbounded = |conn: &Connection, v: &Versions| -> Vec<_> {
        triples(search(conn, target, &query, UNBOUNDED, v).unwrap())
            .into_iter()
            .take(TOP_K)
            .collect()
    };
    let rename = |hits: Vec<(String, String, f64)>| -> Vec<_> {
        hits.into_iter()
            .map(|(file, body, score)| {
                let file = if file == "qa-stale.md" {
                    odd.to_owned()
                } else {
                    file
                };
                (file, body, score)
            })
            .collect()
    };
    let cases: Vec<(&str, Option<String>)> = vec![
        ("qa-stale.md", None),
        ("qa-stale.md", Some(stale_version.clone())),
        ("qa-stale.md", Some("0".repeat(64))),
        ("qa-fresh.md", None),
        ("qa-unknown.md", None),
    ];
    for (file, want) in cases {
        let v: Versions = [(file.to_owned(), want.clone())].into();
        let fixed = run(&plain, &v);
        assert_eq!(fixed, unbounded(&plain, &v), "{file} {want:?}");
        match &want {
            None => assert!(fixed.iter().all(|h| h.0 != file), "{file}: pending delete"),
            Some(w) if *w == stale_version => {
                assert!(fixed.iter().any(|h| h.0 == file), "{file}: its own version")
            }
            Some(_) => assert!(fixed.iter().all(|h| h.0 != file), "{file}: another version"),
        }
        let odd_key = if file == "qa-stale.md" { odd } else { file };
        let v_odd: Versions = [(odd_key.to_owned(), want)].into();
        assert_eq!(run(&odd_conn, &v_odd), rename(fixed), "{odd_key}");
    }
    // Nothing pending: the cut changes nothing.
    assert_eq!(
        run(&plain, &Versions::new()),
        triples(search(&plain, target, &query, TOP_K, &Versions::new()).unwrap())
    );
}

/// An index from before #122 has no `version` column: the SQL reads NULL, so a file with a
/// wanted version has no current chunk, exactly as the after-the-limit rule (S4's rows).
#[test]
fn an_unversioned_index_is_never_current_for_a_wanted_version() {
    let f = fixture();
    let q = recorded(&f, "S4-legacy-slot", "legacy slot");
    let full = f["snapshots"][q["index"].as_str().unwrap()].clone();
    let file_name = full["chunks"][0]["file"].as_str().unwrap().to_owned();
    let version = full["chunks"][0]["version"].as_str().unwrap().to_owned();
    let mut dump = full.clone();
    for sql in dump["schema"].as_array_mut().unwrap() {
        if sql.as_str().unwrap().starts_with("CREATE TABLE chunks") {
            *sql = Value::String("CREATE TABLE chunks (id INTEGER PRIMARY KEY, file TEXT NOT NULL, chunk_no INTEGER NOT NULL, body TEXT NOT NULL, content_hash TEXT NOT NULL, updated_at TEXT NOT NULL DEFAULT (datetime('now')))".into());
        }
    }
    dump["chunks"] = Value::Array(Vec::new());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.db");
    rebuild(&path, &dump);
    {
        let conn = Connection::open(&path).unwrap();
        for c in full["chunks"].as_array().unwrap() {
            conn.execute(
                "INSERT INTO chunks (id, file, chunk_no, body, content_hash) VALUES (?, ?, ?, ?, ?)",
                rusqlite::params![
                    c["id"].as_i64().unwrap(),
                    c["file"].as_str().unwrap(),
                    c["chunk_no"].as_i64().unwrap(),
                    c["body"].as_str().unwrap(),
                    c["content_hash"].as_str().unwrap()
                ],
            )
            .unwrap();
        }
    }
    let conn = open_index(&path).unwrap().unwrap();
    let (target, query) = (target_of(&q), query_of(&q));
    let none = Versions::new();
    assert_eq!(
        triples(search_cut(&conn, target, &query, TOP_K, &none, VersionCut::InSql).unwrap()),
        want_of(&q)
    );
    let pending: Versions = [(file_name.clone(), Some(version))].into();
    let fixed = search_cut(&conn, target, &query, TOP_K, &pending, VersionCut::InSql).unwrap();
    assert_eq!(fixed.iter().filter(|h| h.file == file_name).count(), 0);
    assert_eq!(
        triples(fixed),
        triples(search(&conn, target, &query, UNBOUNDED, &pending).unwrap())
            .into_iter()
            .take(TOP_K)
            .collect::<Vec<_>>()
    );
}

/// Exact score ties ordered by (file, body) on both sides: Node returns ties in vec0 scan order,
/// the native search in chunk id order (the tie-order named difference of `search`).
fn tie_sorted(mut hits: Vec<(String, String, f64)>) -> Vec<(String, String, f64)> {
    for run in hits.chunk_by_mut(|a, b| a.2 == b.2) {
        run.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    }
    hits
}

/// The Node oracle (`generate_version_cut_fixtures.cjs`, core rag.cjs with the switch): every
/// recorded search, unset and with `NOEVIA_SEARCH_VERSIONS_IN_SQL=1`, against the native search's
/// two cuts over the same index and the same pending versions. Skipped while the fixture is not
/// recorded, unless `VERSION_CUT_ORACLE_REQUIRED=1`.
#[test]
fn node_recorded_cut_matches() {
    let path = format!(
        "{}/tests/fixtures/version-cut.v1.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let Ok(raw) = std::fs::read_to_string(&path) else {
        assert_ne!(
            std::env::var("VERSION_CUT_ORACLE_REQUIRED").as_deref(),
            Ok("1"),
            "{path} is not recorded"
        );
        eprintln!("skipped: {path} is not recorded (generate_version_cut_fixtures.cjs)");
        return;
    };
    let f: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(f["TOP_K"], TOP_K);
    let dir = tempfile::tempdir().unwrap();
    let conn = open(dir.path(), "cut", &f["snapshot"]);
    let target = Target {
        profile: f["target"]["profile"].as_str().unwrap(),
        model: f["target"]["model"].as_str().unwrap(),
    };
    let node = |v: &Value| -> Vec<(String, String, f64)> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|h| {
                (
                    h["file"].as_str().unwrap().to_owned(),
                    h["body"].as_str().unwrap().to_owned(),
                    h["score"].as_f64().unwrap(),
                )
            })
            .collect()
    };
    let mut differ = 0;
    let searches = f["searches"].as_array().unwrap();
    assert!(!searches.is_empty());
    for s in searches {
        let q = s["query"].as_str().unwrap();
        let v = versions(&s["versions"]);
        assert!(!v.is_empty(), "{q}: the recording has pending versions");
        let query = query_of(s);
        for (key, cut) in [
            ("today", VersionCut::AfterLimit),
            ("in_sql", VersionCut::InSql),
        ] {
            let got = triples(search_cut(&conn, target, &query, TOP_K, &v, cut).unwrap());
            assert_eq!(tie_sorted(got), tie_sorted(node(&s[key])), "{q}/{key}");
        }
        if s["today"] != s["in_sql"] {
            differ += 1;
        }
    }
    assert!(differ > 0, "the recording shows noevia#2518 at least once");
}
