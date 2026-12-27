//! Windows Chrome/Edge Native Messaging Host 与 `\\.\pipe\GhostHandChromeBridge` 管道桥接实现
//! （对齐 Go 1.0 `chrome_bridge_windows.go` 与 `browser_tools_windows.go`）。

use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use gh_protocol::{
    TOOL_BROWSER_ACT, TOOL_BROWSER_EVAL, TOOL_BROWSER_INSPECT, TOOL_BROWSER_READ, TOOL_BROWSER_TABS,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot, watch, Mutex, Notify};

use crate::ipc::NativeHelperBridge;

/// 判断给定内部工具名是否由 Chrome/Edge 扩展 Native Messaging 直接执行。
pub fn is_extension_browser_tool(name: &str) -> bool {
    matches!(
        name,
        TOOL_BROWSER_TABS
            | TOOL_BROWSER_INSPECT
            | TOOL_BROWSER_READ
            | TOOL_BROWSER_ACT
            | TOOL_BROWSER_EVAL
    )
}

/// Chrome/Edge Native Messaging 桥接命名管道名称（与 Go 1.0 一致）。
pub const BROWSER_BRIDGE_PIPE: &str = r"\\.\pipe\GhostHandChromeBridge";

/// 单条发往扩展的请求帧最大字节数（512 KiB）。
pub const BROWSER_MAX_REQUEST_BYTES: usize = 512 << 10;

/// 单条来自扩展的响应帧最大字节数（8 MiB）。
pub const BROWSER_MAX_RESPONSE_BYTES: usize = 8 << 20;

/// 扩展响应帧解析结构（对齐 `agent/chrome-extension/background.js` 与 Go `browserResponse`）。
#[derive(Debug, Clone, Deserialize)]
pub struct BrowserBridgeReply {
    #[serde(rename = "requestId", default)]
    pub request_id: String,
    #[serde(rename = "Code", default)]
    pub code: String,
    #[serde(rename = "Status", default)]
    pub status: bool,
    #[serde(rename = "TabId", default)]
    pub tab_id: Option<i64>,
    #[serde(rename = "Url", default)]
    pub url: String,
    #[serde(rename = "Title", default)]
    pub title: String,
    #[serde(rename = "Data", default)]
    pub data: Value,
    #[serde(rename = "Error", default)]
    pub error: String,
}

#[derive(Debug, Serialize)]
struct BrowserBridgeRequest {
    #[serde(rename = "requestId", skip_serializing_if = "String::is_empty")]
    request_id: String,
    code: String,
    #[serde(rename = "tabId", skip_serializing_if = "Option::is_none")]
    tab_id: Option<i64>,
    #[serde(rename = "frameId", skip_serializing_if = "Option::is_none")]
    frame_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<Value>,
}

struct ConnectedBrowserPeer {
    #[allow(dead_code)]
    peer_id: u64,
    browser: String,
    outbound: mpsc::Sender<Vec<u8>>,
    waiting: Arc<std::sync::Mutex<HashMap<String, oneshot::Sender<BrowserBridgeReply>>>>,
}

/// Core 进程内全局 Windows 浏览器 Native Messaging 桥接注册表。
pub struct WindowsBrowserBridge {
    peers: RwLock<Vec<Arc<ConnectedBrowserPeer>>>,
    changed: Notify,
    launch_guard: Mutex<()>,
}

static GLOBAL_BROWSER_BRIDGE: OnceLock<Arc<WindowsBrowserBridge>> = OnceLock::new();

/// 获取全局 `WindowsBrowserBridge` 单例实例。
pub fn windows_browser_bridge() -> Arc<WindowsBrowserBridge> {
    Arc::clone(GLOBAL_BROWSER_BRIDGE.get_or_init(|| {
        Arc::new(WindowsBrowserBridge {
            peers: RwLock::new(Vec::new()),
            changed: Notify::new(),
            launch_guard: Mutex::new(()),
        })
    }))
}

impl WindowsBrowserBridge {
    /// 判断指定浏览器（`chrome` / `edge`）当前是否已有活跃的 Native Messaging 扩展连接。
    pub fn is_connected(&self, browser: &str) -> bool {
        let target = normalize_browser_name(browser);
        self.peers
            .read()
            .expect("browser bridge lock")
            .iter()
            .any(|p| p.browser == target)
    }

    /// 判断是否存在任意活跃的 Native Messaging 扩展连接。
    pub fn has_any_connected(&self) -> bool {
        !self.peers.read().expect("browser bridge lock").is_empty()
    }

    /// 在指定超时内等待目标浏览器的 Native Messaging 扩展上线。
    pub async fn wait_connected(&self, browser: &str, timeout: Duration) -> bool {
        if self.is_connected(browser) {
            return true;
        }
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.changed.notified();
            if self.is_connected(browser) {
                return true;
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return false;
            }
            let _ = tokio::time::timeout(deadline - now, notified).await;
            if self.is_connected(browser) {
                return true;
            }
        }
    }

    fn latest_peer(&self, browser: &str) -> Option<Arc<ConnectedBrowserPeer>> {
        let target = normalize_browser_name(browser);
        self.peers
            .read()
            .expect("browser bridge lock")
            .iter()
            .rev()
            .find(|p| p.browser == target)
            .cloned()
    }

    /// 向指定浏览器的最新活跃扩展连接发送一条 Native Messaging 指令并等待同 `requestId` 响应。
    pub async fn call_command(
        &self,
        browser: &str,
        code: &str,
        tab_id: Option<i64>,
        frame_id: Option<i64>,
        data: Option<Value>,
        timeout: Duration,
    ) -> Result<BrowserBridgeReply, String> {
        let peer = self
            .latest_peer(browser)
            .ok_or_else(|| format!("未检测到已连接的 {browser} Native Messaging 扩展"))?;
        let request_id = gh_protocol::new_id();
        let req = BrowserBridgeRequest {
            request_id: request_id.clone(),
            code: code.to_owned(),
            tab_id,
            frame_id,
            data,
        };
        let encoded = serde_json::to_vec(&req).map_err(|e| format!("encode browser request: {e}"))?;
        if encoded.is_empty() || encoded.len() > BROWSER_MAX_REQUEST_BYTES {
            return Err("浏览器请求超出大小上限".into());
        }
        let (tx, rx) = oneshot::channel();
        peer.waiting
            .lock()
            .expect("browser waiting lock")
            .insert(request_id.clone(), tx);

        if peer.outbound.send(encoded).await.is_err() {
            peer.waiting
                .lock()
                .expect("browser waiting lock")
                .remove(&request_id);
            return Err("浏览器扩展连接已断开".into());
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(reply)) => {
                if reply.code != code {
                    return Err("浏览器返回了不匹配的操作结果".into());
                }
                if !reply.status {
                    return Err(if reply.error.trim().is_empty() {
                        "浏览器操作失败".into()
                    } else {
                        reply.error
                    });
                }
                Ok(reply)
            }
            Ok(Err(_)) => Err("浏览器扩展连接已断开".into()),
            Err(_) => {
                peer.waiting
                    .lock()
                    .expect("browser waiting lock")
                    .remove(&request_id);
                if let Ok(cancel_bytes) = serde_json::to_vec(&BrowserBridgeRequest {
                    request_id,
                    code: "Browser.cancel".into(),
                    tab_id: None,
                    frame_id: None,
                    data: None,
                }) {
                    let _ = peer.outbound.try_send(cancel_bytes);
                }
                Err("E_TIMEOUT".into())
            }
        }
    }

    /// 安装完成后请求已连接扩展关闭安装向导标签页。
    pub async fn close_extensions_tabs(&self, browser: &str, install_token: &str) -> bool {
        if install_token.trim().is_empty() || !self.is_connected(browser) {
            return false;
        }
        self.call_command(
            browser,
            "Chrome.CloseExtensionsTabs",
            None,
            None,
            Some(json!({ "install_token": install_token })),
            Duration::from_secs(2),
        )
        .await
        .ok()
        .and_then(|r| r.data.get("Closed").or_else(|| r.data.get("closed")).and_then(Value::as_i64))
        .unwrap_or(0)
            > 0
    }

    /// 卸载时优先通知已连接扩展自行卸载（`Chrome.UninstallSelf`）并等待其断开。
    pub async fn uninstall_connected(&self, browser: &str) -> bool {
        if !self.is_connected(browser) {
            return false;
        }
        let ok = self
            .call_command(
                browser,
                "Chrome.UninstallSelf",
                None,
                None,
                None,
                Duration::from_secs(3),
            )
            .await
            .is_ok();
        if !ok {
            return false;
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while self.is_connected(browser) && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        !self.is_connected(browser)
    }

    /// 仅通过 Chrome/Edge 扩展 Native Messaging 执行 `browser.tabs` / `browser.inspect` /
    /// `browser.read` / `browser.act` / `browser.eval`：
    /// 若扩展尚未连接，先尝试以命令拉起用户浏览器并等待扩展回连，绝不静默回退到空白 CDP 实例；
    /// 等待超时或拉起失败时返回明确的 `E_BROWSER_*` 错误码提示安装或打开插件。
    pub async fn execute_browser_mcp_tool(
        &self,
        tool_name: &str,
        args: &serde_json::Map<String, Value>,
        native: &NativeHelperBridge,
    ) -> Result<Value, String> {
        let code = resolve_browser_extension_command(tool_name, args)
            .ok_or_else(|| "E_TOOL_ARGUMENTS".to_owned())?;
        let browser = args
            .get("browser")
            .and_then(Value::as_str)
            .map(normalize_browser_name)
            .unwrap_or("chrome");

        if !self.is_connected(browser) {
            self.ensure_extension_connected(browser, native).await?;
        }

        let tab_id = args.get("tab_id").and_then(Value::as_i64);
        let frame_id = args.get("frame_id").and_then(Value::as_i64);
        let reply = self
            .call_command(
                browser,
                code,
                tab_id,
                frame_id,
                Some(Value::Object(args.clone())),
                Duration::from_secs(58),
            )
            .await?;

        Ok(format_browser_tool_reply(tool_name, args, reply))
    }

    /// 尝试拉起用户 Chrome/Edge 浏览器并等待 GhostHand Native Messaging 扩展回连。
    async fn ensure_extension_connected(
        &self,
        browser: &str,
        native: &NativeHelperBridge,
    ) -> Result<(), String> {
        let _guard = self.launch_guard.lock().await;
        if self.is_connected(browser) {
            return Ok(());
        }
        // 若本地已有扩展解包目录，先刷新清单与注册表指向当前 Core 可执行文件。
        let browser_owned = browser.to_owned();
        let _ = tokio::task::spawn_blocking(move || {
            crate::integrations::browser::refresh_windows_browser_host_if_unpacked(&browser_owned);
        })
        .await;

        // 优先经 Helper 在桌面用户会话通过 ShellExecute 拉起日常浏览器；不可用时直接由 Core 跨会话/同会话命令拉起。
        let mut need_core_launch = false;
        if native.snapshot().supports_method("browser.launch") {
            match native
                .call_method(
                    "browser.launch",
                    json!({ "browser": browser }),
                    Duration::from_secs(8),
                )
                .await
            {
                Ok(reply) if reply.get("ok") == Some(&Value::Bool(false)) => {
                    let code = reply
                        .get("code")
                        .and_then(Value::as_str)
                        .unwrap_or("E_BROWSER_LAUNCH_FAILED");
                    if code.starts_with("E_BROWSER_NOT_INSTALLED") {
                        return Err("E_BROWSER_NOT_INSTALLED".into());
                    }
                    if code.starts_with("E_DESKTOP_LOCKED")
                        || code.starts_with("E_BROWSER_DESKTOP_LOCKED")
                    {
                        return Err("E_BROWSER_DESKTOP_LOCKED".into());
                    }
                    tracing::debug!(browser, code, "helper browser.launch returned error; falling back to core command launch");
                    need_core_launch = true;
                }
                Ok(_) => {}
                Err(err) if err.starts_with("E_BROWSER_NOT_INSTALLED") => {
                    return Err("E_BROWSER_NOT_INSTALLED".into());
                }
                Err(err) if err.starts_with("E_DESKTOP_LOCKED") => {
                    return Err("E_BROWSER_DESKTOP_LOCKED".into());
                }
                Err(err) => {
                    tracing::debug!(browser, error = %err, "helper browser.launch unavailable; falling back to core command launch");
                    need_core_launch = true;
                }
            }
        } else {
            need_core_launch = true;
        }

        if need_core_launch {
            let browser_name = browser.to_owned();
            let direct = tokio::task::spawn_blocking(move || {
                crate::integrations::browser::launch_windows_browser_command(&browser_name)
            })
            .await
            .map_err(|_| "E_BROWSER_LAUNCH_FAILED".to_owned())?;
            if let Err(err) = direct {
                return Err(err);
            }
        }

        if self.wait_connected(browser, Duration::from_secs(10)).await {
            native.set_browser_bridge_ready(true);
            return Ok(());
        }
        Err("E_BROWSER_EXTENSION_NOT_CONNECTED".into())
    }

    /// 若目标浏览器已有活跃 Native Messaging 连接，则直接通过 Native Messaging 执行
    /// `browser.tabs` / `browser.inspect` / `browser.read` / `browser.act` / `browser.eval`；
    /// 返回 `None` 表示当前无 Native Messaging 连接。
    pub async fn try_execute_mcp_tool(
        &self,
        tool_name: &str,
        args: &serde_json::Map<String, Value>,
    ) -> Option<Result<Value, String>> {
        if !is_extension_browser_tool(tool_name) {
            return None;
        }
        let browser = args
            .get("browser")
            .and_then(Value::as_str)
            .map(normalize_browser_name)
            .unwrap_or("chrome");
        if !self.is_connected(browser) {
            return None;
        }
        let Some(code) = resolve_browser_extension_command(tool_name, args) else {
            return Some(Err("E_TOOL_ARGUMENTS".into()));
        };

        let tab_id = args.get("tab_id").and_then(Value::as_i64);
        let frame_id = args.get("frame_id").and_then(Value::as_i64);
        let reply = match self
            .call_command(
                browser,
                code,
                tab_id,
                frame_id,
                Some(Value::Object(args.clone())),
                Duration::from_secs(58),
            )
            .await
        {
            Ok(r) => r,
            Err(err) => return Some(Err(err)),
        };

        Some(Ok(format_browser_tool_reply(tool_name, args, reply)))
    }

    #[cfg(windows)]
    fn register_peer(&self, peer: Arc<ConnectedBrowserPeer>, native: &NativeHelperBridge) {
        {
            let mut list = self.peers.write().expect("browser bridge lock");
            list.push(peer);
        }
        native.set_browser_bridge_ready(true);
        self.changed.notify_waiters();
    }

    #[cfg(windows)]
    fn unregister_peer(&self, peer_id: u64, native: &NativeHelperBridge) {
        let still_any = {
            let mut list = self.peers.write().expect("browser bridge lock");
            list.retain(|p| p.peer_id != peer_id);
            !list.is_empty()
        };
        native.set_browser_bridge_ready(still_any);
        self.changed.notify_waiters();
    }
}

fn normalize_browser_name(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "edge" | "msedge" => "edge",
        _ => "chrome",
    }
}

fn browser_tab_command(action: &str) -> Option<&'static str> {
    match action {
        "list" => Some("Chrome.ListTabs"),
        "open" | "navigate" => Some("Chrome.OpenUrl"),
        "activate" => Some("Chrome.SwitchTab"),
        "close" => Some("Chrome.CloseTab"),
        "reload" => Some("Chrome.Refresh"),
        "back" => Some("Chrome.GoBack"),
        "forward" => Some("Chrome.GoForward"),
        _ => None,
    }
}

fn resolve_browser_extension_command(
    tool_name: &str,
    args: &serde_json::Map<String, Value>,
) -> Option<&'static str> {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let has_locator = args.contains_key("gh_id")
        || args
            .get("text")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
        || args
            .get("xpath")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        || args
            .get("selector")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());

    match tool_name {
        TOOL_BROWSER_TABS => browser_tab_command(action),
        TOOL_BROWSER_INSPECT => Some("Chrome.InspectDOM"),
        TOOL_BROWSER_READ => Some("Chrome.ReadPage"),
        TOOL_BROWSER_ACT => {
            if action == "scroll" && has_locator {
                Some("Chrome.ScrollToView")
            } else {
                browser_dom_command(action).or_else(|| browser_tab_command(action))
            }
        }
        TOOL_BROWSER_EVAL => Some("Chrome.EvaluateJS"),
        _ => None,
    }
}

fn format_browser_tool_reply(
    tool_name: &str,
    args: &serde_json::Map<String, Value>,
    mut reply: BrowserBridgeReply,
) -> Value {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let is_screenshot = matches!(action, "screenshot_tab" | "screenshot_element");
    if tool_name == TOOL_BROWSER_ACT && is_screenshot {
        if let Some(obj) = reply.data.as_object_mut() {
            if let Some(tab_id) = reply.tab_id {
                obj.entry("tab_id".to_owned()).or_insert_with(|| json!(tab_id));
            }
            if !reply.url.is_empty() {
                obj.entry("url".to_owned()).or_insert_with(|| json!(reply.url));
            }
            if !reply.title.is_empty() {
                obj.entry("title".to_owned())
                    .or_insert_with(|| json!(reply.title));
            }
        }
        return reply.data;
    }
    if tool_name == TOOL_BROWSER_ACT && reply.tab_id.is_some() {
        return json!({
            "tab_id": reply.tab_id,
            "url": reply.url,
            "title": reply.title,
            "data": reply.data,
        });
    }
    reply.data
}

fn browser_dom_command(action: &str) -> Option<&'static str> {
    match action {
        "inspect" => Some("Chrome.InspectDOM"),
        "list_frames" => Some("Chrome.ListFrames"),
        "click" => Some("Chrome.Click"),
        "double_click" => Some("Chrome.DoubleClick"),
        "right_click" => Some("Chrome.RightClick"),
        "click_link" => Some("Chrome.ClickByLinkText"),
        "fill" => Some("Chrome.SetValue"),
        "clear" => Some("Chrome.Clear"),
        "press_key" => Some("Chrome.PressKey"),
        "select" => Some("Chrome.SetSelect"),
        "check" => Some("Chrome.setRadioCheckBox"),
        "hover" => Some("Chrome.Hover"),
        "focus" => Some("Chrome.Focus"),
        "scroll" => Some("Chrome.ScrollPage"),
        "scroll_to_view" => Some("Chrome.ScrollToView"),
        "wait" => Some("Chrome.Wait"),
        "switch_frame" => Some("Chrome.SwitchToFrame"),
        "switch_top_frame" => Some("Chrome.SwitchToTopFrame"),
        "get_text" => Some("Chrome.GetText"),
        "get_html" => Some("Chrome.GetinnerHTML"),
        "get_attr" => Some("Chrome.GetAttributes"),
        "get_similar" => Some("Chrome.GetSimilar"),
        "exists" => Some("Chrome.Exists"),
        "get_value" => Some("Chrome.GetValue"),
        "get_select" => Some("Chrome.GetSelect"),
        "get_options" => Some("Chrome.GetSelectOptions"),
        "get_checked" => Some("Chrome.getRadioCheckBoxStatus"),
        "get_rect" => Some("Chrome.GetRectangleByXpath"),
        "get_parent" => Some("Chrome.GetParentElement"),
        "get_children" => Some("Chrome.GetChildElement"),
        "get_siblings" => Some("Chrome.GetSiblingElement"),
        "get_title" => Some("Chrome.GetTitle"),
        "get_url" => Some("Chrome.GetUrl"),
        "get_source" => Some("Chrome.GetViewSource"),
        "cookie_get" => Some("Chrome.GetCookie"),
        "cookie_set" => Some("Chrome.SetCookie"),
        "batch" => Some("Chrome.BatchExecute"),
        "screenshot_element" => Some("Chrome.ScreenShotToBase64"),
        "screenshot_tab" => Some("Chrome.CaptureVisibleTab"),
        _ => None,
    }
}

/// 以 Chrome/Edge Native Messaging Host 身份运行：连接 `\\.\pipe\GhostHandChromeBridge` 并双向转发
/// 4 字节小端长度前缀 JSON 帧（对齐 Go `runNativeMessagingHost`）。
pub async fn run_native_messaging_host() -> Result<(), String> {
    #[cfg(windows)]
    {
        win_bridge::run_host_stdio_proxy().await
    }
    #[cfg(not(windows))]
    {
        Ok(())
    }
}

/// 在 Windows Core 主进程中启动 `\\.\pipe\GhostHandChromeBridge` 命名管道服务端协程。
pub fn spawn_windows_browser_bridge(
    native: Arc<NativeHelperBridge>,
    shutdown_rx: watch::Receiver<bool>,
) -> Option<tokio::task::JoinHandle<()>> {
    #[cfg(windows)]
    {
        Some(tokio::spawn(win_bridge::run_bridge_pipe_server(
            windows_browser_bridge(),
            native,
            shutdown_rx,
        )))
    }
    #[cfg(not(windows))]
    {
        let _ = (native, shutdown_rx);
        None
    }
}

#[cfg(windows)]
mod win_bridge {
    use std::collections::HashMap;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, RawHandle};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use serde_json::{json, Value};
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
    use tokio::net::windows::named_pipe::NamedPipeClient;
    use tokio::sync::{mpsc, watch};

    use super::{
        BrowserBridgeReply, ConnectedBrowserPeer, WindowsBrowserBridge, BROWSER_BRIDGE_PIPE,
        BROWSER_MAX_REQUEST_BYTES, BROWSER_MAX_RESPONSE_BYTES,
    };
    use crate::integrations::browser::BROWSER_EXTENSION_ID;
    use crate::ipc::windows_helper::{create_windows_pipe_server, strip_verbatim_prefix};
    use crate::ipc::NativeHelperBridge;

    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const ERROR_PIPE_BUSY: i32 = 231;
    // 匹配服务端 SDDL 对交互用户（IU）授予的精确权限掩码（0x12019b），去掉 FILE_CREATE_PIPE_INSTANCE（0x0004），
    // 避免 tokio::ClientOptions 默认请求 GENERIC_WRITE（含 0x0004）导致非提权 Chrome 连接报 ERROR_ACCESS_DENIED。
    const PIPE_CLIENT_ACCESS: u32 = 0x0012_019b;
    const OPEN_EXISTING: u32 = 3;
    const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
    const SECURITY_SQOS_PRESENT: u32 = 0x0010_0000;
    const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;
    const INVALID_HANDLE_VALUE: isize = -1;

    static PEER_SEQ: AtomicU64 = AtomicU64::new(1);

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateFileW(
            file_name: *const u16,
            desired_access: u32,
            share_mode: u32,
            security_attributes: *const core::ffi::c_void,
            creation_disposition: u32,
            flags_and_attributes: u32,
            template_file: isize,
        ) -> isize;
        fn GetNamedPipeClientProcessId(pipe: isize, client_process_id: *mut u32) -> i32;
        fn ProcessIdToSessionId(pid: u32, session_id: *mut u32) -> i32;
        fn OpenProcess(desired_access: u32, inherit_handle: i32, process_id: u32) -> isize;
        fn QueryFullProcessImageNameW(
            process: isize,
            flags: u32,
            exe_name: *mut u16,
            size: *mut u32,
        ) -> i32;
        fn CloseHandle(handle: isize) -> i32;
    }

    fn open_bridge_pipe_client(pipe_name: &str) -> std::io::Result<NamedPipeClient> {
        let wide: Vec<u16> = OsStr::new(pipe_name)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let flags = FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION;
        // SAFETY: `wide` is null-terminated UTF-16 and lives across the synchronous Win32 call.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                PIPE_CLIENT_ACCESS,
                0,
                core::ptr::null(),
                OPEN_EXISTING,
                flags,
                0,
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle == 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: `handle` is an exclusively owned overlapped named-pipe handle opened above.
        match unsafe { NamedPipeClient::from_raw_handle(handle as RawHandle) } {
            Ok(client) => Ok(client),
            Err(err) => {
                unsafe { CloseHandle(handle) };
                Err(err)
            }
        }
    }

    async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R, limit: usize) -> std::io::Result<Vec<u8>> {
        let mut hdr = [0u8; 4];
        reader.read_exact(&mut hdr).await?;
        let len = u32::from_le_bytes(hdr) as usize;
        if len == 0 || len > limit {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid Native Messaging frame length",
            ));
        }
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf).await?;
        Ok(buf)
    }

    async fn write_frame<W: AsyncWrite + Unpin>(
        writer: &mut W,
        payload: &[u8],
        limit: usize,
    ) -> std::io::Result<()> {
        if payload.is_empty() || payload.len() > limit {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "Native Messaging frame exceeds limit",
            ));
        }
        let hdr = (payload.len() as u32).to_le_bytes();
        writer.write_all(&hdr).await?;
        writer.write_all(payload).await?;
        writer.flush().await
    }

    /// Chrome/Edge 拉起的 Native Messaging Host 进程主循环：连接 `\\.\pipe\GhostHandChromeBridge` 并双向代理帧。
    pub async fn run_host_stdio_proxy() -> Result<(), String> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        let client = loop {
            match open_bridge_pipe_client(BROWSER_BRIDGE_PIPE) {
                Ok(c) => break c,
                Err(err) if err.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                    if tokio::time::Instant::now() >= deadline {
                        return Err(format!("timed out connecting to {BROWSER_BRIDGE_PIPE}"));
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(err) => return Err(format!("connect {BROWSER_BRIDGE_PIPE}: {err}")),
            }
        };

        let (mut pipe_read, mut pipe_write) = tokio::io::split(client);
        let mut stdin = tokio::io::stdin();
        let mut stdout = tokio::io::stdout();

        let in_to_pipe = async {
            loop {
                let frame = read_frame(&mut stdin, BROWSER_MAX_RESPONSE_BYTES).await?;
                write_frame(&mut pipe_write, &frame, BROWSER_MAX_RESPONSE_BYTES).await?;
            }
            #[allow(unreachable_code)]
            Ok::<(), std::io::Error>(())
        };
        let pipe_to_out = async {
            loop {
                let frame = read_frame(&mut pipe_read, BROWSER_MAX_REQUEST_BYTES).await?;
                write_frame(&mut stdout, &frame, BROWSER_MAX_REQUEST_BYTES).await?;
            }
            #[allow(unreachable_code)]
            Ok::<(), std::io::Error>(())
        };

        let res = tokio::select! {
            r = in_to_pipe => r,
            r = pipe_to_out => r,
        };
        match res {
            Ok(()) => Ok(()),
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::UnexpectedEof
                        | std::io::ErrorKind::BrokenPipe
                        | std::io::ErrorKind::ConnectionReset
                ) =>
            {
                Ok(())
            }
            Err(err) => Err(err.to_string()),
        }
    }

    fn query_process_image_path(pid: u32) -> Option<PathBuf> {
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle == 0 {
                return None;
            }
            let mut buf = vec![0u16; 32768];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len);
            CloseHandle(handle);
            if ok == 0 || len == 0 {
                return None;
            }
            Some(strip_verbatim_prefix(&PathBuf::from(
                String::from_utf16_lossy(&buf[..len as usize]),
            )))
        }
    }

    fn verify_bridge_client_handle(raw_handle: isize, expected_exe: &PathBuf) -> Option<u32> {
        let mut pid = 0u32;
        let mut session_id = 0u32;
        unsafe {
            if GetNamedPipeClientProcessId(raw_handle, &mut pid) == 0 || pid == 0 {
                return None;
            }
            if ProcessIdToSessionId(pid, &mut session_id) == 0 || session_id == 0 {
                return None;
            }
        }
        let client_exe = query_process_image_path(pid)?;
        if !client_exe
            .to_string_lossy()
            .eq_ignore_ascii_case(&expected_exe.to_string_lossy())
        {
            return None;
        }
        Some(session_id)
    }

    /// Core 侧 `\\.\pipe\GhostHandChromeBridge` 命名管道监听与连接受理循环。
    pub async fn run_bridge_pipe_server(
        bridge: Arc<WindowsBrowserBridge>,
        native: Arc<NativeHelperBridge>,
        mut shutdown_rx: watch::Receiver<bool>,
    ) {
        let expected_exe = match std::env::current_exe() {
            Ok(p) => strip_verbatim_prefix(&p),
            Err(err) => {
                tracing::warn!(error = %err, "cannot resolve current exe for browser bridge");
                return;
            }
        };
        let mut first = true;
        while !*shutdown_rx.borrow() {
            let server = match create_windows_pipe_server(BROWSER_BRIDGE_PIPE, first) {
                Ok(s) => {
                    first = false;
                    s
                }
                Err(err) => {
                    tracing::debug!(error = %err, pipe = BROWSER_BRIDGE_PIPE, "browser bridge pipe create deferred");
                    tokio::select! {
                        _ = shutdown_rx.changed() => break,
                        _ = tokio::time::sleep(Duration::from_secs(2)) => continue,
                    }
                }
            };
            tokio::select! {
                _ = shutdown_rx.changed() => break,
                res = server.connect() => {
                    if let Err(err) = res {
                        tracing::debug!(error = %err, "browser bridge accept failed");
                        continue;
                    }
                    let raw_handle = server.as_raw_handle() as isize;
                    if verify_bridge_client_handle(raw_handle, &expected_exe).is_none() {
                        tracing::warn!("rejected untrusted browser bridge pipe client");
                        continue;
                    }
                    let b = Arc::clone(&bridge);
                    let n = Arc::clone(&native);
                    let s = shutdown_rx.clone();
                    tokio::spawn(async move {
                        serve_browser_peer(server, b, n, s).await;
                    });
                }
            }
        }
    }

    async fn serve_browser_peer(
        server: tokio::net::windows::named_pipe::NamedPipeServer,
        bridge: Arc<WindowsBrowserBridge>,
        native: Arc<NativeHelperBridge>,
        mut shutdown_rx: watch::Receiver<bool>,
    ) {
        let (mut reader, mut writer) = tokio::io::split(server);
        let Ok(Ok(hello_raw)) =
            tokio::time::timeout(Duration::from_secs(4), read_frame(&mut reader, 4096)).await
        else {
            return;
        };
        let Ok(hello) = serde_json::from_slice::<BrowserBridgeReply>(&hello_raw) else {
            return;
        };
        if !hello.status || hello.code != "Browser.connected" || !hello.request_id.is_empty() {
            return;
        }
        let ext_id = hello
            .data
            .get("extensionId")
            .and_then(Value::as_str)
            .unwrap_or("");
        let browser = hello
            .data
            .get("browser")
            .and_then(Value::as_str)
            .unwrap_or("");
        if ext_id != BROWSER_EXTENSION_ID || !matches!(browser, "chrome" | "edge") {
            return;
        }

        let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(32);
        let writer_task = tokio::spawn(async move {
            while let Some(payload) = out_rx.recv().await {
                if write_frame(&mut writer, &payload, BROWSER_MAX_REQUEST_BYTES)
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });

        let peer_id = PEER_SEQ.fetch_add(1, Ordering::SeqCst);
        let waiting = Arc::new(std::sync::Mutex::new(HashMap::new()));
        let peer = Arc::new(ConnectedBrowserPeer {
            peer_id,
            browser: browser.to_owned(),
            outbound: out_tx.clone(),
            waiting: Arc::clone(&waiting),
        });
        bridge.register_peer(Arc::clone(&peer), &native);
        tracing::info!(peer_id, browser, "Windows Chrome/Edge Native Messaging extension connected");

        // 发送初始心跳响应，通知扩展将心跳周期切换为 45 秒。
        if let Ok(ping_bytes) = serde_json::to_vec(&json!({
            "code": "Browser.ping",
            "data": { "heartbeat_sec": 45 }
        })) {
            let _ = out_tx.send(ping_bytes).await;
        }

        let idle_limit = Duration::from_secs(120);
        loop {
            let next = tokio::select! {
                _ = shutdown_rx.changed() => break,
                res = tokio::time::timeout(idle_limit, read_frame(&mut reader, BROWSER_MAX_RESPONSE_BYTES)) => res,
            };
            let Ok(Ok(raw)) = next else { break };
            let Ok(reply) = serde_json::from_slice::<BrowserBridgeReply>(&raw) else {
                break;
            };
            if reply.request_id.is_empty() && reply.code == "Browser.ping" {
                if let Ok(ping_bytes) = serde_json::to_vec(&json!({
                    "code": "Browser.ping",
                    "data": { "heartbeat_sec": 45 }
                })) {
                    if out_tx.send(ping_bytes).await.is_err() {
                        break;
                    }
                }
                continue;
            }
            if !reply.request_id.is_empty() {
                if let Some(tx) = waiting
                    .lock()
                    .expect("browser waiting lock")
                    .remove(&reply.request_id)
                {
                    let _ = tx.send(reply);
                }
            }
        }

        bridge.unregister_peer(peer_id, &native);
        waiting.lock().expect("browser waiting lock").clear();
        drop(out_tx);
        writer_task.abort();
        tracing::info!(peer_id, browser, "Windows Chrome/Edge Native Messaging extension disconnected");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gh_protocol::Platform;

    #[test]
    fn browser_extension_command_mapping_covers_read_and_new_actions() {
        let empty = serde_json::Map::new();
        assert_eq!(
            resolve_browser_extension_command(TOOL_BROWSER_READ, &empty),
            Some("Chrome.ReadPage")
        );
        assert_eq!(
            resolve_browser_extension_command(TOOL_BROWSER_INSPECT, &empty),
            Some("Chrome.InspectDOM")
        );
        assert_eq!(
            resolve_browser_extension_command(TOOL_BROWSER_EVAL, &empty),
            Some("Chrome.EvaluateJS")
        );
        for (action, expected) in [
            ("press_key", "Chrome.PressKey"),
            ("double_click", "Chrome.DoubleClick"),
            ("right_click", "Chrome.RightClick"),
            ("clear", "Chrome.Clear"),
        ] {
            let mut args = serde_json::Map::new();
            args.insert("action".into(), json!(action));
            assert_eq!(
                resolve_browser_extension_command(TOOL_BROWSER_ACT, &args),
                Some(expected)
            );
        }
    }

    #[test]
    fn windows_capabilities_always_expose_extension_browser_tools() {
        let native = NativeHelperBridge::new(&Platform::Windows).snapshot();
        assert_eq!(native.helper_state, "unavailable");
        assert!(!native.browser_bridge_ready);

        let caps = crate::tasks::session::capabilities(
            &Platform::Windows,
            false,
            false,
            false,
            false,
            &native,
        );
        let names: Vec<&str> = caps.report.tools.iter().map(|t| t.name.as_str()).collect();
        for required in [
            TOOL_BROWSER_TABS,
            TOOL_BROWSER_INSPECT,
            TOOL_BROWSER_READ,
            TOOL_BROWSER_ACT,
            TOOL_BROWSER_EVAL,
            gh_protocol::TOOL_BROWSER_EXT_MANAGE,
            gh_protocol::TOOL_WINDOWS,
            gh_protocol::TOOL_WINDOW_CONTROL,
            gh_protocol::TOOL_TERMINAL_OPEN,
            gh_protocol::TOOL_FS_MANAGE,
        ] {
            assert!(
                names.contains(&required),
                "Windows caps.report should expose {required} even before Helper/Chrome connects"
            );
        }
    }
}
