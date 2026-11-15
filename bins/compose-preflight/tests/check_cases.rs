//! deploy/preflight/test_check.php, case for case (the verbatim copy is tests/fixtures/test_check.php),
//! plus the PHP type quirks the port has to keep.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

mod common;

use common::{a, n, o, s, TempDir, J};
use compose_preflight::check::{
    env_key_drift, model_loader_boundary, native_egress_profile, resolve_host_path, service_env, service_networks,
    validate_mounts, Thrown,
};
use std::os::unix::fs::symlink;

fn config_for(source: &str, readonly: bool) -> J {
    o(vec![("services", o(vec![("web", o(vec![("volumes", a(vec![o(vec![("type", s("bind")), ("source", s(source)), ("read_only", J::B(readonly))])]))]))]))])
}

fn mounts(c: &J, protected: &str) -> Vec<Vec<u8>> {
    validate_mounts(&c.val(), protected.as_bytes()).unwrap()
}

#[test]
fn mounts_as_test_check_php() {
    let t = TempDir::new("mounts");
    let root = t.path("");
    std::fs::create_dir(t.path("boot")).unwrap();
    std::fs::create_dir(t.path("appdata")).unwrap();
    symlink(t.path("boot"), t.path("alias")).unwrap();
    symlink("boot", t.path("relative")).unwrap();
    symlink("loop", t.path("loop")).unwrap();
    let boot = t.path("boot");
    for source in [
        format!("{root}/boot"),
        format!("{root}/boot/future"),
        format!("{root}/alias/future"),
        format!("{root}/relative/future"),
        root.clone(),
        format!("{root}/appdata/../boot/state"),
    ] {
        assert!(!mounts(&config_for(&source, false), &boot).is_empty(), "Unsafe path accepted: {source}");
    }
    for source in [format!("{root}/appdata"), format!("{root}/boot-backup"), format!("{root}/alias/../appdata"), format!("{root}/missing/../appdata")] {
        assert_eq!(mounts(&config_for(&source, false), &boot), Vec::<Vec<u8>>::new(), "Safe path rejected: {source}");
    }
    assert!(mounts(&config_for(&boot, true), &boot).is_empty(), "Read-only mount rejected");
    let looped = mounts(&config_for(&t.path("loop"), false), &boot);
    assert_eq!(looped, vec![b"web: could not resolve a writable bind safely.".to_vec()], "Symlink loop accepted");
    assert!(!mounts(&config_for("relative/state", false), "/boot").is_empty(), "Relative source accepted");
    let unresolved = o(vec![("services", o(vec![("web", o(vec![("volumes", a(vec![s("/boot:/data")]))]))]))]);
    assert_eq!(mounts(&unresolved, "/boot"), vec![b"web: unresolved mount; use Compose config JSON.".to_vec()]);
    let managed = o(vec![("services", o(vec![("web", o(vec![("volumes", a(vec![o(vec![("type", s("volume")), ("source", s("web-state"))])]))]))]))]);
    assert!(mounts(&managed, "/boot").is_empty(), "Managed volume rejected");
    let driver = o(vec![("services", o(vec![])), ("volumes", o(vec![("state", o(vec![("driver_opts", o(vec![("device", s("/boot"))]))]))]))]);
    assert_eq!(
        mounts(&driver, "/boot"),
        vec![b"state: volume driver options need separate host verification; use a normal bind for local paths.".to_vec()]
    );
    // The exact messages of the two unsafe kinds.
    assert_eq!(mounts(&config_for(&format!("{root}/alias/x"), false), &boot), vec![b"web: writable bind exposes the protected boot directory.".to_vec()]);
}

#[test]
fn resolve_host_path_rules() {
    assert_eq!(resolve_host_path(b""), Err(Thrown));
    assert_eq!(resolve_host_path(b"rel"), Err(Thrown));
    assert_eq!(resolve_host_path(b"/a\0b"), Err(Thrown));
    let t = TempDir::new("resolve");
    let root = t.path("");
    assert_eq!(resolve_host_path(format!("{root}/./x//y/../z/").as_bytes()).unwrap(), format!("{root}/x/z").into_bytes());
    assert_eq!(resolve_host_path(b"/..").unwrap(), b"/".to_vec());
    assert_eq!(resolve_host_path(b"/").unwrap(), b"/".to_vec());
    symlink("../up", t.path("rel")).unwrap();
    let parent = std::path::Path::new(&root).parent().unwrap().to_str().unwrap().to_string();
    assert_eq!(resolve_host_path(format!("{root}/rel/deeper").as_bytes()).unwrap(), format!("{parent}/up/deeper").into_bytes());
    // Dangling absolute link: the target's missing components are kept.
    symlink(format!("{root}/nowhere/far"), t.path("dangling")).unwrap();
    assert_eq!(resolve_host_path(format!("{root}/dangling/x").as_bytes()).unwrap(), format!("{root}/nowhere/far/x").into_bytes());
    // A chain of 40 links resolves; 41 is a loop.
    for i in 0..41 {
        symlink(format!("l{}", i + 1), t.path(&format!("l{i}"))).unwrap();
    }
    std::fs::create_dir(t.path("l41")).unwrap();
    assert_eq!(resolve_host_path(t.path("l1").as_bytes()).unwrap(), t.path("l41").into_bytes());
    assert_eq!(resolve_host_path(t.path("l0").as_bytes()), Err(Thrown));
}

#[test]
fn mount_type_quirks() {
    let quirks = |volumes: J| mounts(&o(vec![("services", o(vec![("web", o(vec![("volumes", volumes)]))]))]), "/boot");
    // A non-array volumes value is skipped (PHP warns), so is a string service.
    assert!(quirks(s("x")).is_empty());
    assert!(quirks(n("5")).is_empty());
    assert!(mounts(&o(vec![("services", o(vec![("web", s("volumes"))]))]), "/boot").is_empty());
    // read_only must be the boolean true; "true" or 1 still counts as writable.
    for ro in [s("true"), n("1")] {
        let v = a(vec![o(vec![("type", s("bind")), ("source", s("/boot/x")), ("read_only", ro)])]);
        assert_eq!(quirks(v).len(), 1);
    }
    // type must be the string 'bind'; a non-string source cannot be resolved.
    assert!(quirks(a(vec![o(vec![("type", s("BIND")), ("source", s("/boot"))])])).is_empty());
    assert_eq!(quirks(a(vec![o(vec![("type", s("bind")), ("source", n("1"))])])), vec![b"web: could not resolve a writable bind safely.".to_vec()]);
    assert_eq!(quirks(a(vec![o(vec![("type", s("bind"))])])), vec![b"web: could not resolve a writable bind safely.".to_vec()]);
    // A list of services names them by index.
    let listed = o(vec![("services", a(vec![o(vec![("volumes", a(vec![s("x")]))])]))]);
    assert_eq!(mounts(&listed, "/boot"), vec![b"0: unresolved mount; use Compose config JSON.".to_vec()]);
    // driver_opts uses empty(): "0", [], 0 and "" are empty.
    for (opt, blocked) in [(s("0"), false), (a(vec![]), false), (n("0"), false), (s(""), false), (s("x"), true), (n("0.5"), true)] {
        let c = o(vec![("services", o(vec![])), ("volumes", o(vec![("v", o(vec![("driver_opts", opt)]))]))]);
        assert_eq!(mounts(&c, "/boot").len(), usize::from(blocked));
    }
}

#[test]
fn env_drift_as_test_check_php() {
    let t = TempDir::new("drift");
    let expected = t.path("keys.txt");
    std::fs::write(&expected, "MCP_SERVERS\nTAVILY_API_KEY\nUI_PORT\n").unwrap();
    let e = expected.as_bytes();
    let with_all = o(vec![("services", o(vec![("web", o(vec![("environment", o(vec![("MCP_SERVERS", s("")), ("TAVILY_API_KEY", s("")), ("UI_PORT", s("8021"))]))]))]))]);
    assert!(env_key_drift(&with_all.val(), e, "web").is_empty(), "Complete env set reported as drift");
    let missing = o(vec![("services", o(vec![("web", o(vec![("environment", o(vec![("UI_PORT", s("8021"))]))]))]))]);
    let drift = env_key_drift(&missing.val(), e, "web");
    assert_eq!(drift, vec![b"web: missing env keys versus the repository: MCP_SERVERS, TAVILY_API_KEY".to_vec()]);
    let list_form = o(vec![("services", o(vec![("web", o(vec![("environment", a(vec![s("MCP_SERVERS=x"), s("TAVILY_API_KEY=y"), s("UI_PORT=8021")]))]))]))]);
    assert!(env_key_drift(&list_form.val(), e, "web").is_empty(), "List-form environment not understood");
    assert!(env_key_drift(&with_all.val(), t.path("absent.txt").as_bytes(), "web").is_empty());
    let no_web = o(vec![("services", o(vec![("diary", a(vec![]))]))]);
    assert_eq!(env_key_drift(&no_web.val(), e, "web"), vec![b"web: service not present in the resolved configuration.".to_vec()]);
    // Lines are trimmed, blanks dropped, a repeated missing key is named twice (array_diff keeps it).
    std::fs::write(&expected, " A \r\n\n\tB\nA\n").unwrap();
    assert_eq!(env_key_drift(&missing.val(), e, "web"), vec![b"web: missing env keys versus the repository: A, B, A".to_vec()]);
    // A numeric key is an integer in PHP: the map entry counts as the list form of its value.
    std::fs::write(&expected, "123\nX\n").unwrap();
    let numeric = o(vec![("services", o(vec![("web", o(vec![("environment", o(vec![("123", s("X=1"))]))]))]))]);
    assert_eq!(env_key_drift(&numeric.val(), e, "web"), vec![b"web: missing env keys versus the repository: 123".to_vec()]);
    // An empty expectation file means no check.
    std::fs::write(&expected, "\n \n").unwrap();
    assert!(env_key_drift(&no_web.val(), e, "web").is_empty());
}

fn tok() -> String {
    "a".repeat(64)
}

fn good_boundary() -> J {
    o(vec![(
        "services",
        o(vec![
            ("model-loader", o(vec![("environment", o(vec![("MODEL_LOADER_TOKEN", s(&tok()))])), ("networks", o(vec![("models", J::Null)]))])),
            ("web", o(vec![("environment", o(vec![("MODEL_LOADER_TOKEN", s(&tok()))])), ("networks", o(vec![("default", J::Null), ("models", J::Null)]))])),
            ("diary", o(vec![("networks", o(vec![("default", J::Null)]))])),
        ]),
    )])
}

fn boundary(c: &J) -> Vec<Vec<u8>> {
    model_loader_boundary(&c.val()).unwrap()
}

#[test]
fn boundary_as_test_check_php() {
    let good = good_boundary();
    assert!(boundary(&good).is_empty(), "Isolated, token-gated model-loader rejected");
    assert!(boundary(&o(vec![("services", o(vec![("web", a(vec![]))]))])).is_empty());
    let unset = good.clone().set(&["services", "model-loader", "environment"], a(vec![]));
    assert_eq!(boundary(&unset), vec![b"model-loader: MODEL_LOADER_TOKEN is unset or shorter than 32 characters (openssl rand -hex 32).".to_vec()]);
    let short = good.clone().set(&["services", "model-loader", "environment", "MODEL_LOADER_TOKEN"], s("abc"));
    assert_eq!(boundary(&short).len(), 2, "short token, and web's now differs");
    let webless = good.clone().set(&["services", "web", "environment"], a(vec![]));
    assert_eq!(boundary(&webless), vec![b"web: MODEL_LOADER_TOKEN is missing or differs from model-loader's.".to_vec()]);
    assert!(!boundary(&webless).concat().windows(64).any(|w| w == tok().as_bytes()), "Boundary message leaked the token");
    let shared = good.clone().set(&["services", "diary", "networks"], o(vec![("default", J::Null), ("models", J::Null)]));
    assert_eq!(boundary(&shared), vec![b"diary: shares a network with model-loader and could resolve it (models).".to_vec()]);
    let defaults = good.clone().unset(&["services", "model-loader", "networks"]).unset(&["services", "diary", "networks"]);
    assert_eq!(boundary(&defaults), vec![b"diary: shares a network with model-loader and could resolve it (default).".to_vec()]);
    let host = good.clone().set(&["services", "diary", "network_mode"], s("host"));
    assert_eq!(boundary(&host), vec![b"diary: shares a network with model-loader and could resolve it (mode:host).".to_vec()]);
    let list_env = good.clone().set(&["services", "model-loader", "environment"], a(vec![s(&format!("MODEL_LOADER_TOKEN={}", tok()))]));
    assert!(boundary(&list_env).is_empty(), "List-form token not understood");
}

#[test]
fn boundary_quirks() {
    let good = good_boundary();
    let manager_host = good.clone().set(&["services", "model-loader", "network_mode"], s("host"));
    assert_eq!(boundary(&manager_host), vec![b"model-loader: host networking exposes the socket-backed API.".to_vec()]);
    let via = good.clone().set(&["services", "diary", "network_mode"], s("service:model-loader"));
    assert_eq!(boundary(&via), vec![b"diary: shares a network with model-loader and could resolve it (mode:service:model-loader).".to_vec()]);
    // Both on host: intersect gives mode:host, the loop adds it again, array_unique keeps one.
    let both = manager_host.clone().set(&["services", "diary", "network_mode"], s("host"));
    assert_eq!(boundary(&both)[1], b"diary: shares a network with model-loader and could resolve it (mode:host).".to_vec());
    // A list of network names compares values; a networks string is array_is_list's TypeError.
    let listed = good.clone().set(&["services", "diary", "networks"], a(vec![s("models")]));
    assert_eq!(boundary(&listed).len(), 1);
    for bad in [s("models"), n("0"), J::B(false), s("")] {
        let c = good.clone().set(&["services", "diary", "networks"], bad);
        assert_eq!(model_loader_boundary(&c.val()), Err(Thrown));
    }
    // An object whose keys are 0..n-1 is a list in PHP, so its values are the names.
    let numeric = good.clone().set(&["services", "diary", "networks"], o(vec![("0", s("models"))]));
    assert_eq!(boundary(&numeric).len(), 1);
    assert_eq!(service_networks(&o(vec![("networks", o(vec![("1", s("x"))]))]).val()).unwrap(), vec![b"1".to_vec()]);
    // A diary that is not an array, or a manager that is not one, is not checked.
    assert!(boundary(&good.clone().set(&["services", "diary"], s("x"))).is_empty());
    assert!(boundary(&good.clone().set(&["services", "model-loader"], s("x"))).is_empty());
    // The token is trimmed for the length check only; web must hold the same bytes.
    let spaced = format!("  {}  ", "b".repeat(31));
    let c = good.clone().set(&["services", "model-loader", "environment", "MODEL_LOADER_TOKEN"], s(&spaced)).set(&["services", "web", "environment", "MODEL_LOADER_TOKEN"], s(&spaced));
    assert_eq!(boundary(&c).len(), 1);
    // A numeric token is a string to PHP's (string) cast.
    let env = service_env(&o(vec![("environment", o(vec![("A", n("1.5")), ("B", J::B(true)), ("C", J::B(false)), ("D", a(vec![])), ("E", J::Null), ("F", n("10"))]))]).val());
    let got: Vec<_> = ["A", "B", "C", "D", "E", "F"].iter().map(|k| env.get(k).and_then(|v| v.as_str()).unwrap().to_vec()).collect();
    assert_eq!(got, vec![b"1.5".to_vec(), b"1".to_vec(), vec![], vec![], vec![], b"10".to_vec()]);
}

fn egress() -> J {
    let k = "/run/noevia-egress-control";
    let file = format!("{k}/current.key");
    o(vec![(
        "services",
        o(vec![
            (
                "web",
                o(vec![
                    ("networks", o(vec![("code", J::Null)])),
                    (
                        "environment",
                        o(vec![
                            ("CODE_EGRESS_PORT", s("8040")),
                            ("CODE_EGRESS_RUST_HOST", s("egress-rs-code")),
                            ("CODE_EGRESS_KEY_UID", s("0")),
                            ("CODE_EGRESS_KEY_GID", s("1006")),
                            ("CODE_EGRESS_CONTROL_KEY_FILE", s(&file)),
                        ]),
                    ),
                    ("volumes", a(vec![o(vec![("type", s("bind")), ("source", s("/keys")), ("target", s(k)), ("bind", o(vec![("create_host_path", J::B(false))]))])])),
                ]),
            ),
            (
                "egress-rs",
                o(vec![
                    (
                        "environment",
                        o(vec![
                            ("CODE_EGRESS_PORT", s("8040")),
                            ("CODE_EGRESS_BIND", s("egress-rs-code")),
                            ("CODE_EGRESS_CONTROL_KEY_UID", s("0")),
                            ("CODE_EGRESS_CONTROL_KEY_GID", s("1006")),
                            ("CODE_EGRESS_CONTROL_KEY_FILE", s(&file)),
                        ]),
                    ),
                    ("group_add", a(vec![s("1006")])),
                    ("networks", o(vec![("code", o(vec![("aliases", a(vec![s("egress-rs-code")]))]))])),
                    (
                        "volumes",
                        a(vec![o(vec![
                            ("type", s("bind")),
                            ("source", s("/keys")),
                            ("target", s(k)),
                            ("read_only", J::B(true)),
                            ("bind", o(vec![("create_host_path", J::B(false))])),
                        ])]),
                    ),
                ]),
            ),
        ]),
    )])
}

fn profile(c: &J) -> Vec<String> {
    native_egress_profile(&c.val()).into_iter().map(|m| String::from_utf8(m).unwrap()).collect()
}

const WEB_ENV: [&str; 3] = ["services", "web", "environment"];
const NATIVE_ENV: [&str; 3] = ["services", "egress-rs", "environment"];

fn path<'a>(base: &[&'a str], key: &'a str) -> Vec<&'a str> {
    let mut p = base.to_vec();
    p.push(key);
    p
}

#[test]
fn egress_as_test_check_php() {
    let e = egress();
    assert!(profile(&e).is_empty(), "Complete native egress profile rejected: {:?}", profile(&e));
    assert!(profile(&o(vec![("services", o(vec![("web", o(vec![("environment", a(vec![]))]))]))])).is_empty());
    assert!(profile(&o(vec![("services", o(vec![("web", o(vec![("environment", o(vec![("CODE_EGRESS_PORT", s("0"))]))]))]))])).is_empty());
    let bad_port = e.clone().set(&path(&WEB_ENV, "CODE_EGRESS_PORT"), s("70000")).set(&path(&NATIVE_ENV, "CODE_EGRESS_PORT"), s("70000"));
    assert_eq!(profile(&bad_port), vec!["CODE_EGRESS_PORT is not a valid port."]);
    let blank = e.clone().set(&path(&WEB_ENV, "CODE_EGRESS_IMPL"), s("")).set(&path(&WEB_ENV, "CODE_EGRESS_RUST_HOST"), s(""));
    assert!(profile(&blank).is_empty(), "Empty values Core defaults were rejected");
    let space = e.clone().set(&path(&WEB_ENV, "CODE_EGRESS_RUST_HOST"), s(" "));
    assert_eq!(profile(&space), vec!["CODE_EGRESS_RUST_HOST does not name the egress-rs CODE_EGRESS_BIND."]);
    let third = e.clone().set(
        &["services", "code-sandbox"],
        o(vec![("volumes", a(vec![o(vec![("type", s("bind")), ("source", s("/keys")), ("target", s("/elsewhere")), ("read_only", J::B(true))])]))]),
    );
    assert_eq!(profile(&third), vec!["the control key directory must not be mounted into code-sandbox."]);
    let no_service = e.clone().unset(&["services", "egress-rs"]);
    assert_eq!(
        profile(&no_service),
        vec!["CODE_EGRESS_PORT is set but the egress-rs service is missing (noevia#2226): see deploy/examples/code-egress-rust.override.yml."]
    );
    let breaks: Vec<(J, &[&str])> = vec![
        (e.clone().set(&path(&WEB_ENV, "CODE_EGRESS_IMPL"), s("node")), &["CODE_EGRESS_IMPL must be rust."]),
        (e.clone().set(&path(&NATIVE_ENV, "CODE_EGRESS_PORT"), s("8041")), &["web and egress-rs CODE_EGRESS_PORT differ."]),
        (e.clone().set(&path(&WEB_ENV, "CODE_EGRESS_RUST_HOST"), s("egress")), &["CODE_EGRESS_RUST_HOST does not name the egress-rs CODE_EGRESS_BIND."]),
        (e.clone().set(&["services", "egress-rs", "networks", "code", "aliases"], a(vec![])), &["egress-rs CODE_EGRESS_BIND is not its alias on the code network."]),
        (e.clone().set(&["services", "egress-rs", "ports"], a(vec![s("8040:8040")])), &["egress-rs must not publish ports."]),
        (e.clone().unset(&path(&WEB_ENV, "CODE_EGRESS_KEY_UID")), &["CODE_EGRESS_KEY_UID must be set on web.", "web and egress-rs key owner settings differ."]),
        (
            e.clone().set(&path(&WEB_ENV, "CODE_EGRESS_KEY_GID"), s("0")),
            &["CODE_EGRESS_KEY_GID must not be 0.", "egress-rs group_add must include CODE_EGRESS_KEY_GID, or it cannot read the key.", "web and egress-rs key owner settings differ."],
        ),
        (e.clone().set(&path(&NATIVE_ENV, "CODE_EGRESS_CONTROL_KEY_GID"), s("7")), &["web and egress-rs key owner settings differ."]),
        (e.clone().unset(&path(&WEB_ENV, "CODE_EGRESS_CONTROL_KEY_FILE")), &["CODE_EGRESS_CONTROL_KEY_FILE must be set and equal on web and egress-rs."]),
        (e.clone().set(&["services", "web", "volumes"], a(vec![])), &["web and egress-rs must bind the same control key directory."]),
        (e.clone().set(&["services", "egress-rs", "group_add"], a(vec![])), &["egress-rs group_add must include CODE_EGRESS_KEY_GID, or it cannot read the key."]),
        (e.clone().set(&["services", "web", "networks"], o(vec![("default", J::Null)])), &["web must be on the code network to reach egress-rs."]),
        (
            e.clone().set(&path(&WEB_ENV, "CODE_EGRESS_KEY_UID"), s("4294967295")),
            &["CODE_EGRESS_KEY_UID is out of range.", "web and egress-rs key owner settings differ."],
        ),
        (
            e.clone().set(&["services", "egress-rs", "volumes", "0", "bind", "create_host_path"], J::B(true)),
            &["the control key directory must be prepared in advance (create_host_path: false)."],
        ),
        (e.clone().set(&["services", "egress-rs", "volumes", "0", "source"], s("/other")), &["web and egress-rs must bind the same control key directory."]),
        (
            e.clone().set(&["services", "web", "volumes", "0", "read_only"], J::B(true)),
            &["the control key directory must be writable on web and read-only on egress-rs."],
        ),
        (
            e.clone().set(&["services", "egress-rs", "volumes", "0", "read_only"], J::B(false)),
            &["the control key directory must be writable on web and read-only on egress-rs."],
        ),
    ];
    for (i, (c, want)) in breaks.iter().enumerate() {
        assert_eq!(profile(c), want.to_vec(), "Broken native egress profile {i}");
    }
}

#[test]
fn egress_quirks() {
    let e = egress();
    // PCRE's $ matches before one final newline: "5\n" passes the id shape, " 5" does not.
    let nl = e.clone().set(&path(&WEB_ENV, "CODE_EGRESS_KEY_UID"), s("0\n")).set(&path(&NATIVE_ENV, "CODE_EGRESS_CONTROL_KEY_UID"), s("0\n"));
    assert!(profile(&nl).is_empty(), "{:?}", profile(&nl));
    let lead = e.clone().set(&path(&WEB_ENV, "CODE_EGRESS_KEY_UID"), s(" 5")).set(&path(&NATIVE_ENV, "CODE_EGRESS_CONTROL_KEY_UID"), s(" 5"));
    assert_eq!(profile(&lead), vec!["CODE_EGRESS_KEY_UID must be set on web."]);
    // The port is trimmed before its shape check, the native one is compared untrimmed.
    let padded = e.clone().set(&path(&WEB_ENV, "CODE_EGRESS_PORT"), s(" 8040 "));
    assert!(profile(&padded).is_empty());
    let padded_native = e.clone().set(&path(&NATIVE_ENV, "CODE_EGRESS_PORT"), s(" 8040"));
    assert_eq!(profile(&padded_native), vec!["web and egress-rs CODE_EGRESS_PORT differ."]);
    // A numeric port is a string to serviceEnv; 65535 passes, 65536 and 08040 do not.
    assert!(profile(&e.clone().set(&path(&WEB_ENV, "CODE_EGRESS_PORT"), n("8040"))).is_empty());
    for bad in ["65536", "08040", "8040x", "-1", "123456"] {
        assert_eq!(profile(&e.clone().set(&path(&WEB_ENV, "CODE_EGRESS_PORT"), s(bad))), vec!["CODE_EGRESS_PORT is not a valid port."], "{bad}");
    }
    // A scalar group_add is cast to a one-element array; numbers compare as their strings.
    assert!(profile(&e.clone().set(&["services", "egress-rs", "group_add"], s("1006"))).is_empty());
    assert!(profile(&e.clone().set(&["services", "egress-rs", "group_add"], a(vec![n("1006")]))).is_empty());
    // web networks as a list has no 'code' key; a null 'code' entry is present (array_key_exists).
    assert_eq!(profile(&e.clone().set(&["services", "web", "networks"], a(vec![s("code")]))), vec!["web must be on the code network to reach egress-rs."]);
    // aliases must hold the identical string.
    assert_eq!(
        profile(&e.clone().set(&["services", "egress-rs", "networks", "code"], a(vec![s("egress-rs-code")]))),
        vec!["egress-rs CODE_EGRESS_BIND is not its alias on the code network."]
    );
    // A source that differs only in type (number vs string) is not the same bind.
    let typed = e.clone().set(&["services", "web", "volumes", "0", "source"], n("1")).set(&["services", "egress-rs", "volumes", "0", "source"], s("1"));
    assert_eq!(profile(&typed), vec!["web and egress-rs must bind the same control key directory."]);
    // A third service is matched by the web source or by the key directory target, once per volume.
    let by_target = e.clone().set(
        &["services", "other"],
        o(vec![("volumes", a(vec![o(vec![("source", s("/a")), ("target", s("/run/noevia-egress-control"))]), o(vec![("source", s("/keys"))])]))]),
    );
    assert_eq!(profile(&by_target), vec!["the control key directory must not be mounted into other.", "the control key directory must not be mounted into other."]);
    // Out of range by the numeric prefix, even when the shape check also fails.
    let big = e.clone().set(&path(&WEB_ENV, "CODE_EGRESS_KEY_UID"), s("1e10")).set(&path(&NATIVE_ENV, "CODE_EGRESS_CONTROL_KEY_UID"), s("1e10"));
    assert_eq!(profile(&big), vec!["CODE_EGRESS_KEY_UID must be set on web.", "CODE_EGRESS_KEY_UID is out of range."]);
    // A web that is not an array, or a port that is unset, checks nothing.
    assert!(profile(&o(vec![("services", o(vec![("web", s("x"))]))])).is_empty());
}
