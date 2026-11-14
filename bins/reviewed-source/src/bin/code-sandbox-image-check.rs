//! `code-sandbox-image-check capabilities [FILE]`: exit 0 only when FILE (default stdin) is the verifier's
//! capability document the code-sandbox image recipe requires.
//!
//! Every failure prints one line on stderr and exits 1, the reference's exit code.

#![forbid(unsafe_code)]

use reviewed_source::image::capabilities;
use std::io::Read;
use std::process::ExitCode;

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

fn run(args: &[String]) -> Result<(), String> {
    match args {
        [command] if command == "capabilities" => {
            capabilities::check(&read_text(None)?).map_err(|refusal| refusal.to_string())
        }
        [command, path] if command == "capabilities" => {
            capabilities::check(&read_text(Some(path))?).map_err(|refusal| refusal.to_string())
        }
        _ => Err("usage: code-sandbox-image-check capabilities [FILE]".to_string()),
    }
}

fn main() -> ExitCode {
    let args: Result<Vec<String>, _> = std::env::args_os().skip(1).map(|arg| arg.into_string()).collect();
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
