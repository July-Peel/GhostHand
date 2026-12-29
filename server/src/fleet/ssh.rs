//! SSH device enrollment & encrypted credential management (`device_ssh_credentials`).
//! Explicitly ensures SSH devices are never eligible for probes.

use gh_protocol::{new_id, now_unix_ms};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::auth::SettingsCipher;
use crate::db::{DbError, SqliteStore};

#[derive(Debug, Error)]
pub enum SshError {
    #[error("SSH 参数无效：{0}")]
    Invalid(&'static str),
    #[error("SSH 设备不存在。")]
    NotFound,
    #[error("密钥加密失败。")]
    Cipher,
    #[error("数据库错误：{0}")]
    Db(#[from] DbError),
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateSshInput {
    pub name: String,
    #[serde(default)]
    pub group: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth_kind: String,
    pub secret: String,
    #[serde(default)]
    pub host_agent_id: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CreateSshResultDto {
    pub device_id: String,
    pub name: String,
    pub conn_state: String,
    pub os_version: String,
    pub arch: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingHostKey {
    pub generation: u64,
    pub host_key_fp: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SshStatusDto {
    pub configured: bool,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth_kind: String,
    pub host_agent_id: String,
    pub host_agent_name: String,
    pub host_key_fp: String,
    pub phase: Option<gh_protocol::SshSessionPhase>,
    pub pending_host_key: Option<PendingHostKey>,
    pub enabled: bool,
    pub keep_connected: bool,
    pub retry_count: i64,
    pub retry_at: i64,
    pub sftp_available: Option<bool>,
    pub last_error: String,
}

/// Keep destination components separate from OpenSSH options and command syntax.
pub(crate) fn valid_ssh_destination(host: &str, user: &str) -> bool {
    [host, user].iter().all(|s| {
        !s.is_empty() && s.len() <= 255 && !s.starts_with('-')
            && !s.chars().any(|c| c.is_control() || c.is_whitespace() || "@'\";|&$<>".contains(c) || c == '\x60')
    }) && !host.contains(['/', '\\'])
}

pub async fn create_ssh_device(
    main: &SqliteStore,
    cipher: &SettingsCipher,
    input: CreateSshInput,
) -> Result<CreateSshResultDto, SshError> {
    let name = input.name.trim().to_owned();
    let host = input.host.trim().to_owned();
    let username = input.username.trim().to_owned();
    if name.is_empty() || host.is_empty() || username.is_empty() || input.secret.is_empty() || input.port == 0 {
        return Err(SshError::Invalid("名称、主机、端口、用户名与凭据均不能为空"));
    }
    if !valid_ssh_destination(&host, &username) {
        return Err(SshError::Invalid("SSH 主机或用户名格式无效"));
    }
    if input.auth_kind != "password" && input.auth_kind != "private_key" {
        return Err(SshError::Invalid("认证方式必须为 password 或 private_key"));
    }

    // 对齐 Go `ssh.go`：使用纯 26 字符 ULID 作为 SSH 设备主键，加密 AAD 使用 `device-ssh-v1:{device_id}`。
    let device_id = new_id();
    let aad = format!("device-ssh-v1:{device_id}");
    let sealed = cipher
        .seal(aad.as_bytes(), input.secret.as_bytes())
        .map_err(|_| SshError::Cipher)?;
    let now = now_unix_ms();
    let group_name = input.group.trim().to_owned();
    let host_agent_id = input.host_agent_id.trim().to_owned();
    let auth_kind = input.auth_kind.clone();
    let dev_ret = device_id.clone();
    let name_ret = name.clone();

    main.write_result(move |tx| -> Result<(), SshError> {
        if !host_agent_id.is_empty() {
            let valid_host: bool = tx
                .query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM devices d
                        WHERE d.id = ?1 AND d.id <> '__chat__' AND d.is_demo = 0 AND d.platform IN ('windows','linux')
                          AND EXISTS(SELECT 1 FROM device_credentials c WHERE c.device_id=d.id AND c.revoked_at IS NULL)
                          AND NOT EXISTS(SELECT 1 FROM device_ssh_credentials s WHERE s.device_id = d.id)
                    )",
                    params![host_agent_id],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(DbError::Sqlite)?
                != 0;
            if !valid_host {
                return Err(SshError::Invalid("指定的托管宿主节点不存在或不可用"));
            }
        }
        tx.execute(
            "INSERT INTO devices(
                id, name, platform, arch, os_version, group_name,
                conn_state, helper_state, desktop_state, last_seen_at, is_demo, task_protocol
             ) VALUES (?1, ?2, 'linux', 'amd64', 'Linux (SSH)', ?3, 'offline', 'none', 'headless', ?4, 0, 2)",
            params![device_id, name, group_name, now],
        )
        .map_err(DbError::Sqlite)?;
        let cred_marker = format!("ssh-managed:{device_id}");
        tx.execute(
            "INSERT INTO device_credentials(device_id, token_hash, pending_hash, rotated_at)
             VALUES (?1, ?2, NULL, ?3)",
            params![device_id, cred_marker, now],
        )
        .map_err(DbError::Sqlite)?;
        tx.execute(
            "INSERT INTO device_ssh_credentials(
                device_id, host, port, username, auth_kind, secret_ciphertext, host_agent_id, enabled, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8)",
            params![
                device_id,
                host,
                input.port as i64,
                username,
                auth_kind,
                sealed,
                if host_agent_id.is_empty() { None } else { Some(host_agent_id) },
                now
            ],
        )
        .map_err(DbError::Sqlite)?;
        crate::workbench::events::record_change_in_tx(tx, &device_id).map_err(DbError::Sqlite)?;
        Ok(())
    })
    .await??;

    Ok(CreateSshResultDto {
        device_id: dev_ret,
        name: name_ret,
        conn_state: "offline".into(),
        os_version: "Linux (SSH)".into(),
        arch: "amd64".into(),
    })
}

pub async fn get_ssh_status(main: &SqliteStore, device_id: &str) -> Result<SshStatusDto, SshError> {
    let dev = device_id.to_owned();
    let row = main
        .read(move |conn| {
            conn.query_row(
                "SELECT s.host, s.port, s.username, s.auth_kind, COALESCE(s.host_agent_id, ''),
                        COALESCE(h.name, ''),
                        COALESCE(s.host_key_fp, ''), s.enabled, COALESCE(s.last_error, ''),
                        s.keep_connected, s.retry_count, s.retry_at, s.sftp_available
                 FROM device_ssh_credentials s
                 LEFT JOIN devices h ON h.id = s.host_agent_id
                 WHERE s.device_id = ?1",
                params![dev],
                |r| {
                    Ok(SshStatusDto {
                        configured: true,
                        host: r.get(0)?,
                        port: r.get::<_, i64>(1)? as u16,
                        username: r.get(2)?,
                        auth_kind: r.get(3)?,
                        host_agent_id: r.get(4)?,
                        host_agent_name: r.get(5)?,
                        host_key_fp: r.get(6)?,
                        phase: None,
                        pending_host_key: None,
                        enabled: r.get::<_, i64>(7)? != 0,
                        last_error: r.get(8)?,
                        keep_connected: r.get(9)?,
                        retry_count: r.get(10)?,
                        retry_at: r.get(11)?,
                        sftp_available: r.get(12)?,
                    })
                },
            )
            .optional()
        })
        .await?;
    row.ok_or(SshError::NotFound)
}

/// 幂等断开 SSH 受管设备：将其标记为离线与禁用状态，并记录审计日志与浏览器变更事件。
pub async fn disconnect_ssh_device(
    main: &SqliteStore,
    device_id: &str,
    user_id: i64,
) -> Result<bool, SshError> {
    persist_ssh_disconnect(main, device_id, Some(user_id)).await
}

pub(super) async fn persist_ssh_disconnect(
    main: &SqliteStore,
    device_id: &str,
    actor: Option<i64>,
) -> Result<bool, SshError> {
    let dev = device_id.to_owned();
    let detail = if actor.is_some() {
        "{}"
    } else {
        r#"{"reason":"idle_timeout"}"#
    };
    let now = now_unix_ms();
    let changed = main
        .write(move |tx| {
            let n = tx.execute(
                "UPDATE device_ssh_credentials SET enabled = 0, keep_connected=0,retry_at=0,retry_count=0,sftp_available=NULL,last_error = '', updated_at = ?1 WHERE device_id = ?2",
                params![now, dev],
            )?;
            if n == 0 {
                return Ok(false);
            }
            tx.execute(
                "UPDATE devices SET conn_state = 'offline' WHERE id = ?1",
                params![dev],
            )?;
            tx.execute(
                "INSERT INTO audit_logs(user_id, device_id, action, detail_json, created_at)
                 VALUES (?1, ?2, 'ssh.disconnect', ?3, ?4)",
                params![actor, dev, detail, now],
            )?;
            crate::workbench::events::record_change_in_tx(tx, &dev)?;
            Ok(true)
        })
        .await?;
    Ok(changed)
}
