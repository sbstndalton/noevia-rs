//! The native verifier's isolated Linux qualification on an owned CI runner: the Rust port of
//! noevia-core `code-sandbox/tests/qualify-native-verifier.cjs`, with the same arguments,
//! gate (`GITHUB_ACTIONS=true`, `NOEVIA_NATIVE_VERIFIER_QUALIFICATION=1`, Linux) and output.
//! Not called by any workflow yet; core CI keeps running the Node script until it is switched.
#![forbid(unsafe_code)]
#[cfg(unix)]
fn main() -> std::process::ExitCode {
    use code_verify_native::qualify;
    let args: Vec<String> = std::env::args().skip(1).collect();
    let gha = std::env::var("GITHUB_ACTIONS").ok();
    let gate = std::env::var("NOEVIA_NATIVE_VERIFIER_QUALIFICATION").ok();
    // CODE_VERIFY_QUALIFY_CLIENT (unset: core's Node client) selects the Rust measured caller.
    let client = std::env::var("CODE_VERIFY_QUALIFY_CLIENT").ok();
    // CODE_VERIFY_QUALIFY_FIXTURE (unset: core's JS synthetic command) selects code-verify-fixture.
    let fixture = std::env::var("CODE_VERIFY_QUALIFY_FIXTURE").ok();
    let result = qualify::prepare(&args, gha.as_deref(), gate.as_deref())
        .and_then(|run| run.with_client(client.as_deref()))
        .and_then(|run| run.with_fixture(fixture.as_deref()))
        .and_then(|run| run.qualify(&mut std::io::stdout()));
    match result {
        Ok(_) => std::process::ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("code-verify-qualify: {why}");
            std::process::ExitCode::FAILURE
        }
    }
}
#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    eprintln!("code-verify-qualify: owned isolated GitHub Linux qualification required");
    std::process::ExitCode::FAILURE
}
