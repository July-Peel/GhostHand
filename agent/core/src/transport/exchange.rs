//! Single-connection WSS session exchange loop (Stage 4 C01–C04 & M01–M08):
//! - Sends `hello` declaring `probe_versions=[1]`, `probe_fields=["tcping_v1", "host_v1"]`,
//!   and `music_jobs_v1` (Windows/Android only).
//! - Validates `welcome`: only starts ProbeSupervisor if `welcome.probe_version == Some(1)`
//!   (legacy Go servers omitting `probe_version` NEVER trigger any probe activity!).
//! - Uses a single writer task draining `PriorityOutboundQueue`.
//! - Tears down all probe tasks, timers, and outbound probe queues immediately on disconnect.

use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use gh_protocol::{
    now_unix_ms, DeviceState, Envelope, HelloPayload, MCPCall, MessageType, MusicSourceSyncPayload,
    MusicSourceVerifyPayload, Platform, ProbeConfigurePayload, TtsConfigSyncPayload,
    WelcomePayload, UploadRequestPayload, UploadTicketPayload, MAX_MUSIC_SCRIPT,
};
use tokio::sync::watch;
use tokio::sync::oneshot;
use tokio::time::interval;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use crate::audio::CoreAudioRuntime;
use crate::config::{CoreConfig, CORE_VERSION};
use crate::identity::current_platform;
use crate::platform::platform_supports_audio;
use crate::probe::{ProbeReporter, ProbeSupervisor};
use crate::tasks::{session, TaskInventory};
use crate::transport::connect::{ensure_paired, next_backoff, FAST_RECONNECT_DELAYS};
use crate::transport::heartbeat::HeartbeatPolicy;
use crate::transport::journal::{
    ConnectionJournal, TaskJournal, TaskJournalEntry, UploadStage,
};
use crate::transport::queue::PriorityOutboundQueue;
use crate::transport::tls::connect_controller_ws;
use crate::transport::tls_models::SessionOutcome;
use futures_util::{
    future::{AbortHandle, Abortable},
    stream::FuturesUnordered,
};
use gh_protocol::{
    ErrorCode, TaskAssignment, TaskControl, TaskRef, TaskState, TaskStatus,
};

/// 计算当前运行中的 Core 可执行文件的真实 SHA-256 摘要，用于向控制端证实热更新版本。
pub fn current_core_sha256() -> String {
    // After an atomic Linux update the pathname may already name the next
    // release. /proc/self/exe still refers to the image running this process.
    #[cfg(target_os = "linux")]
    { gh_protocol::file_sha256_hex(std::path::Path::new("/proc/self/exe")).unwrap_or_default() }
    #[cfg(not(target_os = "linux"))]
    { std::env::current_exe()
        .ok()
        .and_then(|p| gh_protocol::file_sha256_hex(&p).ok())
        .unwrap_or_default() }
}

pub struct CoreSessionContext {
    pub audio: Arc<CoreAudioRuntime>,
    pub tasks: Arc<TaskInventory>,
    pub native_helper: Arc<crate::ipc::NativeHelperBridge>,
}

/// 浏览器截图上传完成回执：由上传协程发回主循环，主循环据此更新任务日志并把最终
/// `MCPResult` 通过 `reply` 交还给正在等待的 `tool_call`（对齐 Go uploadScreenshot 闭环）。
struct BrowserUploadDone {
    task_id: String,
    upload_id: String,
    result: gh_protocol::MCPResult,
    reply: oneshot::Sender<gh_protocol::MCPResult>,
}

/// 浏览器截图上传被取消/过期时的失败回执（保留原 call/task 标识）。
fn browser_upload_cancelled(result: &gh_protocol::MCPResult) -> gh_protocol::MCPResult {
    gh_protocol::MCPResult {
        task_id: result.task_id.clone(),
        call_id: result.call_id.clone(),
        data: None,
        attachment_id: String::new(),
        error: "E_CANCELLED".into(),
    }
}

/// 脱离单次 WebSocket 生命周期的后台运维结果（用于自升级等跨重连任务）。
struct DetachedOpOutcome {
    op_id: String,
    kind_label: String,
    decision: crate::integrations::CoreOpDecision,
}

/// 在重启、升级、回滚或卸载前原子落盘持久化本地操作意图。
fn persist_durable_op_intent(
    op_id: &str,
    kind_label: &str,
    decision: &crate::integrations::CoreOpDecision,
) {
    if !decision.post_ack_uninstall && !decision.request_process_restart {
        return;
    }
    let stage = if decision.post_ack_uninstall {
        "uninstall_accepted".to_owned()
    } else {
        decision
            .outcome
            .detail
            .strip_prefix("stage=")
            .and_then(|detail| detail.split_whitespace().next())
            .map(|stage| stage.trim_end_matches(':'))
            .filter(|stage| {
                matches!(
                    *stage,
                    "accepted" | "staged" | "restarting" | "rollback_requested"
                )
            })
            .unwrap_or("restarting")
            .to_owned()
    };
    let _ = crate::integrations::write_durable_op_intent(op_id, kind_label, &stage);
}

/// 等待重连退避时长；Android 端使用 `CLOCK_BOOTTIME_ALARM` 定时器以免息屏休眠拉长等待，
/// 同时持续响应退出信号和独立运维重启指令。返回 `false` 表示主循环应退出。
async fn sleep_reconnect(
    wait: Duration,
    use_android_alarm: bool,
    shutdown_rx: &mut watch::Receiver<bool>,
    detached_rx: &mut tokio::sync::mpsc::UnboundedReceiver<DetachedOpOutcome>,
    pending_detached: &mut Vec<DetachedOpOutcome>,
) -> bool {
    if wait.is_zero() {
        return true;
    }
    let mut timer = crate::platform::android::HeartbeatTicker::new(wait, use_android_alarm);
    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => return false,
            Some(done) = detached_rx.recv() => {
                if done.decision.request_process_restart {
                    persist_durable_op_intent(&done.op_id, &done.kind_label, &done.decision);
                    return false;
                }
                pending_detached.push(done);
            }
            _ = timer.tick() => return true,
        }
    }
}

/// 运行带自动重连、令牌轮换应用与鉴权失配重配的 Core 主循环，同进程内保留 `ConnectionJournal`。
pub async fn run_core_loop(
    mut cfg: CoreConfig,
    ctx: Arc<CoreSessionContext>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut attempt: u32 = 0;
    let mut fast_recovery_armed = false;
    let mut fast_retry: usize = 0;
    let is_android = current_platform() == Platform::Android;
    let mut journal = ConnectionJournal::new();
    let mut task_journal = TaskJournal::open(TaskJournal::default_path(&cfg.audio_root));
    let interrupted_uploads = task_journal.recover_interrupted_uploads();
    if !interrupted_uploads.is_empty() {
        tracing::warn!(
            count = interrupted_uploads.len(),
            "task journal contains uploads interrupted before the previous process exited"
        );
    }
    let mut first_connect = true;
    let (detached_tx, mut detached_rx) =
        tokio::sync::mpsc::unbounded_channel::<DetachedOpOutcome>();
    let detached_update_active = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut pending_detached: Vec<DetachedOpOutcome> = Vec::new();
    crate::platform::android::write_status(false);

    'outer: while !*shutdown_rx.borrow() {
        while let Ok(done) = detached_rx.try_recv() {
            if done.decision.request_process_restart {
                persist_durable_op_intent(&done.op_id, &done.kind_label, &done.decision);
                break 'outer;
            }
            pending_detached.push(done);
        }
        for item in pending_detached.drain(..) {
            let _ = detached_tx.send(item);
        }

        if let Err(err) = ensure_paired(&mut cfg).await {
            attempt = attempt.saturating_add(1);
            let wait = next_backoff(attempt);
            tracing::warn!(
                error = %err,
                attempt,
                backoff_secs = wait.as_secs(),
                "agent pairing failed; backing off"
            );
            if !sleep_reconnect(
                wait,
                is_android,
                &mut shutdown_rx,
                &mut detached_rx,
                &mut pending_detached,
            )
            .await
            {
                break 'outer;
            }
            continue;
        }

        let outcome = run_single_connection_inner(
            &cfg,
            &ctx,
            &mut journal,
            &mut task_journal,
            first_connect,
            shutdown_rx.clone(),
            &detached_tx,
            &mut detached_rx,
            &detached_update_active,
        )
        .await;
        if let Some(next_token) = outcome.rotated_token {
            // 将服务端下发的新轮换令牌立即应用到内存配置，供下次重连及 HTTP 请求使用（不落明文到日志）。
            cfg.token = next_token;
        }
        let wait = if outcome.needs_re_enroll {
            tracing::warn!(reason = %outcome.reason, "controller rejected agent session; resetting credentials for re-enrollment");
            journal.reset_for_fresh_session();
            ctx.tasks.clear();
            cfg.device_id.clear();
            cfg.token.clear();
            first_connect = true;
            fast_recovery_armed = false;
            fast_retry = 0;
            attempt = attempt.saturating_add(1);
            next_backoff(attempt)
        } else if outcome.graceful_shutdown {
            break;
        } else {
            first_connect = !journal.welcomed;
            if outcome
                .connected_duration
                .is_some_and(|dur| dur >= Duration::from_secs(2))
            {
                // 正常在线后服务端掉线：清零长退避计数，开启 1s → 5s → 15s 快速恢复窗口。
                attempt = 0;
                fast_recovery_armed = true;
                fast_retry = 1;
                let delay = FAST_RECONNECT_DELAYS[0];
                tracing::warn!(
                    error = %outcome.reason,
                    fast_retry,
                    backoff_secs = delay.as_secs(),
                    "WSS session ended; starting fast reconnect"
                );
                delay
            } else if outcome.reason.is_empty() {
                attempt = 0;
                fast_recovery_armed = false;
                fast_retry = 0;
                FAST_RECONNECT_DELAYS[0]
            } else if fast_recovery_armed && fast_retry < FAST_RECONNECT_DELAYS.len() {
                let delay = FAST_RECONNECT_DELAYS[fast_retry];
                fast_retry += 1;
                tracing::warn!(
                    error = %outcome.reason,
                    fast_retry,
                    backoff_secs = delay.as_secs(),
                    "WSS fast reconnect failed; retrying shortly"
                );
                delay
            } else {
                fast_recovery_armed = false;
                fast_retry = 0;
                attempt = attempt.saturating_add(1);
                let delay = next_backoff(attempt);
                tracing::warn!(
                    error = %outcome.reason,
                    attempt,
                    backoff_secs = delay.as_secs(),
                    "WSS reconnect failed; backing off"
                );
                delay
            }
        };

        if *shutdown_rx.borrow() {
            break;
        }
        if !sleep_reconnect(
            wait,
            is_android,
            &mut shutdown_rx,
            &mut detached_rx,
            &mut pending_detached,
        )
        .await
        {
            break 'outer;
        }
    }
    ctx.audio.work.stop();
}

/// 执行单次已认证 WSS 会话：走统一 TLS 指纹固定连接，校验 ACK 上下界、处理令牌轮换与 10 秒 Pong 超时。
pub async fn run_single_connection(
    cfg: &CoreConfig,
    ctx: &Arc<CoreSessionContext>,
    journal: &mut ConnectionJournal,
    task_journal: &mut TaskJournal,
    fresh: bool,
    shutdown_rx: watch::Receiver<bool>,
) -> SessionOutcome {
    let (detached_tx, mut detached_rx) =
        tokio::sync::mpsc::unbounded_channel::<DetachedOpOutcome>();
    let detached_update_active = Arc::new(std::sync::atomic::AtomicBool::new(false));
    run_single_connection_inner(
        cfg,
        ctx,
        journal,
        task_journal,
        fresh,
        shutdown_rx,
        &detached_tx,
        &mut detached_rx,
        &detached_update_active,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_single_connection_inner(
    cfg: &CoreConfig,
    ctx: &Arc<CoreSessionContext>,
    journal: &mut ConnectionJournal,
    task_journal: &mut TaskJournal,
    fresh: bool,
    mut shutdown_rx: watch::Receiver<bool>,
    detached_tx: &tokio::sync::mpsc::UnboundedSender<DetachedOpOutcome>,
    detached_rx: &mut tokio::sync::mpsc::UnboundedReceiver<DetachedOpOutcome>,
    detached_update_active: &Arc<std::sync::atomic::AtomicBool>,
) -> SessionOutcome {
    let ws_stream = match connect_controller_ws(cfg).await {
        Ok(s) => s,
        Err(err) => {
            return SessionOutcome {
                rotated_token: None,
                needs_re_enroll: false,
                graceful_shutdown: false,
                connected_duration: None,
                reason: err.to_string(),
            };
        }
    };
    let (mut ws_tx, mut ws_rx) = ws_stream.split();
    let interrupted_uploads = task_journal.recover_interrupted_uploads();
    if !interrupted_uploads.is_empty() {
        tracing::warn!(
            count = interrupted_uploads.len(),
            "recovering uploads interrupted by a previous connection or process"
        );
    }

    let platform = current_platform();
    let audio_enabled = platform_supports_audio(&platform) && gh_music::media::available();
    let power = session::battery();
    if platform == Platform::Android && ctx.native_helper.snapshot().helper_state != "ready" {
        let fallback_desktop =
            tokio::task::spawn_blocking(crate::platform::android::android_desktop_state)
                .await
                .unwrap_or("no_session");
        ctx.native_helper
            .update_android_desktop_status(fallback_desktop, None);
    }
    let native_snap = ctx.native_helper.snapshot();
    let mut caps = Arc::new(session::capabilities(
        &platform,
        audio_enabled,
        ctx.audio.downloads.is_some(),
        power.is_some(),
        !cfg.service_mode,
        &native_snap,
    ));
    // Playback and narration can outlive a WSS connection.
    let work_counter = ctx.audio.work.clone();
    let terminals = Arc::new(crate::integrations::TerminalManager::default());
    let ssh_relay = Arc::new(crate::integrations::CoreSshRelayManager::new());
    // Detached SSH workers can outlive a cancelled exchange future.
    struct RelayGuard(Arc<crate::integrations::CoreSshRelayManager>);
    impl Drop for RelayGuard {
        fn drop(&mut self) {
            self.0.close_all();
        }
    }
    let relay_guard = RelayGuard(ssh_relay.clone());
    let native_notify = ctx.native_helper.state_notifier();
    let mut music_events = ctx.native_helper.audio_events("music");

    let probe_fields = match platform {
        Platform::Windows | Platform::Linux | Platform::Android => vec!["tcping_v1".into(), "host_v1".into()],
        _ => vec!["tcping_v1".into()],
    };

    let initial_hb_sec = if matches!(platform, Platform::Android) {
        60
    } else {
        50
    };

    // 1. 发送握手帧 `hello`（携带真实可执行文件 SHA-256 摘要与原生桥接真实状态）。
    let pending_results = journal.pending_results();
    let mut running_tasks = ctx.tasks.list();
    running_tasks.retain(|t| !pending_results.contains(&t.task_id));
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
        core_sha256: current_core_sha256(),
        platform: platform.clone(),
        last_ack: if fresh { 0 } else { journal.peer_ack },
        fresh,
        caps_hash: caps.hash.clone(),
        running_tasks,
        task_inventory: true,
        desktop_operations: matches!(platform, Platform::Windows),
        file_operations: true,
        sms_operations: matches!(platform, Platform::Android),
        ssh_relay_v1: matches!(platform, Platform::Windows | Platform::Linux),
        terminal_operations: matches!(
            platform,
            Platform::Windows | Platform::Linux | Platform::Android
        ),
        pending_task_results: pending_results,
        state: DeviceState {
            helper_state: native_snap.helper_state,
            desktop_state: native_snap.desktop_state,
            battery_pct: power.map(|p| p.0),
            charging: power.map(|p| p.1),
            heartbeat_sec: Some(initial_hb_sec),
        },
        probe_versions: vec![1],
        probe_fields,
        music_download_manage: audio_enabled && ctx.audio.downloads.is_some(),
        music_jobs_v1: audio_enabled,
        music_strict_quality: audio_enabled,
    };

    let hello_raw = match Envelope::new(MessageType::Hello, &hello)
        .map_err(|err| err.to_string())
        .and_then(|e| serde_json::to_string(&e).map_err(|err| err.to_string()))
    {
        Ok(raw) => raw,
        Err(err) => {
            return SessionOutcome {
                rotated_token: None,
                needs_re_enroll: false,
                graceful_shutdown: false,
                connected_duration: None,
                reason: err,
            };
        }
    };
    if !matches!(tokio::time::timeout(Duration::from_secs(5),ws_tx.send(WsMessage::Text(hello_raw))).await,Ok(Ok(()))) {
        return SessionOutcome {
            rotated_token: None,
            needs_re_enroll: false,
            graceful_shutdown: false,
            connected_duration: None,
            reason: "hello delivery failed or timed out".into(),
        };
    }

    // 2. 读取控制端 `welcome` 帧，区分 1008 `E_AUTH` 策略关闭与普通断连。
    let welcome_text = match tokio::time::timeout(std::time::Duration::from_secs(10), ws_rx.next())
        .await
    {
        Ok(Some(Ok(WsMessage::Text(t)))) => t,
        Ok(Some(Ok(WsMessage::Close(Some(cf))))) if u16::from(cf.code) == 1008 => {
            return SessionOutcome {
                rotated_token: None,
                needs_re_enroll: true,
                graceful_shutdown: false,
                connected_duration: None,
                reason: "controller rejected hello".into(),
            };
        }
        _ => {
            return SessionOutcome {
                rotated_token: None,
                needs_re_enroll: false,
                graceful_shutdown: false,
                connected_duration: None,
                reason: "welcome missing or timed out".into(),
            };
        }
    };
    let welcome_env: Envelope = match serde_json::from_str::<Envelope>(&welcome_text) {
        Ok(e) if e.validate().is_ok() && e.msg_type == MessageType::Welcome && e.seq == 0 && e.ack == 0 => e,
        _ => {
            return SessionOutcome {
                rotated_token: None,
                needs_re_enroll: false,
                graceful_shutdown: false,
                connected_duration: None,
                reason: "unexpected first frame from controller (expected welcome)".into(),
            };
        }
    };
    let welcome: WelcomePayload = match welcome_env.parse_payload() {
        Ok(w) => w,
        Err(_) => {
            return SessionOutcome {
                rotated_token: None,
                needs_re_enroll: false,
                graceful_shutdown: false,
                connected_duration: None,
                reason: "invalid welcome payload".into(),
            };
        }
    };

    if welcome.conn_gen == 0 || (!welcome.token_rotate.is_empty() && gh_protocol::token_hash(&welcome.token_rotate).is_err())
        || (!welcome.core_update_id.is_empty() && !gh_protocol::is_valid_ulid(&welcome.core_update_id)) {
        return SessionOutcome {
            rotated_token: None, needs_re_enroll: false, graceful_shutdown: false, connected_duration: None,
            reason: "invalid welcome identity or rotation metadata".into(),
        };
    }

    // 校验 `welcome.last_ack` 的上下界（不高于已发序号且不低于已确认下界）。
    if let Err(err) = journal.validate_welcome_ack(welcome.last_ack) {
        return SessionOutcome {
            rotated_token: None,
            needs_re_enroll: true,
            graceful_shutdown: false,
            connected_duration: None,
            reason: err.into(),
        };
    }
    if !(15..=270).contains(&welcome.heartbeat_sec)
        || (welcome.heartbeat_max_sec != 0 && welcome.heartbeat_max_sec < welcome.heartbeat_sec) {
        return SessionOutcome {
            rotated_token: None, needs_re_enroll: false, graceful_shutdown: false, connected_duration: None,
            reason: "invalid negotiated heartbeat".into(),
        };
    }
    // Use the rotated token for this connection's HTTP requests too. The
    // supervisor only adopts it after the entire welcome has been validated.
    let rotated_token = (!welcome.token_rotate.is_empty()).then(||welcome.token_rotate.clone());
    let mut session_config = cfg.clone();
    if let Some(token) = rotated_token.as_ref() { session_config.token.clone_from(token); }
    let cfg = &session_config;
    journal.welcomed = true;
    let connected_at = std::time::Instant::now();
    if platform == Platform::Android {
        crate::platform::android::release_wake_lock("ghosthand_reconnect");
    }
    journal.ack_from_peer(welcome.last_ack);
    // 握手成功后原子写入健康确认信号供 Launcher 试用观察期确认生效。
    let healthy = cfg.service_mode && !cfg.server.is_empty() && !cfg.token.is_empty()
        && gh_protocol::is_valid_ulid(&cfg.device_id)
        && (!platform_supports_audio(&platform) || ctx.audio.downloads.as_ref()
            .is_some_and(|manager| manager.store().list_jobs(1).is_ok()))
        && hello.core_sha256.len() == 64;
    if healthy {
        crate::integrations::write_core_health_confirm(&hello.core_sha256);
    }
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
            let _ = outbound.send_control(raw).await;
        }
    }

    let writer_queue = Arc::clone(&outbound);
    let mut writer_task = tokio::spawn(async move {
        loop {
            let (next, is_control) = writer_queue.next_frame_tagged().await;
            let send_res = tokio::time::timeout(
                std::time::Duration::from_secs(15), ws_tx.send(WsMessage::Text(next)),
            ).await;
            if !matches!(send_res, Ok(Ok(()))) { break; }
            if is_control { writer_queue.mark_reliable_frame_flushed(); }
        }
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), ws_tx.close()).await;
    });

    // A stable protocol ID cannot tell the controller what changed while offline.
    if welcome.need_caps || !fresh {
        let _ = send_reply(
            journal,
            &outbound,
            MessageType::CapsReport,
            caps.as_ref(),
            true,
        )
        .await;
    }
    let check_update = crate::integrations::confirmed_core_outcome(
        &platform, &welcome.core_update_id, &hello.core_sha256, fresh,
    );
    tokio::pin!(check_update);
    let mut checking_update = healthy;
    let mut calls = FuturesUnordered::new();
    let mut source_sync: Option<
        futures_util::future::BoxFuture<'_, gh_protocol::MusicSourceSyncResultPayload>,
    > = None;
    let mut pending = std::collections::HashMap::<String, (AbortHandle, String)>::new();
    let mut upload_waiters = std::collections::HashMap::<String, oneshot::Sender<UploadTicketPayload>>::new();
    let mut upload_workers = std::collections::HashMap::<String, tokio::task::JoinHandle<()>>::new();
    let mut upload_tasks = std::collections::HashMap::<String, String>::new();
    let (screenshot_tx, mut screenshot_rx) = tokio::sync::mpsc::unbounded_channel::<(String, gh_protocol::TaskResultPayload)>();
    // 浏览器截图上传通道：tool_call 收到 browser.act 截图结果后经此请求票据并上传。
    let (browser_upload_tx, mut browser_upload_rx) =
        tokio::sync::mpsc::unbounded_channel::<session::BrowserScreenshotUpload>();
    let (browser_done_tx, mut browser_done_rx) =
        tokio::sync::mpsc::unbounded_channel::<BrowserUploadDone>();
    let browser_uploader = session::BrowserScreenshotUploader::new(browser_upload_tx.clone());
    let mut task_tick = interval(std::time::Duration::from_secs(10));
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

    let android = platform == Platform::Android;
    let has_overlay = matches!(platform, Platform::Android | Platform::Windows);
    crate::platform::android::write_status(true);
    if android { ctx.native_helper.online.send_replace(true); }
    let mut bar = crate::tasks::overlay::TaskBar::new(&ctx.native_helper.overlay);
    if has_overlay { bar.restore(&hello.running_tasks); }
    let mut controls = ctx.native_helper.controls.subscribe();
    let mut stable = 0u8;
    let mut hb_policy = HeartbeatPolicy {
        active_sec: welcome.heartbeat_sec,
        max_sec: welcome.heartbeat_max_sec.max(welcome.heartbeat_sec).min(270),
        charging: power.map(|p| p.1).unwrap_or(true),
        screen_off: android && hello.state.desktop_state == "screen_off",
    };
    probe_supervisor.update_power_state(hb_policy.screen_off, hb_policy.charging).await;
    // The first timer still uses the acknowledged interval. Advertise a longer interval
    // in the first ping before relying on it, so the server never expires an old lease.
    // On Android, use CLOCK_BOOTTIME_ALARM timerfd so Doze/s2idle wakes up on schedule.
    let mut ping_ticker = crate::platform::android::HeartbeatTicker::new(
        std::time::Duration::from_secs(welcome.heartbeat_sec as u64),
        android,
    );
    let mut pong_deadline: Option<tokio::time::Instant> = None;
    let mut hb_wake_lock = crate::platform::android::AndroidHeartbeatWakeGuard::default();
    let route_wake = Arc::new(tokio::sync::Notify::new());
    let (route_stop_tx, route_stop_rx) = watch::channel(false);
    let _route_monitor = if android {
        crate::platform::android::spawn_android_route_monitor(
            Arc::clone(&route_wake),
            route_stop_rx,
        )
    } else {
        None
    };

    // 5. 主收包分发循环。
    let mut task_wake = super::task_wake::TaskWake::new(android);
    let mut graceful_shutdown = false;
    let mut needs_re_enroll = false;
    let mut music_requests = tokio::task::JoinSet::<()>::new();
    let mut file_requests = tokio::task::JoinSet::<()>::new();
    let mut sms_requests = tokio::task::JoinSet::<()>::new();
    let mut core_ops =
        tokio::task::JoinSet::<(String, String, crate::integrations::CoreOpDecision)>::new();
    let loop_reason: String = loop {
        // Only actual work counts. An assigned task can spend minutes waiting for a user.
        task_wake.sync(
            !pending.is_empty() || !upload_tasks.is_empty(),
            journal.next_out_seq,
            journal.outbound_ack,
        );
        tokio::select! {
            biased;
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    graceful_shutdown = true;
                    break String::new();
                }
            }
            _ = outbound.failed() => break "outbound queue interrupted".into(),
            _ = task_wake.timer() => continue,
            _ = hb_wake_lock.release_after_pong() => continue,
            Ok((instance, control)) = controls.recv(), if has_overlay => {
                let snap = ctx.native_helper.snapshot();
                if instance != snap.instance_id || snap.helper_state != "ready" { continue; }
                let Some(state) = bar.control(&control) else { continue };
                let id = control.task.task_id;
                let Some(task) = ctx.tasks.list().into_iter().find(|t| t.task_id == id) else { continue };
                if state != TaskState::Running {
                    if let Some((handle, _)) = pending.get(&id) { handle.abort(); }
                }
                if state == TaskState::Cancelled {
                    if let Some(upload) = upload_tasks.remove(&id) {
                        upload_waiters.remove(&upload);
                        if let Some(worker) = upload_workers.remove(&upload) { worker.abort(); }
                        task_journal.cancel_upload(&id);
                    }
                    ctx.tasks.remove(&id);
                    bar.finish(&id, state);
                    let result = session::outcome(id, state, Some(ErrorCode::Cancelled), None);
                    let _ = send_reply(journal, &outbound, MessageType::TaskResult, &result, true).await;
                } else {
                    ctx.tasks.update_state(&id, state, task.step_index);
                    bar.state(&id, state);
                    let status = TaskStatus { task_id: id, state, step_index: task.step_index,
                        heartbeat_only: false, call_id: String::new(), returning: false };
                    let _ = send_reply(journal, &outbound, MessageType::TaskHeartbeat, &status, true).await;
                }
            }
            result = &mut check_update, if checking_update => {
                checking_update = false;
                if let Some(outcome) = result {
                    task_wake.begin();
                    if android { crate::platform::android::release_wake_lock("ghosthand_trial"); }
                    if send_reply(journal, &outbound, MessageType::AgentUpdateResult, &outcome, true).await.is_err() {
                        break "update receipt delivery interrupted".into();
                    }
                }
            }
            Some(_) = file_requests.join_next(), if !file_requests.is_empty() => {}
            Some(_) = sms_requests.join_next(), if !sms_requests.is_empty() => {}
            Some(done) = detached_rx.recv() => {
                task_wake.begin();
                let DetachedOpOutcome {
                    op_id,
                    kind_label,
                    decision,
                } = done;
                persist_durable_op_intent(&op_id, &kind_label, &decision);
                let queued = send_reply(
                    journal,
                    &outbound,
                    decision.reply_kind,
                    &decision.outcome,
                    true,
                )
                .await;
                if decision.request_process_restart {
                    // 升级包已在本地校验并暂存，尽力刷出 staged 回执；即使当前 WS 恰好断开也继续平滑重启，
                    // 由新进程重连后按运行摘要向控制端自动完成确认。
                    if queued.is_ok() {
                        let _ = outbound
                            .wait_control_drained(std::time::Duration::from_secs(3))
                            .await;
                    }
                    graceful_shutdown = true;
                    break "agent update staged; restarting".into();
                }
            }
            Some(done) = core_ops.join_next(), if !core_ops.is_empty() => {
                let Ok((op_id, kind_label, decision)) = done else {
                    continue;
                };
                persist_durable_op_intent(&op_id, &kind_label, &decision);
                let queued = send_reply(
                    journal,
                    &outbound,
                    decision.reply_kind,
                    &decision.outcome,
                    true,
                )
                .await;
                if decision.post_ack_uninstall || decision.request_process_restart {
                    // 使用真实单写者队列排空信号等待可靠 ACK 刷出，绝不以固定 250ms sleep 代替。
                    let flushed = queued.is_ok()
                        && outbound
                            .wait_control_drained(std::time::Duration::from_secs(3))
                            .await;
                    if !flushed {
                        tracing::warn!(
                            op_id = %op_id,
                            "operation receipt was not flushed, deferring lifecycle transition"
                        );
                        break "operation receipt delivery interrupted".into();
                    }
                }
                if decision.post_ack_uninstall {
                    crate::integrations::run_post_ack_uninstall(&platform);
                    crate::integrations::clear_durable_op_intent();
                }
                if decision.request_process_restart {
                    graceful_shutdown = true;
                    break "agent operation requested restart".into();
                }
            }
            Some(done) = music_requests.join_next(), if !music_requests.is_empty() => {
                if done.is_err() { break "music request interrupted".into(); }
            }
            _ = &mut writer_task => break "websocket writer stopped".into(),
            _ = async {
                if let Some(deadline) = pong_deadline {
                    tokio::time::sleep_until(deadline).await;
                }
            }, if pong_deadline.is_some() => {
                break "controller pong timeout (10s)".into();
            }
            _ = native_notify.notified() => {
                ctx.audio.release_stale_audio(&ctx.native_helper);
                let snap = ctx.native_helper.snapshot();
                let latest_power = session::battery();
                hb_policy.screen_off = android && snap.desktop_state == "screen_off";
                hb_policy.charging = latest_power.map(|p| p.1).unwrap_or(true);
                if !hb_policy.screen_off || hb_policy.charging { stable = 0; }
                let next_period = hb_policy.ping_interval_after(stable);
                if ping_ticker.period() != next_period {
                    ping_ticker.reset(next_period);
                }
                probe_supervisor.update_power_state(hb_policy.screen_off, hb_policy.charging).await;
                let state_update = DeviceState {
                    helper_state: snap.helper_state.clone(),
                    desktop_state: snap.desktop_state.clone(),
                    battery_pct: latest_power.map(|p| p.0),
                    charging: latest_power.map(|p| p.1),
                    heartbeat_sec: Some(next_period.as_secs() as i32),
                };
                let _ = send_reply(journal, &outbound, MessageType::StateUpdate, &state_update, false).await;
                let next_caps = Arc::new(session::capabilities(
                    &platform,
                    audio_enabled,
                    ctx.audio.downloads.is_some(),
                    latest_power.is_some(),
                    !cfg.service_mode,
                    &snap,
                ));
                if serde_json::to_vec(&next_caps.report).ok() != serde_json::to_vec(&caps.report).ok() {
                    caps = next_caps;
                    let _ = send_reply(journal, &outbound, MessageType::CapsReport, caps.as_ref(), true).await;
                }
            }
            Ok(()) = music_events.changed() => {
                let latest = music_events.borrow_and_update().clone();
                if let Some((instance, event)) = latest {
                    ctx.audio.apply_helper_audio_event(&ctx.native_helper, instance, &event).await;
                } else {
                    ctx.audio.release_stale_audio(&ctx.native_helper);
                }
            }
            Some((id,result))=calls.next(), if !calls.is_empty()=>{
                let result: gh_protocol::MCPResult = result;
                pending.remove(&id);
                if welcome.task_heartbeat && welcome.active_task_heartbeat {
                    let status = TaskStatus {
                        task_id: result.task_id.clone(), state: TaskState::Running, step_index: 0,
                        heartbeat_only: true, call_id: result.call_id.clone(), returning: true,
                    };
                    let _ = send_reply(journal, &outbound, MessageType::TaskHeartbeat, &status, false).await;
                }
                let _ = send_reply(journal,&outbound,MessageType::McpToolResult,&result,true).await;
            }
            Some(upload) = browser_upload_rx.recv() => {
                // Go `executeBrowserTool` 截图分支：校验 JPEG → 申请票据 → 上传 → 回填 attachment_id。
                let session::BrowserScreenshotUpload { call, data, reply } = upload;
                let task_id = call.task_id.clone();
                if reply.is_closed() || !pending.contains_key(&task_id) || upload_workers.contains_key(&call.call_id) {
                    let _ = reply.send(session::failed(&call, "E_CANCELLED"));
                    continue;
                }
                if let Some(previous) = task_journal.get(&task_id).filter(|entry| entry.upload_id == call.call_id) {
                    if previous.uncertain_external_action || previous.upload_stage.as_ref().is_some_and(UploadStage::is_terminal) {
                        let _ = reply.send(session::failed(&call, "E_EXTERNAL_UNKNOWN"));
                        continue;
                    }
                }
                let jpeg = match session::browser_screenshot_jpeg(&data) {
                    Ok(bytes) => bytes,
                    Err(err) => {
                        let _ = reply.send(session::failed(&call, &err));
                        continue;
                    }
                };
                if task_journal.get(&task_id).is_some_and(|entry| {
                    matches!(entry.upload_stage, Some(UploadStage::Requested | UploadStage::Ticketed | UploadStage::Uploading))
                }) {
                    let _ = reply.send(session::failed(&call, "E_BUSY"));
                    continue;
                }
                // Go 以 call.CallID 作为 upload_id，保证服务端媒体卡可按 brain_calls.id 关联。
                let upload_id = call.call_id.clone();
                let request_id = gh_protocol::new_id();
                let mut entry = TaskJournalEntry::new(task_id.clone(), "uploading", call.display.step_index);
                entry.upload_stage = Some(UploadStage::Requested);
                entry.upload_id = upload_id.clone();
                task_journal.record(entry);
                let (ticket_tx, ticket_rx) = oneshot::channel();
                upload_waiters.insert(upload_id.clone(), ticket_tx);
                upload_tasks.insert(task_id.clone(), upload_id.clone());
                let request = UploadRequestPayload {
                    task_id: task_id.clone(),
                    request_id: request_id.clone(),
                    upload_id: upload_id.clone(),
                    mime: "image/jpeg".into(),
                    sha256: gh_protocol::sha256_hex(&jpeg),
                    size: jpeg.len() as u64,
                };
                if send_reply(journal, &outbound, MessageType::UploadRequest, &request, true).await.is_err() {
                    upload_waiters.remove(&upload_id);
                    upload_tasks.remove(&task_id);
                    task_journal.mark_upload_failed(&task_id, "reliable_outbox_full");
                    let _ = reply.send(session::failed(&call, "E_UPLOAD"));
                    continue;
                }
                let cfg = cfg.clone();
                let done_tx = browser_done_tx.clone();
                let result_upload_id = upload_id.clone();
                let worker_key = upload_id.clone();
                let worker = tokio::spawn(async move {
                    let result = match tokio::time::timeout(Duration::from_secs(30), ticket_rx).await {
                        Ok(Ok(ticket)) => {
                            match session::upload_jpeg(&cfg, &task_id, &request_id, &result_upload_id, ticket, jpeg).await {
                                Ok((attachment, _meta)) => {
                                    let mut ok = session::failed(&call, "");
                                    ok.attachment_id = attachment;
                                    let metadata = if call.tool_name == gh_protocol::TOOL_OBSERVE {
                                        let mut meta = data.get("data").filter(|d| d.is_object()).cloned()
                                            .unwrap_or_else(|| serde_json::json!({}));
                                        for key in ["width","height","screen_width","screen_height","size_bytes"] {
                                            if data[key].is_number() { meta[key] = data[key].clone(); }
                                        }
                                        meta["mime_type"] = serde_json::json!("image/jpeg");
                                        meta
                                    } else {
                                        serde_json::json!({"tab_id":data["tab_id"],"url":data["url"],"title":data["title"]})
                                    };
                                    ok.data = serde_json::value::to_raw_value(&metadata).ok();
                                    ok
                                }
                                Err(_) => session::failed(&call, "E_UPLOAD"),
                            }
                        }
                        _ => session::failed(&call, "E_UPLOAD"),
                    };
                    let _ = done_tx.send(BrowserUploadDone {
                        task_id,
                        upload_id: result_upload_id,
                        result,
                        reply,
                    });
                });
                upload_workers.insert(worker_key, worker);
            }
            Some(done) = browser_done_rx.recv() => {
                let BrowserUploadDone { task_id, upload_id, result, reply } = done;
                let current_upload = upload_tasks.get(&task_id).cloned();
                let belongs_to_current_generation = current_upload.as_deref() == Some(upload_id.as_str())
                    && task_journal.get(&task_id).is_some_and(|entry| entry.upload_id == upload_id);
                if belongs_to_current_generation {
                    upload_workers.remove(&upload_id);
                    upload_tasks.remove(&task_id);
                    upload_waiters.remove(&upload_id);
                    if task_journal.get(&task_id).is_some_and(|entry| entry.upload_stage == Some(UploadStage::Cancelled)) {
                        let _ = reply.send(browser_upload_cancelled(&result));
                    } else {
                        if result.error.is_empty() && !result.attachment_id.is_empty() {
                            task_journal.mark_upload_committed(&task_id, &result.attachment_id);
                        } else if !result.error.is_empty() {
                            task_journal.mark_upload_failed(&task_id, &result.error);
                        }
                        let _ = reply.send(result);
                    }
                } else {
                    let _ = reply.send(browser_upload_cancelled(&result));
                }
            }
            Some((upload_id, result)) = screenshot_rx.recv() => {
                // A cancelled task may be re-used by a controller with a new
                // generation before its old capture finishes. Only the upload
                // generation that is still registered may mutate inventory or
                // journal state.
                let current_upload = upload_tasks.get(&result.task_id).cloned();
                let belongs_to_current_generation = current_upload.as_deref() == Some(upload_id.as_str())
                    && task_journal
                        .get(&result.task_id)
                        .is_some_and(|entry| entry.upload_id == upload_id);
                if !belongs_to_current_generation {
                    tracing::debug!(
                        task_id = %result.task_id,
                        upload_id = %upload_id,
                        "discarded stale screenshot result from an older generation"
                    );
                    continue;
                }
                upload_workers.remove(&upload_id);
                upload_tasks.remove(&result.task_id);
                upload_waiters.remove(&upload_id);
                ctx.tasks.remove(&result.task_id);
                bar.finish(&result.task_id, result.state);
                let cancelled = task_journal
                    .get(&result.task_id)
                    .is_some_and(|entry| entry.upload_stage == Some(UploadStage::Cancelled));
                if cancelled {
                    tracing::debug!(
                        task_id = %result.task_id,
                        "discarded late screenshot result for a cancelled task"
                    );
                } else {
                    if result.state == TaskState::Succeeded && !result.attachment_id.is_empty() {
                        task_journal.mark_upload_committed(&result.task_id, &result.attachment_id);
                    } else if result.state == TaskState::Failed {
                        let error = result
                            .result
                            .as_deref()
                            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw.get()).ok())
                            .and_then(|value| value.get("error").and_then(serde_json::Value::as_str).map(str::to_owned))
                            .unwrap_or_default();
                        task_journal.mark_upload_failed(&result.task_id, &error);
                    } else if result.state == TaskState::Cancelled {
                        task_journal.cancel_upload(&result.task_id);
                    }
                    let _ = send_reply(journal, &outbound, MessageType::TaskResult, &result, true).await;
                }
            }
            reply=async{source_sync.as_mut().expect("sync pending").await},if source_sync.is_some()=>{
                source_sync=None;
                let _ = send_reply(journal,&outbound,MessageType::MusicSourceSyncResult,&reply,false).await;
            }
            _ = task_tick.tick()=>{
                if work_counter.tick() {
                    // Cooldown has elapsed. Shared clients keep their handles
                    // during the window and can now release idle resources.
                    ctx.audio.prune_idle();
                    tracing::debug!("core entered idle resource reclaim state");
                }
                for task in ctx.tasks.list(){
                    let id=task.task_id;
                    if ctx.tasks.deadline(&id).is_some_and(|t|t<=now_unix_ms()){
                        if let Some((handle, _))=pending.get(&id){handle.abort()}
                        if let Some(upload_id) = upload_tasks.remove(&id) {
                            upload_waiters.remove(&upload_id);
                            if let Some(worker) = upload_workers.remove(&upload_id) { worker.abort(); }
                            task_journal.cancel_upload(&id);
                        }
                        ctx.tasks.remove(&id);
                        bar.finish(&id, TaskState::Expired);
                        let expired=session::outcome(id,TaskState::Expired,Some(ErrorCode::Timeout),None);
                        let _ = send_reply(journal,&outbound,MessageType::TaskResult,&expired,true).await;
                    }else if welcome.task_heartbeat && welcome.active_task_heartbeat{
                        let call_id = pending.get(&id).map(|(_, call)| call.clone()).unwrap_or_default();
                        let status=TaskStatus{task_id:id,state:task.state,step_index:task.step_index,heartbeat_only:true,call_id,returning:false};
                        let _ = send_reply(journal,&outbound,MessageType::TaskHeartbeat,&status,false).await;
                    }
                }
            }
            _ = route_wake.notified(), if android => {
                hb_wake_lock.begin(android);
                // Network link/route switched (e.g. Wi-Fi <-> cellular): send an immediate Ping
                // to verify or fail fast on a dead socket instead of waiting for heartbeat timeout.
                let latest_power = session::battery();
                let eff_sec = ping_ticker.period().as_secs() as u32;
                if let Ok(mut env) = Envelope::new(
                    MessageType::Ping,
                    &serde_json::json!({
                        "ts": now_unix_ms(),
                        "heartbeat_sec": eff_sec,
                        "battery_pct": latest_power.map(|p| p.0),
                        "charging": latest_power.map(|p| p.1),
                    }),
                ) {
                    env.ack = journal.peer_ack;
                    if let Ok(raw) = serde_json::to_string(&env) {
                        let _ = outbound.send_control(raw).await;
                        pong_deadline = Some(tokio::time::Instant::now() + std::time::Duration::from_secs(10));
                    }
                }
            }
            _ = ping_ticker.tick() => {
                hb_wake_lock.begin(android);
                let latest_power = session::battery();
                let snap = ctx.native_helper.snapshot();
                hb_policy.screen_off = android && snap.desktop_state == "screen_off";
                hb_policy.charging = latest_power.map(|p| p.1).unwrap_or(true);
                if !hb_policy.screen_off || hb_policy.charging { stable = 0; }
                let next_period = hb_policy.ping_interval_after(stable);
                if ping_ticker.period() != next_period {
                    ping_ticker.reset(next_period);
                }
                probe_supervisor.update_power_state(hb_policy.screen_off, hb_policy.charging).await;
                let eff_sec = next_period.as_secs() as u32;
                if let Ok(mut env) = Envelope::new(
                    MessageType::Ping,
                    &serde_json::json!({
                        "ts": now_unix_ms(),
                        "heartbeat_sec": eff_sec,
                        "battery_pct": latest_power.map(|p| p.0),
                        "charging": latest_power.map(|p| p.1),
                    }),
                ) {
                    env.ack = journal.peer_ack;
                    if let Ok(raw) = serde_json::to_string(&env) {
                        let _ = outbound.send_control(raw).await;
                        pong_deadline = Some(tokio::time::Instant::now() + std::time::Duration::from_secs(10));
                    }
                }
            }
            frame = ws_rx.next() => {
                let text = match frame {
                    Some(Ok(WsMessage::Text(t))) => t,
                    Some(Ok(WsMessage::Ping(_))) | Some(Ok(WsMessage::Pong(_))) => {
                        continue;
                    }
                    Some(Ok(WsMessage::Close(Some(cf)))) if u16::from(cf.code) == 1008 => {
                        needs_re_enroll = true;
                        break "controller policy close".into();
                    }
                    Some(Ok(WsMessage::Close(_))) | None => break "server closed websocket".into(),
                    Some(Err(e)) => break format!("ws read error: {e}"),
                    _ => continue,
                };
                let Ok(env) = serde_json::from_str::<Envelope>(&text) else {
                    continue;
                };
                if env.validate().is_err() {
                    continue;
                }
                if env.msg_type == MessageType::Pong && pong_deadline.take().is_some() {
                    let idle = hb_policy.screen_off && !hb_policy.charging;
                    hb_wake_lock.pong(idle);
                    if idle {
                        stable = stable.saturating_add(1);
                    }
                }
                if env.ack > journal.next_out_seq {
                    break "invalid controller acknowledgement".into();
                }
                if env.seq > journal.peer_ack.saturating_add(1) || env.seq > i64::MAX as u64 {
                    break "controller sequence gap, reconnecting for replay".into();
                }
                if env.ack > 0 {
                    journal.ack_from_peer(env.ack);
                }
                if !journal.accept_inbound(&env) {
                    continue;
                }

                // Acquire before acknowledging a task or scheduling its first step.
                // This lease is independent of the ping/pong wake lock.
                if matches!(env.msg_type, MessageType::TaskAssign | MessageType::McpToolCall
                    | MessageType::TaskResume | MessageType::TaskCancel
                    | MessageType::AgentUpdate | MessageType::AndroidApkUpdate) {
                    task_wake.begin();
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
                    MessageType::MusicSourceSync if audio_enabled=>{
                        if let Ok(payload)=env.parse_payload::<MusicSourceSyncPayload>(){
                            // Superseding requests drop the old fetch before it can swap the registry.
                            source_sync=Some(Box::pin(ctx.audio.sync_from_controller(cfg,payload)));
                        }
                    }
                    MessageType::MusicSourceVerify if audio_enabled => {
                        if let Ok(v_req) = env.parse_payload::<MusicSourceVerifyPayload>() {
                            let audio=ctx.audio.clone();
                            let output=outbound.clone();
                            tokio::spawn(async move{
                                let reply=audio.verify_online(&v_req).await;
                                if let Ok(e)=Envelope::new(MessageType::MusicSourceVerifyResult,&reply){
                                    if let Ok(raw)=serde_json::to_string(&e){if output.send_normal(raw).await.is_err() { return; }}
                                }
                            });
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
                    MessageType::MusicRequest if audio_enabled && welcome.music_jobs_v1 => {
                        if let Ok(val) = serde_json::from_str::<serde_json::Value>(env.payload.get()) {
                            let audio=ctx.audio.clone();
                            let output=outbound.clone();
                            let native=ctx.native_helper.clone();
                            let local_playback=cfg!(windows) && platform == Platform::Windows && !cfg.service_mode;
                            if music_requests.len() >= 32 {
                                let busy = serde_json::json!({"request_id":val["request_id"], "job_id":val["job_id"],
                                    "ok":false, "error_code":"E_BUSY"});
                                let _ = send_reply(journal, &outbound, MessageType::MusicResult, &busy, false).await;
                                continue;
                            }
                            let work = work_counter.acquire();
                            let speech = val["request_id"].as_str().is_some_and(|id| id.starts_with("tts_"));
                            if speech {
                                let config = cfg.clone();
                                music_requests.spawn(async move {
                                    let _work = work;
                                    let reply = audio.speech_request(&config, &native, local_playback, &val).await;
                                    if let Ok(env) = Envelope::new(MessageType::MusicResult, &reply) {
                                        if let Ok(raw) = serde_json::to_string(&env) {
                                            let _ = output.send_normal(raw).await;
                                        }
                                    }
                                });
                                continue;
                            }
                            let download = matches!(
                                val["action"].as_str(),
                                Some("music.download" | "download.resume")
                            );
                            let run_request = async move {
                                let _work = work;
                                let accepted = serde_json::json!({"request_id":val["request_id"],"job_id":val["job_id"]});
                                if let Ok(e) = Envelope::new(MessageType::MusicAccepted, &accepted) {
                                    if let Ok(raw) = serde_json::to_string(&e) {
                                        if output.send_normal(raw).await.is_err() && !download {
                                            return;
                                        }
                                    }
                                }
                                let (tx, mut rx) = watch::channel(serde_json::Value::Null);
                                let request = audio.handle_with_progress(
                                    &val,
                                    download.then_some(&tx),
                                    &native,
                                    local_playback,
                                );
                                tokio::pin!(request);
                                let mut tick = interval(std::time::Duration::from_millis(500));
                                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                                let res_val = loop {
                                    tokio::select! {
                                        result = &mut request => break result,
                                        _ = tick.tick(), if download => {
                                            if !rx.has_changed().unwrap_or(false) { continue }
                                            let progress = rx.borrow_and_update().clone();
                                            let payload = serde_json::json!({"request_id":val["request_id"],"job_id":val["job_id"],"progress":progress});
                                            if let Ok(e) = Envelope::new(MessageType::MusicProgress, &payload) {
                                                if let Ok(raw) = serde_json::to_string(&e) {
                                                    let _ = output.try_normal(raw);
                                                }
                                            }
                                        }
                                    }
                                };
                                if let Ok(e) = Envelope::new(MessageType::MusicResult, &res_val) {
                                    if let Ok(raw) = serde_json::to_string(&e) {
                                        let _ = output.send_normal(raw).await;
                                    }
                                }
                            };
                            // M06：下载过程中 Server 断连不等于用户取消，持久化下载任务脱离 WS 生命周期继续运行，
                            // 断连后由重连时的 `download.status` 自动对账；非下载请求随连接退出清理。
                            if download {
                                tokio::spawn(run_request);
                            } else {
                                music_requests.spawn(run_request);
                            }
                        }
                    }
                    MessageType::UploadTicket => {
                        if let Ok(ticket) = env.parse_payload::<UploadTicketPayload>() {
                            if !ticket.upload_id.is_empty() && ticket.task_id.len() <= 128 {
                                let matches_request = task_journal.get(&ticket.task_id).is_some_and(|entry| {
                                    entry.upload_stage == Some(UploadStage::Requested)
                                        && entry.upload_id == ticket.upload_id
                                });
                                if !matches_request {
                                    tracing::warn!(
                                        task_id = %ticket.task_id,
                                        "rejected upload ticket that does not match a pending upload request"
                                    );
                                    continue;
                                }
                                task_journal.set_upload_stage(
                                    &ticket.task_id,
                                    UploadStage::Ticketed,
                                    &ticket.upload_id,
                                );
                                task_journal.set_upload_stage(
                                    &ticket.task_id,
                                    UploadStage::Uploading,
                                    &ticket.upload_id,
                                );
                                if let Some(waiter) = upload_waiters.remove(&ticket.upload_id) {
                                    let _ = waiter.send(ticket);
                                }
                            }
                        }
                    }
                    MessageType::TaskAssign=>{
                        let Ok(a)=env.parse_payload::<TaskAssignment>() else{continue};
                        let is_screenshot = a.capability == "screen.capture";
                        let task_id = a.task_id.clone();
                        if task_journal.get(&task_id).is_some_and(|entry| entry.uncertain_external_action) {
                            let unknown = session::outcome(task_id, TaskState::Unknown, Some(ErrorCode::ExternalUnknown), None);
                            let _ = send_reply(journal, &outbound, MessageType::TaskResult, &unknown, true).await;
                            continue;
                        }
                        let task=TaskRef{task_id:a.task_id.clone()};
                        let result=session::assign(&ctx.tasks,&platform,a.clone());
                        if has_overlay && result.is_none() && !is_screenshot {
                            bar.begin(&a);
                        }
                        if result.as_ref().map_or(true,|r|r.state==TaskState::Succeeded){
                            let _ = send_reply(journal,&outbound,MessageType::TaskAccepted,&task,true).await;
                        }
                        if let Some(r)=result{
                            let _ = send_reply(journal,&outbound,MessageType::TaskResult,&r,true).await;
                        } else if is_screenshot {
                            if task_journal
                                .get(&task_id)
                                .is_some_and(|entry| entry.upload_stage == Some(UploadStage::Cancelled))
                            {
                                ctx.tasks.remove(&task_id);
                                let cancelled = session::outcome(
                                    task_id.clone(),
                                    TaskState::Cancelled,
                                    Some(ErrorCode::Cancelled),
                                    None,
                                );
                                let _ = send_reply(
                                    journal,
                                    &outbound,
                                    MessageType::TaskResult,
                                    &cancelled,
                                    true,
                                )
                                .await;
                                continue;
                            }
                            if let Some(previous) = task_journal.get(&task_id).filter(|e| e.upload_stage == Some(UploadStage::Failed)) {
                                ctx.tasks.remove(&task_id);
                                let reason = if previous.uncertain_external_action { ErrorCode::ExternalUnknown } else { ErrorCode::Upload };
                                let state = if previous.uncertain_external_action { TaskState::Unknown } else { TaskState::Failed };
                                let failed = session::outcome(task_id, state, Some(reason), None);
                                let _ = send_reply(journal, &outbound, MessageType::TaskResult, &failed, true).await;
                                continue;
                            }
                            let (request_id, upload_id) = session::new_upload_ids(&task_id);
                            let previous_attachment = task_journal
                                .get(&task_id)
                                .filter(|entry| {
                                    entry.upload_stage == Some(UploadStage::Committed)
                                        && !entry.attachment_id.is_empty()
                                })
                                .map(|entry| entry.attachment_id.clone());
                            if let Some(attachment_id) = previous_attachment {
                                ctx.tasks.remove(&task_id);
                                let mut result = session::outcome(
                                    task_id.clone(),
                                    TaskState::Succeeded,
                                    None,
                                    Some(serde_json::json!({
                                        "attachment_id": attachment_id,
                                        "idempotent": true
                                    })),
                                );
                                result.attachment_id = attachment_id;
                                let _ = send_reply(journal, &outbound, MessageType::TaskResult, &result, true).await;
                                continue;
                            }
                            let upload_in_progress = task_journal.get(&task_id).is_some_and(|entry| {
                                matches!(
                                    entry.upload_stage,
                                    Some(
                                        UploadStage::Requested
                                            | UploadStage::Ticketed
                                            | UploadStage::Uploading
                                    )
                                )
                            });
                            if upload_in_progress {
                                tracing::debug!(
                                    task_id = %task_id,
                                    "ignored duplicate screenshot assignment while upload is in progress"
                                );
                                continue;
                            }
                            let mut entry = TaskJournalEntry::new(task_id.clone(), "uploading", 0);
                            entry.upload_stage = Some(UploadStage::Requested);
                            entry.upload_id = upload_id.clone();
                            task_journal.record(entry);
                            let (ticket_tx, ticket_rx) = oneshot::channel();
                            upload_waiters.insert(upload_id.clone(), ticket_tx);
                            upload_tasks.insert(task_id.clone(), upload_id.clone());
                            let request = UploadRequestPayload {
                                task_id: task_id.clone(),
                                request_id: request_id.clone(),
                                upload_id: upload_id.clone(),
                                mime: "image/jpeg".into(),
                                sha256: String::new(),
                                size: 0,
                            };
                            if send_reply(journal, &outbound, MessageType::UploadRequest, &request, true).await.is_err() {
                                upload_waiters.remove(&upload_id);
                                upload_tasks.remove(&task_id);
                                task_journal.mark_upload_failed(&task_id, "reliable_outbox_full");
                                ctx.tasks.remove(&task_id);
                                tracing::error!(task_id = %task_id, "screenshot upload request could not be queued");
                                continue;
                            }
                            let cfg = cfg.clone();
                            let native = ctx.native_helper.clone();
                            let tx = screenshot_tx.clone();
                            let result_upload_id = upload_id.clone();
                            let worker_key = upload_id.clone();
                            let worker = tokio::spawn(async move {
                                let result = match tokio::time::timeout(Duration::from_secs(90), ticket_rx).await {
                                    Ok(Ok(ticket)) => {
                                        match session::capture_and_upload(&cfg, &native, &task_id, &request_id, &upload_id, ticket).await {
                                            Ok((attachment, data)) => {
                                                let mut result = session::outcome(task_id.clone(), TaskState::Succeeded, None, Some(serde_json::json!({"attachment_id": attachment, "upload": data})));
                                                result.attachment_id = attachment;
                                                result
                                            },
                                            Err(err) => {
                                                tracing::warn!(task_id = %task_id, error = %err, "screenshot capture or upload failed");
                                                let code = if err == "E_DESKTOP_LOCKED" {
                                                    ErrorCode::DesktopLocked
                                                } else if err == "E_HELPER_UNAVAILABLE" {
                                                    ErrorCode::HelperUnavailable
                                                } else if err == "E_CAP_UNSUPPORTED" {
                                                    ErrorCode::CapUnsupported
                                                } else if err == "E_TIMEOUT" {
                                                    ErrorCode::Timeout
                                                } else if err == "E_CANCELLED" {
                                                    ErrorCode::Cancelled
                                                } else if err.starts_with("E_UPLOAD") {
                                                    ErrorCode::Upload
                                                } else {
                                                    ErrorCode::Internal
                                                };
                                                session::outcome(task_id.clone(), TaskState::Failed, Some(code), Some(serde_json::json!({"error": err})))
                                            }
                                        }
                                    },
                                    Ok(Err(_)) => session::outcome(task_id.clone(), TaskState::Cancelled, Some(ErrorCode::Cancelled), None),
                                    Err(_) => session::outcome(task_id.clone(), TaskState::Failed, Some(ErrorCode::Timeout), None),
                                };
                                let _ = tx.send((result_upload_id, result));
                            });
                            upload_workers.insert(worker_key, worker);
                        }
                    }
                    MessageType::McpTaskDisplay if has_overlay => {
                        if let Ok(display) = env.parse_payload::<gh_protocol::TaskDisplay>() {
                            if ctx.tasks.running(&display.task_id) { bar.step(display); }
                        }
                    }
                    MessageType::TaskPause|MessageType::TaskResume|MessageType::TaskCancel|MessageType::McpTaskFinish=>{
                        let Ok(ctrl)=env.parse_payload::<TaskControl>() else{continue};
                        let id=ctrl.task_id;
                        if env.msg_type!=MessageType::TaskResume{
                            if let Some((handle, _))=pending.get(&id){handle.abort()}
                        }
                        match env.msg_type{
                            MessageType::TaskCancel=>{
                                bar.finish(&id, TaskState::Cancelled);
                                if let Some(upload_id) = upload_tasks.remove(&id) {
                                    upload_waiters.remove(&upload_id);
                                    if let Some(worker) = upload_workers.remove(&upload_id) { worker.abort(); }
                                }
                                task_journal.cancel_upload(&id);
                                ctx.tasks.remove(&id);
                                let result=session::outcome(id,TaskState::Cancelled,Some(ErrorCode::Cancelled),None);
                                let _ = send_reply(journal,&outbound,MessageType::TaskResult,&result,true).await;
                            }
                            MessageType::McpTaskFinish=>{
                                // Parse optional terminal state (matching Go TaskResultPayload);
                                // fall back to Succeeded for legacy TaskRef-only finish frames so
                                // Android overlay triggers its completion animation.
                                let finish_state = env
                                    .parse_payload::<gh_protocol::TaskResultPayload>()
                                    .map(|r| r.state)
                                    .unwrap_or(TaskState::Succeeded);
                                bar.finish(&id, finish_state);
                                if let Some(upload) = upload_tasks.remove(&id) {
                                    upload_waiters.remove(&upload);
                                    if let Some(worker) = upload_workers.remove(&upload) { worker.abort(); }
                                    task_journal.cancel_upload(&id);
                                }
                                ctx.tasks.remove(&id);
                            }
                            _=>{
                                let state=if env.msg_type==MessageType::TaskPause{TaskState::Paused}else{TaskState::Running};
                                if let Some(task)=ctx.tasks.list().into_iter().find(|t|t.task_id==id){
                                    ctx.tasks.update_state(&id,state,task.step_index);
                                    bar.state(&id, state);
                                    let status=TaskStatus{task_id:id,state,step_index:task.step_index,heartbeat_only:false,call_id:String::new(),returning:false};
                                    let _ = send_reply(journal,&outbound,MessageType::TaskHeartbeat,&status,true).await;
                                }
                            }
                        }
                    }
                    MessageType::McpToolCall=>{
                        let Ok(call)=env.parse_payload::<MCPCall>() else{continue};
                        let id=call.task_id.clone();
                        let reason=if !ctx.tasks.running(&id) || call.display.task_id!=id{Some("E_CANCELLED")}
                            else if pending.len()>=8 || pending.contains_key(&id){Some("E_BUSY")}else{None};
                        if let Some(code)=reason{
                            let _ = send_reply(journal,&outbound,MessageType::McpToolResult,&session::failed(&call,code),true).await;
                            continue
                        }
                        ctx.tasks.update_state(&id,TaskState::Running,call.display.step_index);
                        if has_overlay { bar.step(call.display.clone()); }
                        let (handle,registration)=AbortHandle::new_pair();
                        pending.insert(id.clone(), (handle, call.call_id.clone()));
                        if welcome.task_heartbeat && welcome.active_task_heartbeat {
                            let status = TaskStatus {
                                task_id: id.clone(), state: TaskState::Running, step_index: call.display.step_index,
                                heartbeat_only: true, call_id: call.call_id.clone(), returning: false,
                            };
                            let _ = send_reply(journal, &outbound, MessageType::TaskHeartbeat, &status, false).await;
                        }
                        let audio=ctx.audio.clone();
                        let native=ctx.native_helper.clone();
                        let caps=caps.clone();
                        let tasks_for_call=ctx.tasks.clone();
                        let guard = work_counter.acquire();
                        let deadline=ctx.tasks.deadline(&id).unwrap_or_default();
                        let uploader_for_call=browser_uploader.clone();
                        calls.push(async move{
                            let _work_guard = guard;
                            // Go `toolTimeout`：按工具计算等待时长，并受任务 deadline 约束；浏览器截图含上传闭环预留 95s。
                            let tool_wait=gh_protocol::tool_timeout_secs(&call.tool_name,call.arguments.get().as_bytes());
                            let budget=(deadline-now_unix_ms()).max(0) as u64;
                            let timeout=std::time::Duration::from_millis(budget.min(tool_wait*1000).max(1000));
                            let action=Abortable::new(session::tool_call(&audio,cfg,&native,&call,&caps,Some(&tasks_for_call),Some(&uploader_for_call)),registration);
                            let result=match tokio::time::timeout(timeout,action).await{
                                Ok(Ok(reply))=>reply,
                                Ok(Err(_))=>session::failed(&call,"E_CANCELLED"),
                                Err(_)=>session::failed(&call,"E_TIMEOUT")
                            };
                            (id,result)
                        });
                    }
                    MessageType::FileRequest if env.seq == 0 => {
                        if let Ok(call) = env.parse_payload::<gh_files::Call>() {
                            let relay = Arc::clone(&ssh_relay);
                            let out = outbound.clone();
                            let busy = file_requests.len() >= 4;
                            let request = async move {
                                let action = async {
                                    if busy { return Err("设备文件操作繁忙，请稍后重试。".to_owned()); }
                                    if call.target.is_empty() && call.generation == 0 {
                                        gh_files::native(&call.request).await.map_err(|e| e.to_string())
                                    } else {
                                        relay.files(&call).await
                                    }
                                };
                                let result = tokio::time::timeout(std::time::Duration::from_secs(115), action)
                                    .await.unwrap_or_else(|_| Err("文件操作超时，请刷新确认结果。".into()));
                                let reply = gh_protocol::SshMcpResultPayload {
                                    call_id: call.id, target_device_id: call.target, generation: call.generation,
                                    task_id: String::new(),
                                    data: result.as_ref().ok().and_then(|v| serde_json::value::to_raw_value(v).ok()),
                                    error: result.err().unwrap_or_default(),
                                };
                                if let Ok(frame) = Envelope::new(MessageType::FileResult, &reply) {
                                    if let Ok(raw) = serde_json::to_string(&frame) {
                                        let _ = out.send_normal(raw).await;
                                    }
                                }
                            };
                            if busy { request.await; } else { file_requests.spawn(request); }
                        }
                    }
                    MessageType::SmsRequest if env.seq == 0 => {
                        if let Ok(call) = env.parse_payload::<gh_protocol::SmsCall>() {
                            let out = outbound.clone();
                            let busy = sms_requests.len() >= 4;
                            let request = async move {
                                let action = async {
                                    if busy {
                                        return Err("设备短信操作繁忙，请稍后重试。".to_owned());
                                    }
                                    crate::integrations::handle_sms_request(call.request).await
                                };
                                let result = tokio::time::timeout(
                                    std::time::Duration::from_secs(25),
                                    action,
                                )
                                .await
                                .unwrap_or_else(|_| Err("短信读取超时，请稍后重试。".to_owned()));
                                let reply = gh_protocol::SmsResultPayload {
                                    call_id: call.id,
                                    data: result
                                        .as_ref()
                                        .ok()
                                        .and_then(|v| serde_json::value::to_raw_value(v).ok()),
                                    error: result.err().unwrap_or_default(),
                                };
                                if let Ok(frame) = Envelope::new(MessageType::SmsResult, &reply) {
                                    if let Ok(raw) = serde_json::to_string(&frame) {
                                        let _ = out.send_normal(raw).await;
                                    }
                                }
                            };
                            if busy {
                                request.await;
                            } else {
                                sms_requests.spawn(request);
                            }
                        }
                    }
                    MessageType::TerminalOpen => {
                        if let Ok(tf) = env.parse_payload::<gh_protocol::TerminalFrame>() {
                            let result = if tf.target_device_id.trim().is_empty() {
                                terminals.open_process(&tf, Arc::clone(&outbound))
                            } else {
                                ssh_relay.open_terminal(&tf, Arc::clone(&outbound))
                            };
                            if let Err(err) = result {
                                crate::integrations::send_terminal_exit_for(
                                    &outbound,
                                    &tf.session_id,
                                    &tf.target_device_id,
                                    tf.generation,
                                    None,
                                    &err,
                                )
                                .await;
                            }
                        }
                    }
                    MessageType::TerminalInput => {
                        if let Ok(tf) = env.parse_payload::<gh_protocol::TerminalFrame>() {
                            let result = if tf.target_device_id.trim().is_empty() {
                                terminals.write_input(&tf.session_id, &tf.data).await
                            } else {
                                ssh_relay.write_terminal_input(&tf)
                            };
                            if let Err(err) = result {
                                crate::integrations::send_terminal_exit_for(
                                    &outbound,
                                    &tf.session_id,
                                    &tf.target_device_id,
                                    tf.generation,
                                    None,
                                    &err,
                                )
                                .await;
                            }
                        }
                    }
                    MessageType::TerminalResize => {
                        if let Ok(tf) = env.parse_payload::<gh_protocol::TerminalFrame>() {
                            if tf.target_device_id.trim().is_empty() {
                                terminals.resize(
                                    &tf.session_id,
                                    tf.cols.max(20) as u16,
                                    tf.rows.max(5) as u16,
                                );
                            } else {
                                let _ = ssh_relay.resize_terminal(&tf);
                            }
                        }
                    }
                    MessageType::TerminalClose => {
                        if let Ok(tf) = env.parse_payload::<gh_protocol::TerminalFrame>() {
                            if tf.target_device_id.trim().is_empty() {
                                terminals.close(&tf.session_id);
                            } else {
                                ssh_relay.close_terminal(&tf);
                            }
                        }
                    }
                    MessageType::RdpPreflight | MessageType::RdpUnlock | MessageType::RdpLock => {
                        if let Ok(req) = env.parse_payload::<gh_protocol::DesktopRequest>() {
                            let kind = env.msg_type;
                            let native = ctx.native_helper.clone();
                            let out = outbound.clone();
                            let cfg_cloned = cfg.clone();
                            tokio::spawn(async move {
                                // 在 Core（Windows Session 0 服务上下文）执行合法授权 RDP 预检与解锁，
                                // 锁屏优先使用交互桌面 Helper 并在未就绪时由 Session 0 Core 兜底。
                                let result = crate::integrations::execute_core_rdp_operation(
                                    &cfg_cloned,
                                    &native,
                                    kind,
                                    req,
                                )
                                .await;
                                if let Ok(e) = Envelope::new(MessageType::RdpResult, &result) {
                                    if let Ok(raw) = serde_json::to_string(&e) {
                                        let _ = out.send_normal(raw).await;
                                    }
                                }
                            });
                        }
                    }
                    MessageType::BrowserExtStatus => {
                        let Ok(query)=env.parse_payload::<gh_protocol::BrowserStatusRequest>() else {continue;};
                        let req=query.request;
                        let browser=match query.browser.as_str(){""|"chrome"=>"chrome","edge"=>"edge",_=>continue};
                        if env.seq!=0 || req.operation_id.len()!=26 || !req.ticket.is_empty() || req.session_id!=0 || req.port!=0 || req.expires_at<=now_unix_ms(){continue;}
                        let native = ctx.native_helper.clone();
                        let out = outbound.clone();
                        tokio::spawn(async move {
                            let budget=req.expires_at.saturating_sub(now_unix_ms()).clamp(0,10000);
                            if budget==0{return;}
                            let bridge_connected =
                                crate::integrations::windows_browser_bridge().is_connected(browser);
                            let mut status = native
                                .call_method(
                                    "browser.ext_status",
                                    serde_json::json!({"browser":browser}),
                                    std::time::Duration::from_millis(budget as u64),
                                )
                                .await
                                .ok()
                                .and_then(|v| {
                                    serde_json::from_value::<gh_protocol::BrowserExtensionStatus>(v)
                                        .ok()
                                })
                                .filter(|s| s.valid_for(browser) && now_unix_ms() < req.expires_at);
                            if bridge_connected {
                                match status.as_mut() {
                                    Some(st) => {
                                        st.connected = true;
                                        st.installed = true;
                                    }
                                    None if now_unix_ms() < req.expires_at => {
                                        status = Some(gh_protocol::BrowserExtensionStatus {
                                            browser: browser.to_owned(),
                                            installed: true,
                                            connected: true,
                                            registered: true,
                                            bundle_present: true,
                                            version: crate::integrations::BROWSER_BUNDLE_VERSION
                                                .to_owned(),
                                            extension_id: crate::integrations::BROWSER_EXTENSION_ID
                                                .to_owned(),
                                            already_installed: false,
                                            already_uninstalled: false,
                                            error: String::new(),
                                        });
                                    }
                                    None => {}
                                }
                            }
                            let ok=status.is_some();
                            let result = gh_protocol::DesktopResult {
                                operation_id: req.operation_id,
                                kind: MessageType::BrowserExtStatus,
                                ok,
                                stage: String::new(),
                                code: if ok { None } else { Some(ErrorCode::Internal) },
                                detail: status.and_then(|s|serde_json::value::to_raw_value(&s).ok()),
                            };
                            if let Ok(e) =
                                Envelope::new(MessageType::BrowserExtStatusResult, &result)
                            {
                                if let Ok(raw) = serde_json::to_string(&e) {
                                    let _ = out.send_normal(raw).await;
                                }
                            }
                        });
                    }
                    MessageType::SshConnect if env.seq == 0 && matches!(platform, Platform::Windows | Platform::Linux) => {
                        if let Ok(req) = env.parse_payload::<gh_protocol::SshConnectPayload>() {
                            ssh_relay.connect(req, outbound.clone());
                        }
                    }
                    MessageType::SshDisconnect if env.seq == 0 => {
                        if let Ok(req) = env.parse_payload::<gh_protocol::SshDisconnectPayload>() {
                            ssh_relay.disconnect(&req);
                        }
                    }
                    MessageType::SshMcpCall if env.seq == 0 => {
                        if let Ok(call) = env.parse_payload::<gh_protocol::SshMcpCallPayload>() {
                            let relay = Arc::clone(&ssh_relay);
                            let out = outbound.clone();
                            tokio::spawn(async move {
                                let res = relay.handle_mcp_call(&call).await;
                                if let Ok(e) = Envelope::new(MessageType::SshMcpResult, &res) {
                                    if let Ok(raw) = serde_json::to_string(&e) {
                                        let _ = out.send_normal(raw).await;
                                    }
                                }
                            });
                        }
                    }
                    MessageType::AgentUpdate | MessageType::AndroidApkUpdate => {
                        if let Ok(op) = env.parse_payload::<gh_protocol::Operation>() {
                            let op_id = op.id.clone();
                            let kind = env.msg_type;
                            let kind_label = format!("{kind:?}");
                            if detached_update_active
                                .swap(true, std::sync::atomic::Ordering::AcqRel)
                            {
                                let busy = gh_protocol::OperationOutcome {
                                    id: op_id,
                                    success: false,
                                    detail: "已有升级任务正在后台下载执行中，请勿重复发起".into(),
                                };
                                let _ = send_reply(
                                    journal,
                                    &outbound,
                                    MessageType::AgentUpdateResult,
                                    &busy,
                                    true,
                                )
                                .await;
                                continue;
                            }
                            let tx = detached_tx.clone();
                            let active = Arc::clone(detached_update_active);
                            let op_cfg = cfg.clone();
                            let op_platform = platform.clone();
                            let native = Arc::clone(&ctx.native_helper);
                            tokio::spawn(async move {
                                let update = crate::integrations::handle_core_operation(
                                    &op_cfg,
                                    &op_platform,
                                    &native,
                                    kind,
                                    op,
                                );
                                let decision = super::task_wake::with_update_wake(android, update).await;
                                active.store(false, std::sync::atomic::Ordering::Release);
                                let _ = tx.send(DetachedOpOutcome {
                                    op_id,
                                    kind_label,
                                    decision,
                                });
                            });
                        }
                    }
                    MessageType::AgentRestart
                    | MessageType::HelperRestart
                    | MessageType::LogCollect
                    | MessageType::AgentRollback
                    | MessageType::AgentUninstall
                    | MessageType::DeviceReboot
                    | MessageType::DeviceWake
                    | MessageType::DeviceScreenOff => {
                        if let Ok(op) = env.parse_payload::<gh_protocol::Operation>() {
                            let op_id = op.id.clone();
                            let kind = env.msg_type;
                            let kind_label = format!("{kind:?}");
                            let op_cfg = cfg.clone();
                            let op_platform = platform.clone();
                            let native = Arc::clone(&ctx.native_helper);
                            core_ops.spawn(async move {
                                let decision = crate::integrations::handle_core_operation(
                                    &op_cfg,
                                    &op_platform,
                                    &native,
                                    kind,
                                    op,
                                )
                                .await;
                                (op_id, kind_label, decision)
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
    };

    // 6. 断连强制清理：停表、关闭全部终端子进程、清理 SSH 代理会话、清队列、中止写任务。
    let _ = route_stop_tx.send(true);
    // Only a previously authenticated session gets one reconnect window.
    // Failed connection attempts cannot renew it indefinitely.
    if android && !graceful_shutdown && !needs_re_enroll {
        let _ = crate::platform::android::acquire_wake_lock("ghosthand_reconnect", Duration::from_secs(30));
    }
    drop(hb_wake_lock);
    drop(bar);
    if android { ctx.native_helper.online.send_replace(false); }
    crate::platform::android::write_status(false);
    for (id, (handle, _)) in pending.drain() {
        handle.abort();
        if ctx.tasks.deadline(&id).is_some() {
            task_journal.mark_uncertain(&id);
            ctx.tasks.remove(&id);
        }
    }
    drop(calls);
    for (_, worker) in upload_workers.drain() { worker.abort(); }
    core_ops.abort_all();
    for id in upload_tasks.keys() { ctx.tasks.remove(id); }
    task_journal.recover_interrupted_uploads();
    music_requests.abort_all();
    file_requests.abort_all();
    sms_requests.abort_all();
    terminals.close_all();
    drop(relay_guard);
    probe_supervisor.stop_all().await;
    writer_task.abort();
    SessionOutcome {
        rotated_token,
        needs_re_enroll,
        graceful_shutdown,
        connected_duration: Some(connected_at.elapsed()),
        reason: loop_reason,
    }
}

async fn send_reply<T: serde::Serialize>(
    journal: &mut ConnectionJournal,
    queue: &PriorityOutboundQueue,
    kind: MessageType,
    data: &T,
    reliable: bool,
) -> Result<(), String> {
    if let Ok(mut env) = Envelope::new(kind.clone(), data) {
        env.ack = journal.peer_ack;
        if reliable {
            let depth = journal.outbox_len();
            env = journal.try_alloc_reliable(env).map_err(|error| {
                queue.signal_failure();
                let task_id = serde_json::to_value(data)
                    .ok()
                    .and_then(|value| value.get("task_id").and_then(serde_json::Value::as_str).map(str::to_owned))
                    .unwrap_or_default();
                tracing::error!(
                    task_id = %task_id,
                    message_type = ?kind,
                    outbox_depth = depth,
                    error,
                    "reliable outbox backpressure rejected frame"
                );
                error.to_owned()
            })?;
        }
        if let Ok(raw) = serde_json::to_string(&env) {
            if reliable {
                queue.send_control(raw).await.map_err(|error| {
                    tracing::error!(message_type = ?kind, error = %error, "failed to enqueue reliable reply");
                    error
                })?;
            } else {
                queue.send_normal(raw).await.map_err(|error| {
                    tracing::warn!(message_type = ?kind, error = %error, "failed to enqueue reply");
                    error
                })?;
            }
            return Ok(())
        }
        if reliable { queue.signal_failure(); }
        return Err("failed to serialize reply envelope".to_owned());
    }
    if reliable { queue.signal_failure(); }
    Err("failed to construct reply envelope".to_owned())
}
