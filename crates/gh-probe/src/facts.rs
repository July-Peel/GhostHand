//! Platform-independent host static facts, periodic resource sample DTOs, and collector trait
//! (Stage 4 C03.4).

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum HostCollectError {
    #[error("host metrics unavailable on this platform or permission denied: {0}")]
    Unavailable(String),
    #[error("host metrics collection timed out")]
    Timeout,
    #[error("io error: {0}")]
    Io(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostFacts {
    pub counter_epoch: String,
    pub hostname: Option<String>,
    pub os: Option<String>,
    pub arch: Option<String>,
    pub cpu_cores: Option<u32>,
    pub mem_total_bytes: Option<u64>,
    pub disk_total_bytes: Option<u64>,
}

/// Raw host resource reading before rate differencing.
/// Missing or unreadable fields MUST remain `None` (never fabricated as 0).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RawHostReading {
    pub counter_epoch: String,
    pub cpu_busy_ticks: Option<u64>,
    pub cpu_total_ticks: Option<u64>,
    pub mem_used_bytes: Option<u64>,
    pub mem_total_bytes: Option<u64>,
    pub disk_used_bytes: Option<u64>,
    pub disk_total_bytes: Option<u64>,
    pub rx_total_bytes: Option<u64>,
    pub tx_total_bytes: Option<u64>,
    pub uptime_s: Option<u64>,
    pub last_error: Option<String>,
}

/// Unified host collector contract implemented per OS (`linux`, `windows`, `android`).
pub trait HostCollector: Send + Sync {
    fn facts(&self) -> Result<HostFacts, HostCollectError>;
    fn sample(&self) -> Result<RawHostReading, HostCollectError>;
    fn stop(&self) {}
}
