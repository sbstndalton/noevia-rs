//! Differential tests against the kit's own shell: the verbatim `fixtures/lib.sh`,
//! `check-switch-rows.sh`, `stamp.sh` and blocks cut from `switch.sh` (noevia at
//! `fixtures/NOEVIA_REF`) run under bash beside the Rust port, on generated inputs.
//!
//! Without bash (or GNU date/awk) every test here returns early with a note on stderr; with
//! `RELEASE_KIT_ORACLE_REQUIRED=1` that is a failure instead, so CI can never pass by skipping.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic)]

use release_kit::{clock, code_lines, conf, dry, env, ovr, reads, rows, running, stamp, switch};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const SWITCH_SH: &str = include_str!("../fixtures/switch.sh");

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}

fn lib() -> String {
    fixtures().join("lib.sh").display().to_string()
}

/// bash, GNU date with a New York zone, awk, find, xargs, grep and sha256sum are all there.
fn oracle() -> bool {
    let ok = Command::new("bash")
        .arg("-c")
        .arg("command -v awk find xargs grep sha256sum sort diff >/dev/null && [ \"$(TZ=America/New_York date -u -d @1794731400 +%H%M)\" = 0830 ] && [ \"$(TZ=America/New_York date -d @1794731400 +%H%M)\" = 0330 ]")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        assert!(
            std::env::var("RELEASE_KIT_ORACLE_REQUIRED").as_deref() != Ok("1"),
            "RELEASE_KIT_ORACLE_REQUIRED=1 but bash/GNU date/awk/tzdata are missing"
        );
        eprintln!("release-kit shell oracle skipped: bash, GNU date with tzdata or a tool is missing");
    }
    ok
}

struct Run {
    out: Vec<u8>,
    code: i32,
}

fn bash(script: &str, args: &[&str], envs: &[(&str, &str)]) -> Run {
    let mut c = Command::new("bash");
    c.arg("-c").arg(script).arg("oracle");
    c.args(args);
    c.env("LIB", lib());
    c.env("LC_ALL", "C.UTF-8");
    for (k, v) in envs {
        c.env(k, v);
    }
    let o = c.stdin(Stdio::null()).output().expect("bash runs");
    Run {
        out: o.stdout,
        code: o.status.code().unwrap_or(-1),
    }
}

fn joined(lines: &[Vec<u8>]) -> Vec<u8> {
    let mut o = Vec::new();
    for l in lines {
        o.extend_from_slice(l);
        o.push(b'\n');
    }
    o
}

fn show(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// xorshift64*: deterministic cases, no dependency.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    fn pick<'a>(&mut self, v: &[&'a str]) -> &'a str {
        v[self.below(v.len())]
    }
    fn chance(&mut self, pct: u64) -> bool {
        self.next() % 100 < pct
    }
}

fn text_of(rng: &mut Rng, vocab: &[&str], max_lines: usize, key: &str) -> String {
    let n = rng.below(max_lines + 1);
    let mut t = String::new();
    for i in 0..n {
        let w = rng.pick(vocab);
        t.push_str(&if key.is_empty() { w.to_string() } else { w.replace("KEY", key) });
        if i + 1 < n || rng.chance(85) {
            t.push('\n');
        }
    }
    t
}

// ---------------------------------------------------------------- kit_code_lines

const CODE_VOCAB: &[&str] = &[
    "let a = 1;",
    "// c KEY",
    "   // indented comment",
    "x(\"KEY\")",
    "/* start",
    "end */ y(\"KEY\")",
    "/* one */",
    "  /* two */ z",
    "/**/ q",
    "/*/ r",
    "*/",
    "#[cfg(test)]",
    "#[cfg(test)] mod t {",
    "#[cfg(test)] mod t;",
    "#[cfg(test)]   mod t; // declared",
    "#[cfg(test)] pub(crate) mod u {",
    "#[cfg(test)] pub mod v ; ",
    "#[cfg(test)] fn only_test() {}",
    "#[cfg(test)]   ",
    "#[cfg(test)]mod w {",
    "  #[cfg(test)]",
    "#[allow(dead_code)]",
    "  #[rustfmt::skip]",
    "mod t {",
    "mod t; // c",
    "pub mod q;",
    "pub(super) mod s {",
    "pub(in x) mod s {",
    "modx y",
    "s('a // b') // c",
    "`t // ${x}` // d",
    "\"esc \\\" // \" tail // c",
    "'\\'' // q",
    "env.KEY",
    "process.env.KEY; // x",
    "a\tb // c",
    "",
    "  ",
    "url = \"http://x\" // c",
    "\"unterminated // x",
    "trailing \\",
    "fn f() {} /* inline",
    "const SWITCH = 'KEY';",
    "pub const SWITCH: &str = \"KEY\";",
    "caf\u{e9} \"KEY\" // \u{e9}",
];

#[test]
fn code_lines_match_awk() {
    if !oracle() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut rng = Rng(0x5eed_0001);
    let mut cases = 0;
    for n in 0..400 {
        let t = text_of(&mut rng, CODE_VOCAB, 14, "NOEVIA_RUST_X");
        let f = dir.path().join(format!("c{n}.src"));
        std::fs::write(&f, &t).unwrap();
        for js in [false, true] {
            let r = bash(
                ". \"$LIB\"; kit_code_lines \"$1\" \"$2\"",
                &[f.to_str().unwrap(), if js { "1" } else { "0" }],
                &[],
            );
            assert_eq!(r.code, 0);
            let want = joined(&code_lines::code_lines(t.as_bytes(), js));
            assert_eq!(show(&want), show(&r.out), "js={js} input:\n{t}");
            cases += 1;
        }
    }
    assert_eq!(cases, 800);
}

// ---------------------------------------------------------------- kit_rs_test_file

const DECL_VOCAB: &[&str] = &[
    "#[cfg(test)]",
    "#[cfg(test)] mod x;",
    "  #[cfg(test)] pub mod sub;",
    "#[cfg(test)]\nmod x;",
    "#[cfg(test)]\n#[path = \"p\"]\n  pub(crate) mod sub; // t",
    "#[cfg(test)]\nfn f() {}",
    "mod x;",
    "mod sub;",
    "#[cfg(test)] mod x {",
    "#[cfg(test)] mod xy;",
    "#[cfg(test)] mod x; trailing",
    "#[cfg(test)]\n\nmod x;",
    "#[cfg(test)] mod y;",
    "#[cfg(test)]\nmod z; // test",
    "#[cfg(test)] mod x;  ",
    "#[cfg(test)] mod lib;",
];

#[test]
fn rs_test_file_matches_shell() {
    if !oracle() {
        return;
    }
    let mut rng = Rng(0x5eed_0002);
    for _ in 0..60 {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().join("src");
        std::fs::create_dir_all(d.join("sub")).unwrap();
        std::fs::create_dir_all(d.join("x")).unwrap();
        for parent in ["lib.rs", "main.rs", "sub.rs", "x/mod.rs", "sub/mod.rs"] {
            if rng.chance(50) {
                std::fs::write(d.join(parent), text_of(&mut rng, DECL_VOCAB, 4, "")).unwrap();
            }
        }
        for f in ["x.rs", "sub/mod.rs", "sub/y.rs", "x/z.rs", "x/mod.rs", "lib.rs", "a-b.rs"] {
            if !d.join(f).exists() {
                std::fs::write(d.join(f), "fn a() {}\n").unwrap();
            }
        }
        for f in ["x.rs", "sub/mod.rs", "sub/y.rs", "x/z.rs", "x/mod.rs", "lib.rs", "a-b.rs"] {
            let full = format!("{}/{f}", d.display());
            let r = bash(". \"$LIB\"; kit_rs_test_file \"$1\"", &[&full], &[]);
            assert_eq!(
                r.code == 0,
                code_lines::rs_test_file(&full),
                "{f} in {:?}",
                std::fs::read_to_string(d.join("lib.rs")).ok()
            );
        }
    }
}

// ---------------------------------------------------------------- kit_conf

const CONF_VOCAB: &[&str] = &[
    "APPDATA=/mnt/docker/appdata/cowork",
    "WEB=cowork-web-1",
    "WEB=a b",
    "# comment",
    "",
    "NOPE=1",
    "GATE=",
    " WEB=1",
    "WEB_URL=http://127.0.0.1:8021",
    "PROJECT=$(x)",
    "web=1",
    "RELEASE_KEYS=a,b+c@d",
    "WEB_VERSION=0123456789abcdef0123456789abcdef01234567",
    "FLIPS_DIR=/x/flips",
    "EGRESS=e;rm",
    "TARGET_TREE=/t",
    "APPDATA=/second",
    "  # indented comment",
    "COMPOSE_DIR=/c=d",
];

#[test]
fn conf_matches_shell() {
    if !oracle() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut rng = Rng(0x5eed_0003);
    let script = ". \"$LIB\"; kit_conf \"$1\"; rc=$?; echo rc=$rc; [ $rc = 0 ] || exit 0; for k in $KIT_CONF_KEYS; do v=CONF_$k; [ -z \"${!v+x}\" ] || echo \"$k=${!v}\"; done";
    for n in 0..300 {
        let t = text_of(&mut rng, CONF_VOCAB, 6, "");
        let f = dir.path().join(format!("k{n}.conf"));
        std::fs::write(&f, &t).unwrap();
        let r = bash(script, &[f.to_str().unwrap()], &[("CONF_WEB", "inherited")]);
        let want = match conf::parse(t.as_bytes()) {
            Err(e) => format!("{e}\nrc=1\n"),
            Ok(c) => {
                let mut s = "rc=0\n".to_string();
                for k in conf::KIT_CONF_KEYS {
                    if let Some(v) = c.get(*k) {
                        s.push_str(&format!("{k}={v}\n"));
                    }
                }
                s
            }
        };
        assert_eq!(want, show(&r.out), "input:\n{t}");
    }
    let r = bash(script, &["/nonexistent/kit.conf"], &[]);
    assert_eq!(
        show(&r.out),
        format!("{}\nrc=1\n", conf::read(Path::new("/nonexistent/kit.conf")).unwrap_err())
    );
}

// ---------------------------------------------------------------- .env helpers

const ENV_VOCAB: &[&str] = &[
    "A=1", "B=2", "A=3", "# c", "", "C", "AB=1", "A==x", "_X=1", "1A=2", " A=1", "A=", "B=2", "a.b=1", "A=-", "B=-",
];

#[test]
fn env_helpers_match_shell() {
    if !oracle() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut rng = Rng(0x5eed_0004);
    for n in 0..300 {
        let a = text_of(&mut rng, ENV_VOCAB, 7, "");
        let b = text_of(&mut rng, ENV_VOCAB, 7, "");
        let fa = dir.path().join(format!("a{n}.env"));
        let fb = dir.path().join(format!("b{n}.env"));
        std::fs::write(&fa, &a).unwrap();
        std::fs::write(&fb, &b).unwrap();
        let (pa, pb) = (fa.to_str().unwrap(), fb.to_str().unwrap());
        let key = rng.pick(&["A", "B", "C", "AB", "_X", "Z"]);
        let r = bash(". \"$LIB\"; env_get \"$1\" \"$2\"", &[pa, key], &[]);
        let mut want = env::get(a.as_bytes(), key.as_bytes()).unwrap_or_else(|| b"-".to_vec());
        want.push(b'\n');
        assert_eq!(show(&want), show(&r.out), "env_get {key} on:\n{a}");
        let v = rng.pick(&["-", "on", "x:y", ""]);
        let r = bash(". \"$LIB\"; env_put \"$1\" \"$2\" \"$3\"", &[pa, key, v], &[]);
        let want = env::put(a.as_bytes(), key.as_bytes(), (v != "-").then_some(v.as_bytes())).unwrap();
        assert_eq!(show(&want), show(&r.out), "env_put {key} {v} on:\n{a}");
        let r = bash(". \"$LIB\"; env_keys_differing \"$1\" \"$2\"", &[pa, pb], &[]);
        let want = joined(&env::keys_differing(a.as_bytes(), b.as_bytes()));
        assert_eq!(show(&want), show(&r.out), "keys differing:\n{a}\n--\n{b}");
    }
}

// ---------------------------------------------------------------- kit_running

const PS_VOCAB: &[&str] = &[
    "COMMAND",
    "/bin/bash ./rollback-web.sh x",
    "bash -o pipefail -e /kit/cutover.sh",
    "vim cutover.sh",
    "bash -c cutover.sh",
    "sh",
    "/usr/bin/zsh cutover.sh",
    "bash -o",
    "/bin/dash /x/backup-diary.sh",
    "-bash",
    "bash --rcfile cutover.sh rollback-diary.sh",
    "bash +O extglob switch.sh",
    "sh -x cutover-diary.sh",
    "bash /kit/cutover.sh.bak",
    "xbash cutover.sh",
    "   bash   cutover.sh",
];

#[test]
fn running_matches_shell() {
    if !oracle() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut rng = Rng(0x5eed_0005);
    let names = ["cutover.sh", "cutover-diary.sh", "rollback-web.sh", "rollback-diary.sh", "backup-diary.sh"];
    for n in 0..150 {
        let t = text_of(&mut rng, PS_VOCAB, 8, "");
        let f = dir.path().join(format!("ps{n}"));
        std::fs::write(&f, &t).unwrap();
        let r = bash(
            ". \"$LIB\"; ps() { cat \"$PSF\"; }; kit_running cutover.sh cutover-diary.sh rollback-web.sh rollback-diary.sh backup-diary.sh",
            &[],
            &[("PSF", f.to_str().unwrap())],
        );
        assert_eq!(format!("{}\n", running::count(&t, &names)), show(&r.out), "ps:\n{t}");
    }
}

// ---------------------------------------------------------------- clock

fn epochs(rng: &mut Rng) -> Vec<i64> {
    let mut v = Vec::new();
    for year in [2007, 2015, 2026, 2027, 2038, 2050, 2099] {
        for (m, d) in [(3, 8), (3, 14), (11, 1), (11, 7)] {
            let day = clock::days_from_civil(year, m, d) * 86_400;
            for h in [5 * 3600, 6 * 3600, 7 * 3600, 8 * 3600 + 15 * 60, 9 * 3600 + 10 * 60] {
                v.push(day + h - 1);
                v.push(day + h);
            }
        }
    }
    let start = clock::days_from_civil(2007, 1, 1) * 86_400;
    for _ in 0..300 {
        v.push(start + (rng.next() % (93 * 365 * 86_400)) as i64);
    }
    v
}

#[test]
fn clock_matches_gnu_date() {
    if !oracle() {
        return;
    }
    let mut rng = Rng(0x5eed_0006);
    let all = epochs(&mut rng);
    // one bash for every epoch: a line per epoch
    let list: Vec<String> = all.iter().map(i64::to_string).collect();
    let script = ". \"$LIB\"; for e in \"$@\"; do date() { command date -d \"@$e\" \"$@\"; }; ny=$(TZ=America/New_York date +%H%M); f=$(kit_clock forward); fr=$?; r=$(KIT_PREFIX=switch kit_clock rollback); rr=$?; echo \"$e $ny $(kit_now) $(kit_stamp) [$f]$fr [$r]$rr\"; done";
    let args: Vec<&str> = list.iter().map(String::as_str).collect();
    let r = bash(script, &args, &[]);
    let got = show(&r.out);
    let mut lines = got.lines();
    for e in &all {
        let fwd = clock::kit_clock(*e, clock::Step::Forward, "kit");
        let rb = clock::kit_clock(*e, clock::Step::Rollback, "switch");
        let fmt = |x: &Result<(), String>| match x {
            Ok(()) => "[]0".to_string(),
            Err(s) => format!("[{s}]1"),
        };
        let want = format!(
            "{e} {:04} {} {} {} {}",
            clock::new_york_hhmm(*e),
            clock::kit_now(*e),
            clock::kit_stamp(*e),
            fmt(&fwd),
            fmt(&rb)
        );
        assert_eq!(Some(want.as_str()), lines.next());
    }
}

// ---------------------------------------------------------------- dry-run gate

#[test]
fn dry_gate_matches_shell() {
    if !oracle() {
        return;
    }
    let mut rng = Rng(0x5eed_0007);
    let dg = dry::digest(&[b"switch K 1 - 0\n", b"A=1\n"]);
    let script = ". \"$LIB\"; KIT_PREFIX=switch; kit_epoch() { echo \"$E0\"; }; date() { command date -d \"@$E0\" \"$@\"; }; kit_dry_record \"$1\" \"$2\" \"$4\"; kit_epoch() { echo \"$E1\"; }; [ \"$C\" = unset ] && unset CONFIRM_DRY || CONFIRM_DRY=$C; kit_dry_check \"$1\" \"$2\" \"$3\"; echo rc=$?; [ -e \"$1/dry/$2\" ] && echo kept || echo gone";
    for _ in 0..120 {
        let dir = tempfile::tempdir().unwrap();
        let e0 = 1_794_000_000 + (rng.next() % 1_000_000) as i64;
        let e1 = e0 + rng.pick(&["0", "59", "60", "61", "3599", "3600", "3601", "-5", "90000"]).parse::<i64>().unwrap();
        let wrong = "0".repeat(64);
        let checked = if rng.chance(80) { dg.as_str() } else { wrong.as_str() };
        let c = rng.pick(&["right", "unset", "", "abc", "long"]);
        let confirm: Option<String> = match c {
            "right" => Some(dg[..12].to_string()),
            "unset" => None,
            "long" => Some(dg.clone()),
            x => Some(x.to_string()),
        };
        let r = bash(
            script,
            &[dir.path().to_str().unwrap(), "switch-K", checked, &dg],
            &[
                ("E0", &e0.to_string()),
                ("E1", &e1.to_string()),
                ("C", confirm.as_deref().unwrap_or("unset")),
            ],
        );
        let state = tempfile::tempdir().unwrap();
        let mut want = dry::record(state.path(), "switch-K", &dg, e0).unwrap();
        want.push('\n');
        let res = dry::check(state.path(), "switch-K", checked, confirm.as_deref(), e1, "switch");
        if let Err(e) = &res {
            want.push_str(e);
            want.push('\n');
        }
        want.push_str(&format!("rc={}\n", u8::from(res.is_err())));
        want.push_str(if state.path().join("dry/switch-K").exists() { "kept\n" } else { "gone\n" });
        assert_eq!(want, show(&r.out), "e0={e0} e1={e1} c={c}");
    }
}

// ---------------------------------------------------------------- stamp.sh

fn fake_bin(dir: &Path, epoch: i64) -> String {
    let real = String::from_utf8(
        Command::new("bash").arg("-c").arg("command -v date").output().unwrap().stdout,
    )
    .unwrap();
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(
        bin.join("date"),
        format!(
            "#!/bin/bash\ncase \" $* \" in *\" -r \"*|*\" -d \"*) exec {r} \"$@\";; esac\nexec {r} -d @{epoch} \"$@\"\n",
            r = real.trim()
        ),
    )
    .unwrap();
    std::fs::write(bin.join("hostname"), "#!/bin/bash\necho qa-host\n").unwrap();
    for f in ["date", "hostname"] {
        Command::new("chmod").arg("+x").arg(bin.join(f)).status().unwrap();
    }
    format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default())
}

#[test]
fn stamp_write_matches_shell() {
    if !oracle() {
        return;
    }
    let mut rng = Rng(0x5eed_0008);
    let sh = fixtures().join("stamp.sh").display().to_string();
    for _ in 0..60 {
        let dir = tempfile::tempdir().unwrap();
        let e = 1_794_000_000 + (rng.next() % 1_000_000) as i64;
        let path = fake_bin(dir.path(), e);
        let kind = rng.pick(&["GATE", "GO2", "AMEND3", "AMENDx", "live", "DONE"]);
        let mode = rng.pick(&["", "--append", "--bogus"]);
        let body = rng.pick(&["", "one line", "a\n\nb\n\n\n", "x\n"]);
        let pre = rng.chance(40);
        let fa = dir.path().join("shell.rec");
        let fb = dir.path().join("rust.rec");
        if pre {
            std::fs::write(&fa, "OLD\n").unwrap();
            std::fs::write(&fb, "OLD\n").unwrap();
        }
        let mut c = Command::new("bash");
        c.arg(&sh).arg(&fa).arg(kind);
        if !mode.is_empty() {
            c.arg(mode);
        }
        c.env("PATH", &path).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = c.spawn().unwrap();
        {
            use std::io::Write;
            let mut si = child.stdin.take().unwrap();
            let _ = si.write_all(body.as_bytes());
        }
        let o = child.wait_with_output().unwrap();
        let r = stamp::write(&fb, kind, (!mode.is_empty()).then_some(mode), body.as_bytes(), e, "qa-host");
        let shell_out = show(&o.stdout).replace(fa.to_str().unwrap(), "F");
        let rust_out = if r.stdout.is_empty() { String::new() } else { format!("{}\n", r.stdout) }
            .replace(fb.to_str().unwrap(), "F");
        assert_eq!(rust_out, shell_out, "kind={kind} mode={mode} pre={pre}");
        assert_eq!(i32::from(r.code), o.status.code().unwrap_or(-1), "kind={kind} mode={mode} pre={pre}");
        assert_eq!(std::fs::read(&fa).ok(), std::fs::read(&fb).ok(), "kind={kind} mode={mode} pre={pre}");
    }
}

#[test]
fn stamp_check_matches_shell() {
    if !oracle() {
        return;
    }
    let mut rng = Rng(0x5eed_0009);
    let sh = fixtures().join("stamp.sh").display().to_string();
    let vocab = &["GO", "at 04:30Z", "04:31:07Z", "23:59Z", "00:00:30Z", "29:00Z", "4:30Z", "12:34:5Z", "on host", "08:3", "xx19:20Zyy"];
    for _ in 0..120 {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("rec");
        let mut first = String::new();
        for _ in 0..rng.below(4) + 1 {
            first.push_str(rng.pick(vocab));
            first.push(' ');
        }
        std::fs::write(&f, format!("{first}\nbody 05:00Z\n")).unwrap();
        let m = clock::days_from_civil(2026, 11, 15) * 86_400 + (rng.next() % 86_400) as i64;
        Command::new("touch").arg("-d").arg(format!("@{m}")).arg(&f).status().unwrap();
        let o = Command::new("bash").arg(&sh).arg("--check").arg(&f).stderr(Stdio::null()).output().unwrap();
        let r = stamp::check(&f, first.as_bytes(), m);
        let want = if r.stdout.is_empty() { String::new() } else { format!("{}\n", r.stdout) };
        assert_eq!(want, show(&o.stdout), "first line {first:?} mtime {m}");
        assert_eq!(i32::from(r.code), o.status.code().unwrap_or(-1), "first line {first:?}");
    }
}

// ---------------------------------------------------------------- check-switch-rows.sh

const RS_VOCAB: &[&str] = &[
    "pub const SWITCH: &str = \"KEY\";",
    "// \"KEY\" in a comment",
    "let k = \"KEY_2\";",
    "std::env::var(\"KEY\")",
    "#[cfg(test)]\nmod tests {\n    const K: &str = \"KEY\";\n}",
    "#[cfg(test)]\nmod tests;",
    "/* \"KEY\" */",
    "fn a() {}",
    "let s = \"x\"; // \"KEY\"",
];

const JS_VOCAB: &[&str] = &[
    "const SWITCH = 'KEY';",
    "process.env.KEY === '1'",
    "env.KEY",
    "myenv.KEY",
    "// process.env.KEY",
    "x(`KEY`)",
    "const KEY_2 = 1;",
    "if (env.KEY_X) {}",
    "/* 'KEY'\n*/",
    "module.exports = {};",
];

const KEYS: &[&str] = &["NOEVIA_RUST_A", "NOEVIA_RUST_B", "NOEVIA_CODE_EXECUTOR"];

fn write(p: &Path, t: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, t).unwrap();
}

fn gen_tree(rng: &mut Rng, t: &Path) {
    std::fs::create_dir_all(t.join("rs/bins/noevia-server/src")).unwrap();
    std::fs::create_dir_all(t.join("core/server")).unwrap();
    let rs_files = [
        "rs/bins/noevia-server/src/main.rs",
        "rs/bins/noevia-server/src/code_routes.rs",
        "rs/bins/noevia-server/src/tests.rs",
        "rs/bins/noevia-server/src/sub/tests/x.rs",
        "rs/crates/a/src/lib.rs",
        "rs/crates/a/src/tests.rs",
        "rs/crates/a/src/inner.rs",
        "rs/crates/tests/src/lib.rs",
        "rs/crates/.hidden/src/lib.rs",
        "rs/crates/b/src/lib.rs",
        "rs/crates/b/tests/it.rs",
        "rs/bins/web-supervisor/src/main.rs",
    ];
    let js_files = [
        "core/server/rust-code-executor.cjs",
        "core/server/a.js",
        "core/server/b.mjs",
        "core/server/a.test.cjs",
        "core/server/x.spec.js",
        "core/server/test/t.cjs",
        "core/server/node_modules/m/index.js",
        "core/server/sub/c.cjs",
        "core/server/notes.txt",
    ];
    for f in rs_files {
        if rng.chance(60) {
            let key = rng.pick(KEYS);
            let mut body = text_of(rng, RS_VOCAB, 4, key);
            if f.ends_with("lib.rs") && rng.chance(40) {
                body.push_str("#[cfg(test)]\nmod inner;\n");
            }
            write(&t.join(f), &body);
        }
    }
    for f in js_files {
        if rng.chance(60) {
            let key = rng.pick(KEYS);
            write(&t.join(f), &text_of(rng, JS_VOCAB, 4, key));
        }
    }
    // a linked crate directory is walked (only the starting point's own link is never followed);
    // a linked src directory is not
    if rng.chance(15) {
        let _ = std::os::unix::fs::symlink(t.join("rs/crates/a"), t.join("rs/crates/link"));
    }
    if rng.chance(15) {
        std::fs::create_dir_all(t.join("rs/crates/link2")).unwrap();
        let _ = std::os::unix::fs::symlink(t.join("rs/crates/b/src"), t.join("rs/crates/link2/src"));
    }
}

const WS_VOCAB: &[&str] = &[
    "NOEVIA_RUST_A ^1$ front",
    "NOEVIA_RUST_A ^(on|shadow)$ both",
    "NOEVIA_RUST_B ^rust$ core",
    "NOEVIA_RUST_B ^1$ both",
    "NOEVIA_CODE_EXECUTOR ^rust$ both",
    "NOEVIA_CODE_EXECUTOR ^rust$ front",
    "NOEVIA_TYPO ^1$ front",
    "# comment",
    "",
    "lower ^1$ front",
    "NOEVIA_RUST_A 1 front",
    "NOEVIA_RUST_A ^1$ side",
    "NOEVIA_RUST_A ^1$ front extra",
    "  NOEVIA_RUST_B\t^1$\tcore  ",
    "NOEVIA_RUST_A ^1$ front\r",
];

const SC_VOCAB: &[&str] = &[
    "NOEVIA_CODE_EXECUTOR rs/bins/noevia-server/src/code_routes.rs pub const SWITCH: &str = \"NOEVIA_CODE_EXECUTOR\";",
    "NOEVIA_CODE_EXECUTOR core/server/rust-code-executor.cjs NOEVIA_CODE_EXECUTOR",
    "NOEVIA_CODE_EXECUTOR core/server/missing.cjs",
    "NOEVIA_RUST_A rs/crates/a/src/lib.rs",
    "NOEVIA_RUST_A rs/crates/a/src/lib.rs   \"NOEVIA_RUST_A\"  ",
    "NOEVIA_RUST_B core/server/a.js env.NOEVIA_RUST_B",
    "NOEVIA_UNKNOWN core/server/a.js",
    "# NOEVIA_RUST_A x",
    "",
    "NOEVIA_RUST_B",
];

#[test]
fn check_switch_rows_matches_script() {
    if !oracle() {
        return;
    }
    let sh = fixtures().join("check-switch-rows.sh").display().to_string();
    let mut rng = Rng(0x5eed_000a);
    let (mut row_ok, mut code_ok, mut refused) = (0, 0, 0);
    for n in 0..120 {
        let dir = tempfile::tempdir().unwrap();
        let t = dir.path().join("tree");
        if rng.chance(95) {
            gen_tree(&mut rng, &t);
        }
        let ws = dir.path().join("web-switches.txt");
        let sc = dir.path().join("switch-code.txt");
        let mut wst = text_of(&mut rng, WS_VOCAB, 6, "");
        let mut sct = text_of(&mut rng, SC_VOCAB, 5, "");
        if rng.chance(90) && !wst.is_empty() && !wst.ends_with('\n') {
            wst.push('\n');
        }
        if rng.chance(90) && !sct.is_empty() && !sct.ends_with('\n') {
            sct.push('\n');
        }
        std::fs::write(&ws, &wst).unwrap();
        if n % 40 != 7 {
            std::fs::write(&sc, &sct).unwrap();
        }
        let o = Command::new("bash")
            .arg(&sh)
            .arg(&t)
            .env("KIT_WEB_SWITCHES", &ws)
            .env("KIT_SWITCH_CODE", &sc)
            .env("LC_ALL", "C.UTF-8")
            .stderr(Stdio::null())
            .output()
            .unwrap();
        let r = rows::check(&t, &ws, &sc);
        let text = show(&joined(&r.lines));
        row_ok += text.matches("\nrow ok ").count() + usize::from(text.starts_with("row ok "));
        code_ok += text.matches("code rows ok ").count();
        refused += usize::from(r.code == 1);
        assert_eq!(text, show(&o.stdout), "case {n}:\n{wst}--\n{sct}");
        assert_eq!(i32::from(r.code), o.status.code().unwrap_or(-1), "case {n}");
        // and every key's sides directly
        for k in KEYS {
            let s = bash(". \"$LIB\"; kit_reads_sides \"$1\" \"$2\"", &[t.to_str().unwrap(), *k], &[]);
            assert_eq!(format!("{}\n", reads::reads_sides(&t, k.as_bytes()).as_str()), show(&s.out), "case {n} key {k}");
        }
    }
    // not vacuous: accepted rows, held code rows and refusals all occurred
    assert!(row_ok >= 10 && code_ok >= 3 && refused >= 10, "row ok {row_ok}, code rows ok {code_ok}, refused {refused}");
}

#[test]
fn the_bundled_web_switches_table_is_well_formed() {
    // Every row readable, no duplicate, every pattern compiles (no tree involved).
    let ws = std::fs::read(fixtures().join("web-switches.txt")).unwrap();
    let mut keys = Vec::new();
    for l in ws.split(|b| *b == b'\n') {
        let f = release_kit::read_fields(l, 4);
        if f[0].is_empty() || f[0][0] == b'#' {
            continue;
        }
        assert!(release_kit::is_switch_key(&f[0]), "{}", show(l));
        assert!(reads::Side::parse(&f[2]).is_some(), "{}", show(l));
        assert!(f[3].is_empty());
        assert!(regex::bytes::Regex::new(std::str::from_utf8(&f[1]).unwrap()).is_ok());
        assert!(!keys.contains(&f[0]));
        keys.push(f[0].clone());
    }
    assert!(keys.len() >= 10);
}

// ---------------------------------------------------------------- switch.sh blocks

/// The lines of switch.sh from the first containing `from` to the first after it containing `to`.
fn cut_block(from: &str, to: &str) -> String {
    let lines: Vec<&str> = SWITCH_SH.lines().collect();
    let a = lines.iter().position(|l| l.contains(from)).expect("block start in switch.sh");
    let b = a + lines[a..].iter().position(|l| l.contains(to)).expect("block end in switch.sh");
    lines[a..=b].join("\n")
}

fn switch_oracle_script() -> String {
    let args = cut_block("re=$(awk -v k=\"$KEY\"", "removal_needs_rollback");
    let checks = cut_block("[ -z \"$(tail -c1 \"$ENV\")\" ]", "key_in_base_compose");
    let edits = cut_block("T=$(mktemp \"$A/config/.sw.XXXXXX\")", "override_edit_not_one_line");
    let digest = cut_block("DG=$(printf", "kit_digest)");
    format!(
        r#"set -euo pipefail
. "$LIB"; KIT_PREFIX=switch
KEY=$1; NEW=$2; OLD=$3; R=${{ROLLBACK:-0}}
HERE=$TD; A=$TD/a; C=$TD/c; ENV=$A/config/.env; OVR=$C/docker-compose.override.yml; BASE=$C/docker-compose.yml
AK=${{AKV:-NOEVIA_RUST_STATS}}; ANCHOR_RE="^      $AK: "; CLINE=$(ovr_line "$KEY")
{args}
die() {{ echo "switch_error=$1"; exit 1; }}
cenv() {{ echo "$CV"; }}
{checks}
B=$TD/bak; mkdir -p "$B"; cp -p "$ENV" "$B/.env"; cp -p "$OVR" "$B/override.yml"
{edits}
{digest}
cp "$T" "$TD/out.env"; cp "$TO" "$TD/out.ovr"; echo "ok $DG"
"#
    )
}

const OVR_HEAD: &str = "services:\n  web:\n    image: x\n    environment:\n";
const ENV_LINES: &[&str] = &["COWORK_VERSION=abc", "A=1", "# c", "", "NOEVIA_RUST_RETRIEVAL=shadow", "NOEVIA_RUST_MCP_CALLS=1", "NOEVIA_RUST_MCP_CALLS=2"];
const KEYS_SW: &[&str] = &["NOEVIA_RUST_RETRIEVAL", "NOEVIA_RUST_MCP_CALLS", "NOEVIA_CHAT_EXECUTOR", "NOEVIA_NOT_LISTED", "noevia_lower"];
const VALUES: &[&str] = &["-", "1", "on", "shadow", "rust", "native", "native:abcdef", "native:ab", "x", "2"];

fn gen_override(rng: &mut Rng, key: &str) -> String {
    let cl = String::from_utf8(ovr::line(key.as_bytes())).unwrap();
    let mut o = OVR_HEAD.to_string();
    for _ in 0..rng.below(3) {
        o.push_str("      NOEVIA_RUST_STATS: ${NOEVIA_RUST_STATS:-}\n");
    }
    if rng.chance(30) {
        o.push_str(&cl);
        o.push('\n');
    }
    o.push_str("      OTHER: ${OTHER:-}\n  egress:\n    environment:\n");
    if rng.chance(15) {
        o.push_str(&cl);
        o.push('\n');
    }
    if rng.chance(20) {
        o.push_str("      NOEVIA_RUST_STATS: ${NOEVIA_RUST_STATS:-}\n");
    }
    if rng.chance(10) {
        o.pop();
    }
    o
}

#[test]
fn switch_edits_match_switch_sh() {
    if !oracle() {
        return;
    }
    let script = switch_oracle_script();
    let table = std::fs::read(fixtures().join("web-switches.txt")).unwrap();
    let mut rng = Rng(0x5eed_000b);
    let mut reached_edit = 0;
    for n in 0..400 {
        let dir = tempfile::tempdir().unwrap();
        let td = dir.path();
        std::fs::create_dir_all(td.join("a/config")).unwrap();
        std::fs::create_dir_all(td.join("c")).unwrap();
        std::fs::copy(fixtures().join("web-switches.txt"), td.join("web-switches.txt")).unwrap();
        let key = rng.pick(KEYS_SW);
        let (new, old) = (rng.pick(VALUES), rng.pick(VALUES));
        let r = rng.pick(&["0", "1", "1", "", "yes"]);
        let cv = rng.pick(&[old, old, old, "-", "1"]);
        let mut env_t = text_of(&mut rng, ENV_LINES, 5, "");
        if old != "-" && rng.chance(70) {
            env_t = format!("{key}={old}\n{env_t}");
        }
        if rng.chance(8) {
            env_t.push_str("TAIL=1");
        }
        let ovr_t = gen_override(&mut rng, key);
        let base_t = if rng.chance(10) { format!("services:\n  web:\n    environment:\n      {key}: x\n") } else { "services:\n  web:\n    image: x\n".to_string() };
        std::fs::write(td.join("a/config/.env"), &env_t).unwrap();
        std::fs::write(td.join("c/docker-compose.override.yml"), &ovr_t).unwrap();
        std::fs::write(td.join("c/docker-compose.yml"), &base_t).unwrap();
        let o = Command::new("bash")
            .arg("-c")
            .arg(&script)
            .arg("switch")
            .args([key, new, old])
            .env("LIB", lib())
            .env("TD", td)
            .env("CV", cv)
            .env("ROLLBACK", r)
            .env("LC_ALL", "C.UTF-8")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .unwrap();
        let value = |v: &'static str| (v != "-").then_some(v.as_bytes());
        let rr = if r.is_empty() { "0" } else { r };
        let inputs = switch::Inputs {
            table: &table,
            key: key.as_bytes(),
            new: value(new),
            old: value(old),
            r: rr.as_bytes(),
            anchor_key: b"NOEVIA_RUST_STATS",
        };
        let res = switch::check_arguments(&inputs)
            .and_then(|()| switch::check_files(&inputs, env_t.as_bytes(), ovr_t.as_bytes(), base_t.as_bytes(), value(cv)))
            .and_then(|()| switch::edit(&inputs, env_t.as_bytes(), ovr_t.as_bytes()));
        let ctx = format!("case {n}: {key} [{old}] -> [{new}] R={r} cv={cv}\nenv:\n{env_t}\noverride:\n{ovr_t}");
        match res {
            Err(refusal) => {
                assert_eq!(format!("{}\n", refusal.error), show(&o.stdout), "{ctx}");
                assert_eq!(i32::from(refusal.code), o.status.code().unwrap_or(-1), "{ctx}");
            }
            Ok(edit) => {
                reached_edit += 1;
                assert_eq!(format!("ok {}\n", edit.digest), show(&o.stdout), "{ctx}");
                assert_eq!(Some(edit.env), std::fs::read(td.join("out.env")).ok(), "{ctx}");
                assert_eq!(Some(edit.override_yml), std::fs::read(td.join("out.ovr")).ok(), "{ctx}");
            }
        }
    }
    assert!(reached_edit >= 20, "only {reached_edit} cases reached the edit");
}

// ---------------------------------------------------------------- rollback-web.sh planning block

const ROLLBACK_WEB_SH: &str = include_str!("../fixtures/rollback-web.sh");

fn rollback_oracle_script() -> String {
    let lines: Vec<&str> = ROLLBACK_WEB_SH.lines().collect();
    let one = |needle: &str| *lines.iter().find(|l| l.contains(needle)).expect("line in rollback-web.sh");
    let a = lines.iter().position(|l| l.starts_with("W=$(mktemp -d)")).expect("block start");
    let b = a + lines[a..].iter().position(|l| l.contains("override_edit_adds_lines")).expect("block end");
    format!(
        r#"set -euo pipefail
. "$LIB"
die() {{ echo "rollback_error=$1"; exit 1; }}
HERE=$TD/kit; ENV=$TD/live.env; OVR=$TD/ovr.yml; B=$TD/bak; TT=$TD/tree; RKEYS=$RK; DROP=$DROPV; OV=$OVV
{tree}
{newline}
{block}
cp "$W/env" "$TD/out.env"; cp "$W/ovr" "$TD/out.ovr"; echo ok
"#,
        tree = one("[ -d \"$TT/rs\" ] && [ -d \"$TT/core/server\" ]"),
        newline = one("[ -z \"$(tail -c1 \"$ENV\")\" ] && [ -z \"$(tail -c1 \"$OVR\")\" ] || die file_without_final_newline"),
        block = lines[a..=b].join("\n")
    )
}

const LIVE_ENV: &[&str] = &["NOEVIA_RUST_A=1", "NOEVIA_RUST_B=", "NOEVIA_RUST_B=rust", "NOEVIA_CODE_EXECUTOR=rust", "X=1", "Y=2", "# c", "", "NOEVIA_RUST_A=-"];
const BACKUP_ENV: &[&str] = &["NOEVIA_RUST_A=1", "X=0", "Y=2", "# c", "", "NOEVIA_CODE_EXECUTOR=rust"];
const OVR_LINES: &[&str] = &[
    "      NOEVIA_RUST_A: ${NOEVIA_RUST_A:-}",
    "      NOEVIA_RUST_B: ${NOEVIA_RUST_B:-}",
    "      NOEVIA_CODE_EXECUTOR: ${NOEVIA_CODE_EXECUTOR:-}",
    "      OTHER: x",
];

#[test]
fn rollback_plan_matches_rollback_web_sh() {
    if !oracle() {
        return;
    }
    let script = rollback_oracle_script();
    let mut rng = Rng(0x5eed_000c);
    let mut planned = 0;
    for n in 0..200 {
        let dir = tempfile::tempdir().unwrap();
        let td = dir.path();
        let tt = td.join("tree");
        if rng.chance(95) {
            gen_tree(&mut rng, &tt);
        }
        let mut ws = String::new();
        for _ in 0..rng.below(5) {
            ws.push_str(rng.pick(&WS_VOCAB[..9]));
            ws.push('\n');
        }
        let sc = text_of(&mut rng, SC_VOCAB, 4, "");
        write(&td.join("kit/web-switches.txt"), &ws);
        write(&td.join("kit/switch-code.txt"), &sc);
        let live = format!("COWORK_VERSION={}\n{}", rng.pick(&["new", "old"]), text_of(&mut rng, LIVE_ENV, 5, ""));
        let mut live = live;
        if rng.chance(5) && live.ends_with('\n') {
            live.pop();
        }
        let backup = if rng.chance(15) {
            live.clone()
        } else {
            format!("{}{}", rng.pick(&["COWORK_VERSION=old\n", ""]), text_of(&mut rng, BACKUP_ENV, 4, ""))
        };
        let mut o = OVR_HEAD.to_string();
        for _ in 0..rng.below(4) {
            o.push_str(rng.pick(OVR_LINES));
            o.push('\n');
        }
        o.push_str("  egress:\n");
        if rng.chance(20) {
            o.push_str(OVR_LINES[0]);
            o.push('\n');
        }
        write(&td.join("live.env"), &live);
        write(&td.join("bak/.env"), &backup);
        write(&td.join("ovr.yml"), &o);
        let rk = rng.pick(&["COWORK_VERSION", "COWORK_VERSION,X", "COWORK_VERSION,,Y", "COWORK_VERSION,bad-key", "COWORK_VERSION,NOEVIA_RUST_A"]);
        let drop = rng.chance(50);
        let ov = "0123456789abcdef0123456789abcdef01234567";
        let out = Command::new("bash")
            .arg("-c")
            .arg(&script)
            .env("LIB", lib())
            .env("TD", td)
            .env("RK", rk)
            .env("DROPV", if drop { "1" } else { "0" })
            .env("OVV", ov)
            .env("LC_ALL", "C.UTF-8")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .unwrap();
        let res = release_kit::rollback::plan(&release_kit::rollback::Inputs {
            live_env: live.as_bytes(),
            backup_env: backup.as_bytes(),
            override_yml: o.as_bytes(),
            web_switches: ws.as_bytes(),
            switch_code: sc.as_bytes(),
            target_tree: &tt,
            release_keys: rk,
            drop_unsupported: drop,
            rollback_version: ov,
        });
        let ctx = format!("case {n}: rk={rk} drop={drop}\nlive:\n{live}\nbackup:\n{backup}\nws:\n{ws}\nsc:\n{sc}\novr:\n{o}");
        match res {
            Err(r) => {
                assert_eq!(format!("{}\n", r.lines.join("\n")), show(&out.stdout), "{ctx}");
                assert_eq!(out.status.code(), Some(1), "{ctx}");
            }
            Ok(p) => {
                planned += 1;
                let mut want = p.lines.join("\n");
                if !want.is_empty() {
                    want.push('\n');
                }
                want.push_str("ok\n");
                assert_eq!(want, show(&out.stdout), "{ctx}");
                assert_eq!(Some(p.env), std::fs::read(td.join("out.env")).ok(), "{ctx}");
                assert_eq!(Some(p.override_yml), std::fs::read(td.join("out.ovr")).ok(), "{ctx}");
            }
        }
    }
    assert!(planned >= 20, "only {planned} cases planned");
}
