//! Android platform capabilities, Root helper provisioning, fallback desktop-state
//! detection, `CLOCK_BOOTTIME_ALARM` heartbeat timer, wake locks, and Netlink route
//! monitoring (parity with Go `platform_android_agent.go`, `helper_android_agent.go`,
//! and `alarm_android_agent.go`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{watch, Notify};

pub const ANDROID_DIR: &str = "/data/adb/ghosthand";
pub const ANDROID_PACKAGE: &str = "com.ghosthand.agent";
pub const ANDROID_HELPER_DIR: &str = "/data/user_de/0/com.ghosthand.agent";
pub const ANDROID_ACCESSIBILITY: &str =
    "com.ghosthand.agent/.service.GhostHandAccessibilityService";
pub const ANDROID_FOREGROUND: &str =
    "com.ghosthand.agent/.service.KeepAliveForegroundService";

static ANDROID_ALARM_FALLBACK: AtomicBool = AtomicBool::new(true);

pub fn android_caps_hash() -> &'static str {
    gh_protocol::ANDROID_UPDATE_CAPS_HASH
}

pub fn android_engine_name() -> &'static str {
    "media3_exoplayer"
}

/// Keep the existing APK status file in sync with the authenticated controller session.
pub(crate) fn write_status(online: bool) {
    if crate::identity::current_platform() != gh_protocol::Platform::Android {
        return;
    }
    let path = std::path::Path::new("/data/adb/ghosthand/run/status.json");
    let tmp = path.with_extension("json.new");
    let mut status = serde_json::json!({"online": online, "version": crate::config::CORE_VERSION});
    if let Some((percent, charging)) = crate::tasks::session::battery() {
        status["battery_pct"] = percent.into();
        status["charging"] = charging.into();
    }
    if let Err(error) =
        std::fs::write(&tmp, status.to_string()).and_then(|_| std::fs::rename(tmp, path))
    {
        tracing::warn!(%error, "could not publish Android Core status");
    }
}

/// Execute an Android `/system/bin/<name>` utility and return trimmed combined stdout/stderr.
pub(crate) fn android_command(name: &str, args: &[&str]) -> Result<String, String> {
    let bin = format!("/system/bin/{name}");
    let output = std::process::Command::new(&bin)
        .args(args)
        .output()
        .map_err(|err| format!("{bin}: {err}"))?;
    let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
    if !output.stderr.is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str(&String::from_utf8_lossy(&output.stderr));
    }
    let trimmed = combined.trim().to_owned();
    if output.status.success() {
        Ok(trimmed)
    } else {
        Err(if trimmed.is_empty() {
            format!("{name} exited with {}", output.status)
        } else {
            trimmed
        })
    }
}

/// Read an Android system property via `/system/bin/getprop`.
pub(crate) fn getprop(name: &str) -> String {
    android_command("getprop", &[name]).unwrap_or_default()
}

/// Format Android OS version string matching Go 1.0 `osVersion()`: `"Android <release> (<model>)"`.
pub fn android_os_version() -> String {
    if cfg!(any(
        target_os = "android",
        all(target_os = "linux", feature = "android-module")
    )) {
        let release = getprop("ro.build.version.release");
        let model = getprop("ro.product.model");
        if !release.is_empty() || !model.is_empty() {
            let formatted = format!("Android {release} ({model})");
            return formatted.chars().take(120).collect();
        }
    }
    format!("{} ({})", std::env::consts::OS, std::env::consts::ARCH)
}

/// Return the verified UID (`>= 10000`) of `/data/user_de/0/com.ghosthand.agent`.
#[cfg(unix)]
pub(crate) fn android_helper_uid() -> std::io::Result<u32> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let meta = std::fs::symlink_metadata(ANDROID_HELPER_DIR)?;
    if !meta.file_type().is_dir() || meta.file_type().is_symlink() || meta.file_type().is_socket() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid Android helper directory",
        ));
    }
    let uid = meta.uid();
    if uid < 10000 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "invalid Android helper UID",
        ));
    }
    Ok(uid)
}

#[cfg(not(unix))]
pub(crate) fn android_helper_uid() -> std::io::Result<u32> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "Android helper UID is only supported on Unix",
    ))
}

/// Fallback Android screen/lock state detection when APK IPC is not connected
/// (matching Go 1.0 `androidDesktop()`).
pub(crate) fn android_desktop_state() -> &'static str {
    if !cfg!(any(
        target_os = "android",
        all(target_os = "linux", feature = "android-module")
    )) {
        return "no_session";
    }
    if let Ok(blank) = std::fs::read_to_string("/sys/class/graphics/fb0/blank") {
        if matches!(blank.trim(), "1" | "2" | "3" | "4") {
            return "screen_off";
        }
    }
    let Ok(power) = android_command("dumpsys", &["power"]) else {
        return "no_session";
    };
    if power.contains("mWakefulness=Asleep")
        || power.contains("mWakefulness=Dozing")
        || power.contains("Display Power: state=OFF")
        || power.contains("Display Power: state=DOZE")
    {
        return "screen_off";
    }
    if !power.contains("mWakefulness=Awake")
        && !power.contains("Display Power: state=ON")
        && !power.contains("mInteractive=true")
    {
        return "no_session";
    }
    let Ok(window) = android_command("dumpsys", &["window", "policy"]) else {
        return "no_session";
    };
    let lower = window.to_ascii_lowercase();
    let keyguard_keys = [
        "keyguardshowing",
        "isstatusbarkeyguard",
        "mshowinglockscreen",
        "mkeyguardshowing",
        "showing",
    ];
    for line in lower.lines() {
        let trimmed = line.trim();
        for key in keyguard_keys {
            if let Some(pos) = trimmed.find(key) {
                let rest = trimmed[pos + key.len()..].trim_start();
                if let Some(val) = rest
                    .strip_prefix('=')
                    .or_else(|| rest.strip_prefix(':'))
                    .map(str::trim)
                {
                    if val.starts_with("true") {
                        return "locked";
                    }
                    if val.starts_with("false") {
                        return "unlocked";
                    }
                }
            }
        }
    }
    if window.contains("mKeyguardDelegate=null") {
        return "unlocked";
    }
    "no_session"
}

fn is_android_accessibility(service: &str) -> bool {
    service == ANDROID_ACCESSIBILITY
        || service
            == format!("{ANDROID_PACKAGE}/{ANDROID_PACKAGE}.service.GhostHandAccessibilityService")
}

fn android_accessibility_services() -> Result<Vec<String>, String> {
    let value = android_command(
        "settings",
        &["--user", "0", "get", "secure", "enabled_accessibility_services"],
    )?;
    let mut result = Vec::new();
    for raw in value.split(':') {
        let entry = if is_android_accessibility(raw) {
            ANDROID_ACCESSIBILITY
        } else {
            raw
        };
        if !entry.is_empty() && entry != "null" && !result.iter().any(|s: &String| s == entry) {
            result.push(entry.to_owned());
        }
    }
    Ok(result)
}

fn set_android_accessibility_setting(key: &str, value: &str) -> Result<(), String> {
    android_command("settings", &["--user", "0", "put", "secure", key, value])
        .map(|_| ())
        .map_err(|err| format!("set Android {key}: {err}"))
}

pub(crate) fn android_helper_accessibility_enabled() -> bool {
    let Ok(enabled) = android_command(
        "settings",
        &["--user", "0", "get", "secure", "accessibility_enabled"],
    ) else {
        return false;
    };
    if enabled != "1" {
        return false;
    }
    android_accessibility_services()
        .map(|list| list.iter().any(|item| is_android_accessibility(item)))
        .unwrap_or(false)
}

/// Grant overlay, background, battery whitelist, restricted settings, and notification permissions
/// to `com.ghosthand.agent` via root Android system commands (matching Go 1.0 `ensureAndroidHelperPermissions`).
pub(crate) fn ensure_android_helper_permissions() {
    let sdk: i32 = getprop("ro.build.version.sdk").parse().unwrap_or(0);
    let mut commands: Vec<(&str, Vec<&str>)> = vec![
        (
            "appops",
            vec!["set", "--user", "0", ANDROID_PACKAGE, "SYSTEM_ALERT_WINDOW", "allow"],
        ),
        (
            "appops",
            vec!["set", "--user", "0", ANDROID_PACKAGE, "RUN_ANY_IN_BACKGROUND", "allow"],
        ),
        (
            "appops",
            vec!["set", "--user", "0", ANDROID_PACKAGE, "READ_CLIPBOARD", "allow"],
        ),
        ("dumpsys", vec!["deviceidle", "whitelist", "+com.ghosthand.agent"]),
    ];
    if sdk >= 33 {
        commands.push((
            "appops",
            vec![
                "set",
                "--user",
                "0",
                ANDROID_PACKAGE,
                "ACCESS_RESTRICTED_SETTINGS",
                "allow",
            ],
        ));
        commands.push((
            "pm",
            vec![
                "grant",
                "--user",
                "0",
                ANDROID_PACKAGE,
                "android.permission.POST_NOTIFICATIONS",
            ],
        ));
    }
    for (cmd, args) in commands {
        if let Err(err) = android_command(cmd, &args) {
            tracing::warn!(command = cmd, error = %err, "Android helper permission setup");
        }
    }
}

/// Provision or rebind `GhostHandAccessibilityService` safely with `flock` serialization and
/// one-time provisioning marker respect (matching Go 1.0 `configureAccessibility`).
#[cfg(unix)]
pub(crate) fn configure_accessibility(
    force_rebind: bool,
    explicit_enable: bool,
) -> Result<(), String> {
    use std::fs::{self, OpenOptions};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::Path;

    const SERVICE_LIST: &str = "enabled_accessibility_services";
    fs::create_dir_all(ANDROID_DIR).map_err(|e| format!("mkdir {ANDROID_DIR}: {e}"))?;
    let marker = Path::new(ANDROID_DIR).join("accessibility-provisioned");
    let lock_path = Path::new(ANDROID_DIR).join("accessibility-provisioned.lock");
    let lock = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(&lock_path)
        .map_err(|e| format!("open accessibility lock: {e}"))?;

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        // SAFETY: `lock` fd is valid and open for the duration of this function.
        let rc = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            break;
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EWOULDBLOCK) {
            return Err(format!("flock accessibility lock: {err}"));
        }
        if !explicit_enable {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            return Err("timed out waiting for accessibility lock".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    let list = android_accessibility_services()?;
    let mut others = Vec::new();
    let mut listed = false;
    for service in &list {
        if is_android_accessibility(service) {
            listed = true;
        } else {
            others.push(service.clone());
        }
    }

    let first_setup = match fs::metadata(&marker) {
        Ok(_) => false,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => true,
        Err(err) => return Err(format!("stat accessibility marker: {err}")),
    };
    if !explicit_enable && !first_setup && !listed {
        // Respect manual removal in Android settings after initial provisioning.
        return Ok(());
    }

    let active = android_command(
        "settings",
        &["--user", "0", "get", "secure", "accessibility_enabled"],
    )?;

    if force_rebind && listed && active == "1" && !explicit_enable {
        set_android_accessibility_setting(SERVICE_LIST, &others.join(":"))?;
        std::thread::sleep(Duration::from_secs(1));
        let mut current = android_accessibility_services()?;
        if current.iter().any(|item| is_android_accessibility(item)) {
            return Ok(());
        }
        current.push(ANDROID_ACCESSIBILITY.to_owned());
        set_android_accessibility_setting(SERVICE_LIST, &current.join(":"))?;
        return set_android_accessibility_setting("accessibility_enabled", "1");
    }

    if !listed {
        let mut updated = list;
        updated.push(ANDROID_ACCESSIBILITY.to_owned());
        set_android_accessibility_setting(SERVICE_LIST, &updated.join(":"))?;
    }
    if (first_setup || explicit_enable) && active != "1" {
        set_android_accessibility_setting("accessibility_enabled", "1")?;
    }
    if first_setup {
        let tmp = marker.with_extension("new");
        let mut f = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| format!("write accessibility marker: {e}"))?;
        use std::io::Write;
        f.write_all(b"1\n")
            .map_err(|e| format!("write accessibility marker: {e}"))?;
        let _ = f.sync_all();
        fs::rename(&tmp, &marker).map_err(|e| format!("rename accessibility marker: {e}"))?;
    }
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn configure_accessibility(
    _force_rebind: bool,
    _explicit_enable: bool,
) -> Result<(), String> {
    Err("Android accessibility configuration requires Unix/Android".into())
}

/// Start `KeepAliveForegroundService` on Android so the APK connects back to Core IPC.
pub(crate) fn start_android_foreground() -> Result<(), String> {
    let output = android_command(
        "am",
        &["start-foreground-service", "--user", "0", "-n", ANDROID_FOREGROUND],
    )?;
    if output.contains("Error:") {
        return Err(format!("启动 Android 执行器失败: {output}"));
    }
    Ok(())
}

/// Entrypoint for `--prepare-android-helper` (called by `service.sh`) and
/// `--enable-android-accessibility` (called by APK `RootSetup.kt`).
pub fn run_android_helper_setup(explicit_enable: bool) -> Result<(), String> {
    #[cfg(unix)]
    {
        // SAFETY: `geteuid` has no preconditions.
        if unsafe { libc::geteuid() } != 0 {
            return Err("Android helper setup requires root".into());
        }
        android_helper_uid().map_err(|e| format!("Android helper unavailable: {e}"))?;
        ensure_android_helper_permissions();
        configure_accessibility(false, explicit_enable)
    }
    #[cfg(not(unix))]
    {
        let _ = explicit_enable;
        Err("Android helper setup is only supported on Android/Linux".into())
    }
}

/// Acquire a timed Linux kernel wake lock (`/sys/power/wake_lock`) with nanosecond timeout
/// matching Go 1.0 `acquireAndroidWakeLock`.
pub(crate) fn acquire_wake_lock(name: &str, duration: Duration) -> std::io::Result<()> {
    let payload = format!("{name} {}", duration.as_nanos());
    std::fs::write("/sys/power/wake_lock", payload.as_bytes())
}

/// Release a previously acquired Linux kernel wake lock.
pub(crate) fn release_wake_lock(name: &str) {
    let _ = std::fs::write("/sys/power/wake_unlock", name.as_bytes());
}

/// Hold across power sampling, Ping/Pong and the first queued task after Pong.
#[derive(Default)]
pub(crate) struct AndroidHeartbeatWakeGuard {
    active: bool,
    release_at: Option<tokio::time::Instant>,
}

impl AndroidHeartbeatWakeGuard {
    pub(crate) fn begin(&mut self, android: bool) {
        if android {
            self.release_at = None;
            self.active |= acquire_wake_lock("ghosthand_hb", Duration::from_secs(15)).is_ok();
        }
    }

    pub(crate) fn pong(&mut self, idle: bool) {
        if self.active {
            self.release_at = Some(tokio::time::Instant::now() +
                if idle { Duration::from_secs(2) } else { Duration::ZERO });
        }
    }

    pub(crate) async fn release_after_pong(&mut self) {
        let Some(at) = self.release_at else { return std::future::pending().await };
        tokio::time::sleep_until(at).await;
        *self = Self::default();
    }
}

impl Drop for AndroidHeartbeatWakeGuard {
    fn drop(&mut self) {
        if self.active {
            release_wake_lock("ghosthand_hb");
        }
    }
}

/// Heartbeat ticker that uses `CLOCK_BOOTTIME_ALARM` (falling back to `CLOCK_BOOTTIME`,
/// then `tokio::time::Interval`) on Android/Linux so Doze/s2idle still wakes on schedule.
pub(crate) struct HeartbeatTicker {
    period: Duration,
    #[cfg(any(target_os = "linux", target_os = "android"))]
    alarm: Option<tokio::io::unix::AsyncFd<std::os::fd::OwnedFd>>,
    fallback: Option<tokio::time::Interval>,
}

impl HeartbeatTicker {
    pub(crate) fn new(period: Duration, use_android_alarm: bool) -> Self {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if use_android_alarm {
            if let Some(alarm) = create_timerfd_alarm(period) {
                return Self {
                    period,
                    alarm: Some(alarm),
                    fallback: None,
                };
            }
        }
        let _ = use_android_alarm;
        let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        Self {
            period,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            alarm: None,
            fallback: Some(interval),
        }
    }

    pub(crate) fn period(&self) -> Duration {
        self.period
    }

    pub(crate) fn reset(&mut self, next_period: Duration) {
        self.period = next_period;
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if let Some(ref alarm) = self.alarm {
            use std::os::fd::AsRawFd;
            if let Err(err) = set_timerfd_interval(alarm.get_ref().as_raw_fd(), next_period) {
                tracing::warn!(error = %err, "reset Android heartbeat timerfd failed");
            }
            return;
        }
        let mut interval =
            tokio::time::interval_at(tokio::time::Instant::now() + next_period, next_period);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        self.fallback = Some(interval);
    }

    pub(crate) async fn tick(&mut self) {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if let Some(ref alarm) = self.alarm {
            use std::os::fd::AsRawFd;
            loop {
                match alarm.readable().await {
                    Ok(mut guard) => {
                        let mut buf = [0u8; 8];
                        // SAFETY: reading 8-byte u64 expiration count from a valid timerfd.
                        let n = unsafe {
                            libc::read(
                                alarm.get_ref().as_raw_fd(),
                                buf.as_mut_ptr().cast(),
                                buf.len(),
                            )
                        };
                        if n == 8 {
                            guard.clear_ready();
                            return;
                        }
                        if n < 0 {
                            let err = std::io::Error::last_os_error();
                            if err.kind() == std::io::ErrorKind::WouldBlock {
                                guard.clear_ready();
                                continue;
                            }
                        }
                        // Fallback sleep if timerfd unexpectedly errored to prevent busy loop.
                        tokio::time::sleep(self.period).await;
                        return;
                    }
                    Err(_) => {
                        tokio::time::sleep(self.period).await;
                        return;
                    }
                }
            }
        }
        if let Some(ref mut interval) = self.fallback {
            interval.tick().await;
        } else {
            tokio::time::sleep(self.period).await;
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn create_timerfd_alarm(
    period: Duration,
) -> Option<tokio::io::unix::AsyncFd<std::os::fd::OwnedFd>> {
    use std::os::fd::{FromRawFd, OwnedFd};

    let flags = libc::TFD_CLOEXEC | libc::TFD_NONBLOCK;
    // SAFETY: `timerfd_create` returns a new fd or -1 on error.
    let mut fd = unsafe { libc::timerfd_create(libc::CLOCK_BOOTTIME_ALARM, flags) };
    if fd >= 0 {
        ANDROID_ALARM_FALLBACK.store(false, Ordering::Relaxed);
    } else {
        ANDROID_ALARM_FALLBACK.store(true, Ordering::Relaxed);
        let err = std::io::Error::last_os_error();
        tracing::warn!(
            error = %err,
            "Android wake alarm unavailable; falling back to CLOCK_BOOTTIME"
        );
        // SAFETY: fallback to CLOCK_BOOTTIME.
        fd = unsafe { libc::timerfd_create(libc::CLOCK_BOOTTIME, flags) };
    }
    if fd < 0 {
        let err = std::io::Error::last_os_error();
        tracing::warn!(
            error = %err,
            "Android timerfd unavailable; falling back to Tokio interval"
        );
        return None;
    }
    // SAFETY: `fd` is a freshly created, owned file descriptor.
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    if let Err(err) = set_timerfd_interval(fd, period) {
        tracing::warn!(error = %err, "arm Android heartbeat timerfd failed");
        ANDROID_ALARM_FALLBACK.store(true, Ordering::Relaxed);
        return None;
    }
    match tokio::io::unix::AsyncFd::new(owned) {
        Ok(async_fd) => Some(async_fd),
        Err(err) => {
            tracing::warn!(error = %err, "register Android timerfd with Tokio failed");
            ANDROID_ALARM_FALLBACK.store(true, Ordering::Relaxed);
            None
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn set_timerfd_interval(fd: std::os::fd::RawFd, period: Duration) -> std::io::Result<()> {
    let secs = period.as_secs().max(1);
    let nanos = period.subsec_nanos();
    // SAFETY: zero-initialized `itimerspec` is valid on Linux/musl/Android.
    let mut spec: libc::itimerspec = unsafe { std::mem::zeroed() };
    spec.it_value.tv_sec = secs as libc::time_t;
    spec.it_value.tv_nsec = nanos as libc::c_long;
    spec.it_interval = spec.it_value;
    // SAFETY: `fd` is an open timerfd and `spec` is a valid pointer.
    let rc = unsafe { libc::timerfd_settime(fd, 0, &spec, std::ptr::null_mut()) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Monitor Linux/Android `NETLINK_ROUTE` link/address/route changes and notify the WSS session
/// after a 1.8s debounce window so Wi-Fi/cellular switches recover promptly (matching Go 1.0
/// `monitorAndroidRoutes`).
pub(crate) fn spawn_android_route_monitor(
    wake: Arc<Notify>,
    shutdown_rx: watch::Receiver<bool>,
) -> Option<tokio::task::JoinHandle<()>> {
    #[cfg(any(
        target_os = "android",
        all(target_os = "linux", feature = "android-module")
    ))]
    {
        Some(tokio::spawn(run_android_route_monitor(wake, shutdown_rx)))
    }
    #[cfg(not(any(
        target_os = "android",
        all(target_os = "linux", feature = "android-module")
    )))]
    {
        let _ = (wake, shutdown_rx);
        None
    }
}

#[cfg(any(
    target_os = "android",
    all(target_os = "linux", feature = "android-module")
))]
async fn run_android_route_monitor(wake: Arc<Notify>, mut shutdown_rx: watch::Receiver<bool>) {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    const RTMGRP_LINK: u32 = 0x0001;
    const RTMGRP_IPV4_IFADDR: u32 = 0x0010;
    const RTMGRP_IPV4_ROUTE: u32 = 0x0040;
    const RTMGRP_IPV6_IFADDR: u32 = 0x0100;
    const RTMGRP_IPV6_ROUTE: u32 = 0x0400;

    // SAFETY: creating a non-blocking NETLINK_ROUTE socket.
    let fd = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            libc::NETLINK_ROUTE,
        )
    };
    if fd < 0 {
        tracing::warn!(
            error = %std::io::Error::last_os_error(),
            "Android NETLINK_ROUTE socket unavailable"
        );
        return;
    }
    // SAFETY: `fd` is freshly created and owned.
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: zero-initialized `sockaddr_nl` is valid.
    let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    addr.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    addr.nl_groups =
        RTMGRP_LINK | RTMGRP_IPV4_IFADDR | RTMGRP_IPV6_IFADDR | RTMGRP_IPV4_ROUTE | RTMGRP_IPV6_ROUTE;
    // SAFETY: binding our owned netlink socket to `addr`.
    let rc = unsafe {
        libc::bind(
            owned.as_raw_fd(),
            (&addr as *const libc::sockaddr_nl).cast::<libc::sockaddr>(),
            std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    };
    if rc != 0 {
        tracing::warn!(
            error = %std::io::Error::last_os_error(),
            "Android NETLINK_ROUTE bind failed"
        );
        return;
    }
    let Ok(async_fd) = tokio::io::unix::AsyncFd::new(owned) else {
        return;
    };

    let mut buf = [0u8; 8192];
    let mut pending_deadline: Option<tokio::time::Instant> = None;

    while !*shutdown_rx.borrow() {
        tokio::select! {
            _ = shutdown_rx.changed() => break,
            _ = async {
                if let Some(deadline) = pending_deadline {
                    tokio::time::sleep_until(deadline).await;
                }
            }, if pending_deadline.is_some() => {
                pending_deadline = None;
                wake.notify_one();
            }
            ready = async_fd.readable() => {
                let Ok(mut guard) = ready else { break };
                let mut saw_change = false;
                loop {
                    // SAFETY: reading netlink datagram into stack buffer from valid fd.
                    let n = unsafe {
                        libc::read(
                            async_fd.get_ref().as_raw_fd(),
                            buf.as_mut_ptr().cast(),
                            buf.len(),
                        )
                    };
                    if n > 0 {
                        saw_change = true;
                        continue;
                    }
                    if n < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock {
                        guard.clear_ready();
                    }
                    break;
                }
                if saw_change && pending_deadline.is_none() {
                    pending_deadline = Some(tokio::time::Instant::now() + Duration::from_millis(1800));
                }
            }
        }
    }
}
