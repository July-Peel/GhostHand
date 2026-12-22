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
    if matches!(platform, Platform::Linux | Platform::Unknown) {
        return None;
    }
    let cfg = default_native_ipc_config(&platform);
    Some(tokio::spawn(async move {
        #[cfg(windows)]
        if matches!(platform, Platform::Windows) {
            run_windows_pipe_server(cfg, bridge, shutdown_rx).await;
            return;
        }
        run_android_loopback_server(cfg, bridge, shutdown_rx).await;
    }))
}

/// Windows 生产命名管道服务端循环（`\\.\pipe\ghosthand-core`，兼容 C# `CoreConnection.cs`）。
#[cfg(windows)]
async fn run_windows_pipe_server(
    cfg: NativeIpcServerConfig,
    bridge: Arc<NativeHelperBridge>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    use tokio::net::windows::named_pipe::ServerOptions;
    let mut first = true;
    while !*shutdown_rx.borrow() {
        let mut opts = ServerOptions::new();
        opts.first_pipe_instance(first);
        first = false;
        let server = match opts.create(&cfg.windows_pipe_name) {
            Ok(s) => s,
            Err(err) => {
                tracing::debug!(error = %err, pipe = %cfg.windows_pipe_name, "named pipe create deferred");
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

/// Android 生产回环 TCP/描述符 IPC 服务端循环（兼容 Kotlin `CoreIpcClient.kt`，320 KiB 帧上限）。
async fn run_android_loopback_server(
    cfg: NativeIpcServerConfig,
    bridge: Arc<NativeHelperBridge>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let listener = match tokio::net::TcpListener::bind("127.0.0.1:0").await {
        Ok(l) => l,
        Err(err) => {
            tracing::warn!(error = %err, "android loopback ipc bind failed");
            return;
        }
    };
    if let (Ok(addr), Some(ref desc_path)) = (listener.local_addr(), &cfg.android_descriptor_path) {
        let payload = json!({ "port": addr.port(), "nonce": cfg.nonce }).to_string();
        if let Some(parent) = desc_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = desc_path.with_extension("json.tmp");
        if std::fs::write(&tmp, payload.as_bytes()).is_ok() {
            let _ = std::fs::rename(&tmp, desc_path);
        }
    }
    while !*shutdown_rx.borrow() {
        tokio::select! {
            _ = shutdown_rx.changed() => break,
            accepted = listener.accept() => {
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
    let idle_limit = Duration::from_secs(150);

    loop {
        let read_res = tokio::select! {
            _ = shutdown_rx.changed() => break,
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
                                    let inst = bridge
                                        .on_registered_with_caps(
                                            "windows-helper".into(),
                                            true,
                                            reg.audio,
                                            reg.mcp || reg.tasks,
                                            reg.browser_bridge,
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
                                    bridge.attach_writer(inst, out_tx.clone());
                                    registered_instance = Some(inst);
                                    let resp = format!(
                                        "{}\n",
                                        json!({
                                            "jsonrpc": "2.0",
                                            "id": req_id,
                                            "result": {
                                                "ok": true,
                                                "proof": reply.proof,
                                                "idle_heartbeat_sec": 45,
                                                "screen_off_heartbeat_sec": 90,
                                                "accessibility_heartbeat": true
                                            }
                                        })
                                    );
                                    let _ = out_tx.send(resp).await;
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
                "task.control" => {
                    tracing::debug!(instance = inst, method, "received native ipc notification");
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
