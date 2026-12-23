//! Core 侧 Windows Session 0 合法授权 RDP 预检、同用户 NLA 解锁控制台转移与锁屏实现（对齐 Go `rdp_windows.go`）。

use std::sync::{Arc, OnceLock};

use gh_protocol::{now_unix_ms, DesktopRequest, DesktopResult, ErrorCode, MessageType};
use serde_json::{json, value::to_raw_value};
use tokio::sync::Mutex;

use crate::config::CoreConfig;
use crate::integrations::rdp_models::CoreRdpPreflightReport;
use crate::ipc::NativeHelperBridge;

/// 全局 RDP 互斥锁：确保同一节点同时只运行一个预检/解锁/锁屏操作。
static RDP_OP_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

/// 获取全局 RDP 操作互斥锁实例。
fn rdp_lock() -> &'static Mutex<()> {
    RDP_OP_LOCK.get_or_init(|| Mutex::new(()))
}

/// 在 Core 进程内执行控制端下发的 `rdp.preflight`、`rdp.unlock` 或 `rdp.lock` 指令。
///
/// Windows 服务模式下 Core 本身运行在 Session 0（SYSTEM），可直接执行预检、授权凭据兑换、
/// 同用户 SID 校验与控制台会话转移，避免交互会话中的 Helper 持续命中 `E_RDP_NOT_SERVICE_MODE`。
pub async fn execute_core_rdp_operation(
    cfg: &CoreConfig,
    native: &Arc<NativeHelperBridge>,
    kind: MessageType,
    req: DesktopRequest,
) -> DesktopResult {
    if req.expires_at > 0 && req.expires_at <= now_unix_ms() {
        return failed_rdp_result(
            req.operation_id,
            kind,
            "expired",
            ErrorCode::RdpTimeout,
            "RDP 操作请求已超过有效期",
        );
    }

    let Ok(_guard) = rdp_lock().try_lock() else {
        return failed_rdp_result(
            req.operation_id,
            kind,
            "busy",
            ErrorCode::Busy,
            "节点已有正在执行的 RDP 操作",
        );
    };

    #[cfg(not(windows))]
    {
        let _ = (cfg, native);
        failed_rdp_result(
            req.operation_id,
            kind,
            "unsupported",
            ErrorCode::RdpNotSupported,
            "仅 Windows 节点支持 RDP 控制台管理功能",
        )
    }

    #[cfg(windows)]
    {
        let port = if (1..=65535).contains(&req.port) {
            req.port as u16
        } else {
            3389
        };
        match kind {
            MessageType::RdpPreflight => win_impl::handle_preflight(cfg, req.operation_id, port).await,
            MessageType::RdpUnlock => win_impl::handle_unlock(cfg, native, req, port).await,
            MessageType::RdpLock => win_impl::handle_lock(native, req.operation_id).await,
            _ => failed_rdp_result(
                req.operation_id,
                kind,
                "invalid",
                ErrorCode::Internal,
                "不支持的 RDP 消息类型",
            ),
        }
    }
}

/// 构造统一的失败 `DesktopResult` 响应载荷。
fn failed_rdp_result(
    operation_id: String,
    kind: MessageType,
    stage: &str,
    code: ErrorCode,
    error: &str,
) -> DesktopResult {
    let detail = json!({
        "ok": false,
        "code": &code,
        "error": error,
    });
    DesktopResult {
        operation_id,
        kind,
        ok: false,
        stage: stage.to_owned(),
        code: Some(code),
        detail: to_raw_value(&detail).ok(),
    }
}

/// 构造带完整预检结构体的 `DesktopResult` 响应载荷。
#[allow(dead_code)]
fn preflight_rdp_result(
    operation_id: String,
    report: &CoreRdpPreflightReport,
    code: Option<ErrorCode>,
) -> DesktopResult {
    DesktopResult {
        operation_id,
        kind: MessageType::RdpPreflight,
        ok: code.is_none() && report.ok,
        stage: "preflight".into(),
        code,
        detail: to_raw_value(report).ok(),
    }
}

#[cfg(windows)]
mod win_impl {
    use std::ffi::OsStr;
    use std::net::{Ipv4Addr, SocketAddrV4, TcpStream};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::Stdio;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use gh_protocol::{now_unix_ms, DesktopRequest, DesktopResult, ErrorCode, MessageType};
    use serde_json::{json, value::to_raw_value};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::process::Command;

    use super::{failed_rdp_result, preflight_rdp_result};
    use crate::config::CoreConfig;
    use crate::integrations::rdp_models::{
        CoreRdpConsoleInfo, CoreRdpCredential, CoreRdpPreflightConsole, CoreRdpPreflightReport,
        CoreRdpSessionEntry, ProcessInformation, StartupInfoW, TokenUser, WtsSessionInfoW,
    };
    use crate::ipc::NativeHelperBridge;
    use crate::transport::connect::build_controller_http_client;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    const WTS_CURRENT_SERVER_HANDLE: isize = 0;
    const WTS_USER_NAME: u32 = 5;
    const WTS_CLIENT_PROTOCOL_TYPE: u32 = 16;
    const WTS_ACTIVE: u32 = 0;
    const TOKEN_USER_INFO_CLASS: u32 = 1;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcessId() -> u32;
        fn ProcessIdToSessionId(pid: u32, session_id: *mut u32) -> i32;
        fn WTSGetActiveConsoleSessionId() -> u32;
        fn GetFileAttributesW(path: *const u16) -> u32;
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
            session_info: *mut *mut WtsSessionInfoW,
            count: *mut u32,
        ) -> i32;
        fn WTSFreeMemory(memory: *mut core::ffi::c_void);
        fn WTSQueryUserToken(session_id: u32, token: *mut isize) -> i32;
        fn WTSConnectSessionW(
            logon_id: u32,
            target_logon_id: u32,
            password: *const u16,
            wait: i32,
        ) -> i32;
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
        fn ConvertSidToStringSidW(sid: *mut core::ffi::c_void, string_sid: *mut *mut u16) -> i32;
        fn LookupAccountNameW(
            system_name: *const u16,
            account_name: *const u16,
            sid: *mut core::ffi::c_void,
            cb_sid: *mut u32,
            ref_domain: *mut u16,
            cch_ref_domain: *mut u32,
            use_type: *mut u32,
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
            startup_info: *const StartupInfoW,
            process_info: *mut ProcessInformation,
        ) -> i32;
    }

    /// 将 Rust 字符串编码为以 NUL 结尾的 UTF-16 宽字符缓冲区。
    fn to_wide_null(text: &str) -> Vec<u16> {
        OsStr::new(text)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    /// 读取以 NUL 结尾的 UTF-16 指针内容为 Rust 字符串。
    unsafe fn wide_ptr_to_string(ptr: *const u16) -> String {
        if ptr.is_null() {
            return String::new();
        }
        let mut len = 0usize;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
    }

    /// 获取当前 Core 进程所属的 Windows Session ID。
    fn current_process_session_id() -> Option<u32> {
        let mut sid = 0u32;
        let ok = unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut sid) };
        (ok != 0).then_some(sid)
    }

    /// 判断当前 Core 进程是否以 `NT AUTHORITY\SYSTEM` 身份运行。
    fn is_current_system() -> bool {
        std::process::Command::new("whoami.exe")
            .args(["/user"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map(|out| String::from_utf8_lossy(&out.stdout).contains("S-1-5-18"))
            .unwrap_or(false)
    }

    /// 将 Win32 二进制 SID 转换为标准字符串 SID（如 `S-1-5-21-...`）。
    unsafe fn sid_ptr_to_string(sid: *mut core::ffi::c_void) -> Option<String> {
        if sid.is_null() {
            return None;
        }
        let mut str_ptr: *mut u16 = std::ptr::null_mut();
        if ConvertSidToStringSidW(sid, &mut str_ptr) == 0 || str_ptr.is_null() {
            return None;
        }
        let s = wide_ptr_to_string(str_ptr);
        LocalFree(str_ptr as *mut core::ffi::c_void);
        (!s.is_empty()).then_some(s)
    }

    /// 通过 `WTSQueryUserToken` 查询指定 Windows 会话已登录用户的字符串 SID。
    fn query_session_user_sid(session_id: u32) -> Option<String> {
        if session_id == 0 || session_id == 0xFFFF_FFFF {
            return None;
        }
        unsafe {
            let mut token: isize = 0;
            if WTSQueryUserToken(session_id, &mut token) == 0 || token == 0 {
                return None;
            }
            let mut needed = 0u32;
            GetTokenInformation(
                token,
                TOKEN_USER_INFO_CLASS,
                std::ptr::null_mut(),
                0,
                &mut needed,
            );
            if needed == 0 {
                CloseHandle(token);
                return None;
            }
            let mut buf = vec![0u8; needed as usize];
            let ok = GetTokenInformation(
                token,
                TOKEN_USER_INFO_CLASS,
                buf.as_mut_ptr() as *mut core::ffi::c_void,
                needed,
                &mut needed,
            );
            CloseHandle(token);
            if ok == 0 {
                return None;
            }
            let user = &*(buf.as_ptr() as *const TokenUser);
            sid_ptr_to_string(user.user.sid)
        }
    }

    /// 通过 `WTSQuerySessionInformationW` 查询指定会话的用户名。
    fn query_session_username(session_id: u32) -> Option<String> {
        unsafe {
            let mut buf: *mut u16 = std::ptr::null_mut();
            let mut bytes = 0u32;
            let ok = WTSQuerySessionInformationW(
                WTS_CURRENT_SERVER_HANDLE,
                session_id,
                WTS_USER_NAME,
                &mut buf,
                &mut bytes,
            );
            if ok == 0 || buf.is_null() {
                return None;
            }
            let text = wide_ptr_to_string(buf);
            WTSFreeMemory(buf as *mut core::ffi::c_void);
            Some(text)
        }
    }

    /// 查询指定会话的客户端协议类型（`2` 表示 RDP 协议会话）。
    fn query_session_protocol(session_id: u32) -> u16 {
        unsafe {
            let mut buf: *mut u16 = std::ptr::null_mut();
            let mut bytes = 0u32;
            let ok = WTSQuerySessionInformationW(
                WTS_CURRENT_SERVER_HANDLE,
                session_id,
                WTS_CLIENT_PROTOCOL_TYPE,
                &mut buf,
                &mut bytes,
            );
            if ok == 0 || buf.is_null() || bytes < 2 {
                if !buf.is_null() {
                    WTSFreeMemory(buf as *mut core::ffi::c_void);
                }
                return 0;
            }
            let proto = *buf;
            WTSFreeMemory(buf as *mut core::ffi::c_void);
            proto
        }
    }

    /// 枚举当前主机全部 WTS 终端会话列表。
    fn enumerate_wts_sessions() -> Result<Vec<CoreRdpSessionEntry>, String> {
        unsafe {
            let mut ptr: *mut WtsSessionInfoW = std::ptr::null_mut();
            let mut count = 0u32;
            if WTSEnumerateSessionsW(WTS_CURRENT_SERVER_HANDLE, 0, 1, &mut ptr, &mut count) == 0 {
                return Err("WTSEnumerateSessionsW failed".into());
            }
            let mut out = Vec::with_capacity(count as usize);
            if !ptr.is_null() && count > 0 {
                let slice = std::slice::from_raw_parts(ptr, count as usize);
                for item in slice {
                    out.push(CoreRdpSessionEntry {
                        session_id: item.session_id,
                        state: item.state,
                    });
                }
            }
            if !ptr.is_null() {
                WTSFreeMemory(ptr as *mut core::ffi::c_void);
            }
            Ok(out)
        }
    }

    /// 查询当前活动控制台会话 ID、用户名与用户 SID。
    fn query_console_info() -> CoreRdpConsoleInfo {
        let session_id = unsafe { WTSGetActiveConsoleSessionId() };
        if session_id == 0 || session_id == 0xFFFF_FFFF {
            return CoreRdpConsoleInfo::default();
        }
        CoreRdpConsoleInfo {
            session_id,
            username: query_session_username(session_id).unwrap_or_default(),
            user_sid: query_session_user_sid(session_id).unwrap_or_default(),
        }
    }

    /// 通过 `LookupAccountNameW` 将授权账户名解析为字符串 SID（用于与控制台用户严格一致性校验）。
    fn lookup_account_sid(account: &str) -> Option<String> {
        let wide_account = to_wide_null(account);
        unsafe {
            let mut sid_size = 0u32;
            let mut dom_size = 0u32;
            let mut use_type = 0u32;
            LookupAccountNameW(
                std::ptr::null(),
                wide_account.as_ptr(),
                std::ptr::null_mut(),
                &mut sid_size,
                std::ptr::null_mut(),
                &mut dom_size,
                &mut use_type,
            );
            if sid_size == 0 {
                return None;
            }
            let mut sid_buf = vec![0u8; sid_size as usize];
            let mut dom_buf = vec![0u16; dom_size.max(1) as usize];
            let ok = LookupAccountNameW(
                std::ptr::null(),
                wide_account.as_ptr(),
                sid_buf.as_mut_ptr() as *mut core::ffi::c_void,
                &mut sid_size,
                dom_buf.as_mut_ptr(),
                &mut dom_size,
                &mut use_type,
            );
            if ok == 0 {
                return None;
            }
            sid_ptr_to_string(sid_buf.as_mut_ptr() as *mut core::ffi::c_void)
        }
    }

    /// 校验目标路径不包含重解析点（防止符号链接或目录联接劫持 FreeRDP 组件）。
    fn is_ordinary_path(path: &Path) -> bool {
        let wide = to_wide_null(&path.to_string_lossy());
        let attr = unsafe { GetFileAttributesW(wide.as_ptr()) };
        attr != u32::MAX && (attr & FILE_ATTRIBUTE_REPARSE_POINT) == 0
    }

    /// 在受信任的安装目录中定位 `wfreerdp.exe` 可执行文件。
    fn resolve_freerdp_path() -> Option<PathBuf> {
        let mut dirs = Vec::new();
        if let Ok(pf) = std::env::var("ProgramFiles") {
            if !pf.trim().is_empty() {
                dirs.push(PathBuf::from(pf).join("GhostHand").join("FreeRDP"));
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(parent) = exe.parent() {
                dirs.push(parent.join("FreeRDP"));
            }
        }
        for dir in dirs {
            let candidate = dir.join("wfreerdp.exe");
            if candidate.is_file() && is_ordinary_path(&dir) && is_ordinary_path(&candidate) {
                return Some(candidate);
            }
        }
        None
    }

    /// 若本机尚未安装 `wfreerdp.exe`，尝试从控制端 `/api/agent/components/freerdp` 自动拉取并校验落盘。
    async fn ensure_freerdp_client(cfg: &CoreConfig) -> Option<PathBuf> {
        if let Some(existing) = resolve_freerdp_path() {
            return Some(existing);
        }
        if cfg.server.is_empty() || cfg.device_id.is_empty() || cfg.token.is_empty() {
            return None;
        }
        let target_dir = std::env::var("ProgramFiles")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(|pf| PathBuf::from(pf).join("GhostHand").join("FreeRDP"))
            .or_else(|| {
                std::env::current_exe()
                    .ok()
                    .and_then(|exe| exe.parent().map(|p| p.join("FreeRDP")))
            })?;
        let client = build_controller_http_client(cfg).ok()?;
        let url = format!("{}/api/agent/components/freerdp", cfg.server.trim_end_matches('/'));
        let resp = tokio::time::timeout(
            Duration::from_secs(25),
            client
                .get(&url)
                .header("X-GhostHand-Device", &cfg.device_id)
                .header("X-GhostHand-Token", &cfg.token)
                .send(),
        )
        .await
        .ok()?
        .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let bytes = tokio::time::timeout(Duration::from_secs(25), resp.bytes())
            .await
            .ok()?
            .ok()?;
        if bytes.len() < 64 || &bytes[0..2] != b"MZ" {
            return None;
        }
        if std::fs::create_dir_all(&target_dir).is_err() || !is_ordinary_path(&target_dir) {
            return None;
        }
        let dest = target_dir.join("wfreerdp.exe");
        let tmp = target_dir.join(format!(".wfreerdp.{}.tmp", gh_protocol::new_id()));
        if std::fs::write(&tmp, &bytes).is_err() {
            return None;
        }
        if std::fs::rename(&tmp, &dest).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return None;
        }
        resolve_freerdp_path()
    }

    /// 读取指定注册表键值的 DWORD 整数（通过系统 `reg.exe` 查询，避免引入额外注册表 crate）。
    fn read_reg_dword(key: &str, value_name: &str) -> Option<u32> {
        let out = std::process::Command::new("reg.exe")
            .args(["query", key, "/v", value_name])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            if line.contains("REG_DWORD") {
                if let Some(hex_token) = line.split_whitespace().last() {
                    if let Some(stripped) = hex_token.strip_prefix("0x") {
                        if let Ok(v) = u32::from_str_radix(stripped, 16) {
                            return Some(v);
                        }
                    } else if let Ok(v) = hex_token.parse::<u32>() {
                        return Some(v);
                    }
                }
            }
        }
        None
    }

    /// 读取指定注册表字符串键值。
    fn read_reg_string(key: &str, value_name: &str) -> Option<String> {
        let out = std::process::Command::new("reg.exe")
            .args(["query", key, "/v", value_name])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            if let Some((_, rhs)) = line.split_once("REG_SZ") {
                let trimmed = rhs.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_owned());
                }
            }
        }
        None
    }

    /// 检测 `TermService` 远程桌面服务是否处于 `RUNNING` 状态。
    fn is_term_service_running() -> bool {
        std::process::Command::new("sc.exe")
            .args(["query", "TermService"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_ascii_uppercase().contains("RUNNING"))
            .unwrap_or(false)
    }

    /// 通过本机 PowerShell 探测 RDP TLS 证书 SHA-256 指纹与入站防火墙放行状态。
    async fn probe_rdp_cert_and_firewall(port: u16) -> (String, bool) {
        let script = format!(
            "$ErrorActionPreference='SilentlyContinue'; \
             $fp=''; \
             $store = Get-ChildItem 'Cert:\\LocalMachine\\Remote Desktop' | Sort-Object NotAfter -Descending | Select-Object -First 1; \
             if ($store) {{ \
                 $sha = [System.Security.Cryptography.SHA256]::Create(); \
                 $fp = ([BitConverter]::ToString($sha.ComputeHash($store.RawData)) -replace '-','').ToLowerInvariant(); \
             }}; \
             $fw = $false; \
             $rules = Get-NetFirewallRule -Direction Inbound -Enabled True -Action Allow | Get-NetFirewallPortFilter | Where-Object {{ $_.Protocol -eq 'TCP' -and ($_.LocalPort -eq '{port}' -or $_.LocalPort -eq 'Any') }}; \
             if ($rules) {{ $fw = $true }}; \
             Write-Output ($fp + '|' + $fw)"
        );
        let mut cmd = Command::new("powershell.exe");
        cmd.args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &script,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .creation_flags(CREATE_NO_WINDOW);
        let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(8), cmd.output()).await else {
            return (String::new(), false);
        };
        let line = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if let Some((fp, fw)) = line.split_once('|') {
            let valid_fp = fp.len() == 64 && fp.bytes().all(|b| b.is_ascii_hexdigit());
            return (
                if valid_fp {
                    fp.to_ascii_lowercase()
                } else {
                    String::new()
                },
                fw.eq_ignore_ascii_case("true"),
            );
        }
        (String::new(), false)
    }

    /// 执行完整的 Core Session 0 RDP 预检并返回预检报告、FreeRDP 路径、证书指纹及错误码。
    async fn run_preflight_checks(
        cfg: &CoreConfig,
        port: u16,
    ) -> (
        CoreRdpPreflightReport,
        Option<PathBuf>,
        String,
        Option<ErrorCode>,
    ) {
        let edition_raw = read_reg_string(
            r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion",
            "EditionID",
        )
        .unwrap_or_default();
        let product_name = read_reg_string(
            r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion",
            "ProductName",
        )
        .unwrap_or_else(|| "Windows".into());
        let build_num = read_reg_string(
            r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion",
            "CurrentBuildNumber",
        )
        .unwrap_or_default();
        let os_version = if build_num.is_empty() {
            product_name
        } else {
            format!("{product_name} (Build {build_num})")
        };
        let edition = edition_raw.to_ascii_lowercase();
        let supported =
            !edition.is_empty() && !edition.starts_with("core") && !edition.starts_with("starter");
        let service_mode = current_process_session_id() == Some(0) && is_current_system();
        let rdp_enabled = read_reg_dword(
            r"HKLM\SYSTEM\CurrentControlSet\Control\Terminal Server",
            "fDenyTSConnections",
        )
        .map(|v| v == 0)
        .unwrap_or(false);
        let nla_required = read_reg_dword(
            r"HKLM\SYSTEM\CurrentControlSet\Control\Terminal Server\WinStations\RDP-Tcp",
            "UserAuthentication",
        )
        .map(|v| v != 0)
        .unwrap_or(false);
        let blank_password_restricted = read_reg_dword(
            r"HKLM\SYSTEM\CurrentControlSet\Control\Lsa",
            "LimitBlankPasswordUse",
        )
        .map(|v| v != 0)
        .unwrap_or(true);
        let single_session_per_user = read_reg_dword(
            r"HKLM\SOFTWARE\Policies\Microsoft\Windows NT\Terminal Services",
            "fSingleSessionPerUser",
        )
        .or_else(|| {
            read_reg_dword(
                r"HKLM\SYSTEM\CurrentControlSet\Control\Terminal Server",
                "fSingleSessionPerUser",
            )
        })
        .map(|v| v != 0)
        .unwrap_or(true);
        let service_running = is_term_service_running();
        let port_reachable = TcpStream::connect_timeout(
            &SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).into(),
            Duration::from_millis(1500),
        )
        .is_ok();
        let freerdp = ensure_freerdp_client(cfg).await;
        let client_available = freerdp.is_some();
        let (cert_fp, firewall_inbound) = probe_rdp_cert_and_firewall(port).await;
        let certificate_available = !cert_fp.is_empty();
        let console = query_console_info();
        let interactive_capable = console.session_id > 0 && !console.user_sid.is_empty();
        let console_state = if console.session_id == 0 || console.username.is_empty() {
            "none".to_owned()
        } else {
            crate::ipc::windows_helper::query_windows_desktop_state(console.session_id)
        };

        let code = if !supported {
            Some(ErrorCode::RdpNotSupported)
        } else if !service_mode {
            Some(ErrorCode::RdpNotServiceMode)
        } else if !rdp_enabled || !service_running {
            Some(ErrorCode::RdpDisabled)
        } else if !port_reachable {
            Some(ErrorCode::RdpPortClosed)
        } else if !client_available {
            Some(ErrorCode::RdpClientUnavailable)
        } else if !certificate_available {
            Some(ErrorCode::RdpCertificate)
        } else {
            None
        };

        let ok = code.is_none();
        let report = CoreRdpPreflightReport {
            ok,
            preflight_ok: ok,
            os_version,
            edition: edition_raw,
            supported,
            rdp_supported: supported,
            service_mode,
            service_capable: service_mode,
            interactive_capable,
            rdp_enabled,
            service_running,
            termservice_running: service_running,
            firewall_ok: !firewall_inbound,
            firewall_rdp_inbound_open: Some(firewall_inbound),
            nla_required,
            blank_password_restricted,
            single_session_per_user,
            single_session: single_session_per_user,
            port_reachable,
            client_available,
            certificate_available,
            sleep_ac_minutes: None,
            sleep_dc_minutes: None,
            console_session: CoreRdpPreflightConsole {
                id: console.session_id,
                state: console_state,
                username: console.username,
            },
            error: code
                .as_ref()
                .map(|c| format!("{c:?}"))
                .unwrap_or_default(),
        };
        (report, freerdp, cert_fp, code)
    }

    /// 处理 `rdp.preflight` 请求并返回标准化预检结果。
    pub async fn handle_preflight(
        cfg: &CoreConfig,
        operation_id: String,
        port: u16,
    ) -> DesktopResult {
        let (report, _, _, code) = run_preflight_checks(cfg, port).await;
        preflight_rdp_result(operation_id, &report, code)
    }

    /// 凭一次性 Bearer 票据向控制端兑换授权 RDP 凭据。
    async fn redeem_credential(
        cfg: &CoreConfig,
        req: &DesktopRequest,
    ) -> Result<CoreRdpCredential, ErrorCode> {
        let origin_allowed = cfg.server.starts_with("https://")
            || cfg.server.starts_with("http://127.0.0.1")
            || cfg.server.starts_with("http://localhost");
        if !origin_allowed || req.ticket.trim().is_empty() {
            return Err(ErrorCode::RdpConnection);
        }
        let client = build_controller_http_client(cfg).map_err(|_| ErrorCode::RdpConnection)?;
        let url = format!(
            "{}/api/agent/rdp/{}/credential",
            cfg.server.trim_end_matches('/'),
            req.operation_id
        );
        let resp = tokio::time::timeout(
            Duration::from_secs(8),
            client
                .post(&url)
                .header("Authorization", format!("Bearer {}", req.ticket))
                .header("X-GhostHand-Device", &cfg.device_id)
                .header("X-GhostHand-Token", &cfg.token)
                .send(),
        )
        .await
        .map_err(|_| ErrorCode::RdpTimeout)?
        .map_err(|_| ErrorCode::RdpConnection)?;
        if resp.status() == reqwest::StatusCode::GONE {
            return Err(ErrorCode::RdpTicketExpired);
        }
        if !resp.status().is_success() {
            return Err(ErrorCode::RdpConnection);
        }
        let cred: CoreRdpCredential = resp.json().await.map_err(|_| ErrorCode::RdpConnection)?;
        if cred.username.trim().is_empty() {
            return Err(ErrorCode::RdpConnection);
        }
        Ok(cred)
    }

    /// 规范化账号名称并解析其目标 Windows SID（兼容 `.\User` 与 `MicrosoftAccount\...`）。
    fn resolve_target_account_and_sid(cred: &CoreRdpCredential) -> Result<(String, String), ErrorCode> {
        let mut account = cred.username.trim().to_owned();
        if !account.contains('\\') && !account.contains('@') {
            let domain = if cred.domain.trim().is_empty() {
                "."
            } else {
                cred.domain.trim()
            };
            account = format!("{domain}\\{account}");
        }
        let lookup = if let Some(rest) = account.strip_prefix(".\\") {
            let host = std::env::var("COMPUTERNAME").map_err(|_| ErrorCode::RdpUserMismatch)?;
            format!("{host}\\{rest}")
        } else {
            account.clone()
        };
        if let Some(sid) = lookup_account_sid(&lookup) {
            return Ok((account, sid));
        }
        if !cred.password.is_empty() && account.contains('@') && !account.contains('\\') {
            let ms_account = format!("MicrosoftAccount\\{account}");
            if let Some(sid) = lookup_account_sid(&ms_account) {
                return Ok((ms_account, sid));
            }
        }
        Err(ErrorCode::RdpUserMismatch)
    }

    /// 将 FreeRDP 错误日志归类为规范 `ErrorCode`，不向外泄漏原始日志或凭据。
    fn classify_freerdp_error(log_text: &str) -> ErrorCode {
        if log_text.contains("ERRCONNECT_LOGON_FAILURE")
            || log_text.contains("ERRCONNECT_WRONG_PASSWORD")
            || log_text.contains("ERRCONNECT_AUTHENTICATION_FAILED")
            || log_text.contains("STATUS_LOGON_FAILURE")
        {
            return ErrorCode::RdpAuthFailed;
        }
        if log_text.contains("ERRCONNECT_ACCOUNT_")
            || log_text.contains("ERRCONNECT_PASSWORD_")
            || log_text.contains("ERRCONNECT_CLIENT_REVOKED")
        {
            return ErrorCode::RdpAccountLocked;
        }
        if log_text.contains("ERRCONNECT_LOGON_TYPE_NOT_GRANTED")
            || log_text.contains("ERRCONNECT_ACCESS_DENIED")
            || log_text.contains("ERRCONNECT_INSUFFICIENT_PRIVILEGES")
        {
            return ErrorCode::RdpAccessDenied;
        }
        if log_text.contains("ERRCONNECT_TLS_CONNECT_FAILED") {
            return ErrorCode::RdpCertificate;
        }
        ErrorCode::RdpConnection
    }

    /// 将已验证属于目标授权用户的 RDP 会话安全切换至本机控制台（优先 `WTSConnectSessionW`，失败回退 `tscon.exe`）。
    async fn transfer_session_to_console(session_id: u32, console_id: u32, password: &str) -> bool {
        if console_id > 0 && console_id != 0xFFFF_FFFF && console_id != session_id {
            let pwd_wide = to_wide_null(password);
            let connected = unsafe { WTSConnectSessionW(session_id, console_id, pwd_wide.as_ptr(), 1) != 0 };
            if connected {
                return true;
            }
        }
        let tscon = std::env::var("SystemRoot")
            .map(|r| PathBuf::from(r).join("System32").join("tscon.exe"))
            .unwrap_or_else(|_| PathBuf::from(r"C:\Windows\System32\tscon.exe"));
        if !tscon.is_file() {
            return false;
        }
        let mut cmd = Command::new(tscon);
        cmd.args([&session_id.to_string(), "/dest:console"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .creation_flags(CREATE_NO_WINDOW);
        tokio::time::timeout(Duration::from_secs(10), cmd.status())
            .await
            .ok()
            .and_then(Result::ok)
            .is_some_and(|st| st.success())
    }

    /// 处理 `rdp.unlock`：在 Session 0 校验环境、兑换一次性凭据、校验目标用户 SID 一致性并通过 FreeRDP NLA 登录接管本机授权控制台。
    pub async fn handle_unlock(
        cfg: &CoreConfig,
        native: &Arc<NativeHelperBridge>,
        req: DesktopRequest,
        port: u16,
    ) -> DesktopResult {
        let (preflight, freerdp_opt, cert_fp, pre_code) = run_preflight_checks(cfg, port).await;
        if let Some(code) = pre_code {
            return failed_rdp_result(
                req.operation_id,
                MessageType::RdpUnlock,
                "preflight",
                code,
                "RDP 预检未通过",
            );
        }
        let Some(freerdp_path) = freerdp_opt else {
            return failed_rdp_result(
                req.operation_id,
                MessageType::RdpUnlock,
                "preflight",
                ErrorCode::RdpClientUnavailable,
                "未找到受信任的 wfreerdp.exe",
            );
        };

        let cred = match redeem_credential(cfg, &req).await {
            Ok(c) => c,
            Err(code) => {
                return failed_rdp_result(
                    req.operation_id,
                    MessageType::RdpUnlock,
                    "credential_redeem",
                    code,
                    "一次性 RDP 凭据票据兑换失败",
                );
            }
        };

        let (account, target_sid) = match resolve_target_account_and_sid(&cred) {
            Ok(pair) => pair,
            Err(code) => {
                return failed_rdp_result(
                    req.operation_id,
                    MessageType::RdpUnlock,
                    "sid_lookup",
                    code,
                    "目标 RDP 账号无法解析或与本机不匹配",
                );
            }
        };

        // 严格安全边界：若控制台当前已有登录用户，必须与授权凭据 SID 完全一致，禁止接管他人会话。
        let console = query_console_info();
        if !console.user_sid.is_empty() && !console.user_sid.eq_ignore_ascii_case(&target_sid) {
            return failed_rdp_result(
                req.operation_id,
                MessageType::RdpUnlock,
                "sid_verify",
                ErrorCode::RdpUserMismatch,
                "控制台当前登录用户与授权 RDP 账号不一致，已拒绝接管",
            );
        }
        if cred.password.is_empty() && preflight.blank_password_restricted {
            return failed_rdp_result(
                req.operation_id,
                MessageType::RdpUnlock,
                "policy",
                ErrorCode::RdpBlankPasswordRestricted,
                "系统策略禁止空密码网络登录",
            );
        }

        // 不干扰其他活跃远程桌面会话。
        if let Ok(existing) = enumerate_wts_sessions() {
            for s in existing {
                if s.session_id == 0 || s.session_id == console.session_id || s.state != WTS_ACTIVE {
                    continue;
                }
                if query_session_user_sid(s.session_id).is_some() {
                    return failed_rdp_result(
                        req.operation_id,
                        MessageType::RdpUnlock,
                        "session_conflict",
                        ErrorCode::Busy,
                        "存在其他活跃远程桌面会话，已取消本次解锁",
                    );
                }
            }
        }

        let target_port = if cred.rdp_port > 0 { cred.rdp_port } else { port };
        let mut args = vec![
            format!("/v:127.0.0.1:{target_port}"),
            format!("/u:{account}"),
            "/sec:nla".into(),
            format!("/cert:deny,fingerprint:sha256:{cert_fp}"),
            "/proxy:ignore".into(),
            "/log-level:ERROR".into(),
            "/size:1024x768".into(),
            "/bpp:16".into(),
            "/audio-mode:2".into(),
            "-clipboard".into(),
            "-auto-reconnect".into(),
        ];
        if cred.password.is_empty() {
            args.push("/p".into());
        } else {
            args.push("/from-stdin:force".into());
        }

        let mut cmd = Command::new(&freerdp_path);
        cmd.args(&args)
            .env("SDL_VIDEODRIVER", "dummy")
            .env("SDL_AUDIODRIVER", "dummy")
            .stdin(if cred.password.is_empty() {
                Stdio::null()
            } else {
                Stdio::piped()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .creation_flags(CREATE_NO_WINDOW);
        if let Some(dir) = freerdp_path.parent() {
            cmd.current_dir(dir);
        }

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(_) => {
                return failed_rdp_result(
                    req.operation_id,
                    MessageType::RdpUnlock,
                    "freerdp_spawn",
                    ErrorCode::RdpClientUnavailable,
                    "启动 wfreerdp.exe 失败",
                );
            }
        };

        if let Some(mut stdin) = child.stdin.take() {
            let mut pwd_line = format!("{}\n", cred.password).into_bytes();
            let write_ok = stdin.write_all(&pwd_line).await.is_ok() && stdin.flush().await.is_ok();
            for b in &mut pwd_line {
                unsafe {
                    std::ptr::write_volatile(b, 0);
                }
            }
            drop(stdin);
            if !write_ok {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return failed_rdp_result(
                    req.operation_id,
                    MessageType::RdpUnlock,
                    "freerdp_stdin",
                    ErrorCode::RdpClientUnavailable,
                    "向 FreeRDP 传入凭据管道失败",
                );
            }
        }

        let mut stderr = child.stderr.take();
        let err_reader = tokio::spawn(async move {
            let mut buf = Vec::new();
            if let Some(mut r) = stderr.take() {
                let mut chunk = [0u8; 2048];
                while let Ok(n) = r.read(&mut chunk).await {
                    if n == 0 {
                        break;
                    }
                    let remain = 8192usize.saturating_sub(buf.len());
                    if remain > 0 {
                        buf.extend_from_slice(&chunk[..n.min(remain)]);
                    }
                }
            }
            String::from_utf8_lossy(&buf).into_owned()
        });

        let deadline = Instant::now() + Duration::from_secs(20);
        let mut matched_session: Option<u32> = None;
        let mut abort_code: Option<ErrorCode> = None;

        while Instant::now() < deadline {
            if req.expires_at > 0 && now_unix_ms() >= req.expires_at {
                abort_code = Some(ErrorCode::RdpTimeout);
                break;
            }
            if let Ok(Some(_)) = child.try_wait() {
                let logs = err_reader.await.unwrap_or_default();
                abort_code = Some(classify_freerdp_error(&logs));
                break;
            }
            if let Ok(sessions) = enumerate_wts_sessions() {
                let mut found = None;
                for s in sessions {
                    if s.session_id == 0 || s.state != WTS_ACTIVE {
                        continue;
                    }
                    if query_session_protocol(s.session_id) != 2 {
                        continue;
                    }
                    let Some(sid) = query_session_user_sid(s.session_id) else {
                        continue;
                    };
                    if !sid.eq_ignore_ascii_case(&target_sid) {
                        continue;
                    }
                    if s.session_id == console.session_id {
                        found = Some(s.session_id);
                        break;
                    }
                    if found.is_some() {
                        abort_code = Some(ErrorCode::Busy);
                        break;
                    }
                    found = Some(s.session_id);
                }
                if abort_code.is_some() {
                    break;
                }
                if let Some(sid_id) = found {
                    if !console.user_sid.is_empty() && sid_id != console.session_id {
                        if !preflight.single_session_per_user {
                            abort_code = Some(ErrorCode::RdpAccessDenied);
                            break;
                        }
                    } else {
                        matched_session = Some(sid_id);
                        break;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }

        if let Some(code) = abort_code {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return failed_rdp_result(
                req.operation_id,
                MessageType::RdpUnlock,
                "login",
                code,
                "RDP 认证或会话匹配未通过",
            );
        }

        let Some(target_session_id) = matched_session else {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return failed_rdp_result(
                req.operation_id,
                MessageType::RdpUnlock,
                "login",
                ErrorCode::RdpTimeout,
                "等待 RDP 登录会话建立超时",
            );
        };

        // 转移前再次核对当前控制台归属，防止竞态切换至他人账户。
        let current_console = query_console_info();
        if !current_console.user_sid.is_empty()
            && !current_console.user_sid.eq_ignore_ascii_case(&target_sid)
        {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return failed_rdp_result(
                req.operation_id,
                MessageType::RdpUnlock,
                "sid_recheck",
                ErrorCode::RdpUserMismatch,
                "转移前检测到控制台用户已变化，已中止",
            );
        }

        let transferred =
            transfer_session_to_console(target_session_id, current_console.session_id, &cred.password)
                .await;
        let _ = child.kill().await;
        let _ = child.wait().await;

        if !transferred {
            return failed_rdp_result(
                req.operation_id,
                MessageType::RdpUnlock,
                "transfer",
                ErrorCode::RdpTsconFailed,
                "WTSConnectSession 与 tscon 均未能完成授权会话控制台转移",
            );
        }

        // 控制台转移成功后立即唤醒 Helper 监管协程拉起桌面执行器，并短暂等待其就绪。
        native.wake_windows_helper();
        let helper_deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < helper_deadline {
            let snap = native.snapshot();
            if snap.desktop_state == "unlocked" && snap.helper_state == "ready" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }

        let detail = json!({
            "ok": true,
            "session_id": target_session_id,
            "console_session_id": current_console.session_id,
            "session_transferred": true,
            "single_session_per_user": preflight.single_session_per_user,
        });
        DesktopResult {
            operation_id: req.operation_id,
            kind: MessageType::RdpUnlock,
            ok: true,
            stage: "session_attached".into(),
            code: None,
            detail: to_raw_value(&detail).ok(),
        }
    }

    /// 在 Session 0 内借由活动控制台用户令牌调用 `LockWorkStation` 锁定本机屏幕。
    fn lock_console_session_from_service(session_id: u32) -> bool {
        if session_id == 0 || session_id == 0xFFFF_FFFF {
            return false;
        }
        unsafe {
            let mut token: isize = 0;
            if WTSQueryUserToken(session_id, &mut token) == 0 || token == 0 {
                return false;
            }
            let rundll = std::env::var("SystemRoot")
                .map(|r| format!("{r}\\System32\\rundll32.exe"))
                .unwrap_or_else(|_| r"C:\Windows\System32\rundll32.exe".into());
            let mut cmdline = to_wide_null(&format!("\"{rundll}\" user32.dll,LockWorkStation"));
            let mut desktop = to_wide_null(r"winsta0\default");
            let mut si: StartupInfoW = std::mem::zeroed();
            si.cb = std::mem::size_of::<StartupInfoW>() as u32;
            si.desktop = desktop.as_mut_ptr();
            let mut pi: ProcessInformation = std::mem::zeroed();
            let ok = CreateProcessAsUserW(
                token,
                std::ptr::null(),
                cmdline.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                CREATE_NO_WINDOW,
                std::ptr::null(),
                std::ptr::null(),
                &si,
                &mut pi,
            );
            CloseHandle(token);
            if ok != 0 {
                if pi.thread != 0 {
                    CloseHandle(pi.thread);
                }
                if pi.process != 0 {
                    CloseHandle(pi.process);
                }
                true
            } else {
                false
            }
        }
    }

    /// 处理 `rdp.lock`：优先委托交互桌面 Helper 锁屏，未就绪时由 Session 0 Core 直接锁定控制台会话。
    pub async fn handle_lock(native: &Arc<NativeHelperBridge>, operation_id: String) -> DesktopResult {
        if native.snapshot().helper_state == "ready" {
            if let Ok(val) = native
                .call_method(
                    "rdp.lock",
                    json!({ "operation_id": operation_id }),
                    Duration::from_secs(12),
                )
                .await
            {
                if val.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                    return DesktopResult {
                        operation_id,
                        kind: MessageType::RdpLock,
                        ok: true,
                        stage: "locked".into(),
                        code: None,
                        detail: to_raw_value(&val).ok(),
                    };
                }
            }
        }

        let console_id = unsafe { WTSGetActiveConsoleSessionId() };
        if lock_console_session_from_service(console_id) {
            let detail = json!({
                "ok": true,
                "console_session_id": console_id,
                "locked": true,
            });
            DesktopResult {
                operation_id,
                kind: MessageType::RdpLock,
                ok: true,
                stage: "locked".into(),
                code: None,
                detail: to_raw_value(&detail).ok(),
            }
        } else {
            failed_rdp_result(
                operation_id,
                MessageType::RdpLock,
                "lock",
                ErrorCode::RdpConnection,
                "未能锁定当前 Windows 控制台会话",
            )
        }
    }
}
