//! Agent WebSocket Hub (`/api/agent/connect`): authenticates hello/welcome, manages conn_gen,
//! dispatches probe snapshots, ingests TCPing/host frames, and routes music/task/state frames.

const LOST_OPERATION: &str = "节点已重新连接，未收到最终回执，无法确认操作结果。";
pub(crate) const TRIAL_TIMEOUT: &str = "已受理版本切换，但等待最终健康确认超时。";

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::extract::ws::{close_code, CloseFrame, Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use gh_protocol::{
    now_unix_ms, supports_brain, supports_tasks, token_hash,
    CapabilitiesReport, DesktopPolicy, DeviceState, Envelope, HelloPayload, MessageType,
    MusicSourceSyncResultPayload, OperationOutcome, Platform, ProbeAppliedPayload,
    ProbeFactsPayload, ProbeHostSamplePayload, ProbeTcpResultPayload, TerminalFrame, TtsSyncResult,
    WelcomePayload,
};
use rusqlite::{params, OptionalExtension};
use subtle::ConstantTimeEq;
use tokio::sync::{mpsc, watch, Notify};

use crate::agents::ack::{AckTracker, SeqDecision};
use crate::agents::heartbeat::{is_valid_device_state, negotiate_heartbeat};
use crate::agents::operations::CORE_UPDATE_COMPONENT;
use crate::agents::outbox::load_outbox_batch;
use crate::agents::peer::{ConnectedPeer, ReplySource};
use crate::db::DbStores;
use crate::fleet::terminal_models::TerminalWsEvent;
use crate::http::sse::CoreEventBus;
use crate::music::requests::MusicRequestService;
use crate::probe::{
    build_device_probe_detail, check_probe_access, ingest_host_sample, ingest_tcp_result,
    record_probe_applied_revision, summarize_probe_detail,
    HostStateCache, ProbeHostDeltaDto, ProbeLiveHub, ProbeRuntimeRegistry, ProbeTcpDeltaDto,
    TcpWindowCache,
};
use crate::workbench::reports::apply_agent_task_frame;

type OpenedSession = (
    u64, u64, bool, bool, String, String, Option<DesktopPolicy>, Vec<gh_protocol::TaskControl>,
);

// Early 2.0 Core builds put a snapshot digest in both protocol identifier fields.
// Always ask those clients for the actual report, including on a resumed session.
fn uses_legacy_snapshot(version: &str, hash: &str) -> bool {
    version == "2.0.0-alpha.1"
        && hash.len() == 64
        && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

fn legacy_snapshot_supports_brain(
    platform: &str,
    helper: &str,
    report: &CapabilitiesReport,
) -> bool {
    let payload = &report.report;
    if !matches!(platform, "linux" | "windows" | "android")
        || !payload.capabilities.iter().any(|cap| {
            cap.id == gh_protocol::BRAIN_TASK_CAPABILITY && cap.version == 1
                && cap.lane == gh_protocol::Lane::Ui && !cap.disabled_by_default
        })
    {
        return false;
    }
    // Reproduce the old Core's serialization. The browser flag was local to the
    // native bridge and was never included in the report itself.
    let mut snapshot = serde_json::json!({
        "platform": platform,
        "helper_state": helper,
        "browser_bridge_ready": false,
        "capabilities": payload.capabilities,
        "tools": payload.tools,
        "resources": payload.resources.iter().map(|r| &r.uri).collect::<Vec<_>>(),
    });
    [false, true].into_iter().any(|ready| {
        snapshot["browser_bridge_ready"] = serde_json::json!(ready);
        serde_json::to_vec(&snapshot)
            .is_ok_and(|bytes| gh_protocol::sha256_hex(&bytes) == report.hash)
    })
}

#[derive(Clone)]
pub struct AgentHub {
    peers: Arc<RwLock<HashMap<String, ConnectedPeer>>>,
    pub(crate) ssh_sessions: Arc<crate::fleet::SshSessionManager>,
    pub(crate) agent_keys: Arc<crate::auth::AgentKeys>,
    stores: DbStores,
    events: CoreEventBus,
    probe_runtime: Arc<ProbeRuntimeRegistry>,
    probe_windows: Arc<TcpWindowCache>,
    probe_host_cache: Arc<HostStateCache>,
    probe_live: ProbeLiveHub,
    music_requests: Arc<MusicRequestService>,
    behind_cloudflare: bool,
}

impl AgentHub {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        stores: DbStores,
        agent_keys: Arc<crate::auth::AgentKeys>,
        events: CoreEventBus,
        probe_runtime: Arc<ProbeRuntimeRegistry>,
        probe_windows: Arc<TcpWindowCache>,
        probe_host_cache: Arc<HostStateCache>,
        probe_live: ProbeLiveHub,
        music_requests: Arc<MusicRequestService>,
        behind_cloudflare: bool,
    ) -> Self {
        Self {
            peers: Arc::new(RwLock::new(HashMap::new())),
            ssh_sessions: Arc::new(crate::fleet::SshSessionManager::new()),
            agent_keys,
            stores,
            events,
            probe_runtime,
            probe_windows,
            probe_host_cache,
            probe_live,
            music_requests,
            behind_cloudflare,
        }
    }

    pub(crate) fn audio_devices(&self) -> Vec<String> {
        self.peers
            .read()
            .expect("hub peers lock")
            .values()
            .filter(|p| p.tts_ready)
            .map(|p| p.device_id.clone())
            .collect()
    }

    pub fn get_peer(&self, device_id: &str) -> Option<ConnectedPeer> {
        self.peers
            .read()
            .expect("hub peers lock")
            .get(device_id)
            .cloned()
    }

    /// 唤醒指定在线节点的 `outbox` 可靠下发循环（有新运维、热更新或任务入队后立即下发）。
    pub fn wake_outbox(&self, device_id: &str) {
        if let Some(peer) = self.get_peer(device_id) {
            peer.wake_outbox();
        }
    }

    /// 主动断开并清理指定设备的在线会话（立即终止 WS 读写循环并清空运行时状态，T3 修复）。
    pub fn disconnect_peer(&self, device_id: &str) {
        self.disconnect_matching_peer(device_id, None);
    }

    fn disconnect_matching_peer(&self, device_id: &str, expected: Option<u64>) {
        let mut map = self.peers.write().expect("hub peers lock");
        if expected.is_some() && map.get(device_id).map(|p| p.conn_gen) != expected {
            return;
        }
        if let Some(old) = map.remove(device_id) {
            old.force_close();
            old.detach_all_terminals();
            self.ssh_sessions.retire_host(device_id, old.conn_gen);
        }
        self.probe_runtime.invalidate(device_id);
        self.probe_host_cache.clear_device(device_id);
        self.probe_live.publish_reset(device_id);
    }

    /// Recheck after registration as revocation or re-pairing may have committed
    /// between the handshake transaction and insertion into the in-memory map.
    pub(crate) async fn validate_peer_generation(&self, device_id: &str, generation: u64) -> bool {
        let dev = device_id.to_owned();
        let valid = self.stores.main.read(move |db| db.query_row(
            "SELECT EXISTS(SELECT 1 FROM devices d JOIN device_credentials c ON c.device_id=d.id
             WHERE d.id=?1 AND d.conn_gen=?2 AND c.revoked_at IS NULL AND d.conn_state<>'offline')",
            params![dev, generation], |r| r.get::<_, bool>(0),
        )).await;
        if !matches!(valid, Ok(true)) {
            self.disconnect_matching_peer(device_id, Some(generation));
            return false;
        }
        self.get_peer(device_id).is_some_and(|p| p.conn_gen == generation)
    }

    /// 向在线且协商成功的节点下发最新 `probe.configure` 快照；指标库降级时自动暂停采集但保留主库期望配置（D2/T1/T3 修复）。
    pub async fn push_probe_config(&self, device_id: &str) {
        let Some(peer) = self.get_peer(device_id) else {
            return;
        };
        if !peer.probe_v1 {
            return;
        }
        let _push = peer.probe_push.lock().await;
        let Some(peer) = self.get_peer(device_id).filter(|p| p.conn_gen == peer.conn_gen) else {
            return;
        };
        let metrics_degraded = self.stores.metrics.is_none();
        match self
            .probe_runtime
            .build_configure_snapshot(
                &self.stores.main,
                device_id,
                peer.conn_gen,
                peer.heartbeat_sec,
                metrics_degraded,
            )
            .await
        {
            Ok(cfg) => {
                {
                    let map = self.peers.read().expect("hub peers lock");
                    if map.get(device_id).map(|p| p.conn_gen) != Some(peer.conn_gen) {
                        self.probe_runtime.invalidate_generation(device_id, peer.conn_gen);
                        return;
                    }
                    if !cfg.enabled || !cfg.host_enabled {
                        self.probe_host_cache.clear_device(device_id);
                    }
                    if !cfg.enabled {
                        self.probe_live.publish_reset(device_id);
                    }
                }
                let _ = peer.send_zero_seq(MessageType::ProbeConfigure, &cfg).await;
            }
            Err(err) => {
                tracing::warn!(device_id, error = %err, "failed to build probe.configure snapshot");
            }
        }
    }

    /// Handle a newly upgraded Agent WebSocket connection on `/api/agent/connect`.
    pub async fn handle_socket(self, socket: WebSocket, remote_ip: String) {
        let (mut ws_tx, mut ws_rx) = socket.split();

        // 1. 5 秒握手超时读取首帧，必须为 seq=0/ack=0 的合法 `hello` 帧。
        let first_text = match tokio::time::timeout(Duration::from_secs(5), ws_rx.next()).await {
            Ok(Some(Ok(Message::Text(text)))) => text,
            _ => {
                let _ = ws_tx.close().await;
                return;
            }
        };
        let hello_env: Envelope = match serde_json::from_str::<Envelope>(&first_text) {
            Ok(env)
                if env.validate().is_ok()
                    && env.msg_type == MessageType::Hello
                    && env.seq == 0
                    && env.ack == 0 =>
            {
                env
            }
            _ => {
                let _ = ws_tx.close().await;
                return;
            }
        };
        let hello: HelloPayload = match hello_env.parse_payload() {
            Ok(p) => p,
            Err(_) => {
                let _ = ws_tx.close().await;
                return;
            }
        };
        if !gh_protocol::is_valid_ulid(&hello.device_id)
            || hello.device_id == crate::agents::inventory::FREE_CHAT_DEVICE_ID
            || !is_valid_device_state(&hello.state)
            || (hello.fresh && (hello.last_ack != 0 || !hello.running_tasks.is_empty()))
        {
            let _ = ws_tx
                .send(Message::Close(Some(CloseFrame {
                    code: close_code::POLICY,
                    reason: "E_AUTH".into(),
                })))
                .await;
            let _ = ws_tx.close().await;
            return;
        }

        // 2. Authenticate device_id + token (reject revoked or SSH/invalid identities).
        let Ok(token_digest) = token_hash(&hello.token) else {
            let _ = ws_tx
                .send(Message::Close(Some(CloseFrame {
                    code: close_code::POLICY,
                    reason: "E_AUTH".into(),
                })))
                .await;
            let _ = ws_tx.close().await;
            return;
        };
        let auth_res = self
            .authenticate_and_open_session(&hello, &token_digest, &remote_ip)
            .await;
        let Ok((
            conn_gen,
            last_ack,
            is_ssh,
            need_caps,
            core_update_id,
            token_rotate,
            desktop_policy,
            mut deferred_cancels,
        )) = auth_res
        else {
            let _ = ws_tx
                .send(Message::Close(Some(CloseFrame {
                    code: close_code::POLICY,
                    reason: "E_AUTH".into(),
                })))
                .await;
            let _ = ws_tx.close().await;
            return;
        };

        let device_id = hello.device_id.clone();
        let core_sha256 = hello.core_sha256.clone();
        let mut hb = negotiate_heartbeat(
            &hello.platform,
            hello.state.heartbeat_sec,
            self.behind_cloudflare,
        );
        let heartbeat_sec = hb.heartbeat_sec;
        let terminal_operations = hello.terminal_operations
            && matches!(
                hello.platform,
                Platform::Windows | Platform::Linux | Platform::Android
            );

        // 3. 协商 2.0 探针能力：降级回旧 Core 时刷新并清除已记录的旧探针能力（T3 修复）。
        let probe_v1 = !is_ssh && hello.supports_tcping_v1();
        let host_v1 = probe_v1 && hello.probe_fields.iter().any(|f| f == "host_v1");
        let music_jobs_v1 = !is_ssh && hello.music_jobs_v1;

        // 4. Send `welcome`.
        let welcome = WelcomePayload {
            conn_gen,
            heartbeat_max_sec: hb.heartbeat_max_sec,
            heartbeat_sec: hb.heartbeat_sec,
            server_time: now_unix_ms(),
            last_ack,
            need_caps,
            token_rotate,
            active_task_heartbeat: hello.task_inventory,
            task_heartbeat: hello.task_inventory,
            core_update_id,
            desktop_policy,
            probe_version: if probe_v1 { Some(1) } else { None },
            music_jobs_v1,
        };
        let Ok(welcome_env) = Envelope::new(MessageType::Welcome, &welcome) else {
            return;
        };
        let Ok(welcome_str) = serde_json::to_string(&welcome_env) else {
            return;
        };
        if !matches!(tokio::time::timeout(Duration::from_secs(5), ws_tx.send(Message::Text(welcome_str))).await, Ok(Ok(()))) {
            let _ = self.mark_disconnected(&device_id, conn_gen).await;
            return;
        }

        // 5. 注册在线节点句柄，若存在旧连接立即主动关闭，避免双连写乱状态（T3 修复）。
        let (out_tx, mut out_rx) = mpsc::channel::<String>(256);
        let (close_tx, mut close_rx) = watch::channel(false);
        let outbox_notify = Arc::new(Notify::new());
        let mut peer = ConnectedPeer::new(
            device_id.clone(),
            conn_gen,
            heartbeat_sec,
            probe_v1,
            host_v1,
            music_jobs_v1,
            hello.music_download_manage,
            terminal_operations,
            out_tx,
            close_tx,
            Arc::clone(&outbox_notify),
        );
        // 按当前宿主连接选择终端协议。不能通过内容猜测，普通文本也可能是合法的 Base64。
        peer.terminal_base64 = hello.ssh_relay_v1 || hello.agent_version.trim().trim_start_matches('v').starts_with("2.");
        peer.file_operations = hello.file_operations && !is_ssh;
        peer.sms_operations = hello.sms_operations && !is_ssh && hello.platform == Platform::Android;
        peer.ssh_relay_v1 = hello.ssh_relay_v1 && !is_ssh && matches!(hello.platform, Platform::Windows | Platform::Linux);
        peer.browser_supported =
            hello.desktop_operations && hello.platform == gh_protocol::Platform::Windows && !is_ssh;
        peer.music_engine_ready = hello.music_engine_ready && !is_ssh;
        peer.music_strict_quality = hello.music_strict_quality && !is_ssh;
        peer.tts_ready = !is_ssh
            && matches!(hello.platform, Platform::Windows | Platform::Android)
            && (peer.music_engine_ready || hello.tts_config_hash.len() == 64);
        if peer.music_engine_ready && hello.music_verify_ready {
            peer.verify_max = hello.music_verify_max_script_size.max(0) as usize;
        }
        {
            let mut map = self.peers.write().expect("hub peers lock");
            if map.get(&device_id).is_some_and(|p| p.conn_gen > conn_gen) {
                return;
            }
            if let Some(prev) = map.insert(device_id.clone(), peer.clone()) {
                prev.detach_all_terminals();
                prev.force_close();
                self.ssh_sessions.retire_host(&device_id, prev.conn_gen);
            }
            self.probe_runtime.invalidate(&device_id);
            self.probe_host_cache.clear_device(&device_id);
            self.probe_live.publish_reset(&device_id);
        }
        if !self.validate_peer_generation(&device_id, conn_gen).await {
            let _ = self.mark_disconnected(&device_id, conn_gen).await;
            return;
        }
        self.events.device_changed(device_id.clone());

        let mut writer_task = tokio::spawn(async move {
            while let Some(text) = out_rx.recv().await {
                if !matches!(tokio::time::timeout(Duration::from_secs(5), ws_tx.send(Message::Text(text))).await, Ok(Ok(()))) {
                    return;
                }
            }
            let _ = ws_tx.close().await;
        });

        // 6. 首次建连下发 `probe.configure`（仅对声明 tcping_v1 的节点）并排空待发 `outbox` 可靠队列。
        let lease_ms = ((heartbeat_sec.max(30) as u64) * 3 * 1000).max(90_000);
        let renew_interval = Duration::from_millis((lease_ms / 3).max(30_000));
        let mut lease_ticker =
            tokio::time::interval_at(tokio::time::Instant::now() + renew_interval, renew_interval);
        lease_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        let mut outbox_fallback_tick = tokio::time::interval(Duration::from_secs(2));
        outbox_fallback_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        if probe_v1 {
            self.push_probe_config(&device_id).await;
        }

        if peer.music_engine_ready {
            use crate::music::sync::sync_sources;
            if let Err(err) = sync_sources(
                &self.stores.main,
                &self,
                &device_id,
                Some((conn_gen, &hello.music_sources_hash)),
            )
            .await
            {
                tracing::warn!(error = %err, device_id, "music reconciliation failed");
            }
        }
        if peer.tts_ready {
            if let Err(err) = crate::music::sync::sync_tts(
                &self.stores.main,
                &self,
                &device_id,
                Some((conn_gen, &hello.tts_config_hash)),
            )
            .await
            {
                tracing::warn!(error = %err, device_id, "TTS reconciliation failed");
            }
        }

        if let Err(err) = self.music_requests.reconcile_downloads(&peer).await {
            tracing::warn!(error = %err, device_id, "download reconciliation interrupted");
        }

        // 7. 收包与 `outbox` 可靠下发主循环（新旧 Agent 共用可靠序号通道，探针帧仍走独立 seq=0 通道）。
        let mut ack_tracker = AckTracker::new(last_ack, 0);
        let mut sent_outbox_seq: u64 = if hello.fresh { 0 } else { hello.last_ack };
        // The interval ticks immediately. Use the same error and teardown path for the first batch.
        let mut marked_unstable = false;
        let mut last_power = (hello.state.battery_pct, hello.state.charging);
        let mut unstable_deadline = tokio::time::Instant::now() + hb.unstable_after;
        let mut idle_deadline = tokio::time::Instant::now() + hb.offline_after;
        loop {
            let frame = tokio::select! {
                biased;
                _ = &mut writer_task => break,
                changed = close_rx.changed() => {
                    if changed.is_err() || *close_rx.borrow() {
                        break;
                    }
                    continue;
                }
                _ = outbox_notify.notified() => {
                    if self.drain_outbox_to_peer(&peer, &device_id, &mut sent_outbox_seq, ack_tracker.peer_ack).await.is_err() {
                        break;
                    }
                    continue;
                }
                _ = outbox_fallback_tick.tick() => {
                    if crate::agents::inventory::retry_cancellations(
                        &self.stores.main, &device_id, conn_gen, &mut deferred_cancels,
                    ).await.is_err() { break; }
                    if self.drain_outbox_to_peer(&peer, &device_id, &mut sent_outbox_seq, ack_tracker.peer_ack).await.is_err() {
                        break;
                    }
                    continue;
                }
                _ = lease_ticker.tick(), if probe_v1 => {
                    if self.stores.metrics.is_some()
                        && self.probe_runtime.get(&device_id).is_some_and(|rt| rt.conn_gen == conn_gen && (rt.enabled || !rt.acknowledged))
                    {
                        self.push_probe_config(&device_id).await;
                    }
                    continue;
                }
                _ = tokio::time::sleep_until(unstable_deadline), if !marked_unstable => {
                    marked_unstable = true;
                    let _ = self.mark_conn_state(&device_id, conn_gen, "unstable").await;
                    self.events.device_changed(device_id.clone());
                    continue;
                }
                next = tokio::time::timeout_at(idle_deadline, ws_rx.next()) => {
                    match next {
                        Ok(Some(item)) => item,
                        Ok(None) => break,
                        Err(_) => {
                            tracing::warn!(device_id, conn_gen, "agent heartbeat timeout; closing stale session");
                            break;
                        }
                    }
                }
            };

            if marked_unstable {
                marked_unstable = false;
                let _ = self.mark_conn_state(&device_id, conn_gen, "online").await;
                self.events.device_changed(device_id.clone());
            }
            unstable_deadline = tokio::time::Instant::now() + hb.unstable_after;
            idle_deadline = tokio::time::Instant::now() + hb.offline_after;
            if !self
                .get_peer(&device_id)
                .is_some_and(|p| p.conn_gen == conn_gen)
            {
                break;
            }
            let text = match frame {
                Ok(Message::Text(t)) => t,
                Ok(Message::Ping(_)) | Ok(Message::Pong(_)) => {
                    let _ = self.touch_last_seen(&device_id, conn_gen).await;
                    continue;
                }
                _ => break,
            };
            let env: Envelope = match serde_json::from_str(&text) {
                Ok(e) => e,
                Err(_) => continue,
            };
            if env.validate().is_err() || env.seq > i64::MAX as u64 {
                continue;
            }
            if env.ack > sent_outbox_seq {
                tracing::warn!(
                    device_id,
                    ack = env.ack,
                    sent = sent_outbox_seq,
                    "closing session due to out-of-range controller ack"
                );
                break;
            }
            if env.seq > 0 {
                match ack_tracker.evaluate_inbound(env.seq) {
                    SeqDecision::AcceptedNext(_) => {}
                    SeqDecision::DuplicateIgnored => {
                        // 重复帧不再重复执行业务，仅刷新对端确认进度（A3 修复）。
                        if env.ack > 0 {
                            let _ = self
                                .commit_controller_ack(&device_id, conn_gen, env.ack)
                                .await;
                        }
                        continue;
                    }
                    SeqDecision::OutOfOrderGap { expected, got } => {
                        tracing::warn!(
                            device_id,
                            expected,
                            got,
                            "reliable frame gap, closing for replay"
                        );
                        break;
                    }
                    SeqDecision::ZeroSeqAllowed => {}
                }
            }
            if env.seq > 0 || env.msg_type == MessageType::TaskHeartbeat {
                if !env.msg_type.allows_positive_seq_from_agent() {
                    break;
                }
                let mcp_res = if env.msg_type == MessageType::McpToolResult {
                    env.parse_payload::<gh_protocol::MCPResult>().ok()
                } else {
                    None
                };
                let task_result = if env.msg_type == MessageType::TaskResult {
                    env.parse_payload::<gh_protocol::TaskResultPayload>().ok()
                } else {
                    None
                };
                let silent = env.msg_type == MessageType::TaskHeartbeat
                    && env
                        .parse_payload::<gh_protocol::TaskStatus>()
                        .is_ok_and(|s| s.heartbeat_only && s.call_id.is_empty());
                match self
                    .commit_report(&device_id, conn_gen, &core_sha256, env)
                    .await
                {
                    Ok((wake, caps_at)) => {
                        if let Some(at) = caps_at {
                            peer.mcp_updated_at
                                .store(at, std::sync::atomic::Ordering::Release);
                        }
                        if let Some(res) = mcp_res {
                            let _ = peer.complete_mcp_pending(conn_gen, res).await;
                        } else if let Some(result) = task_result {
                            peer.fail_native_task(conn_gen, result);
                        }
                        if wake {
                            peer.wake_outbox()
                        }
                        if !silent {
                            self.events.device_changed(device_id.clone());
                        }
                    }
                    Err(()) => break,
                }
                continue;
            }
            if env.ack > 0 {
                let _ = self
                    .commit_controller_ack(&device_id, conn_gen, env.ack)
                    .await;
            }
            if matches!(env.msg_type, MessageType::Ping | MessageType::StateUpdate | MessageType::StateSleeping) {
                if let Some(requested) = env.parse_payload::<DeviceState>().ok()
                    .filter(is_valid_device_state).and_then(|state| state.heartbeat_sec) {
                    let next = negotiate_heartbeat(&hello.platform, Some(requested), self.behind_cloudflare);
                    if next.heartbeat_sec != hb.heartbeat_sec {
                        hb = next;
                        let now = tokio::time::Instant::now();
                        unstable_deadline = now + hb.unstable_after;
                        idle_deadline = now + hb.offline_after;
                        let renewal = Duration::from_secs(hb.heartbeat_sec.max(30) as u64);
                        lease_ticker = tokio::time::interval_at(now + renewal, renewal);
                        lease_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                        {
                            let mut peers = self.peers.write().expect("hub peers lock");
                            let Some(current) = peers.get_mut(&device_id).filter(|p| p.conn_gen == conn_gen) else { break };
                            current.heartbeat_sec = hb.heartbeat_sec;
                        }
                        if probe_v1 { self.push_probe_config(&device_id).await; }
                    }
                }
            }
            match env.msg_type {
                MessageType::Ping => {
                    if let Ok(st) = env.parse_payload::<DeviceState>() {
                        if is_valid_device_state(&st) && (st.battery_pct != last_power.0 || st.charging != last_power.1)
                            && (st.battery_pct.is_some() || st.charging.is_some()) {
                            let power = DeviceState { helper_state: String::new(), desktop_state: String::new(),
                                battery_pct: st.battery_pct, charging: st.charging, heartbeat_sec: None };
                            if self.update_device_state(&device_id, conn_gen, "online", &power).await.is_ok() {
                                last_power = (st.battery_pct, st.charging);
                                self.events.device_changed(device_id.clone());
                            }
                        } else {
                            let _ = self.touch_last_seen(&device_id, conn_gen).await;
                        }
                    }
                    if let Ok(mut pong) = Envelope::new(
                        MessageType::Pong,
                        &serde_json::json!({ "ts": now_unix_ms() }),
                    ) {
                        pong.ack = ack_tracker.peer_ack;
                        let _ = peer.send_envelope(&pong).await;
                    }
                }
                MessageType::StateUpdate | MessageType::StateSleeping => {
                    if let Ok(st) = env.parse_payload::<DeviceState>() {
                        if !is_valid_device_state(&st) {
                            continue;
                        }

                        last_power = (st.battery_pct, st.charging);
                        let conn_state = if env.msg_type == MessageType::StateSleeping {
                            "sleeping"
                        } else {
                            "online"
                        };
                        let _ = self
                            .update_device_state(&device_id, conn_gen, conn_state, &st)
                            .await;
                        self.events.device_changed(device_id.clone());
                    }
                }
                MessageType::SshState if env.seq == 0 => {
                    if let Ok(st) = env.parse_payload::<gh_protocol::SshStatePayload>() {
                        let target = st.ssh_device_id.clone();
                        if !self.ssh_sessions.get(&target).is_some_and(|r| r.generation == st.generation
                            && matches!(r.mode, crate::fleet::SshTransportMode::HostAgent { host_agent_id, host_conn_gen, .. }
                                if host_agent_id == device_id && host_conn_gen == conn_gen)) { continue; }
                        let _operation = self.ssh_sessions.lock_device(&target).await;
                        let generation = st.generation;
                        let host = device_id.clone();
                        let sessions = Arc::clone(&self.ssh_sessions);
                        let applied = self.stores.main.exec_maintenance(move |conn| {
                            sessions.persist_agent_state(conn, &host, conn_gen, &st)
                        }).await;
                        match applied {
                            Ok(true) => {
                                if !self.ssh_sessions.get(&target).is_some_and(|r|
                                    r.generation == generation && r.phase == gh_protocol::SshSessionPhase::Ready)
                                {
                                    peer.retire_ssh_routes(&target, generation);
                                }
                                self.stores.main.notify_changed();
                                self.events.device_changed(target);
                            }
                            Ok(false) => continue,
                            Err(error) => {
                                // A lost disconnect report could leave the old session usable.
                                // Retire this host connection through normal disconnect cleanup.
                                tracing::warn!(device_id, %error, "could not persist SSH state");
                                break;
                            }
                        }
                    }
                }
                MessageType::FileResult if peer.file_operations && env.seq == 0 => {
                    if let Ok(reply) = env.parse_payload::<gh_protocol::SshMcpResultPayload>() {
                        peer.complete_scoped_pending(conn_gen, gh_protocol::MCPResult {
                            call_id: reply.call_id,
                            task_id: String::new(),
                            data: reply.data,
                            attachment_id: String::new(),
                            error: reply.error,
                        }, ReplySource::Files { target: reply.target_device_id, generation: reply.generation });
                    }
                }
                MessageType::SmsResult if peer.sms_operations && env.seq == 0 => {
                    if let Ok(reply) = env.parse_payload::<gh_protocol::SmsResultPayload>() {
                        peer.complete_scoped_pending(
                            conn_gen,
                            gh_protocol::MCPResult {
                                call_id: reply.call_id,
                                task_id: String::new(),
                                data: reply.data,
                                attachment_id: String::new(),
                                error: reply.error,
                            },
                            ReplySource::Sms,
                        );
                    }
                }
                MessageType::SshMcpResult if env.seq == 0 => {
                    if let Ok(res) = env.parse_payload::<gh_protocol::SshMcpResultPayload>() {
                        if !self.ssh_sessions.get(&res.target_device_id).is_some_and(|rec| {
                            rec.phase == gh_protocol::SshSessionPhase::Ready &&
                            rec.generation == res.generation &&
                            matches!(rec.mode, crate::fleet::SshTransportMode::HostAgent { host_agent_id, host_conn_gen, .. }
                                if host_agent_id == device_id && host_conn_gen == conn_gen)
                        }) { continue; }
                        let mcp_res = gh_protocol::MCPResult {
                            call_id: res.call_id,
                            task_id: res.task_id,
                            data: res.data,
                            attachment_id: String::new(),
                            error: res.error,
                        };
                        peer.complete_scoped_pending(conn_gen, mcp_res, ReplySource::Ssh {
                            target: res.target_device_id, generation: res.generation,
                        });
                    }
                }
                MessageType::RdpResult if env.seq == 0 => {
                    if let Ok(result) = env.parse_payload::<gh_protocol::DesktopResult>() {
                        if matches!(result.kind,MessageType::RdpPreflight|MessageType::RdpUnlock|MessageType::RdpLock) {
                            peer.desktop_queries.complete(conn_gen,result);
                        }
                    }
                }
                MessageType::BrowserExtStatusResult if peer.browser_supported && env.seq == 0 => {
                    if let Ok(result) = env.parse_payload::<gh_protocol::DesktopResult>() {
                        if result.kind == MessageType::BrowserExtStatus && result.stage.is_empty() {
                            peer.desktop_queries.complete(conn_gen,result);
                        }
                    }
                }
                MessageType::MusicSourceVerifyResult if peer.verify_max > 0 && env.seq == 0 => {
                    if let Ok(reply) = env.parse_payload::<gh_protocol::MusicSourceVerifyReply>() {
                        if let Some(tx) = peer.verify_pending.lock().expect("pending verifications").remove(&reply.id) {
                            let _ = tx.send(reply);
                        }
                    }
                }
                MessageType::MusicSourceSyncResult if peer.music_engine_ready => {
                    if let Ok(res) = env.parse_payload::<MusicSourceSyncResultPayload>() {
                        if let Ok(true) = self
                            .apply_music_sync_result(&device_id, conn_gen, &res)
                            .await
                        {
                            self.events
                                .emit(crate::http::sse::CoreSseEvent::MusicDeviceSync {
                                    device_id: device_id.clone(),
                                });
                            self.events.device_changed(device_id.clone());
                        }
                    }
                }
                MessageType::TtsConfigSyncResult if peer.tts_ready => {
                    if let Ok(res) = env.parse_payload::<TtsSyncResult>() {
                        if let Ok(true) =
                            self.apply_tts_sync_result(&device_id, conn_gen, &res).await
                        {
                            self.events
                                .emit(crate::http::sse::CoreSseEvent::TtsDeviceSync {
                                    device_id: device_id.clone(),
                                });
                            self.events.device_changed(device_id.clone());
                        }
                    }
                }
                MessageType::TerminalOutput => {
                    if let Ok(tf) = env.parse_payload::<TerminalFrame>() {
                        peer.deliver_terminal_event(
                            &tf.session_id, &tf.target_device_id, tf.generation,
                            TerminalWsEvent {
                                kind: "output".into(),
                                data: tf.data,
                                exit_code: None,
                                error: String::new(),
                            },
                        ).await;
                    }
                }
                MessageType::TerminalExit => {
                    if let Ok(tf) = env.parse_payload::<TerminalFrame>() {
                        peer.deliver_terminal_event(
                            &tf.session_id, &tf.target_device_id, tf.generation,
                            TerminalWsEvent {
                                kind: "exit".into(),
                                data: String::new(),
                                exit_code: tf.exit_code,
                                error: tf.error,
                            },
                        ).await;
                    }
                }
                MessageType::ProbeApplied if probe_v1 => {
                    if let Ok(ack) = env.parse_payload::<ProbeAppliedPayload>() {
                        if let Some(should_persist) =
                            self.probe_runtime.apply_ack(&device_id, conn_gen, &ack)
                        {
                            if should_persist {
                                let _ = record_probe_applied_revision(
                                    &self.stores.main,
                                    &device_id,
                                    ack.revision,
                                    conn_gen,
                                )
                                .await;
                            }
                            self.events.device_changed(device_id.clone());
                        }
                    }
                }
                MessageType::ProbeFacts if host_v1 => {
                    if let Ok(facts) = env.parse_payload::<ProbeFactsPayload>() {
                        if self.probe_runtime.get(&device_id).is_some_and(|rt| {
                            rt.conn_gen == conn_gen
                                && rt.enabled
                                && rt.host_enabled
                                && rt.revision == facts.revision
                                && now_unix_ms() <= rt.lease_expires_at
                        }) {
                            tracing::debug!(
                                device_id,
                                revision = facts.revision,
                                epoch = %facts.counter_epoch,
                                "received probe.facts from negotiated peer"
                            );
                        }
                    }
                }
                MessageType::ProbeTcpResult if probe_v1 => {
                    if let Ok(res) = env.parse_payload::<ProbeTcpResultPayload>() {
                        if let Some(metrics) = &self.stores.metrics {
                            if let Ok(Some(sample)) = ingest_tcp_result(
                                metrics,
                                &self.probe_runtime,
                                &self.probe_windows,
                                &device_id,
                                conn_gen,
                                &res,
                            )
                            .await
                            {
                                let summary =
                                    match check_probe_access(&self.stores.main, &device_id, false)
                                        .await
                                    {
                                        Ok(auth_dev) => build_device_probe_detail(
                                            &self.stores.main,
                                            &self.probe_runtime,
                                            &self.probe_windows,
                                            &auth_dev,
                                            self.probe_host_cache.latest_snapshot(&device_id),
                                        )
                                        .await
                                        .ok()
                                        .map(|d| summarize_probe_detail(&d)),
                                        Err(_) => None,
                                    };
                                self.probe_live.publish_tcp_delta(ProbeTcpDeltaDto {
                                    device_id: sample.device_id,
                                    target_id: sample.target_id,
                                    conn_gen: sample.conn_gen,
                                    revision: sample.revision,
                                    sample_no: sample.sample_no,
                                    sampled_at: sample.sampled_at,
                                    received_at: sample.received_at,
                                    outcome: sample.outcome,
                                    latency_us: sample.latency_us,
                                    dns_us: sample.dns_us,
                                    family: sample.family,
                                    effective_interval_ms: sample.effective_interval_ms,
                                    summary,
                                });
                            }
                        }
                    }
                }
                MessageType::ProbeSample if host_v1 => {
                    if let Ok(sample) = env.parse_payload::<ProbeHostSamplePayload>() {
                        // 主机样本与 TCP 样本共用连接代、精确 revision、host_enabled 与租约校验（T3 修复）。
                        let host_active = self.probe_runtime.get(&device_id).is_some_and(|rt| {
                            rt.conn_gen == conn_gen
                                && rt.enabled
                                && rt.host_enabled
                                && rt.revision == sample.revision
                                && now_unix_ms() <= rt.lease_expires_at
                        });
                        if host_active {
                            if let Some(metrics) = &self.stores.metrics {
                                if let Ok(Some(dto)) = ingest_host_sample(
                                    metrics,
                                    &self.probe_host_cache,
                                    &device_id,
                                    conn_gen,
                                    &sample,
                                )
                                .await
                                {
                                    if !self.probe_runtime.get(&device_id).is_some_and(|rt| {
                                        rt.conn_gen == conn_gen && rt.enabled && rt.host_enabled
                                            && rt.revision == dto.revision && now_unix_ms() <= rt.lease_expires_at
                                    }) { continue; }
                                    self.probe_live.publish_host_delta(ProbeHostDeltaDto {
                                        device_id: device_id.clone(),
                                        conn_gen,
                                        sample: dto,
                                    });
                                }
                            }
                        }
                    }
                }
                MessageType::MusicAccepted
                | MessageType::MusicProgress
                | MessageType::MusicResult
                    if music_jobs_v1 && env.seq == 0 =>
                {
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(env.payload.get()) {
                        if let Some(id) = val["request_id"].as_str()
                            .filter(|s| s.starts_with("tts_") || s.starts_with("mreq_live_")) {
                            let speech=id.starts_with("tts_");
                            let supported=if speech {peer.tts_ready} else {peer.music_engine_ready};
                            if supported && env.msg_type == MessageType::MusicResult && id.len() <= 80 {
                                let ok = val["ok"] == true && val["result"].is_object();
                                let code = val["error_code"].as_str().filter(|s| s.starts_with("E_")
                                    && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'));
                                let result = gh_protocol::MCPResult {
                                    task_id: id.to_owned(),
                                    call_id: id.to_owned(),
                                    data: if ok { serde_json::value::to_raw_value(&val["result"]).ok() } else { None },
                                    attachment_id: String::new(),
                                    error: if ok { String::new() } else { code.unwrap_or(if speech {"E_TTS_SYNTH_FAILED"} else {"E_PLAYER_UNAVAILABLE"}).to_owned() },
                                };
                                peer.complete_scoped_pending(conn_gen, result,
                                    if speech {ReplySource::Speech} else {ReplySource::PlaybackStatus});
                            }
                            continue;
                        }
                        let _ = self
                            .music_requests
                            .handle_agent_event(&device_id, conn_gen, &env.msg_type, &val)
                            .await;
                    }
                }
                _ => {}
            }
        }

        // 8. Cleanup on disconnect (only if this conn_gen is still the active peer).
        peer.force_close();
        self.ssh_sessions.retire_host(&device_id, conn_gen);
        peer.desktop_queries.clear();
        peer.clear_mcp_pending().await;
        peer.detach_all_terminals();
        writer_task.abort();
        let removed = {
            let mut map = self.peers.write().expect("hub peers lock");
            if map.get(&device_id).map(|p| p.conn_gen) == Some(conn_gen) {
                map.remove(&device_id);
                self.probe_runtime.invalidate(&device_id);
                self.probe_host_cache.clear_device(&device_id);
                self.probe_live.publish_reset(&device_id);
                true
            } else {
                false
            }
        };
        if removed {
            let _ = self.mark_disconnected(&device_id, conn_gen).await;
            self.events.device_changed(device_id);
        }
    }

    /// 排空当前设备在 `outbox` 中未发送的有序可靠帧，并附带最新 `agent_ack` 推送给在线节点。
    async fn drain_outbox_to_peer(
        &self,
        peer: &ConnectedPeer,
        device_id: &str,
        sent_seq: &mut u64,
        agent_ack: u64,
    ) -> Result<(), ()> {
        let Ok(batch) = load_outbox_batch(&self.stores.main, device_id, *sent_seq).await else {
            tracing::warn!(device_id, sent = *sent_seq, "outbox read or sequence validation failed");
            return Err(());
        };
        for (seq, mut frame) in batch {
            frame.ack = agent_ack;
            peer.send_envelope(&frame).await.map_err(|_| ())?;
            *sent_seq = seq;
        }
        Ok(())
    }

    /// 持久化节点上报的能力清单与 MCP 工具/资源定义（对齐 Go `hub.go#CapsReport`）。
    fn apply_caps_report(
        tx: &rusqlite::Transaction<'_>,
        device_id: &str,
        conn_gen: u64,
        report: &CapabilitiesReport,
    ) -> rusqlite::Result<bool> {
        if report.hash.len() > 128 {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let dev = device_id.to_owned();
        let (version, hash, platform, helper, mut protocol): (String, String, String, String, i64) =
            tx.query_row(
                "SELECT agent_ver, COALESCE(caps_hash,''), platform, helper_state, task_protocol
                 FROM devices WHERE id=?1 AND conn_gen=?2",
                params![dev, conn_gen],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )?;
        if uses_legacy_snapshot(&version, &hash) {
            // Only recover task support. A digest never grants update/uninstall or
            // authorizes any tool absent from the current per-device report.
            protocol = if (protocol == 2 || report.hash == hash)
                && legacy_snapshot_supports_brain(&platform, &helper, report)
            {
                2
            } else {
                0
            };
        } else if report.hash != hash {
            // A replayed report cannot change the protocol negotiated in hello.
            return Ok(false);
        }
        let caps =
            serde_json::to_string(&report.report.capabilities).unwrap_or_else(|_| "[]".into());
        let tools = serde_json::to_string(&report.report.tools).unwrap_or_else(|_| "[]".into());
        let resources =
            serde_json::to_string(&report.report.resources).unwrap_or_else(|_| "[]".into());

        tx.execute(
            "UPDATE devices
                     SET task_protocol = ?1, caps_json = ?2, mcp_tools = ?3, mcp_resources = ?4
                     WHERE id = ?5 AND conn_gen=?6",
            params![protocol, caps, tools, resources, dev, conn_gen],
        )?;
        Ok(true)
    }

    /// 持久化运维或热更新操作回执（严格校验 `core-binary` 的实际运行 SHA-256，对齐 Go `hub.go#L647-L663`）。
    fn apply_operation_outcome(
        tx: &rusqlite::Transaction<'_>,
        device_id: &str,
        core_sha256: &str,
        reply_kind: &MessageType,
        outcome: &OperationOutcome,
    ) -> rusqlite::Result<()> {
        if outcome.id.len() != 26 || outcome.detail.len() > 4096 {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let row: Option<(String, String, String)> = tx.query_row(
            "SELECT kind,state,detail FROM device_operations WHERE id=?1 AND device_id=?2",
            params![outcome.id, device_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))
        ).optional()?;
        let Some((kind, previous, prior_detail)) = row else { return Ok(()); };
        let update = matches!(kind.as_str(), "agent.update" | "agent.rollback");
        let accepted = match reply_kind {
            MessageType::AgentUpdateResult => update || kind == "android.apk_update",
            MessageType::LogReady => kind == "log.collect",
            MessageType::OperationResult => !matches!(kind.as_str(), "agent.update" | "log.collect"),
            _ => false,
        };
        if !accepted { return Ok(()); }

        // Staging is reversible. Only the next process can report a confirmed
        // image, or the fallback process a failed trial. A late outcome may
        // resolve a lost connection, never overwrite a final result.
        let staged = outcome.success && match kind.as_str() {
            "agent.update" => outcome.detail.starts_with("stage=staged:"),
            "agent.rollback" => outcome.detail.starts_with("stage=rollback_requested:"),
            _ => false,
        };
        let confirmed = outcome.success && outcome.detail.starts_with("stage=confirmed:");
        let rolled_back = !outcome.success && outcome.detail.starts_with("stage=rolled_back:");
        let late = previous == "unknown" && update && (confirmed || rolled_back)
            && matches!(prior_detail.as_str(), LOST_OPERATION | TRIAL_TIMEOUT);
        let uninstall_failure = kind == "agent.uninstall" && previous == "succeeded" && !outcome.success;
        if previous != "queued" && !late && !uninstall_failure { return Ok(()); }
        if staged && !prior_detail.is_empty() { return Ok(()); }
        if update && outcome.success && !staged && prior_detail.starts_with("stage=") && !confirmed {
            return Ok(());
        }
        let status = if staged { "queued" } else if outcome.success { "succeeded" } else { "failed" };
        let now = now_unix_ms();
        let changed = tx.execute(
            "UPDATE device_operations
             SET state=?1, detail=?2, finished_at=CASE WHEN ?1='queued' THEN NULL ELSE ?3 END,
                 ticket_hash=NULL,ticket_expiry=NULL
             WHERE id=?4 AND device_id=?5 AND state=?6
               AND (kind<>'log.collect' OR NOT ?7 OR uploaded_at IS NOT NULL)
               AND (kind<>'agent.update' OR NOT ?7 OR ?8 OR EXISTS (
                   SELECT 1 FROM agent_releases r
                   WHERE r.id=device_operations.release_id AND r.component=?9 AND length(?10)=64
                   AND r.sha256=?10))",
            params![status,outcome.detail,now,outcome.id,device_id,previous,outcome.success,
                staged,CORE_UPDATE_COMPONENT,core_sha256],
        )?;
        if changed != 0 && (update || kind == "android.apk_update") {
            tx.execute(
                "INSERT INTO audit_logs(device_id,action,detail_json,created_at)
                 VALUES(?1,'device.update.result',json_object('operation_id',?2,'kind',?3,
                        'state',?4,'stage',?5,'late',?6),?7)",
                params![device_id,outcome.id,kind,status,
                    if staged {"accepted"} else if confirmed {"confirmed"} else if rolled_back {"rolled_back"} else {status},
                    late,now],
            )?;
        }
        Ok(())
    }

    /// 持久化节点音源同步回执（`music.source_sync_result`）。
    async fn apply_music_sync_result(
        &self,
        device_id: &str,
        conn_gen: u64,
        result: &MusicSourceSyncResultPayload,
    ) -> Result<bool, ()> {
        use crate::music::sync::{bounded_detail,eligible};
        if !matches!(result.state.as_str(), "synced" | "partial" | "failed")
            || result.operation_id.is_empty() || result.operation_id.len()>128
            || result.loaded_sources.len()>gh_protocol::MAX_MUSIC_SOURCES
            || (!result.applied_bundle_hash.is_empty() && (result.applied_bundle_hash.len()!=64
                || !result.applied_bundle_hash.bytes().all(|c|c.is_ascii_hexdigit())))
        {return Ok(false);}
        let mut ids=std::collections::HashSet::new();
        if result.loaded_sources.iter().any(|r|!ids.insert(&r.id)
            || !matches!(r.state.as_str(),"loaded"|"failed"|"deprecated")
            || r.init_ms<0 || r.id.is_empty() || r.id.len()>128) {
            return Ok(false);
        }
        let Ok(raw) = serde_json::to_string(&result.loaded_sources) else {return Ok(false);};
        if raw.len()>gh_protocol::MAX_MUSIC_VERIFY_REPORT {return Ok(false);}
        let dev = device_id.to_owned();
        let reply=result.clone();
        let detail=bounded_detail(&reply.detail);
        self.stores.main.write(move |tx| {
            if !eligible(tx,&dev,Some(conn_gen))? { return Ok(false); }
            let current:Option<(String,String)> = tx.query_row(
                "SELECT desired_bundle_hash,applied_bundle_hash FROM device_music_sync_state
                 WHERE device_id=?1 AND last_operation_id=?2 AND sync_state='pushing'",
                params![dev,reply.operation_id],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
            let Some((desired,previous))=current else {return Ok(false);};
            let failed=reply.state=="failed";
            if !failed {
                let (_,mut items)=crate::music::sources::desired_bundle(tx,&dev)?;
                if reply.loaded_sources.len()!=items.len() || reply.loaded_sources.iter().any(|r|
                    !items.iter().any(|src|src.id==r.id && src.sha256==r.sha256)) {return Ok(false);}
                let total=items.len();
                items.retain(|src| reply.loaded_sources.iter().any(|r|r.id==src.id && r.state=="loaded"));
                if reply.state=="synced" {
                    if items.len()!=total || reply.applied_bundle_hash!=desired {return Ok(false);}
                } else if items.is_empty() || items.len()==total ||
                    (reply.applied_bundle_hash!=desired && reply.applied_bundle_hash!=gh_protocol::music_bundle_hash(&items)) {
                    // Early 2.0 agents identified a partial load by its successful subset.
                    return Ok(false);
                }
            }
            // A failure may carry the previous bundle's statuses. Do not record
            // those as a new deployment, or accept an uncorrelated source list.
            let keep = failed && previous==reply.applied_bundle_hash;
            let now=now_unix_ms();
            let applied_at=if failed {None} else if reply.applied_at>0 {Some(reply.applied_at)} else {Some(now)};
            let loaded=if failed {"[]"} else {raw.as_str()};
            let n=tx.execute("UPDATE device_music_sync_state SET applied_bundle_hash=?2,sync_state=?3,
                last_sync_detail=?4,loaded_sources_json=CASE WHEN ?8 THEN loaded_sources_json ELSE ?5 END,
                applied_at=CASE WHEN ?8 THEN applied_at ELSE ?6 END,updated_at=?7
                WHERE device_id=?1 AND last_operation_id=?9 AND sync_state='pushing'",
                params![dev,reply.applied_bundle_hash,reply.state,detail,loaded,applied_at,now,keep,reply.operation_id])?;
            Ok(n>0)
        }).await.map_err(|_|())
    }

    /// 持久化节点 TTS 配置同步回执（`tts.config_sync_result`）。
    async fn apply_tts_sync_result(
        &self,
        device_id: &str,
        conn_gen: u64,
        result: &TtsSyncResult,
    ) -> Result<bool, ()> {
        let dev = device_id.to_owned();
        let sha = result.config_sha256.clone();
        let err_msg = crate::music::sync::bounded_detail(&result.error);
        let now = now_unix_ms();
        self.stores
            .main
            .write(move |tx| {
                let current = crate::music::tts::effective_in_db(tx, &dev)?;
                if current.config_sha256 != sha {
                    return Ok(false);
                }
                let n = tx.execute(
                    "INSERT INTO device_tts_sync_state(device_id, config_sha256, error, synced_at)
                     SELECT ?1, ?2, ?3, ?4 FROM devices d WHERE d.id=?1 AND d.conn_gen=?5
                     AND d.conn_state<>'offline' AND d.is_demo=0 AND d.platform IN ('windows','android')
                     AND EXISTS(SELECT 1 FROM device_credentials WHERE device_id=d.id AND revoked_at IS NULL)
                     AND NOT EXISTS(SELECT 1 FROM device_ssh_credentials WHERE device_id=d.id)
                     ON CONFLICT(device_id) DO UPDATE SET
                        config_sha256 = excluded.config_sha256,
                        error = excluded.error,
                        synced_at = excluded.synced_at",
                    params![dev, sha, err_msg, now, conn_gen],
                )?;
                Ok(n > 0)
            })
            .await
            .map_err(|_| ())
    }

    async fn authenticate_and_open_session(
        &self,
        hello: &HelloPayload,
        token_digest: &str,
        remote_ip: &str,
    ) -> Result<OpenedSession, ()> {
        let dev = hello.device_id.clone();
        let digest = token_digest.to_owned();
        let agent_ver = hello.agent_version.clone();
        let caps_hash = hello.caps_hash.clone();
        let core_sha256 = hello.core_sha256.clone();
        let fresh = hello.fresh;
        let hello_last_ack = hello.last_ack;
        let inventory = hello.clone();
        let music_engine_ready = hello.music_engine_ready;
        let hello_platform = hello.platform.clone();
        let keys = Arc::clone(&self.agent_keys);
        let helper_state = if hello.state.helper_state.is_empty() {
            "none".to_owned()
        } else {
            hello.state.helper_state.clone()
        };
        let desktop_state = if hello.state.desktop_state.is_empty() {
            "headless".to_owned()
        } else {
            hello.state.desktop_state.clone()
        };
        let battery_pct = hello.state.battery_pct;
        let charging = hello.state.charging.map(|b| b as i64);
        let ip = remote_ip.to_owned();
        let now = now_unix_ms();

        let res = self
            .stores
            .main
            .write_result(
                move |tx| -> Result<OpenedSession, ()> {
                    let cred: Option<(String, Option<String>, i64, Option<i64>)> = tx
                        .query_row(
                            "SELECT token_hash, pending_hash, COALESCE(rotated_at, 0), revoked_at
                             FROM device_credentials WHERE device_id = ?1",
                            params![dev],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                        )
                        .optional()
                        .map_err(|_| ())?;
                    let Some((cur_hash, prev_hash, rotated_at, revoked_at)) = cred else {
                        return Err(());
                    };
                    if revoked_at.is_some() {
                        return Err(());
                    }
                    let cur_matched = cur_hash.len() == digest.len()
                        && bool::from(cur_hash.as_bytes().ct_eq(digest.as_bytes()));
                    let pending_matched = prev_hash.as_deref().is_some_and(|p| {
                        p.len() == digest.len() && bool::from(p.as_bytes().ct_eq(digest.as_bytes()))
                    });
                    if !cur_matched && !pending_matched {
                        return Err(());
                    }

                    // 30 天设备令牌自动轮换状态机（对齐 Go `agents/service.go::rotate`）。
                    const ROTATION_INTERVAL_MS: i64 = 30 * 24 * 60 * 60 * 1000;
                    let token_rotate = if pending_matched {
                        tx.execute(
                            "UPDATE device_credentials
                             SET token_hash = pending_hash, pending_hash = NULL, rotated_at = ?1
                             WHERE device_id = ?2",
                            params![now, dev],
                        )
                        .map_err(|_| ())?;
                        String::new()
                    } else if prev_hash.is_some()
                        || now.saturating_sub(rotated_at) >= ROTATION_INTERVAL_MS
                    {
                        let next_token = keys.derive_rotation_token(&dev, &cur_hash, rotated_at);
                        let next_hash = token_hash(&next_token).map_err(|_| ())?;
                        tx.execute(
                            "UPDATE device_credentials SET pending_hash = ?1 WHERE device_id = ?2",
                            params![next_hash, dev],
                        )
                        .map_err(|_| ())?;
                        next_token
                    } else {
                        String::new()
                    };

                    let is_ssh: bool = tx
                        .query_row(
                            "SELECT EXISTS(SELECT 1 FROM device_ssh_credentials WHERE device_id = ?1)",
                            params![dev],
                            |r| r.get::<_, i64>(0),
                        )
                        .map(|v| v != 0)
                        .map_err(|_| ())?;

                    let (stored_platform, old_caps_hash, cur_gen, mut agent_ack, server_seq, server_ack): (
                        String,
                        String,
                        i64,
                        i64,
                        i64,
                        i64,
                    ) = tx
                        .query_row(
                            "SELECT platform, COALESCE(caps_hash, ''), COALESCE(conn_gen, 0),
                                    COALESCE(agent_ack, 0), COALESCE(controller_seq, 0),
                                    COALESCE(controller_ack, 0)
                             FROM devices WHERE id = ?1",
                            params![dev],
                            |r| {
                                Ok((
                                    r.get(0)?,
                                    r.get(1)?,
                                    r.get(2)?,
                                    r.get(3)?,
                                    r.get(4)?,
                                    r.get(5)?,
                                ))
                            },
                        )
                        .map_err(|_| ())?;
                    if is_ssh || stored_platform != hello_platform.as_str() {
                        return Err(());
                    }

                    let desktop_policy: Option<DesktopPolicy> = tx
                        .query_row(
                            "SELECT COALESCE(keep_system_awake, 0) FROM device_rdp_credentials WHERE device_id = ?1",
                            params![dev],
                            |r| Ok(r.get::<_, i64>(0)? != 0),
                        )
                        .optional()
                        .map_err(|_| ())?
                        .map(|keep_system_awake| DesktopPolicy { keep_system_awake });

                // 核对是否存在与当前启动 Core 摘要一致的排队热更新操作（对齐 Go `matchingCoreUpdate`）。
                // Match an already issued operation by the running image. The
                // new Core can advertise a different capability hash.
                let core_update_id: String = if core_sha256.len() == 64
                    && core_sha256.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    tx.query_row(
                        "SELECT o.id FROM device_operations o
                         JOIN agent_releases r ON r.id = o.release_id
                         WHERE o.device_id = ?1 AND o.kind = 'agent.update'
                           AND (
                               o.state = 'queued'
                               OR (o.state = 'unknown' AND o.detail IN (?5, ?6))
                           )
                           AND r.sha256 = ?2 AND r.component = ?3 AND r.platform=?4
                         ORDER BY o.created_at DESC LIMIT 1",
                        params![
                            dev,
                            core_sha256,
                            CORE_UPDATE_COMPONENT,
                            hello_platform.as_str(),
                            LOST_OPERATION,
                            TRIAL_TIMEOUT
                        ],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()
                    .map_err(|_| ())?
                    .unwrap_or_default()
                } else {
                    String::new()
                };

                if fresh {
                    tx.execute("DELETE FROM outbox WHERE device_id = ?1", params![dev])
                        .map_err(|_| ())?;
                    tx.execute("DELETE FROM device_inbox WHERE device_id = ?1", params![dev])
                        .map_err(|_| ())?;
                    tx.execute(
                        "UPDATE devices SET controller_seq = 0, controller_ack = 0, agent_ack = 0 WHERE id = ?1",
                        params![dev],
                    )
                    .map_err(|_| ())?;
                    tx.execute(
                        "UPDATE device_operations
                         SET state = 'unknown',
                             detail = ?4,
                             finished_at = ?1, ticket_hash = NULL, ticket_expiry = NULL
                         WHERE device_id = ?2 AND state = 'queued' AND id <> ?3
                           AND NOT (kind='agent.rollback' AND detail LIKE 'stage=rollback_requested:%')",
                        params![now, dev, core_update_id, LOST_OPERATION],
                    )
                    .map_err(|_| ())?;
                    agent_ack = 0;
                } else {
                    if (hello_last_ack as i64) > server_seq || (hello_last_ack as i64) < server_ack {
                        return Err(());
                    }
                    tx.execute(
                        "DELETE FROM outbox WHERE device_id = ?1 AND seq <= ?2",
                        params![dev, hello_last_ack as i64],
                    )
                    .map_err(|_| ())?;
                    tx.execute(
                        "UPDATE devices SET controller_ack = ?1 WHERE id = ?2",
                        params![hello_last_ack as i64, dev],
                    )
                    .map_err(|_| ())?;
                }

                let deferred_cancels = crate::agents::inventory::reconcile_tasks(tx, &dev, &inventory, now)
                    .map_err(|_| ())?;
                let probe = inventory.supports_tcping_v1();
                crate::probe::config::record_capability_in_tx(
                    tx, &dev, u32::from(probe), if probe { &inventory.probe_fields } else { &[] },
                ).map_err(|_| ())?;
                let next_gen = cur_gen.checked_add(1).ok_or(())?;
                tx.execute(
                    "UPDATE device_sessions SET disconnected_at=?1, reason='replaced'
                     WHERE device_id=?2 AND disconnected_at IS NULL", params![now, dev],
                ).map_err(|_| ())?;
                let task_protocol = if supports_brain(&hello_platform, &caps_hash) {
                    2i64
                } else if supports_tasks(&hello_platform, &caps_hash) {
                    1i64
                } else {
                    0i64
                };
                // A previous connection may have closed before sending its
                // requested capability report. A hash alone is not a report.
                let missing_caps:bool=tx.query_row(
                    "SELECT COALESCE(caps_json,'[]')='[]' AND COALESCE(mcp_tools,'[]')='[]'
                     FROM devices WHERE id=?1",[&dev],|r|r.get(0)).map_err(|_|())?;
                let refresh_caps = old_caps_hash != caps_hash || fresh
                    || uses_legacy_snapshot(&agent_ver, &caps_hash);
                // The protocol hash can stay constant while an APK or Helper goes offline.
                let need_caps = refresh_caps || music_engine_ready || missing_caps || task_protocol >= 2;
                if !refresh_caps && task_protocol >= 2 {
                    tx.execute("UPDATE devices SET mcp_tools='[]',mcp_resources='[]' WHERE id=?1",[&dev]).map_err(|_|())?;
                }
                if refresh_caps {
                    tx.execute("UPDATE devices SET caps_json='[]',mcp_tools='[]',mcp_resources='[]' WHERE id=?1",[&dev]).map_err(|_|())?;
                }

                crate::fleet::retire_host_devices(tx, &dev, now).map_err(|_| ())?;
                MusicRequestService::interrupt_in_tx(tx, Some(&dev), now).map_err(|_| ())?;
                tx.execute(
                    "UPDATE devices
                     SET conn_state = 'online', conn_gen = ?1, agent_ver = ?2, caps_hash = ?3,
                         task_protocol = ?4, helper_state = ?5, desktop_state = ?6,
                         battery_pct = ?7, charging = ?8, last_seen_at = ?9
                     WHERE id = ?10",
                    params![
                        next_gen,
                        agent_ver,
                        caps_hash,
                        task_protocol,
                        helper_state,
                        desktop_state,
                        battery_pct,
                        charging,
                        now,
                        dev
                    ],
                )
                .map_err(|_| ())?;

                tx.execute(
                    "INSERT INTO device_sessions(device_id, conn_gen, connected_at, remote_ip, agent_ver)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![dev, next_gen, now, ip, agent_ver],
                )
                .map_err(|_| ())?;

                crate::workbench::events::record_change_in_tx(tx, &dev).map_err(|_| ())?;
                Ok((
                    next_gen as u64,
                    agent_ack.max(0) as u64,
                    is_ssh,
                    need_caps,
                    core_update_id,
                    token_rotate,
                    desktop_policy,
                    deferred_cancels,
                ))
            })
            .await
            .map_err(|_| ())?;

        res
    }

    /// 按当前连接代更新设备在线状态（如 `unstable` / `online`），并写入浏览器事件游标。
    async fn mark_conn_state(
        &self,
        device_id: &str,
        conn_gen: u64,
        conn_state: &str,
    ) -> Result<(), ()> {
        let dev = device_id.to_owned();
        let cs = conn_state.to_owned();
        self.stores
            .main
            .write(move |tx| {
                let changed = tx.execute(
                    "UPDATE devices SET conn_state = ?1 WHERE id = ?2 AND conn_gen = ?3",
                    params![cs, dev, conn_gen as i64],
                )?;
                if changed > 0 {
                    crate::workbench::events::record_change_in_tx(tx, &dev)?;
                }
                Ok(())
            })
            .await
            .map_err(|_| ())
    }

    async fn update_device_state(
        &self,
        device_id: &str,
        conn_gen: u64,
        conn_state: &str,
        st: &DeviceState,
    ) -> Result<(), ()> {
        let dev = device_id.to_owned();
        let cs = conn_state.to_owned();
        let hs = st.helper_state.clone();
        let ds = st.desktop_state.clone();
        let bp = st.battery_pct;
        let ch = st.charging.map(|v| v as i64);
        let now = now_unix_ms();

        self.stores
            .main
            .write(move |tx| {
                tx.execute(
                    "UPDATE devices
                     SET conn_state = ?1,
                         helper_state = CASE WHEN ?2 <> '' THEN ?2 ELSE helper_state END,
                         desktop_state = CASE WHEN ?3 <> '' THEN ?3 ELSE desktop_state END,
                         battery_pct = COALESCE(?4, battery_pct),
                         charging = COALESCE(?5, charging),
                         last_seen_at = ?6
                     WHERE id = ?7 AND conn_gen = ?8",
                    params![cs, hs, ds, bp, ch, now, dev, conn_gen],
                )?;
                crate::workbench::events::record_change_in_tx(tx, &dev)?;
                Ok(())
            })
            .await
            .map_err(|_| ())
    }

    /// 更新在线节点最近活跃时间戳（仅对当前连接代生效，避免旧连接覆盖新会话，D3 修复）。
    async fn touch_last_seen(&self, device_id: &str, conn_gen: u64) -> Result<(), ()> {
        let dev = device_id.to_owned();
        let now = now_unix_ms();
        self.stores
            .main
            .write(move |tx| {
                tx.execute(
                    "UPDATE devices SET last_seen_at = ?1 WHERE id = ?2 AND conn_gen = ?3",
                    params![now, dev, conn_gen as i64],
                )?;
                Ok(())
            })
            .await
            .map_err(|_| ())
    }

    /// 在同一主库事务中推进 `agent_ack` 与 `controller_ack` 并清理已确认 `outbox`（A3 修复）。
    async fn commit_report(
        &self,
        device_id: &str,
        conn_gen: u64,
        sha: &str,
        frame: Envelope,
    ) -> Result<(bool, Option<i64>), ()> {
        let sha = sha.to_owned();
        let agent_seq = frame.seq;
        let controller_ack = frame.ack;
        let dev = device_id.to_owned();
        self.stores
            .main
            .write(move |tx| {
                let now = now_unix_ms();
                let changed = tx.execute(
                    "UPDATE devices
                     SET agent_ack = MAX(agent_ack, ?1),
                         controller_ack = CASE WHEN ?2 > controller_ack THEN ?2 ELSE controller_ack END,
                         last_seen_at = ?3
                     WHERE id = ?4 AND conn_gen = ?5 AND ?2 <= controller_seq AND (?1=0 OR agent_ack=?1-1)",
                    params![agent_seq as i64, controller_ack as i64, now, dev, conn_gen as i64],
                )?;
                if changed == 0 { return Err(rusqlite::Error::QueryReturnedNoRows); }
                if controller_ack > 0 {
                    tx.execute(
                        "DELETE FROM outbox WHERE device_id = ?1 AND seq <= ?2",
                        params![dev, controller_ack as i64],
                    )?;
                }
                // Store the receipt and its effects together so reconnect can replay failed writes.
                match frame.msg_type{
                    MessageType::CapsReport=>{
                        let report=frame.parse_payload().map_err(|_|rusqlite::Error::InvalidQuery)?;
                        let applied=Self::apply_caps_report(tx,&dev,conn_gen,&report)?;
                        return Ok((false,applied.then_some(now)));
                    }
                    MessageType::OperationResult|MessageType::AgentUpdateResult|MessageType::LogReady=>{
                        let outcome=frame.parse_payload().map_err(|_|rusqlite::Error::InvalidQuery)?;
                        Self::apply_operation_outcome(tx,&dev,&sha,&frame.msg_type,&outcome)?;
                    }
                    _=>return apply_agent_task_frame(tx,&dev,&frame,now).map(|wake|(wake,None)),
                }
                Ok((false,None))
            })
            .await
            .map_err(|_| ())
    }

    /// 推进 `controller_ack` 并清理对应 `outbox` 帧（A3 修复）。
    async fn commit_controller_ack(
        &self,
        device_id: &str,
        conn_gen: u64,
        controller_ack: u64,
    ) -> Result<(), ()> {
        let dev = device_id.to_owned();
        self.stores
            .main
            .write(move |tx| {
                let changed = tx.execute(
                    "UPDATE devices SET controller_ack = ?1
                     WHERE id = ?2 AND conn_gen = ?3 AND controller_ack < ?1 AND ?1 <= controller_seq",
                    params![controller_ack as i64, dev, conn_gen as i64],
                )?;
                if changed > 0 {
                    tx.execute(
                        "DELETE FROM outbox WHERE device_id = ?1 AND seq <= ?2",
                        params![dev, controller_ack as i64],
                    )?;
                }
                Ok(())
            })
            .await
            .map_err(|_| ())
    }

    async fn mark_disconnected(&self, device_id: &str, conn_gen: u64) -> Result<(), ()> {
        let dev = device_id.to_owned();
        let now = now_unix_ms();
        self.stores
            .main
            .write(move |tx| {
                let changed = tx.execute(
                    "UPDATE devices SET conn_state = 'offline', last_seen_at = ?1
                     WHERE id = ?2 AND conn_gen = ?3",
                    params![now, dev, conn_gen as i64],
                )?;
                if changed > 0 {
                    crate::fleet::retire_host_devices(tx, &dev, now)?;
                    MusicRequestService::interrupt_in_tx(tx, Some(&dev), now)?;
                    crate::workbench::events::record_change_in_tx(tx, &dev)?;
                }
                tx.execute(
                    "UPDATE device_sessions SET disconnected_at = ?1, reason = 'closed'
                     WHERE device_id = ?2 AND conn_gen = ?3 AND disconnected_at IS NULL",
                    params![now, dev, conn_gen as i64],
                )?;
                Ok(())
            })
            .await
            .map_err(|_| ())
    }
}
