//! 原生 Helper/APK 生产 IPC 读写循环：支持 Windows Named Pipe 与 Android 回环套接字、单写者、心跳超时与实例隔离（对齐 H02.4）。

use std::sync::Arc;
use std::time::Duration;

use gh_protocol::{new_token, Platform, ANDROID_IPC_MAX_FRAME_BYTES, WINDOWS_IPC_MAX_FRAME_BYTES};
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, watch};

use crate::ipc::android_socket::{verify_android_registration, AndroidRegisterParams};
use crate::ipc::framing::LineFrameDecoder;
use crate::ipc::native_state_models::NativeHelperBridge;
use crate::ipc::transport_models::NativeIpcServerConfig;
use crate::ipc::windows_pipe::{
    verify_windows_helper_registration, WindowsHelperRegistration, WINDOWS_PIPE_NAME,
};

/// 构造当前平台对应的默认生产原生 IPC 配置（Windows 4 MiB 管道 / Android 320 KiB 回环端口）。
pub fn default_native_ipc_config(platform: &Platform) -> NativeIpcServerConfig {
    let nonce = std::env::var("GH_HELPER_NONCE")
        .ok()
        .filter(|s| s.len() >= 16)
        .unwrap_or_else(new_token);
    let max_frame_bytes = match platform {
        Platform::Android => ANDROID_IPC_MAX_FRAME_BYTES,
        _ => WINDOWS_IPC_MAX_FRAME_BYTES,
    };
    let android_descriptor_path = if matches!(platform, Platform::Android) {
        Some(
            std::env::var("GH_ANDROID_IPC_DESCRIPTOR")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|_| {
                    std::path::PathBuf::from(
                        "/data/user_de/0/com.ghosthand.agent/ghosthand-ipc.json",
                    )
                }),
        )
    } else {
        None
    };
    NativeIpcServerConfig {
        nonce,
        windows_pipe_name: WINDOWS_PIPE_NAME.to_owned(),
        android_descriptor_path,
        max_frame_bytes,
    }
}

/// 启动与当前平台匹配的原生 IPC 生产服务端协程，接入 `NativeHelperBridge` 并在停服时退出。
pub fn spawn_native_ipc_server(
    platform: Platform,
    bridge: Arc<NativeHelperBridge>,
    shutdown_rx: watch::Receiver<bool>,
) -> Option<tokio::task::JoinHandle<()>> {
    spawn_native_ipc_server_with_helper(platform, None, bridge, shutdown_rx)
}

/// 启动与当前平台匹配的原生 IPC 生产服务端协程，并在 Windows 上一并启动 `GhostHand.Helper.exe` 跨会话监管协程。
pub fn spawn_native_ipc_server_with_helper(
    platform: Platform,
    helper_path: Option<std::path::PathBuf>,
    bridge: Arc<NativeHelperBridge>,
    shutdown_rx: watch::Receiver<bool>,
) -> Option<tokio::task::JoinHandle<()>> {
    if matches!(platform, Platform::Linux | Platform::Unknown) {
        return None;
    }
    let cfg = default_native_ipc_config(&platform);
    Some(tokio::spawn(async move {
        #[cfg(windows)]
        if matches!(platform, Platform::Windows) {
            run_windows_pipe_server(cfg, helper_path, bridge, shutdown_rx).await;
            return;
        }
        let _ = helper_path;
        run_android_loopback_server(cfg, bridge, shutdown_rx).await;
    }))
}

/// Windows 生产命名管道服务端循环（`\\.\pipe\ghosthand-core`，带安全 ACL 并自动监管拉起 `GhostHand.Helper.exe`）。
#[cfg(windows)]
async fn run_windows_pipe_server(
    cfg: NativeIpcServerConfig,
    helper_path: Option<std::path::PathBuf>,
    bridge: Arc<NativeHelperBridge>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    use crate::ipc::windows_helper::{
        create_windows_pipe_server, resolve_windows_helper_path, spawn_windows_helper_supervisor,
        windows_pipe_short_name,
    };
    use crate::ipc::windows_helper_models::WindowsHelperSupervisorConfig;

    let mut first = true;
    let mut supervisor_started = false;
    let resolved_helper = resolve_windows_helper_path(helper_path.as_deref());
    if resolved_helper.is_none() {
        tracing::warn!("GhostHand.Helper.exe not found; Windows desktop helper supervisor disabled");
    }

    while !*shutdown_rx.borrow() {
        let server = match create_windows_pipe_server(&cfg.windows_pipe_name, first) {
            Ok(s) => {
                first = false;
                s
            }
            Err(err) => {
                tracing::debug!(error = %err, pipe = %cfg.windows_pipe_name, "named pipe create deferred");
                tokio::select! {
                    _ = shutdown_rx.changed() => break,
                    _ = tokio::time::sleep(Duration::from_secs(2)) => continue,
                }
            }
        };

        // 首个命名管道实例创建完成后立即启动 Helper 监管协程，确保 Helper 启动连接时管道已就绪。
        if !supervisor_started {
            supervisor_started = true;
            if let Some(ref path) = resolved_helper {
                let sup_cfg = WindowsHelperSupervisorConfig {
                    helper_path: path.clone(),
                    pipe_short_name: windows_pipe_short_name(&cfg.windows_pipe_name),
                    nonce: cfg.nonce.clone(),
                };
                let _ = spawn_windows_helper_supervisor(
                    sup_cfg,
                    Arc::clone(&bridge),
                    shutdown_rx.clone(),
                );
            }
        }

        tokio::select! {
            _ = shutdown_rx.changed() => break,
            res = server.connect() => {
                if let Err(err) = res {
                    tracing::warn!(error = %err, "windows named pipe accept failed");
                    continue;
                }
                let (reader, writer) = tokio::io::split(server);
                let b = Arc::clone(&bridge);
                let c = cfg.clone();
                let s = shutdown_rx.clone();
                tokio::spawn(async move {
                    serve_native_connection(reader, writer, Platform::Windows, c, b, s).await;
                });
            }
        }
    }
}

/// Android 生产 IPC 服务端循环（同时监听抽象 LocalSocket `@ghosthand-core` 与回环 TCP `127.0.0.1:0`，
/// 并在伴随监管协程中持续维护 `ghosthand-ipc.json`、权限、前台服务拉起与无障碍重绑，对齐 Go `superviseAndroidHelper`）。
async fn run_android_loopback_server(
    cfg: NativeIpcServerConfig,
    bridge: Arc<NativeHelperBridge>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let tcp_listener = match tokio::net::TcpListener::bind("127.0.0.1:0").await {
        Ok(l) => Some(l),
        Err(err) => {
            tracing::warn!(error = %err, "android loopback ipc bind failed");
            None
        }
    };
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let unix_listener = match super::android_socket::bind_android_local_socket() {
        Ok(l) => Some(l),
        Err(err) => {
            tracing::warn!(error = %err, "android abstract unix ipc bind failed");
            None
        }
    };
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let unix_listener: Option<()> = None;

    let tcp_port = tcp_listener
        .as_ref()
        .and_then(|l| l.local_addr().ok())
        .map(|a| a.port())
        .unwrap_or(0);

    if tcp_listener.is_none() && unix_listener.is_none() {
        return;
    }

    // 启动 Android Helper 伴随监管协程，绝不因等待目录/SELinux 而阻塞 accept 循环。
    let sup_desc = cfg.android_descriptor_path.clone();
    let sup_nonce = cfg.nonce.clone();
    let sup_bridge = Arc::clone(&bridge);
    let sup_shutdown = shutdown_rx.clone();
    let supervisor = tokio::spawn(async move {
        run_android_helper_supervisor(sup_desc, tcp_port, sup_nonce, sup_bridge, sup_shutdown)
            .await;
    });

    while !*shutdown_rx.borrow() {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            tokio::select! {
                _ = shutdown_rx.changed() => break,
                accepted = async {
                    if let Some(ref l) = tcp_listener {
                        l.accept().await
                    } else {
                        std::future::pending().await
                    }
                } => {
                    let Ok((stream, _)) = accepted else { continue };
                    let (reader, writer) = stream.into_split();
                    let b = Arc::clone(&bridge);
                    let c = cfg.clone();
                    let s = shutdown_rx.clone();
                    tokio::spawn(async move {
                        serve_native_connection(reader, writer, Platform::Android, c, b, s).await;
                    });
                }
                accepted = async {
                    if let Some(ref l) = unix_listener {
                        l.accept().await
                    } else {
                        std::future::pending().await
                    }
                } => {
                    let Ok((stream, _)) = accepted else { continue };
                    if !super::android_socket::verify_unix_peer_uid(&stream) {
                        tracing::warn!("rejected Android abstract Unix IPC peer with unexpected UID");
                        continue;
                    }
                    let (reader, writer) = stream.into_split();
                    let b = Arc::clone(&bridge);
                    let c = cfg.clone();
                    let s = shutdown_rx.clone();
                    tokio::spawn(async move {
                        serve_native_connection(reader, writer, Platform::Android, c, b, s).await;
                    });
                }
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            let _ = &unix_listener;
            tokio::select! {
                _ = shutdown_rx.changed() => break,
                accepted = async {
                    if let Some(ref l) = tcp_listener {
                        l.accept().await
                    } else {
                        std::future::pending().await
                    }
                } => {
                    let Ok((stream, _)) = accepted else { continue };
                    let (reader, writer) = stream.into_split();
                    let b = Arc::clone(&bridge);
                    let c = cfg.clone();
                    let s = shutdown_rx.clone();
                    tokio::spawn(async move {
                        serve_native_connection(reader, writer, Platform::Android, c, b, s).await;
                    });
                }
            }
        }
    }

    supervisor.abort();
}

/// Android Helper 伴随监管循环（对齐 Go `superviseAndroidHelper`）：
/// 1. 定期巡检并自愈 `ghosthand-ipc.json`（含 UID/0600/SELinux 标签及 `chcon` 回退）；
/// 2. 无 IPC 时刷新系统兜底 `desktop_state`（防止 Web 端长期显示「未登录」）；
/// 3. 定期下发 `appops`/白名单权限与无障碍初始配置，并自动拉起 `KeepAliveForegroundService`；
/// 4. IPC 在线但无障碍连续 15 秒未绑定（且当前任务未暂停）时自动重绑无障碍服务。
async fn run_android_helper_supervisor(
    desc_path: Option<std::path::PathBuf>,
    port: u16,
    nonce: String,
    bridge: Arc<NativeHelperBridge>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let payload = json!({ "port": port, "nonce": nonce }).to_string();
    let delays = [3u64, 6, 15, 30, 60, 300];
    let mut attempt: usize = 0;
    let mut unavailable_since: Option<std::time::Instant> = None;
    let mut unbound_since: Option<std::time::Instant> = None;
    let mut next_launch = std::time::Instant::now();
    let mut next_permission = std::time::Instant::now();
    let mut next_rebind = std::time::Instant::now();
    let helper_wake = bridge.helper_wake_notifier();

    while !*shutdown_rx.borrow() {
        let snap = bridge.snapshot();
        let connected = snap.helper_state == "ready";
        // Root 权限已使 APK 具备完整 UI 与截屏能力时，不再强制依赖或反复重绑无障碍服务。
        let root_ui_ready = connected
            && snap
                .supported_tools
                .iter()
                .any(|t| t == gh_protocol::TOOL_OBSERVE);
        let ui_ready = connected && (root_ui_ready || snap.accessibility_ready);
        let now = std::time::Instant::now();

        if ui_ready {
            unavailable_since = None;
            unbound_since = None;
            attempt = 0;
        } else {
            let has_helper = crate::platform::android::android_helper_uid().is_ok();
            if !has_helper {
                unbound_since = None;
                let ds = tokio::task::spawn_blocking(crate::platform::android::android_desktop_state)
                    .await
                    .unwrap_or("no_session");
                bridge.update_android_desktop_status(ds, Some("unavailable"));
            } else {
                if now >= next_permission {
                    next_permission = now + Duration::from_secs(45);
                    let _ = tokio::task::spawn_blocking(
                        crate::platform::android::ensure_android_helper_permissions,
                    )
                    .await;
                }

                if !connected {
                    if let Some(ref path) = desc_path {
                        let p = path.clone();
                        let bytes = payload.as_bytes().to_vec();
                        let _ = tokio::task::spawn_blocking(move || {
                            if !super::android_socket::valid_descriptor(&p, &bytes) {
                                if let Err(error) =
                                    super::android_socket::publish_descriptor(&p, &bytes)
                                {
                                    tracing::warn!(%error, "waiting to publish Android IPC descriptor");
                                }
                            }
                        })
                        .await;
                    }
                    let ds = tokio::task::spawn_blocking(crate::platform::android::android_desktop_state)
                        .await
                        .unwrap_or("no_session");
                    unbound_since = None;
                    if now >= next_launch {
                        let since = *unavailable_since.get_or_insert(now);
                        let (hs, launch_delay) = if now.duration_since(since) >= Duration::from_secs(600) {
                            ("unavailable", Duration::from_secs(60))
                        } else {
                            ("restarting", Duration::from_secs(3))
                        };
                        bridge.update_android_desktop_status(ds, Some(hs));
                        if let Err(err) = tokio::task::spawn_blocking(
                            crate::platform::android::start_android_foreground,
                        )
                        .await
                        .unwrap_or_else(|e| Err(e.to_string()))
                        {
                            tracing::warn!(error = %err, "Android foreground helper start failed");
                        }
                        next_launch = now + launch_delay;
                    } else {
                        bridge.update_android_desktop_status(ds, None);
                    }
                } else {
                    // 仅在无 Root UI 能力时才回退启用/重绑无障碍服务。
                    unavailable_since = None;
                    let since = *unbound_since.get_or_insert(now);
                    let task_paused = bridge
                        .overlay
                        .borrow()
                        .as_ref()
                        .is_some_and(|ov| ov.visible && ov.display.state == gh_protocol::TaskState::Paused);
                    if !task_paused
                        && now.duration_since(since) >= Duration::from_secs(15)
                        && now >= next_rebind
                    {
                        next_rebind = now + Duration::from_secs(45);
                        let _ = tokio::task::spawn_blocking(|| {
                            let force = crate::platform::android::android_helper_accessibility_enabled();
                            if let Err(err) =
                                crate::platform::android::configure_accessibility(force, false)
                            {
                                tracing::warn!(error = %err, "fallback Android accessibility setup failed");
                            }
                        })
                        .await;
                    }
                }
            }
        }

        let snap_after = bridge.snapshot();
        let after_root_ui_ready = snap_after.helper_state == "ready"
            && snap_after
                .supported_tools
                .iter()
                .any(|t| t == gh_protocol::TOOL_OBSERVE);
        if snap_after.helper_state == "ready" && (after_root_ui_ready || snap_after.accessibility_ready) {
            tokio::select! {
                _ = shutdown_rx.changed() => break,
                _ = helper_wake.notified() => {}
            }
            continue;
        }
        let mut delay_sec = delays[attempt.min(delays.len() - 1)];
        if snap_after.desktop_state == "screen_off" && attempt >= 4 {
            delay_sec = delays[delays.len() - 1];
        }
        attempt = (attempt + 1).min(delays.len() - 1);
        tokio::select! {
            _ = shutdown_rx.changed() => break,
            _ = helper_wake.notified() => {
                attempt = 0;
            }
            _ = tokio::time::sleep(Duration::from_secs(delay_sec)) => {}
        }
    }
}

/// 通用的原生客户端单连接 JSON-RPC 2.0 生产读写循环（单写者、流式帧上限、注册鉴权与断线回收）。
pub async fn serve_native_connection<R, W>(
    mut reader: R,
    mut writer: W,
    platform: Platform,
    cfg: NativeIpcServerConfig,
    bridge: Arc<NativeHelperBridge>,
    mut shutdown_rx: watch::Receiver<bool>,
) where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (out_tx, mut out_rx) = mpsc::channel::<String>(64);
    let writer_task = tokio::spawn(async move {
        while let Some(line) = out_rx.recv().await {
            if writer.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            if writer.flush().await.is_err() {
                break;
            }
        }
    });

    let mut decoder = LineFrameDecoder::new(cfg.max_frame_bytes);
    let mut buf = [0u8; 8192];
    let mut registered_instance: Option<u64> = None;
    let mut overlays = bridge.overlay.subscribe();
    let mut online = bridge.online.subscribe();
    let mut send_status = false;
    let mut show_overlays = false;
    let mut displayed = String::new();
    let idle_limit = Duration::from_secs(150);

    loop {
        let read_res = tokio::select! {
            _ = shutdown_rx.changed() => break,
            Ok(()) = online.changed(), if send_status => {
                if registered_instance != Some(bridge.snapshot().instance_id) { break; }
                let msg = json!({"jsonrpc":"2.0", "method":"core.status",
                    "params":{"online": *online.borrow_and_update()}});
                if out_tx.send(format!("{msg}\n")).await.is_err() { break; }
                continue;
            }
            Ok(()) = overlays.changed(), if show_overlays => {
                if registered_instance != Some(bridge.snapshot().instance_id) { break; }
                let Some(mut update) = overlays.borrow_and_update().clone() else { continue };
                // Rapid task changes may coalesce. Always dismiss the window this APK actually saw.
                if update.visible {
                    displayed.clone_from(&update.display.task_id);
                } else if displayed.is_empty() {
                    continue;
                } else {
                    update.display.task_id = std::mem::take(&mut displayed);
                }
                let msg = json!({"jsonrpc":"2.0", "method":"task.overlay", "params":update});
                if out_tx.send(format!("{msg}\n")).await.is_err() { break; }
                continue;
            }
            res = tokio::time::timeout(idle_limit, reader.read(&mut buf)) => res,
        };
        let n = match read_res {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => n,
            Ok(Err(_)) | Err(_) => break,
        };
        let frames = match decoder.push(&buf[..n]) {
            Ok(f) => f,
            Err(_) => break,
        };

        for frame in frames {
            let Ok(msg) = serde_json::to_value(&frame) else {
                continue;
            };
            if msg.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
                continue;
            }

            // 1. 若尚未完成注册握手，首条有效请求必须为 `helper.register`。
            if registered_instance.is_none() {
                let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                let req_id = msg.get("id").cloned().unwrap_or(json!(1));
                if method != "helper.register" {
                    break;
                }
                let params = msg.get("params").cloned().unwrap_or(json!({}));
                let reg_ok = match platform {
                    Platform::Windows => {
                        match serde_json::from_value::<WindowsHelperRegistration>(params) {
                            Ok(reg) => match verify_windows_helper_registration(&cfg.nonce, None, &reg) {
                                Ok(reply) => {
                                    let browser_ready = reg.browser_bridge
                                        || crate::integrations::windows_browser_bridge()
                                            .has_any_connected();
                                    let inst = bridge
                                        .on_registered_with_caps(
                                            "windows-helper".into(),
                                            true,
                                            reg.audio,
                                            reg.mcp || reg.tasks,
                                            browser_ready,
                                            reg.methods.clone(),
                                            reg.tools.clone(),
                                        )
                                        .await;
                                    bridge.attach_writer(inst, out_tx.clone());
                                    registered_instance = Some(inst);
                                    let resp = format!(
                                        "{}\n",
                                        json!({
                                            "jsonrpc": "2.0",
                                            "id": req_id,
                                            "result": true,
                                            "idle_heartbeat_sec": reply.idle_heartbeat_sec
                                        })
                                    );
                                    let _ = out_tx.send(resp).await;
                                    // 开启 Windows Helper 任务悬浮跑马灯通知推送并在重连时立即重放当前活跃任务。
                                    show_overlays = reg.tasks || bridge.snapshot().supports_method("task.overlay");
                                    if show_overlays {
                                        overlays.mark_changed();
                                    }
                                    true
                                }
                                Err(_) => false,
                            },
                            Err(_) => false,
                        }
                    }
                    Platform::Android => {
                        match serde_json::from_value::<AndroidRegisterParams>(params) {
                            Ok(reg) => match verify_android_registration(&cfg.nonce, &reg) {
                                Ok(reply) => {
                                    let ver = if reg.version.trim().is_empty() {
                                        "android-apk".to_owned()
                                    } else {
                                        reg.version.clone()
                                    };
                                    let inst = bridge
                                        .on_registered_with_caps(
                                            ver,
                                            reg.accessibility_ready,
                                            reg.audio,
                                            reg.mcp,
                                            false,
                                            reg.methods.clone(),
                                            reg.tools.clone(),
                                        )
                                        .await;
                                    let resp = format!(
                                        "{}\n",
                                        json!({
                                            "jsonrpc": "2.0",
                                            "id": req_id,
                                            "result": {
                                                "ok": true,
                                                "proof": reply.proof,
                                                "core_version": crate::config::CORE_VERSION,
                                                "online": *online.borrow_and_update(),
                                                "idle_heartbeat_sec": 45,
                                                "screen_off_heartbeat_sec": 90,
                                                "accessibility_heartbeat": true
                                            }
                                        })
                                    );
                                    let _ = out_tx.send(resp).await;
                                    bridge.attach_writer(inst, out_tx.clone());
                                    registered_instance = Some(inst);
                                    show_overlays = reg.tasks || bridge.snapshot().supports_method("task.overlay");
                                    send_status = reg.methods.iter().any(|m| m == "core.status");
                                    overlays.mark_changed();
                                    true
                                }
                                Err(_) => false,
                            },
                            Err(_) => false,
                        }
                    }
                    _ => false,
                };
                if !reg_ok {
                    break;
                }
                continue;
            }

            let inst = registered_instance.unwrap();

            // 2. 来自原生端的 RPC 响应（携带 `id` 且无 `method`），严格按 `(instance_id, req_id)` 投递。
            if msg.get("method").is_none() {
                if let Some(req_id) = msg.get("id").and_then(Value::as_u64) {
                    bridge.complete_request(inst, req_id, msg).await;
                }
                continue;
            }

            // 3. 来自原生端的通知与心跳请求（`helper.heartbeat` / `audio.state_changed` / `task.control`）。
            let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
            let params = msg.get("params").cloned().unwrap_or(json!({}));
            match method {
                "helper.heartbeat" => {
                    let ds = params.get("desktop_state").and_then(Value::as_str);
                    let acc = params.get("accessibility_ready").and_then(Value::as_bool);
                    let ok = bridge.on_heartbeat(inst, ds, acc);
                    if let Some(req_id) = msg.get("id") {
                        let resp = format!(
                            "{}\n",
                            json!({ "jsonrpc": "2.0", "id": req_id, "result": ok })
                        );
                        let _ = out_tx.send(resp).await;
                    }
                }
                "helper.capabilities" => {
                    // 运行中能力刷新（例如 Android Root 状态变化）：只更新当前实例的
                    // 方法与工具清单，绝不重新走注册握手或替换实例代号。
                    let acc = params.get("accessibility_ready").and_then(Value::as_bool);
                    let methods = params
                        .get("methods")
                        .and_then(Value::as_array)
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(Value::as_str)
                                .map(str::to_owned)
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    let tools = params
                        .get("tools")
                        .and_then(Value::as_array)
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(Value::as_str)
                                .map(str::to_owned)
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    let ok = bridge.on_capabilities_refreshed(inst, acc, methods, tools);
                    if let Some(req_id) = msg.get("id") {
                        let resp = format!(
                            "{}\n",
                            json!({ "jsonrpc": "2.0", "id": req_id, "result": ok })
                        );
                        let _ = out_tx.send(resp).await;
                    }
                }
                "audio.state_changed" => {
                    // 将原生播放状态事件投递给音频运行时（按实例/会话/revision 隔离消费），
                    // 对齐 Go `audioEvent`：驱动播放会话状态机与分段队列推进。
                    match serde_json::from_value::<gh_protocol::AudioState>(params.clone()) {
                        Ok(event) => bridge.publish_audio_event(inst, event),
                        Err(err) => {
                            tracing::debug!(error = %err, "invalid audio.state_changed payload");
                        }
                    }
                }
                "task.control" if show_overlays && msg.get("id").is_none() => {
                    if let Ok(control) = serde_json::from_value::<gh_protocol::OverlayControl>(params) {
                        if bridge.snapshot().instance_id == inst && control.task.task_id == displayed {
                            let _ = bridge.controls.send((inst, control));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    if let Some(inst) = registered_instance {
        bridge.on_disconnected(inst).await;
    }
    drop(out_tx);
    writer_task.abort();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn android_replays_active_task_after_auth_and_routes_controls() {
        use crate::tasks::overlay::TaskBar;
        use gh_protocol::{Lane, TaskAssignment, TaskState};
        use tokio::io::{AsyncBufReadExt, BufReader};
        let bridge = Arc::new(NativeHelperBridge::new(&Platform::Android));
        let mut controls = bridge.controls.subscribe();
        let mut bar = TaskBar::new(&bridge.overlay);
        let task = TaskAssignment {
            task_id: "active".into(), title: "测试任务".into(),
            capability: gh_protocol::BRAIN_TASK_CAPABILITY.into(), lane: Lane::Ui,
            expires_at: i64::MAX,
        };
        bar.begin(&task);
        for round in 0..2 {
            let cfg = default_native_ipc_config(&Platform::Android);
            let challenge = "a".repeat(64);
            let proof = crate::ipc::android_proof(&cfg.nonce, "helper", &challenge);
            let (server, client) = tokio::io::duplex(8192);
            let (read, write) = tokio::io::split(server);
            let (_stop, rx) = watch::channel(false);
            let worker = tokio::spawn(serve_native_connection(
                read, write, Platform::Android, cfg, bridge.clone(), rx,
            ));
            let (input, mut output) = tokio::io::split(client);
            let mut lines = BufReader::new(input).lines();
            let reg = json!({"jsonrpc":"2.0","id":1,"method":"helper.register","params":{
                "challenge":challenge,"proof":proof,"android":true,"tasks":true,"methods":["task.overlay","core.status"]
            }});
            output.write_all(format!("{reg}\n").as_bytes()).await.unwrap();
            let next = |line: String| serde_json::from_str::<Value>(&line).unwrap();
            macro_rules! read_frame {
                () => { next(tokio::time::timeout(Duration::from_secs(2), lines.next_line())
                    .await.unwrap().unwrap().unwrap()) }
            }
            let reply = read_frame!();
            assert_eq!(reply["result"]["ok"], true);
            assert_eq!(reply["result"]["core_version"], crate::config::CORE_VERSION);
            let overlay = read_frame!();
            assert_eq!(overlay["method"], "task.overlay");
            assert_eq!(overlay["params"]["task_id"], "active");
            assert_eq!(overlay["params"]["visible"], true);
            if round == 1 {
                bridge.online.send_replace(true);
                let status = read_frame!();
                assert_eq!(status["method"], "core.status");
                assert_eq!(status["params"]["online"], true);
                for id in ["stale", "active"] {
                    let ctrl = json!({"jsonrpc":"2.0","method":"task.control",
                        "params":{"task_id":id,"action":"pause"}});
                    output.write_all(format!("{ctrl}\n").as_bytes()).await.unwrap();
                }
                let (instance, ctrl) = tokio::time::timeout(Duration::from_secs(2), controls.recv())
                    .await.unwrap().unwrap();
                assert_eq!(instance, bridge.snapshot().instance_id);
                assert_eq!(bar.control(&ctrl), Some(TaskState::Paused));
                bar.state("active", TaskState::Paused);
                assert_eq!(read_frame!()["params"]["state"], "paused");
                bar.finish("active", TaskState::Cancelled);
                assert_eq!(read_frame!()["params"]["visible"], false);
            }
            drop(lines);
            drop(output);
            worker.await.unwrap();
        }
    }

    /// 端到端校验生产 IPC 读写循环：Windows Helper 注册握手、心跳更新、双向 RPC 请求/响应与断线自动清理。
    #[tokio::test]
    async fn production_ipc_loop_handles_register_rpc_and_disconnect() {
        let bridge = Arc::new(NativeHelperBridge::new(&Platform::Windows));
        let cfg = NativeIpcServerConfig {
            nonce: "test-helper-nonce-0123456789".into(),
            windows_pipe_name: WINDOWS_PIPE_NAME.into(),
            android_descriptor_path: None,
            max_frame_bytes: WINDOWS_IPC_MAX_FRAME_BYTES,
        };
        let (server_end, mut client_end) = tokio::io::duplex(16 * 1024);
        let (s_read, s_write) = tokio::io::split(server_end);
        let (_sd_tx, sd_rx) = watch::channel(false);
        let b = Arc::clone(&bridge);
        let srv = tokio::spawn(async move {
            serve_native_connection(s_read, s_write, Platform::Windows, cfg, b, sd_rx).await;
        });

        let reg = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "helper.register",
            "params": {
                "nonce": "test-helper-nonce-0123456789",
                "tasks": true,
                "mcp": true,
                "audio": true,
                "browser_bridge": true
            }
        });
        client_end
            .write_all(format!("{reg}\n").as_bytes())
            .await
            .unwrap();
        let mut resp_buf = [0u8; 1024];
        let n = client_end.read(&mut resp_buf).await.unwrap();
        let reply: Value = serde_json::from_slice(&resp_buf[..n]).unwrap();
        assert_eq!(reply["result"], json!(true));
        assert_eq!(reply["idle_heartbeat_sec"], json!(45));
        assert_eq!(bridge.snapshot().helper_state, "ready");
        assert!(bridge.snapshot().browser_bridge_ready);

        // 发起 Core -> Helper 的真实 RPC 调用并由模拟 Helper 返回结果。
        let call_bridge = Arc::clone(&bridge);
        let call_task = tokio::spawn(async move {
            call_bridge
                .call_method("mcp.call", json!({"tool": "window.list"}), Duration::from_secs(2))
                .await
        });
        let n2 = client_end.read(&mut resp_buf).await.unwrap();
        let req: Value = serde_json::from_slice(&resp_buf[..n2]).unwrap();
        assert_eq!(req["method"], json!("mcp.call"));
        let id = req["id"].as_u64().unwrap();
        let rpc_resp = json!({ "jsonrpc": "2.0", "id": id, "result": { "windows": [] } });
        client_end
            .write_all(format!("{rpc_resp}\n").as_bytes())
            .await
            .unwrap();
        let result = call_task.await.unwrap().unwrap();
        assert_eq!(result["windows"], json!([]));

        drop(client_end);
        let _ = srv.await;
        assert_eq!(bridge.snapshot().helper_state, "unavailable");
    }
}
