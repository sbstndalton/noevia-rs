//! The verbatim script (tests/oracle/flags.sh, bash + jq) against the binary, behind the same PATH stub for
//! docker and `LC_ALL=C` for `sort`: status, stdout, and stderr wherever the script writes it itself (jq's own
//! error texts differ). Skipped without bash or jq unless FLAGS_ORACLE_REQUIRED=1.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{json, Value};

const BIN: &str = env!("CARGO_BIN_EXE_container-flags");

fn oracle() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/oracle/flags.sh")
}

fn have(tool: &str) -> bool {
    Command::new(tool)
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// The local jq's exit status for unparsable input: 2 from jq 1.7 on (what the binary answers), 4 in jq 1.6.
fn jq_parse_status() -> Option<i32> {
    use std::io::Write;
    use std::process::Stdio;
    static STATUS: std::sync::OnceLock<Option<i32>> = std::sync::OnceLock::new();
    *STATUS.get_or_init(|| {
        let mut jq = Command::new("jq")
            .arg(".")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        jq.stdin.take()?.write_all(b"{").ok()?;
        jq.wait().ok()?.code()
    })
}

fn required() -> bool {
    std::env::var("FLAGS_ORACLE_REQUIRED").as_deref() == Ok("1")
}

struct Rig {
    dir: tempfile::TempDir,
    path: String,
}

impl Rig {
    fn new() -> Option<Rig> {
        if !(have("bash") && have("jq")) {
            assert!(
                !required(),
                "FLAGS_ORACLE_REQUIRED=1 but bash or jq is missing"
            );
            eprintln!("skipped: bash or jq missing");
            return None;
        }
        let dir = tempfile::tempdir().ok()?;
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).ok()?;
        let stub = bin.join("docker");
        std::fs::write(
            &stub,
            "#!/usr/bin/env bash\n[ \"$1\" = inspect ] || exit 1\n[ \"$2\" = missing ] && exit 1\ncat \"$FLAGS_STUB_JSON\"\n",
        )
        .ok()?;
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).ok()?;
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        Some(Rig { dir, path })
    }

    fn run(&self, mut cmd: Command, body: &[u8], args: &[String]) -> Output {
        let json = self.dir.path().join("inspect.json");
        std::fs::write(&json, body).unwrap_or_default();
        cmd.args(args)
            .env("PATH", &self.path)
            .env("LC_ALL", "C")
            .env("FLAGS_STUB_JSON", &json)
            .output()
            .unwrap_or_else(|e| panic!("spawn: {e}"))
    }

    fn compare(&self, body: &[u8], args: &[&str]) {
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        let mut script = Command::new("bash");
        script.arg(oracle());
        let want = self.run(script, body, &args);
        let got = self.run(Command::new(BIN), body, &args);
        let ctx = format!("args {args:?} body {}", String::from_utf8_lossy(body));
        // An older jq's parse-error status is the one named difference in statuses (lib.rs).
        let want_status = match want.status.code() {
            code if code == jq_parse_status() && code != Some(5) => Some(2),
            code => code,
        };
        assert_eq!(got.status.code(), want_status, "status: {ctx}");
        assert_eq!(
            String::from_utf8_lossy(&got.stdout),
            String::from_utf8_lossy(&want.stdout),
            "stdout: {ctx}"
        );
        let own = want.stderr.is_empty()
            || want.stderr.starts_with(b"flags.sh: ")
            || want.stderr.starts_with(b"usage:");
        if own {
            assert_eq!(
                String::from_utf8_lossy(&got.stderr),
                String::from_utf8_lossy(&want.stderr),
                "stderr: {ctx}"
            );
        }
    }
}

fn body(env: &[&str]) -> Vec<u8> {
    json!([{ "Config": { "Env": env } }])
        .to_string()
        .into_bytes()
}

const FIXED: &[&str] = &[
    "PATH=/usr/bin",
    "MODEL_LOADER_TOKEN=SECRET-tok",
    "X_IMPL_EXTRA=SECRET",
    "lowercase_IMPL=SECRET",
    "STREAM_GUARD_IMPL=wasm",
    "S3_SIGN_IMPL=js",
    "NOEVIA_FEATURE_DEEP_RESEARCH=false",
    "NOEVIA_FEATURE_=SECRET",
    "DECISION_LOAD_ADVISOR=on",
    "LAYA_LOAD_ADVISOR=on",
    "MODEL_AUTOCONFIG=rust",
    "GGUF_PARSER=rust",
    "COWORK_CODE_NET_ADDR=10.0.0.5:9000",
    "COWORK_VERSION=abc123",
    "DIARY_VERSION=def456",
    "MODEL_MANAGER_VERSION=789",
    "NOEQUALS",
];

#[test]
fn the_shell_suite_cases_and_option_rules() {
    let Some(rig) = Rig::new() else { return };
    let b = body(FIXED);
    for args in [
        &["cowork-web-1"][..],
        &["--keys", "cowork-web-1"],
        &["cowork-web-1", "GGUF_PARSER"],
        &["cowork-web-1", "DECISION_LOAD_ADVISOR"],
        &["cowork-web-1", "LAYA_LOAD_ADVISOR", "DECISION_LOAD_ADVISOR"],
        &["cowork-web-1", "MODEL_LOADER_TOKEN"],
        &["cowork-web-1", "GGUF_PARSER", "DIARY_API_KEY"],
        &["missing"],
        &[],
        &["--keys"],
        &["--keys", "$(id)"],
        &["-x"],
        &["--keys", "--keys", "x"],
        &[""],
        &["c", ""],
        &["c", "COWORK_VERSION\n"],
        &["c", "A_IMPL", "A_IMPL", "COWORK_VERSION"],
        &[
            "--keys",
            "c",
            "STREAM_GUARD_IMPL",
            "NOEVIA_FEATURE_DEEP_RESEARCH",
        ],
        &["c", "NOEVIA_FEATURE_"],
        &["c", "_IMPL"],
        &["c", "__IMPL"],
        &["bad name"],
        &["x\n"],
        &["é"],
    ] {
        rig.compare(&b, args);
    }
}

#[test]
fn jq_shapes_and_the_dollar_anchor() {
    let Some(rig) = Rig::new() else { return };
    let bodies: Vec<Vec<u8>> = vec![
        b"".to_vec(),
        b"[]".to_vec(),
        b"null".to_vec(),
        b"{}".to_vec(),
        b"true".to_vec(),
        b"[1]".to_vec(),
        b"not json".to_vec(),
        br#"[{"Config":null}]"#.to_vec(),
        br#"[{"Config":{"Env":false}}]"#.to_vec(),
        br#"[{"Config":{"Env":{}}}]"#.to_vec(),
        br#"[{"Config":{"Env":{"a":"GGUF_PARSER=a","b":"X=1"}}}]"#.to_vec(),
        br#"[{"Config":{"Env":["GGUF_PARSER=a","B_IMPL=1",null,"A_IMPL=2"]}}]"#.to_vec(),
        br#"[{"Config":{"Env":[5]}}]"#.to_vec(),
        br#"[{"Config":{"Env":"A_IMPL=1"}}]"#.to_vec(),
        br#"[{"Config":{"Env":["GGUF_PARSER=a"]}},{"Config":{"Env":["GGUF_PARSER=b"]}}]"#.to_vec(),
        br#"[{"Config":{"Env":["GGUF_PARSER=a"]}}] [{"Config":{"Env":["A_IMPL=1"]}}]"#.to_vec(),
        br#"[{"Config":{"Env":["A_IMPL=1"]}}] {"#.to_vec(),
        body(&["COWORK_VERSION\n=v1", "GGUF_PARSER=rust"]),
        body(&[
            "COWORK_VERSION\n\n=v1",
            "X\nCOWORK_VERSION=1",
            "COWORK_VERSION\nX=1",
        ]),
        body(&[
            "GGUF_PARSER=a=b=c",
            "COWORK_VERSION=",
            "DIARY_VERSION=é😀",
            "MODEL_AUTOCONFIG=l1\nl2",
            "COWORK_VERSION",
        ]),
        body(&[
            "B_IMPL=2",
            "A_IMPL=1",
            "B_IMPL=2",
            "AA_IMPL=3",
            "A_IMPL_X=no",
            "A_IMPL",
        ]),
    ];
    for b in &bodies {
        rig.compare(b, &["c"]);
        rig.compare(b, &["--keys", "c"]);
        rig.compare(b, &["c", "GGUF_PARSER", "A_IMPL"]);
    }
}

/// Deterministic generator (LCG): random environments from a vocabulary of allowed, look-alike and odd entries.
#[test]
fn generated_environments() {
    let Some(rig) = Rig::new() else { return };
    let vocab = [
        "A_IMPL",
        "B_IMPL",
        "AB_IMPL",
        "S3_SIGN_IMPL",
        "X_IMPL_EXTRA",
        "x_IMPL",
        "_IMPL",
        "NOEVIA_FEATURE_A",
        "NOEVIA_FEATURE_",
        "NOEVIA_FEATURE_a",
        "DECISION_LOAD_ADVISOR",
        "LAYA_LOAD_ADVISOR",
        "MODEL_AUTOCONFIG",
        "GGUF_PARSER",
        "COWORK_CODE_NET_ADDR",
        "COWORK_VERSION",
        "DIARY_VERSION",
        "MODEL_MANAGER_VERSION",
        "COWORK_VERSION\n",
        "A_IMPL\n",
        "X\nA_IMPL",
        "PATH",
        "DIARY_API_KEY",
        "é_IMPL",
        "",
    ];
    let vals = [
        "", "1", "on", "a=b", "x y", "l1\nl2", "é", "SECRET", "=", "\n",
    ];
    let mut state: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = move |n: usize| -> usize {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from((state >> 33) % n as u64).unwrap_or(0)
    };
    for _ in 0..200 {
        let count = next(9);
        let mut env: Vec<String> = Vec::new();
        for _ in 0..count {
            let k = vocab.get(next(vocab.len())).copied().unwrap_or("");
            if next(6) == 0 {
                env.push(k.to_owned());
            } else {
                env.push(format!(
                    "{k}={}",
                    vals.get(next(vals.len())).copied().unwrap_or("")
                ));
            }
        }
        let b: Value = json!([{ "Config": { "Env": env } }]);
        let b = b.to_string().into_bytes();
        let mut args = vec![];
        if next(3) == 0 {
            args.push("--keys".to_owned());
        }
        args.push("c".to_owned());
        for _ in 0..next(3) {
            let allowed = [
                "A_IMPL",
                "GGUF_PARSER",
                "COWORK_VERSION",
                "NOEVIA_FEATURE_A",
                "DIARY_VERSION",
                "X_IMPL_EXTRA",
            ];
            args.push(
                allowed
                    .get(next(allowed.len()))
                    .copied()
                    .unwrap_or("A_IMPL")
                    .to_owned(),
            );
        }
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        rig.compare(&b, &refs);
    }
}
