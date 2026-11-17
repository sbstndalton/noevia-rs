//! The qualification harness end to end against a hermetic fake `docker` (tests/fixtures/
//! fake-docker.sh): no container, image or network is used. With CODE_VERIFY_QUALIFY_ORACLE
//! pointing at noevia-core's code-sandbox/tests/qualify-native-verifier.cjs, the Node script runs
//! against the same fake and its docker calls, Compose files and stdout must equal the Rust
//! binary's (CODE_VERIFY_QUALIFY_ORACLE_REQUIRED=1 makes a missing oracle a failure).
#![cfg(unix)]
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

type R<T> = Result<T, Box<dyn std::error::Error>>;

const HELPERS: [&str; 6] = [
    "native-verifier-command.cjs",
    "native-verifier-output.cjs",
    "native-verifier-client.cjs",
    "native-verifier-assertions.cjs",
    "native-verifier-cancel.cjs",
    "native-verifier-git-wrapper.cjs",
];

struct Fake {
    _root: tempfile::TempDir,
    bin: PathBuf,
    state: PathBuf,
    tmp: PathBuf,
    profile: PathBuf,
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

fn fake(profile: Option<&Value>) -> R<Fake> {
    let root = tempfile::tempdir()?;
    let bin = root.path().join("bin");
    let state = root.path().join("state");
    let tmp = root.path().join("tmp");
    for d in [&bin, &state, &tmp] {
        std::fs::create_dir(d)?;
    }
    std::fs::copy(fixture("fake-docker.sh"), bin.join("docker"))?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("docker"), std::fs::Permissions::from_mode(0o755))?;
    }
    let profile_path = root.path().join("profile.json");
    match profile {
        Some(v) => std::fs::write(&profile_path, v.to_string())?,
        None => {
            std::fs::copy(fixture("qualify-profile.json"), &profile_path)?;
        }
    }
    Ok(Fake {
        _root: root,
        bin,
        state,
        tmp,
        profile: profile_path,
    })
}

/// A core checkout stand-in holding the caller's helper files.
fn fake_core(root: &Path) -> R<PathBuf> {
    let core = root.join("core");
    let tests = core.join("code-sandbox").join("tests");
    std::fs::create_dir_all(&tests)?;
    std::fs::create_dir_all(core.join("server"))?;
    for h in HELPERS {
        std::fs::write(tests.join(h), format!("// synthetic {h}\n"))?;
    }
    Ok(core)
}

fn run(f: &Fake, program: &[&str], core: &Path, fault: Option<&str>, gate: bool) -> R<Output> {
    let (first, rest) = program.split_first().ok_or("no program")?;
    let path = format!(
        "{}:{}",
        f.bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut cmd = Command::new(first);
    cmd.args(rest)
        .arg(&f.profile)
        .arg("noevia-code-sandbox:ci")
        .arg(core)
        .arg("noevia-code-sandbox:verifier-fixtures")
        .env("PATH", path)
        .env("TMPDIR", &f.tmp)
        .env("FAKE_DOCKER_STATE", &f.state)
        .env_remove("FAKE_DOCKER_FAULT")
        .env_remove("GITHUB_ACTIONS")
        .env_remove("NOEVIA_NATIVE_VERIFIER_QUALIFICATION");
    if gate {
        cmd.env("GITHUB_ACTIONS", "true")
            .env("NOEVIA_NATIVE_VERIFIER_QUALIFICATION", "1");
    }
    if let Some(fault) = fault {
        cmd.env("FAKE_DOCKER_FAULT", fault);
    }
    Ok(cmd.output()?)
}

const RUST: &str = env!("CARGO_BIN_EXE_code-verify-qualify");

fn log(f: &Fake) -> Vec<Vec<String>> {
    std::fs::read_to_string(f.state.join("log"))
        .unwrap_or_default()
        .lines()
        .map(|l| {
            l.split('\u{1f}')
                .filter(|a| !a.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .collect()
}

fn owned_left(f: &Fake) -> R<usize> {
    Ok(std::fs::read_dir(&f.tmp)?.count())
}

fn calls<'a>(log: &'a [Vec<String>], verb: &str) -> impl Iterator<Item = &'a Vec<String>> + 'a {
    let verb = verb.to_owned();
    log.iter()
        .filter(move |c| c.first().map(String::as_str) == Some(verb.as_str()))
}

fn downs(log: &[Vec<String>]) -> usize {
    calls(log, "compose")
        .filter(|c| c.iter().any(|a| a == "down"))
        .count()
}

#[test]
fn refuses_outside_the_owned_runner_before_any_docker_call() -> R<()> {
    let f = fake(None)?;
    let core = fake_core(f._root.path())?;
    let out = run(&f, &[RUST], &core, None, false)?;
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr)
        .contains("owned isolated GitHub Linux qualification required"));
    assert!(log(&f).is_empty());
    let out = Command::new(RUST)
        .env("GITHUB_ACTIONS", "true")
        .env("NOEVIA_NATIVE_VERIFIER_QUALIFICATION", "1")
        .arg("only-one")
        .output()?;
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("usage: qualifier"));
    Ok(())
}

#[test]
fn a_bad_profile_starts_nothing() -> R<()> {
    let good: Value =
        serde_json::from_str(&std::fs::read_to_string(fixture("qualify-profile.json"))?)?;
    let edits: [(&str, Value); 6] = [
        ("/services/code-verify/privileged", Value::Bool(true)),
        (
            "/services/code-verify/network_mode",
            Value::String("bridge".into()),
        ),
        (
            "/services/code-verify/pids_limit",
            Value::String("256".into()),
        ),
        (
            "/services/code-verify/cap_add",
            serde_json::json!(["SETUID"]),
        ),
        (
            "/services/code-verify/environment/VERIFY_GIT_USER",
            Value::String("1002:0".into()),
        ),
        (
            "/services/code-verify/mem_limit",
            Value::String("2g".into()),
        ),
    ];
    for (pointer, value) in edits {
        let mut bad = good.clone();
        let (parent, key) = pointer.rsplit_once('/').ok_or(pointer)?;
        bad.pointer_mut(parent)
            .and_then(Value::as_object_mut)
            .ok_or(pointer)?
            .insert(key.to_owned(), value);
        let f = fake(Some(&bad))?;
        let core = fake_core(f._root.path())?;
        let out = run(&f, &[RUST], &core, None, true)?;
        assert_eq!(out.status.code(), Some(1), "{pointer}");
        assert!(log(&f).is_empty(), "{pointer}: docker was called");
        assert_eq!(owned_left(&f)?, 0, "{pointer}");
    }
    Ok(())
}

#[test]
fn all_cases_pass_and_every_case_is_torn_down() -> R<()> {
    let f = fake(None)?;
    let core = fake_core(f._root.path())?;
    let out = run(&f, &[RUST], &core, None, true)?;
    let stdout = String::from_utf8(out.stdout)?;
    assert_eq!(
        out.status.code(),
        Some(0),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines.last().copied(),
        Some("Native verifier isolated Linux qualification: 22 PASS, 0 skipped")
    );
    assert_eq!(
        lines
            .iter()
            .filter(|l| l.starts_with("PASS native verifier "))
            .count(),
        22
    );
    assert!(lines.contains(
        &r#"{"case":"shutdown","result":"no-answer","workerSeen":true,"maximumTasks":262}"#
    ));
    assert!(lines.contains(&"PASS native verifier root-gid"));
    let log = log(&f);
    assert_eq!(downs(&log), 22);
    // The witnessed cases make and open their proof volume; nobody else does.
    assert_eq!(calls(&log, "volume").count(), 4);
    assert_eq!(owned_left(&f)?, 0);
    for i in 0..22 {
        let config: Value = serde_json::from_str(&std::fs::read_to_string(
            f.state.join(format!("config-{i}.json")),
        )?)?;
        let service = config.pointer("/services/code-verify").ok_or("service")?;
        assert_eq!(
            service.get("image"),
            Some(&Value::String("noevia-code-sandbox:ci".into()))
        );
        assert!(service.get("build").is_none() && service.get("restart").is_none());
    }
    Ok(())
}

#[test]
fn faults_fail_the_run_and_still_tear_down() -> R<()> {
    for (fault, cases_up) in [
        ("privileged", 1),
        ("client-exit", 1),
        ("top-error", 1),
        ("fewtasks", 22),
    ] {
        let f = fake(None)?;
        let core = fake_core(f._root.path())?;
        let out = run(&f, &[RUST], &core, Some(fault), true)?;
        assert_eq!(out.status.code(), Some(1), "{fault}");
        let log = log(&f);
        assert_eq!(downs(&log), cases_up, "{fault}");
        assert_eq!(calls(&log, "logs").count(), 1, "{fault}: diagnostics once");
        assert_eq!(owned_left(&f)?, 0, "{fault}");
    }
    Ok(())
}

/// Replaces the run's random parts with fixed names, then folds repeated polls into one.
fn normalise(log: &[Vec<String>], core: &Path) -> R<(Vec<String>, String, String)> {
    let dest = calls(log, "cp")
        .next()
        .and_then(|c| c.get(2).cloned())
        .ok_or("no fixture copy")?;
    let owned = dest
        .strip_suffix("/clone-fixture")
        .ok_or("fixture copy target")?
        .to_owned();
    let base = Path::new(&owned)
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("owned name")?;
    let run_id = base
        .get(..base.len().saturating_sub(7))
        .ok_or("run id")?
        .to_owned();
    let core = core.display().to_string();
    let fix = |a: &str| {
        let a = a
            .replace(&owned, "<OWNED>")
            .replace(&run_id, "<RUN>")
            .replace(&core, "<CORE>");
        if a.len() == 40 && a.bytes().all(|b| b.is_ascii_hexdigit()) {
            "<HEAD>".to_owned()
        } else {
            a
        }
    };
    let mut out: Vec<String> = Vec::new();
    for call in log {
        let line = call.iter().map(|a| fix(a)).collect::<Vec<_>>().join(" ");
        if out.last() != Some(&line) {
            out.push(line);
        }
    }
    // The client's `run --interactive` and the first `top` start within a millisecond of each
    // other; which one logs first is the scheduler's choice, so that pair is put in one order.
    let mut i = 0;
    while i + 1 < out.len() {
        let swap = out.get(i).is_some_and(|l| l.starts_with("top "))
            && out
                .get(i + 1)
                .is_some_and(|l| l.starts_with("run --interactive "));
        if swap {
            out.swap(i, i + 1);
        }
        i += 1;
    }
    out.dedup();
    Ok((out, owned, run_id))
}

fn configs(f: &Fake, owned: &str, run_id: &str, core: &Path) -> R<Vec<Value>> {
    let mut out = Vec::new();
    for i in 0.. {
        let p = f.state.join(format!("config-{i}.json"));
        if !p.exists() {
            break;
        }
        let text = std::fs::read_to_string(p)?
            .replace(owned, "<OWNED>")
            .replace(run_id, "<RUN>")
            .replace(&core.display().to_string(), "<CORE>");
        out.push(serde_json::from_str(&text)?);
    }
    Ok(out)
}

#[test]
fn node_oracle_makes_the_same_calls() -> R<()> {
    let Some(oracle) = std::env::var_os("CODE_VERIFY_QUALIFY_ORACLE") else {
        assert_ne!(
            std::env::var("CODE_VERIFY_QUALIFY_ORACLE_REQUIRED").as_deref(),
            Ok("1"),
            "CODE_VERIFY_QUALIFY_ORACLE is required"
        );
        eprintln!("skipped: set CODE_VERIFY_QUALIFY_ORACLE to core's qualify-native-verifier.cjs");
        return Ok(());
    };
    let oracle = PathBuf::from(oracle);
    let core = std::fs::canonicalize(
        oracle
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .ok_or("oracle path")?,
    )?;
    let oracle = oracle.to_str().ok_or("oracle path")?.to_owned();
    for fault in [
        None,
        Some("privileged"),
        Some("client-exit"),
        Some("fewtasks"),
    ] {
        let js = fake(None)?;
        let rs = fake(None)?;
        let js_out = run(&js, &["node", &oracle], &core, fault, true)?;
        let rs_out = run(&rs, &[RUST], &core, fault, true)?;
        let ok = |o: &Output| o.status.code() == Some(0);
        assert_eq!(
            ok(&js_out),
            ok(&rs_out),
            "{fault:?}: {}",
            String::from_utf8_lossy(&js_out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&js_out.stdout),
            String::from_utf8_lossy(&rs_out.stdout),
            "{fault:?}: stdout"
        );
        let (js_calls, js_owned, js_run) = normalise(&log(&js), &core)?;
        let (rs_calls, rs_owned, rs_run) = normalise(&log(&rs), &core)?;
        assert_eq!(js_calls, rs_calls, "{fault:?}: docker calls");
        assert_eq!(
            configs(&js, &js_owned, &js_run, &core)?,
            configs(&rs, &rs_owned, &rs_run, &core)?,
            "{fault:?}: Compose files"
        );
        assert_eq!(owned_left(&js)?, 0);
        assert_eq!(owned_left(&rs)?, 0);
    }
    Ok(())
}
