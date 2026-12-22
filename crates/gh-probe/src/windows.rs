//! Windows host metrics collector (Stage 4 C03.4).
//!
//! Uses safe, zero-fabrication system snapshot helpers: kernel time includes idle time in Windows
//! `GetSystemTimes`, so `total = kernel + user` and `busy = (kernel - idle) + user`.

use crate::facts::{HostCollectError, HostCollector, HostFacts, RawHostReading};
#[cfg(windows)]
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

#[cfg(not(windows))]
impl HostCollector for WindowsHostCollector {
    fn facts(&self) -> Result<HostFacts, HostCollectError> {
        Err(HostCollectError::Unavailable("Windows".into()))
    }
    fn sample(&self) -> Result<RawHostReading, HostCollectError> {
        Err(HostCollectError::Unavailable("Windows".into()))
    }
}

#[cfg(windows)]
mod native {
    use super::*;
    use windows_sys::Win32::{
        Foundation::FILETIME,
        NetworkManagement::{
            IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_ROW2, MIB_IF_TABLE2},
            Ndis::IfOperStatusUp,
        },
        Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives},
        System::{
            SystemInformation::{GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX},
            Threading::{GetActiveProcessorCount, GetSystemTimes, ALL_PROCESSOR_GROUPS},
            WindowsProgramming::DRIVE_FIXED,
        },
    };

    fn cpu() -> Option<(u64, u64)> {
        let mut idle = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
            return None;
        }
        let ticks =
            |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
        Some(windows_system_times_to_ticks(
            ticks(idle),
            ticks(kernel),
            ticks(user),
        ))
    }

    fn memory() -> Option<(u64, u64)> {
        let mut status = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 || status.ullTotalPhys == 0 {
            return None;
        }
        Some((
            status.ullTotalPhys.checked_sub(status.ullAvailPhys)?,
            status.ullTotalPhys,
        ))
    }

    fn fixed_disks() -> Option<(u64, u64)> {
        let mask = unsafe { GetLogicalDrives() };
        let (mut used, mut total) = (0u64, 0u64);
        for letter in b'A'..=b'Z' {
            if mask & (1u32 << (letter - b'A')) == 0 {
                continue;
            }
            let root = [letter as u16, b':' as u16, b'\\' as u16, 0];
            if unsafe { GetDriveTypeW(root.as_ptr()) } != DRIVE_FIXED {
                continue;
            }
            let (mut size, mut free) = (0, 0);
            if unsafe {
                GetDiskFreeSpaceExW(root.as_ptr(), std::ptr::null_mut(), &mut size, &mut free)
            } == 0
            {
                continue;
            }
            total = total.checked_add(size)?;
            used = used.checked_add(size.checked_sub(free)?)?;
        }
        (total > 0).then_some((used, total))
    }

    struct Table(*mut MIB_IF_TABLE2);
    impl Drop for Table {
        fn drop(&mut self) {
            unsafe { FreeMibTable(self.0.cast()) };
        }
    }

    fn traffic() -> Option<(Vec<String>, u64, u64)> {
        let mut ptr = std::ptr::null_mut();
        if unsafe { GetIfTable2(&mut ptr) } != 0 || ptr.is_null() {
            return None;
        }
        let table = Table(ptr);
        // GetIfTable2 allocates NumEntries contiguous rows following the header.
        // The guard owns the allocation for the entire lifetime of this slice.
        let rows = unsafe {
            std::slice::from_raw_parts(
                std::ptr::addr_of!((*table.0).Table).cast::<MIB_IF_ROW2>(),
                (*table.0).NumEntries as usize,
            )
        };
        let mut adapters = Vec::new();
        let (mut rx, mut tx) = (0u64, 0u64);
        for row in rows {
            // HardwareInterface is the low bit. Virtual/tunnel adapters must
            // not duplicate the physical link's traffic.
            if row.OperStatus != IfOperStatusUp
                || row.InterfaceAndOperStatusFlags._bitfield & 1 == 0
            {
                continue;
            }
            adapters.push(row.InterfaceIndex.to_string());
            rx = rx.checked_add(row.InOctets)?;
            tx = tx.checked_add(row.OutOctets)?;
        }
        (!adapters.is_empty()).then_some((adapters, rx, tx))
    }

    impl HostCollector for WindowsHostCollector {
        fn facts(&self) -> Result<HostFacts, HostCollectError> {
            let reading = self.sample()?;
            let cores = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) };
            Ok(HostFacts {
                counter_epoch: reading.counter_epoch,
                hostname: std::env::var("COMPUTERNAME").ok(),
                os: Some("windows".into()),
                arch: Some(std::env::consts::ARCH.into()),
                cpu_cores: (cores > 0).then_some(cores),
                mem_total_bytes: reading.mem_total_bytes,
                disk_total_bytes: reading.disk_total_bytes,
            })
        }

        fn sample(&self) -> Result<RawHostReading, HostCollectError> {
            let uptime = unsafe { GetTickCount64() };
            // Use one baseline per process so wall-clock corrections do not
            // cause rate spikes. A restart always starts a new rate interval.
            static EPOCH: std::sync::OnceLock<String> = std::sync::OnceLock::new();
            let boot = EPOCH.get_or_init(gh_protocol::new_id);
            let cpu = cpu();
            let memory = memory();
            let disk = fixed_disks();
            let traffic = traffic();
            let interfaces = traffic.as_ref().map(|t| t.0.as_slice()).unwrap_or_default();
            Ok(RawHostReading {
                counter_epoch: build_counter_epoch(boot, interfaces),
                cpu_busy_ticks: cpu.map(|v| v.0),
                cpu_total_ticks: cpu.map(|v| v.1),
                mem_used_bytes: memory.map(|v| v.0),
                mem_total_bytes: memory.map(|v| v.1),
                disk_used_bytes: disk.map(|v| v.0),
                disk_total_bytes: disk.map(|v| v.1),
                rx_total_bytes: traffic.as_ref().map(|v| v.1),
                tx_total_bytes: traffic.as_ref().map(|v| v.2),
                uptime_s: Some(uptime / 1000),
                last_error: None,
            })
        }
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
