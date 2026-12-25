//! Core 原生客户端（Windows Helper / Android APK）IPC 生命周期、心跳刷新、服务事件响应与请求回收实现（对齐 F02/F03）。

use std::sync::{Arc, RwLock};
use std::time::Duration;

use gh_protocol::{now_unix_ms, Platform};
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot, Notify};

use crate::ipc::native_state_models::{NativeHelperBridge, NativeHelperSnapshot};
use crate::ipc::requests::PendingIpcRequests;
use crate::platform::windows::LauncherServiceEvent;

impl NativeHelperSnapshot {
    /// 判断原生客户端是否明确支持指定 MCP 工具；若握手声明了 `supported_tools`，严格以清单为准（Doc 08 §8）。
    pub fn supports_tool(&self, tool_name: &str) -> bool {
        if self.helper_state != "ready" || !self.mcp_ready {
            return false;
        }
        if !self.supported_tools.is_empty() {
            return self.supported_tools.iter().any(|t| t == tool_name);
        }
        true
    }

    /// 判断原生客户端是否明确支持指定 JSON-RPC 方法。
    pub fn supports_method(&self, method_name: &str) -> bool {
        if self.helper_state != "ready" {
            return false;
        }
        if !self.supported_methods.is_empty() {
            return self.supported_methods.iter().any(|m| m == method_name);
        }
        true
    }
}

impl NativeHelperBridge {
    /// 按当前操作系统平台初始化原生客户端桥接状态（绝不未注册即伪报 `ready`）。
    pub fn new(platform: &Platform) -> Self {
        let (helper_state, desktop_state) = match platform {
            Platform::Linux => ("none", "headless"),
            _ => ("unavailable", "no_session"),
        };
        Self {
            state: RwLock::new(NativeHelperSnapshot {
                instance_id: 0,
                helper_state: helper_state.to_owned(),
                desktop_state: desktop_state.to_owned(),
                version: String::new(),
                accessibility_ready: false,
                audio_ready: false,
                mcp_ready: false,
                browser_bridge_ready: false,
                supported_methods: Vec::new(),
                supported_tools: Vec::new(),
                last_heartbeat_ms: 0,
            }),
            outbound: RwLock::new(None),
            state_notify: Arc::new(Notify::new()),
            pending: PendingIpcRequests::new(),
            music_events: tokio::sync::watch::channel(None).0,
            speech_events: tokio::sync::watch::channel(None).0,
            overlay: tokio::sync::watch::channel(None).0,
            online: tokio::sync::watch::channel(false).0,
            controls: tokio::sync::broadcast::channel(16).0,
            helper_wake: Arc::new(Notify::new()),
            helper_restart: Arc::new(Notify::new()),
        }
    }

    /// 返回状态变更通知器，供 WSS 主循环在原生连接上下线时立即上报 `state.update` 与 `caps.report`。
    pub fn state_notifier(&self) -> Arc<Notify> {
        Arc::clone(&self.state_notify)
    }

    /// 返回 Windows Helper 监管唤醒通知器（用于会话变更与 RDP 解锁后立即重检桌面状态）。
    pub fn helper_wake_notifier(&self) -> Arc<Notify> {
        Arc::clone(&self.helper_wake)
    }

    /// 返回 Windows Helper 重启信号通知器。
    pub fn helper_restart_notifier(&self) -> Arc<Notify> {
        Arc::clone(&self.helper_restart)
    }

    /// 触发 Windows Helper 监管协程立即重新检测桌面会话并按需拉起执行器。
    pub fn wake_windows_helper(&self) {
        self.helper_wake.notify_one();
    }

    /// 请求 Windows Helper 监管协程强制重启当前执行器进程。
    pub fn request_windows_helper_restart(&self) {
        self.helper_restart.notify_one();
    }

    /// 更新当前活跃实例的浏览器桥接就绪标记（如安装 Chrome 插件成功后立即生效）。
    pub fn set_browser_bridge_ready(&self, ready: bool) {
        let changed;
        {
            let mut st = self.state.write().expect("native helper state lock");
            if st.helper_state != "ready" {
                return;
            }
            changed = st.browser_bridge_ready != ready;
            st.browser_bridge_ready = ready;
        }
        if changed {
            self.state_notify.notify_one();
        }
    }

    /// 由 Windows Helper 监管协程同步真实桌面状态与可选执行器健康状态（不覆盖已就绪连接，除非显式降级）。
    pub fn update_windows_desktop_status(&self, desktop_state: &str, helper_state: Option<&str>) {
        let changed;
        {
            let mut st = self.state.write().expect("native helper state lock");
            let prev_desktop = st.desktop_state.clone();
            let prev_helper = st.helper_state.clone();
            if matches!(
                desktop_state,
                "headless" | "no_session" | "locked" | "unlocked" | "screen_off" | "unknown"
            ) {
                st.desktop_state = desktop_state.to_owned();
            }
            if let Some(hs) = helper_state {
                if matches!(hs, "none" | "unavailable" | "restarting" | "ready")
                    && (hs != "restarting" || st.helper_state != "ready")
                {
                    st.helper_state = hs.to_owned();
                }
            }
            changed = prev_desktop != st.desktop_state || prev_helper != st.helper_state;
        }
        if changed {
            self.state_notify.notify_one();
        }
    }

    /// 由 Android Helper 监管协程在无 APK IPC 连接时同步真实亮/息屏状态与重启态，不覆盖已就绪的 IPC 连接。
    pub fn update_android_desktop_status(&self, desktop_state: &str, helper_state: Option<&str>) {
        let changed;
        {
            let mut st = self.state.write().expect("native helper state lock");
            if st.helper_state == "ready" {
                return;
            }
            let prev_desktop = st.desktop_state.clone();
            let prev_helper = st.helper_state.clone();
            if matches!(
                desktop_state,
                "headless" | "no_session" | "locked" | "unlocked" | "screen_off" | "unknown"
            ) {
                st.desktop_state = desktop_state.to_owned();
            }
            if let Some(hs) = helper_state {
                if matches!(hs, "none" | "unavailable" | "restarting" | "ready") {
                    st.helper_state = hs.to_owned();
                }
            }
            changed = prev_desktop != st.desktop_state || prev_helper != st.helper_state;
        }
        if changed {
            self.state_notify.notify_one();
        }
    }

    /// 记录原生 Helper/APK 推送的 `audio.state_changed` 事件并唤醒音频运行时等待者。
    pub fn publish_audio_event(&self, instance_id: u64, event: gh_protocol::AudioState) {
        let st = self.state.read().expect("native helper state lock");
        if st.instance_id != instance_id || st.helper_state != "ready" || !st.audio_ready {
            return;
        }
        let channel = match event.channel.as_str() {
            "music" => &self.music_events,
            "tts" => &self.speech_events,
            _ => return,
        };
        channel.send_if_modified(|slot| {
            if let Some((_, last)) = slot.as_ref() {
                if last.session_id == event.session_id && (last.revision > event.revision
                    || (last.revision == event.revision &&
                        matches!(last.state.as_str(), "ended" | "stopped" | "error"))) {
                    return false;
                }
            }
            *slot = Some((instance_id, event));
            true
        });
    }

    pub fn audio_events(&self, channel: &str) -> tokio::sync::watch::Receiver<Option<(u64, gh_protocol::AudioState)>> {
        if channel == "tts" { self.speech_events.subscribe() } else { self.music_events.subscribe() }
    }

    // The state write lock serializes teardown against registration and response matching.
    fn release_instance(&self, instance: u64) {
        *self.outbound.write().expect("native outbound lock") = None;
        self.pending.clear_instance(instance);
        self.music_events.send_replace(None);
        self.speech_events.send_replace(None);
    }

    /// 为已通过认证的原生客户端实例绑定单写者出站发送通道。
    pub fn attach_writer(&self, instance_id: u64, tx: mpsc::Sender<String>) {
        let st = self.state.read().expect("native helper state lock");
        if st.instance_id == instance_id && instance_id > 0 && st.helper_state == "ready" {
            *self.outbound.write().expect("native outbound lock") = Some((instance_id, tx));
        }
    }

    /// 获取当前原生客户端连接与能力快照。
    pub fn snapshot(&self) -> NativeHelperSnapshot {
        self.state.read().expect("native helper state lock").clone()
    }

    /// 基于当前原生客户端快照判断是否支持指定 MCP 工具，供能力路由在调用前快速判定。
    pub fn supports_tool(&self, tool_name: &str) -> bool {
        self.state
            .read()
            .expect("native helper state lock")
            .supports_tool(tool_name)
    }

    /// 在通过 Windows Named Pipe 或 Android LocalSocket 鉴权握手后注册新原生实例并返回实例 ID。
    pub async fn on_registered(
        &self,
        version: String,
        accessibility_ready: bool,
        audio_ready: bool,
        mcp_ready: bool,
        browser_bridge_ready: bool,
    ) -> u64 {
        self.on_registered_with_caps(
            version,
            accessibility_ready,
            audio_ready,
            mcp_ready,
            browser_bridge_ready,
            Vec::new(),
            Vec::new(),
        )
        .await
    }

    /// 注册带显式方法清单与工具清单的原生实例，确保 Core 能力报告严格对齐客户端真实 handler（Doc 08 §8）。
    #[allow(clippy::too_many_arguments)]
    pub async fn on_registered_with_caps(
        &self,
        version: String,
        accessibility_ready: bool,
        audio_ready: bool,
        mcp_ready: bool,
        browser_bridge_ready: bool,
        supported_methods: Vec<String>,
        supported_tools: Vec<String>,
    ) -> u64 {
        let old_instance;
        let next_instance;
        {
            let mut st = self.state.write().expect("native helper state lock");
            old_instance = st.instance_id;
            self.release_instance(old_instance);
            next_instance = old_instance.saturating_add(1);
            st.instance_id = next_instance;
            st.helper_state = "ready".to_owned();
            st.desktop_state = "unlocked".to_owned();
            st.version = version;
            st.accessibility_ready = accessibility_ready;
            st.audio_ready = audio_ready;
            st.mcp_ready = mcp_ready;
            st.browser_bridge_ready = browser_bridge_ready;
            st.supported_methods = supported_methods;
            st.supported_tools = supported_tools;
            st.last_heartbeat_ms = now_unix_ms();
        }
        self.state_notify.notify_one();
        self.helper_wake.notify_one();
        next_instance
    }

    /// 处理来自当前活跃原生实例的心跳通知，忽略旧实例迟到消息。
    pub fn on_heartbeat(
        &self,
        instance_id: u64,
        desktop_state: Option<&str>,
        accessibility_ready: Option<bool>,
    ) -> bool {
        let changed;
        {
            let mut st = self.state.write().expect("native helper state lock");
            if st.instance_id != instance_id || instance_id == 0 || st.helper_state != "ready" {
                return false;
            }
            let prev_ds = st.desktop_state.clone();
            let prev_acc = st.accessibility_ready;
            if let Some(ds) = desktop_state {
                if matches!(
                    ds,
                    "headless" | "no_session" | "locked" | "unlocked" | "screen_off" | "unknown"
                ) {
                    st.desktop_state = ds.to_owned();
                }
            }
            if let Some(acc) = accessibility_ready {
                st.accessibility_ready = acc;
            }
            st.last_heartbeat_ms = now_unix_ms();
            changed = prev_ds != st.desktop_state || prev_acc != st.accessibility_ready;
            if prev_acc != st.accessibility_ready {
                self.helper_wake.notify_one();
            }
        }
        if changed {
            self.state_notify.notify_one();
        }
        true
    }

    /// 处理原生客户端的能力刷新通知（例如 Android Root 状态在运行中变化）。
    ///
    /// 只允许当前活跃实例更新自己的方法与工具清单；旧实例的迟到通知被忽略，
    /// 避免连接代回退时能力清单被旧进程覆盖。
    pub fn on_capabilities_refreshed(
        &self,
        instance_id: u64,
        accessibility_ready: Option<bool>,
        supported_methods: Vec<String>,
        supported_tools: Vec<String>,
    ) -> bool {
        let changed;
        {
            let mut st = self.state.write().expect("native helper state lock");
            if st.instance_id != instance_id || instance_id == 0 || st.helper_state != "ready" {
                return false;
            }
            let prev_methods = st.supported_methods.clone();
            let prev_tools = st.supported_tools.clone();
            let prev_acc = st.accessibility_ready;
            if let Some(ready) = accessibility_ready {
                st.accessibility_ready = ready;
            }
            st.supported_methods = supported_methods;
            st.supported_tools = supported_tools;
            st.last_heartbeat_ms = now_unix_ms();
            changed = prev_methods != st.supported_methods
                || prev_tools != st.supported_tools
                || prev_acc != st.accessibility_ready;
        }
        if changed {
            self.state_notify.notify_one();
        }
        true
    }

    /// 原生客户端断开或崩溃退出时立即使能力失效，清空写通道并批量回收该实例全部挂起请求防止泄漏。
    pub async fn on_disconnected(&self, instance_id: u64) {
        {
            let mut st = self.state.write().expect("native helper state lock");
            if st.instance_id != instance_id {
                return;
            }
            st.helper_state = "unavailable".to_owned();
            st.desktop_state = "no_session".to_owned();
            st.accessibility_ready = false;
            st.audio_ready = false;
            st.mcp_ready = false;
            st.browser_bridge_ready = false;
            st.supported_methods.clear();
            st.supported_tools.clear();
            self.release_instance(instance_id);
        }
        self.state_notify.notify_one();
        self.helper_wake.notify_one();
    }

    /// 响应 Windows Launcher 通过 stdin 转发的系统会话/电源事件并同步刷新桌面状态。
    pub fn on_service_event(&self, ev: &LauncherServiceEvent) {
        {
            let mut st = self.state.write().expect("native helper state lock");
            match ev.kind.as_str() {
                "session" => {
                    // 兼容 Go/Rust Launcher 的通用会话变化通知：立刻唤醒监管协程探测最新锁屏/登录态。
                    self.helper_wake.notify_one();
                    return;
                }
                "power" => {
                    if ev.code == 4 {
                        st.desktop_state = "screen_off".to_owned();
                    } else if ev.code == 7 || ev.code == 18 {
                        self.helper_wake.notify_one();
                    }
                }
                "session_lock" => {
                    st.desktop_state = "locked".to_owned();
                    self.helper_wake.notify_one();
                }
                "session_unlock" => {
                    if st.helper_state == "ready" {
                        st.desktop_state = "unlocked".to_owned();
                    }
                    self.helper_wake.notify_one();
                }
                "session_logon" | "console_connect" | "remote_connect" => {
                    self.helper_wake.notify_one();
                    return;
                }
                "session_logoff" | "console_disconnect" | "remote_disconnect" => {
                    st.helper_state = "unavailable".to_owned();
                    st.desktop_state = "no_session".to_owned();
                    st.mcp_ready = false;
                    st.audio_ready = false;
                    st.browser_bridge_ready = false;
                    st.supported_methods.clear();
                    st.supported_tools.clear();
                    st.accessibility_ready = false;
                    self.release_instance(st.instance_id);
                    self.helper_wake.notify_one();
                }
                "power_suspend" => {
                    st.desktop_state = "screen_off".to_owned();
                }
                _ => return,
            }
        }
        self.state_notify.notify_one();
    }

    /// 通过生产单写者通道向已连接的 C# Helper / Kotlin APK 发送 JSON-RPC 2.0 请求并等待实例隔离响应。
    pub async fn call_method(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let (instance_id, tx) = {
            let out = self.outbound.read().expect("native outbound lock");
            match out.as_ref() {
                Some((id, tx)) if *id > 0 && !tx.is_closed() => (*id, tx.clone()),
                _ => return Err("E_HELPER_UNAVAILABLE".into()),
            }
        };
        let Some((req_id, rx)) = self.register_request(instance_id).await else {
            return Err("E_HELPER_UNAVAILABLE".into());
        };
        let _pending = self.pending.guard(instance_id, req_id);
        let deadline = tokio::time::Instant::now() + timeout;
        let line = format!(
            "{}\n",
            json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "method": method,
                "params": params
            })
        );
        if tokio::time::timeout_at(deadline, tx.send(line)).await.map_err(|_| "E_TIMEOUT".to_owned())?.is_err() {
            self.on_disconnected(instance_id).await;
            return Err("E_HELPER_DISCONNECTED".into());
        }
        match tokio::time::timeout_at(deadline, rx).await {
            Ok(Ok(reply)) => {
                let current = self.snapshot();
                if current.instance_id != instance_id || current.helper_state != "ready" {
                    return Err("E_HELPER_DISCONNECTED".into());
                }
                if let Some(err) = reply.get("error") {
                    let msg = err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("E_HELPER_ERROR");
                    return Err(msg.to_owned());
                }
                Ok(reply.get("result").cloned().unwrap_or(Value::Null))
            }
            Ok(Err(_)) => Err("E_HELPER_DISCONNECTED".into()),
            Err(_) => Err("E_TIMEOUT".into()),
        }
    }

    /// 向活跃原生客户端发送单向 JSON-RPC 通知（如 `task.overlay`、`audio.overlay`）。
    pub async fn send_notification(&self, method: &str, params: Value) -> Result<(), String> {
        let tx = {
            let out = self.outbound.read().expect("native outbound lock");
            match out.as_ref() {
                Some((_, tx)) if !tx.is_closed() => tx.clone(),
                _ => return Err("E_HELPER_UNAVAILABLE".into()),
            }
        };
        let line = format!(
            "{}\n",
            json!({
                "jsonrpc": "2.0",
                "method": method,
                "params": params
            })
        );
        tx.send(line)
            .await
            .map_err(|_| "E_HELPER_DISCONNECTED".to_owned())
    }

    /// 在当前活跃实例上登记一个带实例隔离的 IPC 挂起请求，返回 `(req_id, rx)`。
    pub async fn register_request(&self, instance_id: u64) -> Option<(u64, oneshot::Receiver<Value>)> {
        let st = self.state.read().expect("native helper state lock");
        if instance_id == 0 || st.instance_id != instance_id || st.helper_state != "ready" {
            return None;
        }
        Some(self.pending.register_now(instance_id))
    }

    /// 完成对应实例的挂起请求；若来自已失效旧实例则安全丢弃，避免污染新实例请求。
    pub async fn complete_request(&self, instance_id: u64, req_id: u64, payload: Value) -> bool {
        let st = self.state.read().expect("native helper state lock");
        st.instance_id == instance_id && st.helper_state == "ready"
            && self.pending.resolve(instance_id, req_id, payload)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 校验原生客户端注册、旧实例响应隔离、服务锁屏事件与断线批量回收请求。
    #[tokio::test]
    async fn native_helper_bridge_isolates_instances_and_reclaims_pending() {
        let bridge = NativeHelperBridge::new(&Platform::Windows);
        assert_eq!(bridge.snapshot().helper_state, "unavailable");

        let inst1 = bridge
            .on_registered("1.0.0".into(), true, true, true, false)
            .await;
        assert_eq!(bridge.snapshot().helper_state, "ready");
        let (_req1, mut rx1) = bridge.register_request(inst1).await.unwrap();

        bridge.on_service_event(&LauncherServiceEvent {
            kind: "session_lock".into(),
            code: 7,
        });
        assert_eq!(bridge.snapshot().desktop_state, "locked");

        let inst2 = bridge
            .on_registered("1.0.1".into(), true, true, true, true)
            .await;
        assert!(inst2 > inst1);
        assert!(rx1.try_recv().is_err());
        assert!(!bridge.on_heartbeat(inst1, Some("unlocked"), None));
        assert!(bridge.on_heartbeat(inst2, Some("unlocked"), Some(true)));

        bridge.on_disconnected(inst2).await;
        assert_eq!(bridge.snapshot().helper_state, "unavailable");
        assert!(!bridge.snapshot().audio_ready);
    }
}
