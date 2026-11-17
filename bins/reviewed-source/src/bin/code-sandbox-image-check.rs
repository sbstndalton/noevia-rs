//! Native replacements for the Node one-liners in noevia-core's code-sandbox image (nothing selects them yet):
//!
//!     code-sandbox-image-check capabilities [FILE]
//!         exit 0 only when FILE (default stdin) is the capability document the image recipe requires
//!         of `code-verify-native --capabilities` (the recipe's `node -e` check)
//!     code-sandbox-image-check bridge-wasm [--lock FILE] [--wasm FILE]
//!         the sandbox selector's bridge preflight (`sandbox-bridge-wasm.cjs` `ensure()`): the lock defaults
//!         to /srv/sandbox-bridge.lock; the module to --wasm, else a non-empty SANDBOX_BRIDGE_WASM, else
//!         /srv/wasm/sandbox-bridge.wasm (the loader's own defaults in the image)
//!     code-sandbox-image-check archive <ARCHIVE> <REF> <SHA256> <DESTINATION>
//!         the recipe's source stages without Node: the archive's own sha256 must equal SHA256 (the
//!         `sha256sum -c` step), then the codeload export of noevia-rs at the full commit REF is
//!         validated and written into the fresh DESTINATION (the `tar --strip-components=1` step)
//!
//! Every failure prints one line on stderr and exits 1 (the references' exit code for every failure).

#![forbid(unsafe_code)]

use reviewed_source::image::{archive, capabilities, wasm};
use std::io::Read;
use std::path::Path;
use std::process::ExitCode;

const DEFAULT_LOCK: &str = "/srv/sandbox-bridge.lock";
const DEFAULT_WASM: &str = "/srv/wasm/sandbox-bridge.wasm";
const USAGE: &str = "usage: code-sandbox-image-check capabilities [FILE] | bridge-wasm [--lock FILE] [--wasm FILE] \
                     | archive ARCHIVE REF SHA256 DESTINATION";

fn read_text(path: Option<&str>) -> Result<String, String> {
    let mut bytes = Vec::new();
    let read = match path {
        Some(path) => std::fs::File::open(path).and_then(|mut file| file.read_to_end(&mut bytes)),
        None => std::io::stdin().lock().read_to_end(&mut bytes),
    };
    read.map_err(|_| "capabilities could not be read".to_string())?;
    // Node decodes stdin chunks as UTF-8 with replacement characters.
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn bridge_wasm(args: &[String]) -> Result<(), String> {
    let mut lock = DEFAULT_LOCK.to_string();
    let mut module: Option<String> = None;
    let mut rest = args;
    while let Some((flag, tail)) = rest.split_first() {
        let Some((value, tail)) = tail.split_first() else {
            return Err(USAGE.to_string());
        };
        match flag.as_str() {
            "--lock" => lock.clone_from(value),
            "--wasm" => module = Some(value.clone()),
            _ => return Err(USAGE.to_string()),
        }
        rest = tail;
    }
    // `process.env.SANDBOX_BRIDGE_WASM || DEFAULT_WASM`: an empty value means the default.
    let module = module
        .or_else(|| {
            std::env::var("SANDBOX_BRIDGE_WASM")
                .ok()
                .filter(|v| !v.is_empty())
        })
        .unwrap_or_else(|| DEFAULT_WASM.to_string());
    wasm::preflight(std::fs::read(&lock), std::fs::read(&module))
        .map_err(|reason| reason.to_string())
}

fn run(args: &[String]) -> Result<(), String> {
    match args {
        [command] if command == "capabilities" => {
            capabilities::check(&read_text(None)?).map_err(|refusal| refusal.to_string())
        }
        [command, path] if command == "capabilities" => {
            capabilities::check(&read_text(Some(path))?).map_err(|refusal| refusal.to_string())
        }
        [command, rest @ ..] if command == "bridge-wasm" => bridge_wasm(rest),
        [command, file, reference, sha256, destination] if command == "archive" => {
            archive::extract_pinned(Path::new(file), reference, sha256, Path::new(destination))
                .map_err(|error| error.to_string())
        }
        _ => Err(USAGE.to_string()),
    }
}

fn main() -> ExitCode {
    let args: Result<Vec<String>, _> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.into_string())
        .collect();
    let outcome = match args {
        Ok(args) => run(&args),
        Err(_) => Err("arguments are not UTF-8".to_string()),
    };
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(line) => {
            eprintln!("code-sandbox-image-check: {line}");
            ExitCode::from(1)
        }
    }
}
