//! Replays the recording of the frozen Python backends (tests/generate_fixtures.py) against the
//! port. The fixture is `tests/fixtures/corpus-backend.json`, or the file named by
//! `DIARY_CORPUS_BACKEND_FIXTURES` (CI records a fresh one and replays it before comparing).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use diary_corpus_backend::error::os_class;
use diary_corpus_backend::factory::backend_spec;
use diary_corpus_backend::guard::{LegacyWriteGuard, MigrationGate};
use diary_corpus_backend::py::{dumps_sorted, truthy};
use diary_corpus_backend::snapshot::{corpus_settings, snapshot};
use diary_corpus_backend::volume::tenant_volume;
use diary_corpus_backend::{CorpusBackend, Entry, Error, LocalBackend, Put, PutOutcome};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::time::{Duration, SystemTime};

fn fixtures() -> Value {
    let path = std::env::var_os("DIARY_CORPUS_BACKEND_FIXTURES")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/corpus-backend.json")
        });
    let text =
        fs::read_to_string(&path).unwrap_or_else(|e| panic!("fixture {}: {e}", path.display()));
    serde_json::from_str(&text).expect("fixture json")
}

struct Tmp {
    _dir: tempfile::TempDir,
    path: String,
}

impl Tmp {
    fn new() -> Self {
        // The recorder runs under umask 0o022 and records file modes; pin it so a host umask
        // (0o002 on some builders) cannot change the modes of files the cases create (#3075).
        static UMASK: std::sync::Once = std::sync::Once::new();
        UMASK.call_once(|| {
            rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o022));
        });
        let dir = tempfile::Builder::new().prefix("r17-").tempdir().unwrap();
        let path = dir
            .path()
            .canonicalize()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        Self { _dir: dir, path }
    }

    fn expand(&self, s: &str) -> String {
        s.replace("$TMP", &self.path)
            .replace("$UID", &uid().to_string())
    }

    fn sub(&self, v: &Value) -> Value {
        match v {
            Value::String(s) => Value::String(s.replace(&self.path, "$TMP")),
            Value::Array(a) => Value::Array(a.iter().map(|x| self.sub(x)).collect()),
            Value::Object(o) => {
                Value::Object(o.iter().map(|(k, x)| (k.clone(), self.sub(x))).collect())
            }
            other => other.clone(),
        }
    }

    fn join(&self, rel: &str) -> std::path::PathBuf {
        Path::new(&self.path).join(rel)
    }
}

fn uid() -> u32 {
    fs::metadata(env!("CARGO_MANIFEST_DIR"))
        .map(|m| m.uid())
        .unwrap_or(0)
}

fn setup(fs_steps: &Value, tmp: &Tmp) {
    for step in fs_steps.as_array().unwrap() {
        if let Some(p) = step.get("mkdir").and_then(Value::as_str) {
            fs::create_dir_all(tmp.join(p)).unwrap();
        } else if let Some(p) = step.get("write").and_then(Value::as_str) {
            let path = tmp.join(p);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let data = match step.get("b64").and_then(Value::as_str) {
                Some(b) => STANDARD.decode(b).unwrap(),
                None => step
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .as_bytes()
                    .to_vec(),
            };
            fs::write(path, data).unwrap();
        } else if let Some(p) = step.get("symlink").and_then(Value::as_str) {
            std::os::unix::fs::symlink(tmp.expand(step["target"].as_str().unwrap()), tmp.join(p))
                .unwrap();
        } else if let Some(p) = step.get("chmod").and_then(Value::as_str) {
            fs::set_permissions(
                tmp.join(p),
                fs::Permissions::from_mode(step["mode"].as_u64().unwrap() as u32),
            )
            .unwrap();
        } else {
            panic!("setup step {step}");
        }
    }
}

fn touch_all(dir: &Path, ns: u64) {
    let when =
        SystemTime::UNIX_EPOCH + Duration::new(ns / 1_000_000_000, (ns % 1_000_000_000) as u32);
    let times = fs::FileTimes::new().set_accessed(when).set_modified(when);
    for item in fs::read_dir(dir).unwrap() {
        let path = item.unwrap().path();
        let meta = fs::symlink_metadata(&path).unwrap();
        if meta.file_type().is_symlink() {
            continue; // the link's own times are never read: listings stat the target
        }
        if meta.is_dir() {
            touch_all(&path, ns);
        }
        fs::File::open(&path).unwrap().set_times(times).unwrap();
    }
}

/// The recorder's `tree()`: os.walk order (sorted, links not followed), lstat modes.
fn tree(tmp: &Tmp) -> Value {
    fn walk(base: &Path, tmp: &Tmp, rows: &mut Vec<Value>) {
        let mut names: Vec<String> = fs::read_dir(base)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        let mut dirs = Vec::new();
        for name in &names {
            let path = base.join(name);
            let rel = path
                .strip_prefix(&tmp.path)
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned();
            let lmeta = fs::symlink_metadata(&path).unwrap();
            if lmeta.file_type().is_symlink() {
                let target = fs::read_link(&path).unwrap().to_str().unwrap().to_owned();
                rows.push(json!({"path": rel, "kind": "link", "target": tmp.sub(&json!(target))}));
                // os.walk lists a link to a directory but does not descend into it.
            } else if lmeta.is_dir() {
                rows.push(json!({"path": rel, "kind": "dir"}));
                dirs.push(path);
            } else {
                let data = fs::read(&path).unwrap();
                rows.push(
                    json!({"path": rel, "kind": "file", "mode": lmeta.mode() & 0o7777,
                    "sha256": hex(&Sha256::digest(&data)), "size": data.len()}),
                );
            }
        }
        for dir in dirs {
            walk(&dir, tmp, rows);
        }
    }
    let mut rows = Vec::new();
    walk(Path::new(&tmp.path), tmp, &mut rows);
    Value::Array(rows)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Compare a port result with the recorded `{"value": …}` / `{"error": …}`.
fn check(case: &str, tmp: Option<&Tmp>, expected: &Value, got: Result<Value, Error>) {
    let sub = |v: &Value| tmp.map_or_else(|| v.clone(), |t| t.sub(v));
    match (expected.get("value"), expected.get("error"), got) {
        (Some(want), None, Ok(value)) => assert_eq!(sub(&value), *want, "{case}: value"),
        (None, Some(want), Err(err)) => {
            let got = sub(&err.to_json());
            match want.get("errno").and_then(Value::as_i64) {
                Some(errno) => {
                    assert_eq!(
                        got.get("errno").and_then(Value::as_i64),
                        Some(errno),
                        "{case}: errno {got} vs {want}"
                    );
                    assert_eq!(
                        os_class(errno as i32),
                        want["type"].as_str().unwrap(),
                        "{case}: class"
                    );
                    assert_eq!(
                        got.get("filename"),
                        want.get("filename"),
                        "{case}: filename {got} vs {want}"
                    );
                    assert_eq!(
                        got.get("filename2"),
                        want.get("filename2"),
                        "{case}: filename2"
                    );
                }
                None => {
                    assert_eq!(
                        err.py_type(),
                        want["type"].as_str().unwrap(),
                        "{case}: type {got} vs {want}"
                    );
                    assert_eq!(got.get("message"), want.get("message"), "{case}: message");
                }
            }
        }
        (_, _, got) => panic!("{case}: expected {expected}, got {got:?}"),
    }
}

#[test]
fn sources_are_pinned() {
    let f = fixtures();
    let sources = f["sources"].as_object().unwrap();
    for name in [
        "dedicated_storage.py",
        "local_storage.py",
        "storage.py",
        "diary_migration.py",
        "managed_storage.py",
    ] {
        assert_eq!(sources[name].as_str().map(str::len), Some(64), "{name}");
    }
}

#[test]
fn tenant_volumes() {
    let f = fixtures();
    let cases = f["volume_cases"].as_array().unwrap();
    assert!(cases.len() >= 50);
    // Named difference D5: JSON Python reads but serde_json refuses.
    let refused_here = ["raw-big-uid"];
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let tmp = Tmp::new();
        setup(&case["fs"], &tmp);
        let env = case["env"].as_str().map(|e| tmp.expand(e));
        let got = tenant_volume(env.as_deref(), case["user_id"].as_str().unwrap())
            .map(|v| json!({"volume": v}));
        let expected = &case["expected"];
        if refused_here.contains(&name) {
            assert_eq!(
                got,
                Err(Error::StorageUnavailable(
                    diary_corpus_backend::error::INVALID.into()
                )),
                "{name}: named difference"
            );
            assert!(
                expected.get("volume").is_some(),
                "{name}: Python accepts it"
            );
            continue;
        }
        let expected = match expected.get("volume") {
            Some(v) => json!({"value": {"volume": v}}),
            None => expected.clone(),
        };
        check(name, Some(&tmp), &expected, got);
    }
}

fn bytes_json(read: Option<(Vec<u8>, Option<String>)>) -> Value {
    match read {
        None => json!({"b64": null, "version": null}),
        Some((d, v)) => json!({"b64": STANDARD.encode(d), "version": v}),
    }
}

#[test]
fn local_backend() {
    let f = fixtures();
    let fixed_ns = f["fixed_ns"].as_u64().unwrap();
    for case in f["local_cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let tmp = Tmp::new();
        setup(&case["fs"], &tmp);
        let opened = &case["open"];
        let root = tmp.expand(opened["root"].as_str().unwrap());
        let identity = opened
            .get("volume_identity")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let reader_uid = opened
            .get("reader_uid")
            .and_then(Value::as_str)
            .map(|u| tmp.expand(u).parse::<u32>().unwrap());
        let steps = case["steps"].as_array().unwrap();
        let backend = match LocalBackend::open(&root, identity.as_deref(), reader_uid) {
            Ok(b) => {
                let root = String::from_utf8(b.root().to_vec()).unwrap();
                assert_eq!(
                    tmp.sub(&json!({"root": root})),
                    steps[0]["expected"],
                    "{name}/open"
                );
                b
            }
            Err(e) => {
                check(
                    &format!("{name}/open"),
                    Some(&tmp),
                    &steps[0]["expected"],
                    Err(e),
                );
                assert_eq!(steps.len(), 1, "{name}: steps after a failed open");
                continue;
            }
        };
        for (i, step) in steps.iter().enumerate().skip(1) {
            let op = step["op"].as_str().unwrap();
            let label = format!("{name}/{i}:{op}");
            let path = step.get("path").and_then(Value::as_str).unwrap_or_default();
            let got: Result<Value, Error> = match op {
                "tree" => Ok(tree(&tmp)),
                "touch_all" => {
                    touch_all(Path::new(&tmp.path), fixed_ns);
                    Ok(Value::Null)
                }
                "corrupt_marker" => {
                    fs::write(
                        Path::new(&root).join(".noevia-diary-volume"),
                        "someone-else",
                    )
                    .unwrap();
                    Ok(Value::Null)
                }
                "close" => {
                    backend.close();
                    Ok(Value::Null)
                }
                "get" => backend.get(path).map(bytes_json),
                "get_bounded" => backend
                    .get_bounded(path, step["limit"].as_i64().unwrap())
                    .map(bytes_json),
                "get_text" => backend.get_text(path).map(|r| match r {
                    None => json!({"text": null, "version": null}),
                    Some((t, v)) => json!({"text": t, "version": v}),
                }),
                "put" => {
                    let put = Put {
                        if_match: step
                            .get("if_match")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        if_none_match: step
                            .get("if_none_match")
                            .and_then(Value::as_str)
                            .unwrap_or("*")
                            .to_owned(),
                        max_retries: 5,
                    };
                    let data = STANDARD.decode(step["b64"].as_str().unwrap()).unwrap();
                    backend
                        .put(path, &data, &put)
                        .map(|o| json!({"ok": o.ok, "version": o.version, "status": o.status}))
                }
                "create_directory" => backend.create_directory(path).map(|()| Value::Null),
                "exists" => backend.exists(path).map(Value::Bool),
                "list_dir" => backend
                    .list_dir(path)
                    .map(|e| serde_json::to_value(e).unwrap()),
                other => panic!("{label}: unknown op {other}"),
            };
            check(&label, Some(&tmp), &step["expected"], got);
        }
    }
}

#[test]
fn backend_factory() {
    let f = fixtures();
    for case in f["factory_cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        check(
            name,
            None,
            &case["expected"],
            backend_spec(&case["config"]).map(|s| s.as_call()),
        );
    }
}

#[test]
fn corpus_settings_cases() {
    let f = fixtures();
    for case in f["settings_cases"].as_array().unwrap() {
        assert_eq!(
            Value::Object(corpus_settings(&case["config"])),
            case["expected"],
            "{}",
            case["config"]
        );
    }
}

/// The recorder's MemoryBackend: rows read with Python dict semantics.
struct Memory {
    listings: BTreeMap<String, Vec<Value>>,
    files: BTreeMap<String, Vec<u8>>,
    bounded: bool,
    calls: RefCell<Vec<Value>>,
}

impl Memory {
    fn from_spec(spec: &Value, bounded: bool) -> Self {
        let mut listings: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        if let Some(l) = spec.get("listings").and_then(Value::as_object) {
            for (k, v) in l {
                listings.insert(k.clone(), v.as_array().unwrap().clone());
            }
        }
        if let Some(fs) = spec.get("files").and_then(Value::as_object) {
            for (k, v) in fs {
                files.insert(k.clone(), STANDARD.decode(v.as_str().unwrap()).unwrap());
            }
        }
        if let Some(sized) = spec.get("sized").and_then(Value::as_object) {
            for (k, v) in sized {
                files.insert(
                    k.clone(),
                    vec![v["byte"].as_u64().unwrap() as u8; v["size"].as_u64().unwrap() as usize],
                );
            }
        }
        if let Some(wide) = spec.get("wide_dirs") {
            let parent = wide["parent"].as_str().unwrap();
            let rows = (0..wide["count"].as_u64().unwrap())
                .map(|i| json!({"name": format!("d{i}"), "path": format!("{parent}/d{i}").trim_start_matches('/'), "is_dir": true}))
                .collect();
            listings.insert(parent.to_owned(), rows);
        }
        if let Some(many) = spec.get("many_files") {
            let parent = many["parent"].as_str().unwrap();
            let rows = listings.entry(parent.to_owned()).or_default();
            for i in 0..many["count"].as_u64().unwrap() {
                let path = format!("{parent}/f{i}.md")
                    .trim_start_matches('/')
                    .to_owned();
                rows.push(json!({"name": format!("f{i}.md"), "path": path, "is_dir": false}));
                files.insert(path, b"x".to_vec());
            }
        }
        Self {
            listings,
            files,
            bounded,
            calls: RefCell::new(Vec::new()),
        }
    }

    fn read(&self, path: &str) -> Option<(Vec<u8>, Option<String>)> {
        self.files
            .get(path)
            .map(|d| (d.clone(), Some("\"e\"".to_owned())))
    }
}

impl CorpusBackend for Memory {
    fn get(&self, path: &str) -> Result<Option<(Vec<u8>, Option<String>)>, Error> {
        self.calls.borrow_mut().push(json!(["get", path]));
        Ok(self.read(path))
    }

    fn bounded(&self) -> bool {
        self.bounded
    }

    fn get_bounded(
        &self,
        path: &str,
        limit: i64,
    ) -> Result<Option<(Vec<u8>, Option<String>)>, Error> {
        self.calls
            .borrow_mut()
            .push(json!(["get_bounded", path, limit]));
        match self.read(path) {
            Some((d, _)) if d.len() as i64 > limit => {
                Err(Error::Value("Import file exceeds its safety limit".into()))
            }
            other => Ok(other),
        }
    }

    fn put(&self, _: &str, _: &[u8], _: &Put) -> Result<PutOutcome, Error> {
        unreachable!("snapshot never writes")
    }

    fn exists(&self, _: &str) -> Result<bool, Error> {
        unreachable!("snapshot never asks")
    }

    fn list_dir(&self, path: &str) -> Result<Vec<Entry>, Error> {
        self.calls.borrow_mut().push(json!(["list_dir", path]));
        let text = |row: &Value, key: &str| {
            row.get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        Ok(self
            .listings
            .get(path)
            .map(|rows| {
                rows.iter()
                    .map(|row| Entry {
                        name: text(row, "name"),
                        path: text(row, "path"),
                        etag: None,
                        lastmod: Value::Null,
                        is_dir: row.get("is_dir").is_some_and(truthy),
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    fn close(&self) {}
}

fn snapshot_json(
    result: Result<
        (
            BTreeMap<String, Vec<u8>>,
            diary_corpus_backend::snapshot::Report,
        ),
        Error,
    >,
) -> Result<Value, Error> {
    result.map(|(files, report)| {
        let files: Map<String, Value> = files
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    json!({"size": v.len(), "sha256": hex(&Sha256::digest(v))}),
                )
            })
            .collect();
        json!({"files": files, "report": report.to_json()})
    })
}

/// Snapshot expectations hold `files` + `report` at the top level, not under "value".
fn snapshot_expected(expected: &Value) -> Value {
    if expected.get("error").is_some() {
        expected.clone()
    } else {
        json!({"value": expected})
    }
}

#[test]
fn import_snapshot_over_listings() {
    let f = fixtures();
    let cases = f["snapshot_cases"].as_array().unwrap();
    assert!(cases.len() >= 50);
    for case in cases {
        let label = format!(
            "{}/bounded={}",
            case["name"].as_str().unwrap(),
            case["bounded"]
        );
        let backend = Memory::from_spec(&case["spec"], case["bounded"].as_bool().unwrap());
        let got = snapshot(
            &backend,
            case["prefix"].as_str().unwrap(),
            case["allow_empty"].as_bool().unwrap(),
        );
        check(
            &label,
            None,
            &snapshot_expected(&case["expected"]),
            snapshot_json(got),
        );
        let calls = Value::Array(backend.calls.borrow().clone());
        let calls = if calls.as_array().unwrap().len() <= 64 {
            calls
        } else {
            json!({"count": calls.as_array().unwrap().len(), "sha256": hex(&Sha256::digest(dumps_sorted(&calls).as_bytes()))})
        };
        assert_eq!(calls, case["calls"], "{label}: backend calls");
    }
}

#[test]
fn import_snapshot_over_local_folders() {
    let f = fixtures();
    for case in f["local_snapshot_cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let tmp = Tmp::new();
        setup(&case["fs"], &tmp);
        let backend = LocalBackend::open(&format!("{}/c", tmp.path), None, None).unwrap();
        let got = snapshot(&backend, case["prefix"].as_str().unwrap(), false);
        check(
            name,
            Some(&tmp),
            &snapshot_expected(&case["expected"]),
            snapshot_json(got),
        );
    }
}

struct Gate {
    active: bool,
    events: RefCell<Vec<Value>>,
}

impl MigrationGate for Gate {
    fn locked<R>(&self, f: &mut dyn FnMut() -> Result<R, Error>) -> Result<R, Error> {
        self.events.borrow_mut().push(json!("lock"));
        let out = f();
        self.events.borrow_mut().push(json!("unlock"));
        out
    }

    fn active(&self) -> Result<bool, Error> {
        self.events.borrow_mut().push(json!("active"));
        Ok(self.active)
    }
}

struct Logged {
    with_dir: bool,
    events: RefCell<Vec<Value>>,
}

impl CorpusBackend for Logged {
    fn get(&self, path: &str) -> Result<Option<(Vec<u8>, Option<String>)>, Error> {
        self.events.borrow_mut().push(json!(["get", path]));
        Ok(Some((b"x".to_vec(), Some("\"v\"".into()))))
    }

    fn put(&self, path: &str, data: &[u8], put: &Put) -> Result<PutOutcome, Error> {
        let kwargs = match &put.if_match {
            Some(m) => json!({"if_match": m}),
            None => json!({}),
        };
        self.events
            .borrow_mut()
            .push(json!(["put", path, STANDARD.encode(data), kwargs]));
        Ok(PutOutcome {
            ok: true,
            version: Some("\"v\"".into()),
            status: 201,
        })
    }

    fn can_create_directory(&self) -> bool {
        self.with_dir
    }

    fn create_directory(&self, path: &str) -> Result<(), Error> {
        self.events
            .borrow_mut()
            .push(json!(["create_directory", path]));
        Ok(())
    }

    fn exists(&self, _: &str) -> Result<bool, Error> {
        Ok(true)
    }

    fn list_dir(&self, _: &str) -> Result<Vec<Entry>, Error> {
        Ok(Vec::new())
    }

    fn close(&self) {}
}

#[test]
fn legacy_write_guard() {
    let f = fixtures();
    for case in f["guard_cases"].as_array().unwrap() {
        let op = case["op"].as_str().unwrap();
        let with_dir = case["backend_has_create_directory"].as_bool().unwrap();
        let label = format!("guard/{op}/active={}/dir={with_dir}", case["active"]);
        let guard = LegacyWriteGuard::new(
            Logged {
                with_dir,
                events: RefCell::new(Vec::new()),
            },
            Gate {
                active: case["active"].as_bool().unwrap(),
                events: RefCell::new(Vec::new()),
            },
        );
        let expected = &case["expected"];
        let got = match op {
            "put" => {
                let put = Put {
                    if_match: Some("\"v\"".into()),
                    ..Put::default()
                };
                guard
                    .put("a.md", b"x", &put)
                    .map(|o| json!([o.ok, o.version, o.status]))
            }
            "create_directory" if !guard.can_create_directory() => {
                assert_eq!(expected["error"]["type"], "AttributeError", "{label}");
                assert_eq!(
                    *guard.managed.events.borrow(),
                    Vec::<Value>::new(),
                    "{label}"
                );
                continue;
            }
            // Python returns the wrapped call's value ("made" in the recorder's fake).
            "create_directory" => guard.create_directory("d").map(|()| json!("made")),
            "write_transaction" => guard
                .write_transaction(&mut || {
                    guard.managed.events.borrow_mut().push(json!("body"));
                    Ok(())
                })
                .map(|()| Value::Null),
            "get" => {
                let first = guard.get("a.md").unwrap().unwrap();
                let second = guard.get("a.md").unwrap().unwrap();
                Ok(json!([STANDARD.encode(first.0), second.1]))
            }
            other => panic!("{other}"),
        };
        check(&label, None, expected, got);
        assert_eq!(
            Value::Array(guard.managed.events.borrow().clone()),
            case["managed_events"],
            "{label}: lock events"
        );
        assert_eq!(
            Value::Array(guard.backend.events.borrow().clone()),
            case["backend_events"],
            "{label}: backend events"
        );
    }
}

#[test]
fn tenant_corpus_choice() {
    let f = fixtures();
    let cases = f["tenant_cases"].as_array().unwrap();
    assert!(cases.len() >= 30);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let tmp = Tmp::new();
        setup(&case["fs"], &tmp);
        let expand = |v: &Value| -> Value {
            serde_json::from_str(&tmp.expand(&serde_json::to_string(v).unwrap())).unwrap()
        };
        let base = expand(&case["base"]);
        let tenant_root = Path::new(&tmp.path).join("users/t");
        fs::create_dir_all(&tenant_root).unwrap();
        let volume = expand(&case["volume"]);
        let got = diary_corpus_backend::tenant::tenant_corpus(
            &base,
            "0f8e2d1c-3b4a-4c5d-9e6f-a1b2c3d4e5f6",
            Some(&case["descriptor"]).filter(|d| !d.is_null()),
            volume.as_object(),
            case["legacy_owner"].as_bool().unwrap(),
            &tenant_root,
        )
        .map(|t| json!({"cfg": t.cfg, "fresh": t.fresh}));
        check(name, Some(&tmp), &case["expected"], got);
    }
}
