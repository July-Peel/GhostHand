//! Agent WebSocket Hub (`/api/agent/connect`): authenticates hello/welcome, manages conn_gen,
//! dispatches probe snapshots, ingests TCPing/host frames, and routes music/task/state frames.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use gh_protocol::{
    now_unix_ms, token_hash, DeviceState, Envelope, HelloPayload, MessageType, ProbeAppliedPayload,
    ProbeHostSamplePayload, ProbeTcpResultPayload, WelcomePayload, PROTOCOL_VERSION,
};
use rusqlite::{params, OptionalExtension};
use tokio::sync::mpsc;

use crate::agents::ack::AckTracker;
use crate::agents::peer::ConnectedPeer;
use crate::db::DbStores;
use crate::http::sse::CoreEventBus;
use crate::music::requests::MusicRequestService;
use crate::probe::{
    check_probe_access, ingest_host_sample, ingest_tcp_result, record_agent_probe_capability,
    record_probe_applied_revision, summarize_probe_detail, build_device_probe_detail,
    HostStateCache, ProbeHostDeltaDto, ProbeLiveHub, ProbeRuntimeRegistry, ProbeTcpDeltaDto,
    TcpWindowCache,
};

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

    pub fn disconnect_peer(&self, device_id: &str) {
        self.peers.write().expect("hub peers lock").remove(device_id);
        self.probe_runtime.invalidate(device_id);
        self.probe_live.publish_reset(device_id);
    }

    /// Push latest `probe.configure` snapshot to an online negotiated peer (Stage 3 D06.2/D06.3).
    pub async fn push_probe_config(&self, device_id: &str) {
        let Some(peer) = self.get_peer(device_id) else {
            return;
        };
        if !peer.probe_v1 {
            return;
        }
        match self
            .probe_runtime
            .build_configure_snapshot(&self.stores.main, device_id, peer.conn_gen, peer.heartbeat_sec)
            .await
        {
            Ok(cfg) => {
                if !cfg.enabled {
                    self.probe_live.publish_reset(device_id);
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
        let hello_env: Envelope = match serde_json::from_str(&first_text) {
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
        let Ok((conn_gen, last_ack, is_ssh)) = auth_res else {
            let _ = ws_tx.close().await;
            return;
        };

        let device_id = hello.device_id.clone();
        let heartbeat_sec = hello.state.heartbeat_sec.unwrap_or(30).clamp(15, 180);

        // 3. Negotiate 2.0 probe capability (only when non-SSH and peer declared tcping_v1).
        let probe_v1 = !is_ssh && hello.supports_tcping_v1();
        let host_v1 = probe_v1 && hello.probe_fields.iter().any(|f| f == "host_v1");
        if probe_v1 {
            let _ = record_agent_probe_capability(&self.stores.main, &device_id, 1, &hello.probe_fields).await;
        }
        let music_jobs_v1 = hello.music_jobs_v1;

        // 4. Send `welcome`.
        let welcome = WelcomePayload {
            conn_gen,
            heartbeat_max_sec: 180,
            heartbeat_sec,
            server_time: now_unix_ms(),
            last_ack,
            need_caps: false,
            token_rotate: String::new(),
            active_task_heartbeat: true,
            task_heartbeat: true,
            core_update_id: String::new(),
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

        // 5. Register live peer and spawn single writer task.
        let (out_tx, mut out_rx) = mpsc::channel::<String>(256);
        let peer = ConnectedPeer::new(
            device_id.clone(),
            conn_gen,
            heartbeat_sec,
            probe_v1,
            host_v1,
            music_jobs_v1,
            hello.music_download_manage,
            out_tx,
        );
        self.peers
            .write()
            .expect("hub peers lock")
            .insert(device_id.clone(), peer.clone());
        self.events.device_changed(device_id.clone());

        let writer_task = tokio::spawn(async move {
            while let Some(text) = out_rx.recv().await {
                if ws_tx.send(Message::Text(text)).await.is_err() {
                    break;
                }
            }
            let _ = ws_tx.close().await;
        });

        // 6. Immediately dispatch current `probe.configure` snapshot if negotiated.
        if probe_v1 {
            self.push_probe_config(&device_id).await;
        }

        // 7. Receive loop with early telemetry/control dispatch.
        let mut ack_tracker = AckTracker::new(last_ack, 0);
        while let Some(frame) = ws_rx.next().await {
            let text = match frame {
                Ok(Message::Text(t)) => t,
                Ok(Message::Ping(_)) | Ok(Message::Pong(_)) => continue,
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
                let _ = ack_tracker.evaluate_inbound(env.seq);
            }

            match env.msg_type {
                MessageType::Ping => {
                    let _ = peer
                        .send_zero_seq(MessageType::Pong, &serde_json::json!({ "ts": now_unix_ms() }))
                        .await;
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
                MessageType::ProbeApplied if probe_v1 => {
                    if let Ok(ack) = env.parse_payload::<ProbeAppliedPayload>() {
                        if self.probe_runtime.apply_ack(&device_id, conn_gen, &ack) {
                            let _ = record_probe_applied_revision(
                                &self.stores.main,
                                &device_id,
                                ack.revision,
                            )
                            .await;
                            self.events.device_changed(device_id.clone());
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

    async fn authenticate_and_open_session(
        &self,
        hello: &HelloPayload,
        token_digest: &str,
        remote_ip: &str,
    ) -> Result<(u64, u64, bool), ()> {
        let dev = hello.device_id.clone();
        let digest = token_digest.to_owned();
        let agent_ver = hello.agent_version.clone();
        let caps_hash = hello.caps_hash.clone();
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
            .write_result(move |tx| -> Result<(u64, u64, bool), ()> {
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

                let (cur_gen, agent_ack): (i64, i64) = tx
                    .query_row(
                        "SELECT COALESCE(conn_gen, 0), COALESCE(agent_ack, 0) FROM devices WHERE id = ?1",
                        params![dev],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .map_err(|_| ())?;
                let next_gen = cur_gen + 1;

                tx.execute(
                    "UPDATE devices
                     SET conn_state = 'online', conn_gen = ?1, agent_ver = ?2, caps_hash = ?3,
                         helper_state = ?4, desktop_state = ?5, battery_pct = ?6, charging = ?7,
                         last_seen_at = ?8
                     WHERE id = ?9",
                    params![
                        next_gen,
                        agent_ver,
                        caps_hash,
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

                Ok((next_gen as u64, agent_ack.max(0) as u64, is_ssh))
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
