//! The gateway switch and the upstream address.
//!
//! The switch defaults OFF. Only the exact value `1` turns it on, so a typo, an empty value or
//! `true` leaves it off. The upstream host is not configurable: Hermes is reached on IPv4
//! loopback only, and only the port can change.

/// Environment variable that turns the gateway on (`1`) for a process that mounts it.
pub const SWITCH_ENV: &str = "NOEVIA_HERMES_GATEWAY";

/// The Phase 0 port Hermes's API server listened on (`API_SERVER_PORT`).
pub const DEFAULT_UPSTREAM_PORT: u16 = 18742;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Switch {
    #[default]
    Off,
    On,
}

impl Switch {
    /// `Some("1")` is on; anything else, including unset, is off.
    pub fn from_env_value(value: Option<&str>) -> Switch {
        match value {
            Some("1") => Switch::On,
            _ => Switch::Off,
        }
    }

    /// Reads [`SWITCH_ENV`] from the process environment.
    pub fn from_env() -> Switch {
        Switch::from_env_value(std::env::var(SWITCH_ENV).ok().as_deref())
    }

    pub fn is_on(self) -> bool {
        self == Switch::On
    }
}

/// Where Hermes listens. The host is fixed to loopback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Upstream {
    port: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigError {
    /// Port 0 cannot be dialled.
    ZeroPort,
}

impl Upstream {
    /// The only host the gateway will ever dial.
    pub const HOST: &'static str = "127.0.0.1";

    pub fn new(port: u16) -> Result<Upstream, ConfigError> {
        if port == 0 {
            return Err(ConfigError::ZeroPort);
        }
        Ok(Upstream { port })
    }

    pub fn port(self) -> u16 {
        self.port
    }

    /// `127.0.0.1:<port>`, for the HTTP client's authority.
    pub fn authority(self) -> String {
        format!("{}:{}", Upstream::HOST, self.port)
    }
}

impl Default for Upstream {
    fn default() -> Upstream {
        Upstream {
            port: DEFAULT_UPSTREAM_PORT,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GatewayConfig {
    pub switch: Switch,
    pub upstream: Upstream,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_defaults_off() {
        assert_eq!(Switch::default(), Switch::Off);
        assert_eq!(GatewayConfig::default().switch, Switch::Off);
    }

    #[test]
    fn only_exact_one_turns_it_on() {
        assert_eq!(Switch::from_env_value(Some("1")), Switch::On);
        for v in [
            None,
            Some(""),
            Some("0"),
            Some("true"),
            Some("on"),
            Some(" 1"),
            Some("1 "),
            Some("yes"),
        ] {
            assert_eq!(Switch::from_env_value(v), Switch::Off, "{v:?}");
        }
    }

    #[test]
    fn upstream_is_loopback_only() {
        assert_eq!(Upstream::default().authority(), "127.0.0.1:18742");
        assert_eq!(Upstream::new(0), Err(ConfigError::ZeroPort));
        assert_eq!(
            Upstream::new(8642).map(Upstream::authority),
            Ok("127.0.0.1:8642".to_string())
        );
    }
}
