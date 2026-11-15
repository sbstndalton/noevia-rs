//! The pure half of noevia `deploy/tools/check-mains-assemble.sh` (#2596): what it does between fetching the four
//! mains and running assemble-release.sh on them.
//!
//! - [`rewrite_pins`] / [`rewrite_tree`]: the Services pin lags rs main between batches, so each
//!   `services/{model-manager,ocr,diary,docling,laya}/Dockerfile` of the fetched Services tree whose first
//!   `ARG NOEVIA_RS_REF=` value is set and differs from the rs ref being assembled gets its `ARG NOEVIA_RS_REF=` and
//!   `ARG NOEVIA_RS_SHA256=` lines (and only those) rewritten to that ref and the rs tarball's checksum, as the
//!   pin-only Services pull request does; [`notice`] is the line that names the lag.
//! - [`lock_text`]: the versions.lock it assembles from; [`sha256_file`]: its `sha256_of`.
//! - [`parse_args`]: its options (`--rs|--core|--web|--services <sha>`, one out-dir).
//!
//! The rest of the script (ls-remote of each main, the downloads, re-packing the Services tarball, the curl shim
//! that serves the assembler the fetched files) is CONTINUE work. Lines are rewritten whole, as GNU sed's `.*`
//! does in the C locale (in a UTF-8 locale `.` stops at an invalid byte and would leave the tail: not a case any
//! Dockerfile here has).

use crate::text::{command_output, is_lower_hex, lines, sed_suffixes};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;

/// The Services Dockerfiles the script rewrites, in its order.
pub const SERVICES: [&str; 5] = ["model-manager", "ocr", "diary", "docling", "laya"];

/// The Dockerfile with its rs pin lines rewritten, or `None` when the script leaves it alone (no pin, or the
/// first pin already equals `rs`).
pub fn rewrite_pins(df: &[u8], rs: &str, rs_sum: &str) -> Option<Vec<u8>> {
    let cur = sed_suffixes(df, b"ARG NOEVIA_RS_REF=")
        .first()
        .map(|c| command_output(c))
        .unwrap_or_default();
    if cur.is_empty() || cur == rs.as_bytes() {
        return None;
    }
    let mut out = Vec::with_capacity(df.len() + 64);
    let ls = lines(df);
    let n = ls.len();
    for (i, l) in ls.into_iter().enumerate() {
        if l.starts_with(b"ARG NOEVIA_RS_REF=") {
            out.extend_from_slice(format!("ARG NOEVIA_RS_REF={rs}").as_bytes());
        } else if l.starts_with(b"ARG NOEVIA_RS_SHA256=") {
            out.extend_from_slice(format!("ARG NOEVIA_RS_SHA256={rs_sum}").as_bytes());
        } else {
            out.extend_from_slice(l);
        }
        // sed keeps a missing final newline missing.
        if i + 1 < n || df.ends_with(b"\n") {
            out.push(b'\n');
        }
    }
    Some(out)
}

/// The script's loop over an extracted Services tree (`sdir`): rewrites the lagging Dockerfiles in place and
/// returns the services it rewrote, in order (a missing Dockerfile is skipped).
pub fn rewrite_tree(sdir: &Path, rs: &str, rs_sum: &str) -> std::io::Result<Vec<&'static str>> {
    let mut lagging = Vec::new();
    for svc in SERVICES {
        let df = sdir.join(svc).join("Dockerfile");
        if !std::fs::metadata(&df).map(|m| m.is_file()).unwrap_or(false) {
            continue;
        }
        let text = std::fs::read(&df)?;
        if let Some(new) = rewrite_pins(&text, rs, rs_sum) {
            std::fs::write(&df, new)?;
            lagging.push(svc);
        }
    }
    Ok(lagging)
}

/// The `::notice::` line for the rewritten services (empty list: no line).
pub fn notice(lagging: &[&str], rs: &str) -> Option<String> {
    if lagging.is_empty() {
        return None;
    }
    let mut names = String::new();
    for s in lagging {
        names.push(' ');
        names.push_str(s);
    }
    Some(format!(
        "::notice::the Services pin lags noevia-rs main (Dockerfiles of{names} pin another rs ref than {rs}): assembled as if a pin-only Services pull request had landed"
    ))
}

/// One component's ref and tarball checksum.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pin {
    pub sha: String,
    pub sum: String,
}

/// The lock the script writes, in its key order.
pub fn lock_text(rs: &Pin, web: &Pin, core: &Pin, services: &Pin) -> String {
    format!(
        "NOEVIA_RS_REF={}\nNOEVIA_RS_SHA256={}\nNOEVIA_WEB_REF={}\nNOEVIA_WEB_SHA256={}\nNOEVIA_CORE_REF={}\nNOEVIA_CORE_SHA256={}\nNOEVIA_SERVICES_REF={}\nNOEVIA_SERVICES_SHA256={}\n",
        rs.sha, rs.sum, web.sha, web.sum, core.sha, core.sum, services.sha, services.sum
    )
}

/// `sha256_of`: lowercase hex of the file's SHA-256.
pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        let Some(chunk) = buf.get(..n) else { break };
        if n == 0 {
            break;
        }
        h.update(chunk);
    }
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for b in h.finalize() {
        for nibble in [b >> 4, b & 0x0f] {
            out.push(char::from(
                HEX.get(usize::from(nibble)).copied().unwrap_or(b'0'),
            ));
        }
    }
    Ok(out)
}

/// The script's options: each `--rs|--core|--web|--services` takes the next argument (missing: the script's
/// `shift 2` fails, an error); any other `-…` is unknown; a bare argument is the out-dir (the last one wins).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Args {
    pub rs: Option<String>,
    pub core: Option<String>,
    pub web: Option<String>,
    pub services: Option<String>,
    pub out: Option<String>,
}

pub fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = args.iter();
    while let Some(x) = it.next() {
        let slot = match x.as_str() {
            "--rs" => &mut a.rs,
            "--core" => &mut a.core,
            "--web" => &mut a.web,
            "--services" => &mut a.services,
            o if o.starts_with('-') => {
                return Err(format!("check-mains-assemble: unknown option {o}"))
            }
            o => {
                a.out = Some(o.to_owned());
                continue;
            }
        };
        let Some(v) = it.next() else {
            return Err(format!("check-mains-assemble: {x} needs a value"));
        };
        // `refs_rs="${2:-}"`: an empty value means "that repo's main", as if not given.
        *slot = Some(v.clone()).filter(|v| !v.is_empty());
    }
    for r in [&a.rs, &a.core, &a.web, &a.services].into_iter().flatten() {
        if !is_lower_hex(r.as_bytes(), 40, 40) {
            return Err(format!(
                "check-mains-assemble: a ref is not a 40-hex sha: {r}"
            ));
        }
    }
    Ok(a)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rep(c: char, n: usize) -> String {
        std::iter::repeat_n(c, n).collect()
    }

    #[test]
    fn rewrites_only_lagging_pins() {
        let (a, b, s) = (rep('a', 40), rep('b', 40), rep('1', 64));
        let df = format!("FROM rust\nARG NOEVIA_RS_REF={a}\nARG NOEVIA_RS_SHA256=old\nRUN x\n");
        let want = format!("FROM rust\nARG NOEVIA_RS_REF={b}\nARG NOEVIA_RS_SHA256={s}\nRUN x\n");
        assert_eq!(rewrite_pins(df.as_bytes(), &b, &s), Some(want.into_bytes()));
        assert_eq!(rewrite_pins(df.as_bytes(), &a, &s), None);
        assert_eq!(rewrite_pins(b"FROM rust\n", &b, &s), None);
        assert_eq!(
            rewrite_pins(b"ARG NOEVIA_RS_REF=\nARG NOEVIA_RS_REF=x", &b, &s),
            None
        );
        let no_nl = format!("ARG NOEVIA_RS_REF={a}");
        assert_eq!(
            rewrite_pins(no_nl.as_bytes(), &b, &s),
            Some(format!("ARG NOEVIA_RS_REF={b}").into_bytes())
        );
    }

    #[test]
    fn notice_and_lock() {
        assert_eq!(notice(&[], "x"), None);
        assert_eq!(
            notice(&["ocr", "laya"], "r"),
            Some("::notice::the Services pin lags noevia-rs main (Dockerfiles of ocr laya pin another rs ref than r): assembled as if a pin-only Services pull request had landed".into())
        );
        let p = |s: &str, u: &str| Pin {
            sha: s.into(),
            sum: u.into(),
        };
        assert_eq!(
            lock_text(&p("r", "1"), &p("w", "2"), &p("c", "3"), &p("s", "4")),
            "NOEVIA_RS_REF=r\nNOEVIA_RS_SHA256=1\nNOEVIA_WEB_REF=w\nNOEVIA_WEB_SHA256=2\nNOEVIA_CORE_REF=c\nNOEVIA_CORE_SHA256=3\nNOEVIA_SERVICES_REF=s\nNOEVIA_SERVICES_SHA256=4\n"
        );
    }

    #[test]
    fn args() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let h = rep('a', 40);
        let got = parse_args(&v(&["--rs", h.as_str(), "out1", "out2"]));
        assert_eq!(
            got.as_ref().map(|a| (a.rs.clone(), a.out.clone())),
            Ok((Some(h.clone()), Some("out2".into())))
        );
        assert!(parse_args(&v(&["--rs"])).is_err());
        assert!(parse_args(&v(&["-x"])).is_err());
        assert!(parse_args(&v(&["--core", "abc"])).is_err());
        assert_eq!(parse_args(&v(&["--web", ""])).map(|a| a.web), Ok(None));
    }

    #[test]
    fn sha256_of_a_file() {
        let Ok(d) = tempfile::tempdir() else { return };
        let p = d.path().join("f");
        std::fs::write(&p, b"abc").ok();
        assert_eq!(
            sha256_file(&p).ok().as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        assert!(sha256_file(&d.path().join("missing")).is_err());
    }
}
