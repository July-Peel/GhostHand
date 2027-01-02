//! Monotonic host sample cursor & decimal-string u64 counter delta (Stage 3 §3.5 #2).

use std::collections::HashMap;
use std::sync::RwLock;

use serde::Serialize;

/// Latest host snapshot formatted with decimal strings for u64 cumulative counters (Stage 1 §4.5).
#[derive(Debug, Clone, Serialize)]
pub struct HostSnapshotDto {
    pub revision: u64,
    pub sample_no: u64,
    pub sampled_at: i64,
    pub received_at: i64,
    pub period_ms: u32,
    pub counter_epoch: String,
    pub cpu_pct: Option<f64>,
    pub mem_used_bytes: Option<String>,
    pub mem_total_bytes: Option<String>,
    pub disk_used_bytes: Option<String>,
    pub disk_total_bytes: Option<String>,
    pub rx_total_bytes: Option<String>,
    pub tx_total_bytes: Option<String>,
    pub rx_bps: Option<u64>,
    pub tx_bps: Option<u64>,
    pub uptime_s: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub today_rx_bytes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub today_tx_bytes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub month_rx_bytes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub month_tx_bytes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub traffic_total_rx_bytes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub traffic_total_tx_bytes: Option<String>,
}

#[derive(Debug, Clone)]
pub struct HostCursorState {
    pub conn_gen: u64,
    pub revision: u64,
    pub sample_no: u64,
    pub counter_epoch: String,
    pub rx_total_bytes: Option<u64>,
    pub tx_total_bytes: Option<u64>,
    pub cpu_pct: Option<f64>,
    pub mem_pct: Option<f64>,
    pub seen_at: i64,
    pub period_ms: u32,
}

/// Compute non-negative counter delta respecting epoch changes and counter resets.
/// Hand-check from Stage 3 §3.5: `1000 -> 1600 -> 200 (reset) -> 300 => 600 + 0 + 100 = 700`.
pub fn bounded_counter_delta(
    same_epoch: bool,
    prev: Option<u64>,
    curr: Option<u64>,
) -> Option<u64> {
    if !same_epoch {
        return None;
    }
    match (prev, curr) {
        (Some(p), Some(c)) if c >= p => Some(c - p),
        _ => None,
    }
}

#[derive(Default)]
pub struct HostStateCache {
    samples: RwLock<HashMap<String, (HostCursorState, HostSnapshotDto)>>,
}

impl HostStateCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub(super) fn previous(&self, device_id: &str) -> Option<(HostCursorState, HostSnapshotDto)> {
        self.samples.read().expect("host sample lock").get(device_id).cloned()
    }

    pub fn get_cursor(&self, device_id: &str) -> Option<HostCursorState> {
        self.previous(device_id).map(|(cursor, _)| cursor)
    }

    pub fn set_cursor_and_latest(
        &self,
        device_id: &str,
        cursor: HostCursorState,
        latest: HostSnapshotDto,
    ) -> bool {
        let mut samples = self.samples.write().expect("host sample lock");
        if samples.get(device_id).is_some_and(|(prev, _)| {
            (prev.conn_gen, prev.sample_no) >= (cursor.conn_gen, cursor.sample_no)
        }) {
            return false;
        }
        samples.insert(device_id.to_owned(), (cursor, latest));
        true
    }

    pub fn latest_snapshot(&self, device_id: &str) -> Option<HostSnapshotDto> {
        self.previous(device_id).map(|(_, snapshot)| snapshot)
    }

    pub fn clear_device(&self, device_id: &str) {
        self.samples.write().expect("host sample lock").remove(device_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage3_hand_check_traffic_counter_reset() {
        // 1000 -> 1600 (+600) -> 200 (reset => None/0) -> 300 (+100) => total 700
        let d1 = bounded_counter_delta(true, Some(1000), Some(1600)).unwrap_or(0);
        let d2 = bounded_counter_delta(true, Some(1600), Some(200)).unwrap_or(0);
        let d3 = bounded_counter_delta(true, Some(200), Some(300)).unwrap_or(0);
        assert_eq!(d1 + d2 + d3, 700);
    }
}
