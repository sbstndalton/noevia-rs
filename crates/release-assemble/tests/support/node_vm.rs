//! The shell's node:vm evaluation of a Core marker export (assemble-release.sh's ten `*_core_version` copies),
//! kept for the tests only as the oracle: the library starts no node (noevia#2836).
#![allow(dead_code)]

use release_assemble::core_marker::Eval;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The evaluation the ten shell copies share, with the export name as `process.argv[2]`. It prints one line
/// `KIND` (`T` the evaluation threw, `U` undefined, `N` not a string, `S` a string) and, for `S`, the value
/// after it. The wrapper text inside `runInNewContext` is the script's, character for character, except the
/// export name.
pub const EVAL_JS: &str = r#"
    const fs = require("node:fs"), vm = require("node:vm");
    const src = fs.readFileSync(process.argv[1], "utf8");
    const name = process.argv[2];
    if (!/^[A-Z_][A-Z0-9_]*$/.test(name)) process.exit(3);
    let value;
    try {
      // Invocation and export access both run inside the timed evaluation.
      value = vm.runInNewContext(
        "(function () {" +
        "  const stub = new Proxy(function () {}, { get: () => stub, apply: () => stub, construct: () => stub });" +
        "  const module = { exports: {} };" +
        "  (function (require, module, exports) {" + src + "\n})(() => stub, module, module.exports);" +
        "  const v = module.exports." + name + ";" +
        "  return v === undefined ? undefined : typeof v === \"string\" ? v : null;" +
        "})()", {}, { timeout: 2000 });
    } catch { process.stdout.write("T\n"); process.exit(0); }
    if (value === undefined) { process.stdout.write("U\n"); process.exit(0); }
    if (typeof value !== "string") { process.stdout.write("N\n"); process.exit(0); }
    process.stdout.write("S\n" + value);
"#;

/// Parses the stdout of [`EVAL_JS`] (exit status 0 only).
pub fn parse_eval(stdout: &[u8]) -> Eval {
    let text = String::from_utf8_lossy(stdout);
    match text.split_once('\n') {
        Some(("T", "")) => Eval::Threw,
        Some(("U", "")) => Eval::Undefined,
        Some(("N", "")) => Eval::NotString,
        Some(("S", v)) => Eval::Str(v.to_string()),
        _ => Eval::Failed,
    }
}

/// The shell's whole-run limit: `timeout -k 2 10 node …`.
pub const RUN_LIMIT: Duration = Duration::from_secs(10);

/// Runs [`EVAL_JS`] with `node` on `file` for `export` under [`RUN_LIMIT`].
pub fn evaluate(file: &Path, export: &str) -> Eval {
    evaluate_with("node", file, export, RUN_LIMIT)
}

/// [`evaluate`] with a chosen node binary and limit (tests).
pub fn evaluate_with(node: &str, file: &Path, export: &str, limit: Duration) -> Eval {
    let child = Command::new(node)
        .arg("-e")
        .arg(EVAL_JS)
        .arg(file)
        .arg(export)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else {
        return Eval::Failed;
    };
    let Some(mut out) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Eval::Failed;
    };
    // The output is a few bytes; read it on a thread so a stuck child cannot block past the limit.
    // The reader sends its bytes on a channel so a descendant holding stdout open cannot block past the
    // limit (noevia#2836 item 3).
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = out.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let stdout = rx.recv_timeout(Duration::from_secs(2)).unwrap_or_default();
    match status {
        Some(s) if s.success() => parse_eval(&stdout),
        _ => Eval::Failed,
    }
}

