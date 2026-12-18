//! TCPing target normalization, parameter bounds, and retirement rules.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use gh_protocol::ProbeFamily;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const MIN_INTERVAL_MS: u32 = 5_000;
pub const MAX_INTERVAL_MS: u32 = 3_600_000;
pub const DEFAULT_INTERVAL_MS: u32 = 15_000;

pub const MIN_TIMEOUT_MS: u32 = 250;
pub const MAX_TIMEOUT_MS: u32 = 10_000;
pub const DEFAULT_TIMEOUT_MS: u32 = 2_000;

pub const MIN_HOST_PERIOD_MS: u32 = 1_000;
pub const MAX_HOST_PERIOD_MS: u32 = 3_600_000;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum TargetValidationError {
    #[error("label must be 1..=80 characters after trimming")]
    InvalidLabel,
    #[error("host must be a valid single hostname or IP literal (1..=253 chars)")]
    InvalidHost,
    #[error("port must be between 1 and 65535")]
    InvalidPort,
    #[error("family `{family:?}` conflicts with IP literal `{host}`")]
    FamilyConflict { host: String, family: ProbeFamily },
    #[error("interval_ms must be within [{MIN_INTERVAL_MS}, {MAX_INTERVAL_MS}]")]
    InvalidInterval,
    #[error("timeout_ms must be within [{MIN_TIMEOUT_MS}, {MAX_TIMEOUT_MS}] and strictly less than interval_ms")]
    InvalidTimeout,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetInput {
    pub label: String,
    pub host: String,
    pub port: u16,
    pub family: ProbeFamily,
    pub interval_ms: u32,
    pub timeout_ms: u32,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedTarget {
    pub label: String,
    pub host: String,
    pub port: u16,
    pub family: ProbeFamily,
    pub interval_ms: u32,
    pub timeout_ms: u32,
    pub enabled: bool,
}

/// Normalize a host string: strip whitespace, strip optional IPv6 brackets, canonicalize IP literals,
/// or lowercase and strip trailing dot for domain names. Rejects URLs, paths, ports, CIDRs, or whitespace.
pub fn normalize_host(raw: &str) -> Result<String, TargetValidationError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(TargetValidationError::InvalidHost);
    }

    // Reject scheme, path, query, fragment, whitespace, CIDR slash, or wildcard.
    if trimmed.contains("://")
        || trimmed.contains('/')
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains('*')
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(TargetValidationError::InvalidHost);
    }

    // Unwrap optional bracketed IPv6 literal (e.g. `[2001:db8::1]`).
    let unbracketed = if trimmed.starts_with('[') && trimmed.ends_with(']') && trimmed.len() > 2 {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    };

    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        return Ok(ip.to_string());
    }

    // Not an IP literal: reject colons (prevents `host:port` mixed into host field).
    if unbracketed.contains(':') || unbracketed.starts_with('[') || unbracketed.ends_with(']') {
        return Err(TargetValidationError::InvalidHost);
    }

    let lowered = unbracketed.trim_end_matches('.').to_ascii_lowercase();
    if lowered.is_empty() || lowered.len() > 253 {
        return Err(TargetValidationError::InvalidHost);
    }

    // Validate DNS labels (ASCII / Punycode labels 1..=63 chars, no leading/trailing hyphen).
    for label in lowered.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(TargetValidationError::InvalidHost);
        }
        if label.starts_with('-') || label.ends_with('-') {
            return Err(TargetValidationError::InvalidHost);
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(TargetValidationError::InvalidHost);
        }
    }

    Ok(lowered)
}

/// Validate and normalize a TCPing target creation/update payload.
pub fn validate_target_input(input: &TargetInput) -> Result<NormalizedTarget, TargetValidationError> {
    let label = input.label.trim().to_owned();
    let label_chars = label.chars().count();
    if label_chars == 0 || label_chars > 80 {
        return Err(TargetValidationError::InvalidLabel);
    }
    if input.port == 0 {
        return Err(TargetValidationError::InvalidPort);
    }
    let host = normalize_host(&input.host)?;

    // Reject impossible family + IP literal combinations.
    if host.parse::<Ipv4Addr>().is_ok() && input.family == ProbeFamily::Ipv6 {
        return Err(TargetValidationError::FamilyConflict {
            host,
            family: input.family,
        });
    }
    if host.parse::<Ipv6Addr>().is_ok() && input.family == ProbeFamily::Ipv4 {
        return Err(TargetValidationError::FamilyConflict {
            host,
            family: input.family,
        });
    }

    if !(MIN_INTERVAL_MS..=MAX_INTERVAL_MS).contains(&input.interval_ms) {
        return Err(TargetValidationError::InvalidInterval);
    }
    if !(MIN_TIMEOUT_MS..=MAX_TIMEOUT_MS).contains(&input.timeout_ms)
        || input.timeout_ms >= input.interval_ms
    {
        return Err(TargetValidationError::InvalidTimeout);
    }

    Ok(NormalizedTarget {
        label,
        host,
        port: input.port,
        family: input.family,
        interval_ms: input.interval_ms,
        timeout_ms: input.timeout_ms,
        enabled: input.enabled,
    })
}

/// Returns true if updating `old` to `new` requires retiring the old `target_id` and allocating
/// a new `target_id` to prevent mixing incompatible measurement series (Stage 1 §4.3).
pub fn requires_target_retirement(old: &NormalizedTarget, new: &NormalizedTarget) -> bool {
    old.host != new.host
        || old.port != new.port
        || old.family != new.family
        || old.timeout_ms != new.timeout_ms
}

/// Format endpoint for UI display (wraps IPv6 literals in brackets: `[2001:db8::1]:443`).
pub fn format_endpoint(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_normalization_and_validation() {
        assert_eq!(normalize_host("Service.Example.").unwrap(), "service.example");
        assert_eq!(normalize_host("[2001:0db8::1]").unwrap(), "2001:db8::1");
        assert!(normalize_host("service.example:443").is_err());
        assert!(normalize_host("10.0.0.0/24").is_err());
        assert!(normalize_host("https://service.example").is_err());
    }

    #[test]
    fn retirement_triggered_by_endpoint_or_timeout_change_not_label_or_interval() {
        let base = NormalizedTarget {
            label: "业务服务".into(),
            host: "service.example".into(),
            port: 443,
            family: ProbeFamily::Ipv4,
            interval_ms: 15_000,
            timeout_ms: 2_000,
            enabled: true,
        };
        let mut renamed = base.clone();
        renamed.label = "主站".into();
        renamed.interval_ms = 30_000;
        assert!(!requires_target_retirement(&base, &renamed));

        let mut changed_port = base.clone();
        changed_port.port = 8443;
        assert!(requires_target_retirement(&base, &changed_port));
    }
}
