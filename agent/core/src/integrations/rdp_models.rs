//! Core 侧 Session 0 合法授权 RDP 预检、一次性凭据与会话枚举的数据模型定义。

use serde::{Deserialize, Serialize};

/// 控制端一次性票据兑换返回的授权 RDP 凭据模型（`Drop` 时自动清零敏感密码内存）。
#[derive(Debug, Default, Deserialize)]
pub struct CoreRdpCredential {
    /// 目标授权登录用户名。
    #[serde(default)]
    pub username: String,
    /// 可选域或本地机器前缀。
    #[serde(default)]
    pub domain: String,
    /// 授权账户密码（仅在内存短存，析构自动清零）。
    #[serde(default)]
    pub password: String,
    /// RDP 服务端口。
    #[serde(default)]
    pub rdp_port: u16,
}

impl Drop for CoreRdpCredential {
    fn drop(&mut self) {
        // 析构前逐字节清零密码缓冲区，避免敏感明文滞留进程堆内存。
        unsafe {
            for byte in self.password.as_bytes_mut() {
                std::ptr::write_volatile(byte, 0);
            }
        }
        self.password.clear();
    }
}

/// RDP 预检报告中展示的控制台会话摘要模型（对齐 Web 前端 `RDPPreflight.console_session`）。
#[derive(Debug, Clone, Default, Serialize)]
pub struct CoreRdpPreflightConsole {
    /// 活动控制台会话 ID。
    pub id: u32,
    /// 控制台当前锁屏/解锁状态（`unlocked` / `locked` / `none` / `unknown`）。
    pub state: String,
    /// 控制台当前登录用户名。
    pub username: String,
}

/// Core 侧 Windows RDP 预检结果报告模型（同时兼容前端 `RDPPreflight` 与控制端白名单）。
#[derive(Debug, Clone, Default, Serialize)]
pub struct CoreRdpPreflightReport {
    /// 整体预检是否通过。
    pub ok: bool,
    /// 预检综合就绪标志。
    pub preflight_ok: bool,
    /// Windows 版本号（如 `Windows 10.0.22631`）。
    pub os_version: String,
    /// Windows 版本分支（如 `Professional`）。
    pub edition: String,
    /// 当前 Windows 版本是否支持 RDP 宿主。
    pub supported: bool,
    /// 前端兼容字段：当前 Windows 版本是否支持 RDP 宿主。
    pub rdp_supported: bool,
    /// 当前 Core 进程是否运行在 Session 0 且具备 SYSTEM 服务身份。
    pub service_mode: bool,
    /// 是否具备服务侧执行能力。
    pub service_capable: bool,
    /// 是否存在已就绪的交互桌面会话。
    pub interactive_capable: bool,
    /// 注册表 `fDenyTSConnections` 是否已开启 RDP。
    pub rdp_enabled: bool,
    /// `TermService` 远程桌面服务是否正在运行。
    pub service_running: bool,
    /// 前端兼容字段：`TermService` 远程桌面服务是否正在运行。
    pub termservice_running: bool,
    /// 防火墙放行或环回策略探测状态。
    pub firewall_ok: bool,
    /// 前端展示字段：RDP 入站规则是否对外部开放（`Some(false)` 表示仅本机安全，`None` 表示未知）。
    pub firewall_rdp_inbound_open: Option<bool>,
    /// 是否强制要求 NLA 网络级认证。
    pub nla_required: bool,
    /// 系统是否启用空密码网络登录限制。
    pub blank_password_restricted: bool,
    /// 系统是否启用单用户单会话策略。
    pub single_session_per_user: bool,
    /// 前端兼容字段：单用户单会话策略状态。
    pub single_session: bool,
    /// `127.0.0.1:<port>` 环回端口是否可达。
    pub port_reachable: bool,
    /// 受信任的 `wfreerdp.exe` 是否可用。
    pub client_available: bool,
    /// 本机 RDP TLS 证书指纹是否可用。
    pub certificate_available: bool,
    /// 交流电自动睡眠超时（分钟，`None` 表示未知）。
    pub sleep_ac_minutes: Option<i32>,
    /// 电池自动睡眠超时（分钟，`None` 表示未知）。
    pub sleep_dc_minutes: Option<i32>,
    /// 当前活动物理控制台会话摘要。
    pub console_session: CoreRdpPreflightConsole,
    /// 失败时的错误摘要（成功为空字符串）。
    pub error: String,
}

/// Windows 活动控制台会话的基础信息模型。
#[derive(Debug, Clone, Default)]
pub struct CoreRdpConsoleInfo {
    /// 当前活动控制台会话 ID（`0` 或 `0xFFFF_FFFF` 表示无有效控制台会话）。
    pub session_id: u32,
    /// 控制台当前已登录用户名（无登录用户时为空）。
    pub username: String,
    /// 控制台当前已登录用户的字符串 SID（无用户或查询失败时为空）。
    pub user_sid: String,
}

/// `WTSEnumerateSessionsW` 枚举得到的单条终端服务会话快照模型。
#[derive(Debug, Clone, Copy)]
pub struct CoreRdpSessionEntry {
    /// 会话 ID。
    pub session_id: u32,
    /// 会话连接状态（`0` 对应 `WTSActive`）。
    pub state: u32,
}

/// Win32 `WTSEnumerateSessionsW` 返回的原始会话信息结构体（仅 Windows 编译）。
#[cfg(windows)]
#[repr(C)]
pub struct WtsSessionInfoW {
    /// 会话 ID。
    pub session_id: u32,
    /// 终端站名称宽字符指针。
    pub win_station_name: *mut u16,
    /// 会话状态值。
    pub state: u32,
}

/// Win32 `SID_AND_ATTRIBUTES` 结构体（仅 Windows 编译）。
#[cfg(windows)]
#[repr(C)]
pub struct SidAndAttributes {
    /// 二进制 SID 指针。
    pub sid: *mut core::ffi::c_void,
    /// 属性标志位。
    pub attributes: u32,
}

/// Win32 `TOKEN_USER` 结构体，用于提取会话令牌对应的用户 SID（仅 Windows 编译）。
#[cfg(windows)]
#[repr(C)]
pub struct TokenUser {
    /// 令牌关联的用户 SID 与属性。
    pub user: SidAndAttributes,
}

/// Win32 `STARTUPINFOW` 结构体，用于 `CreateProcessAsUserW` 指定目标交互桌面（仅 Windows 编译）。
#[cfg(windows)]
#[repr(C)]
pub struct StartupInfoW {
    /// 结构体字节大小。
    pub cb: u32,
    /// 保留字段。
    pub reserved: *mut u16,
    /// 目标窗口站与桌面名（如 `winsta0\default`）。
    pub desktop: *mut u16,
    /// 控制台标题。
    pub title: *mut u16,
    /// 初始窗口 X 坐标。
    pub x: u32,
    /// 初始窗口 Y 坐标。
    pub y: u32,
    /// 初始窗口宽度。
    pub x_size: u32,
    /// 初始窗口高度。
    pub y_size: u32,
    /// 控制台列数。
    pub x_count_chars: u32,
    /// 控制台行数。
    pub y_count_chars: u32,
    /// 填充属性。
    pub fill_attribute: u32,
    /// 启动标志位。
    pub flags: u32,
    /// 窗口显示状态。
    pub show_window: u16,
    /// 保留字节数。
    pub cb_reserved2: u16,
    /// 保留指针。
    pub lp_reserved2: *mut u8,
    /// 标准输入句柄。
    pub std_input: isize,
    /// 标准输出句柄。
    pub std_output: isize,
    /// 标准错误句柄。
    pub std_error: isize,
}

/// Win32 `PROCESS_INFORMATION` 结构体，接收 `CreateProcessAsUserW` 创建结果（仅 Windows 编译）。
#[cfg(windows)]
#[repr(C)]
pub struct ProcessInformation {
    /// 进程句柄。
    pub process: isize,
    /// 主线程句柄。
    pub thread: isize,
    /// 进程 PID。
    pub process_id: u32,
    /// 主线程 ID。
    pub thread_id: u32,
}
