//! Parity with noevia deploy/tools/remote-services.sh (verbatim copy in tests/parity/, noevia db22d327): the
//! script's own functions are run by bash, in the same environment and against the same files, beside this crate's.
//! curl is a PATH stub (answers per host from files, records the timeout and the headers it got on fd 3), so
//! nothing leaves the machine. Needs bash; without it the tests say so and skip, except with CI or
//! REMOTE_SERVICES_ORACLE_REQUIRED=1 set, where they fail.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic)]
#![allow(clippy::type_complexity, clippy::useless_vec)]

use std::cell::RefCell;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use remote_services::{
    auth_load, host_allowed, load_env_text, machine, probe, report, services, url_host, Env, Http,
};

const LIB: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/parity/remote-services.sh");

fn have_bash() -> bool {
    let ok = Command::new("bash").arg("-c").arg("[ ${BASH_VERSINFO[0]} -ge 4 ]").status().is_ok_and(|s| s.success());
    if !ok {
        assert!(
            std::env::var_os("CI").is_none() && std::env::var_os("REMOTE_SERVICES_ORACLE_REQUIRED").is_none(),
            "the parity tests need bash >= 4 on PATH"
        );
        eprintln!("skip - the parity tests need bash >= 4 on PATH");
    }
    ok
}

/// A sandbox: an empty working directory (so the script's unquoted globs match nothing), a stub curl and answers.
struct Sandbox {
    dir: tempfile::TempDir,
}

const CURL: &str = r#"#!/bin/bash
url="${@: -1}"; prev=""; t=""; hdr=no
for a in "$@"; do [ "$prev" = --connect-timeout ] && t="$a"; [ "$a" = -H ] && hdr=yes; prev="$a"; done
{ printf 'curl t=%s hdr=%s url=%s\n' "$t" "$hdr" "$url"; [ "$hdr" = yes ] && cat /dev/fd/3 && echo; } >> "$QA_LOG"
for f in "$QA_ANSWERS"/*; do
  [ -f "$f" ] || continue
  if [[ "$url" == *"$(basename "$f")"* ]]; then read -r rc code < "$f"; printf '%s' "$code"; exit "$rc"; fi
done
[ -n "${QA_DEFAULT-}" ] || exit 7
printf '%s' "${QA_DEFAULT#* }"; exit "${QA_DEFAULT%% *}"
"#;

impl Sandbox {
    fn new() -> Sandbox {
        let dir = tempfile::tempdir().unwrap();
        // Explicit modes: the auth file's parent rule must not depend on the builder's umask.
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        for d in ["bin", "answers", "cwd", "files"] {
            std::fs::create_dir(dir.path().join(d)).unwrap();
            std::fs::set_permissions(dir.path().join(d), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let curl = dir.path().join("bin/curl");
        std::fs::write(&curl, CURL).unwrap();
        std::fs::set_permissions(&curl, std::fs::Permissions::from_mode(0o755)).unwrap();
        Sandbox { dir }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    /// `<rc> <code>` for every URL that holds `key`.
    fn answer(&self, key: &str, rc_code: &str) {
        std::fs::write(self.path("answers").join(key), rc_code).unwrap();
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.path("log")).unwrap_or_default()
    }

    /// bash with only PATH (stub first) and `vars`; `body` runs after sourcing the script (or runs the script).
    fn bash(&self, vars: &[(&str, Vec<u8>)], body: &str, args: &[Vec<u8>]) -> (Vec<u8>, Vec<u8>) {
        let path = format!("{}:{}", self.path("bin").display(), std::env::var("PATH").unwrap_or_default());
        let mut cmd = Command::new("bash");
        cmd.env_clear()
            .env("PATH", path)
            .env("LC_ALL", "C")
            .env("LIB", LIB)
            .env("QA_LOG", self.path("log"))
            .env("QA_ANSWERS", self.path("answers"))
            .current_dir(self.path("cwd"))
            .arg("-c")
            .arg(body)
            .arg("_");
        for (k, v) in vars {
            cmd.env(k, OsString::from_vec(v.clone()));
        }
        for a in args {
            cmd.arg(OsString::from_vec(a.clone()));
        }
        let out = cmd.output().unwrap();
        (out.stdout, out.stderr)
    }
}

fn env_of(vars: &[(&str, Vec<u8>)]) -> Env {
    Env::from_pairs(vars.iter().map(|(k, v)| (k.to_string(), v.clone())))
}

/// The stub's answers for the Rust side: by host substring, then the default; what it was asked is recorded.
struct Stub {
    answers: Vec<(String, String)>,
    default: Option<String>,
    asked: RefCell<Vec<(Vec<u8>, Vec<Vec<u8>>, Duration)>>,
}

impl Stub {
    fn new(answers: &[(&str, &str)], default: Option<&str>) -> Stub {
        Stub {
            answers: answers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            default: default.map(str::to_string),
            asked: RefCell::new(Vec::new()),
        }
    }
}

impl Http for Stub {
    fn status(&self, url: &[u8], headers: &[Vec<u8>], timeout: Duration) -> Option<u16> {
        self.asked.borrow_mut().push((url.to_vec(), headers.to_vec(), timeout));
        let text = String::from_utf8_lossy(url);
        let a = self.answers.iter().find(|(k, _)| text.contains(k.as_str())).map(|(_, v)| v.clone());
        let a = a.or_else(|| self.default.clone())?;
        let (rc, code) = a.split_once(' ').unwrap_or((a.as_str(), ""));
        if rc != "0" || code.is_empty() || code == "000" {
            return None;
        }
        code.parse().ok()
    }
}

/// Splits `#<i>` marker lines (one per case, written by the bash loop to both streams) into per-case text.
fn cases(out: &[u8], n: usize) -> Vec<Vec<u8>> {
    let mut parts = vec![Vec::new(); n];
    let mut cur: Option<usize> = None;
    for line in out.split_inclusive(|b| *b == b'\n') {
        let s = String::from_utf8_lossy(line);
        if let Some(i) = s.strip_prefix("#=").and_then(|r| r.trim_end().parse::<usize>().ok()) {
            cur = Some(i);
            continue;
        }
        if let Some(i) = cur {
            parts[i].extend_from_slice(line);
        }
    }
    parts
}

/// A fixed-seed generator (no rand dependency): strings over an alphabet chosen to hit the script's rules.
fn generated(seed: u64, n: usize, alphabet: &[&str], max_len: usize) -> Vec<String> {
    let mut s = seed;
    let mut next = move || {
        s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (s >> 33) as usize
    };
    (0..n)
        .map(|_| {
            let len = 1 + next() % max_len;
            (0..len).map(|_| alphabet[next() % alphabet.len()]).collect()
        })
        .collect()
}

#[test]
fn host_rules_match_the_script() {
    if !have_bash() {
        return;
    }
    let sb = Sandbox::new();
    let mut hosts: Vec<String> = [
        "10.0.0.1", "10.255.255.255", "127.0.0.1", "192.168.1.5", "192.169.1.5", "172.15.0.1", "172.16.0.1",
        "172.31.9.9", "172.32.0.1", "169.254.1.1", "169.253.1.1", "100.63.0.1", "100.64.0.7", "100.127.1.1",
        "100.128.0.1", "8.8.8.8", "256.1.1.1", "10.0.0.256", "010.0.0.1", "1.2.3", "1.2.3.4.5", "10.0.0.1.lan",
        "0010.0.0.1", "[::1]", "[fd00::1]", "[FD12::]", "[fd]", "[fe80::1]", "[fe80:1]", "[fe81::1]", "[2001:db8::1]",
        "pi5", "PI5", "pi5.lan", "pi5.LAN", "x.local", ".local", "local", "a.home.arpa", "b.internal", "c.ts.net",
        "c.ts.net.", "example.com", "a..lan", "-a", "a-", "a_b", "é.lan", "a\\b", "a b", "", "x.lan-",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    hosts.extend(generated(7, 400, &["1", "0", "2", "5", ".", "a", "-", "l", "n", "[", "]", ":", "f", "d"], 14));
    hosts.retain(|h| !h.is_empty());
    let args: Vec<Vec<u8>> = hosts.iter().map(|h| h.as_bytes().to_vec()).collect();
    let (out, _) =
        sb.bash(&[], r#"source "$LIB"; for h in "$@"; do remote_host_allowed "$h" && echo 1 || echo 0; done"#, &args);
    let bash: Vec<bool> = String::from_utf8_lossy(&out).lines().map(|l| l == "1").collect();
    assert_eq!(bash.len(), hosts.len());
    for (h, b) in hosts.iter().zip(bash) {
        assert_eq!(host_allowed(h.as_bytes()), b, "host {h:?}");
    }
}

#[test]
fn urls_and_probe_answers_match_the_script() {
    if !have_bash() {
        return;
    }
    let sb = Sandbox::new();
    let mut urls: Vec<String> = [
        "http://pi5.lan:8080/health", "https://pi5.lan/health", "http://pi5.lan", "http://pi5.lan?x", "http://pi5.lan#f",
        "http://pi5.lan:/x", "http://pi5.lan:123456/x", "http://pi5.lan:65535", "http://user@pi5.lan/",
        "http://user:pw@pi5.lan/", "ftp://pi5.lan/", "HTTP://pi5.lan/", "http://[fd00::1]:80/x", "http://[fd00::1]x",
        "http://[g::1]/", "http://[]/", "http://10.0.0.5:9/h", "http://8.8.8.8/", "http://a\\b/", "http://a b/",
        "http://x.lan/\npath", "http://example.com/", "http:///x", "http://pi5", "http://PI5.LAN/", "http://é.lan/",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    urls.extend(
        generated(11, 300, &["http://", "https://", "pi5", ".lan", "10.0.0.1", "[fd::1]", ":", "80", "/", "?", "@", "#", "x"], 6),
    );
    let args: Vec<Vec<u8>> = urls.iter().map(|u| u.as_bytes().to_vec()).collect();
    let body = r##"source "$LIB"; i=0; for u in "$@"; do echo "#=$i"; NOEVIA_REMOTE_EMBEDDING_HEALTH_URL=$u; remote_probe embedding; i=$((i+1)); done"##;
    let (out, _) = sb.bash(&[("QA_DEFAULT", b"0 204".to_vec())], body, &args);
    let bash = cases(&out, urls.len());
    let stub = Stub::new(&[], Some("0 204"));
    for (u, b) in urls.iter().zip(bash) {
        let env = env_of(&[("NOEVIA_REMOTE_EMBEDDING_HEALTH_URL", u.as_bytes().to_vec())]);
        let mut line = probe(&env, b"embedding", &stub, &mut |_| {}).line();
        line.push(b'\n');
        assert_eq!(String::from_utf8_lossy(&line), String::from_utf8_lossy(&b), "url {u:?}");
        // The host the script's regex captures is the one the host rule sees.
        if url_host(u.as_bytes()).is_some() {
            assert!(!b.starts_with(b"refused|health URL must"), "url {u:?}");
        }
    }
}

#[test]
fn answers_timeouts_and_variables_match_the_script() {
    if !have_bash() {
        return;
    }
    // (answer "<curl rc> <http code>", timeout value, extra variables)
    let answers = ["0 200", "0 204", "0 299", "0 301", "0 401", "0 403", "0 404", "0 500", "28 000", "0 000", "7 ", "6 200"];
    let timeouts = ["", "1", "30", "31", "0", "00", "007", "abc", "-1", " 5", "2.5"];
    let mut runs: Vec<(String, String, Vec<(&str, Vec<u8>)>)> = Vec::new();
    for a in answers {
        runs.push((a.to_string(), String::new(), vec![]));
    }
    for t in timeouts {
        runs.push(("28 000".to_string(), t.to_string(), vec![]));
    }
    // Earlier names, role names winning, empty role names falling back, MACHINE labels.
    runs.push(("0 200".into(), String::new(), vec![("NOEVIA_REMOTE_EMBED_MACHINE", b"pi5 box!".to_vec())]));
    runs.push((
        "0 200".into(),
        String::new(),
        vec![("NOEVIA_REMOTE_EMBEDDING_MACHINE", b"".to_vec()), ("NOEVIA_REMOTE_EMBED_MACHINE", b"old".to_vec())],
    ));
    runs.push((
        "0 200".into(),
        String::new(),
        vec![("NOEVIA_REMOTE_EMBEDDING_MACHINE", b"new".to_vec()), ("NOEVIA_REMOTE_EMBED_MACHINE", b"old".to_vec())],
    ));
    runs.push(("0 200".into(), String::new(), vec![("NOEVIA_REMOTE_EMBEDDING_MACHINE", "x".repeat(60).into_bytes())]));
    runs.push(("0 200".into(), String::new(), vec![("NOEVIA_REMOTE_EMBEDDING_MACHINE", "é_ü.-9".as_bytes().to_vec())]));
    for (i, (answer, timeout, extra)) in runs.iter().enumerate() {
        let sb = Sandbox::new();
        sb.answer("pi5.lan", answer);
        let mut vars: Vec<(&str, Vec<u8>)> = vec![("NOEVIA_REMOTE_EMBED_HEALTH_URL", b"http://pi5.lan:8080/health".to_vec())];
        if !timeout.is_empty() {
            vars.push(("NOEVIA_REMOTE_PROBE_TIMEOUT", timeout.as_bytes().to_vec()));
        }
        vars.extend(extra.iter().cloned());
        let (out, _) = sb.bash(&vars, r#"source "$LIB"; remote_probe embedding; remote_machine embed; echo"#, &[]);
        let env = env_of(&vars);
        let stub = Stub::new(&[("pi5.lan", answer)], None);
        let mut ours = probe(&env, b"embedding", &stub, &mut |_| {}).line();
        ours.push(b'\n');
        ours.extend(machine(&env, b"embed"));
        ours.push(b'\n');
        assert_eq!(String::from_utf8_lossy(&ours), String::from_utf8_lossy(&out), "run {i}: {answer} {timeout:?}");
        // The timeout curl was given is the one the Rust probe used.
        let log = sb.log();
        let t = log.lines().find_map(|l| l.strip_prefix("curl t=")).and_then(|r| r.split(' ').next()).unwrap_or("");
        let asked = stub.asked.borrow();
        assert_eq!(asked.len(), 1, "run {i}");
        assert_eq!(asked[0].2, Duration::from_secs(t.parse().unwrap()), "run {i}: curl got {t:?}");
    }
}

#[test]
fn service_lists_match_the_script() {
    if !have_bash() {
        return;
    }
    let sb = Sandbox::new();
    let mut lists: Vec<String> = [
        "embed,rerank", "embedding", " Embed , RERANK ,", ",,kev,,laya,", "decision,kev", "x,embed,y", "*", "a b,c",
        "embed,embedding,embed", "\tsensitivity\n", "unknown", ",", "KEV,Laya,EMBED,Rerank,decision",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    lists.extend(generated(3, 200, &["embed", "kev", "laya", "rerank", ",", " ", "X", "ing", "decision", "?"], 8));
    let args: Vec<Vec<u8>> = lists.iter().map(|s| s.as_bytes().to_vec()).collect();
    let body = r##"source "$LIB"; i=0; for v in "$@"; do echo "#=$i"; echo "#=$i" >&2; NOEVIA_REMOTE_SERVICES=$v; remote_services; i=$((i+1)); done"##;
    let (out, err) = sb.bash(&[], body, &args);
    let (outs, errs) = (cases(&out, lists.len()), cases(&err, lists.len()));
    for (i, l) in lists.iter().enumerate() {
        let (roles, warnings) = services(&env_of(&[("NOEVIA_REMOTE_SERVICES", l.as_bytes().to_vec())]));
        let ours: String = roles.iter().map(|r| format!("{r}\n")).collect();
        assert_eq!(ours, String::from_utf8_lossy(&outs[i]), "list {l:?}");
        let ours: String = warnings.iter().map(|w| format!("{}\n", String::from_utf8_lossy(w))).collect();
        assert_eq!(ours, String::from_utf8_lossy(&errs[i]), "list {l:?} warnings");
    }
}

#[test]
fn env_files_match_the_script() {
    if !have_bash() {
        return;
    }
    let files: Vec<&[u8]> = vec![
        b"NOEVIA_REMOTE_SERVICES=embed\nNOEVIA_REMOTE_EMBED_HEALTH_URL=\"http://pi5.lan/h\"\n",
        b"  NOEVIA_REMOTE_X='q'\r\nNOEVIA_REMOTE_X=second\n",
        b"export NOEVIA_REMOTE_A=1\nNOEVIA_REMOTE_=2\nNOEVIA_REMOTE_b=3\nOTHER=4\nNOEVIA_REMOTE_C==5",
        b"NOEVIA_REMOTE_Q=\"'x'\"\nNOEVIA_REMOTE_R='\"y\"'\nNOEVIA_REMOTE_S=\"\nNOEVIA_REMOTE_T=''\n",
        b"NOEVIA_REMOTE_PRESET=from-file\nNOEVIA_REMOTE_EMPTY=from-file\nNOEVIA_REMOTE_LAST=no-newline",
        b"\tNOEVIA_REMOTE_TAB=1 2 3 \nNOEVIA_REMOTE_CR=a\rb\r\r\n# NOEVIA_REMOTE_COMMENT=1\n",
        b"",
    ];
    for (i, f) in files.iter().enumerate() {
        let sb = Sandbox::new();
        let file = sb.path("files/env");
        std::fs::write(&file, f).unwrap();
        let file_var = file.as_os_str().to_os_string().into_vec();
        let vars: Vec<(&str, Vec<u8>)> = vec![
            ("NOEVIA_REMOTE_ENV_FILE", file_var),
            ("NOEVIA_REMOTE_PRESET", b"from-env".to_vec()),
            ("NOEVIA_REMOTE_EMPTY", b"".to_vec()),
        ];
        let (out, _) = sb.bash(&vars, r#"source "$LIB"; remote_load_env; env | grep '^NOEVIA_REMOTE_' | LC_ALL=C sort"#, &[]);
        let mut env = env_of(&vars);
        load_env_text(&mut env, f);
        let mut ours = env_listing(&env);
        ours.sort();
        let ours: String = ours.iter().map(|l| format!("{l}\n")).collect();
        assert_eq!(ours, String::from_utf8_lossy(&out), "file {i}");
    }
}

/// `env | grep '^NOEVIA_REMOTE_'` of an [`Env`] built only from NOEVIA_REMOTE_* names (multi-line values split
/// into lines as `env` prints them, so the grep keeps only the first).
fn env_listing(env: &Env) -> Vec<String> {
    let names = [
        "NOEVIA_REMOTE_ENV_FILE", "NOEVIA_REMOTE_PRESET", "NOEVIA_REMOTE_EMPTY", "NOEVIA_REMOTE_SERVICES",
        "NOEVIA_REMOTE_EMBED_HEALTH_URL", "NOEVIA_REMOTE_X", "NOEVIA_REMOTE_C", "NOEVIA_REMOTE_Q", "NOEVIA_REMOTE_R",
        "NOEVIA_REMOTE_S", "NOEVIA_REMOTE_T", "NOEVIA_REMOTE_LAST", "NOEVIA_REMOTE_TAB", "NOEVIA_REMOTE_CR",
        "NOEVIA_REMOTE_A", "NOEVIA_REMOTE_", "NOEVIA_REMOTE_b",
    ];
    names
        .iter()
        .filter_map(|n| env.get(n).map(|v| format!("{n}={}", String::from_utf8_lossy(v))))
        .collect()
}

#[test]
fn auth_files_match_the_script() {
    if !have_bash() {
        return;
    }
    let sb = Sandbox::new();
    let files = sb.path("files");
    // Explicit modes: the parent rule must not depend on the builder's umask.
    std::fs::set_permissions(&files, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(sb.dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let write = |name: &str, body: &[u8], mode: u32| -> Vec<u8> {
        let p = files.join(name);
        std::fs::write(&p, body).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
        p.into_os_string().into_vec()
    };
    let key = b"Authorization: Bearer qa-key-1\n";
    let mut paths: Vec<Vec<u8>> = vec![
        write("ok", key, 0o600),
        write("ro", key, 0o400),
        write("wo", key, 0o200),
        write("crlf", b"Authorization: Bearer qa\r\nX-QA:  two \r\n\r\n", 0o600),
        write("open", key, 0o644),
        write("exec", key, 0o700),
        write("empty", b"", 0o600),
        write("big", &vec![b'a'; 9000], 0o600),
        write("cr", b"Authorization: Bear\rer qa\n", 0o600),
        write("host", b"Host: pi5.lan\n", 0o600),
        write("HOST2", b"X-A: 1\nhOsT: x\n", 0o600),
        write("bad", b"not a header\n", 0o600),
        write("space", b" Authorization: x\n", 0o600),
        write("novalue", b"Authorization:   \n", 0o600),
        write("blank", b"\n \n\t\n", 0o600),
        write("nul", b"Authorization: a\0b\n", 0o600),
        write("nonl", b"X-QA: last", 0o600),
        write("high", "X-QA: caf\u{e9}\n".as_bytes(), 0o600),
        b"relative/key".to_vec(),
        format!("{}/./ok", files.display()).into_bytes(),
        format!("{}/sub/../ok", files.display()).into_bytes(),
        format!("{}/..", files.display()).into_bytes(),
        format!("{}//ok", files.display()).into_bytes(),
        format!("{}/missing", files.display()).into_bytes(),
        files.clone().into_os_string().into_vec(),
    ];
    symlink(files.join("ok"), files.join("link")).unwrap();
    paths.push(files.join("link").into_os_string().into_vec());
    std::fs::create_dir(sb.path("real")).unwrap();
    std::fs::set_permissions(sb.path("real"), std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::copy(files.join("ok"), sb.path("real/ok")).unwrap();
    std::fs::set_permissions(sb.path("real/ok"), std::fs::Permissions::from_mode(0o600)).unwrap();
    symlink(sb.path("real"), sb.path("dirlink")).unwrap();
    paths.push(sb.path("dirlink/ok").into_os_string().into_vec());
    for (name, mode) in [("gw", 0o770), ("ww", 0o777), ("sticky", 0o1777), ("low", 0o070), ("closed", 0o700)] {
        let d = sb.path(name);
        std::fs::create_dir(&d).unwrap();
        std::fs::copy(files.join("ok"), d.join("ok")).unwrap();
        std::fs::set_permissions(d.join("ok"), std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(mode)).unwrap();
        paths.push(d.join("ok").into_os_string().into_vec());
    }
    for p in &paths {
        let vars = vec![("NOEVIA_REMOTE_EMBED_AUTH_FILE", p.clone())];
        let (out, err) = sb.bash(
            &vars,
            r#"source "$LIB"; remote_auth_load embedding; echo "rc=$?"; printf '%s' "$remote_auth_header""#,
            &[],
        );
        let ours = auth_load(&env_of(&vars), b"embedding");
        let (rc, header, warning) = match ours {
            Ok(Some(lines)) => (0, lines.iter().map(|l| [l.as_slice(), b"\n"].concat()).collect::<Vec<u8>>(), Vec::new()),
            Ok(None) => (0, Vec::new(), Vec::new()),
            Err(w) => (1, Vec::new(), [w.as_slice(), b"\n"].concat()),
        };
        let ours_out = [format!("rc={rc}\n").into_bytes(), header].concat();
        let name = String::from_utf8_lossy(p);
        assert_eq!(String::from_utf8_lossy(&ours_out), String::from_utf8_lossy(&out), "auth file {name}");
        assert_eq!(String::from_utf8_lossy(&warning), String::from_utf8_lossy(&err), "auth file {name}");
    }
    for name in ["gw", "ww", "sticky", "low", "closed"] {
        std::fs::set_permissions(sb.path(name), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
}

#[test]
fn the_sent_key_and_its_answers_match_the_script() {
    if !have_bash() {
        return;
    }
    for answer in ["0 200", "0 401", "0 403", "0 500"] {
        let sb = Sandbox::new();
        sb.answer("pi5.lan", answer);
        let key = sb.path("files/key");
        std::fs::write(&key, b"Authorization: Bearer qa-key-2\r\nX-QA: 1\n").unwrap();
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        let vars = vec![
            ("NOEVIA_REMOTE_RERANKER_HEALTH_URL", b"http://pi5.lan/health".to_vec()),
            ("NOEVIA_REMOTE_RERANK_AUTH_FILE", key.into_os_string().into_vec()),
        ];
        let (out, _) = sb.bash(&vars, r#"source "$LIB"; remote_probe rerank"#, &[]);
        let stub = Stub::new(&[("pi5.lan", answer)], None);
        let ours = probe(&env_of(&vars), b"rerank", &stub, &mut |_| {});
        assert_eq!(format!("{}\n", String::from_utf8_lossy(&ours.line())), String::from_utf8_lossy(&out), "{answer}");
        // curl got the validated lines (CR dropped) on fd 3; the Rust probe was handed the same lines.
        let log = sb.log();
        assert!(log.contains("hdr=yes"), "{log}");
        assert!(log.contains("Authorization: Bearer qa-key-2\nX-QA: 1\n"), "{log}");
        let asked = stub.asked.borrow();
        assert_eq!(asked[0].1, vec![b"Authorization: Bearer qa-key-2".to_vec(), b"X-QA: 1".to_vec()]);
    }
}

#[test]
fn the_report_and_the_list_match_the_script_run_as_a_program() {
    if !have_bash() {
        return;
    }
    let sb = Sandbox::new();
    sb.answer("pi5.lan", "0 200");
    sb.answer("100.64.0.7", "0 401");
    sb.answer("10.0.0.9", "28 000");
    sb.answer("kev.lan", "0 503");
    let vars: Vec<(&str, Vec<u8>)> = vec![
        ("NOEVIA_REMOTE_SERVICES", b"embed,rerank,laya,bogus,kev,embedding".to_vec()),
        ("NOEVIA_REMOTE_EMBED_HEALTH_URL", b"http://pi5.lan:8080/health".to_vec()),
        ("NOEVIA_REMOTE_EMBED_MACHINE", b"pi5".to_vec()),
        ("NOEVIA_REMOTE_RERANK_HEALTH_URL", b"http://100.64.0.7:8080/health".to_vec()),
        ("NOEVIA_REMOTE_DECISION_HEALTH_URL", b"http://kev.lan/health".to_vec()),
        ("NOEVIA_REMOTE_DECISION_AUTH_FILE", b"relative".to_vec()),
        ("NOEVIA_REMOTE_PROBE_TIMEOUT", b"2".to_vec()),
    ];
    let stub = Stub::new(&[("pi5.lan", "0 200"), ("100.64.0.7", "0 401"), ("10.0.0.9", "28 000"), ("kev.lan", "0 503")], None);
    for arg in [None, Some("--probe"), Some("--list")] {
        let args: Vec<Vec<u8>> = arg.iter().map(|a| a.as_bytes().to_vec()).collect();
        let (out, err) = sb.bash(&vars, r#"bash "$LIB" "$@""#, &args);
        let env = env_of(&vars);
        let mut warnings: Vec<String> = Vec::new();
        let ours = if arg == Some("--list") {
            let (roles, w) = services(&env);
            warnings.extend(w.iter().map(|w| String::from_utf8_lossy(w).into_owned()));
            roles.iter().map(|r| format!("{r}\n")).collect::<String>().into_bytes()
        } else {
            report(&env, &stub, &mut |w| warnings.push(String::from_utf8_lossy(&w).into_owned()))
        };
        assert_eq!(String::from_utf8_lossy(&ours), String::from_utf8_lossy(&out), "{arg:?}");
        // The two streams of the script interleave (its list runs in a process substitution): compare as sets.
        let mut theirs: Vec<String> = String::from_utf8_lossy(&err).lines().map(str::to_string).collect();
        theirs.sort();
        warnings.sort();
        assert_eq!(warnings, theirs, "{arg:?}");
    }
    let (_, err) = sb.bash(&vars, r#"bash "$LIB" --nope; echo "rc=$?" >&2"#, &[]);
    assert!(String::from_utf8_lossy(&err).ends_with("rc=64\n"));
}

#[test]
fn the_script_copy_is_the_pinned_one() {
    // A re-copy must re-run these tests: the header names the source commit.
    let text = std::fs::read_to_string(Path::new(LIB)).unwrap();
    assert!(text.starts_with("#!/usr/bin/env bash\n"));
    assert!(text.contains("remote_known_services=\"decision sensitivity embedding reranker\""));
    assert_eq!(text.lines().count(), 306);
}
