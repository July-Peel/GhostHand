//! Environment-variable configuration compatible with Go `backend/cmd/server/main.go`.

use std::env;
use std::path::PathBuf;

use thiserror::Error;
use url::Url;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("GH_PUBLIC_URL must be a valid HTTP or HTTPS origin (no path/query/credentials)")]
    InvalidPublicUrl,
    #[error("GH_TLS_FINGERPRINT must be a 64-char hex SHA-256 fingerprint for an HTTPS origin")]
    InvalidTlsFingerprint,
    #[error("invalid IP address in {0}")]
    InvalidAddress(&'static str),
    #[error("GH_MCP_HTTP_IPS requires private or loopback IPs distinct from GH_TRUSTED_PROXIES")]
    InvalidMcpPeer,
    #[error("configure exactly one bootstrap password source and check file permissions")]
    PasswordSource,
    #[error("invalid boolean environment variable `{name}`: `{value}`")]
    InvalidBool { name: &'static str, value: String },
}

#[derive(Clone)]
pub struct ServerConfig {
    pub listen_addr: String,
    pub public_origin: String,
    pub secure_origin: bool,
    pub data_dir: PathBuf,
    pub themes_dir: PathBuf,
    pub force_default_theme: bool,
    pub web_dir: Option<PathBuf>,
    pub trusted_proxies: Vec<std::net::IpAddr>,
    pub mcp_http_ips: Vec<std::net::IpAddr>,
    pub admin_ips: Vec<std::net::IpAddr>,
    pub password_blocklist: Option<PathBuf>,
    pub admin_password: String,
    pub tls_fingerprint: String,
    pub demo_devices: bool,
    pub behind_cloudflare: bool,
    pub node_key_env: Option<String>,
    /// Allowed probe destination CIDR/host policy override (empty = default public-safe policy).
    pub probe_allow_private: bool,
    pub read_only_verify: bool,
}

impl ServerConfig {
    pub fn from_env() -> Result<Self, ConfigError> {
        let raw_addr = env_or("GH_ADDR", "0.0.0.0:8080");
        let listen_addr = if raw_addr.starts_with(':') {
            format!("0.0.0.0{raw_addr}")
        } else {
            raw_addr
        };

        let (public_origin, secure_origin) = parse_public_origin(&env_or("GH_PUBLIC_URL", ""))?;
        let data_dir = PathBuf::from(env_or("GH_DATA_DIR", "data"));
        let themes_dir = env::var("GH_THEMES_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| data_dir.join("themes"));
        let force_default_theme = parse_bool_env("GH_FORCE_DEFAULT_THEME", false)?;
        let web_dir = env::var("GH_WEB_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        let mut admin_password = env_or("GH_ADMIN_PASSWORD", "");
        let file = env_or("GH_ADMIN_PASSWORD_FILE", "");
        if !file.is_empty() {
            if !admin_password.is_empty() {
                return Err(ConfigError::PasswordSource);
            }
            admin_password = std::fs::read_to_string(file)
                .map_err(|_| ConfigError::PasswordSource)?
                .trim_end_matches(['\r', '\n'])
                .to_owned();
        }
        let demo_devices = parse_bool_env("GH_DEMO_DEVICES", true)?;
        let behind_cloudflare = parse_bool_env("GH_BEHIND_CLOUDFLARE", false)?;
        let probe_allow_private = parse_bool_env("GH_PROBE_ALLOW_PRIVATE", false)?;
        let node_key_env = env::var("GH_NODE_KEY")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());

        let fingerprint = env_or("GH_TLS_FINGERPRINT", "")
            .trim()
            .replace(':', "")
            .to_ascii_lowercase();
        if !fingerprint.is_empty() {
            let valid_hex = fingerprint.len() == 64 && hex::decode(&fingerprint).is_ok();
            if !valid_hex || (!public_origin.is_empty() && !secure_origin) {
                return Err(ConfigError::InvalidTlsFingerprint);
            }
        }

        let trusted_proxies = ip_list("GH_TRUSTED_PROXIES")?;
        let mcp_http_ips = ip_list("GH_MCP_HTTP_IPS")?;
        validate_mcp_peers(&mcp_http_ips, &trusted_proxies)?;
        Ok(Self {
            listen_addr,
            public_origin,
            secure_origin,
            data_dir,
            themes_dir,
            force_default_theme,
            web_dir,
            trusted_proxies,
            mcp_http_ips,
            admin_ips: ip_list("GH_ADMIN_IPS")?,
            password_blocklist: env::var_os("GH_PASSWORD_BLOCKLIST_FILE")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            admin_password,
            tls_fingerprint: fingerprint,
            demo_devices,
            behind_cloudflare,
            node_key_env,
            probe_allow_private,
            read_only_verify: false,
        })
    }

    /// Construct a deterministic test config rooted at `data_dir`.
    pub fn for_test(data_dir: PathBuf) -> Self {
        let themes_dir = data_dir.join("themes");
        Self {
            listen_addr: "127.0.0.1:0".to_owned(),
            public_origin: String::new(),
            secure_origin: false,
            data_dir,
            themes_dir,
            force_default_theme: false,
            web_dir: None,
            trusted_proxies: vec![],
            mcp_http_ips: vec![],
            admin_ips: vec![],
            password_blocklist: None,
            admin_password: "Test-admin-password-123!".to_owned(),
            tls_fingerprint: String::new(),
            demo_devices: false,
            behind_cloudflare: false,
            node_key_env: Some("test-fixed-node-key-0123456789".to_owned()),
            probe_allow_private: true,
            read_only_verify: false,
        }
    }
}

fn validate_mcp_peers(
    peers: &[std::net::IpAddr],
    proxies: &[std::net::IpAddr],
) -> Result<(), ConfigError> {
    for ip in peers {
        let private = match ip {
            std::net::IpAddr::V4(v4) => v4.is_private(),
            std::net::IpAddr::V6(v6) => v6.is_unique_local(),
        };
        if proxies.contains(ip) || !(private || ip.is_loopback()) {
            return Err(ConfigError::InvalidMcpPeer);
        }
    }
    Ok(())
}

fn ip_list(name: &'static str) -> Result<Vec<std::net::IpAddr>, ConfigError> {
    env_or(name, "")
        .split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(|v| {
            v.parse::<std::net::IpAddr>()
                .map(|ip| ip.to_canonical())
                .map_err(|_| ConfigError::InvalidAddress(name))
        })
        .collect()
}

fn env_or(key: &str, default: &str) -> String {
    env::var(key)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_owned())
}

fn parse_bool_env(name: &'static str, default: bool) -> Result<bool, ConfigError> {
    match env::var(name) {
        Ok(raw) if !raw.trim().is_empty() => match raw.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Ok(true),
            "0" | "false" | "no" | "off" => Ok(false),
            _ => Err(ConfigError::InvalidBool { name, value: raw }),
        },
        _ => Ok(default),
    }
}

pub fn parse_public_origin(raw: &str) -> Result<(String, bool), ConfigError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok((String::new(), false));
    }
    let parsed = Url::parse(trimmed).map_err(|_| ConfigError::InvalidPublicUrl)?;
    let scheme = parsed.scheme();
    if (scheme != "http" && scheme != "https")
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || (parsed.path() != "" && parsed.path() != "/")
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(ConfigError::InvalidPublicUrl);
    }
    let host = parsed.host_str().unwrap().to_ascii_lowercase();
    let origin = match parsed.port() {
        Some(p) => format!("{scheme}://{host}:{p}"),
        None => format!("{scheme}://{host}"),
    };
    Ok((origin, scheme == "https"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_http_peers_are_private_and_separate_from_proxies() {
        let proxies = ["10.66.0.1".parse().unwrap()];
        for addr in [
            "127.0.0.1",
            "::1",
            "10.66.0.3",
            "172.20.0.2",
            "192.168.1.1",
            "fd00::2",
        ] {
            assert!(validate_mcp_peers(&[addr.parse().unwrap()], &proxies).is_ok());
        }
        for addr in ["0.0.0.0", "::", "10.66.0.1", "203.0.113.1", "2001:db8::1"] {
            assert!(validate_mcp_peers(&[addr.parse().unwrap()], &proxies).is_err());
        }
    }
}
