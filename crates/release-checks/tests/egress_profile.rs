//! check-egress-native-profile.py: the cases of noevia deploy/tests/test_egress_native_profile.py (every reject and
//! accept, the Makefile entry test aside: it runs make, not the validator) through the library, then a differential
//! against the verbatim script (`fixtures/check-egress-native-profile.py`) over those cases and further shape
//! mutations: the same exit code for every case, and the same line wherever the script's answer is a rule's
//! refusal, a missing key or the pass. Skips the differential with a note without python3.
#![cfg(unix)]

use release_checks::egress_profile::{run, validate, Fail, TARGET};
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

struct Project {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

fn project() -> Option<Project> {
    let dir = tempfile::tempdir().ok()?;
    let root = dir.path().join("proj");
    std::fs::create_dir_all(root.join("deploy/egress-proxy")).ok()?;
    std::fs::write(
        root.join("deploy/egress-proxy/Dockerfile"),
        "FROM scratch\n",
    )
    .ok()?;
    Some(Project { _dir: dir, root })
}

/// The test's `rendered()`.
fn rendered(root: &Path) -> Value {
    let source = "/operator/prepared/native-egress";
    let mount = json!({"type": "bind", "source": source, "target": TARGET, "read_only": true, "bind": {"create_host_path": false}});
    let mut web_mount = mount.clone();
    if let Some(m) = web_mount.as_object_mut() {
        m.insert("read_only".into(), json!(false));
    }
    let key = format!("{TARGET}/current.key");
    json!({"networks": {"code": {"internal": true}}, "services": {
        "egress-rs": {"build": {"target": "native-control", "context": root.join("deploy/egress-proxy").to_string_lossy()},
            "command": ["--native-control-v1"], "group_add": ["1006"],
            "networks": {"default": {}, "code": {"aliases": ["egress-rs-code"]}},
            "environment": {"CODE_EGRESS_BIND": "egress-rs-code", "CODE_EGRESS_PORT": "8040", "CODE_EGRESS_CONTROL_KEY_FILE": key,
                "CODE_EGRESS_CONTROL_KEY_UID": "0", "CODE_EGRESS_CONTROL_KEY_GID": "1006"},
            "volumes": [mount]},
        "web": {"networks": {"default": {}, "code": {"aliases": ["egress"]}},
            "environment": {"CODE_EGRESS_IMPL": "rust", "CODE_EGRESS_RUST_HOST": "egress-rs-code", "CODE_EGRESS_PORT": "8040",
                "CODE_EGRESS_CONTROL_KEY_FILE": key, "CODE_EGRESS_KEY_UID": "0", "CODE_EGRESS_KEY_GID": "1006"},
            "volumes": [web_mount]},
        "code-sandbox": {"networks": {"code": {}}, "volumes": [{"type": "volume", "source": "workspaces", "target": "/workspaces"}]}}})
}

/// Sets `value` at a `/`-separated pointer (numbers index arrays), creating nothing; `None` removes the key.
fn set(v: &mut Value, pointer: &str, value: Option<Value>) {
    let (parent, last) = match pointer.rsplit_once('/') {
        Some(p) => p,
        None => return,
    };
    let Some(target) = v.pointer_mut(parent) else {
        return;
    };
    match (target, value) {
        (Value::Object(m), Some(x)) => {
            m.insert(last.to_owned(), x);
        }
        (Value::Object(m), None) => {
            m.remove(last);
        }
        (Value::Array(a), Some(x)) => {
            if let Some(slot) = last.parse::<usize>().ok().and_then(|i| a.get_mut(i)) {
                *slot = x;
            }
        }
        _ => {}
    }
}

type Mutation = (&'static str, Option<Value>);

/// Every mutation the Python test rejects, then shape and semantics cases beyond it.
fn mutations(root: &Path) -> Vec<(String, Vec<Mutation>)> {
    let outside = root
        .parent()
        .and_then(Path::parent)
        .unwrap_or(Path::new("/"))
        .join("deploy/egress-proxy");
    let state = "/services/web/environment/CODE_EGRESS_ISSUER_STATE_FILE";
    let mut v: Vec<(String, Vec<Mutation>)> = vec![
        (
            "impl node".into(),
            vec![(
                "/services/web/environment/CODE_EGRESS_IMPL",
                Some(json!("node")),
            )],
        ),
        (
            "target release".into(),
            vec![("/services/egress-rs/build/target", Some(json!("release")))],
        ),
        (
            "command empty".into(),
            vec![("/services/egress-rs/command", Some(json!([])))],
        ),
        (
            "grant key".into(),
            vec![(
                "/services/web/environment/CODE_EGRESS_GRANT_KEY_FILE",
                Some(json!("/old/key")),
            )],
        ),
        (
            "web port".into(),
            vec![(
                "/services/web/environment/CODE_EGRESS_PORT",
                Some(json!("8041")),
            )],
        ),
        (
            "native uid".into(),
            vec![(
                "/services/egress-rs/environment/CODE_EGRESS_CONTROL_KEY_UID",
                Some(json!("65532")),
            )],
        ),
        (
            "group_add empty".into(),
            vec![("/services/egress-rs/group_add", Some(json!([])))],
        ),
        (
            "web key file".into(),
            vec![(
                "/services/web/environment/CODE_EGRESS_CONTROL_KEY_FILE",
                Some(json!("/old/grant.key")),
            )],
        ),
        (
            "native state".into(),
            vec![(
                "/services/egress-rs/environment/CODE_EGRESS_ISSUER_STATE_FILE",
                Some(json!(format!("{TARGET}/issuer/s.json"))),
            )],
        ),
        (
            "ports".into(),
            vec![("/services/egress-rs/ports", Some(json!(["8040:8040"])))],
        ),
        (
            "alias on default".into(),
            vec![(
                "/services/web/networks/default/aliases",
                Some(json!(["egress-rs-code"])),
            )],
        ),
        (
            "bind egress-rs".into(),
            vec![(
                "/services/egress-rs/environment/CODE_EGRESS_BIND",
                Some(json!("egress-rs")),
            )],
        ),
        (
            "create_host_path".into(),
            vec![(
                "/services/web/volumes/0/bind/create_host_path",
                Some(json!(true)),
            )],
        ),
        (
            "native writable".into(),
            vec![(
                "/services/egress-rs/volumes/0/read_only",
                Some(json!(false)),
            )],
        ),
        (
            "web source".into(),
            vec![(
                "/services/web/volumes/0/source",
                Some(json!("/different/key")),
            )],
        ),
        (
            "web type".into(),
            vec![("/services/web/volumes/0/type", Some(json!("volume")))],
        ),
        (
            "context outside".into(),
            vec![(
                "/services/egress-rs/build/context",
                Some(json!(outside.to_string_lossy())),
            )],
        ),
        (
            "context relative".into(),
            vec![(
                "/services/egress-rs/build/context",
                Some(json!("./deploy/egress-proxy")),
            )],
        ),
        (
            "dockerfile other".into(),
            vec![(
                "/services/egress-rs/build/dockerfile",
                Some(json!("other.Dockerfile")),
            )],
        ),
        (
            "sandbox key mount".into(),
            vec![("/services/code-sandbox/volumes/1", None)],
        ),
    ];
    for bad in [
        "/app/server/ui-data/code-egress-issuer.json".to_owned(),
        "/tmp/state.json".to_owned(),
        format!("{TARGET}/../x/state.json"),
        format!("{TARGET}-other/state.json"),
        format!("{TARGET}/./issuer/state.json"),
    ] {
        v.push((format!("state {bad}"), vec![(state, Some(json!(bad)))]));
    }
    // Beyond the Python test: Python value semantics and shapes.
    let more: Vec<(&str, Vec<Mutation>)> = vec![
        (
            "ok: state inside",
            vec![(
                state,
                Some(json!(format!("{TARGET}/issuer/code-egress-issuer.json"))),
            )],
        ),
        ("ok: state empty", vec![(state, Some(json!("")))]),
        ("ok: state null", vec![(state, Some(Value::Null))]),
        ("state false", vec![(state, Some(json!(false)))]),
        (
            "ok: numeric port both",
            vec![
                (
                    "/services/egress-rs/environment/CODE_EGRESS_PORT",
                    Some(json!(8040)),
                ),
                (
                    "/services/web/environment/CODE_EGRESS_PORT",
                    Some(json!(8040)),
                ),
            ],
        ),
        (
            "ok: numeric port one side",
            vec![(
                "/services/egress-rs/environment/CODE_EGRESS_PORT",
                Some(json!(8040)),
            )],
        ),
        (
            "float port",
            vec![
                (
                    "/services/egress-rs/environment/CODE_EGRESS_PORT",
                    Some(json!(8040.0)),
                ),
                (
                    "/services/web/environment/CODE_EGRESS_PORT",
                    Some(json!(8040.0)),
                ),
            ],
        ),
        (
            "port zero",
            vec![
                (
                    "/services/egress-rs/environment/CODE_EGRESS_PORT",
                    Some(json!("0")),
                ),
                (
                    "/services/web/environment/CODE_EGRESS_PORT",
                    Some(json!("0")),
                ),
            ],
        ),
        (
            "port 65536",
            vec![
                (
                    "/services/egress-rs/environment/CODE_EGRESS_PORT",
                    Some(json!("65536")),
                ),
                (
                    "/services/web/environment/CODE_EGRESS_PORT",
                    Some(json!("65536")),
                ),
            ],
        ),
        (
            "ok: port 08040 both",
            vec![
                (
                    "/services/egress-rs/environment/CODE_EGRESS_PORT",
                    Some(json!("08040")),
                ),
                (
                    "/services/web/environment/CODE_EGRESS_PORT",
                    Some(json!("08040")),
                ),
            ],
        ),
        (
            "port unicode digits",
            vec![
                (
                    "/services/egress-rs/environment/CODE_EGRESS_PORT",
                    Some(json!("٨٠٤٠")),
                ),
                (
                    "/services/web/environment/CODE_EGRESS_PORT",
                    Some(json!("٨٠٤٠")),
                ),
            ],
        ),
        (
            "port bool",
            vec![
                (
                    "/services/egress-rs/environment/CODE_EGRESS_PORT",
                    Some(json!(true)),
                ),
                (
                    "/services/web/environment/CODE_EGRESS_PORT",
                    Some(json!(true)),
                ),
            ],
        ),
        (
            "gid zero",
            vec![
                (
                    "/services/web/environment/CODE_EGRESS_KEY_GID",
                    Some(json!("0")),
                ),
                (
                    "/services/egress-rs/environment/CODE_EGRESS_CONTROL_KEY_GID",
                    Some(json!("0")),
                ),
                ("/services/egress-rs/group_add", Some(json!(["0"]))),
            ],
        ),
        (
            "uid 4294967295",
            vec![
                (
                    "/services/web/environment/CODE_EGRESS_KEY_UID",
                    Some(json!("4294967295")),
                ),
                (
                    "/services/egress-rs/environment/CODE_EGRESS_CONTROL_KEY_UID",
                    Some(json!("4294967295")),
                ),
            ],
        ),
        (
            "ok: group_add ints",
            vec![("/services/egress-rs/group_add", Some(json!([1006])))],
        ),
        (
            "ok: group_add string with the gid's chars",
            vec![
                (
                    "/services/web/environment/CODE_EGRESS_KEY_GID",
                    Some(json!("1")),
                ),
                (
                    "/services/egress-rs/environment/CODE_EGRESS_CONTROL_KEY_GID",
                    Some(json!("1")),
                ),
                ("/services/egress-rs/group_add", Some(json!("1006"))),
            ],
        ),
        (
            "group_add number",
            vec![("/services/egress-rs/group_add", Some(json!(1006)))],
        ),
        (
            "ok: aliases as a string containing bind",
            vec![(
                "/services/egress-rs/networks/code/aliases",
                Some(json!("x-egress-rs-code-y")),
            )],
        ),
        (
            "aliases as a number",
            vec![("/services/egress-rs/networks/code/aliases", Some(json!(5)))],
        ),
        (
            "ok: aliases as an object",
            vec![(
                "/services/egress-rs/networks/code/aliases",
                Some(json!({"egress-rs-code": 1})),
            )],
        ),
        (
            "ok: default network null",
            vec![("/services/web/networks/default", Some(Value::Null))],
        ),
        (
            "default network a list",
            vec![(
                "/services/web/networks/default",
                Some(json!(["egress-rs-code"])),
            )],
        ),
        (
            "internal 1",
            vec![("/networks/code/internal", Some(json!(1)))],
        ),
        ("internal missing", vec![("/networks/code/internal", None)]),
        ("services missing", vec![("/services", None)]),
        ("web missing", vec![("/services/web", None)]),
        (
            "ok: ports empty",
            vec![("/services/egress-rs/ports", Some(json!([])))],
        ),
        (
            "command string",
            vec![(
                "/services/egress-rs/command",
                Some(json!("--native-control-v1")),
            )],
        ),
        (
            "bind empty",
            vec![(
                "/services/egress-rs/environment/CODE_EGRESS_BIND",
                Some(json!("")),
            )],
        ),
        (
            "bind number",
            vec![(
                "/services/egress-rs/environment/CODE_EGRESS_BIND",
                Some(json!(7)),
            )],
        ),
        (
            "read_only 1",
            vec![("/services/egress-rs/volumes/0/read_only", Some(json!(1)))],
        ),
        (
            "ok: web read_only absent",
            vec![("/services/web/volumes/0/read_only", None)],
        ),
        (
            "native read_only absent",
            vec![("/services/egress-rs/volumes/0/read_only", None)],
        ),
        (
            "bind opts null",
            vec![("/services/web/volumes/0/bind", Some(Value::Null))],
        ),
        (
            "create_host_path absent",
            vec![("/services/web/volumes/0/bind/create_host_path", None)],
        ),
        (
            "source relative",
            vec![
                ("/services/web/volumes/0/source", Some(json!("rel/key"))),
                (
                    "/services/egress-rs/volumes/0/source",
                    Some(json!("rel/key")),
                ),
            ],
        ),
        (
            "volumes null",
            vec![("/services/code-sandbox/volumes", Some(Value::Null))],
        ),
        (
            "other volume a string",
            vec![(
                "/services/code-sandbox/volumes/0",
                Some(json!("workspaces:/workspaces")),
            )],
        ),
        (
            "other volume same source",
            vec![(
                "/services/code-sandbox/volumes/0/source",
                Some(json!("/operator/prepared/native-egress")),
            )],
        ),
        (
            "context a number",
            vec![("/services/egress-rs/build/context", Some(json!(5)))],
        ),
        (
            "ok: aliases hold 1.0 for a bind of 1",
            vec![
                (
                    "/services/egress-rs/environment/CODE_EGRESS_BIND",
                    Some(json!(1)),
                ),
                (
                    "/services/egress-rs/networks/code/aliases",
                    Some(json!([1.0])),
                ),
                (
                    "/services/web/environment/CODE_EGRESS_RUST_HOST",
                    Some(json!(1)),
                ),
            ],
        ),
        (
            "ok: native uid as an int",
            vec![(
                "/services/egress-rs/environment/CODE_EGRESS_CONTROL_KEY_UID",
                Some(json!(0)),
            )],
        ),
        (
            "native uid as a float",
            vec![(
                "/services/egress-rs/environment/CODE_EGRESS_CONTROL_KEY_UID",
                Some(json!(0.0)),
            )],
        ),
        (
            "ok: bind true, host 1 (True == 1)",
            vec![
                (
                    "/services/egress-rs/environment/CODE_EGRESS_BIND",
                    Some(json!(true)),
                ),
                (
                    "/services/egress-rs/networks/code/aliases",
                    Some(json!([true])),
                ),
                (
                    "/services/web/environment/CODE_EGRESS_RUST_HOST",
                    Some(json!(1)),
                ),
            ],
        ),
        (
            "bind true, host 2",
            vec![
                (
                    "/services/egress-rs/environment/CODE_EGRESS_BIND",
                    Some(json!(true)),
                ),
                (
                    "/services/egress-rs/networks/code/aliases",
                    Some(json!([true])),
                ),
                (
                    "/services/web/environment/CODE_EGRESS_RUST_HOST",
                    Some(json!(2)),
                ),
            ],
        ),
    ];
    for (n, m) in more {
        v.push((n.into(), m));
    }
    v
}

fn mutated(root: &Path, m: &[Mutation], name: &str) -> Value {
    let mut c = rendered(root);
    for (p, val) in m {
        set(&mut c, p, val.clone());
    }
    if name == "sandbox key mount" {
        let mount = c.pointer("/services/egress-rs/volumes/0").cloned();
        if let (Some(Value::Array(vols)), Some(mount)) =
            (c.pointer_mut("/services/code-sandbox/volumes"), mount)
        {
            vols.push(mount);
        }
    }
    c
}

fn verdict(r: &Result<(), Fail>) -> bool {
    r.is_ok()
}

#[test]
fn the_python_tests_cases() {
    let Some(p) = project() else { return };
    let cwd = p.root.clone();
    assert_eq!(validate(&rendered(&p.root), &p.root, &cwd), Ok(()));
    for (name, m) in mutations(&p.root) {
        let got = validate(&mutated(&p.root, &m, &name), &p.root, &cwd);
        if name.starts_with("ok: ") {
            assert!(verdict(&got), "{name}: {got:?}");
        } else {
            assert!(!verdict(&got), "{name} passed");
        }
    }
    // The texts of a rule, a missing key and unreadable input.
    let mut c = rendered(&p.root);
    set(
        &mut c,
        "/services/web/environment/CODE_EGRESS_IMPL",
        Some(json!("node")),
    );
    assert_eq!(
        run(c.to_string().as_bytes(), &p.root, &cwd),
        (
            1,
            "native egress profile rejected: Node fallback is retired".into()
        )
    );
    let mut c = rendered(&p.root);
    set(&mut c, "/services/web", None);
    assert_eq!(
        run(c.to_string().as_bytes(), &p.root, &cwd),
        (1, "native egress profile rejected: 'web'".into())
    );
    assert_eq!(run(b"not json", &p.root, &cwd).0, 1);
    assert_eq!(
        run(rendered(&p.root).to_string().as_bytes(), &p.root, &cwd),
        (
            0,
            "native egress profile pairing/isolation PASS (runtime readiness not tested)".into()
        )
    );
}

#[test]
fn a_symlinked_project_root_resolves_like_python() {
    let Some(p) = project() else { return };
    let link = p.root.with_file_name("link");
    if std::os::unix::fs::symlink(&p.root, &link).is_err() {
        return;
    }
    let cwd = p.root.clone();
    // The context names the real directory; the root is given through the link: both resolve to the same.
    assert_eq!(validate(&rendered(&p.root), &link, &cwd), Ok(()));
    // The context through the link resolves to the real directory too.
    assert_eq!(validate(&rendered(&link), &p.root, &cwd), Ok(()));
    // A context with a `..` after the link is taken after the link is followed.
    let mut c = rendered(&p.root);
    let odd = format!(
        "{}/../proj/deploy/egress-proxy",
        link.join("deploy").to_string_lossy()
    );
    set(
        &mut c,
        "/services/egress-rs/build/context",
        Some(json!(odd)),
    );
    assert!(validate(&c, &p.root, &cwd).is_err());
    // `..` right after a link is taken from the link's target (physical, as Python), not lexically: link2 points
    // at proj/deploy/egress-proxy, so link2/../egress-proxy is proj/deploy/egress-proxy (lexically it would be a
    // missing sibling of link2).
    let link2 = p.root.with_file_name("link2");
    if std::os::unix::fs::symlink(p.root.join("deploy/egress-proxy"), &link2).is_err() {
        return;
    }
    let mut c = rendered(&p.root);
    let physical = format!("{}/../egress-proxy", link2.to_string_lossy());
    set(
        &mut c,
        "/services/egress-rs/build/context",
        Some(json!(physical)),
    );
    assert_eq!(validate(&c, &p.root, &cwd), Ok(()));
}

fn has_python() -> bool {
    Command::new("python3")
        .arg("-c")
        .arg("pass")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn python(input: &[u8], root: &Path) -> Option<(i32, String, String)> {
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/check-egress-native-profile.py");
    let mut child = Command::new("python3")
        .arg("-I")
        .arg(script)
        .arg("--project-root")
        .arg(root)
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    child.stdin.take()?.write_all(input).ok()?;
    let o = child.wait_with_output().ok()?;
    Some((
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).trim_end().to_owned(),
        String::from_utf8_lossy(&o.stderr).trim_end().to_owned(),
    ))
}

#[test]
fn differential_against_the_python_script() {
    if !has_python() {
        eprintln!("note: python3 not installed, egress-profile differential skipped");
        return;
    }
    let Some(p) = project() else { return };
    let cwd = p.root.clone();
    let mut cases: Vec<(String, Value)> = vec![("base".into(), rendered(&p.root))];
    for (name, m) in mutations(&p.root) {
        let c = mutated(&p.root, &m, &name);
        cases.push((name, c));
    }
    let mut n = 0;
    for (name, c) in &cases {
        let input = c.to_string();
        let Some((code, stdout, stderr)) = python(input.as_bytes(), &p.root) else {
            return;
        };
        let ours = validate(c, &p.root, &cwd);
        let (our_code, our_line) = run(input.as_bytes(), &p.root, &cwd);
        assert_eq!(
            i32::from(our_code),
            code,
            "{name}: python said {stdout}{stderr}, we said {our_line}"
        );
        match ours {
            Ok(()) => assert_eq!(our_line, stdout, "{name}"),
            Err(Fail::Rule(_) | Fail::Key(_)) => assert_eq!(our_line, stderr, "{name}"),
            Err(_) => {}
        }
        n += 1;
    }
    eprintln!("egress-profile differential: {n} cases equal");
}
