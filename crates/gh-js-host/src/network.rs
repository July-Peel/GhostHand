//! Constrained script outbound HTTP policy: per-hop redirect validation, destination allowlist,
//! loopback/metadata blocking, and production log redaction (Stage 4 M01).

use std::net::{IpAddr, Ipv6Addr};

use thiserror::Error;
use url::Url;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ScriptNetworkError {
    #[error("invalid script request URL")]
    InvalidUrl,
    #[error("unsupported URL scheme `{0}` (only http/https allowed)")]
    UnsupportedScheme(String),
    #[error("destination host `{0}` is blocked by script network policy")]
    DestinationBlocked(String),
    #[error("redirect limit exceeded (max {0} hops)")]
    TooManyRedirects(usize),
}

#[derive(Debug, Clone, Default)]
pub struct ScriptNetworkPolicy {
    pub allowed_hosts: Vec<String>,
    pub max_redirects: usize,
    pub proxy_url: Option<String>,
}

impl ScriptNetworkPolicy {
    pub fn validate_url(&self, raw: &str) -> Result<Url, ScriptNetworkError> {
        let parsed = Url::parse(raw).map_err(|_| ScriptNetworkError::InvalidUrl)?;
        let scheme = parsed.scheme();
        if scheme != "http" && scheme != "https" {
            return Err(ScriptNetworkError::UnsupportedScheme(scheme.to_owned()));
        }
        let host = parsed
            .host_str()
            .ok_or(ScriptNetworkError::InvalidUrl)?
            .to_ascii_lowercase();

        if is_blocked_host(&host) {
            return Err(ScriptNetworkError::DestinationBlocked(host));
        }

        if !self.allowed_hosts.is_empty() {
            let permitted = self.allowed_hosts.iter().any(|allowed| {
                let a = allowed.trim().to_ascii_lowercase();
                !a.is_empty() && (host == a || host.ends_with(&format!(".{a}")))
            });
            if !permitted {
                return Err(ScriptNetworkError::DestinationBlocked(host));
            }
        }
        Ok(parsed)
    }
}

pub fn is_blocked_host(host: &str) -> bool {
    if host == "localhost"
        || host.ends_with(".localhost")
        || host == "metadata.google.internal"
        || host == "metadata"
    {
        return true;
    }
    let trimmed = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return is_blocked_ip(ip);
    }
    false
}

pub fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || is_v6_link_local(v6)
                || is_v6_unique_local(v6)
                || v6 == "fd00:ec2::254".parse::<Ipv6Addr>().unwrap()
        }
    }
}

fn is_v6_link_local(v6: Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xffc0) == 0xfe80
}

fn is_v6_unique_local(v6: Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xfe00) == 0xfc00
}

/// Strip query strings, credentials, and fragments before writing any URL to production logs.
pub fn redact_url_for_log(raw: &str) -> String {
    match Url::parse(raw) {
        Ok(mut u) => {
            let _ = u.set_username("");
            let _ = u.set_password(None);
            u.set_query(None);
            u.set_fragment(None);
            u.to_string()
        }
        Err(_) => "<invalid-url>".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_metadata_and_loopback_and_redacts_query_tokens() {
        let policy = ScriptNetworkPolicy {
            allowed_hosts: vec![],
            max_redirects: 5,
            proxy_url: None,
        };
        assert!(policy.validate_url("http://127.0.0.1:8080/api").is_err());
        assert!(policy.validate_url("http://169.254.169.254/latest/meta-data").is_err());
        assert!(policy.validate_url("file:///etc/passwd").is_err());
        assert!(policy.validate_url("https://music.example/api?token=secret").is_ok());
        assert_eq!(
            redact_url_for_log("https://user:pass@music.example/track?token=abc&sig=123#frag"),
            "https://music.example/track"
        );
    }
}
