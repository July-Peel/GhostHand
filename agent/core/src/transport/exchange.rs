//! Single-connection WSS session exchange loop (Stage 4 C01–C04 & M01–M08):
//! - Sends `hello` declaring `probe_versions=[1]`, `probe_fields=["tcping_v1", "host_v1"]`,
//!   and `music_jobs_v1` (Windows/Android only).
//! - Validates `welcome`: only starts ProbeSupervisor if `welcome.probe_version == Some(1)`
//!   (legacy Go servers omitting `probe_version` NEVER trigger any probe activity!).
//! - Uses a single writer task draining `PriorityOutboundQueue`.
//! - Tears down all probe tasks, timers, and outbound probe queues immediately on disconnect.

use std::sync::Arc;

use futures_util::{SinkExt, StreamExt};
use gh_protocol::{
    now_unix_ms, DeviceState, Envelope, HelloPayload, MCPCall, MessageType,
    MusicSourceSyncPayload, MusicSourceVerifyPayload, Platform, ProbeConfigurePayload,
    TtsConfigSyncPayload, WelcomePayload, MAX_MUSIC_SCRIPT, PROTOCOL_VERSION,
};
use tokio::sync::watch;
use tokio::time::interval;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use crate::audio::CoreAudioRuntime;
use crate::config::{CoreConfig, CORE_VERSION};
use crate::identity::current_platform;
use crate::platform::{platform_caps_hash, platform_supports_audio};
use crate::probe::{ProbeReporter, ProbeSupervisor};
use crate::tasks::{build_status_result, is_status_tool, validate_mcp_call, TaskInventory};
use crate::transport::connect::{ensure_paired, next_backoff, websocket_url};
use crate::transport::heartbeat::HeartbeatPolicy;
use crate::transport::journal::ConnectionJournal;
use crate::transport::queue::PriorityOutboundQueue;

pub struct CoreSessionContext {
    pub audio: Arc<CoreAudioRuntime>,
    pub tasks: Arc<TaskInventory>,
}

/// 运行带自动重连的 Core 主循环，同进程内保留 `ConnectionJournal` 并在首次连接后发送 `fresh=false`（A3 修复）。
pub async fn run_core_loop(
    mut cfg: CoreConfig,
    ctx: Arc<CoreSessionContext>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut attempt: u32 = 0;
    let mut journal = ConnectionJournal::new();
    let mut first_connect = true;

    while !*shutdown_rx.borrow() {
        if let Err(err) = ensure_paired(&mut cfg).await {
            tracing::warn!(error = %err, "agent pairing failed; backing off");
            let wait = next_backoff(attempt);
            attempt = attempt.saturating_add(1);
            tokio::select! {
                _ = shutdown_rx.changed() => break,
                _ = tokio::time::sleep(wait) => continue,
            }
        }

        let outcome =
            run_single_connection(&cfg, &ctx, &mut journal, first_connect, shutdown_rx.clone())
                .await;
        first_connect = false;
        match outcome {
            Ok(()) => attempt = 0,
            Err(err) => {
                tracing::warn!(error = %err, "WSS session ended; scheduling reconnect");
                attempt = attempt.saturating_add(1);
            }
        }

        if *shutdown_rx.borrow() {
            break;
        }
        let wait = next_backoff(attempt);
        tokio::select! {
            _ = shutdown_rx.changed() => break,
            _ = tokio::time::sleep(wait) => {}
        }
    }
}

/// 执行单次已认证 WSS 会话：兼容旧版 Go `desktop_state`、零序号回执与按平台真实声明探针能力（A2/A3/D1/T5 修复）。
pub async fn run_single_connection(
    cfg: &CoreConfig,
    ctx: &Arc<CoreSessionContext>,
    journal: &mut ConnectionJournal,
    fresh: bool,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<(), String> {
    let ws_url = websocket_url(&cfg.server);
    let (ws_stream, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .map_err(|e| format!("connect {ws_url}: {e}"))?;
    let (mut ws_tx, mut ws_rx) = ws_stream.split();

    let platform = current_platform();
    let audio_enabled = platform_supports_audio(&platform);

    // 仅在真正实现系统计数器的平台（Linux/Android）声明 `host_v1`，Windows 当前仅声明 `tcping_v1`（T5 修复）。
    let probe_fields = match platform {
        Platform::Linux | Platform::Android => vec!["tcping_v1".into(), "host_v1".into()],
        _ => vec!["tcping_v1".into()],
    };

    // 严格遵守旧版 Go `hub.go#validState` 允许的 `desktop_state` 枚举，绝不伪报 `ready`（A2 修复）。
    let desktop_state = match platform {
        Platform::Linux => "headless",
        _ => "no_session",
    };

    // 1. 发送握手帧 `hello`。
    let hello = HelloPayload {
        music_sources_hash: ctx.audio.sources_bundle_hash(),
        tts_config_hash: ctx.audio.tts_config_hash(),
        music_engine_ready: audio_enabled,
        music_verify_ready: audio_enabled,
        music_verify_max_script_size: if audio_enabled {
            MAX_MUSIC_SCRIPT as i32
        } else {
            0
        },
        device_id: cfg.device_id.clone(),
        token: cfg.token.clone(),
        agent_version: CORE_VERSION.to_owned(),
        core_sha256: String::new(),
        platform: platform.clone(),
        last_ack: if fresh { 0 } else { journal.peer_ack },
        fresh,
        caps_hash: platform_caps_hash(&platform).to_owned(),
        running_tasks: ctx.tasks.list(),
        task_inventory: true,
        desktop_operations: matches!(platform, Platform::Windows | Platform::Android),
        terminal_operations: matches!(platform, Platform::Windows | Platform::Linux),
        pending_task_results: Vec::new(),
        state: DeviceState {
            helper_state: "none".into(),
            desktop_state: desktop_state.into(),
            battery_pct: None,
            charging: None,
            heartbeat_sec: Some(30),
        },
        probe_versions: vec![1],
        probe_fields,
        music_download_manage: audio_enabled && ctx.audio.downloads.is_some(),
        music_jobs_v1: audio_enabled,
    };

    let hello_env = Envelope::new(MessageType::Hello, &hello).map_err(|e| e.to_string())?;
    let hello_raw = serde_json::to_string(&hello_env).map_err(|e| e.to_string())?;
    ws_tx
        .send(WsMessage::Text(hello_raw))
        .await
        .map_err(|e| format!("send hello: {e}"))?;

    // 2. 读取控制端 `welcome` 帧。
    let welcome_text = match ws_rx.next().await {
        Some(Ok(WsMessage::Text(t))) => t,
        other => return Err(format!("expected welcome text frame, got {other:?}")),
    };
    let welcome_env: Envelope =
        serde_json::from_str(&welcome_text).map_err(|e| format!("parse welcome envelope: {e}"))?;
    if welcome_env.version != PROTOCOL_VERSION || welcome_env.msg_type != MessageType::Welcome {
        return Err("unexpected first frame from controller (expected welcome)".into());
    }
    let welcome: WelcomePayload = welcome_env
        .parse_payload()
        .map_err(|e| format!("parse welcome payload: {e}"))?;

    // 同进程断线重连后补发尚未被控制端确认的可靠消息（A3 修复）。
    journal.ack_from_peer(welcome.last_ack);
    let replay_frames = if fresh {
        Vec::new()
    } else {
        journal.unacked_after(welcome.last_ack)
    };

    // 3. 启动单写者任务排空分级发送队列。
    let outbound = Arc::new(PriorityOutboundQueue::new());
    for mut env in replay_frames {
        env.ack = journal.peer_ack;
        if let Ok(raw) = serde_json::to_string(&env) {
            let _ = outbound.send_normal(raw).await;
        }
    }

    let writer_queue = Arc::clone(&outbound);
    let writer_task = tokio::spawn(async move {
        loop {
            let next = writer_queue.next_frame().await;
            if ws_tx.send(WsMessage::Text(next)).await.is_err() {
                break;
            }
        }
        let _ = ws_tx.close().await;
    });

    // 4. 创建单连接 ProbeSupervisor，严格以 `welcome.probe_version == Some(1)` 为准。
    let reporter = ProbeReporter::new(Arc::clone(&outbound));
    let probe_supervisor = ProbeSupervisor::new(
        reporter,
        cfg.probe_allow_private,
        matches!(platform, Platform::Android),
        None,
    );
    probe_supervisor
        .set_negotiated(welcome.probe_version == Some(1))
        .await;

    let hb_policy = HeartbeatPolicy {
        active_sec: welcome.heartbeat_sec.max(15),
        max_sec: welcome.heartbeat_max_sec.max(30),
        ..Default::default()
    };
    let mut ping_ticker = interval(hb_policy.effective_ping_interval());

    // 5. 主收包分发循环。
    let loop_res: Result<(), String> = loop {
        tokio::select! {
            biased;
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break Ok(());
                }
            }
            _ = ping_ticker.tick() => {
                if let Ok(mut env) = Envelope::new(MessageType::Ping, &serde_json::json!({ "ts": now_unix_ms() })) {
                    env.ack = journal.peer_ack;
                    if let Ok(raw) = serde_json::to_string(&env) {
                        let _ = outbound.send_control(raw).await;
                    }
                }
            }
            frame = ws_rx.next() => {
                let text = match frame {
                    Some(Ok(WsMessage::Text(t))) => t,
                    Some(Ok(WsMessage::Ping(_))) | Some(Ok(WsMessage::Pong(_))) => continue,
                    Some(Ok(WsMessage::Close(_))) | None => break Err("server closed websocket".into()),
                    Some(Err(e)) => break Err(format!("ws read error: {e}")),
                    _ => continue,
                };

                let Ok(env) = serde_json::from_str::<Envelope>(&text) else {
                    continue;
                };
                if env.validate().is_err() {
                    continue;
                }
                if env.ack > 0 {
                    journal.ack_from_peer(env.ack);
                }
                if !journal.accept_inbound(&env) {
                    continue;
                }

                match env.msg_type {
                    MessageType::Ping => {
                        if let Ok(mut pong) = Envelope::new(MessageType::Pong, &serde_json::json!({ "ts": now_unix_ms() })) {
                            pong.ack = journal.peer_ack;
                            if let Ok(raw) = serde_json::to_string(&pong) {
                                let _ = outbound.send_control(raw).await;
                            }
                        }
                    }
                    MessageType::ProbeConfigure => {
                        if let Ok(p_cfg) = env.parse_payload::<ProbeConfigurePayload>() {
                            let _ = probe_supervisor.apply_configure(p_cfg).await;
                        }
                    }
                    MessageType::MusicSourceSync => {
                        if let Ok(sync_req) = env.parse_payload::<MusicSourceSyncPayload>() {
                            let reply = ctx.audio.apply_source_sync(&sync_req);
                            // 对齐旧版 Go `hub.go#L506`：音源同步回执必须以 seq=0 发送（A3 修复）。
                            if let Ok(mut e) = Envelope::new(MessageType::MusicSourceSyncResult, &reply) {
                                e.ack = journal.peer_ack;
                                if let Ok(raw) = serde_json::to_string(&e) {
                                    let _ = outbound.send_normal(raw).await;
                                }
                            }
                        }
                    }
                    MessageType::MusicSourceVerify => {
                        if let Ok(v_req) = env.parse_payload::<MusicSourceVerifyPayload>() {
                            let reply = ctx.audio.verify_source(&v_req);
                            // 对齐旧版 Go `hub.go#L506`：音源验证回执必须以 seq=0 发送（A3 修复）。
                            if let Ok(mut e) = Envelope::new(MessageType::MusicSourceVerifyResult, &reply) {
                                e.ack = journal.peer_ack;
                                if let Ok(raw) = serde_json::to_string(&e) {
                                    let _ = outbound.send_normal(raw).await;
                                }
                            }
                        }
                    }
                    MessageType::TtsConfigSync => {
                        if let Ok(tts_cfg) = env.parse_payload::<TtsConfigSyncPayload>() {
                            let reply = ctx.audio.apply_tts_sync(&tts_cfg);
                            // 对齐旧版 Go `hub.go#L506`：TTS 同步回执必须以 seq=0 发送（A3 修复）。
                            if let Ok(mut e) = Envelope::new(MessageType::TtsConfigSyncResult, &reply) {
                                e.ack = journal.peer_ack;
                                if let Ok(raw) = serde_json::to_string(&e) {
                                    let _ = outbound.send_normal(raw).await;
                                }
                            }
                        }
                    }
                    MessageType::MusicRequest if welcome.music_jobs_v1 => {
                        if let Ok(val) = serde_json::from_str::<serde_json::Value>(env.payload.get()) {
                            let res_val = ctx.audio.handle_web_music_request(&val);
                            if let Ok(e) = Envelope::new(MessageType::MusicResult, &res_val) {
                                if let Ok(raw) = serde_json::to_string(&e) {
                                    let _ = outbound.send_normal(raw).await;
                                }
                            }
                        }
                    }
                    MessageType::McpToolCall => {
                        if let Ok(call) = env.parse_payload::<MCPCall>() {
                            // 严禁对未实现工具误报 ok:true，仅真实已实现处理器可返回成功（D1 修复）。
                            let result = match validate_mcp_call(&platform, &call) {
                                Err(err_res) => err_res,
                                Ok(()) if is_status_tool(&call.tool_name) => {
                                    build_status_result(&call, &platform, CORE_VERSION)
                                }
                                Ok(()) => gh_protocol::MCPResult {
                                    call_id: call.call_id.clone(),
                                    task_id: call.task_id.clone(),
                                    data: None,
                                    attachment_id: String::new(),
                                    error: format!(
                                        "E_CAP_UNSUPPORTED: 工具 `{}` 在当前 Rust Core 中尚未接通真实执行器",
                                        call.tool_name
                                    ),
                                },
                            };
                            if let Ok(e) = Envelope::new(MessageType::McpToolResult, &result) {
                                let reliable = journal.alloc_reliable(e);
                                if let Ok(raw) = serde_json::to_string(&reliable) {
                                    let _ = outbound.send_normal(raw).await;
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    };

    // 6. 断连强制清理：停表、清队列、中止写任务。
    probe_supervisor.stop_all().await;
    writer_task.abort();
    loop_res
}
