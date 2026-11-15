//! The docling image's health probe without Python: what its `HEALTHCHECK` asks of
//! `python -c "import urllib.request; urllib.request.urlopen('http://127.0.0.1:8031/health', timeout=5)"`.
//! The urlopen semantics live in the shared `urlopen-probe` crate (the Laya launcher uses the same
//! code); this module keeps the docling URL and timeout.
use std::time::Duration;

pub use urlopen_probe::{probe, Unhealthy};

pub const DEFAULT_PORT: u16 = 8031;
pub const TIMEOUT: Duration = Duration::from_secs(5);

/// The URL the image probes: `DOCLING_PORT` as the server reads it (unset = 8031), so a container
/// started on another port is probed where it listens (the reference always probed 8031).
pub fn default_url(port: Option<&str>) -> Result<String, Unhealthy> {
    let port = match port {
        None => DEFAULT_PORT,
        Some(value) => value
            .parse::<u16>()
            .map_err(|_| Unhealthy::Url(format!("DOCLING_PORT={value}")))?,
    };
    Ok(format!("http://127.0.0.1:{port}/health"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn default_url_follows_the_server_port() {
        assert_eq!(default_url(None).unwrap(), "http://127.0.0.1:8031/health");
        assert_eq!(
            default_url(Some("9000")).unwrap(),
            "http://127.0.0.1:9000/health"
        );
        assert!(default_url(Some("nine")).is_err());
        assert!(default_url(Some("70000")).is_err());
    }
}
