//! Device lifecycle operations: rename, revoke, restore, delete (with cross-DB purge queue),
//! connection history, and remote maintenance operation queueing.

use gh_protocol::{new_id, now_unix_ms, supports_core_update, supports_uninstall, Platform};
use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use thiserror::Error;

use crate::db::{DbError, SqliteStore};
use crate::probe::retention::enqueue_device_purge_in_tx;

#[derive(Debug, Error)]
pub enum DeviceOpError {
    #[error("设备不存在。")]
    NotFound,
    #[error("设备当前在线，请先断开或吊销后再删除。")]
    DeviceOnline,
    #[error("操作参数无效：{0}")]
    Invalid(&'static str),
    #[error("数据库错误：{0}")]
    Db(#[from] DbError),
}

#[derive(Debug, Clone, Serialize)]
pub struct ConnectionHistoryDto {
    pub version: String,
    pub revoked: bool,
    pub can_uninstall: bool,
    pub can_update: bool,
    pub sessions: Vec<DeviceSessionDto>,
    pub operations: Vec<DeviceOperationDto>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceSessionDto {
    pub generation: i64,
    pub connected_at: i64,
    pub disconnected_at: Option<i64>,
    pub reason: Option<String>,
    pub remote_ip: String,
    pub agent_ver: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceOperationDto {
    pub id: String,
    pub kind: String,
    pub state: String,
    pub detail: String,
    pub created_at: i64,
    pub finished_at: Option<i64>,
    pub log_available: bool,
}

pub async fn rename_device(
    main: &SqliteStore,
    device_id: &str,
    user_id: i64,
    raw_name: &str,
) -> Result<String, DeviceOpError> {
    let name = raw_name.trim().to_owned();
    let chars = name.chars().count();
    if chars == 0 || chars > 80 {
        return Err(DeviceOpError::Invalid("设备名称须为 1–80 个字符"));
    }
    let dev = device_id.to_owned();
    let name_ret = name.clone();
    let now = now_unix_ms();

    let updated = main
        .write(move |tx| {
            let n = tx.execute(
                "UPDATE devices SET name = ?1, name_customized = 1 WHERE id = ?2",
                params![name, dev],
            )?;
            if n > 0 {
                let detail = serde_json::json!({ "name": name }).to_string();
                tx.execute(
                    "INSERT INTO audit_logs(user_id, device_id, action, detail_json, created_at)
                     VALUES (?1, ?2, 'device.rename', ?3, ?4)",
                    params![user_id, dev, detail, now],
                )?;
            }
            Ok(n)
        })
        .await?;

    if updated == 0 {
        return Err(DeviceOpError::NotFound);
    }
    Ok(name_ret)
}

pub async fn revoke_device(
    main: &SqliteStore,
    device_id: &str,
    user_id: i64,
) -> Result<(), DeviceOpError> {
    let dev = device_id.to_owned();
    let now = now_unix_ms();
    let changed = main
        .write(move |tx| {
            let n = tx.execute(
                "UPDATE device_credentials SET revoked_at = ?1 WHERE device_id = ?2 AND revoked_at IS NULL",
                params![now, dev],
            )?;
            if n > 0 {
                // 在同一主库事务中同步关闭探针开关、提升 revision、离线设备并写审计日志（T3 修复）。
                tx.execute(
                    "UPDATE devices SET conn_state = 'offline', conn_gen = conn_gen + 1 WHERE id = ?1",
                    params![dev],
                )?;
                tx.execute(
                    "UPDATE device_probe_config
                     SET enabled = 0, host_enabled = 0, revision = revision + 1, updated_at = ?1
                     WHERE device_id = ?2 AND (enabled = 1 OR host_enabled = 1)",
                    params![now, dev],
                )?;
                tx.execute(
                    "INSERT INTO audit_logs(user_id, device_id, action, created_at)
                     VALUES (?1, ?2, 'device.revoke', ?3)",
                    params![user_id, dev, now],
                )?;
            }
            Ok(n)
        })
        .await?;

    if changed == 0 {
        return Err(DeviceOpError::NotFound);
    }
    Ok(())
}

pub async fn restore_device(
    main: &SqliteStore,
    device_id: &str,
    user_id: i64,
) -> Result<(), DeviceOpError> {
    let dev = device_id.to_owned();
    let now = now_unix_ms();
    let changed = main
        .write(move |tx| {
            let n = tx.execute(
                "UPDATE device_credentials SET revoked_at = NULL WHERE device_id = ?1 AND revoked_at IS NOT NULL",
                params![dev],
            )?;
            if n > 0 {
                tx.execute(
                    "INSERT INTO audit_logs(user_id, device_id, action, created_at)
                     VALUES (?1, ?2, 'device.restore', ?3)",
                    params![user_id, dev, now],
                )?;
            }
            Ok(n)
        })
        .await?;
    if changed == 0 {
        return Err(DeviceOpError::NotFound);
    }
    Ok(())
}

/// Delete an offline device and atomically enqueue it into `probe_purge_queue` for cross-DB cleanup.
pub async fn delete_device(
    main: &SqliteStore,
    device_id: &str,
    user_id: i64,
) -> Result<(), DeviceOpError> {
    let dev = device_id.to_owned();
    let now = now_unix_ms();

    let res = main
        .write_result(move |tx| -> Result<(), DeviceOpError> {
            let state: Option<String> = tx
                .query_row(
                    "SELECT conn_state FROM devices WHERE id = ?1",
                    params![dev],
                    |r| r.get(0),
                )
                .optional()
                .map_err(DbError::Sqlite)?;
            let Some(conn_state) = state else {
                return Err(DeviceOpError::NotFound);
            };
            if conn_state == "online" {
                return Err(DeviceOpError::DeviceOnline);
            }
            // Enqueue cross-DB metrics cleanup in the same transaction before deleting the device.
            enqueue_device_purge_in_tx(tx, &dev, now).map_err(DbError::Sqlite)?;
            tx.execute("DELETE FROM devices WHERE id = ?1", params![dev])
                .map_err(DbError::Sqlite)?;
            let detail = serde_json::json!({ "deleted_device_id": dev }).to_string();
            tx.execute(
                "INSERT INTO audit_logs(user_id, action, detail_json, created_at)
                 VALUES (?1, 'device.delete', ?2, ?3)",
                params![user_id, detail, now],
            )
            .map_err(DbError::Sqlite)?;
            Ok(())
        })
        .await?;
    res
}

pub async fn get_connection_history(
    main: &SqliteStore,
    device_id: &str,
) -> Result<ConnectionHistoryDto, DeviceOpError> {
    let dev = device_id.to_owned();
    let out = main
        .read(move |conn| {
            let info: Option<(String, String, String, bool)> = conn
                .query_row(
                    "SELECT d.platform, COALESCE(d.agent_ver, ''), COALESCE(d.caps_hash, ''),
                            EXISTS(SELECT 1 FROM device_credentials c WHERE c.device_id = d.id AND c.revoked_at IS NOT NULL)
                     FROM devices d WHERE d.id = ?1",
                    params![dev],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? != 0)),
                )
                .optional()?;
            let Some((platform_s, version, caps_hash, revoked)) = info else {
                return Ok(None);
            };
            let platform = match platform_s.as_str() {
                "windows" => Platform::Windows,
                "android" => Platform::Android,
                "linux" => Platform::Linux,
                _ => Platform::Unknown,
            };

            let mut s_stmt = conn.prepare(
                "SELECT conn_gen, connected_at, disconnected_at, reason, remote_ip, agent_ver
                 FROM device_sessions WHERE device_id = ?1 ORDER BY conn_gen DESC LIMIT 20",
            )?;
            let sessions = s_stmt
                .query_map(params![dev], |r| {
                    Ok(DeviceSessionDto {
                        generation: r.get(0)?,
                        connected_at: r.get(1)?,
                        disconnected_at: r.get(2)?,
                        reason: r.get(3)?,
                        remote_ip: r.get(4)?,
                        agent_ver: r.get(5)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;

            let mut o_stmt = conn.prepare(
                "SELECT id, kind, state, detail, created_at, finished_at, uploaded_at
                 FROM device_operations WHERE device_id = ?1 ORDER BY created_at DESC LIMIT 20",
            )?;
            let operations = o_stmt
                .query_map(params![dev], |r| {
                    let uploaded_at: Option<i64> = r.get(6)?;
                    Ok(DeviceOperationDto {
                        id: r.get(0)?,
                        kind: r.get(1)?,
                        state: r.get(2)?,
                        detail: r.get(3)?,
                        created_at: r.get(4)?,
                        finished_at: r.get(5)?,
                        log_available: uploaded_at.is_some(),
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;

            Ok(Some(ConnectionHistoryDto {
                version,
                revoked,
                can_uninstall: supports_uninstall(&caps_hash),
                can_update: supports_core_update(&platform, &caps_hash),
                sessions,
                operations,
            }))
        })
        .await?;

    out.ok_or(DeviceOpError::NotFound)
}

pub async fn queue_operation(
    main: &SqliteStore,
    device_id: &str,
    user_id: i64,
    kind: &str,
) -> Result<String, DeviceOpError> {
    let valid = matches!(
        kind,
        "log.collect"
            | "agent.restart"
            | "helper.restart"
            | "agent.update"
            | "agent.rollback"
            | "agent.uninstall"
            | "android.apk_update"
            | "device.reboot"
            | "device.wake"
            | "device.screen_off"
    );
    if !valid {
        return Err(DeviceOpError::Invalid("不支持的运维操作类型"));
    }
    // 对齐旧版 Go 契约：使用纯 26 字符 ULID 作为运维操作 ID。
    let op_id = new_id();
    let op_ret = op_id.clone();
    let dev = device_id.to_owned();
    let kind_owned = kind.to_owned();
    let now = now_unix_ms();

    main.write(move |tx| {
        tx.execute(
            "INSERT INTO device_operations(id, device_id, kind, state, detail, created_at)
             VALUES (?1, ?2, ?3, 'queued', '', ?4)",
            params![op_id, dev, kind_owned, now],
        )?;
        let detail = serde_json::json!({ "operation_id": op_id, "kind": kind_owned }).to_string();
        tx.execute(
            "INSERT INTO audit_logs(user_id, device_id, action, detail_json, created_at)
             VALUES (?1, ?2, 'device.operation', ?3, ?4)",
            params![user_id, dev, detail, now],
        )?;
        Ok(())
    })
    .await?;

    Ok(op_ret)
}
