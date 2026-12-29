//! Agent enrollment (`POST /api/agent/pair`) and pairing key inspection/rotation.

use base64::{engine::general_purpose::STANDARD, Engine};
use gh_protocol::{now_unix_ms, token_hash, Enrollment, EnrollmentResult};
use image::{codecs::png::PngEncoder, ImageEncoder, Luma};
use qrcode::{EcLevel, QrCode};
use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use thiserror::Error;

use crate::auth::AgentKeys;
use crate::db::{DbError, SqliteStore};

pub(crate) const CORE_UPDATE_RECONNECT: &str = "等待节点重新连接并核对 Core 摘要。";

#[derive(Debug, Error)]
pub enum PairError {
    #[error("接入密钥无效。")]
    InvalidKey,
    #[error("配对失败次数过多，请稍后再试。")]
    RateLimited,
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

// Match the Go controller and Android Pairing.scan. Never send the node key to a QR service.
fn android_pairing_qr(server: &str, key: &str, fingerprint: &str) -> Option<String> {
    let payload = serde_json::json!({
        "server": server,
        "key": key,
        "fingerprint": fingerprint,
    });
    let code = QrCode::with_error_correction_level(payload.to_string().as_bytes(), EcLevel::M).ok()?;
    let image = code.render::<Luma<u8>>().min_dimensions(384, 384).build();
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
        .write_image(&image, image.width(), image.height(), image::ExtendedColorType::L8)
        .ok()?;
    Some(STANDARD.encode(png))
}

pub fn build_pairing_info(keys: &AgentKeys, origin: &str, fingerprint: &str) -> PairingInfoDto {
    let key = keys.node_key();
    let secure = url::Url::parse(origin).is_ok_and(|url| {
        url.has_host() && url.username().is_empty() && url.password().is_none()
            && url.path() == "/" && url.query().is_none() && url.fragment().is_none()
            && (url.scheme() == "https" || (url.scheme() == "http"
                && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))))
    }) && !origin.contains(['\'', '\r', '\n']);
    let fp = if origin.starts_with("https://") { fingerprint.trim() } else { "" };
    let qr_png = if secure {
        android_pairing_qr(origin, &key, fp).unwrap_or_default()
    } else {
        String::new()
    };
    let windows_install_command = if secure {
        if fp.is_empty() {
            format!(
                "irm '{origin}/api/agent/install/windows/install.ps1' | iex; Install-GhostHand -Server '{origin}' -Key '{key}'"
            )
        } else {
            format!(
                "irm '{origin}/api/agent/install/windows/install.ps1' | iex; Install-GhostHand -Server '{origin}' -Key '{key}' -Fingerprint '{fp}'"
            )
        }
    } else {
        String::new()
    };
    let linux_install_command = if secure {
        // install_linux.sh reads positional arguments, including on older controllers.
        let quote = |value: &str| format!("'{}'", value.replace('\'', "'\\''"));
        let pin = if fp.is_empty() { String::new() } else { format!(" {}", quote(fp)) };
        format!(
            "curl -fsSL '{origin}/api/agent/install/linux/install.sh' | sh -s -- '{origin}' {}{pin}",
            quote(&key)
        )
    } else {
        String::new()
    };
    PairingInfoDto {
        server: origin.to_owned(),
        key,
        fingerprint: fp.to_owned(),
        managed_by_env: keys.node_key_managed_by_env(),
        qr_png,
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
    if machine_id.len() < 16 || machine_id.len() > 128 || !machine_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
        return Err(PairError::InvalidInput("machine_id"));
    }
    if name.is_empty() || name.chars().count() > 80 {
        return Err(PairError::InvalidInput("name"));
    }
    if input.group.trim().chars().count() > 80 || input.os_version.len() > 128 {
        return Err(PairError::InvalidInput("group_or_os_version"));
    }
    if !matches!(input.platform, gh_protocol::Platform::Windows | gh_protocol::Platform::Linux | gh_protocol::Platform::Android) {
        return Err(PairError::InvalidInput("platform"));
    }
    let hashed_token = token_hash(&input.token).map_err(|_| PairError::InvalidInput("token"))?;
    let derived_id = gh_protocol::Envelope::derive_device_id(&input.platform, &machine_id);
    let platform = input.platform.as_str().to_owned();
    let arch = input.arch.trim().to_ascii_lowercase();
    if arch != "amd64" && arch != "arm64" {
        return Err(PairError::InvalidInput("arch"));
    }
    let os_version = input.os_version.trim().to_owned();
    let group_name = input.group.trim().to_owned();
    let (init_helper_state, init_desktop_state) = if platform == "linux" {
        ("none", "headless")
    } else {
        ("unavailable", "no_session")
    };
    let now = now_unix_ms();

    let res = main
        .write_result(move |tx| -> Result<String, PairError> {
            let existing: Option<(String, Option<i64>, String, String, bool)> = tx
                .query_row(
                    "SELECT d.id, c.revoked_at, d.platform, d.machine_id,
                            d.is_demo OR EXISTS(SELECT 1 FROM device_ssh_credentials s WHERE s.device_id=d.id)
                     FROM devices d
                     LEFT JOIN device_credentials c ON c.device_id = d.id
                     WHERE d.id <> '__chat__' AND (d.machine_id = ?1 OR d.id = ?2)
                     LIMIT 1",
                    params![machine_id, derived_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()
                .map_err(DbError::Sqlite)?;

            if let Some((dev_id, revoked_at, stored_platform, stored_machine, virtual_device)) = existing {
                if virtual_device || stored_platform != platform ||
                    (!stored_machine.is_empty() && stored_machine != machine_id) {
                    return Err(PairError::InvalidInput("machine_id"));
                }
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
                    "UPDATE devices
                     SET name = CASE WHEN name_customized = 1 THEN name ELSE ?1 END,
                         arch = ?2,
                         os_version = ?3,
                         group_name = CASE WHEN ?4 <> '' THEN ?4 ELSE group_name END,
                         machine_id = CASE WHEN machine_id = '' THEN ?5 ELSE machine_id END,
                         conn_gen = conn_gen + 1, conn_state = 'offline',
                         last_seen_at = ?6
                     WHERE id = ?7",
                    params![name, arch, os_version, group_name, machine_id, now, dev_id],
                )
                .map_err(DbError::Sqlite)?;
                crate::music::MusicRequestService::interrupt_in_tx(tx, Some(&dev_id), now)
                    .map_err(DbError::Sqlite)?;
                crate::fleet::retire_host_devices(tx, &dev_id, now).map_err(DbError::Sqlite)?;
                crate::workbench::tasks::retire_device_tasks(tx, &dev_id, now).map_err(DbError::Sqlite)?;
                // Linux and Android re-enroll on restart. A lost staging receipt
                // must not discard the operation before Hello can match its digest.
                if platform == "linux" || platform == "android" {
                    tx.execute("UPDATE device_operations SET detail=?2
                        WHERE device_id=?1 AND state='queued' AND kind='agent.update'
                          AND detail='' AND release_id IS NOT NULL",
                        params![dev_id, CORE_UPDATE_RECONNECT]).map_err(DbError::Sqlite)?;
                }
                tx.execute("UPDATE device_operations SET state='unknown',finished_at=?1,
                    detail='设备已重新配对，旧操作未收到最终回执。',ticket_hash=NULL,ticket_expiry=NULL
                    WHERE device_id=?2 AND state='queued'
                      AND NOT (kind='agent.update' AND (detail LIKE 'stage=staged:%' OR detail=?3))
                      AND NOT (kind='agent.rollback' AND detail LIKE 'stage=rollback_requested:%')",
                    params![now,dev_id,CORE_UPDATE_RECONNECT]).map_err(DbError::Sqlite)?;
                tx.execute(
                    "UPDATE device_sessions SET disconnected_at=?1, reason='repaired'
                     WHERE device_id=?2 AND disconnected_at IS NULL", params![now, dev_id],
                ).map_err(DbError::Sqlite)?;
                tx.execute(
                    "INSERT INTO audit_logs(user_id, device_id, action, detail_json, created_at)
                     VALUES (NULL, ?1, 'device.rejoin', ?2, ?3)",
                    params![
                        dev_id,
                        serde_json::json!({"platform": platform, "arch": arch}).to_string(),
                        now
                    ],
                )
                .map_err(DbError::Sqlite)?;
                crate::workbench::events::record_change_in_tx(tx, &dev_id)
                    .map_err(DbError::Sqlite)?;
                return Ok(dev_id);
            }

            // 对齐 Go deriveDeviceID：使用纯 26 字符 ULID（禁止拼接 dev_ 前缀，兼容旧版 Go Core）。
            let device_id = derived_id;
            tx.execute(
                "INSERT INTO devices(
                    id, name, platform, arch, os_version, group_name,
                    conn_state, helper_state, desktop_state, last_seen_at, is_demo, machine_id
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'offline', ?7, ?8, ?9, 0, ?10)",
                params![
                    device_id,
                    name,
                    platform,
                    arch,
                    os_version,
                    group_name,
                    init_helper_state,
                    init_desktop_state,
                    now,
                    machine_id
                ],
            )
            .map_err(DbError::Sqlite)?;

            tx.execute(
                "INSERT INTO device_credentials(device_id, token_hash, pending_hash, rotated_at)
                 VALUES (?1, ?2, NULL, ?3)",
                params![device_id, hashed_token, now],
            )
            .map_err(DbError::Sqlite)?;
            tx.execute(
                "INSERT INTO audit_logs(user_id, device_id, action, detail_json, created_at)
                 VALUES (NULL, ?1, 'device.enroll', ?2, ?3)",
                params![
                    device_id,
                    serde_json::json!({"platform": platform, "arch": arch}).to_string(),
                    now
                ],
            )
            .map_err(DbError::Sqlite)?;
            crate::workbench::events::record_change_in_tx(tx, &device_id)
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
