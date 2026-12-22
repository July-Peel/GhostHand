//! Android host metrics collector with SELinux/permission-denied graceful omission (Stage 4 C03.4).
//!
//! When `/proc/stat` or `/sys/class/net` is restricted by Android SELinux, affected fields are
//! returned as `None` (never 0) and TCPing probing remains completely unaffected.

use std::fs;

use crate::facts::{HostCollectError, HostCollector, HostFacts, RawHostReading};
use crate::linux::{
    local_disk_usage, parse_proc_meminfo, parse_proc_stat_cpu, parse_proc_uptime,
    LinuxHostCollector,
};
use crate::net::build_counter_epoch;

#[derive(Debug, Default)]
pub struct AndroidHostCollector;

impl AndroidHostCollector {
    fn boot_id() -> String {
        fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "android-boot".to_owned())
    }
}

impl HostCollector for AndroidHostCollector {
    fn facts(&self) -> Result<HostFacts, HostCollectError> {
        let (ifaces, _, _) = LinuxHostCollector::collect_net_bytes();
        let epoch = build_counter_epoch(&Self::boot_id(), &ifaces);
        let mem_total = fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|c| parse_proc_meminfo(&c))
            .map(|(_, t)| t);
        let cpu_cores = std::thread::available_parallelism()
            .ok()
            .map(|n| n.get() as u32);
        Ok(HostFacts {
            counter_epoch: epoch,
            hostname: None,
            os: Some("android".to_owned()),
            arch: Some(std::env::consts::ARCH.to_owned()),
            cpu_cores,
            mem_total_bytes: mem_total,
            disk_total_bytes: local_disk_usage().map(|(_, total)| total),
        })
    }

    fn sample(&self) -> Result<RawHostReading, HostCollectError> {
        let (ifaces, rx_total_bytes, tx_total_bytes) = LinuxHostCollector::collect_net_bytes();
        let counter_epoch = build_counter_epoch(&Self::boot_id(), &ifaces);
        let mut errors = Vec::new();
        let cpu = match fs::read_to_string("/proc/stat") {
            Ok(content) => parse_proc_stat_cpu(&content),
            Err(e) => {
                errors.push(format!("cpu:{e}"));
                None
            }
        };
        let mem = fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|c| parse_proc_meminfo(&c));
        let uptime_s = fs::read_to_string("/proc/uptime")
            .ok()
            .and_then(|c| parse_proc_uptime(&c));

        let disk = local_disk_usage();
        Ok(RawHostReading {
            counter_epoch,
            cpu_busy_ticks: cpu.map(|(b, _)| b),
            cpu_total_ticks: cpu.map(|(_, t)| t),
            mem_used_bytes: mem.map(|(u, _)| u),
            mem_total_bytes: mem.map(|(_, t)| t),
            disk_used_bytes: disk.map(|(used, _)| used),
            disk_total_bytes: disk.map(|(_, total)| total),
            rx_total_bytes,
            tx_total_bytes,
            uptime_s,
            last_error: if errors.is_empty() {
                None
            } else {
                Some(errors.join("; "))
            },
        })
    }
}
