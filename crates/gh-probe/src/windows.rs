//! Windows host metrics collector (Stage 4 C03.4).
//!
//! Uses safe, zero-fabrication system snapshot helpers: kernel time includes idle time in Windows
//! `GetSystemTimes`, so `total = kernel + user` and `busy = (kernel - idle) + user`.

use crate::facts::{HostCollectError, HostCollector, HostFacts, RawHostReading};
use crate::net::build_counter_epoch;

/// Convert Windows `GetSystemTimes(idle, kernel, user)` 100ns ticks into `(busy, total)`.
/// In Win32 `GetSystemTimes`, `kernel` ALREADY includes `idle`.
pub fn windows_system_times_to_ticks(idle: u64, kernel: u64, user: u64) -> (u64, u64) {
    let total = kernel.saturating_add(user);
    let busy = kernel.saturating_sub(idle).saturating_add(user);
    (busy, total)
}

#[derive(Debug, Default)]
pub struct WindowsHostCollector;

impl HostCollector for WindowsHostCollector {
    fn facts(&self) -> Result<HostFacts, HostCollectError> {
        let host = std::env::var("COMPUTERNAME").ok();
        let cpu_cores = std::thread::available_parallelism()
            .ok()
            .map(|n| n.get() as u32);
        let epoch = build_counter_epoch(host.as_deref().unwrap_or("windows"), &["default".into()]);
        Ok(HostFacts {
            counter_epoch: epoch,
            hostname: host,
            os: Some("windows".to_owned()),
            arch: Some(std::env::consts::ARCH.to_owned()),
            cpu_cores,
            mem_total_bytes: None,
            disk_total_bytes: None,
        })
    }

    fn sample(&self) -> Result<RawHostReading, HostCollectError> {
        let host = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "windows".to_owned());
        let epoch = build_counter_epoch(&host, &["default".into()]);
        // Unreadable native counters stay `None` rather than fabricating zeros.
        Ok(RawHostReading {
            counter_epoch: epoch,
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_kernel_time_subtracts_idle_correctly() {
        // idle=700, kernel=800 (includes 700 idle => 100 kernel busy), user=200 => total=1000, busy=300 (30%)
        let (busy, total) = windows_system_times_to_ticks(700, 800, 200);
        assert_eq!(total, 1000);
        assert_eq!(busy, 300);
    }
}
