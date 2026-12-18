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

#[derive(Debug, Clone, Serialize)]
pub struct SshStatusDto {
    pub configured: bool,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth_kind: String,
    pub host_agent_id: String,
    pub host_key_fp: String,
    pub enabled: bool,
    pub last_error: String,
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

    main.write(move |tx| {
        tx.execute(
            "INSERT INTO devices(
                id, name, platform, arch, os_version, group_name,
                conn_state, helper_state, desktop_state, last_seen_at, is_demo
             ) VALUES (?1, ?2, 'linux', 'amd64', 'Linux (SSH)', ?3, 'offline', 'none', 'headless', ?4, 0)",
            params![device_id, name, group_name, now],
        )?;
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
        )?;
        Ok(())
    })
    .await?;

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
                "SELECT host, port, username, auth_kind, COALESCE(host_agent_id, ''),
                        COALESCE(host_key_fp, ''), enabled, COALESCE(last_error, '')
                 FROM device_ssh_credentials WHERE device_id = ?1",
                params![dev],
                |r| {
                    Ok(SshStatusDto {
                        configured: true,
                        host: r.get(0)?,
                        port: r.get::<_, i64>(1)? as u16,
                        username: r.get(2)?,
                        auth_kind: r.get(3)?,
                        host_agent_id: r.get(4)?,
                        host_key_fp: r.get(5)?,
                        enabled: r.get::<_, i64>(6)? != 0,
                        last_error: r.get(7)?,
                    })
                },
            )
            .optional()
        })
        .await?;
    row.ok_or(SshError::NotFound)
}
