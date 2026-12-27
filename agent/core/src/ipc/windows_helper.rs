//! Windows `GhostHand.Helper.exe` 跨会话拉起、生命周期监管、桌面状态探测与命名管道 ACL 辅助实现。
//!
//! 对齐旧版 Go `platform_windows.go` 与 `helper_windows.go`：
//! - 在 Session 0（Windows SYSTEM 服务）下通过 `WTSQueryUserToken` + UAC 关联提权令牌 + `CreateProcessAsUserW`
//!   将 `GhostHand.Helper.exe` 拉起到交互用户的 `winsta0\default` 桌面；
//! - 在普通交互会话（`session_id > 0`）下直接以当前用户启动 `GhostHand.Helper.exe`；
//! - 实时同步桌面锁屏/解锁/未登录状态到 `NativeHelperBridge`，并响应会话变更、RDP 解锁与重启执行器指令。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::watch;

use crate::ipc::native_state_models::NativeHelperBridge;
use crate::ipc::windows_helper_models::WindowsHelperSupervisorConfig;

/// 解析本机可用的 `GhostHand.Helper.exe` 绝对路径（优先使用 `--helper`，缺省回退至 Core 同目录）。
pub fn resolve_windows_helper_path(configured: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = configured {
        if path.is_file() {
            return path.canonicalize().ok().or_else(|| Some(path.to_path_buf()));
        }
    }
    let exe = std::env::current_exe().ok()?;
    let candidate = exe.parent()?.join("GhostHand.Helper.exe");
    if candidate.is_file() {
        candidate.canonicalize().ok().or(Some(candidate))
    } else {
        None
    }
}

/// 从完整 Windows 管道路径（如 `\\.\pipe\ghosthand-core`）提取供 `--pipe` 参数使用的短管道名。
pub fn windows_pipe_short_name(full_pipe_name: &str) -> String {
    full_pipe_name
        .strip_prefix(r"\\.\pipe\")
        .unwrap_or(full_pipe_name)
        .to_owned()
}

/// 剥离 Windows `\\?\` 扩展路径前缀，避免传递给旧式 Win32 API 或子进程参数时产生兼容问题。
pub fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

/// 查询指定 Windows 会话的真实锁屏/解锁状态（`unlocked` / `locked` / `no_session`）。
#[cfg(windows)]
pub fn query_windows_desktop_state(session_id: u32) -> String {
    win_ffi::query_desktop_state(session_id)
}

/// 在当前已解锁的用户桌面会话中以普通用户命令方式拉起 GUI 程序（如 Chrome/Edge），
/// 兼容普通交互会话与 Session 0 Windows SYSTEM 服务模式。
pub fn launch_desktop_program(exe: &Path, args: &[&str]) -> Result<(), String> {
    #[cfg(windows)]
    {
        win_ffi::launch_desktop_program(exe, args)
    }
    #[cfg(not(windows))]
    {
        let _ = (exe, args);
        Err("E_CAP_UNSUPPORTED".into())
    }
}

/// 为 Windows 命名管道构造允许 SYSTEM、管理员组及所有交互会话用户读写（禁止创建新管道实例）的安全描述符，并创建服务端实例。
#[cfg(windows)]
pub fn create_windows_pipe_server(
    pipe_name: &str,
    first_instance: bool,
) -> std::io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
    use tokio::net::windows::named_pipe::ServerOptions;
    let mut opts = ServerOptions::new();
    opts.first_pipe_instance(first_instance);
    // 允许 SYSTEM 与管理员完全控制，允许交互桌面用户（IU）读写且无 FILE_CREATE_PIPE_INSTANCE 权限（0x12019b）。
    const SDDL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x12019b;;;IU)";
    if let Some(sd) = win_ffi::OwnedSecurityDescriptor::from_sddl(SDDL) {
        let mut sa = crate::ipc::windows_helper_models::WinSecurityAttributes {
            n_length: std::mem::size_of::<crate::ipc::windows_helper_models::WinSecurityAttributes>()
                as u32,
            lp_security_descriptor: sd.as_ptr(),
            b_inherit_handle: 0,
        };
        // SAFETY: `sa` 与其内部 `sd` 在 `create_with_security_attributes_raw` 同步调用期间全程有效。
        unsafe {
            opts.create_with_security_attributes_raw(
                pipe_name,
                (&mut sa as *mut crate::ipc::windows_helper_models::WinSecurityAttributes)
                    as *mut core::ffi::c_void,
            )
        }
    } else {
        opts.create(pipe_name)
    }
}

/// 启动 Windows `GhostHand.Helper.exe` 跨会话监管后台协程（非 Windows 平台无操作）。
#[cfg(not(windows))]
pub fn spawn_windows_helper_supervisor(
    _cfg: WindowsHelperSupervisorConfig,
    _bridge: Arc<NativeHelperBridge>,
    _shutdown_rx: watch::Receiver<bool>,
) -> Option<tokio::task::JoinHandle<()>> {
    None
}

/// 启动 Windows `GhostHand.Helper.exe` 跨会话监管后台协程：监控桌面会话状态、拉起 Helper 并在崩溃/锁屏/切换会话时自动恢复。
#[cfg(windows)]
pub fn spawn_windows_helper_supervisor(
    cfg: WindowsHelperSupervisorConfig,
    bridge: Arc<NativeHelperBridge>,
    shutdown_rx: watch::Receiver<bool>,
) -> Option<tokio::task::JoinHandle<()>> {
    Some(tokio::spawn(async move {
        run_windows_helper_supervisor(cfg, bridge, shutdown_rx).await;
    }))
}

#[cfg(windows)]
async fn run_windows_helper_supervisor(
    cfg: WindowsHelperSupervisorConfig,
    bridge: Arc<NativeHelperBridge>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    use std::time::{Duration, Instant};

    let helper_path = strip_verbatim_prefix(&cfg.helper_path);
    let helper_wake = bridge.helper_wake_notifier();
    let restart_flag = bridge.helper_restart_notifier();
    let delays = [2u64, 4, 8, 15, 30, 60];
    let mut attempt = 0usize;
    let mut failures_since: Option<Instant> = None;
    let in_desktop_session = win_ffi::current_process_session_id().unwrap_or(0) > 0;

    while !*shutdown_rx.borrow() {
        let session_info = if in_desktop_session {
            let sid = win_ffi::current_process_session_id().unwrap_or(0);
            Some((sid, None, win_ffi::query_desktop_state(sid)))
        } else {
            win_ffi::find_interactive_session().map(|(sid, token, desktop)| (sid, Some(token), desktop))
        };

        let Some((session_id, token_opt, desktop_state)) = session_info else {
            bridge.update_windows_desktop_status("no_session", Some("unavailable"));
            tokio::select! {
                _ = shutdown_rx.changed() => break,
                _ = helper_wake.notified() => {
                    attempt = 0;
                    failures_since = None;
                }
                _ = restart_flag.notified() => {
                    attempt = 0;
                    failures_since = None;
                }
                _ = tokio::time::sleep(Duration::from_secs(2)) => {}
            }
            continue;
        };

        if desktop_state != "unlocked" {
            drop(token_opt);
            bridge.update_windows_desktop_status(&desktop_state, Some("unavailable"));
            tokio::select! {
                _ = shutdown_rx.changed() => break,
                _ = helper_wake.notified() => {
                    attempt = 0;
                    failures_since = None;
                }
                _ = restart_flag.notified() => {
                    attempt = 0;
                    failures_since = None;
                }
                _ = tokio::time::sleep(Duration::from_secs(2)) => {}
            }
            continue;
        }

        let health = if failures_since.is_some_and(|t| t.elapsed() >= Duration::from_secs(600)) {
            "unavailable"
        } else {
            "restarting"
        };
        bridge.update_windows_desktop_status("unlocked", Some(health));

        let spawn_result = if in_desktop_session {
            win_ffi::spawn_helper_current_session(&helper_path, &cfg.pipe_short_name, &cfg.nonce)
        } else if let Some(user_token) = token_opt {
            win_ffi::spawn_helper_in_session(
                user_token.raw(),
                &helper_path,
                &cfg.pipe_short_name,
                &cfg.nonce,
            )
        } else {
            Err("missing interactive session user token".into())
        };

        let mut child = match spawn_result {
            Ok(child) => {
                tracing::info!(
                    session_id,
                    pid = child.pid(),
                    helper = %helper_path.display(),
                    "launched Windows GhostHand.Helper"
                );
                child
            }
            Err(err) => {
                tracing::warn!(session_id, error = %err, "failed to launch Windows GhostHand.Helper");
                failures_since.get_or_insert_with(Instant::now);
                let wait_secs = delays[attempt.min(delays.len() - 1)];
                attempt = (attempt + 1).min(delays.len() - 1);
                if failures_since.is_some_and(|t| t.elapsed() >= Duration::from_secs(600)) {
                    bridge.update_windows_desktop_status("unlocked", Some("unavailable"));
                }
                tokio::select! {
                    _ = shutdown_rx.changed() => break,
                    _ = helper_wake.notified() => {
                        attempt = 0;
                    }
                    _ = restart_flag.notified() => {
                        attempt = 0;
                    }
                    _ = tokio::time::sleep(Duration::from_secs(wait_secs)) => {}
                }
                continue;
            }
        };

        let started = Instant::now();
        let register_deadline = Instant::now() + Duration::from_secs(15);
        let mut saw_ready = false;
        let mut requested_restart = false;
        let mut poll = tokio::time::interval(Duration::from_secs(2));
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        let watch_err: Option<String> = loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break None;
                    }
                }
                _ = restart_flag.notified() => {
                    requested_restart = true;
                    break Some("helper restart requested".into());
                }
                _ = helper_wake.notified() => {
                    let current_desktop = win_ffi::query_desktop_state(session_id);
                    if !in_desktop_session {
                        let active = win_ffi::find_interactive_session().map(|(s, _t, d)| (s, d));
                        match active {
                            Some((active_sid, active_desktop)) if active_sid == session_id => {
                                bridge.update_windows_desktop_status(&active_desktop, None);
                            }
                            _ => {
                                break Some("interactive Windows session changed".into());
                            }
                        }
                    } else {
                        bridge.update_windows_desktop_status(&current_desktop, None);
                    }
                }
                _ = poll.tick() => {
                    if child.has_exited() {
                        break Some("helper process exited".into());
                    }
                    let snap = bridge.snapshot();
                    if snap.helper_state == "ready" {
                        saw_ready = true;
                    } else if !saw_ready && Instant::now() >= register_deadline {
                        break Some("helper did not register over named pipe within 15s".into());
                    }
                    if in_desktop_session {
                        let ds = win_ffi::query_desktop_state(session_id);
                        bridge.update_windows_desktop_status(&ds, None);
                    } else {
                        match win_ffi::find_interactive_session().map(|(s, _t, d)| (s, d)) {
                            Some((active_sid, active_desktop)) if active_sid == session_id => {
                                bridge.update_windows_desktop_status(&active_desktop, None);
                                if active_desktop == "unlocked" && saw_ready && snap.helper_state != "ready" {
                                    break Some("helper IPC connection dropped while desktop unlocked".into());
                                }
                            }
                            Some((other_sid, _)) => {
                                tracing::info!(old_session = session_id, new_session = other_sid, "active console session switched; restarting helper");
                                break Some("active session switched".into());
                            }
                            None => {
                                bridge.update_windows_desktop_status("no_session", Some("unavailable"));
                                break Some("interactive session ended".into());
                            }
                        }
                    }
                }
            }
        };

        child.terminate_and_close();

        if *shutdown_rx.borrow() {
            break;
        }
        if saw_ready && started.elapsed() >= Duration::from_secs(120) {
            attempt = 0;
            failures_since = None;
        }
        if requested_restart {
            attempt = 0;
            continue;
        }
        if let Some(reason) = watch_err {
            tracing::warn!(session_id, reason = %reason, "Windows GhostHand.Helper supervision cycle ended");
            failures_since.get_or_insert_with(Instant::now);
            let wait_secs = delays[attempt.min(delays.len() - 1)];
            attempt = (attempt + 1).min(delays.len() - 1);
            let next_health = if failures_since.is_some_and(|t| t.elapsed() >= Duration::from_secs(600)) {
                "unavailable"
            } else {
                "restarting"
            };
            let latest_desktop = win_ffi::query_desktop_state(session_id);
            bridge.update_windows_desktop_status(&latest_desktop, Some(next_health));
            tokio::select! {
                _ = shutdown_rx.changed() => break,
                _ = helper_wake.notified() => {
                    attempt = 0;
                }
                _ = restart_flag.notified() => {
                    attempt = 0;
                }
                _ = tokio::time::sleep(Duration::from_secs(wait_secs)) => {}
            }
        }
    }
}

/// 封装 Windows 平台会话枚举、锁屏状态探测、提权令牌与 `CreateProcessAsUserW` 的底层 FFI 调用。
#[cfg(windows)]
mod win_ffi {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use crate::ipc::windows_helper_models::{
        WinProcessInformation, WinStartupInfoW, WinWtsSessionInfoW,
    };

    const WTS_CURRENT_SERVER_HANDLE: isize = 0;
    const WTS_SESSION_INFO_EX: u32 = 25;
    const WTS_ACTIVE: u32 = 0;
    const TOKEN_ELEVATION_TYPE: u32 = 18;
    const TOKEN_LINKED_TOKEN: u32 = 19;
    const TOKEN_UI_ACCESS: u32 = 26;
    const TOKEN_ELEVATION_TYPE_LIMITED: u32 = 3;
    const MAXIMUM_ALLOWED: u32 = 0x0200_0000;
    const SECURITY_IMPERSONATION: u32 = 2;
    const TOKEN_PRIMARY: u32 = 1;
    const CREATE_UNICODE_ENVIRONMENT: u32 = 0x0000_0400;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    const NORMAL_PRIORITY_CLASS: u32 = 0x0000_0020;
    const SDDL_REVISION_1: u32 = 1;
    const WAIT_OBJECT_0: u32 = 0;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcessId() -> u32;
        fn ProcessIdToSessionId(pid: u32, session_id: *mut u32) -> i32;
        fn WTSGetActiveConsoleSessionId() -> u32;
        fn WaitForSingleObject(handle: *mut core::ffi::c_void, milliseconds: u32) -> u32;
        fn TerminateProcess(handle: *mut core::ffi::c_void, exit_code: u32) -> i32;
        fn CloseHandle(handle: isize) -> i32;
        fn LocalFree(mem: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
    }

    #[link(name = "wtsapi32")]
    extern "system" {
        fn WTSQuerySessionInformationW(
            server: isize,
            session_id: u32,
            info_class: u32,
            buffer: *mut *mut u16,
            bytes_returned: *mut u32,
        ) -> i32;
        fn WTSEnumerateSessionsW(
            server: isize,
            reserved: u32,
            version: u32,
            session_info: *mut *mut WinWtsSessionInfoW,
            count: *mut u32,
        ) -> i32;
        fn WTSQueryUserToken(session_id: u32, token: *mut isize) -> i32;
        fn WTSFreeMemory(memory: *mut core::ffi::c_void);
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn GetTokenInformation(
            token: isize,
            info_class: u32,
            info: *mut core::ffi::c_void,
            info_len: u32,
            return_len: *mut u32,
        ) -> i32;
        fn SetTokenInformation(
            token: isize,
            info_class: u32,
            info: *const core::ffi::c_void,
            info_len: u32,
        ) -> i32;
        fn DuplicateTokenEx(
            existing_token: isize,
            desired_access: u32,
            token_attrs: *const core::ffi::c_void,
            impersonation_level: u32,
            token_type: u32,
            new_token: *mut isize,
        ) -> i32;
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            string_sd: *const u16,
            string_sd_revision: u32,
            security_descriptor: *mut *mut core::ffi::c_void,
            security_descriptor_size: *mut u32,
        ) -> i32;
        fn CreateProcessAsUserW(
            token: isize,
            application_name: *const u16,
            command_line: *mut u16,
            process_attrs: *const core::ffi::c_void,
            thread_attrs: *const core::ffi::c_void,
            inherit_handles: i32,
            creation_flags: u32,
            environment: *const core::ffi::c_void,
            current_dir: *const u16,
            startup_info: *const WinStartupInfoW,
            process_info: *mut WinProcessInformation,
        ) -> i32;
    }

    #[link(name = "userenv")]
    extern "system" {
        fn CreateEnvironmentBlock(
            environment: *mut *mut core::ffi::c_void,
            token: isize,
            inherit: i32,
        ) -> i32;
        fn DestroyEnvironmentBlock(environment: *mut core::ffi::c_void) -> i32;
    }

    /// 持有并自动释放由 `LocalFree` 管理的安全描述符句柄。
    pub struct OwnedSecurityDescriptor(*mut core::ffi::c_void);

    impl OwnedSecurityDescriptor {
        /// 从 SDDL 字符串解析 Windows 安全描述符。
        pub fn from_sddl(sddl: &str) -> Option<Self> {
            let wide = to_wide_null(sddl);
            let mut ptr: *mut core::ffi::c_void = std::ptr::null_mut();
            let ok = unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    wide.as_ptr(),
                    SDDL_REVISION_1,
                    &mut ptr,
                    std::ptr::null_mut(),
                )
            };
            (ok != 0 && !ptr.is_null()).then_some(Self(ptr))
        }

        /// 获取底层安全描述符裸指针。
        pub fn as_ptr(&self) -> *mut core::ffi::c_void {
            self.0
        }
    }

    impl Drop for OwnedSecurityDescriptor {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    LocalFree(self.0);
                }
            }
        }
    }

    /// 持有并自动关闭 Win32 令牌句柄。
    pub struct OwnedHandle(isize);

    impl OwnedHandle {
        /// 获取原始 Win32 句柄值。
        pub fn raw(&self) -> isize {
            self.0
        }
    }

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if self.0 != 0 {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    /// 持有已启动的 Helper 子进程句柄（兼容跨会话 Win32 句柄与同会话 `std::process::Child`）。
    pub enum HelperChild {
        /// 通过 `CreateProcessAsUserW` 跨会话启动的进程句柄。
        Win32 { handle: isize, pid: u32 },
        /// 在当前交互会话中直接启动的子进程。
        Std(std::process::Child),
    }

    impl HelperChild {
        /// 返回子进程 PID。
        pub fn pid(&self) -> u32 {
            match self {
                Self::Win32 { pid, .. } => *pid,
                Self::Std(child) => child.id(),
            }
        }

        /// 非阻塞探测子进程是否已经退出。
        pub fn has_exited(&mut self) -> bool {
            match self {
                Self::Win32 { handle, .. } => unsafe {
                    WaitForSingleObject(*handle as *mut core::ffi::c_void, 0) == WAIT_OBJECT_0
                },
                Self::Std(child) => matches!(child.try_wait(), Ok(Some(_))),
            }
        }

        /// 终止仍在运行的子进程并释放系统句柄。
        pub fn terminate_and_close(self) {
            match self {
                Self::Win32 { handle, .. } => unsafe {
                    let h = handle as *mut core::ffi::c_void;
                    if WaitForSingleObject(h, 0) != WAIT_OBJECT_0 {
                        let _ = TerminateProcess(h, 1);
                        let _ = WaitForSingleObject(h, 2000);
                    }
                    CloseHandle(handle);
                },
                Self::Std(mut child) => {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
        }
    }

    /// 将 Rust 字符串编码为以 NUL 结尾的 UTF-16 缓冲区。
    fn to_wide_null(text: &str) -> Vec<u16> {
        OsStr::new(text)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    /// 获取当前进程的 Windows 会话 ID。
    pub fn current_process_session_id() -> Option<u32> {
        let mut sid = 0u32;
        let ok = unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut sid) };
        (ok != 0).then_some(sid)
    }

    /// 查询指定 Windows 会话的真实锁屏/解锁状态（对齐 Go `platform_windows.go:desktopState`）。
    pub fn query_desktop_state(session_id: u32) -> String {
        if session_id == 0 || session_id == 0xFFFF_FFFF {
            return "no_session".into();
        }
        unsafe {
            let mut buf: *mut u16 = std::ptr::null_mut();
            let mut size = 0u32;
            let ok = WTSQuerySessionInformationW(
                WTS_CURRENT_SERVER_HANDLE,
                session_id,
                WTS_SESSION_INFO_EX,
                &mut buf,
                &mut size,
            );
            if ok != 0 && !buf.is_null() {
                let mut unlocked = false;
                if size >= 20 {
                    let raw = buf as *const u8;
                    let level = *(raw as *const u32);
                    if level == 1 {
                        // Windows x64 下 WTSINFOEXW 的 union 按 8 字节对齐，SessionFlags 位于偏移 16。
                        let flags = *(raw.add(16) as *const i32);
                        if flags == 1 {
                            unlocked = true;
                        }
                    }
                }
                WTSFreeMemory(buf as *mut core::ffi::c_void);
                return if unlocked {
                    "unlocked".into()
                } else {
                    "locked".into()
                };
            }
        }
        "locked".into()
    }

    /// 探测当前可供 Helper 运行的交互桌面会话、用户主令牌与锁屏状态（优先控制台已解锁会话）。
    pub fn find_interactive_session() -> Option<(u32, OwnedHandle, String)> {
        let console_id = unsafe { WTSGetActiveConsoleSessionId() };
        let mut console_token: Option<OwnedHandle> = None;
        if console_id != 0 && console_id != 0xFFFF_FFFF {
            let mut raw = 0isize;
            if unsafe { WTSQueryUserToken(console_id, &mut raw) != 0 && raw != 0 } {
                let token = OwnedHandle(raw);
                let state = query_desktop_state(console_id);
                if state == "unlocked" {
                    return Some((console_id, token, state));
                }
                console_token = Some(token);
            }
        }

        let mut fallback: Option<(u32, OwnedHandle, String)> = None;
        unsafe {
            let mut ptr: *mut WinWtsSessionInfoW = std::ptr::null_mut();
            let mut count = 0u32;
            if WTSEnumerateSessionsW(WTS_CURRENT_SERVER_HANDLE, 0, 1, &mut ptr, &mut count) != 0 {
                if !ptr.is_null() && count > 0 {
                    let entries = std::slice::from_raw_parts(ptr, count as usize);
                    for entry in entries {
                        if entry.session_id == 0
                            || entry.session_id == console_id
                            || entry.state != WTS_ACTIVE
                        {
                            continue;
                        }
                        let mut raw = 0isize;
                        if WTSQueryUserToken(entry.session_id, &mut raw) == 0 || raw == 0 {
                            continue;
                        }
                        let token = OwnedHandle(raw);
                        let state = query_desktop_state(entry.session_id);
                        if state == "unlocked" {
                            WTSFreeMemory(ptr as *mut core::ffi::c_void);
                            return Some((entry.session_id, token, state));
                        }
                        if fallback.is_none() {
                            fallback = Some((entry.session_id, token, state));
                        }
                    }
                }
                if !ptr.is_null() {
                    WTSFreeMemory(ptr as *mut core::ffi::c_void);
                }
            }
        }

        if let Some(tok) = console_token {
            return Some((console_id, tok, query_desktop_state(console_id)));
        }
        fallback
    }

    /// 为 UAC 受限管理员令牌提取关联的提权主令牌，并按需开启 `TokenUIAccess` 以便操作管理员窗口。
    fn duplicate_elevated_token(user_token: isize, ui_access: bool) -> Option<OwnedHandle> {
        unsafe {
            let mut elevation_type = 0u32;
            let mut ret_len = 0u32;
            let mut linked_holder: Option<OwnedHandle> = None;
            let mut source = user_token;
            if GetTokenInformation(
                user_token,
                TOKEN_ELEVATION_TYPE,
                &mut elevation_type as *mut u32 as *mut core::ffi::c_void,
                4,
                &mut ret_len,
            ) != 0
                && elevation_type == TOKEN_ELEVATION_TYPE_LIMITED
            {
                let mut linked: isize = 0;
                if GetTokenInformation(
                    user_token,
                    TOKEN_LINKED_TOKEN,
                    &mut linked as *mut isize as *mut core::ffi::c_void,
                    std::mem::size_of::<isize>() as u32,
                    &mut ret_len,
                ) != 0
                    && linked != 0
                {
                    source = linked;
                    linked_holder = Some(OwnedHandle(linked));
                }
            }
            let mut primary: isize = 0;
            let ok = DuplicateTokenEx(
                source,
                MAXIMUM_ALLOWED,
                std::ptr::null(),
                SECURITY_IMPERSONATION,
                TOKEN_PRIMARY,
                &mut primary,
            );
            drop(linked_holder);
            if ok == 0 || primary == 0 {
                return None;
            }
            if ui_access {
                let enabled: u32 = 1;
                let _ = SetTokenInformation(
                    primary,
                    TOKEN_UI_ACCESS,
                    &enabled as *const u32 as *const core::ffi::c_void,
                    4,
                );
            }
            Some(OwnedHandle(primary))
        }
    }

    /// 构造带转义引号的 Windows 命令行参数字符串。
    fn quote_arg(arg: &str) -> String {
        if !arg.is_empty() && !arg.chars().any(|c| c == ' ' || c == '\t' || c == '"') {
            return arg.to_owned();
        }
        let mut out = String::from("\"");
        let mut backslashes = 0usize;
        for ch in arg.chars() {
            match ch {
                '\\' => backslashes += 1,
                '"' => {
                    for _ in 0..backslashes * 2 + 1 {
                        out.push('\\');
                    }
                    out.push('"');
                    backslashes = 0;
                }
                _ => {
                    for _ in 0..backslashes {
                        out.push('\\');
                    }
                    backslashes = 0;
                    out.push(ch);
                }
            }
        }
        for _ in 0..backslashes * 2 {
            out.push('\\');
        }
        out.push('"');
        out
    }

    /// 使用给定令牌在交互桌面 `winsta0\default` 中拉起 `GhostHand.Helper.exe`。
    fn start_with_token(
        token: isize,
        helper_path: &Path,
        pipe_short_name: &str,
        nonce: &str,
    ) -> Result<HelperChild, String> {
        let exe_str = helper_path.to_string_lossy();
        let cwd_str = helper_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_string_lossy();
        let cmd_str = format!(
            "{} --service --pipe {} --nonce {}",
            quote_arg(&exe_str),
            quote_arg(pipe_short_name),
            quote_arg(nonce)
        );
        let exe_wide = to_wide_null(&exe_str);
        let cwd_wide = to_wide_null(&cwd_str);
        let mut cmd_wide = to_wide_null(&cmd_str);
        let mut desktop_wide = to_wide_null(r"winsta0\default");

        unsafe {
            let mut env_block: *mut core::ffi::c_void = std::ptr::null_mut();
            if CreateEnvironmentBlock(&mut env_block, token, 0) == 0 {
                return Err(format!(
                    "CreateEnvironmentBlock failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let mut si: WinStartupInfoW = std::mem::zeroed();
            si.cb = std::mem::size_of::<WinStartupInfoW>() as u32;
            si.desktop = desktop_wide.as_mut_ptr();
            let mut pi: WinProcessInformation = std::mem::zeroed();
            let flags = CREATE_UNICODE_ENVIRONMENT | CREATE_BREAKAWAY_FROM_JOB | NORMAL_PRIORITY_CLASS;
            let ok = CreateProcessAsUserW(
                token,
                exe_wide.as_ptr(),
                cmd_wide.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                flags,
                env_block,
                cwd_wide.as_ptr(),
                &si,
                &mut pi,
            );
            let last_err = std::io::Error::last_os_error();
            DestroyEnvironmentBlock(env_block);
            if ok == 0 {
                return Err(format!("CreateProcessAsUserW failed: {last_err}"));
            }
            if pi.thread != 0 {
                CloseHandle(pi.thread);
            }
            Ok(HelperChild::Win32 {
                handle: pi.process,
                pid: pi.process_id,
            })
        }
    }

    /// 跨会话启动 `GhostHand.Helper.exe`（依次尝试提权+UIAccess、纯提权、原始会话令牌）。
    pub fn spawn_helper_in_session(
        user_token: isize,
        helper_path: &Path,
        pipe_short_name: &str,
        nonce: &str,
    ) -> Result<HelperChild, String> {
        if let Some(elevated_ui) = duplicate_elevated_token(user_token, true) {
            if let Ok(child) = start_with_token(elevated_ui.raw(), helper_path, pipe_short_name, nonce) {
                return Ok(child);
            }
        }
        if let Some(elevated) = duplicate_elevated_token(user_token, false) {
            if let Ok(child) = start_with_token(elevated.raw(), helper_path, pipe_short_name, nonce) {
                return Ok(child);
            }
        }
        start_with_token(user_token, helper_path, pipe_short_name, nonce)
    }

    /// 在当前交互会话中直接启动 `GhostHand.Helper.exe`。
    pub fn spawn_helper_current_session(
        helper_path: &Path,
        pipe_short_name: &str,
        nonce: &str,
    ) -> Result<HelperChild, String> {
        let mut cmd = std::process::Command::new(helper_path);
        cmd.args(["--service", "--pipe", pipe_short_name, "--nonce", nonce]);
        if let Some(dir) = helper_path.parent() {
            cmd.current_dir(dir);
        }
        cmd.spawn()
            .map(HelperChild::Std)
            .map_err(|e| format!("spawn helper in current session failed: {e}"))
    }

    /// 在活跃交互桌面会话中以普通用户身份拉起指定程序（不提权，保留用户浏览器配置与登录态）。
    pub fn launch_desktop_program(exe: &Path, args: &[&str]) -> Result<(), String> {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

        if current_process_session_id().unwrap_or(0) > 0 {
            let mut cmd = std::process::Command::new(exe);
            cmd.args(args).creation_flags(CREATE_NEW_PROCESS_GROUP);
            if let Some(dir) = exe.parent() {
                cmd.current_dir(dir);
            }
            cmd.spawn().map_err(|_| "E_BROWSER_LAUNCH_FAILED".to_owned())?;
            return Ok(());
        }

        let Some((_sid, user_token, desktop_state)) = find_interactive_session() else {
            return Err("E_BROWSER_DESKTOP_LOCKED".into());
        };
        if desktop_state != "unlocked" {
            return Err("E_BROWSER_DESKTOP_LOCKED".into());
        }

        // 复制非提权主令牌，确保 Chrome 以桌面登录用户的普通权限和个人配置目录运行。
        let primary_holder = unsafe {
            let mut primary: isize = 0;
            let ok = DuplicateTokenEx(
                user_token.raw(),
                MAXIMUM_ALLOWED,
                std::ptr::null(),
                SECURITY_IMPERSONATION,
                TOKEN_PRIMARY,
                &mut primary,
            );
            (ok != 0 && primary != 0).then_some(OwnedHandle(primary))
        };
        let token = primary_holder
            .as_ref()
            .map(OwnedHandle::raw)
            .unwrap_or_else(|| user_token.raw());

        let exe_str = exe.to_string_lossy();
        let cwd_str = exe
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_string_lossy();
        let mut cmd_str = quote_arg(&exe_str);
        for arg in args {
            cmd_str.push(' ');
            cmd_str.push_str(&quote_arg(arg));
        }
        let exe_wide = to_wide_null(&exe_str);
        let cwd_wide = to_wide_null(&cwd_str);
        let mut cmd_wide = to_wide_null(&cmd_str);
        let mut desktop_wide = to_wide_null(r"winsta0\default");

        unsafe {
            let mut env_block: *mut core::ffi::c_void = std::ptr::null_mut();
            if CreateEnvironmentBlock(&mut env_block, token, 0) == 0 {
                return Err("E_BROWSER_LAUNCH_FAILED".into());
            }
            let mut si: WinStartupInfoW = std::mem::zeroed();
            si.cb = std::mem::size_of::<WinStartupInfoW>() as u32;
            si.desktop = desktop_wide.as_mut_ptr();
            let mut pi: WinProcessInformation = std::mem::zeroed();
            let flags = CREATE_UNICODE_ENVIRONMENT | CREATE_BREAKAWAY_FROM_JOB | NORMAL_PRIORITY_CLASS;
            let ok = CreateProcessAsUserW(
                token,
                exe_wide.as_ptr(),
                cmd_wide.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                flags,
                env_block,
                cwd_wide.as_ptr(),
                &si,
                &mut pi,
            );
            DestroyEnvironmentBlock(env_block);
            if ok == 0 {
                return Err("E_BROWSER_LAUNCH_FAILED".into());
            }
            if pi.thread != 0 {
                CloseHandle(pi.thread);
            }
            if pi.process != 0 {
                CloseHandle(pi.process);
            }
        }
        Ok(())
    }
}
