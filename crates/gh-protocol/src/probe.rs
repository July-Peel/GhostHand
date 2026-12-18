//! GhostHand 2.0 Probe wire contracts (`probe.configure`, `probe.applied`,
//! `probe.tcp_result`, `probe.facts`, `probe.sample`) and HTTP/SSE DTOs.

use serde::{Deserialize, Serialize};

pub const PROBE_PROTOCOL_V1: u32 = 1;
pub const PROBE_FIELD_TCPING_V1: &str = "tcping_v1";
pub const PROBE_FIELD_HOST_V1: &str = "host_v1";

/// Configured IP address family preference for a TCPing target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProbeFamily {
    Auto,
    Ipv4,
    Ipv6,
}

/// Actual resolved IP address family used for a single TCPing attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProbeActualFamily {
    Ipv4,
    Ipv6,
    Unknown,
}

/// Explicit outcome classification for a single TCPing measurement (Stage 1 §4.4).
/// Never conflates errors into negative latencies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TcpOutcome {
    Ok,
    Timeout,
    Refused,
    ConnectError,
    DnsError,
    LocalError,
}

impl TcpOutcome {
    /// Returns true if this outcome counts toward the TCP connection sample denominator `N`.
    /// (`ok`, `timeout`, `refused`, `connect_error`). `dns_error` and `local_error` are excluded.
    pub fn counts_in_connection_n(self) -> bool {
        matches!(
            self,
            Self::Ok | Self::Timeout | Self::Refused | Self::ConnectError
        )
    }

    /// Returns true if this outcome represents an abnormal/unhealthy check.
    pub fn is_abnormal(self) -> bool {
        self != Self::Ok
    }
}

/// Probe operational status exposed in `GET /api/devices` and `GET /api/devices/{id}/probe`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeStatus {
    Unsupported,
    Disabled,
    Pending,
    Running,
    Stale,
    Error,
}

/// Single TCPing target specification dispatched inside `probe.configure`.
/// Note: human-readable `label` stays on the controller and is not sent to Core.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeTargetSpec {
    #[serde(rename = "target_id")]
    pub target_id: String,
    #[serde(rename = "host")]
    pub host: String,
    #[serde(rename = "port")]
    pub port: u16,
    #[serde(rename = "family")]
    pub family: ProbeFamily,
    #[serde(rename = "interval_ms")]
    pub interval_ms: u32,
    #[serde(rename = "timeout_ms")]
    pub timeout_ms: u32,
}

/// Server -> Core full snapshot configuration (`type = "probe.configure"`, `seq = 0`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeConfigurePayload {
    #[serde(rename = "revision")]
    pub revision: u64,
    #[serde(rename = "enabled")]
    pub enabled: bool,
    #[serde(rename = "lease_ms")]
    pub lease_ms: u64,
    #[serde(rename = "host_enabled")]
    pub host_enabled: bool,
    #[serde(rename = "period_ms")]
    pub period_ms: u32,
    #[serde(rename = "targets")]
    pub targets: Vec<ProbeTargetSpec>,
}

/// Per-target acknowledgement inside `probe.applied`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeTargetApplied {
    #[serde(rename = "target_id")]
    pub target_id: String,
    #[serde(rename = "effective_interval_ms")]
    pub effective_interval_ms: u32,
    #[serde(rename = "error_code")]
    pub error_code: Option<String>,
}

/// Core -> Server acknowledgement (`type = "probe.applied"`, `seq = 0`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeAppliedPayload {
    #[serde(rename = "revision")]
    pub revision: u64,
    #[serde(rename = "running")]
    pub running: bool,
    #[serde(rename = "host_running")]
    pub host_running: bool,
    #[serde(rename = "targets")]
    pub targets: Vec<ProbeTargetApplied>,
    #[serde(rename = "error_code")]
    pub error_code: Option<String>,
}

/// Core -> Server single TCPing attempt result (`type = "probe.tcp_result"`, `seq = 0`).
/// Target ownership and device identity are bound strictly to the authenticated WSS connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeTcpResultPayload {
    #[serde(rename = "target_id")]
    pub target_id: String,
    #[serde(rename = "revision")]
    pub revision: u64,
    #[serde(rename = "sample_no")]
    pub sample_no: u64,
    #[serde(rename = "sampled_at")]
    pub sampled_at: i64,
    #[serde(rename = "outcome")]
    pub outcome: TcpOutcome,
    #[serde(rename = "latency_us")]
    pub latency_us: Option<u64>,
    #[serde(rename = "dns_us")]
    pub dns_us: Option<u64>,
    #[serde(rename = "family")]
    pub family: ProbeActualFamily,
    #[serde(rename = "effective_interval_ms")]
    pub effective_interval_ms: u32,
}

impl ProbeTcpResultPayload {
    /// Validate invariant: `latency_us` MUST be `Some` iff `outcome == TcpOutcome::Ok`.
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.target_id.trim().is_empty() {
            return Err("target_id must not be empty");
        }
        if self.sample_no == 0 {
            return Err("sample_no must start at 1");
        }
        if self.effective_interval_ms < 5_000 || self.effective_interval_ms > 3_600_000 {
            return Err("effective_interval_ms out of bounds [5000, 3600000]");
        }
        match (self.outcome, self.latency_us) {
            (TcpOutcome::Ok, Some(_)) => Ok(()),
            (TcpOutcome::Ok, None) => Err("ok outcome must carry latency_us"),
            (_, Some(_)) => Err("non-ok outcome must have latency_us=null"),
            (_, None) => Ok(()),
        }
    }
}

/// Core -> Server static host facts (`type = "probe.facts"`, `seq = 0`, optional host_enabled only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeFactsPayload {
    #[serde(rename = "revision")]
    pub revision: u64,
    #[serde(rename = "counter_epoch")]
    pub counter_epoch: String,
    #[serde(rename = "hostname", default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(rename = "os", default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(rename = "arch", default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    #[serde(rename = "cpu_cores", default, skip_serializing_if = "Option::is_none")]
    pub cpu_cores: Option<u32>,
    #[serde(rename = "mem_total_bytes", default, skip_serializing_if = "Option::is_none")]
    pub mem_total_bytes: Option<u64>,
    #[serde(rename = "disk_total_bytes", default, skip_serializing_if = "Option::is_none")]
    pub disk_total_bytes: Option<u64>,
}

/// Core -> Server optional host resource sample (`type = "probe.sample"`, `seq = 0`).
/// Rates are bit/s (`bps`), cumulative counters are bytes (`u64` on WSS; decimal string on HTTP API).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProbeHostSamplePayload {
    #[serde(rename = "revision")]
    pub revision: u64,
    #[serde(rename = "sample_no")]
    pub sample_no: u64,
    #[serde(rename = "sampled_at")]
    pub sampled_at: i64,
    #[serde(rename = "period_ms")]
    pub period_ms: u32,
    #[serde(rename = "counter_epoch")]
    pub counter_epoch: String,
    #[serde(rename = "cpu_pct", default, skip_serializing_if = "Option::is_none")]
    pub cpu_pct: Option<f64>,
    #[serde(rename = "mem_used_bytes", default, skip_serializing_if = "Option::is_none")]
    pub mem_used_bytes: Option<u64>,
    #[serde(rename = "mem_total_bytes", default, skip_serializing_if = "Option::is_none")]
    pub mem_total_bytes: Option<u64>,
    #[serde(rename = "disk_used_bytes", default, skip_serializing_if = "Option::is_none")]
    pub disk_used_bytes: Option<u64>,
    #[serde(rename = "disk_total_bytes", default, skip_serializing_if = "Option::is_none")]
    pub disk_total_bytes: Option<u64>,
    #[serde(rename = "rx_total_bytes", default, skip_serializing_if = "Option::is_none")]
    pub rx_total_bytes: Option<u64>,
    #[serde(rename = "tx_total_bytes", default, skip_serializing_if = "Option::is_none")]
    pub tx_total_bytes: Option<u64>,
    #[serde(rename = "rx_bps", default, skip_serializing_if = "Option::is_none")]
    pub rx_bps: Option<u64>,
    #[serde(rename = "tx_bps", default, skip_serializing_if = "Option::is_none")]
    pub tx_bps: Option<u64>,
    #[serde(rename = "uptime_s", default, skip_serializing_if = "Option::is_none")]
    pub uptime_s: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage1_spec_probe_samples_roundtrip() {
        let configure_raw = r#"{"revision":7,"enabled":true,"lease_ms":900000,"host_enabled":false,"period_ms":15000,"targets":[{"target_id":"t1","host":"service.example","port":443,"family":"ipv4","interval_ms":15000,"timeout_ms":2000}]}"#;
        let cfg: ProbeConfigurePayload = serde_json::from_str(configure_raw).unwrap();
        assert_eq!(cfg.revision, 7);
        assert_eq!(cfg.targets.len(), 1);
        assert_eq!(cfg.targets[0].port, 443);

        let applied_raw = r#"{"revision":7,"running":true,"host_running":false,"targets":[{"target_id":"t1","effective_interval_ms":15000,"error_code":null}],"error_code":null}"#;
        let applied: ProbeAppliedPayload = serde_json::from_str(applied_raw).unwrap();
        assert!(applied.running);
        assert!(applied.targets[0].error_code.is_none());

        let ok_raw = r#"{"target_id":"t1","revision":7,"sample_no":1,"sampled_at":1800000000000,"outcome":"ok","latency_us":23400,"dns_us":2500,"family":"ipv4","effective_interval_ms":15000}"#;
        let ok_sample: ProbeTcpResultPayload = serde_json::from_str(ok_raw).unwrap();
        assert!(ok_sample.validate().is_ok());

        let timeout_raw = r#"{"target_id":"t1","revision":7,"sample_no":2,"sampled_at":1800000015000,"outcome":"timeout","latency_us":null,"dns_us":2200,"family":"ipv4","effective_interval_ms":15000}"#;
        let timeout_sample: ProbeTcpResultPayload = serde_json::from_str(timeout_raw).unwrap();
        assert!(timeout_sample.validate().is_ok());
    }

    #[test]
    fn tcp_result_validation_rejects_inconsistent_latency() {
        let mut sample = ProbeTcpResultPayload {
            target_id: "t1".into(),
            revision: 7,
            sample_no: 1,
            sampled_at: 1_800_000_000_000,
            outcome: TcpOutcome::Timeout,
            latency_us: Some(2000),
            dns_us: None,
            family: ProbeActualFamily::Ipv4,
            effective_interval_ms: 15_000,
        };
        assert!(sample.validate().is_err());
        sample.outcome = TcpOutcome::Ok;
        sample.latency_us = None;
        assert!(sample.validate().is_err());
    }
}
