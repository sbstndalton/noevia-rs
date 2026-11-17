//! Host half of the native verifier's isolated Linux qualification: a port of noevia-core
//! `code-sandbox/tests/qualify-native-verifier.cjs` (behaviour, not lines).
//!
//! It runs only on an owned ephemeral CI runner. It checks the rendered companion Compose profile
//! of the `code-verify` service, then, for each of the 22 synthetic cases, writes an owned Compose
//! file for that case, starts the verifier, runs the measured caller (the reviewed Core client in
//! the built image) against it, watches the container's tasks, and tears everything down again.
//! Every container, volume and directory it touches carries its own random run id.
//!
//! Named differences from the Node script:
//! - the caller's helper files are read from `<core>/code-sandbox/tests` (Node: the script's own
//!   directory; in CI both are the same checkout);
//! - a failure prints one line (`code-verify-qualify: <reason>`), not a JavaScript stack;
//! - an over-long caller output ends the run with an error instead of crashing the process.
use serde_json::{json, Map, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const VERIFIER_COMMAND: &str = "/usr/local/libexec/noevia/code-verify-native";
pub const CASES: [&str; 22] = [
    "pass",
    "identity",
    "fail",
    "tail",
    "detached",
    "pipe",
    "clone",
    "timeout",
    "copy-deadline",
    "copy-descendant",
    "admission-witness-control",
    "admission-early-control",
    "bad-head",
    "unconfigured",
    "hostile-config",
    "malformed",
    "partial",
    "oversized",
    "disconnect",
    "shutdown",
    "root-gid",
    "saturation",
];
const WITNESSED: [&str; 4] = [
    "copy-deadline",
    "copy-descendant",
    "admission-witness-control",
    "admission-early-control",
];
const DOCKER_TIMEOUT: Duration = Duration::from_secs(30);
const DOCKER_MAX_OUTPUT: usize = 8 * 1024 * 1024;
const CLIENT_MAX_OUTPUT: usize = 1024 * 1024;
const CLIENT_DEADLINE: Duration = Duration::from_secs(45);
const POLL: Duration = Duration::from_millis(100);
const MEMORY: f64 = 2_147_483_648.0;

pub type Fail = String;

fn fail<T>(why: impl Into<String>) -> Result<T, Fail> {
    Err(why.into())
}

fn ensure(ok: bool, why: &str) -> Result<(), Fail> {
    if ok {
        Ok(())
    } else {
        fail(why)
    }
}

/// JavaScript truthiness of a JSON value (absent = undefined = false).
pub fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(_)) | Some(Value::Object(_)) => true,
    }
}

fn js_space(c: char) -> bool {
    matches!(c, '\u{9}'..='\u{d}' | '\u{20}' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

/// JavaScript `Number(value)` for the JSON shapes a rendered profile can hold; NaN as None.
pub fn js_number(value: Option<&Value>) -> Option<f64> {
    match value {
        None => None,
        Some(Value::Null) => Some(0.0),
        Some(Value::Bool(b)) => Some(if *b { 1.0 } else { 0.0 }),
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => {
            let t = s.trim_matches(js_space);
            if t.is_empty() {
                return Some(0.0);
            }
            for (prefix, radix) in [
                ("0x", 16),
                ("0X", 16),
                ("0o", 8),
                ("0O", 8),
                ("0b", 2),
                ("0B", 2),
            ] {
                if let Some(digits) = t.strip_prefix(prefix) {
                    if digits.is_empty() {
                        return None;
                    }
                    let mut v = 0.0;
                    for c in digits.chars() {
                        v = v * f64::from(radix) + f64::from(c.to_digit(radix)?);
                    }
                    return Some(v);
                }
            }
            let unsigned = t.strip_prefix(['+', '-']).unwrap_or(t);
            if unsigned == "Infinity" {
                return Some(if t.starts_with('-') {
                    f64::NEG_INFINITY
                } else {
                    f64::INFINITY
                });
            }
            // Rust also accepts "inf", "nan" and "infinity"; JavaScript does not.
            if !unsigned
                .chars()
                .all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-'))
            {
                return None;
            }
            t.parse::<f64>().ok()
        }
        Some(Value::Array(_)) | Some(Value::Object(_)) => None,
    }
}

/// The script's `caps()`: upper case, `CAP_` prefix dropped, sorted.
pub fn caps(values: Option<&Value>) -> Result<Vec<String>, Fail> {
    let Some(Value::Array(list)) = values else {
        return fail("capability list is not an array");
    };
    let mut out = Vec::with_capacity(list.len());
    for v in list {
        let Value::String(s) = v else {
            return fail("capability is not a string");
        };
        let upper = s.to_uppercase();
        out.push(upper.strip_prefix("CAP_").unwrap_or(&upper).to_owned());
    }
    // JavaScript's default sort compares UTF-16 code units; capability names are ASCII.
    out.sort();
    Ok(out)
}

fn str_eq(v: Option<&Value>, want: &str) -> bool {
    v.and_then(Value::as_str) == Some(want)
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_owned()).collect()
}

fn no_new_privileges(s: &str) -> bool {
    matches!(
        s,
        "no-new-privileges" | "no-new-privileges:true" | "no-new-privileges=true"
    )
}

fn git_user(s: &str) -> bool {
    let Some(gid) = s.strip_prefix("1002:") else {
        return false;
    };
    let mut chars = gid.chars();
    matches!(chars.next(), Some('1'..='9')) && chars.all(|c| c.is_ascii_digit())
}

fn find_target<'a>(volumes: &'a [Value], target: &str) -> Option<&'a Value> {
    volumes.iter().find(|v| str_eq(v.get("target"), target))
}

/// Every check the script makes on the rendered profile; returns the `code-verify` service.
pub fn check_profile(input: &Value) -> Result<Value, Fail> {
    let service = input
        .get("services")
        .and_then(|s| s.get("code-verify"))
        .ok_or("profile has no code-verify service")?;
    ensure(
        service.get("command") == Some(&json!([VERIFIER_COMMAND])),
        "command is not the native verifier",
    )?;
    ensure(str_eq(service.get("user"), "0:0"), "user is not 0:0")?;
    ensure(
        service.get("read_only") == Some(&Value::Bool(true)),
        "root is not read-only",
    )?;
    ensure(
        str_eq(service.get("network_mode"), "none"),
        "network_mode is not none",
    )?;
    ensure(
        !truthy(service.get("init")) && !truthy(service.get("privileged")),
        "init or privileged is set",
    )?;
    // `service.ports?.length`: an array's or string's length, an object's own `length` field.
    let ports = match service.get("ports") {
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Object(m)) => truthy(m.get("length")),
        _ => false,
    };
    ensure(
        !ports && !truthy(service.get("pid")) && !truthy(service.get("ipc")),
        "ports, pid or ipc is set",
    )?;
    ensure(
        caps(service.get("cap_drop"))? == strings(&["ALL"]),
        "cap_drop is not ALL",
    )?;
    ensure(
        caps(service.get("cap_add"))? == strings(&["SETGID", "SETUID"]),
        "cap_add is not SETGID+SETUID",
    )?;
    let Some(Value::Array(opts)) = service.get("security_opt") else {
        return fail("security_opt is not an array");
    };
    ensure(
        opts.iter().any(|v| match v {
            Value::String(s) => no_new_privileges(s),
            // RegExp.test(String(v)): only strings can spell the option.
            _ => false,
        }),
        "no-new-privileges is not set",
    )?;
    ensure(
        service.get("pids_limit").and_then(Value::as_f64) == Some(256.0),
        "pids_limit is not 256",
    )?;
    ensure(js_number(service.get("cpus")) == Some(2.0), "cpus is not 2")?;
    ensure(
        js_number(service.get("mem_limit")) == Some(MEMORY),
        "mem_limit is not 2 GiB",
    )?;
    let env = service.get("environment").ok_or("environment is missing")?;
    ensure(
        str_eq(env.get("VERIFY_SOURCE_ROOT"), "/workspaces"),
        "VERIFY_SOURCE_ROOT is not /workspaces",
    )?;
    ensure(
        str_eq(env.get("VERIFY_SOCKET"), "/run/noevia-verify/verify.sock"),
        "VERIFY_SOCKET is not the shared socket",
    )?;
    ensure(
        str_eq(env.get("VERIFY_TEST_USER"), "1003:1003"),
        "VERIFY_TEST_USER is not 1003:1003",
    )?;
    // RegExp.test(String(undefined)) is "undefined": not a match either.
    ensure(
        env.get("VERIFY_GIT_USER")
            .and_then(Value::as_str)
            .is_some_and(git_user),
        "VERIFY_GIT_USER is not 1002:<gid>",
    )?;
    let Some(Value::Array(volumes)) = service.get("volumes") else {
        return fail("volumes is not an array");
    };
    ensure(volumes.len() == 2, "volumes is not exactly two mounts")?;
    let workspace = find_target(volumes, "/workspaces").ok_or("no /workspaces mount")?;
    let socket = find_target(volumes, "/run/noevia-verify").ok_or("no socket mount")?;
    ensure(
        str_eq(workspace.get("type"), "volume")
            && workspace.get("read_only") == Some(&Value::Bool(true)),
        "/workspaces is not a read-only volume",
    )?;
    ensure(
        str_eq(socket.get("type"), "volume") && !truthy(socket.get("read_only")),
        "the socket mount is not a writable volume",
    )?;
    Ok(service.clone())
}

/// Paths one case uses. `tests` holds the caller's helper files.
#[derive(Clone, Debug)]
pub struct CasePaths {
    pub owned: PathBuf,
    pub sources: PathBuf,
    pub tests: PathBuf,
    /// The Rust synthetic command (`code-verify-fixture`); None = core's JS fixture files.
    pub fixture: Option<PathBuf>,
}

/// Where a Rust `code-verify-fixture` is mounted in the verifier as the synthetic command.
pub const FIXTURE_COMMAND: &str = "/qualification/bin/verify-fixture";
/// What `docker top` shows while core's JS synthetic command runs.
pub const NODE_COMMAND: &str = "node verify.cjs";

pub fn witnessed(mode: &str) -> bool {
    WITNESSED.contains(&mode)
}

fn path_str(p: &Path) -> Result<String, Fail> {
    p.to_str()
        .map(str::to_owned)
        .ok_or_else(|| "path is not UTF-8".to_owned())
}

/// The owned Compose file of one case: the checked service with the image, the synthetic
/// command and the case's mounts, plus its named volumes.
pub fn case_compose(
    service: &Value,
    mode: &str,
    image: &str,
    name: &str,
    paths: &CasePaths,
) -> Result<Value, Fail> {
    let Value::Object(mut configured) = service.clone() else {
        return fail("service is not an object");
    };
    configured.insert("image".into(), Value::String(image.into()));
    configured.remove("build");
    configured.remove("restart");
    let mut env = match configured.get("environment") {
        Some(Value::Object(m)) => m.clone(),
        _ => Map::new(),
    };
    let wall = match mode {
        "timeout" | "saturation" => "1500",
        "copy-deadline" => "1",
        _ => "15000",
    };
    let command = match &paths.fixture {
        None => NODE_COMMAND.to_owned(),
        Some(_) => FIXTURE_COMMAND.to_owned(),
    };
    env.insert("CODE_VERIFY".into(), json!(format!("synthetic|{command}")));
    env.insert("CODE_VERIFY_WALL_MS".into(), json!(wall));
    env.insert("CODE_VERIFY_TAIL_BYTES".into(), json!("1024"));
    env.insert("VERIFY_MIN_UPTIME_MS".into(), json!("60000"));
    if mode == "root-gid" {
        env.insert("VERIFY_TEST_USER".into(), json!("1003:0"));
    }
    if mode == "admission-early-control" {
        env.insert("CODE_VERIFY".into(), json!("synthetic|/bin/false"));
    }
    let mut mounts = vec![
        json!({"type": "bind", "source": path_str(&paths.sources)?, "target": "/workspaces", "read_only": true}),
        json!({"type": "volume", "source": "socket", "target": "/run/noevia-verify"}),
    ];
    let mut volumes = Map::new();
    volumes.insert("socket".into(), json!({"name": format!("{name}-socket")}));
    if witnessed(mode) {
        volumes.insert("proof".into(), json!({"name": format!("{name}-proof")}));
        mounts.push(json!({"type": "volume", "source": "proof", "target": "/qualification-proof"}));
    }
    if let Some(bin) = &paths.fixture {
        mounts.push(json!({"type": "bind", "source": path_str(bin)?, "target": FIXTURE_COMMAND, "read_only": true}));
    }
    if mode == "copy-descendant" {
        env.insert(
            "PATH".into(),
            json!("/qualification/bin:/usr/local/bin:/usr/bin:/bin"),
        );
        // The same multi-call binary is the Git wrapper when its argv[0] is `git`.
        let wrapper = match &paths.fixture {
            None => paths.tests.join("native-verifier-git-wrapper.cjs"),
            Some(bin) => bin.clone(),
        };
        mounts.push(json!({"type": "bind", "source": path_str(&wrapper)?, "target": "/qualification/bin/git", "read_only": true}));
    }
    if mode == "clone" {
        mounts.push(json!({"type": "bind", "source": path_str(&paths.owned.join("clone-fixture"))?, "target": "/qualification/clone-fixture", "read_only": true}));
    }
    configured.insert("environment".into(), Value::Object(env));
    configured.insert("volumes".into(), Value::Array(mounts));
    Ok(
        json!({"services": {"code-verify": Value::Object(configured)}, "volumes": Value::Object(volumes)}),
    )
}

fn mount<'a>(inspect: &'a Value, dest: &str, kind: &str) -> Option<&'a Value> {
    inspect
        .get("Mounts")?
        .as_array()?
        .iter()
        .find(|m| str_eq(m.get("Destination"), dest) && str_eq(m.get("Type"), kind))
}

/// The checks on `docker inspect` of the started verifier.
pub fn check_inspect(initial: &Value, mode: &str) -> Result<(), Fail> {
    let config = initial.get("Config");
    let host = initial
        .get("HostConfig")
        .ok_or("inspect has no HostConfig")?;
    ensure(
        str_eq(config.and_then(|c| c.get("User")), "0:0"),
        "container user is not 0:0",
    )?;
    ensure(
        host.get("ReadonlyRootfs") == Some(&Value::Bool(true)),
        "container root is writable",
    )?;
    ensure(
        str_eq(host.get("NetworkMode"), "none"),
        "container network is not none",
    )?;
    ensure(
        host.get("Privileged") == Some(&Value::Bool(false)),
        "container is privileged",
    )?;
    ensure(
        caps(host.get("CapAdd"))? == strings(&["SETGID", "SETUID"]),
        "container CapAdd is not SETGID+SETUID",
    )?;
    ensure(
        caps(host.get("CapDrop"))? == strings(&["ALL"]),
        "container CapDrop is not ALL",
    )?;
    let bound = match host.get("PortBindings") {
        None | Some(Value::Null) => false,
        Some(Value::Object(m)) => !m.is_empty(),
        // Object.keys of a string or array counts its elements; a number or boolean has none.
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Bool(_)) | Some(Value::Number(_)) => false,
    };
    ensure(!bound, "container publishes ports")?;
    ensure(
        host.get("PidsLimit").and_then(Value::as_f64) == Some(256.0),
        "PidsLimit is not 256",
    )?;
    ensure(
        host.get("Memory").and_then(Value::as_f64) == Some(MEMORY),
        "Memory is not 2 GiB",
    )?;
    ensure(
        host.get("NanoCpus").and_then(Value::as_f64) == Some(2_000_000_000.0),
        "NanoCpus is not 2 CPUs",
    )?;
    ensure(
        mount(initial, "/workspaces", "bind").is_some_and(|m| !truthy(m.get("RW"))),
        "/workspaces is not a read-only bind",
    )?;
    ensure(
        mount(initial, "/run/noevia-verify", "volume").is_some_and(|m| truthy(m.get("RW"))),
        "the socket is not a writable volume",
    )?;
    if mode == "clone" {
        ensure(
            mount(initial, "/qualification/clone-fixture", "bind")
                .is_some_and(|m| !truthy(m.get("RW"))),
            "trusted C fixture is readonly and scoped",
        )?;
    }
    Ok(())
}

/// With the Rust synthetic command: it is a read-only bind at [`FIXTURE_COMMAND`].
pub fn check_fixture_mount(initial: &Value) -> Result<(), Fail> {
    ensure(
        mount(initial, FIXTURE_COMMAND, "bind").is_some_and(|m| !truthy(m.get("RW"))),
        "the synthetic command is not a read-only bind",
    )
}

/// `docker top` output: whether the synthetic command is running, and the task count
/// (`tasks.trim().split('\n').length - 1`).
pub fn read_top(tasks: &str) -> (bool, usize) {
    read_top_with(tasks, NODE_COMMAND)
}

/// [`read_top`] for the synthetic command `command` ([`NODE_COMMAND`] or [`FIXTURE_COMMAND`]).
pub fn read_top_with(tasks: &str, command: &str) -> (bool, usize) {
    let seen = tasks.contains(command);
    let lines = tasks.trim_matches(js_space).split('\n').count();
    (seen, lines.saturating_sub(1))
}

/// The case's line once it passed: `{"case","result","workerSeen","maximumTasks"}`.
pub fn case_line(mode: &str, result: &Value, worker_seen: bool, maximum: usize) -> String {
    let status = match result.get("status") {
        s if truthy(s) => s.cloned().unwrap_or(Value::Null),
        _ => json!("no-answer"),
    };
    // JSON.stringify key order, as Node prints it.
    format!(
        "{{\"case\":{},\"result\":{},\"workerSeen\":{},\"maximumTasks\":{}}}",
        Value::String(mode.into()),
        status,
        worker_seen,
        maximum
    )
}

/// The caller's last stdout line as JSON (`JSON.parse(output.trim().split('\n').at(-1))`).
pub fn last_result(output: &str) -> Result<Value, Fail> {
    let last = output
        .trim_matches(js_space)
        .split('\n')
        .next_back()
        .unwrap_or("");
    serde_json::from_str(last).map_err(|_| "the caller's last line is not JSON".to_owned())
}

// ---------------------------------------------------------------------------------------------
// Processes.

fn collect(
    mut from: impl Read + Send + 'static,
    cap: usize,
) -> std::thread::JoinHandle<(Vec<u8>, bool)> {
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let mut buf = [0u8; 8192];
        let mut over = false;
        loop {
            match from.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if out.len() + n > cap {
                        over = true;
                    } else {
                        out.extend_from_slice(buf.get(..n).unwrap_or(&[]));
                    }
                }
            }
        }
        (out, over)
    })
}

fn wait_deadline(child: &mut Child, deadline: Duration) -> Result<std::process::ExitStatus, Fail> {
    let end = Instant::now() + deadline;
    loop {
        if let Some(status) = child.try_wait().map_err(|e| format!("wait failed: {e}"))? {
            return Ok(status);
        }
        if Instant::now() >= end {
            terminate(child);
            // Every wait has a deadline: a child that ignores TERM is killed after 5 s more.
            let grace = Instant::now() + Duration::from_secs(5);
            while matches!(child.try_wait(), Ok(None)) && Instant::now() < grace {
                std::thread::sleep(Duration::from_millis(10));
            }
            let _ = child.kill();
            let _ = child.wait();
            return fail("command timed out");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(target_os = "linux")]
fn terminate(child: &mut Child) {
    if let Ok(pid) = i32::try_from(child.id()) {
        let _ = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(pid),
            nix::sys::signal::Signal::SIGTERM,
        );
    }
}

#[cfg(not(target_os = "linux"))]
fn terminate(child: &mut Child) {
    let _ = child.kill();
}

/// `execFileSync(program, args, {encoding: 'utf8', timeout: 30000, maxBuffer: 8 MiB})`:
/// stdout on success; a non-zero exit, a timeout or too much output is an error.
pub fn run_sync(
    program: &str,
    args: &[String],
    cwd: Option<&Path>,
    env: &[(&str, &str)],
) -> Result<String, Fail> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    if let Some(cwd) = cwd {
        cmd.current_dir(cwd);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("{program}: cannot start: {e}"))?;
    let reader = collect(child.stdout.take().ok_or("no stdout")?, DOCKER_MAX_OUTPUT);
    let status = wait_deadline(&mut child, DOCKER_TIMEOUT)
        .map_err(|e| format!("{program} {}: {e}", args.first().map_or("", String::as_str)))?;
    let (out, over) = reader.join().map_err(|_| "reader thread failed")?;
    ensure(!over, "command output exceeded 8 MiB")?;
    if !status.success() {
        return fail(format!("Command failed: {program} {}", args.join(" ")));
    }
    String::from_utf8(out).map_err(|_| "command output is not UTF-8".to_owned())
}

fn docker(args: &[&str]) -> Result<String, Fail> {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    run_sync("docker", &owned, None, &[])
}

fn inspect(id: &str) -> Result<Value, Fail> {
    let text = docker(&["inspect", id])?;
    let all: Value = serde_json::from_str(&text).map_err(|_| "inspect output is not JSON")?;
    all.get(0)
        .cloned()
        .ok_or_else(|| "inspect returned nothing".to_owned())
}

fn running(id: &str) -> Result<bool, Fail> {
    Ok(inspect(id)?.pointer("/State/Running") == Some(&Value::Bool(true)))
}

fn git(repo: &Path, args: &[&str]) -> Result<String, Fail> {
    let mut all = vec![
        "-c".to_owned(),
        "user.name=Synthetic".to_owned(),
        "-c".to_owned(),
        "user.email=synthetic@example.invalid".to_owned(),
    ];
    all.extend(args.iter().map(|s| (*s).to_owned()));
    let mut cmd = Command::new("git");
    cmd.args(&all)
        .current_dir(repo)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::null())
        .stderr(Stdio::inherit());
    let out = cmd
        .output()
        .map_err(|e| format!("git: cannot start: {e}"))?;
    ensure(
        out.status.success(),
        &format!("git {} failed", args.join(" ")),
    )?;
    let text = String::from_utf8(out.stdout).map_err(|_| "git output is not UTF-8")?;
    Ok(text.trim_matches(js_space).to_owned())
}

#[cfg(unix)]
fn mkdir(path: &Path, mode: Option<u32>) -> Result<(), Fail> {
    use std::os::unix::fs::DirBuilderExt;
    let mut b = std::fs::DirBuilder::new();
    if let Some(mode) = mode {
        b.mode(mode);
    }
    b.create(path)
        .map_err(|e| format!("mkdir {}: {e}", path.display()))
}

#[cfg(unix)]
fn chmod(path: &Path, mode: u32) -> Result<(), Fail> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .map_err(|e| format!("chmod {}: {e}", path.display()))
}

fn copy(from: &Path, to: &Path) -> Result<(), Fail> {
    std::fs::copy(from, to)
        .map(|_| ())
        .map_err(|e| format!("copy {}: {e}", from.display()))
}

/// 2n random hex characters from the kernel.
pub fn random_hex(n: usize) -> Result<String, Fail> {
    let mut bytes = vec![0u8; n];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|e| format!("random: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// `fs.mkdtempSync(prefix)`: prefix + six random characters, created 0700.
fn mkdtemp(prefix: &str) -> Result<PathBuf, Fail> {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    for _ in 0..16 {
        let mut raw = [0u8; 6];
        std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut raw))
            .map_err(|e| format!("random: {e}"))?;
        let suffix: String = raw
            .iter()
            .map(|b| {
                char::from(
                    *ALPHABET
                        .get(usize::from(*b) % ALPHABET.len())
                        .unwrap_or(&b'x'),
                )
            })
            .collect();
        let path = PathBuf::from(format!("{prefix}{suffix}"));
        match mkdir(&path, Some(0o700)) {
            Ok(()) => return Ok(path),
            Err(_) if path.exists() => continue,
            Err(e) => return Err(e),
        }
    }
    fail("cannot create the owned directory")
}

/// One run: the arguments of the script (`<rendered-profile.json> <built-image>
/// <exact-core-checkout> <built-fixture-image>`).
pub struct Run {
    pub service: Value,
    pub image: String,
    pub core: PathBuf,
    pub fixture_image: String,
    pub tests: PathBuf,
    pub run_id: String,
    pub owned: PathBuf,
    /// The measured caller: None = core's Node client (`native-verifier-client.cjs` beside the
    /// reviewed core `server/`, run by the image's `node`); Some = a Rust
    /// `code-verify-qualify-client` binary (crate code-verify), mounted alone and run as the
    /// client container's entrypoint with the same `MODE HEAD` arguments. See [`Run::with_client`].
    pub client: Option<PathBuf>,
    /// The synthetic command: None = core's JS files (`native-verifier-command.cjs` copied into
    /// the repository, run by the image's `node`); Some = a Rust `code-verify-fixture` binary,
    /// mounted read-only at [`FIXTURE_COMMAND`] (and as the copy-descendant Git wrapper). See
    /// [`Run::with_fixture`].
    pub fixture: Option<PathBuf>,
}

/// The gate and the argument checks; the profile is read and checked before anything starts.
pub fn prepare(args: &[String], gha: Option<&str>, gate: Option<&str>) -> Result<Run, Fail> {
    ensure(
        gha == Some("true") && gate == Some("1") && cfg!(target_os = "linux"),
        "owned isolated GitHub Linux qualification required",
    )?;
    let (Some(profile), Some(image), Some(core), Some(fixture)) =
        (args.first(), args.get(1), args.get(2), args.get(3))
    else {
        return fail("usage: qualifier <rendered-profile.json> <built-image> <exact-core-checkout> <built-fixture-image>");
    };
    ensure(
        !profile.is_empty() && !image.is_empty() && !core.is_empty() && !fixture.is_empty(),
        "usage: qualifier <rendered-profile.json> <built-image> <exact-core-checkout> <built-fixture-image>",
    )?;
    let core = std::fs::canonicalize(core).map_err(|e| format!("core checkout: {e}"))?;
    ensure(
        !path_str(&core)?.contains(','),
        "Docker mount source cannot contain a comma",
    )?;
    let text = std::fs::read_to_string(profile).map_err(|e| format!("profile: {e}"))?;
    let input: Value = serde_json::from_str(&text).map_err(|_| "profile is not JSON")?;
    let service = check_profile(&input)?;
    let run_id = format!("noevia-native-verifier-{}", random_hex(8)?);
    let owned = mkdtemp(&format!(
        "{}-",
        std::env::temp_dir().join(&run_id).display()
    ))?;
    Ok(Run {
        service,
        image: image.clone(),
        tests: core.join("code-sandbox").join("tests"),
        core,
        fixture_image: fixture.clone(),
        run_id,
        owned,
        client: None,
        fixture: None,
    })
}

struct Client {
    child: Child,
    out: Arc<Mutex<(Vec<u8>, bool)>>,
    err: Arc<Mutex<(Vec<u8>, bool)>>,
    readers: Vec<std::thread::JoinHandle<()>>,
}

fn pump(
    mut from: impl Read + Send + 'static,
    into: Arc<Mutex<(Vec<u8>, bool)>>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match from.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if let Ok(mut g) = into.lock() {
                        if g.0.len() + n >= CLIENT_MAX_OUTPUT {
                            g.1 = true;
                        } else {
                            g.0.extend_from_slice(buf.get(..n).unwrap_or(&[]));
                        }
                    }
                }
            }
        }
    })
}

fn text_of(buf: &Arc<Mutex<(Vec<u8>, bool)>>) -> (String, bool) {
    match buf.lock() {
        Ok(g) => (String::from_utf8_lossy(&g.0).into_owned(), g.1),
        Err(_) => (String::new(), true),
    }
}

impl Run {
    /// `CODE_VERIFY_QUALIFY_CLIENT`: unset or empty keeps core's Node client (today's run, byte for
    /// byte); else the path of a `code-verify-qualify-client` binary, which must be a regular file
    /// with an exec bit and a mount-safe path (no comma). The binary runs in the built image, so it
    /// must suit the image's libc (build it in the image's base or statically).
    pub fn with_client(mut self, client: Option<&str>) -> Result<Run, Fail> {
        let Some(path) = client.filter(|p| !p.is_empty()) else {
            return Ok(self);
        };
        let path = std::fs::canonicalize(path).map_err(|e| format!("qualification client: {e}"))?;
        let meta = std::fs::metadata(&path).map_err(|e| format!("qualification client: {e}"))?;
        use std::os::unix::fs::PermissionsExt;
        ensure(
            meta.is_file() && meta.permissions().mode() & 0o111 != 0,
            "qualification client must be an executable file",
        )?;
        ensure(
            !path_str(&path)?.contains(','),
            "Docker mount source cannot contain a comma",
        )?;
        self.client = Some(path);
        Ok(self)
    }

    /// `CODE_VERIFY_QUALIFY_FIXTURE`: unset or empty keeps core's JS synthetic command (today's
    /// run, byte for byte); else the path of a `code-verify-fixture` binary: a regular file that
    /// everyone may read and execute (the worker runs it as uid 1003, the Git wrapper as 1002), with
    /// a mount-safe path. It runs in the built image, so it must suit the image's libc.
    pub fn with_fixture(mut self, fixture: Option<&str>) -> Result<Run, Fail> {
        let Some(path) = fixture.filter(|p| !p.is_empty()) else {
            return Ok(self);
        };
        let path =
            std::fs::canonicalize(path).map_err(|e| format!("qualification fixture: {e}"))?;
        let meta = std::fs::metadata(&path).map_err(|e| format!("qualification fixture: {e}"))?;
        use std::os::unix::fs::PermissionsExt;
        ensure(
            meta.is_file() && meta.permissions().mode() & 0o005 == 0o005,
            "qualification fixture must be a file everyone may read and execute",
        )?;
        ensure(
            !path_str(&path)?.contains(','),
            "Docker mount source cannot contain a comma",
        )?;
        self.fixture = Some(path);
        Ok(self)
    }

    /// The client container's arguments after `docker`: today's Node client, or the Rust binary
    /// mounted alone (no core checkout, no JS) as the entrypoint. Same name, limits, user,
    /// environment, socket and witness mounts, image, `MODE HEAD`.
    fn client_args(
        &self,
        client_name: &str,
        socket: &str,
        proof: &str,
        mode: &str,
        head: &str,
    ) -> Result<Vec<String>, Fail> {
        let socket_mount = format!("type=volume,src={socket},dst=/run/noevia-verify,readonly");
        let mut args: Vec<String> = [
            "run",
            "--interactive",
            "--rm",
            "--name",
            client_name,
            "--pull",
            "never",
            "--read-only",
            "--network",
            "none",
            "--user",
            "0:0",
            "--cap-drop",
            "ALL",
            "--security-opt",
            "no-new-privileges:true",
            "--pids-limit",
            "128",
            "--memory",
            "512m",
            "--cpus",
            "1",
            "--env",
            "NOEVIA_NATIVE_VERIFIER_QUALIFICATION=1",
            "--mount",
            socket_mount.as_str(),
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        let entrypoint = match &self.client {
            None => {
                let tests = |f: &str| path_str(&self.tests.join(f));
                args.push("--mount".into());
                args.push(format!(
                    "type=bind,src={},dst=/reviewed-core/server,readonly",
                    path_str(&self.core.join("server"))?
                ));
                for (file, dst) in [
                    ("native-verifier-client.cjs", "client.cjs"),
                    (
                        "native-verifier-assertions.cjs",
                        "native-verifier-assertions.cjs",
                    ),
                    ("native-verifier-cancel.cjs", "native-verifier-cancel.cjs"),
                ] {
                    args.push("--mount".into());
                    args.push(format!(
                        "type=bind,src={},dst=/qualification/{dst},readonly",
                        tests(file)?
                    ));
                }
                vec![
                    "--entrypoint".to_owned(),
                    "node".to_owned(),
                    self.image.clone(),
                    "/qualification/client.cjs".to_owned(),
                ]
            }
            Some(bin) => {
                args.push("--mount".into());
                args.push(format!(
                    "type=bind,src={},dst=/qualification/client,readonly",
                    path_str(bin)?
                ));
                vec![
                    "--entrypoint".to_owned(),
                    "/qualification/client".to_owned(),
                    self.image.clone(),
                ]
            }
        };
        if witnessed(mode) {
            args.push("--mount".into());
            args.push(format!(
                "type=volume,src={proof},dst=/qualification-proof,readonly"
            ));
        }
        args.extend(entrypoint);
        args.push(mode.to_owned());
        args.push(head.to_owned());
        Ok(args)
    }

    fn case_paths(&self, work: &Path) -> CasePaths {
        CasePaths {
            owned: self.owned.clone(),
            sources: work.join("workspaces"),
            tests: self.tests.clone(),
            fixture: self.fixture.clone(),
        }
    }

    /// The whole qualification: fixture copy, then every case in order; the owned directory
    /// is removed at the end whatever happened.
    pub fn qualify(&self, out: &mut dyn Write) -> Result<usize, Fail> {
        let result = self.all_cases(out);
        let _ = std::fs::remove_dir_all(&self.owned);
        result
    }

    fn all_cases(&self, out: &mut dyn Write) -> Result<usize, Fail> {
        let fixture = format!("{}-fixture", self.run_id);
        let dest = path_str(&self.owned.join("clone-fixture"))?;
        let copied = docker(&["create", "--name", &fixture, &self.fixture_image])
            .and_then(|_| docker(&["cp", &format!("{fixture}:/native-verifier-clone"), &dest]));
        let removed = docker(&["rm", "-f", &fixture]);
        // As in Node's `finally`, a failed removal replaces the create/copy error.
        removed?;
        copied?;
        let mut completed = 0;
        for (index, mode) in CASES.iter().enumerate() {
            self.one(mode, index, out)?;
            completed += 1;
        }
        ensure(completed == CASES.len(), "not every case completed")?;
        let _ = writeln!(
            out,
            "Native verifier isolated Linux qualification: {completed} PASS, 0 skipped"
        );
        Ok(completed)
    }

    fn one(&self, mode: &str, index: usize, out: &mut dyn Write) -> Result<(), Fail> {
        let name = format!("{}-{index}", self.run_id);
        let work = self.owned.join(index.to_string());
        mkdir(&work, None)?;
        let paths = self.case_paths(&work);
        mkdir(&paths.sources, Some(0o755))?;
        let repo = paths.sources.join("synthetic");
        mkdir(&repo, Some(0o755))?;
        git(&repo, &["init", "--quiet", "-b", "main"])?;
        if self.fixture.is_none() {
            copy(
                &self.tests.join("native-verifier-command.cjs"),
                &repo.join("verify.cjs"),
            )?;
            copy(
                &self.tests.join("native-verifier-output.cjs"),
                &repo.join("native-verifier-output.cjs"),
            )?;
        }
        std::fs::write(
            repo.join("case.txt"),
            if mode == "copy-deadline" {
                "pass"
            } else {
                mode
            },
        )
        .map_err(|e| format!("case.txt: {e}"))?;
        if mode == "clone" {
            copy(
                &self.owned.join("clone-fixture"),
                &repo.join("clone-fixture"),
            )?;
            chmod(&repo.join("clone-fixture"), 0o755)?;
        }
        git(&repo, &["add", "."])?;
        git(
            &repo,
            &["commit", "--quiet", "-m", "owned synthetic fixture"],
        )?;
        let head = git(&repo, &["rev-parse", "HEAD"])?;
        if mode == "hostile-config" {
            git(&repo, &["config", "alias.synthetic", "!echo MUST_NOT_RUN"])?;
        }
        let compose_file = case_compose(&self.service, mode, &self.image, &name, &paths)?;
        let config = work.join("compose.json");
        std::fs::write(&config, compose_file.to_string())
            .map_err(|e| format!("compose.json: {e}"))?;
        let config = path_str(&config)?;
        let compose = |args: &[&str]| {
            let mut all = vec![
                "compose",
                "-p",
                name.as_str(),
                "-f",
                config.as_str(),
                "--profile",
                "code",
            ];
            all.extend_from_slice(args);
            docker(&all)
        };
        let mut client: Option<Client> = None;
        let mut client_created = false;
        let body = self.case_body(
            mode,
            &name,
            &head,
            &compose,
            &mut client,
            &mut client_created,
            out,
        );
        let body = match body {
            Ok(()) => Ok(()),
            Err(e) => {
                // Bounded evidence from only this owned synthetic verifier before teardown.
                match docker(&["logs", "--tail", "40", &format!("{name}-code-verify-1")]) {
                    Ok(logs) => eprintln!("Owned verifier diagnostics: {logs}"),
                    Err(d) => eprintln!("Owned verifier logs unavailable: {d}"),
                }
                Err(e)
            }
        };
        // Node: SIGTERM, then `rm -f` without waiting. `docker run` forwards TERM to a container
        // whose PID 1 may ignore it, so the client is only reaped after its container is removed.
        let mut reap = client.take();
        if let Some(c) = reap.as_mut() {
            if matches!(c.child.try_wait(), Ok(None)) {
                terminate(&mut c.child);
            }
        }
        if client_created {
            // --rm normally removed this owned client already.
            let _ = docker(&["rm", "-f", &format!("{name}-client")]);
        }
        if let Some(mut c) = reap {
            let _ = wait_deadline(&mut c.child, Duration::from_secs(10));
            for r in c.readers.drain(..) {
                let _ = r.join();
            }
        }
        // As in a JavaScript `finally`, a teardown failure replaces the case's own result.
        compose(&["down", "--volumes", "--timeout", "5"])?;
        body
    }

    #[allow(clippy::too_many_arguments)]
    fn case_body(
        &self,
        mode: &str,
        name: &str,
        head: &str,
        compose: &dyn Fn(&[&str]) -> Result<String, Fail>,
        client_slot: &mut Option<Client>,
        client_created: &mut bool,
        out: &mut dyn Write,
    ) -> Result<(), Fail> {
        let proof = format!("{name}-proof");
        let socket = format!("{name}-socket");
        if witnessed(mode) {
            docker(&[
                "volume",
                "create",
                "--label",
                &format!("com.docker.compose.project={name}"),
                "--label",
                "com.docker.compose.volume=proof",
                &proof,
            ])?;
            docker(&[
                "run",
                "--rm",
                "--pull",
                "never",
                "--network",
                "none",
                "--read-only",
                "--user",
                "0:0",
                "--cap-drop",
                "ALL",
                "--security-opt",
                "no-new-privileges:true",
                "--pids-limit",
                "32",
                "--memory",
                "256m",
                "--cpus",
                "1",
                "--mount",
                &format!("type=volume,src={proof},dst=/proof"),
                "--entrypoint",
                "node",
                &self.image,
                "-e",
                "require(\"fs\").chmodSync(\"/proof\",0o1777)",
            ])?;
        }
        compose(&["up", "-d", "--no-build", "code-verify"])?;
        let id = compose(&["ps", "-a", "-q", "code-verify"])?
            .trim_matches(js_space)
            .to_owned();
        ensure(!id.is_empty(), "the verifier container has no id")?;
        let initial = inspect(&id)?;
        check_inspect(&initial, mode)?;
        if self.fixture.is_some() {
            check_fixture_mount(&initial)?;
        }
        if mode == "root-gid" {
            ensure(
                docker(&["wait", &id])?.trim_matches(js_space) == "1",
                "GID0 refuses before binding",
            )?;
            let absent = docker(&[
                "run",
                "--rm",
                "--pull",
                "never",
                "--network",
                "none",
                "--read-only",
                "--user",
                "0:0",
                "--cap-drop",
                "ALL",
                "--security-opt",
                "no-new-privileges:true",
                "--mount",
                &format!("type=volume,src={socket},dst=/run/noevia-verify,readonly"),
                "--entrypoint",
                "node",
                &self.image,
                "-e",
                "if(require(\"fs\").existsSync(\"/run/noevia-verify/verify.sock\"))process.exit(1)",
            ])?;
            ensure(absent.is_empty(), "the refused verifier left a socket")?;
        } else {
            let client_name = format!("{name}-client");
            let args = self.client_args(&client_name, &socket, &proof, mode, head)?;
            *client_created = true;
            let mut child = Command::new("docker")
                .args(&args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| format!("docker client: cannot start: {e}"))?;
            let out_buf = Arc::new(Mutex::new((Vec::new(), false)));
            let err_buf = Arc::new(Mutex::new((Vec::new(), false)));
            let mut readers = Vec::new();
            if let Some(s) = child.stdout.take() {
                readers.push(pump(s, out_buf.clone()));
            }
            if let Some(s) = child.stderr.take() {
                readers.push(pump(s, err_buf.clone()));
            }
            *client_slot = Some(Client {
                child,
                out: out_buf,
                err: err_buf,
                readers,
            });
            let client = client_slot.as_mut().ok_or("client slot")?;
            let end = Instant::now() + CLIENT_DEADLINE;
            let (mut worker_seen, mut maximum, mut stopped, mut server_ended, mut cancel_sent) =
                (false, 0usize, false, false, false);
            let mut status = None;
            while Instant::now() < end {
                if let Some(s) = client
                    .child
                    .try_wait()
                    .map_err(|e| format!("client wait: {e}"))?
                {
                    status = Some(s);
                    break;
                }
                ensure(
                    !text_of(&client.out).1 && !text_of(&client.err).1,
                    "the caller's output exceeded 1 MiB",
                )?;
                let mut tasks = String::new();
                if !server_ended {
                    match docker(&["top", &id, "-eo", "pid,ppid,uid,args"]) {
                        Ok(t) => tasks = t,
                        Err(e) => {
                            if running(&id)? {
                                return Err(e);
                            }
                            server_ended = true;
                        }
                    }
                }
                let command = if self.fixture.is_some() {
                    FIXTURE_COMMAND
                } else {
                    NODE_COMMAND
                };
                let (seen, count) = read_top_with(&tasks, command);
                worker_seen |= seen;
                maximum = maximum.max(count);
                if mode == "disconnect" && worker_seen && !cancel_sent {
                    if let Some(stdin) = client.child.stdin.as_mut() {
                        stdin
                            .write_all(b"cancel\n")
                            .and_then(|()| stdin.flush())
                            .map_err(|e| format!("cancel: {e}"))?;
                    }
                    cancel_sent = true;
                }
                if mode == "shutdown" && worker_seen && !stopped {
                    docker(&["kill", "--signal", "TERM", &id])?;
                    stopped = true;
                }
                std::thread::sleep(POLL);
            }
            let Some(status) = status else {
                let (o, _) = text_of(&client.out);
                let (e, _) = text_of(&client.err);
                return fail(format!(
                    "owned client exceeded qualification deadline: {o}{e}"
                ));
            };
            for r in client.readers.drain(..) {
                let _ = r.join();
            }
            let (output, over_out) = text_of(&client.out);
            let (errors, over_err) = text_of(&client.err);
            ensure(!over_out && !over_err, "the caller's output exceeded 1 MiB")?;
            if status.code() != Some(0) {
                return fail(format!(
                    "the caller exited {:?}: {output}{errors}",
                    status.code()
                ));
            }
            let result = last_result(&output)?;
            ensure(
                str_eq(result.get("case"), mode),
                "the caller answered another case",
            )?;
            if mode == "disconnect" || mode == "shutdown" {
                ensure(
                    worker_seen,
                    "cancellation must happen during actual command execution",
                )?;
            }
            if mode == "saturation" {
                ensure(
                    maximum >= 250,
                    "actual pids-cap pressure was not established",
                )?;
            }
            if truthy(result.get("report")) {
                // A receipt plus a still-live init, with no workers, is stronger than teardown alone.
                let top = docker(&["top", &id, "-eo", "pid,ppid,uid,args"])?;
                let lines: Vec<&str> = top.trim_matches(js_space).split('\n').collect();
                ensure(
                    lines.len() == 2,
                    "owned descendants/pipe holders must be gone before reply",
                )?;
                ensure(
                    lines
                        .get(1)
                        .is_some_and(|l| l.contains("code-verify-native")),
                    "the remaining task is not the verifier",
                )?;
                docker(&["kill", "--signal", "TERM", &id])?;
                ensure(
                    docker(&["wait", &id])?.trim_matches(js_space) == "0",
                    "the verifier did not exit 0 after TERM",
                )?;
            } else {
                if running(&id)? {
                    docker(&["kill", "--signal", "TERM", &id])?;
                }
                docker(&["wait", &id])?;
            }
            let state = inspect(&id)?;
            ensure(
                state.pointer("/State/OOMKilled") == Some(&Value::Bool(false)),
                "OOM cannot substitute for cleanup qualification",
            )?;
            let _ = writeln!(out, "{}", case_line(mode, &result, worker_seen, maximum));
        }
        let _ = writeln!(out, "PASS native verifier {mode}");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> Result<Value, Fail> {
        serde_json::from_str(include_str!("../tests/fixtures/qualify-profile.json"))
            .map_err(|e| e.to_string())
    }

    /// Sets (or adds) the value at a JSON pointer whose parent exists.
    fn set(v: &mut Value, pointer: &str, value: Value) -> Result<(), Fail> {
        let (parent, key) = pointer.rsplit_once('/').ok_or("pointer")?;
        match v.pointer_mut(parent).ok_or("parent")? {
            Value::Object(m) => {
                m.insert(key.to_owned(), value);
            }
            Value::Array(a) => {
                let i: usize = key.parse().map_err(|_| "index")?;
                *a.get_mut(i).ok_or("index")? = value;
            }
            _ => return fail("parent is not a container"),
        }
        Ok(())
    }

    fn paths() -> CasePaths {
        CasePaths {
            owned: PathBuf::from("/o"),
            sources: PathBuf::from("/o/3/workspaces"),
            tests: PathBuf::from("/c/code-sandbox/tests"),
            fixture: None,
        }
    }

    #[test]
    fn number_is_javascripts() {
        let n = |v: Value| js_number(Some(&v));
        assert_eq!(n(json!("2147483648")), Some(MEMORY));
        assert_eq!(n(json!(" 2 ")), Some(2.0));
        assert_eq!(n(json!("0x2")), Some(2.0));
        assert_eq!(n(json!("")), Some(0.0));
        assert_eq!(n(json!(true)), Some(1.0));
        assert_eq!(n(Value::Null), Some(0.0));
        assert_eq!(n(json!("2g")), None);
        assert_eq!(n(json!("inf")), None);
        assert_eq!(n(json!("Infinity")), Some(f64::INFINITY));
        assert_eq!(n(json!([2])), None);
        assert_eq!(js_number(None), None);
    }

    #[test]
    fn caps_normalise_and_sort() -> Result<(), Fail> {
        assert_eq!(
            caps(Some(&json!(["cap_setuid", "SETGID"])))?,
            strings(&["SETGID", "SETUID"])
        );
        assert!(caps(Some(&json!("ALL"))).is_err());
        assert!(caps(None).is_err());
        Ok(())
    }

    #[test]
    fn the_rendered_profile_passes_and_each_weakening_fails() -> Result<(), Fail> {
        let good = profile()?;
        let service = check_profile(&good)?;
        assert_eq!(service.get("user"), Some(&json!("0:0")));
        let edits: Vec<(&str, Value)> = vec![
            ("/services/code-verify/command", json!(["/bin/sh"])),
            ("/services/code-verify/user", json!("1000:1000")),
            ("/services/code-verify/read_only", json!("true")),
            ("/services/code-verify/init", json!(true)),
            ("/services/code-verify/ports", json!(["8030:8030"])),
            ("/services/code-verify/pid", json!("host")),
            ("/services/code-verify/cap_drop", json!(["NET_RAW"])),
            (
                "/services/code-verify/security_opt",
                json!(["seccomp:unconfined"]),
            ),
            ("/services/code-verify/pids_limit", json!(512)),
            ("/services/code-verify/cpus", json!("4")),
            (
                "/services/code-verify/environment/VERIFY_SOCKET",
                json!("/tmp/s"),
            ),
            (
                "/services/code-verify/environment/VERIFY_TEST_USER",
                json!("0:0"),
            ),
            (
                "/services/code-verify/environment/VERIFY_GIT_USER",
                json!("1002:01"),
            ),
            ("/services/code-verify/volumes/0/read_only", json!(false)),
            ("/services/code-verify/volumes/1/read_only", json!(true)),
            ("/services/code-verify/volumes/1/type", json!("bind")),
        ];
        for (pointer, value) in edits {
            let mut bad = good.clone();
            set(&mut bad, pointer, value)?;
            assert!(check_profile(&bad).is_err(), "{pointer}");
        }
        // Accepted spellings the script also accepts.
        let mut ok = good.clone();
        set(
            &mut ok,
            "/services/code-verify/security_opt",
            json!(["label:disable", "no-new-privileges"]),
        )?;
        set(&mut ok, "/services/code-verify/cpus", json!("2.0"))?;
        set(&mut ok, "/services/code-verify/ports", json!([]))?;
        set(&mut ok, "/services/code-verify/privileged", json!(false))?;
        check_profile(&ok)?;
        let mut three = good;
        if let Some(Value::Array(v)) = three.pointer_mut("/services/code-verify/volumes") {
            v.push(json!({"type": "tmpfs", "target": "/tmp"}));
        }
        assert!(check_profile(&three).is_err());
        Ok(())
    }

    #[test]
    fn case_files_follow_the_mode() -> Result<(), Fail> {
        let service = check_profile(&profile()?)?;
        let at = |v: &Value, p: &str| v.pointer(p).cloned().unwrap_or(Value::Null);
        let pass = case_compose(&service, "pass", "img", "R-0", &paths())?;
        let s = at(&pass, "/services/code-verify");
        assert_eq!(at(&s, "/image"), json!("img"));
        assert_eq!(at(&s, "/build"), Value::Null);
        assert_eq!(at(&s, "/restart"), Value::Null);
        assert_eq!(
            at(&s, "/environment/CODE_VERIFY"),
            json!("synthetic|node verify.cjs")
        );
        assert_eq!(at(&s, "/environment/CODE_VERIFY_WALL_MS"), json!("15000"));
        assert_eq!(at(&s, "/environment/VERIFY_GIT_USER"), json!("1002:1005"));
        assert_eq!(
            at(&s, "/volumes"),
            json!([
                {"type": "bind", "source": "/o/3/workspaces", "target": "/workspaces", "read_only": true},
                {"type": "volume", "source": "socket", "target": "/run/noevia-verify"}
            ])
        );
        assert_eq!(
            at(&pass, "/volumes"),
            json!({"socket": {"name": "R-0-socket"}})
        );
        for (mode, wall) in [
            ("timeout", "1500"),
            ("saturation", "1500"),
            ("copy-deadline", "1"),
        ] {
            let c = case_compose(&service, mode, "img", "R-1", &paths())?;
            assert_eq!(
                at(&c, "/services/code-verify/environment/CODE_VERIFY_WALL_MS"),
                json!(wall)
            );
        }
        let early = case_compose(&service, "admission-early-control", "img", "R-2", &paths())?;
        assert_eq!(
            at(&early, "/services/code-verify/environment/CODE_VERIFY"),
            json!("synthetic|/bin/false")
        );
        assert_eq!(at(&early, "/volumes/proof"), json!({"name": "R-2-proof"}));
        assert_eq!(
            at(&early, "/services/code-verify/volumes/2/target"),
            json!("/qualification-proof")
        );
        let gid = case_compose(&service, "root-gid", "img", "R-3", &paths())?;
        assert_eq!(
            at(&gid, "/services/code-verify/environment/VERIFY_TEST_USER"),
            json!("1003:0")
        );
        let desc = case_compose(&service, "copy-descendant", "img", "R-4", &paths())?;
        assert_eq!(
            at(&desc, "/services/code-verify/volumes/3"),
            json!({"type": "bind", "source": "/c/code-sandbox/tests/native-verifier-git-wrapper.cjs", "target": "/qualification/bin/git", "read_only": true})
        );
        assert_eq!(
            at(&desc, "/services/code-verify/environment/PATH"),
            json!("/qualification/bin:/usr/local/bin:/usr/bin:/bin")
        );
        let clone = case_compose(&service, "clone", "img", "R-5", &paths())?;
        assert_eq!(
            at(&clone, "/services/code-verify/volumes/2/source"),
            json!("/o/clone-fixture")
        );
        assert_eq!(at(&clone, "/volumes/proof"), Value::Null);
        assert_eq!(CASES.iter().filter(|m| witnessed(m)).count(), 4);
        Ok(())
    }

    #[test]
    fn rust_fixture_selector_changes_only_the_command_and_its_mounts() -> Result<(), Fail> {
        let service = check_profile(&profile()?)?;
        let at = |v: &Value, p: &str| v.pointer(p).cloned().unwrap_or(Value::Null);
        let rust = CasePaths {
            fixture: Some(PathBuf::from("/b/code-verify-fixture")),
            ..paths()
        };
        let bin = json!({"type": "bind", "source": "/b/code-verify-fixture", "target": FIXTURE_COMMAND, "read_only": true});
        for mode in CASES {
            let node = case_compose(&service, mode, "img", "R-9", &paths())?;
            let mut with = case_compose(&service, mode, "img", "R-9", &rust)?;
            let command = at(&with, "/services/code-verify/environment/CODE_VERIFY");
            if mode == "admission-early-control" {
                assert_eq!(command, json!("synthetic|/bin/false"));
            } else {
                assert_eq!(
                    command,
                    json!("synthetic|/qualification/bin/verify-fixture"),
                    "{mode}"
                );
            }
            let Some(Value::Array(volumes)) = with.pointer_mut("/services/code-verify/volumes")
            else {
                return fail("no volumes");
            };
            let index = volumes
                .iter()
                .position(|v| *v == bin)
                .ok_or("fixture is not mounted")?;
            volumes.remove(index);
            if mode == "copy-descendant" {
                // The Git wrapper is the same binary under argv[0] `git`.
                let git = volumes
                    .iter_mut()
                    .find(|v| v.get("target") == Some(&json!("/qualification/bin/git")))
                    .ok_or("no git")?;
                assert_eq!(git.get("source"), Some(&json!("/b/code-verify-fixture")));
                *git = json!({"type": "bind", "source": "/c/code-sandbox/tests/native-verifier-git-wrapper.cjs", "target": "/qualification/bin/git", "read_only": true});
            }
            if let Some(Value::Object(env)) = with.pointer_mut("/services/code-verify/environment")
            {
                env.insert(
                    "CODE_VERIFY".into(),
                    at(&node, "/services/code-verify/environment/CODE_VERIFY"),
                );
            }
            assert_eq!(with, node, "{mode}: only the command and its mounts differ");
        }
        assert_eq!(
            read_top_with(
                "H\n9 1 1003 /qualification/bin/verify-fixture\n",
                FIXTURE_COMMAND
            ),
            (true, 1)
        );
        // The escaped descendant runs under another argv[0], so it never counts as the command.
        assert_eq!(
            read_top_with(
                "H\n9 1 1003 node verify.cjs\n12 1 1003 verify-fixture-hold\n",
                FIXTURE_COMMAND
            ),
            (false, 2)
        );
        let mut good =
            json!({"Mounts": [{"Destination": FIXTURE_COMMAND, "Type": "bind", "RW": false}]});
        check_fixture_mount(&good)?;
        if let Some(rw) = good.pointer_mut("/Mounts/0/RW") {
            *rw = json!(true);
        }
        assert!(check_fixture_mount(&good).is_err());
        assert!(check_fixture_mount(&json!({"Mounts": []})).is_err());
        Ok(())
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn with_fixture_checks_the_binary() {
        use std::os::unix::fs::PermissionsExt;
        assert!(run_for(None).with_fixture(None).unwrap().fixture.is_none());
        assert!(run_for(None)
            .with_fixture(Some(""))
            .unwrap()
            .fixture
            .is_none());
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("code-verify-fixture");
        std::fs::write(&bin, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = bin.to_str().unwrap();
        assert!(
            run_for(None).with_fixture(Some(path)).is_err(),
            "owner-only is not runnable by uid 1003"
        );
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let run = run_for(None).with_fixture(Some(path)).unwrap();
        assert_eq!(run.fixture, Some(std::fs::canonicalize(&bin).unwrap()));
        assert!(run_for(None)
            .with_fixture(Some(dir.path().to_str().unwrap()))
            .is_err());
        assert!(run_for(None)
            .with_fixture(Some("/nonexistent/qa-fixture"))
            .is_err());
        let comma = dir.path().join("a,b");
        std::fs::write(&comma, b"x").unwrap();
        std::fs::set_permissions(&comma, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(run_for(None)
            .with_fixture(Some(comma.to_str().unwrap()))
            .is_err());
    }

    #[test]
    fn inspect_checks() -> Result<(), Fail> {
        let good = json!({"Config": {"User": "0:0"}, "HostConfig": {"ReadonlyRootfs": true, "NetworkMode": "none",
            "Privileged": false, "CapAdd": ["SETUID", "SETGID"], "CapDrop": ["ALL"], "PortBindings": null,
            "PidsLimit": 256, "Memory": 2147483648_u64, "NanoCpus": 2000000000_u64},
            "Mounts": [{"Destination": "/workspaces", "Type": "bind", "RW": false},
                       {"Destination": "/run/noevia-verify", "Type": "volume", "RW": true}]});
        check_inspect(&good, "pass")?;
        assert_eq!(
            check_inspect(&good, "clone"),
            Err("trusted C fixture is readonly and scoped".to_owned())
        );
        for (pointer, value) in [
            ("/HostConfig/Privileged", json!(null)),
            ("/HostConfig/PortBindings", json!({"8030/tcp": []})),
            ("/HostConfig/NanoCpus", json!(0)),
            ("/Mounts/0/RW", json!(true)),
            ("/Mounts/1/RW", json!(false)),
            ("/Config/User", json!("1000")),
        ] {
            let mut bad = good.clone();
            set(&mut bad, pointer, value)?;
            assert!(check_inspect(&bad, "pass").is_err(), "{pointer}");
        }
        Ok(())
    }

    #[test]
    fn top_and_result_lines() -> Result<(), Fail> {
        assert_eq!(read_top(""), (false, 0));
        assert_eq!(
            read_top("PID PPID UID COMMAND\n1 0 0 code-verify-native\n"),
            (false, 1)
        );
        assert_eq!(
            read_top("H\n1 0 0 x\n9 1 1003 node verify.cjs\n"),
            (true, 2)
        );
        assert_eq!(
            case_line(
                "pass",
                &json!({"case": "pass", "status": "verified"}),
                true,
                3
            ),
            r#"{"case":"pass","result":"verified","workerSeen":true,"maximumTasks":3}"#
        );
        assert_eq!(
            case_line(
                "partial",
                &json!({"case": "partial", "status": ""}),
                false,
                0
            ),
            r#"{"case":"partial","result":"no-answer","workerSeen":false,"maximumTasks":0}"#
        );
        assert_eq!(
            last_result("noise\n{\"case\":\"x\"}\n\n")?,
            json!({"case": "x"})
        );
        assert!(last_result("{\"case\":\"x\"}\nnoise").is_err());
        Ok(())
    }

    #[test]
    fn gate_comes_first() {
        let args = vec![
            "p".to_owned(),
            "i".to_owned(),
            "/".to_owned(),
            "f".to_owned(),
        ];
        for (gha, gate) in [
            (None, Some("1")),
            (Some("true"), None),
            (Some("1"), Some("1")),
            (Some("true"), Some("true")),
        ] {
            assert_eq!(
                prepare(&args, gha, gate).err().as_deref(),
                Some("owned isolated GitHub Linux qualification required")
            );
        }
    }

    fn run_for(client: Option<PathBuf>) -> Run {
        Run {
            service: Value::Null,
            image: "qa-image".into(),
            core: PathBuf::from("/qa/core"),
            fixture_image: "qa-fixture".into(),
            tests: PathBuf::from("/qa/core/code-sandbox/tests"),
            run_id: "qa-run".into(),
            owned: PathBuf::from("/qa/owned"),
            client,
            fixture: None,
        }
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn client_args_node_default_and_rust_selector() {
        let base = [
            "run",
            "--interactive",
            "--rm",
            "--name",
            "n-client",
            "--pull",
            "never",
            "--read-only",
            "--network",
            "none",
            "--user",
            "0:0",
            "--cap-drop",
            "ALL",
            "--security-opt",
            "no-new-privileges:true",
            "--pids-limit",
            "128",
            "--memory",
            "512m",
            "--cpus",
            "1",
            "--env",
            "NOEVIA_NATIVE_VERIFIER_QUALIFICATION=1",
            "--mount",
            "type=volume,src=n-socket,dst=/run/noevia-verify,readonly",
        ];
        // Unset: today's Node client, in the order the Node qualifier writes it.
        let node = run_for(None)
            .client_args("n-client", "n-socket", "n-proof", "copy-deadline", "abc")
            .unwrap();
        let mut want: Vec<&str> = base.to_vec();
        want.extend([
            "--mount", "type=bind,src=/qa/core/server,dst=/reviewed-core/server,readonly",
            "--mount", "type=bind,src=/qa/core/code-sandbox/tests/native-verifier-client.cjs,dst=/qualification/client.cjs,readonly",
            "--mount", "type=bind,src=/qa/core/code-sandbox/tests/native-verifier-assertions.cjs,dst=/qualification/native-verifier-assertions.cjs,readonly",
            "--mount", "type=bind,src=/qa/core/code-sandbox/tests/native-verifier-cancel.cjs,dst=/qualification/native-verifier-cancel.cjs,readonly",
            "--mount", "type=volume,src=n-proof,dst=/qualification-proof,readonly",
            "--entrypoint", "node", "qa-image", "/qualification/client.cjs", "copy-deadline", "abc",
        ]);
        assert_eq!(node, want);
        // The Rust client: mounted alone, no core checkout or JS, run as the entrypoint.
        let rust = run_for(Some(PathBuf::from("/qa/bin/code-verify-qualify-client")))
            .client_args("n-client", "n-socket", "n-proof", "pass", "abc")
            .unwrap();
        let mut want: Vec<&str> = base.to_vec();
        want.extend([
            "--mount",
            "type=bind,src=/qa/bin/code-verify-qualify-client,dst=/qualification/client,readonly",
            "--entrypoint",
            "/qualification/client",
            "qa-image",
            "pass",
            "abc",
        ]);
        assert_eq!(rust, want);
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn with_client_checks_the_binary() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        assert!(run_for(None).with_client(None).unwrap().client.is_none());
        assert!(run_for(None)
            .with_client(Some(""))
            .unwrap()
            .client
            .is_none());
        let bin = dir.path().join("client");
        std::fs::write(&bin, "x").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o644)).unwrap();
        let bin_text = bin.to_str().unwrap();
        assert!(run_for(None).with_client(Some(bin_text)).is_err());
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let chosen = run_for(None)
            .with_client(Some(bin_text))
            .unwrap()
            .client
            .unwrap();
        assert_eq!(chosen, std::fs::canonicalize(&bin).unwrap());
        assert!(run_for(None)
            .with_client(Some(dir.path().to_str().unwrap()))
            .is_err());
        assert!(run_for(None)
            .with_client(Some("/qa/missing/client"))
            .is_err());
        let comma = dir.path().join("a,b");
        std::fs::write(&comma, "x").unwrap();
        std::fs::set_permissions(&comma, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            run_for(None)
                .with_client(Some(comma.to_str().unwrap()))
                .err()
                .unwrap(),
            "Docker mount source cannot contain a comma"
        );
    }
}
