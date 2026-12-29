//! SSH 受管设备完整认证、规范化 HostKey 核验、宿主节点代理中转与断连清理实现（对齐 Doc 08 §3）。

use std::fs;
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use base64::Engine as _;
use gh_protocol::{
    new_id, normalize_host_key_fingerprint, now_unix_ms, MessageType, SshConnectPayload,
    SshDisconnectPayload, SshSessionPhase, SshStatePayload, E_SSH_AUTH_FAILED, E_SSH_DISCONNECTED,
    E_SSH_HOST_KEY_MISMATCH, E_SSH_HOST_KEY_UNCONFIRMED, E_SSH_KEEPALIVE_TIMEOUT, E_SSH_PRIVATE_KEY_INVALID, SSH_AUTH_PASSWORD,
    SSH_AUTH_PRIVATE_KEY,
};
use rusqlite::{params, OptionalExtension};
use serde_json::json;
use tokio::process::Command;

use crate::fleet::ssh::{persist_ssh_disconnect, PendingHostKey, SshError};
use crate::fleet::ssh_session_models::{
    DirectSftpEntry, DirectSshLaunchContext, ServerSshTempDir, SshCredentialRow,
    SshReconnectOutcome, SshSessionManager, SshSessionRecord, SshTransportMode,
};
use crate::http::session::AppState;
use super::ssh_recovery::retry_deadline;

impl Drop for ServerSshTempDir {
    fn drop(&mut self) {
        // Do not follow replacement symlinks to overwrite arbitrary files.
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// A tool or file request remains active until completion, error or cancellation.
pub(crate) struct SshOperation<'a> {
    manager: &'a SshSessionManager,
    device_id: &'a str,
    generation: u64,
}

impl Drop for SshOperation<'_> {
    fn drop(&mut self) {
        let mut map = self.manager.sessions.write().expect("ssh sessions lock");
        if let Some(rec) = map
            .get_mut(self.device_id)
            .filter(|r| r.generation == self.generation)
        {
            rec.in_flight -= 1;
            rec.last_activity = Instant::now();
        }
    }
}

impl SshSessionManager {
    /// 创建新的 SSH 会话管理器实例。
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) async fn lock_device(&self,id:&str)->tokio::sync::OwnedMutexGuard<()> {
        let lock={
            let mut active=self.operations.lock().expect("ssh operations");
            active.retain(|_,entry|entry.strong_count()>0);
            let entry=active.entry(id.to_owned()).or_default();
            entry.upgrade().unwrap_or_else(||{
                let lock=std::sync::Arc::new(tokio::sync::Mutex::new(()));
                *entry=std::sync::Arc::downgrade(&lock);
                lock
            })
        };
        lock.lock_owned().await
    }

    /// 分配新的单调递增连接代号。
    pub fn alloc_generation(&self) -> u64 {
        self.next_gen.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub(crate) async fn begin_operation<'a>(
        &'a self,
        device_id: &'a str,
        generation: u64,
    ) -> Option<SshOperation<'a>> {
        // Serialize admission with the final idle check, never the operation itself.
        let _lock = self.lock_device(device_id).await;
        let mut map = self.sessions.write().expect("ssh sessions lock");
        let rec = map.get_mut(device_id)?;
        if rec.generation != generation || rec.phase != SshSessionPhase::Ready {
            return None;
        }
        rec.in_flight += 1;
        Some(SshOperation {
            manager: self,
            device_id,
            generation,
        })
    }

    /// Only opening a terminal and sending nonempty input count as terminal activity.
    pub(crate) async fn terminal_activity(&self, device_id: &str, generation: u64) -> bool {
        self.begin_operation(device_id, generation).await.is_some()
    }

    /// 登记或覆盖一条活跃 SSH 会话记录。
    pub fn insert(&self, record: SshSessionRecord) {
        let mut map = self.sessions.write().expect("ssh sessions lock");
        if !map.get(&record.device_id).is_some_and(|old| old.generation >= record.generation) {
            self.evict_sftp(&record.device_id);
            if let Some(old) = map.insert(record.device_id.clone(), record) {
                old.cancelled.cancel();
            }
        }
    }

    pub(crate) fn remove_generation(&self, device_id: &str, generation: u64) {
        let mut map = self.sessions.write().expect("ssh sessions lock");
        if map.get(device_id).is_some_and(|rec| rec.generation == generation) {
            if let Some(old) = map.remove(device_id) {
                old.cancelled.cancel();
            }
            self.evict_sftp(device_id);
        }
    }

    pub(crate) fn retire_host(&self, host: &str, conn_gen: u64) {
        let mut removed_ids = Vec::new();
        self.sessions.write().expect("ssh sessions lock").retain(|id, rec| {
            let retire = matches!(&rec.mode, SshTransportMode::HostAgent { host_agent_id, host_conn_gen, .. }
                if host_agent_id == host && *host_conn_gen == conn_gen);
            if retire {
                rec.cancelled.cancel();
                removed_ids.push(id.clone());
            }
            !retire
        });
        for id in removed_ids {
            self.evict_sftp(&id);
        }
    }

    /// 移除并返回指定设备的 SSH 会话记录。
    pub fn remove(&self, device_id: &str) -> Option<SshSessionRecord> {
        self.evict_sftp(device_id);
        let record = self.sessions
            .write()
            .expect("ssh sessions lock")
            .remove(device_id)?;
        record.cancelled.cancel();
        Some(record)
    }

    pub(crate) fn evict_sftp(&self, device_id: &str) {
        let removed = self
            .sftp_sessions
            .write()
            .expect("ssh sftp pool lock")
            .remove(device_id);
        if let Some(slot) = removed {
            let cleared = slot.try_lock().map(|mut guard| guard.take()).is_ok();
            if !cleared {
                tokio::spawn(async move {
                    slot.lock().await.take();
                });
            }
        }
    }

    pub(crate) fn sftp_slot(
        &self,
        device_id: &str,
    ) -> std::sync::Arc<tokio::sync::Mutex<Option<DirectSftpEntry>>> {
        if let Some(slot) = self
            .sftp_sessions
            .read()
            .expect("ssh sftp pool lock")
            .get(device_id)
        {
            return std::sync::Arc::clone(slot);
        }
        let mut map = self.sftp_sessions.write().expect("ssh sftp pool lock");
        std::sync::Arc::clone(
            map.entry(device_id.to_owned())
                .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(None))),
        )
    }

    /// 查询指定设备当前是否已建立活跃 SSH 会话。
    pub fn get(&self, device_id: &str) -> Option<SshSessionRecord> {
        self.sessions
            .read()
            .expect("ssh sessions lock")
            .get(device_id)
            .cloned()
    }

    /// Only the assigned host connection can report on this exact attempt.
    /// Observed keys must never replace a pin, including on failure or first use.
    pub(crate) fn persist_agent_state(
        &self, conn: &mut rusqlite::Connection, host_id: &str, conn_gen: u64,
        payload: &SshStatePayload,
    ) -> rusqlite::Result<bool> {
        use gh_protocol::{ConnState, SshSessionPhase as Phase};
        let mut map = self.sessions.write().expect("ssh sessions lock");
        let Some(rec) = map.get_mut(&payload.ssh_device_id) else { return Ok(false); };
        if !matches!(&rec.mode, SshTransportMode::HostAgent { host_agent_id, host_conn_gen, attempt_id }
            if host_agent_id == host_id && *host_conn_gen == conn_gen && *attempt_id == payload.attempt_id)
            || payload.generation == 0 || payload.generation != rec.generation
            || matches!(rec.phase, Phase::Failed | Phase::Closed | Phase::AwaitingHostKey | Phase::Reconnecting)
            || payload.arch.len() > 128 || payload.os_version.len() > 512
            || payload.arch.chars().chain(payload.os_version.chars()).any(char::is_control)
        {
            return Ok(false);
        }
        let fp = normalize_host_key_fingerprint(&payload.host_key_fp);
        let phase = match (payload.phase.as_str(), payload.state) {
            ("ready", ConnState::Online) if !rec.host_key_fp.is_empty()
                && rec.host_key_fp == fp && payload.error.is_empty() => Phase::Ready,
            ("ready", ConnState::Online) => Phase::Failed,
            ("awaiting_host_key", ConnState::Offline)
                if rec.host_key_fp.is_empty() && valid_host_key_fp(&fp) => Phase::AwaitingHostKey,
            ("awaiting_host_key", ConnState::Offline) => Phase::Failed,
            ("failed", ConnState::Offline) => Phase::Failed,
            ("closed", ConnState::Offline) => Phase::Closed,
            ("authenticating", ConnState::Offline) => Phase::Authenticating,
            ("connecting", ConnState::Offline) => Phase::Connecting,
            ("reconnecting", ConnState::Unstable | ConnState::Offline) => Phase::Reconnecting,
            _ => return Ok(false),
        };
        if matches!((rec.phase.clone(),phase.clone()),(Phase::Ready,Phase::Connecting|Phase::Authenticating)|(Phase::Authenticating,Phase::Connecting)){
            return Ok(false);
        }
        let ready = phase == Phase::Ready;
        let error = match phase {
            Phase::AwaitingHostKey => E_SSH_HOST_KEY_UNCONFIRMED,
            Phase::Reconnecting => E_SSH_DISCONNECTED,
            Phase::Failed if !fp.is_empty() && fp != rec.host_key_fp => E_SSH_HOST_KEY_MISMATCH,
            Phase::Failed => match payload.error.as_str() {
                E_SSH_AUTH_FAILED => E_SSH_AUTH_FAILED,
                E_SSH_PRIVATE_KEY_INVALID => E_SSH_PRIVATE_KEY_INVALID,
                E_SSH_KEEPALIVE_TIMEOUT => E_SSH_KEEPALIVE_TIMEOUT,
                gh_protocol::E_SSH_KEX_UNSUPPORTED => gh_protocol::E_SSH_KEX_UNSUPPORTED,
                gh_protocol::E_SSH_LOCAL_SETUP => gh_protocol::E_SSH_LOCAL_SETUP,
                gh_protocol::E_SSH_REMOTE_FAILED => gh_protocol::E_SSH_REMOTE_FAILED,
                "E_TOOL_ARGUMENTS" => "E_TOOL_ARGUMENTS",
                E_SSH_HOST_KEY_MISMATCH => E_SSH_HOST_KEY_MISMATCH,
                _ => E_SSH_DISCONNECTED,
            },
            _ => "",
        };
        let tx = conn.transaction()?;
        let pin: Option<String> = tx.query_row(
            "SELECT s.host_key_fp FROM device_ssh_credentials s
             JOIN devices d ON d.id=s.host_agent_id
             JOIN device_credentials c ON c.device_id=d.id
             JOIN device_credentials t ON t.device_id=s.device_id AND t.revoked_at IS NULL
             WHERE s.device_id=?1 AND s.host_agent_id=?2 AND d.conn_gen=?3
               AND c.revoked_at IS NULL AND s.host=?4 AND s.port=?5 AND s.username=?6 AND s.auth_kind=?7",
            params![rec.device_id, host_id, conn_gen as i64, rec.host, rec.port, rec.username, rec.auth_kind],
            |r| r.get(0),
        ).optional()?;
        if !pin.is_some_and(|key| normalize_host_key_fingerprint(&key) == rec.host_key_fp) {
            return Ok(false);
        }
        let now = now_unix_ms();
        let retry = matches!(error, E_SSH_DISCONNECTED | E_SSH_KEEPALIVE_TIMEOUT)
            && !rec.host_key_fp.is_empty();
        let phase = match (retry, phase) {
            (true, _) => Phase::Reconnecting,
            (false, Phase::Reconnecting) => Phase::Failed,
            (_, phase) => phase,
        };
        let pending = matches!(phase, Phase::Connecting | Phase::Authenticating);
        let keep = ready || retry || (pending && !rec.host_key_fp.is_empty());
        let count = if retry {
            tx.query_row("SELECT retry_count FROM device_ssh_credentials WHERE device_id=?1",
                [&rec.device_id], |r| r.get::<_, i64>(0))?.saturating_add(1)
        } else { 0 };
        let retry_at = if retry { retry_deadline(now, count) } else { 0 };
        tx.execute("UPDATE device_ssh_credentials SET enabled=?1,last_error=?2,updated_at=?3,
                     keep_connected=?5,retry_count=CASE WHEN ?9 THEN retry_count ELSE ?6 END,
                     retry_at=CASE WHEN ?9 THEN retry_at ELSE ?7 END,sftp_available=?8 WHERE device_id=?4",
            params![ready,error,now,rec.device_id,keep,count,retry_at,
                    if ready {payload.sftp_available} else {None},pending])?;
        tx.execute("UPDATE devices SET conn_state=?1,
                    os_version=CASE WHEN ?2 THEN ?3 ELSE os_version END,
                    arch=CASE WHEN ?2 THEN ?4 ELSE arch END,last_seen_at=?5 WHERE id=?6",
            params![if ready {"online"} else {"offline"}, ready, payload.os_version, payload.arch, now, rec.device_id])?;
        crate::workbench::events::record_change_in_tx(&tx, &rec.device_id)?;
        // Keep the generation locked through commit. A failed commit must
        // never publish a Ready phase to readers of the in-memory registry.
        tx.commit()?;
        if ready && rec.phase != Phase::Ready {
            rec.last_activity = Instant::now();
        }
        rec.phase = phase;
        if phase == Phase::AwaitingHostKey {
            // Keep the observation in memory only, just like a direct connection.
            rec.host_key_fp = fp;
        }
        if ready {
            rec.os_version.clone_from(&payload.os_version);
            rec.arch.clone_from(&payload.arch);
        }
        Ok(true)
    }

    /// 清空全部内存 SSH 会话（停服或批量回收时调用）。
    pub fn clear_all(&self) {
        for (_, rec) in self.sessions.write().expect("ssh sessions lock").drain() {
            rec.cancelled.cancel();
        }
        let drained: Vec<_> = self
            .sftp_sessions
            .write()
            .expect("ssh sftp pool lock")
            .drain()
            .map(|(_, slot)| slot)
            .collect();
        for slot in drained {
            if let Ok(mut guard) = slot.try_lock() {
                guard.take();
            }
        }
    }
}

/// Called inside the host generation change, disconnect or revocation transaction.
pub(crate) fn retire_host_devices(
    tx: &rusqlite::Transaction<'_>, host: &str, now: i64,
) -> rusqlite::Result<()> {
    let mut stmt = tx.prepare(
        "SELECT s.device_id FROM device_ssh_credentials s JOIN devices d ON d.id=s.device_id
         WHERE s.host_agent_id=?1 AND (s.enabled=1 OR s.keep_connected=1 OR d.conn_state<>'offline')",
    )?;
    let ids = stmt.query_map([host], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in ids {
        tx.execute("UPDATE device_ssh_credentials SET enabled=0,last_error=?1,updated_at=?2,retry_at=0,sftp_available=NULL WHERE device_id=?3",
            params![E_SSH_DISCONNECTED, now, id])?;
        tx.execute("UPDATE devices SET conn_state='offline' WHERE id=?1", [&id])?;
        crate::workbench::events::record_change_in_tx(tx, &id)?;
    }
    Ok(())
}

fn valid_host_key_fp(fp: &str) -> bool {
    fp.strip_prefix("SHA256:")
        .and_then(|s| base64::engine::general_purpose::STANDARD_NO_PAD.decode(s).ok())
        .is_some_and(|bytes| bytes.len() == 32)
}

/// Only an explicit administrator action may pin a first-seen key.
pub async fn confirm_ssh_host_key(
    state: &AppState,
    device_id: &str,
    user_id: i64,
    pending: PendingHostKey,
) -> Result<(), SshError> {
    let _operation = state.ssh_sessions.lock_device(device_id).await;
    let stale = SshError::Invalid("SSH 连接或主机指纹已变更，请重新连接并核对指纹。");
    let Some(rec) = state.ssh_sessions.get(device_id) else {
        return Err(stale);
    };
    if rec.phase != SshSessionPhase::AwaitingHostKey
        || rec.generation != pending.generation
        || rec.host_key_fp != pending.host_key_fp
        || !valid_host_key_fp(&rec.host_key_fp)
    {
        return Err(stale);
    }
    let (agent, conn_gen) = match rec.mode {
        SshTransportMode::Direct => (None, 0),
        SshTransportMode::HostAgent { host_agent_id, host_conn_gen, .. } => {
            (Some(host_agent_id), host_conn_gen as i64)
        }
    };
    let now = now_unix_ms();
    let saved = state.stores.main.write(move |tx| {
        let changed = tx.execute(
            "UPDATE device_ssh_credentials
             SET host_key_fp=?1, last_error='', updated_at=?2
             WHERE device_id=?3 AND host_key_fp='' AND host=?4 AND port=?5 AND username=?6
               AND auth_kind=?7 AND host_agent_id IS ?8
               AND EXISTS (SELECT 1 FROM device_credentials WHERE device_id=?3 AND revoked_at IS NULL)
               AND (?8 IS NULL OR EXISTS (
                   SELECT 1 FROM devices d JOIN device_credentials c ON c.device_id=d.id
                   WHERE d.id=?8 AND d.conn_gen=?9 AND c.revoked_at IS NULL))",
            params![rec.host_key_fp, now, rec.device_id, rec.host, rec.port, rec.username,
                    rec.auth_kind, agent, conn_gen],
        )?;
        if changed != 1 {
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO audit_logs(user_id, device_id, action, detail_json, created_at)
             VALUES (?1, ?2, 'ssh.confirm_host_key', ?3, ?4)",
            params![user_id, rec.device_id, json!({"host_key_fp": rec.host_key_fp}).to_string(), now],
        )?;
        crate::workbench::events::record_change_in_tx(tx, &rec.device_id)?;
        Ok(true)
    }).await?;
    if !saved {
        return Err(stale);
    }
    state.ssh_sessions.remove_generation(device_id, pending.generation);
    state.events.device_changed(device_id.to_owned());
    Ok(())
}

/// 建立或重连指定的 SSH 受管设备：直连执行真实主机公钥校验 + 密码/私钥认证 + `uname` 探测；代理模式向宿主节点下发完整 `SshConnectPayload`（Doc 08 §3）。
pub async fn reconnect_ssh_device(
    state: &AppState,
    device_id: &str,
    user_id: i64,
) -> Result<SshReconnectOutcome, SshError> {
    let _operation = state.ssh_sessions.lock_device(device_id).await;
    connect_locked(state, device_id, Some(user_id)).await
}

/// Repeated MCP connect calls must not restart a session, close its terminals
/// or invalidate the host key currently being reviewed by an administrator.
pub(crate) async fn ensure_ssh_device(
    state: &AppState,
    device_id: &str,
    user_id: i64,
) -> Result<SshReconnectOutcome, SshError> {
    use SshSessionPhase as Phase;
    let _operation = state.ssh_sessions.lock_device(device_id).await;
    if let Some(rec) = state.ssh_sessions.get(device_id) {
        let mode_label = match &rec.mode {
            SshTransportMode::HostAgent {
                host_agent_id,
                host_conn_gen,
                ..
            } => state
                .hub
                .get_peer(host_agent_id)
                .is_some_and(|p| p.conn_gen == *host_conn_gen)
                .then_some("host_agent"),
            SshTransportMode::Direct => Some("direct"),
        };
        let message = match rec.phase {
            Phase::Ready => Some("SSH 连接已就绪。"),
            Phase::Connecting | Phase::Authenticating => Some("SSH 连接正在建立，请等待认证结果。"),
            Phase::AwaitingHostKey => Some("请管理员在设备页面确认 SSH 主机指纹。"),
            _ => None,
        };
        if let (Some(mode), Some(message)) = (mode_label, message) {
            let ready = rec.phase == Phase::Ready;
            return Ok(SshReconnectOutcome {
                device_id: rec.device_id,
                generation: rec.generation,
                mode: mode.into(),
                conn_state: if ready { "online" } else { "offline" }.into(),
                phase: rec.phase.as_str().into(),
                host_key_fp: rec.host_key_fp,
                os_version: rec.os_version,
                arch: rec.arch,
                message: message.into(),
            });
        }
    }
    connect_locked(state, device_id, Some(user_id)).await
}

// Automatic recovery always re-reads both the intent and immutable route under
// the same lock used by manual disconnect, config changes and state receipts.
pub(super) async fn connect_locked(
    state: &AppState, device_id: &str, actor: Option<i64>,
) -> Result<SshReconnectOutcome, SshError> {
    let dev = device_id.to_owned();
    let auto = actor.is_none();
    let row: Option<SshCredentialRow> = state
        .stores
        .main
        .read(move |conn| {
            conn.query_row(
                "SELECT host, port, username, auth_kind, secret_ciphertext,
                        COALESCE(host_agent_id, ''), COALESCE(host_key_fp, '')
                 FROM device_ssh_credentials s WHERE s.device_id = ?1
                   AND (?2=0 OR (s.keep_connected=1 AND s.enabled=0 AND s.host_agent_id IS NOT NULL
                        AND s.host_key_fp<>'' AND s.retry_at<=?3))
                   AND EXISTS (SELECT 1 FROM device_credentials c WHERE c.device_id=s.device_id AND c.revoked_at IS NULL)
                   AND (s.host_agent_id IS NULL OR EXISTS (
                        SELECT 1 FROM device_credentials h WHERE h.device_id=s.host_agent_id AND h.revoked_at IS NULL))",
                params![dev, auto, now_unix_ms()],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .optional()
        })
        .await?;

    let Some((host, port_i64, username, auth_kind, ciphertext, host_agent_id, stored_fp_raw)) = row
    else {
        return Err(SshError::NotFound);
    };
    retire_ssh_transport(state, device_id).await;
    let stored_fp = normalize_host_key_fingerprint(&stored_fp_raw);
    if !crate::fleet::ssh::valid_ssh_destination(&host, &username)
        || !(1..=65535).contains(&port_i64)
        || !matches!(auth_kind.as_str(), SSH_AUTH_PASSWORD | SSH_AUTH_PRIVATE_KEY)
        || (!stored_fp.is_empty() && !valid_host_key_fp(&stored_fp))
    {
        persist_ssh_error(state, device_id, "E_TOOL_ARGUMENTS", actor).await?;
        return Err(SshError::Invalid("SSH 连接配置无效"));
    }
    let port = port_i64 as u16;
    // Discovery requires no credential, including on an untrusted relay.
    let secret = if stored_fp.is_empty() {
        String::new()
    } else {
        let aad = format!("device-ssh-v1:{device_id}");
        let Some(secret) = state.cipher.open(aad.as_bytes(), &ciphertext)
            .ok().and_then(|bytes| String::from_utf8(bytes).ok())
        else {
            persist_ssh_error(state, device_id, E_SSH_AUTH_FAILED, actor).await?;
            return Err(SshError::Cipher);
        };
        if secret.is_empty() {
            persist_ssh_error(state, device_id, E_SSH_AUTH_FAILED, actor).await?;
            return Err(SshError::Invalid("SSH 凭据为空，无法建立连接"));
        }
        if auth_kind == SSH_AUTH_PRIVATE_KEY
            && !(secret.contains("-----BEGIN ")
                && secret.contains("PRIVATE KEY-----")
                && secret.contains("-----END "))
        {
            persist_ssh_error(state, device_id, E_SSH_PRIVATE_KEY_INVALID, actor).await?;
            return Err(SshError::Invalid("SSH 私钥格式无效（E_SSH_PRIVATE_KEY_INVALID）"));
        }
        secret
    };

    let generation = state.ssh_sessions.alloc_generation();
    let now = now_unix_ms();

    if !host_agent_id.is_empty() {
        let peer = state.hub.get_peer(&host_agent_id);
        let supported = peer.as_ref().map(|p| p.ssh_relay_v1);
        let id = device_id.to_owned();
        let pinned = !stored_fp.is_empty();
        let reason = match supported {
            Some(true) => "",
            Some(false) => gh_protocol::E_SSH_RELAY_UNSUPPORTED,
            None => E_SSH_DISCONNECTED,
        };
        let keep = pinned && supported != Some(false);
        state.stores.main.write(move |tx| {
            tx.execute("UPDATE device_ssh_credentials SET enabled=0,keep_connected=?2,last_error=?3,
                        sftp_available=NULL,retry_at=?4,retry_count=CASE WHEN ?5 THEN retry_count ELSE 0 END,
                        updated_at=?6 WHERE device_id=?1",
                params![id,keep,reason,if keep && supported == Some(true) { now + 40_000 } else { 0 },auto,now])?;
            tx.execute("UPDATE devices SET conn_state='offline' WHERE id=?1", [&id])?;
            crate::workbench::events::record_change_in_tx(tx, &id)?;
            Ok(())
        }).await?;
        let Some(host_peer) = peer else {
            state.events.device_changed(device_id.to_owned());
            return Err(SshError::Invalid("托管宿主节点当前离线"));
        };
        if !host_peer.ssh_relay_v1 {
            state.events.device_changed(device_id.to_owned());
            return Err(SshError::Invalid("请升级发起节点的 Windows 或 Linux Agent 以支持 SSH 中转"));
        }
        let connect_payload = SshConnectPayload {
            ssh_device_id: device_id.to_owned(),
            attempt_id: new_id(),
            generation,
            host: host.clone(),
            port,
            username: username.clone(),
            auth_kind: auth_kind.clone(),
            secret,
            host_key_fp: stored_fp.clone(),
            // A first-seen key is an observation only. The host agent must
            // return awaiting_host_key until an operator confirms this exact
            // host, port and user scope.
            confirm_host_key: !stored_fp.is_empty(),
        };
        state.ssh_sessions.insert(SshSessionRecord {
            device_id: device_id.to_owned(),
            generation,
            phase: SshSessionPhase::Connecting,
            host,
            port,
            username,
            auth_kind,
            known_host_line: String::new(),
            mode: SshTransportMode::HostAgent {
                host_agent_id: host_agent_id.clone(),
                host_conn_gen: host_peer.conn_gen,
                attempt_id: connect_payload.attempt_id.clone(),
            },
            host_key_fp: stored_fp.clone(),
            os_version: String::new(),
            arch: String::new(),
            connected_at: now,
            last_activity: Instant::now(),
            in_flight: 0,
            cancelled: Default::default(),
        });
        if let Err(err) = host_peer
            .send_zero_seq(MessageType::SshConnect, &connect_payload)
            .await
        {
            state.ssh_sessions.remove_generation(device_id, generation);
            tracing::warn!(device_id, error = %err, "could not queue SSH connection");
            super::ssh_recovery::record_outage(state, device_id, E_SSH_DISCONNECTED).await?;
            return Err(SshError::Invalid("向宿主节点下发 SSH 连接失败"));
        }

        state.events.device_changed(device_id.to_owned());
        return Ok(SshReconnectOutcome {
            device_id: device_id.to_owned(),
            generation,
            mode: "host_agent".into(),
            conn_state: "offline".into(),
            phase: SshSessionPhase::Connecting.as_str().into(),
            host_key_fp: stored_fp,
            os_version: String::new(),
            arch: String::new(),
            message: format!("已向宿主节点 {host_agent_id} 下发 SSH 建连请求，等待认证完成回报。"),
        });
    }

    let user_id = actor.ok_or(SshError::NotFound)?;
    // 2. 直连模式：采集真实远端公钥指纹、校验 HostKey 不漂移、真实认证并执行 `uname` 探测。
    let (known_host_line, observed_fp) = match scan_direct_host_key(&host, port, &stored_fp).await {
        Ok(pair) => pair,
        Err(code) => {
            persist_ssh_error(state, device_id, code, actor).await?;
            return Err(SshError::Invalid("无法获取目标 SSH 主机公钥或连接不可达"));
        }
    };
    if !stored_fp.is_empty() && stored_fp != observed_fp {
        persist_ssh_error(state, device_id, E_SSH_HOST_KEY_MISMATCH, actor).await?;
        return Err(SshError::Invalid("SSH 主机指纹发生变化，已阻断连接并记录安全审计"));
    }
    if stored_fp.is_empty() {
        state.ssh_sessions.insert(SshSessionRecord {
            device_id: device_id.to_owned(), generation, phase: SshSessionPhase::AwaitingHostKey,
            host: host.clone(), port, username: username.clone(), auth_kind: auth_kind.clone(),
            known_host_line: known_host_line.clone(), mode: SshTransportMode::Direct,
            host_key_fp: observed_fp.clone(), os_version: String::new(), arch: String::new(), connected_at: now,
            last_activity: Instant::now(),
            in_flight: 0,
            cancelled: Default::default(),
        });
        persist_ssh_error(state, device_id, E_SSH_HOST_KEY_UNCONFIRMED, actor).await?;
        return Ok(SshReconnectOutcome { device_id: device_id.to_owned(), generation, mode: "direct".into(), conn_state: "offline".into(), phase: SshSessionPhase::AwaitingHostKey.as_str().into(), host_key_fp: observed_fp, os_version: String::new(), arch: String::new(), message: "首次发现 SSH 主机指纹，等待管理员确认。".into() });
    }

    let (os_version, arch) = match authenticate_direct_ssh(
        &host,
        port,
        &username,
        &auth_kind,
        &secret,
        &known_host_line,
    )
    .await
    {
        Ok(info) => info,
        Err(code) => {
            persist_ssh_error(state, device_id, code, actor).await?;
            return Err(SshError::Invalid(match code {
                E_SSH_AUTH_FAILED => "SSH 用户名/密码或私钥认证被远端拒绝（E_SSH_AUTH_FAILED）",
                E_SSH_HOST_KEY_MISMATCH => "SSH 主机公钥校验失败（E_SSH_HOST_KEY_MISMATCH）",
                E_SSH_KEEPALIVE_TIMEOUT => "SSH 认证或握手超时（E_SSH_KEEPALIVE_TIMEOUT）",
                _ => "SSH 建连认证失败",
            }));
        }
    };

    persist_ssh_connected(
        state,
        device_id,
        user_id,
        &observed_fp,
        &os_version,
        &arch,
        "direct",
        now,
    )
    .await?;
    state.ssh_sessions.insert(SshSessionRecord {
        device_id: device_id.to_owned(),
        generation,
        phase: SshSessionPhase::Ready,
        host,
        port,
        username,
        auth_kind,
        known_host_line,
        mode: SshTransportMode::Direct,
        host_key_fp: observed_fp.clone(),
        os_version: os_version.clone(),
        arch: arch.clone(),
        connected_at: now,
        last_activity: Instant::now(),
        in_flight: 0,
        cancelled: Default::default(),
    });
    state.events.device_changed(device_id.to_owned());

    Ok(SshReconnectOutcome {
        device_id: device_id.to_owned(),
        generation,
        mode: "direct".into(),
        conn_state: "online".into(),
        phase: SshSessionPhase::Ready.as_str().into(),
        host_key_fp: observed_fp,
        os_version,
        arch,
        message: "SSH 主机指纹校验与真实用户认证均已通过。".into(),
    })
}

/// 断开 SSH 受管会话并同步通知代理宿主节点（若有）与持久化数据库状态。
pub async fn disconnect_ssh_session(
    state: &AppState,
    device_id: &str,
    user_id: i64,
) -> Result<bool, SshError> {
    disconnect_ssh_session_report(state, device_id, user_id).await.map(|(changed, _)| changed)
}

/// The relay can acknowledge queueing only. Do not claim remote cleanup on a lost connection.
pub(crate) async fn disconnect_ssh_session_report(
    state: &AppState,
    device_id: &str,
    user_id: i64,
) -> Result<(bool, Option<bool>), SshError> {
    let _operation=state.ssh_sessions.lock_device(device_id).await;
    disconnect_locked(state, device_id, Some(user_id)).await
}

pub(super) async fn disconnect_locked(
    state: &AppState,
    device_id: &str,
    actor: Option<i64>,
) -> Result<(bool, Option<bool>), SshError> {
    let changed = persist_ssh_disconnect(&state.stores.main, device_id, actor).await?;
    let relay_queued = retire_ssh_transport(state, device_id).await;
    if changed {
        state.events.device_changed(device_id.to_owned());
    }
    Ok((changed, relay_queued))
}

pub(crate) async fn retire_ssh_transport(state: &AppState, device_id: &str) -> Option<bool> {
    let mut relay_queued = None;
    if let Some(record) = state.ssh_sessions.remove(device_id) {
        if let SshTransportMode::HostAgent { host_agent_id, host_conn_gen, .. } = record.mode {
            if let Some(peer) = state.hub.get_peer(&host_agent_id).filter(|p| p.conn_gen == host_conn_gen) {
                peer.retire_ssh_routes(device_id, record.generation);
                let payload = SshDisconnectPayload {
                    ssh_device_id: device_id.to_owned(),
                    generation: record.generation,
                };
                relay_queued = Some(peer.send_zero_seq(MessageType::SshDisconnect, &payload).await.is_ok());
            } else {
                relay_queued = Some(false);
            }
        }
    }
    relay_queued
}

/// 采集远端真实 SSH 主机公钥并计算规范化 `SHA256:<base64>` 指纹。
async fn scan_direct_host_key(host: &str, port: u16, expected_fp: &str) -> Result<(String, String), &'static str> {
    let port_s = port.to_string();
    let mut cmd = Command::new("ssh-keyscan");
    cmd.args(["-T", "5", "-p", &port_s, host])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);

    let out = tokio::time::timeout(Duration::from_secs(7), cmd.output())
        .await
        .map_err(|_| E_SSH_KEEPALIVE_TIMEOUT)?
        .map_err(|_| E_SSH_DISCONNECTED)?;
    gh_protocol::select_ssh_host_key(&out.stdout, expected_fp).ok_or(E_SSH_DISCONNECTED)
}

/// 使用隔离临时 `known_hosts` 与私钥/askpass 完成真实 SSH 认证与远端 `uname` 探测。
async fn authenticate_direct_ssh(
    host: &str,
    port: u16,
    username: &str,
    auth_kind: &str,
    secret: &str,
    known_host_line: &str,
) -> Result<(String, String), &'static str> {
    let dir = std::env::temp_dir().join(format!("gh-srv-ssh-{}", new_id()));
    let mut builder=fs::DirBuilder::new();
    #[cfg(unix)] {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&dir).map_err(|_|E_SSH_DISCONNECTED)?;
    let _guard=ServerSshTempDir{dir:dir.clone()};
    #[cfg(windows)]
    secure_windows_credential_file(&dir).map_err(|_| E_SSH_DISCONNECTED)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
            .map_err(|_| E_SSH_DISCONNECTED)?;
    }
    let known_hosts = dir.join("known_hosts");
    fs::write(&known_hosts, format!("{known_host_line}\n")).map_err(|_| E_SSH_DISCONNECTED)?;
    #[cfg(windows)]
    secure_windows_credential_file(&known_hosts).map_err(|_| E_SSH_DISCONNECTED)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&known_hosts, fs::Permissions::from_mode(0o600))
            .map_err(|_| E_SSH_DISCONNECTED)?;
    }

    let (key_file, askpass_file) = if auth_kind == SSH_AUTH_PRIVATE_KEY {
        let kf = dir.join("id_key");
        let mut options=fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)] {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut key=options.open(&kf).map_err(|_|E_SSH_PRIVATE_KEY_INVALID)?;
        #[cfg(windows)]
        secure_windows_credential_file(&kf)?;
        std::io::Write::write_all(&mut key,secret.as_bytes()).map_err(|_|E_SSH_PRIVATE_KEY_INVALID)?;
        (Some(kf), None)
    } else if auth_kind == SSH_AUTH_PASSWORD {
        let af = if cfg!(windows) {
            let p = dir.join("askpass.cmd");
            let body = "@echo off\r\npowershell -NoProfile -Command \"[Environment]::GetEnvironmentVariable('GH_SSH_ASKPASS_SECRET')\"\r\n";
            fs::write(&p, body).map_err(|_| E_SSH_AUTH_FAILED)?;
            #[cfg(windows)]
            secure_windows_credential_file(&p)?;
            p
        } else {
            let p = dir.join("askpass.sh");
            let body = "#!/bin/sh\nprintf '%s' \"$GH_SSH_ASKPASS_SECRET\"\n";
            fs::write(&p, body).map_err(|_| E_SSH_AUTH_FAILED)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).map_err(|_|E_SSH_AUTH_FAILED)?;
            }
            p
        };
        (None, Some(af))
    } else {
        return Err(E_SSH_AUTH_FAILED);
    };

    let port_s = port.to_string();
    let target = format!("{username}@{host}");
    let kh_opt = format!("UserKnownHostsFile={}", known_hosts.to_string_lossy());
    let mut cmd = Command::new("ssh");
    cmd.args([
        "-p",
        &port_s,
        "-o",
        "StrictHostKeyChecking=yes",
        "-o",
        &kh_opt,
        "-o",
        "ConnectTimeout=8",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=3",
        "-o",
        "LogLevel=ERROR",
    ]);
    if let Some(ref kf) = key_file {
        cmd.args([
            "-o",
            "BatchMode=yes",
            "-o",
            "IdentitiesOnly=yes",
            "-i",
            &kf.to_string_lossy(),
        ]);
    } else if let Some(ref af) = askpass_file {
        cmd.args([
            "-o",
            "BatchMode=no",
            "-o",
            "PreferredAuthentications=password,keyboard-interactive",
            "-o",
            "PubkeyAuthentication=no",
            "-o",
            "NumberOfPasswordPrompts=1",
        ]);
        cmd.env("SSH_ASKPASS", af);
        cmd.env("GH_SSH_ASKPASS_SECRET", secret);
        cmd.env("SSH_ASKPASS_REQUIRE", "force");
        cmd.env("DISPLAY", "ghosthand:0");
    }
    cmd.arg("--")
        .arg(&target)
        .arg("uname -s && uname -m && uname -r")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);

    let out = tokio::time::timeout(Duration::from_secs(12), cmd.output())
        .await
        .map_err(|_| E_SSH_KEEPALIVE_TIMEOUT)?
        .map_err(|_| E_SSH_DISCONNECTED)?;

    if !out.status.success() {
        let err_low = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
        if err_low.contains("host key verification failed") {
            return Err(E_SSH_HOST_KEY_MISMATCH);
        }
        if err_low.contains("permission denied") || err_low.contains("authentication failed") {
            return Err(E_SSH_AUTH_FAILED);
        }
        return Err(E_SSH_DISCONNECTED);
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut lines = stdout.lines().map(str::trim).filter(|l| !l.is_empty());
    let (Some(sys),Some(mach),Some(rel))=(lines.next(),lines.next(),lines.next()) else{return Err(E_SSH_DISCONNECTED);};
    if lines.next().is_some() || sys.len()+rel.len()>510 || mach.len()>128 ||
        [sys,mach,rel].iter().any(|field|field.chars().any(char::is_control)){
        return Err(E_SSH_DISCONNECTED);
    }
    let arch = match mach {
        "x86_64" => "amd64",
        "aarch64" | "arm64" => "arm64",
        other => other,
    };
    let os_ver = if rel.is_empty() {
        format!("{sys} (SSH)")
    } else {
        format!("{sys} {rel}")
    };
    Ok((os_ver, arch.to_owned()))
}

#[cfg(windows)]
fn secure_windows_credential_file(path: &std::path::Path) -> Result<(), &'static str> {
    let account = std::env::var("USERNAME").unwrap_or_else(|_| "SYSTEM".to_owned());
    let path_text = path.to_string_lossy().into_owned();
    // 目录需可继承的完全控制，否则后续无法在其中写入 known_hosts/私钥/askpass，也无法在 Drop 时清理。
    let grant = if path.is_dir() {
        format!("{account}:(OI)(CI)F")
    } else {
        format!("{account}:F")
    };
    let status = std::process::Command::new("icacls")
        .args([path_text.as_str(), "/inheritance:r", "/grant:r", grant.as_str()])
        .status()
        .map_err(|_| E_SSH_AUTH_FAILED)?;
    status.success().then_some(()).ok_or(E_SSH_AUTH_FAILED)
}

/// 持久化 SSH 连接成功状态、登记指纹、真实 OS/架构并写入审计日志。
#[allow(clippy::too_many_arguments)]
async fn persist_ssh_connected(
    state: &AppState,
    device_id: &str,
    user_id: i64,
    fp: &str,
    os_version: &str,
    arch: &str,
    mode: &str,
    now: i64,
) -> Result<(), SshError> {
    let dev = device_id.to_owned();
    let fp_db = fp.to_owned();
    let os_db = os_version.to_owned();
    let arch_db = arch.to_owned();
    let mode_db = mode.to_owned();
    let saved=state
        .stores
        .main
        .write(move |tx| {
            let pin=tx.query_row("SELECT host_key_fp FROM device_ssh_credentials s JOIN device_credentials c
                ON c.device_id=s.device_id WHERE s.device_id=?1 AND c.revoked_at IS NULL AND s.host_agent_id IS NULL",
                [&dev],|r|r.get::<_,String>(0)).optional()?;
            if !pin.is_some_and(|p|normalize_host_key_fingerprint(&p)==fp_db){return Ok(false);}
            tx.execute(
                "UPDATE device_ssh_credentials SET enabled=1,last_error='',updated_at=?1 WHERE device_id=?2",
                params![now,dev],
            )?;
            tx.execute(
                "UPDATE devices SET conn_state = 'online', os_version = ?1, arch = ?2, last_seen_at = ?3 WHERE id = ?4",
                params![os_db, arch_db, now, dev],
            )?;
            tx.execute(
                "INSERT INTO audit_logs(user_id, device_id, action, detail_json, created_at)
                 VALUES (?1, ?2, 'ssh.connect', ?3, ?4)",
                params![
                    user_id,
                    dev,
                    json!({ "mode": mode_db, "host_key_fp": fp_db }).to_string(),
                    now
                ],
            )?;
            crate::workbench::events::record_change_in_tx(tx, &dev)?;
            Ok(true)
        })
        .await?;
    if !saved{return Err(SshError::Invalid("SSH 设备身份或主机指纹已变更"));}
    Ok(())
}

/// 持久化 SSH 连接失败或安全阻断原因、写入安全审计日志并保持设备离线。
async fn persist_ssh_error(
    state: &AppState, device_id: &str, err_msg: &'static str, actor: Option<i64>,
) -> Result<(), SshError> {
    let dev = device_id.to_owned();
    let now = now_unix_ms();
    state.stores.main.write(move |tx| {
        tx.execute(
            "UPDATE device_ssh_credentials SET enabled=0,keep_connected=0,retry_at=0,
             retry_count=0,sftp_available=NULL,last_error=?1,updated_at=?2 WHERE device_id=?3",
            params![err_msg, now, dev],
        )?;
        tx.execute("UPDATE devices SET conn_state='offline' WHERE id=?1", [&dev])?;
        if let Some(user_id) = actor {
            tx.execute(
                "INSERT INTO audit_logs(user_id, device_id, action, detail_json, created_at)
                 VALUES (?1, ?2, 'ssh.connect_failed', ?3, ?4)",
                params![user_id, dev, json!({ "error": err_msg }).to_string(), now],
            )?;
        }
        crate::workbench::events::record_change_in_tx(tx, &dev)?;
        Ok(())
    }).await?;
    state.events.device_changed(device_id.to_owned());
    Ok(())
}

/// 为直连模式 SSH 设备构建隔离临时 `known_hosts` 与认证文件上下文（复用与认证相同的权限加固策略）。
pub async fn prepare_direct_ssh_context(
    state: &AppState,
    device_id: &str,
    expected_gen: u64,
) -> Result<DirectSshLaunchContext, String> {
    let Some(rec) = state.ssh_sessions.get(device_id) else {
        return Err("目标 SSH 设备未连接。".into());
    };
    if rec.mode != SshTransportMode::Direct
        || rec.phase != SshSessionPhase::Ready
        || rec.generation != expected_gen
        || rec.host_key_fp.is_empty()
        || rec.known_host_line.is_empty()
    {
        return Err("直连 SSH 会话状态或连接代已变更。".into());
    }

    let dev = device_id.to_owned();
    let row: Option<SshCredentialRow> = state
        .stores
        .main
        .read(move |conn| {
            conn.query_row(
                "SELECT host, port, username, auth_kind, secret_ciphertext,
                        COALESCE(host_agent_id, ''), COALESCE(host_key_fp, '')
                 FROM device_ssh_credentials s WHERE s.device_id = ?1
                   AND s.host_agent_id IS NULL
                   AND EXISTS (SELECT 1 FROM device_credentials c WHERE c.device_id=s.device_id AND c.revoked_at IS NULL)",
                params![dev],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .optional()
        })
        .await
        .map_err(|_| "读取 SSH 凭据失败。".to_owned())?;

    let Some((host, port_i64, username, auth_kind, ciphertext, _, stored_fp_raw)) = row else {
        return Err("SSH 设备凭据不存在或已撤销。".into());
    };
    let stored_fp = normalize_host_key_fingerprint(&stored_fp_raw);
    if stored_fp.is_empty()
        || stored_fp != rec.host_key_fp
        || host != rec.host
        || port_i64 as u16 != rec.port
        || username != rec.username
    {
        return Err("SSH 连接配置或主机指纹已变更，请重新连接。".into());
    }

    let aad = format!("device-ssh-v1:{device_id}");
    let secret_bytes = state
        .cipher
        .open(aad.as_bytes(), &ciphertext)
        .map_err(|_| "SSH 凭据解密失败。".to_owned())?;
    let secret = String::from_utf8(secret_bytes).map_err(|_| "SSH 凭据格式无效。".to_owned())?;
    if secret.is_empty() {
        return Err("SSH 凭据为空。".into());
    }

    let dir = std::env::temp_dir().join(format!("gh-srv-ssh-op-{}", new_id()));
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(&dir)
        .map_err(|_| E_SSH_DISCONNECTED.to_owned())?;
    let temp_dir = ServerSshTempDir { dir: dir.clone() };
    #[cfg(windows)]
    secure_windows_credential_file(&dir).map_err(|e| e.to_owned())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
            .map_err(|_| E_SSH_DISCONNECTED.to_owned())?;
    }

    let known_hosts = dir.join("known_hosts");
    fs::write(&known_hosts, format!("{}\n", rec.known_host_line))
        .map_err(|_| E_SSH_DISCONNECTED.to_owned())?;
    #[cfg(windows)]
    secure_windows_credential_file(&known_hosts).map_err(|e| e.to_owned())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&known_hosts, fs::Permissions::from_mode(0o600))
            .map_err(|_| E_SSH_DISCONNECTED.to_owned())?;
    }

    let (key_file, askpass_file, askpass_secret) = if auth_kind == SSH_AUTH_PRIVATE_KEY {
        let kf = dir.join("id_key");
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut key = options
            .open(&kf)
            .map_err(|_| E_SSH_PRIVATE_KEY_INVALID.to_owned())?;
        #[cfg(windows)]
        secure_windows_credential_file(&kf).map_err(|e| e.to_owned())?;
        std::io::Write::write_all(&mut key, secret.as_bytes())
            .map_err(|_| E_SSH_PRIVATE_KEY_INVALID.to_owned())?;
        (Some(kf), None, String::new())
    } else if auth_kind == SSH_AUTH_PASSWORD {
        let af = if cfg!(windows) {
            let p = dir.join("askpass.cmd");
            let body = "@echo off\r\npowershell -NoProfile -Command \"[Environment]::GetEnvironmentVariable('GH_SSH_ASKPASS_SECRET')\"\r\n";
            fs::write(&p, body).map_err(|_| E_SSH_AUTH_FAILED.to_owned())?;
            #[cfg(windows)]
            secure_windows_credential_file(&p).map_err(|e| e.to_owned())?;
            p
        } else {
            let p = dir.join("askpass.sh");
            let body = "#!/bin/sh\nprintf '%s' \"$GH_SSH_ASKPASS_SECRET\"\n";
            fs::write(&p, body).map_err(|_| E_SSH_AUTH_FAILED.to_owned())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&p, fs::Permissions::from_mode(0o700))
                    .map_err(|_| E_SSH_AUTH_FAILED.to_owned())?;
            }
            p
        };
        (None, Some(af), secret)
    } else {
        return Err(E_SSH_AUTH_FAILED.to_owned());
    };

    Ok(DirectSshLaunchContext {
        host: rec.host,
        port: rec.port,
        username: rec.username,
        auth_kind,
        os_version: rec.os_version,
        arch: rec.arch,
        host_key_fp: rec.host_key_fp,
        temp_dir,
        known_hosts,
        key_file,
        askpass_file,
        askpass_secret,
    })
}

/// Direct commands and SFTP use the same pinned host and authentication.
fn direct_command(ctx: &DirectSshLaunchContext) -> Command {
    let port_s = ctx.port.to_string();
    let kh_opt = format!("UserKnownHostsFile={}", ctx.known_hosts.to_string_lossy());
    let mut cmd = Command::new("ssh");
    cmd.args([
        "-p",
        &port_s,
        "-o",
        "StrictHostKeyChecking=yes",
        "-o",
        &kh_opt,
        "-o",
        "ConnectTimeout=8",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=3",
        "-o",
        "LogLevel=ERROR",
    ]);
    if let Some(ref kf) = ctx.key_file {
        cmd.args([
            "-o",
            "BatchMode=yes",
            "-o",
            "IdentitiesOnly=yes",
            "-i",
            &kf.to_string_lossy(),
        ]);
    } else if let Some(ref af) = ctx.askpass_file {
        cmd.args([
            "-o",
            "BatchMode=no",
            "-o",
            "PreferredAuthentications=password,keyboard-interactive",
            "-o",
            "PubkeyAuthentication=no",
            "-o",
            "NumberOfPasswordPrompts=1",
        ]);
        cmd.env("SSH_ASKPASS", af);
        cmd.env("GH_SSH_ASKPASS_SECRET", &ctx.askpass_secret);
        cmd.env("SSH_ASKPASS_REQUIRE", "force");
        cmd.env("DISPLAY", "ghosthand:0");
    }
    cmd
}

pub(crate) async fn direct_files_pooled(
    state: &AppState,
    device_id: &str,
    generation: u64,
    request: &gh_files::Request,
) -> Result<serde_json::Value, String> {
    const SFTP_IDLE_TTL: Duration = Duration::from_secs(90);
    let slot = state.ssh_sessions.sftp_slot(device_id);
    let mut guard = slot.lock().await;
    let reusable = guard.as_mut().is_some_and(|entry| {
        entry.generation == generation
            && entry.last_used.elapsed() < SFTP_IDLE_TTL
            && entry.session.is_alive()
    });
    if !reusable {
        guard.take();
        let ctx = prepare_direct_ssh_context(state, device_id, generation).await?;
        let mut cmd = direct_command(&ctx);
        cmd.args(["-T", "-s", "--"])
            .arg(format!("{}@{}", ctx.username, ctx.host))
            .arg("sftp");
        let session = gh_files::RemoteSession::open(cmd)
            .await
            .map_err(|e| e.to_string())?;
        // 认证握手完成后立即释放临时凭据目录，不让密钥/askpass 脚本在空闲期间驻留磁盘。
        drop(ctx);
        *guard = Some(DirectSftpEntry {
            generation,
            session,
            last_used: std::time::Instant::now(),
        });
    }
    // A cancelled read can leave a partial SFTP frame on the stream.
    let mut entry = guard.take().expect("sftp session initialized");
    let value = entry.session.execute(request).await.map_err(|err| err.to_string())?;
    entry.last_used = std::time::Instant::now();
    *guard = Some(entry);
    Ok(value)
}

/// 在直连 SSH 上下文中执行一条带超时与输出上限保护的远端 Shell 命令。
async fn run_direct_ssh_command(
    ctx: &DirectSshLaunchContext,
    remote_cmd: &str,
    timeout_sec: u64,
) -> Result<(i32, String, String), String> {
    let mut cmd = direct_command(ctx);
    cmd.arg("--")
        .arg(format!("{}@{}", ctx.username, ctx.host))
        .arg(remote_cmd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);

    async fn drain(mut pipe: impl tokio::io::AsyncRead + Unpin) -> std::io::Result<String> {
        use tokio::io::AsyncReadExt;
        let mut bytes = Vec::new();
        (&mut pipe)
            .take((gh_protocol::ssh_mcp::OUTPUT_LIMIT + 1) as u64)
            .read_to_end(&mut bytes)
            .await?;
        tokio::io::copy(&mut pipe, &mut tokio::io::sink()).await?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
    let mut child = cmd.spawn().map_err(|_| E_SSH_DISCONNECTED.to_owned())?;
    let stdout = child.stdout.take().ok_or(E_SSH_DISCONNECTED)?;
    let stderr = child.stderr.take().ok_or(E_SSH_DISCONNECTED)?;
    let (status, stdout, stderr) =
        tokio::time::timeout(Duration::from_secs(timeout_sec.clamp(1, 600)), async {
            tokio::try_join!(child.wait(), drain(stdout), drain(stderr))
        })
        .await
        .map_err(|_| E_SSH_KEEPALIVE_TIMEOUT.to_owned())?
        .map_err(|_| E_SSH_DISCONNECTED.to_owned())?;
    Ok((status.code().unwrap_or(-1), stdout, stderr))
}

/// 在控制器直连 SSH 会话上执行 8 项标准远程 MCP 工具（对齐 Go `sshrunner/tools.go`）。
pub async fn execute_direct_ssh_tool(
    state: &AppState,
    device_id: &str,
    expected_gen: u64,
    tool_name: &str,
    args_val: serde_json::Value,
    approved: bool,
    timeout_sec: u64,
) -> Result<gh_protocol::MCPResult, String> {
    let args = args_val
        .as_object()
        .ok_or_else(|| "E_TOOL_ARGUMENTS".to_owned())?;
    let ctx = prepare_direct_ssh_context(state, device_id, expected_gen).await?;

    let transport = &ctx;
    let result_json = gh_protocol::ssh_mcp::execute(
        tool_name,
        args,
        approved,
        timeout_sec,
        &ctx.os_version,
        &ctx.arch,
        &ctx.host_key_fp,
        |cmd, secs| async move { run_direct_ssh_command(transport, &cmd, secs).await },
    )
    .await?;

    // 执行完成后复核直连会话代号，避免旧代回执污染新会话。
    if !state
        .ssh_sessions
        .get(device_id)
        .is_some_and(|r| r.generation == expected_gen && r.phase == SshSessionPhase::Ready)
    {
        return Err("SSH 会话已变更，已丢弃旧回执。".into());
    }

    Ok(gh_protocol::MCPResult {
        task_id: String::new(),
        call_id: new_id(),
        data: serde_json::value::to_raw_value(&result_json).ok(),
        attachment_id: String::new(),
        error: String::new(),
    })
}
