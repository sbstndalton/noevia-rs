//! The script's rules over a fake host: no docker, no bash, a fake clock. These pin what the differential checks by
//! comparison (argument lists, clean-up order, the wait loop's deadline, exit statuses) as plain expectations.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::collections::VecDeque;

use candidate_boot::{
    bash_digits, container_name, error_lines, is_sha, plan, program, substitution, Env, Host, Out,
    Wiring, PROBE,
};

#[derive(Default)]
struct Fake {
    calls: Vec<(String, Wiring)>,
    inspect: VecDeque<Out>,
    exec: VecDeque<Out>,
    logs: VecDeque<Out>,
    run_status: VecDeque<i32>,
    net_status: i32,
    clock: i64,
    sleeps: Vec<u64>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    tokens: u32,
    install_fails: bool,
    mktemp_fails: bool,
    no_random: bool,
    removed: Vec<Vec<u8>>,
}

fn next(q: &mut VecDeque<Out>) -> Out {
    if q.len() > 1 {
        q.pop_front().unwrap()
    } else {
        q.front().cloned().unwrap_or_default()
    }
}

fn ok(text: &str) -> Out {
    Out {
        status: 0,
        stdout: text.as_bytes().to_vec(),
    }
}

impl Host for Fake {
    fn docker(&mut self, args: &[Vec<u8>], wiring: Wiring) -> Out {
        let line = args
            .iter()
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect::<Vec<_>>()
            .join(" ");
        self.calls.push((line, wiring));
        match args[0].as_slice() {
            b"inspect" => next(&mut self.inspect),
            b"exec" => next(&mut self.exec),
            b"logs" => next(&mut self.logs),
            b"run" => Out {
                status: self.run_status.pop_front().unwrap_or(0),
                stdout: Vec::new(),
            },
            b"network" if args[1] == b"create" => Out {
                status: self.net_status,
                stdout: Vec::new(),
            },
            _ => Out::default(),
        }
    }
    fn now(&mut self) -> i64 {
        self.clock
    }
    fn sleep(&mut self, secs: u64) {
        self.sleeps.push(secs);
        self.clock += secs as i64;
    }
    fn token(&mut self) -> Option<Vec<u8>> {
        if self.no_random {
            return None;
        }
        self.tokens += 1;
        Some(format!("{:048x}", self.tokens).into_bytes())
    }
    fn mktemp_dir(&mut self) -> Result<Vec<u8>, Vec<u8>> {
        if self.mktemp_fails {
            Err(b"mktemp failed\n".to_vec())
        } else {
            Ok(b"/tmp/tmp.AAAAAAAAAA".to_vec())
        }
    }
    fn install_key_dir(&mut self, dir: &[u8]) -> Result<(), Vec<u8>> {
        assert_eq!(dir, b"/tmp/tmp.AAAAAAAAAA/key");
        if self.install_fails {
            Err(b"install failed\n".to_vec())
        } else {
            Ok(())
        }
    }
    fn remove_tree(&mut self, dir: &[u8]) {
        self.removed.push(dir.to_vec());
    }
    fn pid(&self) -> u32 {
        4242
    }
    fn out(&mut self, bytes: &[u8]) {
        self.stdout.extend_from_slice(bytes);
    }
    fn err(&mut self, bytes: &[u8]) {
        self.stderr.extend_from_slice(bytes);
    }
}

const SHA: &str = "0123abc";
const READY: &str = r#"{"ready":true,"version":"0123abc"}"#;

fn args(a: &[&str]) -> Vec<Vec<u8>> {
    a.iter().map(|s| s.as_bytes().to_vec()).collect()
}

fn off(wait: &str) -> Env {
    Env::from_pairs(&[
        ("CANDIDATE_EGRESS", "off"),
        ("CANDIDATE_WAIT_SECONDS", wait),
    ])
}

fn egress(wait: &str) -> Env {
    Env::from_pairs(&[
        ("CANDIDATE_EGRESS_IMAGE", "noevia-egress:qa"),
        ("CANDIDATE_WAIT_SECONDS", wait),
    ])
}

fn fake() -> Fake {
    let mut f = Fake {
        clock: 1_000,
        ..Fake::default()
    };
    f.inspect.push_back(ok("true\n"));
    f
}

fn lines(f: &Fake) -> Vec<String> {
    f.calls.iter().map(|(l, _)| l.clone()).collect()
}

const NAME: &str = "cowork-candidate-0123abc-4242";

#[test]
fn usage_errors_run_nothing() {
    for (a, env, want) in [
        (args(&[]), Env::default(), "usage: candidate-boot.sh <release-sha> [image]\n"),
        (args(&["ABCDEF0"]), Env::default(), "usage: candidate-boot.sh <release-sha> [image]\n"),
        (
            args(&[SHA]),
            Env::from_pairs(&[("CANDIDATE_FRONT", "node")]),
            "candidate-boot: the node front is gone (sbstndalton/noevia#1071); the web supervisor refuses it\n",
        ),
        (args(&[SHA]), Env::from_pairs(&[("CANDIDATE_FRONT", "go")]), "candidate-boot: CANDIDATE_FRONT must be rust\n"),
        (
            args(&[SHA]),
            Env::from_pairs(&[("CANDIDATE_WAIT_SECONDS", "2s")]),
            "candidate-boot: CANDIDATE_WAIT_SECONDS must be a whole number of seconds\n",
        ),
        (
            args(&[SHA]),
            Env::default(),
            "candidate-boot: set CANDIDATE_EGRESS_IMAGE to qualify the egress path, or CANDIDATE_EGRESS=off to skip it (#2226)\n",
        ),
    ] {
        let mut f = fake();
        assert_eq!(program(&a, &env, &mut f), 2);
        assert_eq!(String::from_utf8(f.stderr.clone()).unwrap(), want);
        assert!(f.calls.is_empty(), "no docker call before the trap: {:?}", f.calls);
    }
}

#[test]
fn plan_defaults() {
    let p = plan(&args(&[SHA]), &off("")).unwrap();
    assert_eq!(p.image, b"cowork-web:0123abc");
    assert_eq!(p.front, b"rust");
    assert_eq!(p.wait, b"120");
    assert!(p.egress_image.is_empty());
    let p = plan(
        &args(&[SHA, "img:1"]),
        &Env::from_pairs(&[("CANDIDATE_FRONT", ""), ("CANDIDATE_EGRESS_IMAGE", "e")]),
    )
    .unwrap();
    assert_eq!(p.image, b"img:1");
    assert_eq!(p.egress_image, b"e");
}

#[test]
fn ready_without_egress() {
    let mut f = fake();
    f.exec.push_back(ok(&format!("{READY}\n")));
    f.logs.push_back(ok("boot\nError: x\nfatal y\n"));
    assert_eq!(program(&args(&[SHA]), &off("0"), &mut f), 0);
    assert_eq!(
        String::from_utf8(f.stdout.clone()).unwrap(),
        format!("ok: cowork-web:0123abc ready at 0123abc ({READY}), error lines: 2 (front rust, egress NOT qualified)\n")
    );
    let calls = lines(&f);
    assert!(calls[0].starts_with(&format!(
        "run -d --name {NAME} --network none --read-only --cap-drop ALL"
    )));
    assert!(calls[0].contains(&format!(
        "-e DIARY_AUTH_TOKEN={:048x} -e UI_AUTH_TOKEN={:048x}",
        1, 2
    )));
    assert!(calls[0].ends_with(" -e LEGACY_AUTH_COMPAT=false -e DIARY_AUTH_TOKEN=000000000000000000000000000000000000000000000001 -e UI_AUTH_TOKEN=000000000000000000000000000000000000000000000002 cowork-web:0123abc"));
    assert_eq!(
        calls[1],
        format!("inspect -f {{{{.State.Running}}}} {NAME}")
    );
    assert_eq!(calls[2], format!("exec {NAME} node -e {PROBE}"));
    assert_eq!(calls[3], format!("logs {NAME}"));
    assert_eq!(calls[4], format!("rm -f {NAME}"));
    assert_eq!(calls.len(), 5);
    assert_eq!(f.calls[0].1, Wiring::Step);
    assert_eq!(f.calls[1].1, Wiring::Capture);
    assert_eq!(f.calls[3].1, Wiring::Merged);
    assert_eq!(f.calls[4].1, Wiring::Quiet);
    assert!(f.removed.is_empty());
}

#[test]
fn deadline_and_polls() {
    // never ready, 5 s: probes at 0, 2, 4, 6 (the check at 6 >= 5 ends it)
    let mut f = fake();
    f.exec.push_back(ok("starting"));
    assert_eq!(program(&args(&[SHA]), &off("5"), &mut f), 1);
    assert_eq!(f.sleeps, vec![2, 2, 2]);
    assert_eq!(
        lines(&f).iter().filter(|l| l.starts_with("exec ")).count(),
        4
    );
    assert_eq!(
        String::from_utf8(f.stderr).unwrap(),
        "error: cowork-web:0123abc not ready at 0123abc within 5s (front rust, last answer: starting, error lines: 0)\n"
    );
    // octal: 010 is 8 seconds
    let mut f = fake();
    f.exec.push_back(ok(""));
    assert_eq!(program(&args(&[SHA]), &off("010"), &mut f), 1);
    assert_eq!(f.sleeps.len(), 4);
    assert!(String::from_utf8(f.stderr)
        .unwrap()
        .contains("within 010s (front rust, last answer: none,"));
}

#[test]
fn invalid_octal_wait_leaves_the_deadline_unset() {
    // not ready: the first deadline check is set -u's exit 1, through the trap, without the error count
    let mut f = fake();
    f.exec.push_back(ok("starting"));
    assert_eq!(program(&args(&[SHA]), &off("08"), &mut f), 1);
    let calls = lines(&f);
    assert_eq!(calls.len(), 4, "{calls:?}");
    assert!(calls[0].starts_with("run -d"));
    assert!(calls[1].starts_with("inspect "));
    assert!(calls[2].starts_with("exec "));
    assert_eq!(calls[3], format!("rm -f {NAME}"));
    let err = String::from_utf8(f.stderr).unwrap();
    assert!(err.contains("value too great for base (error token is \"08\")"));
    assert!(err.ends_with("deadline: unbound variable\n"));
    assert!(f.sleeps.is_empty());
    // ready at the first probe: the deadline is never read, the run is ok
    let mut f = fake();
    f.exec.push_back(ok(READY));
    assert_eq!(program(&args(&[SHA]), &off("08"), &mut f), 0);
    assert!(String::from_utf8(f.stdout).unwrap().starts_with("ok: "));
    // with egress: Ready at the first look is ok, else the egress loop's check exits 1
    let mut f = fake();
    f.exec.push_back(ok(READY));
    f.logs.push_back(ok("{\"event\":\"egress.control_ready\"}"));
    assert_eq!(program(&args(&[SHA]), &egress("08"), &mut f), 0);
    let mut f = fake();
    f.exec.push_back(ok(READY));
    f.logs.push_back(ok("waiting"));
    assert_eq!(program(&args(&[SHA]), &egress("08"), &mut f), 1);
    assert!(f.stdout.is_empty());
    // the container is gone before any check: the not-ready line, exit 1
    let mut f = fake();
    f.inspect = VecDeque::from([ok("false")]);
    assert_eq!(program(&args(&[SHA]), &off("08"), &mut f), 1);
    assert!(String::from_utf8(f.stderr)
        .unwrap()
        .contains("not ready at 0123abc within 08s"));
}

#[test]
fn container_stops() {
    let mut f = fake();
    f.inspect = VecDeque::from([
        ok("true\n"),
        Out {
            status: 1,
            stdout: Vec::new(),
        },
    ]);
    f.exec.push_back(ok("x"));
    assert_eq!(program(&args(&[SHA]), &off("30"), &mut f), 1);
    assert_eq!(
        lines(&f).iter().filter(|l| l.starts_with("exec ")).count(),
        1
    );
    assert!(String::from_utf8(f.stderr)
        .unwrap()
        .contains("last answer: x,"));
}

#[test]
fn egress_pair_calls_and_cleanup_order() {
    let mut f = fake();
    f.exec.push_back(ok(READY));
    f.logs = VecDeque::from([
        ok("nothing yet\n"),
        ok("{\"event\":\"egress.control_ready\"}\n"),
    ]);
    assert_eq!(program(&args(&[SHA]), &egress("10"), &mut f), 0);
    let calls = lines(&f);
    let net = format!("{NAME}-net");
    let eg = format!("{NAME}-egress");
    assert_eq!(calls[0], format!("network create --internal {net}"));
    assert_eq!(
        calls[1],
        format!(
            "run -d --name {eg} --network {net} --network-alias egress-rs-code --read-only --cap-drop ALL \
             --security-opt no-new-privileges --group-add 1006 -v /tmp/tmp.AAAAAAAAAA/key:/run/noevia-egress-control:ro \
             -e CODE_EGRESS_BIND=egress-rs-code -e CODE_EGRESS_PORT=8040 \
             -e CODE_EGRESS_CONTROL_KEY_FILE=/run/noevia-egress-control/current.key -e CODE_EGRESS_CONTROL_KEY_UID=0 \
             -e CODE_EGRESS_CONTROL_KEY_GID=1006 noevia-egress:qa --native-control-v1"
        )
    );
    assert!(calls[2].starts_with(&format!("run -d --name {NAME} --network {net} --read-only")));
    assert!(calls[2].ends_with(
        " --cap-add CHOWN -v /tmp/tmp.AAAAAAAAAA/key:/run/noevia-egress-control -e CODE_EGRESS_PORT=8040 \
         -e CODE_EGRESS_IMPL=rust -e CODE_EGRESS_RUST_HOST=egress-rs-code \
         -e CODE_EGRESS_CONTROL_KEY_FILE=/run/noevia-egress-control/current.key -e CODE_EGRESS_KEY_UID=0 \
         -e CODE_EGRESS_KEY_GID=1006 cowork-web:0123abc"
    ));
    // ready on the first probe, egress Ready on the second look (one sleep), then the error count
    assert_eq!(f.sleeps, vec![2]);
    let n = calls.len();
    assert_eq!(
        &calls[n - 3..],
        &[
            format!("rm -f {NAME}"),
            format!("rm -f {eg}"),
            format!("network rm {net}")
        ]
    );
    assert_eq!(f.removed, vec![b"/tmp/tmp.AAAAAAAAAA".to_vec()]);
    assert_eq!(
        String::from_utf8(f.stdout).unwrap(),
        format!("ok: cowork-web:0123abc ready at 0123abc ({READY}), error lines: 0 (front rust, egress qualified beside noevia-egress:qa)\n")
    );
}

#[test]
fn egress_never_ready() {
    let mut f = fake();
    f.exec.push_back(ok(READY));
    f.logs.push_back(ok("error: no key\n"));
    assert_eq!(program(&args(&[SHA]), &egress("0"), &mut f), 1);
    assert_eq!(
        String::from_utf8(f.stderr).unwrap(),
        "error: cowork-web:0123abc has no authenticated egress Ready beside noevia-egress:qa within 0s (front rust, error lines: 1)\n"
    );
}

#[test]
fn failing_steps_hand_back_their_status() {
    // network create
    let mut f = fake();
    f.net_status = 1;
    assert_eq!(program(&args(&[SHA]), &egress("0"), &mut f), 1);
    assert_eq!(lines(&f).len(), 4);
    assert_eq!(f.removed.len(), 1);
    // egress run: 125
    let mut f = fake();
    f.run_status = VecDeque::from([125]);
    assert_eq!(program(&args(&[SHA]), &egress("0"), &mut f), 125);
    // web run: 300 is $? 44
    let mut f = fake();
    f.run_status = VecDeque::from([300]);
    assert_eq!(program(&args(&[SHA]), &off("0"), &mut f), 44);
    // install: 1, nothing run, key dir removed
    let mut f = fake();
    f.install_fails = true;
    assert_eq!(program(&args(&[SHA]), &egress("0"), &mut f), 1);
    assert_eq!(
        lines(&f),
        vec![
            format!("rm -f {NAME}"),
            format!("rm -f {NAME}-egress"),
            format!("network rm {NAME}-net")
        ]
    );
    assert_eq!(f.removed.len(), 1);
    assert_eq!(f.stderr, b"install failed\n");
    // mktemp: 1, no key dir to remove
    let mut f = fake();
    f.mktemp_fails = true;
    assert_eq!(program(&args(&[SHA]), &egress("0"), &mut f), 1);
    assert!(f.removed.is_empty());
    assert_eq!(lines(&f).len(), 3);
}

#[test]
fn without_a_random_source_nothing_is_started() {
    // The script's tokens are made before its trap: exit 1, no docker call, no clean-up (noevia#2931 item 4).
    for env in [off("0"), egress("0")] {
        let mut f = fake();
        f.no_random = true;
        assert_eq!(program(&args(&[SHA]), &env, &mut f), 1);
        assert!(lines(&f).is_empty(), "{:?}", lines(&f));
        assert!(f.removed.is_empty());
        assert!(f.stdout.is_empty());
        assert_eq!(f.stderr, b"candidate-boot: /dev/urandom is not readable\n");
    }
}

#[test]
fn helpers() {
    assert!(is_sha(b"0123abc"));
    assert!(is_sha("f".repeat(40).as_bytes()));
    assert!(!is_sha("f".repeat(41).as_bytes()));
    assert!(!is_sha(b"0123ab"));
    assert!(!is_sha(b"0123abC"));
    assert!(!is_sha(b"0123abc\n"));
    assert_eq!(bash_digits(b"0"), Ok(0));
    assert_eq!(bash_digits(b"120"), Ok(120));
    assert_eq!(bash_digits(b"010"), Ok(8));
    assert_eq!(bash_digits(b"0007"), Ok(7));
    assert!(bash_digits(b"08").is_err());
    assert!(bash_digits(b"019").is_err());
    assert_eq!(bash_digits(b"9223372036854775808"), Ok(i64::MIN));
    assert_eq!(substitution(b"a\0b\n\n".to_vec()), b"ab");
    assert_eq!(substitution(b"\n\na\n".to_vec()), b"\n\na");
    assert_eq!(error_lines(b""), 0);
    assert_eq!(error_lines(b"\n"), 0);
    assert_eq!(error_lines(b"ERROR"), 1);
    assert_eq!(error_lines(b"ok\nerofs\nFaTaL\nterror\nfat al\n\n"), 3);
    assert_eq!(container_name(b"abc1234", 7), b"cowork-candidate-abc1234-7");
}
