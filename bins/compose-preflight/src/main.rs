//! `compose-preflight --config-json FILE|- [--expect-env KEYS_FILE]`: the same arguments, lines and exit
//! codes as `php check.php`.

use std::io::Write;
use std::os::unix::ffi::OsStringExt;

fn main() {
    let args: Vec<Vec<u8>> = std::env::args_os().skip(1).map(OsStringExt::into_vec).collect();
    let outcome = compose_preflight::run(&args, &mut std::io::stdin().lock());
    // A closed stdout or stderr changes nothing about the verdict: the exit code carries it.
    let _ = std::io::stdout().lock().write_all(&outcome.stdout);
    let _ = std::io::stderr().lock().write_all(&outcome.stderr);
    std::process::exit(outcome.code);
}
