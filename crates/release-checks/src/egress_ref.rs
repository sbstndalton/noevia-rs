//! noevia `deploy/tools/check-egress-ref.sh [--rs-ref|--noevia] <EGRESS_RS_VERSION> <candidate>` (#2597): does a
//! release have to rebuild the egress image? Git only: no network, no image.
//!
//! The tag is read as a noevia commit (the whole `deploy/egress-proxy` tree is compared with the candidate's) when
//! it names a commit that has `deploy/egress-proxy/Dockerfile`, else as a 7-40 hex Rust commit that must be a
//! prefix of the candidate Dockerfile's `ARG NOEVIA_RS_REF=`. Exit 0 current, 3 stale (rebuild), 1 unreadable;
//! the same lines on the same streams as the script.
//!
//! One difference, on a path the script cannot reach: if `git rev-parse <rev>:deploy/egress-proxy` fails after
//! both Dockerfiles were read, the script dies with git's own status under `set -e` (128); this answers exit 1
//! with a line naming the commit.

use crate::text::{command_output, first_chars, is_lower_hex, lines, show};
use std::path::PathBuf;
use std::process::{Command, Stdio};

const DOCKERFILE: &str = "deploy/egress-proxy/Dockerfile";
const DIR: &str = "deploy/egress-proxy";

/// How the tag is read: the script's first argument `--rs-ref` / `--noevia`, else decided from the tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Auto,
    RsRef,
    Noevia,
}

/// The git questions the script asks, each as the script runs it.
pub trait Git {
    /// `git show <spec>`'s stdout, `None` when git fails.
    fn show(&self, spec: &str) -> Option<Vec<u8>>;
    /// `git cat-file -e <spec>` succeeded.
    fn exists(&self, spec: &str) -> bool;
    /// `git rev-parse <spec>`'s stdout as `$(…)` keeps it, `None` when git fails.
    fn rev_parse(&self, spec: &str) -> Option<Vec<u8>>;
}

/// git in a repository (`git -C <repo> …`), the script's `CHECK_EGRESS_REPO` or the checkout's top level.
pub struct ProcessGit {
    pub repo: PathBuf,
}

impl ProcessGit {
    fn run(&self, args: &[&str]) -> Option<Vec<u8>> {
        let out = Command::new("git")
            .arg("-C")
            .arg(&self.repo)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        out.status.success().then_some(out.stdout)
    }
}

impl Git for ProcessGit {
    fn show(&self, spec: &str) -> Option<Vec<u8>> {
        self.run(&["show", spec])
    }
    fn exists(&self, spec: &str) -> bool {
        self.run(&["cat-file", "-e", spec]).is_some()
    }
    fn rev_parse(&self, spec: &str) -> Option<Vec<u8>> {
        self.run(&["rev-parse", spec]).map(|o| command_output(&o))
    }
}

/// The script's answer: exit code and the line it prints (stdout for 0/3, stderr for 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub code: u8,
    pub stdout: String,
    pub stderr: String,
}

impl Answer {
    fn out(code: u8, line: String) -> Answer {
        Answer {
            code,
            stdout: line,
            stderr: String::new(),
        }
    }
    fn err(line: String) -> Answer {
        Answer {
            code: 1,
            stdout: String::new(),
            stderr: line,
        }
    }
}

/// The 40-hex ref of the one `ARG NOEVIA_RS_REF=<40 hex>` line at `rev`, which must also have an
/// `ARG NOEVIA_RS_SHA256=<64 hex>` line (the script's `cand_ref`).
fn cand_ref(git: &impl Git, rev: &str) -> Result<String, Answer> {
    let Some(raw) = git.show(&format!("{rev}:{DOCKERFILE}")) else {
        return Err(Answer::err(format!(
            "check-egress-ref: no {DOCKERFILE} at {rev}"
        )));
    };
    // `df=$(git show …)` then `<<<"$df"`: NULs and trailing newlines go, one newline comes back.
    let df = command_output(&raw);
    let ls = lines(&df);
    let refs: Vec<&[u8]> = ls
        .iter()
        .filter_map(|l| l.strip_prefix(b"ARG NOEVIA_RS_REF=".as_slice()))
        .filter(|r| is_lower_hex(r, 40, 40))
        .collect();
    let has_sum = ls.iter().any(|l| {
        l.strip_prefix(b"ARG NOEVIA_RS_SHA256=".as_slice())
            .is_some_and(|s| is_lower_hex(s, 64, 64))
    });
    match refs.as_slice() {
        [one] if has_sum => Ok(show(one)),
        _ => Err(Answer::err(format!(
            "check-egress-ref: the Dockerfile at {rev} has no single NOEVIA_RS_REF/NOEVIA_RS_SHA256 ARG line"
        ))),
    }
}

/// `check-egress-ref.sh` with its arguments already split: the mode flag, the tag, the candidate.
pub fn check(git: &impl Git, mode: Mode, built: &str, cand: &str) -> Answer {
    if !is_lower_hex(built.as_bytes(), 7, 40) {
        return Answer::err(
            "check-egress-ref: EGRESS_RS_VERSION must be 7-40 lowercase hex (got a tag of another form)".into(),
        );
    }
    let cr = match cand_ref(git, cand) {
        Ok(r) => r,
        Err(a) => return a,
    };
    let mode = match mode {
        Mode::Auto => {
            if git.exists(&format!("{built}^{{commit}}"))
                && git.exists(&format!("{built}:{DOCKERFILE}"))
            {
                Mode::Noevia
            } else {
                Mode::RsRef
            }
        }
        m => m,
    };
    let (b12, c12, cr12) = (
        first_chars(built, 12),
        first_chars(cand, 12),
        first_chars(&cr, 12),
    );
    if mode == Mode::Noevia {
        let br = match cand_ref(git, built) {
            Ok(r) => r,
            Err(a) => return a,
        };
        let (Some(ta), Some(tb)) = (
            git.rev_parse(&format!("{built}:{DIR}")),
            git.rev_parse(&format!("{cand}:{DIR}")),
        ) else {
            return Answer::err(format!(
                "check-egress-ref: no {DIR} tree at {built} or {cand}"
            ));
        };
        if ta == tb {
            return Answer::out(
                0,
                format!("egress=current mode=noevia built_at={b12} candidate={c12} rs={cr12}: no egress rebuild needed"),
            );
        }
        let br12 = first_chars(&br, 12);
        return Answer::out(
            3,
            format!(
                "egress=stale mode=noevia built_at={b12} candidate={c12} rs {br12} -> {cr12} (deploy/egress-proxy differs): rebuild deploy/egress-proxy (native-control) and move EGRESS_RS_VERSION in this release, or record why not in the GATE"
            ),
        );
    }
    if cr.starts_with(built) {
        return Answer::out(
            0,
            format!("egress=current mode=rs-ref tag={built} candidate={c12} rs={cr12}: no egress rebuild needed"),
        );
    }
    Answer::out(
        3,
        format!(
            "egress=stale mode=rs-ref tag={built} candidate={c12} rs={cr12}: the running egress image was built from another Rust commit: rebuild deploy/egress-proxy (native-control) and move EGRESS_RS_VERSION in this release, or record why not in the GATE"
        ),
    )
}

/// The script's argument handling: an optional first `--rs-ref`/`--noevia`, then `${1:?}` and `${2:?}` (missing
/// or empty is bash's exit 1). Returns the mode, tag and candidate, or the line bash would print.
pub fn parse_args(args: &[String]) -> Result<(Mode, &str, &str), Answer> {
    let (mode, rest) = match args.first().map(String::as_str) {
        Some("--rs-ref") => (Mode::RsRef, args.get(1..).unwrap_or_default()),
        Some("--noevia") => (Mode::Noevia, args.get(1..).unwrap_or_default()),
        _ => (Mode::Auto, args),
    };
    let built = rest.first().map(String::as_str).filter(|s| !s.is_empty());
    let Some(built) = built else {
        return Err(Answer::err("check-egress-ref: 1: EGRESS_RS_VERSION".into()));
    };
    let cand = rest.get(1).map(String::as_str).filter(|s| !s.is_empty());
    let Some(cand) = cand else {
        return Err(Answer::err("check-egress-ref: 2: candidate commit".into()));
    };
    Ok((mode, built, cand))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// Commits as maps of path -> bytes; a tree id is the hash of the directory's entries.
    struct Fake {
        commits: BTreeMap<String, BTreeMap<String, Vec<u8>>>,
    }

    impl Fake {
        fn commit(&self, rev: &str) -> Option<&BTreeMap<String, Vec<u8>>> {
            let hits: Vec<_> = self
                .commits
                .iter()
                .filter(|(k, _)| k.starts_with(rev))
                .collect();
            match hits.as_slice() {
                [(_, c)] if rev.len() >= 4 => Some(*c),
                _ => None,
            }
        }
        fn split(spec: &str) -> Option<(&str, &str)> {
            spec.split_once(':')
        }
    }

    impl Git for Fake {
        fn show(&self, spec: &str) -> Option<Vec<u8>> {
            let (rev, path) = Fake::split(spec)?;
            self.commit(rev)?.get(path).cloned()
        }
        fn exists(&self, spec: &str) -> bool {
            if let Some(rev) = spec.strip_suffix("^{commit}") {
                return self.commit(rev).is_some();
            }
            self.show(spec).is_some()
        }
        fn rev_parse(&self, spec: &str) -> Option<Vec<u8>> {
            let (rev, dir) = Fake::split(spec)?;
            let c = self.commit(rev)?;
            let mut id = Vec::new();
            for (p, v) in c.iter().filter(|(p, _)| p.starts_with(&format!("{dir}/"))) {
                id.extend_from_slice(p.as_bytes());
                id.push(0);
                id.extend_from_slice(v);
                id.push(0);
            }
            (!id.is_empty()).then_some(id)
        }
    }

    fn df(r: &str, s: &str) -> Vec<u8> {
        format!("FROM rust AS build\nARG NOEVIA_RS_REF={r}\nARG NOEVIA_RS_SHA256={s}\n")
            .into_bytes()
    }

    fn rep(c: char, n: usize) -> String {
        std::iter::repeat_n(c, n).collect()
    }

    #[test]
    fn modes_and_answers() {
        let (r1, r2, s1, s2) = (rep('1', 40), rep('2', 40), rep('a', 64), rep('b', 64));
        let c1 = format!("c1{}", rep('0', 38));
        let c3 = format!("c3{}", rep('0', 38));
        let mut commits = BTreeMap::new();
        commits.insert(
            c1.clone(),
            BTreeMap::from([(DOCKERFILE.to_owned(), df(&r1, &s1))]),
        );
        commits.insert(
            c3.clone(),
            BTreeMap::from([(DOCKERFILE.to_owned(), df(&r2, &s2))]),
        );
        let g = Fake { commits };
        let a = check(&g, Mode::Auto, &c1, &c1);
        assert_eq!(a.code, 0);
        assert!(a
            .stdout
            .starts_with("egress=current mode=noevia built_at=c10000000000 "));
        let a = check(&g, Mode::Auto, &c1, &c3);
        assert_eq!(a.code, 3);
        assert!(a.stdout.contains("rs 111111111111 -> 222222222222"));
        let a = check(&g, Mode::Auto, &rep('1', 8), &c1);
        assert_eq!(
            (
                a.code,
                a.stdout.contains("egress=current mode=rs-ref tag=11111111")
            ),
            (0, true)
        );
        assert_eq!(check(&g, Mode::RsRef, &c1, &c1).code, 3);
        assert_eq!(check(&g, Mode::Auto, "local", &c1).code, 1);
        let a = check(&g, Mode::Auto, &rep('1', 8), "deadbeef");
        assert_eq!(
            a.stderr,
            "check-egress-ref: no deploy/egress-proxy/Dockerfile at deadbeef"
        );
    }

    #[test]
    fn the_arg_line_must_be_single_and_exact() {
        let (r1, s1) = (rep('1', 40), rep('a', 64));
        let bodies: Vec<(Vec<u8>, bool)> = vec![
            (df(&r1, &s1), true),
            (
                format!(
                    "ARG NOEVIA_RS_REF={r1}\nARG NOEVIA_RS_REF={r1}\nARG NOEVIA_RS_SHA256={s1}\n"
                )
                .into_bytes(),
                false,
            ),
            (
                format!("ARG NOEVIA_RS_REF={r1}\r\nARG NOEVIA_RS_SHA256={s1}\n").into_bytes(),
                false,
            ),
            (format!("ARG NOEVIA_RS_REF={r1}\n").into_bytes(), false),
            (
                format!("ARG NOEVIA_RS_REF={r1}\nARG NOEVIA_RS_SHA256={s1}x\n").into_bytes(),
                false,
            ),
            (
                format!(
                    "ARG NOEVIA_RS_REF={r1}\nARG NOEVIA_RS_REF=${{X}}\nARG NOEVIA_RS_SHA256={s1}"
                )
                .into_bytes(),
                true,
            ),
            (b"ARG NOEVIA_RS_REF=${X}\n".to_vec(), false),
        ];
        for (body, ok) in bodies {
            let c = rep('c', 40);
            let g = Fake {
                commits: BTreeMap::from([(
                    c.clone(),
                    BTreeMap::from([(DOCKERFILE.to_owned(), body)]),
                )]),
            };
            assert_eq!(cand_ref(&g, &c).is_ok(), ok);
        }
    }

    #[test]
    fn args() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            parse_args(&v(&["--rs-ref", "abc1234", "x"])).ok(),
            Some((Mode::RsRef, "abc1234", "x"))
        );
        assert_eq!(
            parse_args(&v(&["abc1234", "x", "extra"])).ok(),
            Some((Mode::Auto, "abc1234", "x"))
        );
        assert_eq!(parse_args(&v(&["abc1234"])).err().map(|a| a.code), Some(1));
        assert_eq!(parse_args(&v(&["--noevia"])).err().map(|a| a.code), Some(1));
        assert_eq!(parse_args(&v(&["", "x"])).err().map(|a| a.code), Some(1));
    }
}
