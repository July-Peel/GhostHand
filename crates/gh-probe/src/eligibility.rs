//! Canonical device probe eligibility evaluation (Stage 1 §4.2).
//!
//! Strict evaluation order:
//! 1. Device revoked -> rejected
//! 2. Demo device -> rejected
//! 3. Virtual chat session (`__chat__`) -> rejected
//! 4. Any device with a `device_ssh_credentials` record (direct or relayed SSH) -> rejected
//! 5. Device own negotiated probe capability (`tcping_v1` in protocol_version >= 1)

use gh_protocol::{ProbeStatus, PROBE_FIELD_TCPING_V1};
use serde::{Deserialize, Serialize};

pub const FREE_CHAT_DEVICE_ID: &str = "__chat__";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceProbeSubject {
    pub device_id: String,
    pub revoked: bool,
    pub is_demo: bool,
    pub has_ssh_credentials: bool,
    pub probe_protocol_version: u32,
    pub probe_fields: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EligibilityDeniedReason {
    Revoked,
    DemoDevice,
    VirtualSession,
    SshManaged,
    CapabilityUnknown,
    LegacyAgent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeEligibility {
    Eligible { host_supported: bool },
    Denied(EligibilityDeniedReason),
}

/// Evaluate whether a device is eligible to configure/run TCPing probes.
pub fn evaluate_probe_eligibility(subject: &DeviceProbeSubject) -> ProbeEligibility {
    if subject.revoked {
        return ProbeEligibility::Denied(EligibilityDeniedReason::Revoked);
    }
    if subject.is_demo {
        return ProbeEligibility::Denied(EligibilityDeniedReason::DemoDevice);
    }
    if subject.device_id == FREE_CHAT_DEVICE_ID {
        return ProbeEligibility::Denied(EligibilityDeniedReason::VirtualSession);
    }
    if subject.has_ssh_credentials {
        return ProbeEligibility::Denied(EligibilityDeniedReason::SshManaged);
    }
    if subject.probe_protocol_version == 0 {
        return ProbeEligibility::Denied(EligibilityDeniedReason::CapabilityUnknown);
    }
    if !subject
        .probe_fields
        .iter()
        .any(|f| f == PROBE_FIELD_TCPING_V1)
    {
        return ProbeEligibility::Denied(EligibilityDeniedReason::LegacyAgent);
    }
    let host_supported = subject.probe_fields.iter().any(|f| f == "host_v1");
    ProbeEligibility::Eligible { host_supported }
}

/// Derive high-level `ProbeStatus` and optional diagnostic reason string.
pub fn derive_probe_status(
    eligibility: ProbeEligibility,
    enabled: bool,
    has_enabled_targets: bool,
    host_enabled: bool,
    running: bool,
    stale: bool,
    error_code: Option<&str>,
) -> (ProbeStatus, Option<&'static str>) {
    match eligibility {
        ProbeEligibility::Denied(reason) => {
            let text = match reason {
                EligibilityDeniedReason::Revoked => "revoked",
                EligibilityDeniedReason::DemoDevice => "demo_device",
                EligibilityDeniedReason::VirtualSession => "virtual_session",
                EligibilityDeniedReason::SshManaged => "ssh_unsupported",
                EligibilityDeniedReason::CapabilityUnknown => "capability_unknown",
                EligibilityDeniedReason::LegacyAgent => "legacy_agent",
            };
            (ProbeStatus::Unsupported, Some(text))
        }
        ProbeEligibility::Eligible { .. } => {
            if !enabled {
                return (ProbeStatus::Disabled, None);
            }
            if !has_enabled_targets && !host_enabled {
                return (ProbeStatus::Pending, Some("no_targets"));
            }
            if error_code.is_some() {
                return (ProbeStatus::Error, Some("apply_error"));
            }
            if stale {
                return (ProbeStatus::Stale, Some("stale_data"));
            }
            if running {
                return (ProbeStatus::Running, None);
            }
            (ProbeStatus::Pending, Some("awaiting_sync"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_device_always_denied_even_with_tcping_fields() {
        let subject = DeviceProbeSubject {
            device_id: "dev_ssh_1".into(),
            revoked: false,
            is_demo: false,
            has_ssh_credentials: true,
            probe_protocol_version: 1,
            probe_fields: vec!["tcping_v1".into()],
        };
        assert_eq!(
            evaluate_probe_eligibility(&subject),
            ProbeEligibility::Denied(EligibilityDeniedReason::SshManaged)
        );
    }

    #[test]
    fn enabled_without_targets_is_pending_no_targets() {
        let (status, reason) = derive_probe_status(
            ProbeEligibility::Eligible {
                host_supported: false,
            },
            true,
            false,
            false,
            false,
            false,
            None,
        );
        assert_eq!(status, ProbeStatus::Pending);
        assert_eq!(reason, Some("no_targets"));
    }
}
