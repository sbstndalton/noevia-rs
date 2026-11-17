//! `noevia-laya healthcheck [URL]`: the Laya image's `HEALTHCHECK` without Python. The production
//! image ran `python -c "import urllib.request; urllib.request.urlopen('http://127.0.0.1:8040/health',timeout=3)"`;
//! this is the same question through the shared urlopen-probe crate (urllib's status, redirect and
//! per-socket-operation timeout rules): exit 0 when urlopen would return, 1 when it would raise
//! (one line on stderr), 2 for a usage error. Only this exact first argument diverts; every other
//! start is unchanged (the launcher ignores its arguments).
use std::{ffi::OsString, io::Write, time::Duration};

/// The reference's URL: the launcher always listens on port 8040.
pub const DEFAULT_URL: &str = "http://127.0.0.1:8040/health";
/// The reference's `timeout=3`, per socket operation as in Python.
pub const TIMEOUT: Duration = Duration::from_secs(3);
pub const USAGE: &str = "usage: noevia-laya [healthcheck [URL]]";

/// The exit code when `args` (without the program name) ask for the probe; None = start as before.
pub fn dispatch(args: &[OsString], stderr: &mut dyn Write) -> Option<i32> {
    let (first, rest) = args.split_first()?;
    if first.to_str() != Some("healthcheck") {
        return None;
    }
    let url = match rest {
        [] => DEFAULT_URL.to_string(),
        [url] => match url.to_str() {
            Some(url) => url.to_string(),
            None => {
                let _ = writeln!(stderr, "{USAGE}");
                return Some(2);
            }
        },
        _ => {
            let _ = writeln!(stderr, "{USAGE}");
            return Some(2);
        }
    };
    match urlopen_probe::probe(&url, TIMEOUT) {
        Ok(_) => Some(0),
        Err(error) => {
            let _ = writeln!(stderr, "noevia-laya healthcheck: {error}");
            Some(1)
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    fn run(args: &[&str]) -> (Option<i32>, String) {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let mut stderr = Vec::new();
        let code = dispatch(&args, &mut stderr);
        (code, String::from_utf8(stderr).unwrap())
    }

    #[test]
    fn only_the_exact_first_argument_diverts() {
        for args in [
            &[][..],
            &["--healthcheck"],
            &["Healthcheck"],
            &["healthcheck "],
            &["serve", "healthcheck"],
            &["--", "healthcheck"],
        ] {
            assert_eq!(run(args), (None, String::new()), "{args:?}");
        }
        let non_utf8 = [OsString::from_vec(vec![0xff])];
        assert_eq!(dispatch(&non_utf8, &mut Vec::new()), None);
    }

    #[test]
    fn usage_errors_exit_2_without_probing() {
        let (code, stderr) = run(&["healthcheck", "http://127.0.0.1:9/a", "extra"]);
        assert_eq!(code, Some(2));
        assert_eq!(stderr, format!("{USAGE}\n"));
        let args = [
            OsString::from("healthcheck"),
            OsString::from_vec(b"http://127.0.0.1:9/\xff".to_vec()),
        ];
        let mut stderr = Vec::new();
        assert_eq!(dispatch(&args, &mut stderr), Some(2));
        assert_eq!(stderr, format!("{USAGE}\n").into_bytes());
    }

    #[test]
    fn unsupported_urls_are_unhealthy_without_a_connection() {
        for url in [
            "https://127.0.0.1:8040/health",
            "ftp://h/",
            "127.0.0.1:8040",
        ] {
            let (code, stderr) = run(&["healthcheck", url]);
            assert_eq!(code, Some(1), "{url}");
            assert_eq!(
                stderr,
                format!("noevia-laya healthcheck: unsupported URL {url}\n")
            );
        }
    }

    #[test]
    fn defaults_are_the_reference_command() {
        let reference = "urllib.request.urlopen('http://127.0.0.1:8040/health',timeout=3)";
        assert!(reference.contains(&format!("'{DEFAULT_URL}'")));
        assert!(reference.contains(&format!("timeout={}", TIMEOUT.as_secs())));
        assert_eq!(TIMEOUT.subsec_nanos(), 0);
    }
}
