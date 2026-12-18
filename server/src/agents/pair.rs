//! Agent enrollment (`POST /api/agent/pair`) and pairing key inspection/rotation.

use gh_protocol::{new_id, now_unix_ms, token_hash, Enrollment, EnrollmentResult};
use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use thiserror::Error;

use crate::auth::AgentKeys;
use crate::db::{DbError, SqliteStore};

#[derive(Debug, Error)]
pub enum PairError {
    #[error("接入密钥无效。")]
    InvalidKey,
    #[error("配对参数无效：{0}")]
    InvalidInput(&'static str),
    #[error("设备凭证已吊销，请先在控制端恢复接入。")]
    Revoked,
    #[error("数据库错误：{0}")]
    Db(#[from] DbError),
}

#[derive(Debug, Clone, Serialize)]
pub struct PairingInfoDto {
    pub server: String,
    pub key: String,
    pub fingerprint: String,
    pub managed_by_env: bool,
    pub qr_png: String,
    pub windows_install_command: String,
    pub linux_install_command: String,
}

pub fn build_pairing_info(keys: &AgentKeys, origin: &str, fingerprint: &str) -> PairingInfoDto {
    let key = keys.node_key();
    let secure = origin.starts_with("https://");
    let windows_install_command = if secure {
        format!(
            "irm '{origin}/api/agent/install/windows/install.ps1' | iex; Install-GhostHand -Server '{origin}' -Key '{key}'"
        )
    } else {
        String::new()
    };
    let linux_install_command = if secure {
        format!(
            "curl -fsSL '{origin}/api/agent/install/linux/install.sh' | sh -s -- --server '{origin}' --key '{key}'"
        )
    } else {
        String::new()
    };
    PairingInfoDto {
        server: origin.to_owned(),
        key,
        fingerprint: fingerprint.to_owned(),
        managed_by_env: keys.node_key_managed_by_env(),
        qr_png: String::new(),
        windows_install_command,
        linux_install_command,
    }
}

/// Enroll or re-pair a real Agent device using the fixed node key (`POST /api/agent/pair`).
pub async fn redeem_pairing(
    main: &SqliteStore,
    keys: &AgentKeys,
    input: Enrollment,
) -> Result<EnrollmentResult, PairError> {
    if !keys.verify_node_key(input.key.trim()) {
        return Err(PairError::InvalidKey);
    }
    let machine_id = input.machine_id.trim().to_owned();
    let name = input.name.trim().to_owned();
    if machine_id.is_empty() || machine_id.len() > 128 {
        return Err(PairError::InvalidInput("machine_id"));
    }
    if name.is_empty() || name.chars().count() > 80 {
        return Err(PairError::InvalidInput("name"));
    }
    let hashed_token = token_hash(&input.token).map_err(|_| PairError::InvalidInput("token"))?;
    let platform = input.platform.as_str().to_owned();
    let arch = input.arch.trim().to_owned();
    let os_version = input.os_version.trim().to_owned();
    let group_name = input.group.trim().to_owned();
    let now = now_unix_ms();

    let res = main
        .write_result(move |tx| -> Result<String, PairError> {
            let existing: Option<(String, Option<i64>)> = tx
                .query_row(
                    "SELECT d.id, c.revoked_at
                     FROM devices d
                     LEFT JOIN device_credentials c ON c.device_id = d.id
                     WHERE d.machine_id = ?1",
                    params![machine_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(DbError::Sqlite)?;

            if let Some((dev_id, revoked_at)) = existing {
                if revoked_at.is_some() {
                    return Err(PairError::Revoked);
                }
                tx.execute(
                    "INSERT INTO device_credentials(device_id, token_hash, pending_hash, rotated_at)
                     VALUES (?1, ?2, NULL, ?3)
                     ON CONFLICT(device_id) DO UPDATE SET
                        token_hash = excluded.token_hash,
                        pending_hash = NULL,
                        rotated_at = excluded.rotated_at",
                    params![dev_id, hashed_token, now],
                )
                .map_err(DbError::Sqlite)?;
                tx.execute(
                    "UPDATE devices SET platform = ?1, arch = ?2, os_version = ?3, last_seen_at = ?4 WHERE id = ?5",
                    params![platform, arch, os_version, now, dev_id],
                )
                .map_err(DbError::Sqlite)?;
                return Ok(dev_id);
            }

            let device_id = format!("dev_{}", new_id());
            tx.execute(
                "INSERT INTO devices(
                    id, name, platform, arch, os_version, group_name,
                    conn_state, helper_state, desktop_state, last_seen_at, is_demo, machine_id
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'offline', 'none', 'headless', ?7, 0, ?8)",
                params![device_id, name, platform, arch, os_version, group_name, now, machine_id],
            )
            .map_err(DbError::Sqlite)?;

            tx.execute(
                "INSERT INTO device_credentials(device_id, token_hash, pending_hash, rotated_at)
                 VALUES (?1, ?2, NULL, ?3)",
                params![device_id, hashed_token, now],
            )
            .map_err(DbError::Sqlite)?;

            Ok(device_id)
        })
        .await?;

    let device_id = res?;
    Ok(EnrollmentResult {
        device_id,
        update_key: keys.update_public_key_b64(),
    })
}
