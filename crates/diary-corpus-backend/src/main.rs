//! `diary-corpus-backend json-v1`: one leaf request on stdin, one reply on stdout (src/leaf.rs).

use std::io::{Read, Write};

/// The import reads files of up to 64 MiB, about 86 MiB in base64: the Python adapter allows
/// 96 MiB each way (corpus_backend_native.CAPACITY).
const MAX_IN: usize = 96 * 1024 * 1024;
const MAX_OUT: usize = 96 * 1024 * 1024;

fn run() -> Result<(), &'static str> {
    if std::env::args().nth(1).as_deref() != Some("json-v1") {
        return Err("protocol");
    }
    let mut raw = Vec::new();
    std::io::stdin()
        .take(MAX_IN as u64 + 1)
        .read_to_end(&mut raw)
        .map_err(|_| "stdin")?;
    if raw.len() > MAX_IN {
        return Err("capacity");
    }
    let request: serde_json::Value = serde_json::from_slice(&raw).map_err(|_| "json")?;
    let reply = diary_corpus_backend::leaf::handle(&request).map_err(|e| e.0)?;
    let body = serde_json::to_vec(&reply).map_err(|_| "json")?;
    if body.len() > MAX_OUT {
        return Err("capacity");
    }
    std::io::stdout().write_all(&body).map_err(|_| "stdout")
}

fn main() {
    if let Err(reason) = run() {
        eprintln!("unavailable: {reason}");
        std::process::exit(2);
    }
}
