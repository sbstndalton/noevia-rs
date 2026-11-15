//! `release-idle-jobs [--state-root DIR] [--cap N]`: the Coding-job release idle gate (see the
//! library). Arguments and `UI_DATA_DIR` are read as Node decodes them (UTF-8, bad bytes U+FFFD).

use std::io::Write;

fn main() {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let outcome = release_idle_jobs::gate(&args, &release_idle_jobs::Env::from_process());
    if let Some(line) = &outcome.stdout {
        let mut out = std::io::stdout().lock();
        if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
            std::process::exit(3);
        }
    }
    if let Some(text) = &outcome.stderr {
        let _ = writeln!(std::io::stderr(), "{text}");
    }
    std::process::exit(outcome.code);
}
