#![forbid(unsafe_code)]
mod health;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // `healthcheck [URL]` is the image HEALTHCHECK probe; any other start serves as before.
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if let Some(code) = health::dispatch(&args, &mut std::io::stderr()) {
        std::process::exit(code);
    }
    serve()
}

#[tokio::main]
async fn serve() -> Result<(), Box<dyn std::error::Error>> {
    // The 2026-12-01 rename: each setting is read under its NOEVIA_SYSTEM_ONE_* name first.
    if let Some(line) = env_compat::startup_line(
        "system-one",
        &env_compat::still_old(|k| env_compat::has_value(std::env::var_os(k).as_deref())),
    ) {
        eprintln!("{line}");
    }
    match env_compat::var_os("NOEVIA_LAYA_IMPL").map(|v| v.into_string()) {
        Some(Ok(value)) if value == "rust" => {}
        None => {}
        Some(Err(_)) => {
            return Err("NOEVIA_LAYA_IMPL must be UTF-8 rust".into());
        }
        _ => return Err("NOEVIA_LAYA_IMPL must be rust when set".into()),
    }
    if !cfg!(feature = "native-laya") {
        return Err("native-laya feature required".into());
    }
    let config = sensitivity_service::Config::production();
    // Install shutdown handlers before the90-second engine startup.
    // Cancelling Pool::start drops its owned process-group guards.
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let pool = tokio::select! {
        result=sensitivity_service::Pool::start(config)=>result?,
        _=terminate.recv()=>return Ok(()),
        _=tokio::signal::ctrl_c()=>return Ok(()),
    };
    let listener = match tokio::net::TcpListener::bind(("0.0.0.0", 8040)).await {
        Ok(listener) => listener,
        Err(error) => {
            pool.stop().await;
            return Err(error.into());
        }
    };
    sensitivity_service::serve_with_shutdown(listener, pool, async move {
        tokio::select! { _=terminate.recv()=>(), _=tokio::signal::ctrl_c()=>() }
    })
    .await?;
    Ok(())
}
