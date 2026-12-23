//! Windows 原生执行器（`GhostHand.Helper.exe`）跨会话监管与 Win32 FFI 数据模型定义。

use std::path::PathBuf;

/// Windows 执行器监管协程配置模型。
#[derive(Debug, Clone)]
pub struct WindowsHelperSupervisorConfig {
    /// `GhostHand.Helper.exe` 的绝对路径。
    pub helper_path: PathBuf,
    /// 与 C# Helper 握手的命名管道短名（不含 `\\.\pipe\` 前缀，如 `ghosthand-core`）。
    pub pipe_short_name: String,
    /// 本次启动生成的随机握手口令。
    pub nonce: String,
}

/// 当前探测到的 Windows 交互桌面会话状态摘要模型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsDesktopSessionSnapshot {
    /// 目标交互会话 ID（`0` 表示当前无活跃交互会话）。
    pub session_id: u32,
    /// 当前桌面锁屏/解锁状态（`unlocked` / `locked` / `no_session`）。
    pub desktop_state: String,
    /// 当前会话已登录用户的字符串 SID（用于校验会话归属）。
    pub user_sid: String,
}

/// Win32 `WTSEnumerateSessionsW` 会话条目结构模型。
#[cfg(windows)]
#[repr(C)]
pub struct WinWtsSessionInfoW {
    /// 会话 ID。
    pub session_id: u32,
    /// 终端站名称指针。
    pub win_station_name: *mut u16,
    /// 会话连接状态。
    pub state: u32,
}

/// Win32 `SID_AND_ATTRIBUTES` 结构模型。
#[cfg(windows)]
#[repr(C)]
pub struct WinSidAndAttributes {
    /// 二进制 SID 指针。
    pub sid: *mut core::ffi::c_void,
    /// 属性标志位。
    pub attributes: u32,
}

/// Win32 `TOKEN_USER` 结构模型。
#[cfg(windows)]
#[repr(C)]
pub struct WinTokenUser {
    /// 令牌关联的用户 SID 信息。
    pub user: WinSidAndAttributes,
}

/// Win32 `SECURITY_ATTRIBUTES` 结构模型，用于为命名管道附加 SDDL 访问控制列表。
#[cfg(windows)]
#[repr(C)]
pub struct WinSecurityAttributes {
    /// 结构体字节长度。
    pub n_length: u32,
    /// 安全描述符指针。
    pub lp_security_descriptor: *mut core::ffi::c_void,
    /// 子进程是否继承句柄。
    pub b_inherit_handle: i32,
}

/// Win32 `STARTUPINFOW` 结构模型，用于指定跨会话拉起进程的目标桌面（`winsta0\default`）。
#[cfg(windows)]
#[repr(C)]
pub struct WinStartupInfoW {
    /// 结构体字节大小。
    pub cb: u32,
    /// 保留字段。
    pub reserved: *mut u16,
    /// 目标窗口站与桌面名称。
    pub desktop: *mut u16,
    /// 窗口标题。
    pub title: *mut u16,
    /// 初始 X 坐标。
    pub x: u32,
    /// 初始 Y 坐标。
    pub y: u32,
    /// 初始宽度。
    pub x_size: u32,
    /// 初始高度。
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

/// Win32 `PROCESS_INFORMATION` 结构模型，接收子进程与主线程句柄。
#[cfg(windows)]
#[repr(C)]
pub struct WinProcessInformation {
    /// 新建进程句柄。
    pub process: isize,
    /// 新建主线程句柄。
    pub thread: isize,
    /// 新建进程 PID。
    pub process_id: u32,
    /// 新建主线程 TID。
    pub thread_id: u32,
}
