//! Linux `/proc` & `/sys/class/net` host metrics parser and collector (Stage 4 C03.4).
//!
//! Carefully excludes `guest` / `guest_nice` from `/proc/stat` total ticks so guest time is not
//! double-counted (already included in `user` and `nice` by Linux kernel).

use std::fs;
use std::path::Path;

use crate::facts::{HostCollectError, HostCollector, HostFacts, RawHostReading};
use crate::net::{build_counter_epoch, is_excluded_interface};

/// Parse `/proc/stat` first `cpu ` line into `(busy_ticks, total_ticks)`.
pub fn parse_proc_stat_cpu(content: &str) -> Option<(u64, u64)> {
    let line = content.lines().find(|l| l.starts_with("cpu "))?;
    let nums: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .take(8)
        .map(str::parse::<u64>)
        .collect::<Result<_, _>>()
        .ok()?;
    if nums.len() < 4 {
        return None;
    }
    let user = nums[0];
    let nice = nums[1];
    let system = nums[2];
    let idle = nums[3];
    let iowait = nums.get(4).copied().unwrap_or(0);
    let irq = nums.get(5).copied().unwrap_or(0);
    let softirq = nums.get(6).copied().unwrap_or(0);
    let steal = nums.get(7).copied().unwrap_or(0);
    // Note: nums[8] (guest) and nums[9] (guest_nice) are already included in user/nice.
    let total = user
        .saturating_add(nice)
        .saturating_add(system)
        .saturating_add(idle)
        .saturating_add(iowait)
        .saturating_add(irq)
        .saturating_add(softirq)
        .saturating_add(steal);
    let busy = total.saturating_sub(idle.saturating_add(iowait));
    Some((busy, total))
}

/// Parse `/proc/meminfo` into `(used_bytes, total_bytes)` using `MemTotal` and `MemAvailable`.
pub fn parse_proc_meminfo(content: &str) -> Option<(u64, u64)> {
    let mut total_kb: Option<u64> = None;
    let mut avail_kb: Option<u64> = None;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<u64>().ok());
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<u64>().ok());
        }
    }
    let total = total_kb?.checked_mul(1024)?;
    let avail = avail_kb?.checked_mul(1024)?;
    if total == 0 {
        return None;
    }
    Some((total.checked_sub(avail)?, total))
}

/// Parse `/proc/uptime` leading float seconds into integer seconds.
pub fn parse_proc_uptime(content: &str) -> Option<u64> {
    let first = content.split_whitespace().next()?;
    let secs: f64 = first.parse().ok()?;
    if secs.is_finite() && secs >= 0.0 {
        Some(secs as u64)
    } else {
        None
    }
}

/// Linux reports the root filesystem. On Android the writable data partition
/// is the relevant capacity for user files and the application cache.
pub(crate) fn local_disk_usage() -> Option<(u64, u64)> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let path = if cfg!(target_os = "android") {
            c"/data"
        } else {
            c"/"
        };
        let mut info = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        if unsafe { libc::statvfs(path.as_ptr(), info.as_mut_ptr()) } != 0 {
            return None;
        }
        // statvfs initializes all fields on success.
        let info = unsafe { info.assume_init() };
        let block = info.f_frsize as u64;
        let size = (info.f_blocks as u64).checked_mul(block)?;
        let free = (info.f_bfree as u64).checked_mul(block)?;
        if size == 0 {
            return None;
        }
        Some((size.checked_sub(free)?, size))
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    None
}

#[derive(Debug, Default)]
pub struct LinuxHostCollector;

impl LinuxHostCollector {
    fn read_boot_id() -> String {
        fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "linux-boot".to_owned())
    }

    pub(crate) fn collect_net_bytes() -> (Vec<String>, Option<u64>, Option<u64>) {
        let net_root = Path::new("/sys/class/net");
        let Ok(entries) = fs::read_dir(net_root) else {
            return (Vec::new(), None, None);
        };
        let mut names = Vec::new();
        let mut rx_sum = 0u64;
        let mut tx_sum = 0u64;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_excluded_interface(&name) {
                continue;
            }
            let stats_dir = entry.path().join("statistics");
            let rx = fs::read_to_string(stats_dir.join("rx_bytes"))
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok());
            let tx = fs::read_to_string(stats_dir.join("tx_bytes"))
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok());
            if let (Some(r), Some(t)) = (rx, tx) {
                names.push(name);
                rx_sum = rx_sum.saturating_add(r);
                tx_sum = tx_sum.saturating_add(t);
            }
        }
        if names.is_empty() {
            (names, None, None)
        } else {
            (names, Some(rx_sum), Some(tx_sum))
        }
    }
}

impl HostCollector for LinuxHostCollector {
    fn facts(&self) -> Result<HostFacts, HostCollectError> {
        let (ifaces, _, _) = Self::collect_net_bytes();
        let epoch = build_counter_epoch(&Self::read_boot_id(), &ifaces);
        let mem_total = fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|c| parse_proc_meminfo(&c))
            .map(|(_, t)| t);
        let hostname = fs::read_to_string("/proc/sys/kernel/hostname")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let cpu_cores = std::thread::available_parallelism()
            .ok()
            .map(|n| n.get() as u32);
        Ok(HostFacts {
            counter_epoch: epoch,
            hostname,
            os: Some("linux".to_owned()),
            arch: Some(std::env::consts::ARCH.to_owned()),
            cpu_cores,
            mem_total_bytes: mem_total,
            disk_total_bytes: local_disk_usage().map(|(_, total)| total),
        })
    }

    fn sample(&self) -> Result<RawHostReading, HostCollectError> {
        let (ifaces, rx_total_bytes, tx_total_bytes) = Self::collect_net_bytes();
        let counter_epoch = build_counter_epoch(&Self::read_boot_id(), &ifaces);
        let cpu = fs::read_to_string("/proc/stat")
            .ok()
            .and_then(|c| parse_proc_stat_cpu(&c));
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
            last_error: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_stat_excludes_guest_double_count() {
        let sample = "cpu  100 20 30 800 50 0 0 0 40 10\ncpu0 50 10 15 400 25 0 0 0 20 5\n";
        let (busy, total) = parse_proc_stat_cpu(sample).unwrap();
        assert_eq!(total, 1000);
        assert_eq!(busy, 150);
    }

    #[test]
    fn proc_meminfo_uses_mem_available() {
        let sample = "MemTotal:       16384000 kB\nMemFree:         2000000 kB\nMemAvailable:   10000000 kB\n";
        let (used, total) = parse_proc_meminfo(sample).unwrap();
        assert_eq!(total, 16_384_000 * 1024);
        assert_eq!(used, 6_384_000 * 1024);
    }
}
