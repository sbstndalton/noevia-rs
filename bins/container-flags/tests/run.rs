//! Every case of noevia's deploy/tools/test-flags.sh, plus the regex-engine and jq-shape rules, against a fake
//! docker. The bash + jq comparison is in differential.rs.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use container_flags::{allowed, allowed_in_jq, is_container_name, program, Docker, Run, USAGE};
use serde_json::json;

struct Fake(Option<Vec<u8>>, Vec<Vec<u8>>);

impl Docker for Fake {
    fn inspect(&mut self, container: &[u8]) -> Option<Vec<u8>> {
        self.1.push(container.to_vec());
        self.0.clone()
    }
}

fn env_json(env: &[&str]) -> Vec<u8> {
    json!([{ "Config": { "Env": env } }])
        .to_string()
        .into_bytes()
}

fn go(args: &[&str], docker_out: Option<Vec<u8>>) -> (Run, Vec<Vec<u8>>) {
    let args: Vec<Vec<u8>> = args.iter().map(|a| a.as_bytes().to_vec()).collect();
    let mut d = Fake(docker_out, Vec::new());
    let run = program(&args, &mut d);
    (run, d.1)
}

const ENV: &[&str] = &[
    "PATH=/usr/bin",
    "MODEL_LOADER_TOKEN=SECRET-tok-0123456789abcdef",
    "DIARY_API_KEY=SECRET-diary-key",
    "S3_SECRET_KEY=SECRET-s3",
    "MODEL_LOADER_TOKEN_IMPL_NOT=SECRET-lookalike",
    "X_IMPL_EXTRA=SECRET-suffix-lookalike",
    "lowercase_IMPL=SECRET-lower",
    "STREAM_GUARD_IMPL=wasm",
    "S3_SIGN_IMPL=js",
    "NOEVIA_FEATURE_DEEP_RESEARCH=false",
    "NOEVIA_FEATURE_=SECRET-empty-suffix-ok-or-not",
    "LAYA_LOAD_ADVISOR=on",
    "MODEL_AUTOCONFIG=rust",
    "GGUF_PARSER=rust",
    "COWORK_CODE_NET_ADDR=10.0.0.5:9000",
    "COWORK_VERSION=abc123",
    "DIARY_VERSION=def456",
    "MODEL_MANAGER_VERSION=789",
    "NOEQUALS",
];

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

#[test]
fn values_mode_prints_exactly_the_ten_allowed_entries_sorted() {
    let (run, calls) = go(&["cowork-web-1"], Some(env_json(ENV)));
    assert_eq!(run.status, 0);
    assert_eq!(calls, vec![b"cowork-web-1".to_vec()]);
    let out = text(&run.stdout);
    assert!(!out.to_lowercase().contains("secret"));
    for bad in [
        "TOKEN",
        "API_KEY",
        "S3_SECRET",
        "PATH",
        "lowercase",
        "X_IMPL_EXTRA",
    ] {
        assert!(!out.contains(bad), "{bad} leaked");
    }
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        lines,
        [
            "COWORK_CODE_NET_ADDR=10.0.0.5:9000",
            "COWORK_VERSION=abc123",
            "DIARY_VERSION=def456",
            "GGUF_PARSER=rust",
            "LAYA_LOAD_ADVISOR=on",
            "MODEL_AUTOCONFIG=rust",
            "MODEL_MANAGER_VERSION=789",
            "NOEVIA_FEATURE_DEEP_RESEARCH=false",
            "S3_SIGN_IMPL=js",
            "STREAM_GUARD_IMPL=wasm",
        ]
    );
    assert!(run.stderr.is_empty());
}

#[test]
fn keys_mode_prints_names_only() {
    let (run, _) = go(&["--keys", "cowork-web-1"], Some(env_json(ENV)));
    assert_eq!(run.status, 0);
    let out = text(&run.stdout);
    assert!(!out.contains('=') && !out.contains("wasm") && !out.contains("abc123"));
    assert!(
        out.lines().any(|l| l == "STREAM_GUARD_IMPL") && out.lines().any(|l| l == "COWORK_VERSION")
    );
    assert_eq!(out.lines().count(), 10);
}

#[test]
fn explicit_keys_print_just_those() {
    let (run, _) = go(&["cowork-web-1", "GGUF_PARSER"], Some(env_json(ENV)));
    assert_eq!(
        (run.status, text(&run.stdout).as_str()),
        (0, "GGUF_PARSER=rust\n")
    );
    let (run, _) = go(
        &[
            "--keys",
            "cowork-web-1",
            "GGUF_PARSER",
            "COWORK_VERSION",
            "GGUF_PARSER",
        ],
        Some(env_json(ENV)),
    );
    assert_eq!(text(&run.stdout), "COWORK_VERSION\nGGUF_PARSER\n");
    // An allowed key the container does not have prints nothing and still exits 0.
    let (run, _) = go(
        &["cowork-web-1", "DIARY_VERSION"],
        Some(env_json(&["PATH=/x"])),
    );
    assert_eq!((run.status, run.stdout.len()), (0, 0));
}

#[test]
fn a_secret_key_is_refused_before_docker_is_called() {
    let (run, calls) = go(&["cowork-web-1", "MODEL_LOADER_TOKEN"], Some(env_json(ENV)));
    assert_eq!(run.status, 2);
    assert!(calls.is_empty());
    assert!(run.stdout.is_empty());
    assert_eq!(
        text(&run.stderr),
        "flags.sh: refusing key not on the allow-list: MODEL_LOADER_TOKEN\n"
    );
    // One bad key among good ones refuses all.
    let (run, calls) = go(
        &["cowork-web-1", "GGUF_PARSER", "DIARY_API_KEY"],
        Some(env_json(ENV)),
    );
    assert_eq!(run.status, 2);
    assert!(calls.is_empty() && run.stdout.is_empty());
}

#[test]
fn docker_failure_is_exit_1() {
    let (run, calls) = go(&["missing"], None);
    assert_eq!(run.status, 1);
    assert_eq!(calls.len(), 1);
    assert_eq!(
        text(&run.stderr),
        "flags.sh: docker inspect failed for missing\n"
    );
    assert!(run.stdout.is_empty());
}

#[test]
fn usage_and_name_rules() {
    for args in [
        &[][..],
        &["--keys"],
        &["-x"],
        &["--keys", "-x"],
        &["--keys", "--keys"],
        &[""],
        &["--"],
    ] {
        let (run, calls) = go(args, Some(env_json(ENV)));
        assert_eq!((run.status, run.stderr.as_slice()), (2, USAGE), "{args:?}");
        assert!(calls.is_empty());
    }
    for name in ["$(id)", "a b", "a/b", ".hidden", "_x", "x\n", "é"] {
        let (run, calls) = go(&["--keys", name], Some(env_json(ENV)));
        assert_eq!(
            (run.status, text(&run.stderr).as_str()),
            (2, "flags.sh: bad container name\n"),
            "{name:?}"
        );
        assert!(calls.is_empty());
    }
    assert!(
        is_container_name(b"a") && is_container_name(b"cowork-web_1.x") && !is_container_name(b"")
    );
}

#[test]
fn allow_list_is_anchored_on_both_ends() {
    for yes in [
        "A_IMPL",
        "STREAM_GUARD_IMPL",
        "S3_SIGN_IMPL",
        "__IMPL",
        "NOEVIA_FEATURE_X",
        "NOEVIA_FEATURE_A_1",
        "DECISION_LOAD_ADVISOR",
        "LAYA_LOAD_ADVISOR",
        "MODEL_AUTOCONFIG",
        "GGUF_PARSER",
        "COWORK_CODE_NET_ADDR",
        "COWORK_VERSION",
        "DIARY_VERSION",
        "MODEL_MANAGER_VERSION",
    ] {
        assert!(allowed(yes.as_bytes()), "{yes}");
    }
    for no in [
        "",
        "_IMPL",
        "IMPL",
        "X_IMPL_EXTRA",
        "x_IMPL",
        "lowercase_IMPL",
        "A-B_IMPL",
        "NOEVIA_FEATURE_",
        "NOEVIA_FEATURE_a",
        "NOEVIA_FEATURE_A-B",
        "XNOEVIA_FEATURE_A",
        "LAYA_LOAD_ADVISOR2",
        "XLAYA_LOAD_ADVISOR",
        "DECISION_LOAD_ADVISOR2",
        "XDECISION_LOAD_ADVISOR",
        "DECISION_LOAD_ADVISOR\n",
        "COWORK_VERSION ",
        " COWORK_VERSION",
        "COWORK_VERSION\n",
        "A_IMPL\n",
        "X\nCOWORK_VERSION",
        "COWORK_VERSION\nX",
        "COWORK_VERSIONS",
        "DIARY_API_KEY",
    ] {
        assert!(!allowed(no.as_bytes()), "{no:?}");
    }
    assert!(!allowed(&[b'A', 0xc3, 0xa9, b'_', b'I', b'M', b'P', b'L']));
}

#[test]
fn jq_dollar_matches_before_one_final_newline_only() {
    assert!(
        allowed_in_jq("COWORK_VERSION\n")
            && allowed_in_jq("A_IMPL\n")
            && allowed_in_jq("COWORK_VERSION")
    );
    assert!(!allowed_in_jq("COWORK_VERSION\n\n"));
    assert!(
        !allowed_in_jq("X\nCOWORK_VERSION")
            && !allowed_in_jq("COWORK_VERSION\nX")
            && !allowed_in_jq("\n")
    );
    // As an argument the same key is refused (bash: `$` is the end of the string).
    let (run, _) = go(&["c", "COWORK_VERSION\n"], Some(env_json(ENV)));
    assert_eq!(run.status, 2);
    // In the environment it is printed, as two output lines that then sort apart.
    let (run, _) = go(
        &["c"],
        Some(env_json(&["COWORK_VERSION\n=v1", "GGUF_PARSER=rust"])),
    );
    assert_eq!(text(&run.stdout), "=v1\nCOWORK_VERSION\nGGUF_PARSER=rust\n");
}

#[test]
fn values_keep_equals_signs_newlines_and_unicode() {
    let (run, _) = go(
        &["c"],
        Some(env_json(&[
            "GGUF_PARSER=a=b=c",
            "COWORK_VERSION=",
            "DIARY_VERSION=é😀",
            "MODEL_AUTOCONFIG=l1\nl2",
        ])),
    );
    assert_eq!(
        text(&run.stdout),
        "COWORK_VERSION=\nDIARY_VERSION=é😀\nGGUF_PARSER=a=b=c\nMODEL_AUTOCONFIG=l1\nl2\n"
    );
    // No equals sign: the whole entry is the key and the value is empty.
    let (run, _) = go(&["c"], Some(env_json(&["COWORK_VERSION"])));
    assert_eq!(text(&run.stdout), "COWORK_VERSION=\n");
    let (run, _) = go(
        &["--keys", "c"],
        Some(env_json(&["COWORK_VERSION", "NOEQUALS"])),
    );
    assert_eq!(text(&run.stdout), "COWORK_VERSION\n");
}

#[test]
fn output_is_sorted_by_line_with_duplicates_kept() {
    let (run, _) = go(
        &["c"],
        Some(env_json(&[
            "B_IMPL=2",
            "A_IMPL=1",
            "B_IMPL=2",
            "AA_IMPL=3",
            "A_IMPL_X=no",
        ])),
    );
    assert_eq!(
        text(&run.stdout),
        "AA_IMPL=3\nA_IMPL=1\nB_IMPL=2\nB_IMPL=2\n"
    );
}

#[test]
fn shapes_jq_accepts_without_output() {
    for body in [
        "",
        "  \n",
        "[]",
        "null",
        "[null]",
        "[{}]",
        "[{\"Config\":null}]",
        "[{\"Config\":{}}]",
        "[{\"Config\":{\"Env\":null}}]",
        "[{\"Config\":{\"Env\":false}}]",
        "[{\"Config\":{\"Env\":[]}}]",
        "[{\"Config\":{\"Env\":{}}}]",
    ] {
        let (run, _) = go(&["c"], Some(body.as_bytes().to_vec()));
        assert_eq!((run.status, run.stdout.len()), (0, 0), "{body:?}");
    }
    // Only element 0 is read.
    let (run, _) = go(
        &["c"],
        Some(
            br#"[{"Config":{"Env":["GGUF_PARSER=a"]}},{"Config":{"Env":["GGUF_PARSER=b"]}}]"#
                .to_vec(),
        ),
    );
    assert_eq!(text(&run.stdout), "GGUF_PARSER=a\n");
    // Object Env: jq iterates the values.
    let (run, _) = go(
        &["c"],
        Some(br#"[{"Config":{"Env":{"a":"GGUF_PARSER=a","b":"X=1"}}}]"#.to_vec()),
    );
    assert_eq!(text(&run.stdout), "GGUF_PARSER=a\n");
    // Several inputs on stdin are each filtered.
    let (run, _) = go(
        &["c"],
        Some(
            br#"[{"Config":{"Env":["GGUF_PARSER=a"]}}] [{"Config":{"Env":["A_IMPL=1"]}}]"#.to_vec(),
        ),
    );
    assert_eq!(text(&run.stdout), "A_IMPL=1\nGGUF_PARSER=a\n");
}

#[test]
fn shapes_jq_rejects_exit_5_keeping_the_earlier_lines() {
    for body in [
        "{}",
        "true",
        "5",
        "\"s\"",
        "[1]",
        "[\"x\"]",
        "[[]]",
        "[{\"Config\":[]}]",
        "[{\"Config\":\"x\"}]",
        "[{\"Config\":{\"Env\":5}}]",
        "[{\"Config\":{\"Env\":true}}]",
        "[{\"Config\":{\"Env\":\"A_IMPL=1\"}}]",
        "[{\"Config\":{\"Env\":[null]}}]",
        "[{\"Config\":{\"Env\":[5]}}]",
    ] {
        let (run, _) = go(&["c"], Some(body.as_bytes().to_vec()));
        assert_eq!((run.status, run.stdout.len()), (5, 0), "{body:?}");
    }
    let (run, _) = go(
        &["c"],
        Some(br#"[{"Config":{"Env":["GGUF_PARSER=a","B_IMPL=1",null,"A_IMPL=2"]}}]"#.to_vec()),
    );
    assert_eq!(
        (run.status, text(&run.stdout).as_str()),
        (5, "B_IMPL=1\nGGUF_PARSER=a\n")
    );
}

#[test]
fn invalid_json_is_exit_2_keeping_the_earlier_inputs() {
    let (run, _) = go(&["c"], Some(b"not json".to_vec()));
    assert_eq!((run.status, run.stdout.len()), (2, 0));
    let (run, _) = go(
        &["c"],
        Some(br#"[{"Config":{"Env":["A_IMPL=1"]}}] {"#.to_vec()),
    );
    assert_eq!((run.status, text(&run.stdout).as_str()), (2, "A_IMPL=1\n"));
}

#[test]
fn docker_output_has_trailing_newlines_and_nuls_removed_first() {
    let mut body = env_json(&["A_IMPL=1"]);
    body.extend_from_slice(b"\n\n");
    let (run, _) = go(&["c"], Some(body));
    assert_eq!((run.status, text(&run.stdout).as_str()), (0, "A_IMPL=1\n"));
}
