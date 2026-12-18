//! Agent WebSocket Hub (`/api/agent/connect`): authenticates hello/welcome, manages conn_gen,
//! dispatches probe snapshots, ingests TCPing/host frames, and routes music/task/state frames.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use gh_protocol::{
    now_unix_ms, supports_brain, supports_core_update, supports_tasks, token_hash,
    CapabilitiesReport, DeviceState, Envelope, HelloPayload, MessageType,
    MusicSourceSyncResultPayload, OperationOutcome, Platform, ProbeAppliedPayload,
    ProbeFactsPayload, ProbeHostSamplePayload, ProbeTcpResultPayload, TerminalFrame,
    TtsSyncResult, WelcomePayload, PROTOCOL_VERSION,
};
use rusqlite::{params, OptionalExtension};
use tokio::sync::{mpsc, watch, Notify};

use crate::agents::ack::{AckTracker, SeqDecision};
use crate::agents::operations::CORE_UPDATE_COMPONENT;
use crate::agents::outbox::load_outbox_batch;
use crate::agents::peer::ConnectedPeer;
use crate::db::DbStores;
use crate::fleet::terminal_models::TerminalWsEvent;
use crate::http::sse::CoreEventBus;
use crate::music::requests::MusicRequestService;
use crate::probe::{
    build_device_probe_detail, check_probe_access, ingest_host_sample, ingest_tcp_result,
    record_agent_probe_capability, record_probe_applied_revision, summarize_probe_detail,
    HostStateCache, ProbeHostDeltaDto, ProbeLiveHub, ProbeRuntimeRegistry, ProbeTcpDeltaDto,
    TcpWindowCache,
};
use crate::workbench::reports::apply_agent_task_frame;

#[derive(Clone)]
pub struct AgentHub {
    peers: Arc<RwLock<HashMap<String, ConnectedPeer>>>,
    stores: DbStores,
    events: CoreEventBus,
    probe_runtime: Arc<ProbeRuntimeRegistry>,
    probe_windows: Arc<TcpWindowCache>,
    probe_host_cache: Arc<HostStateCache>,
    probe_live: ProbeLiveHub,
    music_requests: Arc<MusicRequestService>,
}

impl AgentHub {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        stores: DbStores,
        events: CoreEventBus,
        probe_runtime: Arc<ProbeRuntimeRegistry>,
        probe_windows: Arc<TcpWindowCache>,
        probe_host_cache: Arc<HostStateCache>,
        probe_live: ProbeLiveHub,
        music_requests: Arc<MusicRequestService>,
    ) -> Self {
        Self {
            peers: Arc::new(RwLock::new(HashMap::new())),
            stores,
            events,
            probe_runtime,
            probe_windows,
            probe_host_cache,
            probe_live,
            music_requests,
        }
    }

    pub fn get_peer(&self, device_id: &str) -> Option<ConnectedPeer> {
        self.peers.read().expect("hub peers lock").get(device_id).cloned()
    }

    /// 唤醒指定在线节点的 `outbox` 可靠下发循环（有新运维、热更新或任务入队后立即下发）。
    pub fn wake_outbox(&self, device_id: &str) {
        if let Some(peer) = self.get_peer(device_id) {
            peer.wake_outbox();
        }
    }

    /// 主动断开并清理指定设备的在线会话（立即终止 WS 读写循环并清空运行时状态，T3 修复）。
    pub fn disconnect_peer(&self, device_id: &str) {
        if let Some(old) = self.peers.write().expect("hub peers lock").remove(device_id) {
            old.detach_all_terminals();
            old.force_close();
        }
        self.probe_runtime.invalidate(device_id);
        self.probe_host_cache.clear_device(device_id);
        self.probe_live.publish_reset(device_id);
    }

    /// 向在线且协商成功的节点下发最新 `probe.configure` 快照；指标库降级时自动暂停采集但保留主库期望配置（D2/T1/T3 修复）。
    pub async fn push_probe_config(&self, device_id: &str) {
        let Some(peer) = self.get_peer(device_id) else {
            return;
        };
        if !peer.probe_v1 {
            return;
        }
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
                if !cfg.enabled {
                    self.probe_host_cache.clear_device(device_id);
                    self.probe_live.publish_reset(device_id);
                } else if !cfg.host_enabled {
                    self.probe_host_cache.clear_device(device_id);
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

        // 1. Read first frame: MUST be valid `hello` envelope.
        let first_text = match ws_rx.next().await {
            Some(Ok(Message::Text(text))) => text,
            _ => return,
        };
        let hello_env: Envelope = match serde_json::from_str::<Envelope>(&first_text) {
            Ok(env) if env.version == PROTOCOL_VERSION && env.msg_type == MessageType::Hello => env,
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

        // 2. Authenticate device_id + token (reject revoked or SSH/invalid identities).
        let Ok(token_digest) = token_hash(&hello.token) else {
            let _ = ws_tx.close().await;
            return;
        };
        let auth_res = self
            .authenticate_and_open_session(&hello, &token_digest, &remote_ip)
            .await;
        let Ok((conn_gen, last_ack, is_ssh, need_caps, core_update_id)) = auth_res else {
            let _ = ws_tx.close().await;
            return;
        };

        let device_id = hello.device_id.clone();
        let core_sha256 = hello.core_sha256.clone();
        let heartbeat_sec = hello.state.heartbeat_sec.unwrap_or(30).clamp(15, 180);
        let terminal_operations = hello.terminal_operations
            && matches!(
                hello.platform,
                Platform::Windows | Platform::Linux | Platform::Android
            );

        // 3. 协商 2.0 探针能力：降级回旧 Core 时刷新并清除已记录的旧探针能力（T3 修复）。
        let probe_v1 = !is_ssh && hello.supports_tcping_v1();
        let host_v1 = probe_v1 && hello.probe_fields.iter().any(|f| f == "host_v1");
        if probe_v1 {
            let _ = record_agent_probe_capability(&self.stores.main, &device_id, 1, &hello.probe_fields).await;
        } else if !is_ssh {
            let _ = record_agent_probe_capability(&self.stores.main, &device_id, 0, &[]).await;
        }
        let music_jobs_v1 = hello.music_jobs_v1;

        // 4. Send `welcome`.
        let welcome = WelcomePayload {
            conn_gen,
            heartbeat_max_sec: 180,
            heartbeat_sec,
            server_time: now_unix_ms(),
            last_ack,
            need_caps,
            token_rotate: String::new(),
            active_task_heartbeat: hello.task_inventory,
            task_heartbeat: hello.task_inventory,
            core_update_id,
            desktop_policy: None,
            probe_version: if probe_v1 { Some(1) } else { None },
            music_jobs_v1,
        };
        let Ok(welcome_env) = Envelope::new(MessageType::Welcome, &welcome) else {
            return;
        };
        let Ok(welcome_str) = serde_json::to_string(&welcome_env) else {
            return;
        };
        if ws_tx.send(Message::Text(welcome_str)).await.is_err() {
            return;
        }

        // 5. 注册在线节点句柄，若存在旧连接立即主动关闭，避免双连写乱状态（T3 修复）。
        let (out_tx, mut out_rx) = mpsc::channel::<String>(256);
        let (close_tx, mut close_rx) = watch::channel(false);
        let outbox_notify = Arc::new(Notify::new());
        let peer = ConnectedPeer::new(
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
        {
            let mut map = self.peers.write().expect("hub peers lock");
            if let Some(prev) = map.insert(device_id.clone(), peer.clone()) {
                prev.detach_all_terminals();
                prev.force_close();
            }
        }
        self.events.device_changed(device_id.clone());

        let writer_task = tokio::spawn(async move {
            while let Some(text) = out_rx.recv().await {
                if ws_tx.send(Message::Text(text)).await.is_err() {
                    break;
                }
            }
            let _ = ws_tx.close().await;
        });

        // 6. 首次建连下发 `probe.configure`（仅对声明 tcping_v1 的节点）并排空待发 `outbox` 可靠队列。
        let lease_ms = ((heartbeat_sec.max(30) as u64) * 3 * 1000).max(90_000);
        let renew_interval = Duration::from_millis((lease_ms / 3).max(30_000));
        let mut lease_ticker = tokio::time::interval_at(
            tokio::time::Instant::now() + renew_interval,
            renew_interval,
        );
        lease_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        let mut outbox_fallback_tick = tokio::time::interval(Duration::from_secs(2));
        outbox_fallback_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        if probe_v1 {
            self.push_probe_config(&device_id).await;
        }

        // 7. 收包与 `outbox` 可靠下发主循环（新旧 Agent 共用可靠序号通道，探针帧仍走独立 seq=0 通道）。
        let mut ack_tracker = AckTracker::new(last_ack, 0);
        let mut sent_outbox_seq: u64 = if hello.fresh { 0 } else { hello.last_ack };
        let _ = self
            .drain_outbox_to_peer(&peer, &device_id, &mut sent_outbox_seq, ack_tracker.peer_ack)
            .await;

        let idle_timeout = Duration::from_secs(((heartbeat_sec.max(30) as u64) * 3).max(90));
        loop {
            let frame = tokio::select! {
                biased;
                _ = close_rx.changed() => {
                    if *close_rx.borrow() {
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
                    if self.drain_outbox_to_peer(&peer, &device_id, &mut sent_outbox_seq, ack_tracker.peer_ack).await.is_err() {
                        break;
                    }
                    continue;
                }
                _ = lease_ticker.tick(), if probe_v1 => {
                    if self.stores.metrics.is_some()
                        && self.probe_runtime.get(&device_id).is_some_and(|rt| rt.conn_gen == conn_gen && rt.enabled)
                    {
                        self.push_probe_config(&device_id).await;
                    }
                    continue;
                }
                next = tokio::time::timeout(idle_timeout, ws_rx.next()) => {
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
            if env.validate().is_err() {
                continue;
            }
            if env.seq > 0 {
                match ack_tracker.evaluate_inbound(env.seq) {
                    SeqDecision::AcceptedNext(seq) => {
                        let _ = self.commit_inbound_seq_and_ack(&device_id, conn_gen, seq, env.ack).await;
                    }
                    SeqDecision::DuplicateIgnored => {
                        // 重复帧不再重复执行业务，仅刷新对端确认进度（A3 修复）。
                        if env.ack > 0 {
                            let _ = self.commit_controller_ack(&device_id, conn_gen, env.ack).await;
                        }
                        continue;
                    }
                    SeqDecision::OutOfOrderGap { expected, got } => {
                        tracing::warn!(device_id, expected, got, "dropping out-of-order reliable frame without advancing ack");
                        continue;
                    }
                    SeqDecision::ZeroSeqAllowed => {}
                }
            } else if env.ack > 0 {
                let _ = self.commit_controller_ack(&device_id, conn_gen, env.ack).await;
            }

            match env.msg_type {
                MessageType::Ping => {
                    let _ = self.touch_last_seen(&device_id, conn_gen).await;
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
                        let conn_state = if env.msg_type == MessageType::StateSleeping {
                            "sleeping"
                        } else {
                            "online"
                        };
                        let _ = self.update_device_state(&device_id, conn_state, &st).await;
                        self.events.device_changed(device_id.clone());
                    }
                }
                MessageType::CapsReport => {
                    if let Ok(report) = env.parse_payload::<CapabilitiesReport>() {
                        let _ = self.apply_caps_report(&device_id, &report).await;
                        self.events.device_changed(device_id.clone());
                    }
                }
                MessageType::OperationResult
                | MessageType::AgentUpdateResult
                | MessageType::LogReady => {
                    if let Ok(outcome) = env.parse_payload::<OperationOutcome>() {
                        let _ = self
                            .apply_operation_outcome(&device_id, &core_sha256, &outcome)
                            .await;
                        self.events.device_changed(device_id.clone());
                    }
                }
                MessageType::MusicSourceSyncResult => {
                    if let Ok(res) = env.parse_payload::<MusicSourceSyncResultPayload>() {
                        let _ = self.apply_music_sync_result(&device_id, &res).await;
                        self.events.device_changed(device_id.clone());
                    }
                }
                MessageType::TtsConfigSyncResult => {
                    if let Ok(res) = env.parse_payload::<TtsSyncResult>() {
                        let _ = self.apply_tts_sync_result(&device_id, &res).await;
                        self.events.device_changed(device_id.clone());
                    }
                }
                MessageType::TaskAccepted
                | MessageType::TaskProgress
                | MessageType::TaskHeartbeat
                | MessageType::TaskResult
                | MessageType::UploadRequest
                | MessageType::McpToolResult => {
                    let now = now_unix_ms();
                    if let Ok(wrote_outbox) =
                        apply_agent_task_frame(&self.stores.main, &device_id, &env, now).await
                    {
                        if wrote_outbox {
                            peer.wake_outbox();
                        }
                        self.events.device_changed(device_id.clone());
                    }
                }
                MessageType::TerminalOutput => {
                    if let Ok(tf) = env.parse_payload::<TerminalFrame>() {
                        peer.deliver_terminal_event(
                            &tf.session_id,
                            TerminalWsEvent {
                                kind: "output".into(),
                                data: tf.data,
                                exit_code: None,
                                error: String::new(),
                            },
                        );
                    }
                }
                MessageType::TerminalExit => {
                    if let Ok(tf) = env.parse_payload::<TerminalFrame>() {
                        peer.deliver_terminal_event(
                            &tf.session_id,
                            TerminalWsEvent {
                                kind: "exit".into(),
                                data: String::new(),
                                exit_code: tf.exit_code,
                                error: tf.error,
                            },
                        );
                    }
                }
                MessageType::ProbeApplied if probe_v1 => {
                    if let Ok(ack) = env.parse_payload::<ProbeAppliedPayload>() {
                        if let Some(should_persist) = self.probe_runtime.apply_ack(&device_id, conn_gen, &ack) {
                            if should_persist {
                                let _ = record_probe_applied_revision(
                                    &self.stores.main,
                                    &device_id,
                                    ack.revision,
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
                                let summary = match check_probe_access(&self.stores.main, &device_id, false).await {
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
                | MessageType::MusicResult => {
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(env.payload.get()) {
                        let _ = self
                            .music_requests
                            .handle_agent_event(&device_id, &env.msg_type, &val)
                            .await;
                    }
                }
                _ => {}
            }
        }

        // 8. Cleanup on disconnect (only if this conn_gen is still the active peer).
        peer.detach_all_terminals();
        writer_task.abort();
        let removed = {
            let mut map = self.peers.write().expect("hub peers lock");
            if map.get(&device_id).map(|p| p.conn_gen) == Some(conn_gen) {
                map.remove(&device_id);
                true
            } else {
                false
            }
        };
        if removed {
            self.probe_runtime.invalidate(&device_id);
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
            return Ok(());
        };
        for (seq, mut frame) in batch {
            frame.ack = agent_ack;
            peer.send_envelope(&frame).await.map_err(|_| ())?;
            *sent_seq = seq;
        }
        Ok(())
    }

    /// 持久化节点上报的能力清单与 MCP 工具/资源定义（对齐 Go `hub.go#CapsReport`）。
    async fn apply_caps_report(
        &self,
        device_id: &str,
        report: &CapabilitiesReport,
    ) -> Result<(), ()> {
        if report.hash.len() > 128 {
            return Err(());
        }
        let dev = device_id.to_owned();
        let hash = report.hash.clone();
        let caps = serde_json::to_string(&report.report.capabilities).unwrap_or_else(|_| "[]".into());
        let tools = serde_json::to_string(&report.report.tools).unwrap_or_else(|_| "[]".into());
        let resources =
            serde_json::to_string(&report.report.resources).unwrap_or_else(|_| "[]".into());
        self.stores
            .main
            .write(move |tx| {
                tx.execute(
                    "UPDATE devices
                     SET caps_hash = ?1, caps_json = ?2, mcp_tools = ?3, mcp_resources = ?4
                     WHERE id = ?5",
                    params![hash, caps, tools, resources, dev],
                )?;
                Ok(())
            })
            .await
            .map_err(|_| ())
    }

    /// 持久化运维或热更新操作回执（严格校验 `core-binary` 的实际运行 SHA-256，对齐 Go `hub.go#L647-L663`）。
    async fn apply_operation_outcome(
        &self,
        device_id: &str,
        core_sha256: &str,
        outcome: &OperationOutcome,
    ) -> Result<(), ()> {
        if outcome.id.len() != 26 || outcome.detail.len() > 4096 {
            return Err(());
        }
        let dev = device_id.to_owned();
        let sha = core_sha256.to_owned();
        let op_id = outcome.id.clone();
        let detail = outcome.detail.clone();
        let success_flag = outcome.success as i64;
        let status = if outcome.success { "succeeded" } else { "failed" };
        let now = now_unix_ms();
        self.stores
            .main
            .write(move |tx| {
                tx.execute(
                    "UPDATE device_operations
                     SET state = ?1, detail = ?2, finished_at = ?3,
                         ticket_hash = NULL, ticket_expiry = NULL
                     WHERE id = ?4 AND device_id = ?5
                       AND (state = 'queued' OR (kind = 'agent.uninstall' AND state = 'succeeded' AND ?6 = 0))
                       AND (kind <> 'log.collect' OR ?6 = 0 OR uploaded_at IS NOT NULL)
                       AND (kind <> 'agent.update' OR ?6 = 0 OR NOT EXISTS (
                           SELECT 1 FROM agent_releases r
                           WHERE r.id = device_operations.release_id
                             AND r.component = ?7
                             AND r.sha256 <> ?8
                       ))",
                    params![
                        status,
                        detail,
                        now,
                        op_id,
                        dev,
                        success_flag,
                        CORE_UPDATE_COMPONENT,
                        sha,
                    ],
                )?;
                Ok(())
            })
            .await
            .map_err(|_| ())
    }

    /// 持久化节点音源同步回执（`music.source_sync_result`）。
    async fn apply_music_sync_result(
        &self,
        device_id: &str,
        result: &MusicSourceSyncResultPayload,
    ) -> Result<(), ()> {
        let dev = device_id.to_owned();
        let applied_hash = result.applied_bundle_hash.clone();
        let state = result.state.clone();
        let detail = result.detail.clone();
        let loaded_json =
            serde_json::to_string(&result.loaded_sources).unwrap_or_else(|_| "[]".into());
        let applied_at = if result.applied_at > 0 {
            result.applied_at
        } else {
            now_unix_ms()
        };
        let now = now_unix_ms();
        self.stores
            .main
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO device_music_sync_state(
                        device_id, applied_bundle_hash, sync_state, last_sync_detail,
                        loaded_sources_json, applied_at, updated_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT(device_id) DO UPDATE SET
                        applied_bundle_hash = excluded.applied_bundle_hash,
                        sync_state = excluded.sync_state,
                        last_sync_detail = excluded.last_sync_detail,
                        loaded_sources_json = excluded.loaded_sources_json,
                        applied_at = excluded.applied_at,
                        updated_at = excluded.updated_at",
                    params![dev, applied_hash, state, detail, loaded_json, applied_at, now],
                )?;
                Ok(())
            })
            .await
            .map_err(|_| ())
    }

    /// 持久化节点 TTS 配置同步回执（`tts.config_sync_result`）。
    async fn apply_tts_sync_result(
        &self,
        device_id: &str,
        result: &TtsSyncResult,
    ) -> Result<(), ()> {
        let dev = device_id.to_owned();
        let sha = result.config_sha256.clone();
        let err_msg = result.error.clone();
        let now = now_unix_ms();
        self.stores
            .main
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO device_tts_sync_state(device_id, config_sha256, error, synced_at)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(device_id) DO UPDATE SET
                        config_sha256 = excluded.config_sha256,
                        error = excluded.error,
                        synced_at = excluded.synced_at",
                    params![dev, sha, err_msg, now],
                )?;
                Ok(())
            })
            .await
            .map_err(|_| ())
    }

    async fn authenticate_and_open_session(
        &self,
        hello: &HelloPayload,
        token_digest: &str,
        remote_ip: &str,
    ) -> Result<(u64, u64, bool, bool, String), ()> {
        let dev = hello.device_id.clone();
        let digest = token_digest.to_owned();
        let agent_ver = hello.agent_version.clone();
        let caps_hash = hello.caps_hash.clone();
        let core_sha256 = hello.core_sha256.clone();
        let fresh = hello.fresh;
        let hello_last_ack = hello.last_ack;
        let music_engine_ready = hello.music_engine_ready;
        let hello_platform = hello.platform.clone();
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
            .write_result(move |tx| -> Result<(u64, u64, bool, bool, String), ()> {
                let cred: Option<(String, Option<String>, Option<i64>)> = tx
                    .query_row(
                        "SELECT token_hash, pending_hash, revoked_at
                         FROM device_credentials WHERE device_id = ?1",
                        params![dev],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()
                    .map_err(|_| ())?;
                let Some((cur_hash, prev_hash, revoked_at)) = cred else {
                    return Err(());
                };
                if revoked_at.is_some() {
                    return Err(());
                }
                let matched = cur_hash == digest || prev_hash.as_deref() == Some(digest.as_str());
                if !matched {
                    return Err(());
                }

                let is_ssh: bool = tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM device_ssh_credentials WHERE device_id = ?1)",
                        params![dev],
                        |r| r.get::<_, i64>(0),
                    )
                    .map(|v| v != 0)
                    .unwrap_or(false);

                let (old_caps_hash, cur_gen, mut agent_ack, server_seq, server_ack): (
                    String,
                    i64,
                    i64,
                    i64,
                    i64,
                ) = tx
                    .query_row(
                        "SELECT COALESCE(caps_hash, ''), COALESCE(conn_gen, 0),
                                COALESCE(agent_ack, 0), COALESCE(controller_seq, 0),
                                COALESCE(controller_ack, 0)
                         FROM devices WHERE id = ?1",
                        params![dev],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                    )
                    .map_err(|_| ())?;

                // 核对是否存在与当前启动 Core 摘要一致的排队热更新操作（对齐 Go `matchingCoreUpdate`）。
                let core_update_id: String = if supports_core_update(&hello_platform, &caps_hash)
                    && !core_sha256.is_empty()
                {
                    tx.query_row(
                        "SELECT o.id FROM device_operations o
                         JOIN agent_releases r ON r.id = o.release_id
                         WHERE o.device_id = ?1 AND o.kind = 'agent.update' AND o.state = 'queued'
                           AND r.sha256 = ?2 AND r.component = ?3
                         LIMIT 1",
                        params![dev, core_sha256, CORE_UPDATE_COMPONENT],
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
                         SET state = CASE WHEN kind IN ('agent.restart', 'device.reboot') THEN 'succeeded' ELSE 'failed' END,
                             detail = CASE kind
                                 WHEN 'agent.restart' THEN '节点已重新启动'
                                 WHEN 'device.reboot' THEN '手机已重新连接'
                                 WHEN 'agent.update' THEN '节点已重新连接，但运行中的 Core 与目标文件不一致'
                                 ELSE '节点已重新连接' END,
                             finished_at = ?1, ticket_hash = NULL, ticket_expiry = NULL
                         WHERE device_id = ?2 AND state = 'queued' AND id <> ?3",
                        params![now, dev, core_update_id],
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

                let next_gen = cur_gen + 1;
                let task_protocol = if supports_brain(&hello_platform, &caps_hash) {
                    2i64
                } else if supports_tasks(&hello_platform, &caps_hash) {
                    1i64
                } else {
                    0i64
                };
                let need_caps = old_caps_hash != caps_hash || fresh || music_engine_ready;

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

                Ok((
                    next_gen as u64,
                    agent_ack.max(0) as u64,
                    is_ssh,
                    need_caps,
                    core_update_id,
                ))
            })
            .await
            .map_err(|_| ())?;

        res
    }

    async fn update_device_state(
        &self,
        device_id: &str,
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
                     WHERE id = ?7",
                    params![cs, hs, ds, bp, ch, now, dev],
                )?;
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
    async fn commit_inbound_seq_and_ack(
        &self,
        device_id: &str,
        conn_gen: u64,
        agent_seq: u64,
        controller_ack: u64,
    ) -> Result<(), ()> {
        let dev = device_id.to_owned();
        let now = now_unix_ms();
        self.stores
            .main
            .write(move |tx| {
                tx.execute(
                    "UPDATE devices
                     SET agent_ack = MAX(agent_ack, ?1),
                         controller_ack = CASE WHEN ?2 > controller_ack THEN ?2 ELSE controller_ack END,
                         last_seen_at = ?3
                     WHERE id = ?4 AND conn_gen = ?5",
                    params![agent_seq as i64, controller_ack as i64, now, dev, conn_gen as i64],
                )?;
                if controller_ack > 0 {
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
                     WHERE id = ?2 AND conn_gen = ?3 AND controller_ack < ?1",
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
                tx.execute(
                    "UPDATE devices SET conn_state = 'offline', last_seen_at = ?1
                     WHERE id = ?2 AND conn_gen = ?3",
                    params![now, dev, conn_gen as i64],
                )?;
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
