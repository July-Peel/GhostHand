//! Monotonic counter delta helpers for optional host resource sampling (Stage 1 §4.5 & Stage 4 C03.4).

/// Tracks cumulative RX/TX byte counters per `counter_epoch` and computes bit/s rates.
#[derive(Debug, Clone, Default)]
pub struct NetRateTracker {
    epoch: String,
    last_mono_ms: Option<u64>,
    last_rx_bytes: u64,
    last_tx_bytes: u64,
}

impl NetRateTracker {
    /// Update with a new cumulative byte observation and monotonic timestamp (ms).
    /// Returns `(rx_bps, tx_bps)` as `None` on first baseline, epoch change, or counter wrap/reset.
    pub fn update(
        &mut self,
        epoch: &str,
        mono_ms: u64,
        rx_total_bytes: u64,
        tx_total_bytes: u64,
    ) -> Option<(u64, u64)> {
        let same_epoch = self.epoch == epoch;
        let result = match (same_epoch, self.last_mono_ms) {
            (true, Some(prev_ms))
                if mono_ms > prev_ms
                    && rx_total_bytes >= self.last_rx_bytes
                    && tx_total_bytes >= self.last_tx_bytes =>
            {
                let dt_ms = (mono_ms - prev_ms) as u128;
                let drx = (rx_total_bytes - self.last_rx_bytes) as u128;
                let dtx = (tx_total_bytes - self.last_tx_bytes) as u128;
                // bps = 8 * delta_bytes / (dt_ms / 1000) = 8000 * delta_bytes / dt_ms
                let rx_bps = u64::try_from((drx * 8_000) / dt_ms).ok();
                let tx_bps = u64::try_from((dtx * 8_000) / dt_ms).ok();
                rx_bps.zip(tx_bps)
            }
            _ => None,
        };

        if !same_epoch {
            self.epoch = epoch.to_owned();
        }
        self.last_mono_ms = Some(mono_ms);
        self.last_rx_bytes = rx_total_bytes;
        self.last_tx_bytes = tx_total_bytes;
        result
    }

    pub fn reset(&mut self) {
        self.epoch.clear();
        self.last_mono_ms = None;
        self.last_rx_bytes = 0;
        self.last_tx_bytes = 0;
    }
}

/// Convert bit/s (`bps`) to megabytes/s (`MB/s` = `bps / 8 / 1_000_000`, Stage 1 §4.5).
pub fn bps_to_mb_per_sec(bps: u64) -> f64 {
    (bps as f64) / 8_000_000.0
}

/// Compute CPU utilization percentage from two `(busy, total)` tick snapshots.
/// Returns `None` when total delta is 0 or counters rolled backwards.
pub fn cpu_pct_delta(prev_busy: u64, prev_total: u64, curr_busy: u64, curr_total: u64) -> Option<f64> {
    if curr_total <= prev_total || curr_busy < prev_busy {
        return None;
    }
    let dt = (curr_total - prev_total) as f64;
    let db = (curr_busy - prev_busy) as f64;
    Some(((db / dt) * 100.0).clamp(0.0, 100.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn net_rate_tracker_computes_bps_and_resets_on_epoch_change() {
        let mut t = NetRateTracker::default();
        assert_eq!(t.update("boot-a/net-1", 1000, 1_000, 500), None);
        // +10,000 bytes in 1 second = 80,000 bps
        assert_eq!(t.update("boot-a/net-1", 2000, 11_000, 2_500), Some((80_000, 16_000)));
        // Epoch change resets baseline
        assert_eq!(t.update("boot-b/net-1", 3000, 20_000, 3_000), None);
    }

    #[test]
    fn cpu_pct_zero_denominator_returns_none() {
        assert_eq!(cpu_pct_delta(10, 100, 10, 100), None);
        assert_eq!(cpu_pct_delta(10, 100, 35, 200), Some(25.0));
    }
}
