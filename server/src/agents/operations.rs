//! Device lifecycle operations: rename, revoke, restore, delete (with cross-DB purge queue),
//! connection history, and remote maintenance operation queueing.

use std::fs;
use std::path::PathBuf;

use gh_protocol::{
    new_id, now_unix_ms, sha256_hex, supports_core_update, supports_uninstall, MessageType,
    Operation, Platform, Release, MAX_CORE_UPDATE_SIZE,
};
use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use thiserror::Error;

use crate::agents::outbox::enqueue_outbox_in_tx;
use crate::agents::release::sign_release;
use crate::auth::AgentKeys;
use crate::db::{DbError, SqliteStore};
use crate::probe::retention::enqueue_device_purge_in_tx;

/// 复用协议层统一定义的 Core 与 Android APK 热更新组件标识（避免多处漂移）。
pub use gh_protocol::{ANDROID_APK_UPDATE_COMPONENT, CORE_UPDATE_COMPONENT};

#[derive(Debug, Error)]
pub enum DeviceOpError {
    #[error("设备不存在。")]
    NotFound,
    #[error("设备当前在线，请先断开或吊销后再删除。")]
    DeviceOnline,
    #[error("存在冲突的排队运维操作，请等待当前操作完成。")]
    Conflict,
    #[error("操作参数或设备能力不满足要求：{0}")]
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
                "UPDATE device_credentials SET revoked_at = ?1, pending_hash = NULL WHERE device_id = ?2 AND revoked_at IS NULL",
                params![now, dev],
            )?;
            if n > 0 {
                crate::fleet::retire_host_devices(tx, &dev, now)?;
                crate::workbench::tasks::retire_device_tasks(tx, &dev, now)?;
                tx.execute("UPDATE device_sessions SET disconnected_at=?1, reason='revoked'
                            WHERE device_id=?2 AND disconnected_at IS NULL", params![now, dev])?;
                tx.execute("UPDATE device_ssh_credentials SET enabled=0,keep_connected=0,retry_at=0,retry_count=0,sftp_available=NULL
                            WHERE device_id=?1 OR host_agent_id=?1", [&dev])?;
                crate::music::MusicRequestService::interrupt_in_tx(tx, Some(&dev), now)?;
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
                    "UPDATE device_operations
                     SET state = 'failed', detail = '设备凭证已吊销', finished_at = ?1,
                         ticket_hash = NULL, ticket_expiry = NULL
                     WHERE device_id = ?2 AND state = 'queued'",
                    params![now, dev],
                )?;
                tx.execute(
                    "INSERT INTO audit_logs(user_id, device_id, action, created_at)
                     VALUES (?1, ?2, 'device.revoke', ?3)",
                    params![user_id, dev, now],
                )?;
                crate::workbench::events::record_change_in_tx(tx, &dev)?;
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
                crate::workbench::events::record_change_in_tx(tx, &dev)?;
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
            crate::workbench::tasks::cancel_device_confirmations(tx, &dev, now).map_err(DbError::Sqlite)?;
            crate::fleet::retire_host_devices(tx, &dev, now).map_err(DbError::Sqlite)?;
            tx.execute("UPDATE device_ssh_credentials SET keep_connected=0,retry_at=0,retry_count=0,sftp_available=NULL
                        WHERE host_agent_id=?1", [&dev]).map_err(DbError::Sqlite)?;
            // Enqueue cross-DB metrics cleanup in the same transaction before deleting the device.
            enqueue_device_purge_in_tx(tx, &dev, now).map_err(DbError::Sqlite)?;
            crate::workbench::attachments::queue_device(tx,&dev).map_err(DbError::Sqlite)?;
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

/// 清除指定设备已结束的远程运维操作记录，并删除对应的本地诊断日志文件（保留进行中的操作）。
pub async fn clear_device_operations(
    main: &SqliteStore,
    keys: &AgentKeys,
    device_id: &str,
    user_id: i64,
) -> Result<usize, DeviceOpError> {
    let dev = device_id.to_owned();
    let now = now_unix_ms();

    let (deleted, log_ids) = main
        .write_result(move |tx| -> Result<(usize, Vec<String>), DeviceOpError> {
            let exists: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM devices WHERE id = ?1 AND is_demo = 0)",
                    params![dev],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(DbError::Sqlite)?
                != 0;
            if !exists {
                return Err(DeviceOpError::NotFound);
            }

            let mut stmt = tx
                .prepare(
                    "SELECT id FROM device_operations
                     WHERE device_id = ?1
                       AND state NOT IN ('queued', 'accepted', 'running')
                       AND uploaded_at IS NOT NULL",
                )
                .map_err(DbError::Sqlite)?;
            let ids = stmt
                .query_map(params![dev], |r| r.get::<_, String>(0))
                .map_err(DbError::Sqlite)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(DbError::Sqlite)?;
            drop(stmt);

            let count = tx
                .execute(
                    "DELETE FROM device_operations
                     WHERE device_id = ?1
                       AND state NOT IN ('queued', 'accepted', 'running')",
                    params![dev],
                )
                .map_err(DbError::Sqlite)?;

            if count > 0 {
                let detail = serde_json::json!({ "deleted": count }).to_string();
                tx.execute(
                    "INSERT INTO audit_logs(user_id, device_id, action, detail_json, created_at)
                     VALUES (?1, ?2, 'device.operations.clear', ?3, ?4)",
                    params![user_id, dev, detail, now],
                )
                .map_err(DbError::Sqlite)?;
                crate::workbench::events::record_change_in_tx(tx, &dev)
                    .map_err(DbError::Sqlite)?;
            }
            Ok((count, ids))
        })
        .await??;

    let logs_dir = keys.logs_dir();
    for op_id in log_ids {
        if !op_id.is_empty()
            && op_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            let _ = fs::remove_file(logs_dir.join(format!("{op_id}.jsonl.gz")));
        }
    }

    Ok(deleted)
}

/// 为指定设备排队运维或热更新操作：完成安装包暂存与 Ed25519 签名、写入 `agent_releases`、`device_operations` 与 `outbox`。
pub async fn queue_operation(
    main: &SqliteStore,
    keys: &AgentKeys,
    device_id: &str,
    user_id: i64,
    kind: &str,
    raw_hours: i32,
) -> Result<String, DeviceOpError> {
    let msg_type = match kind {
        "log.collect" => MessageType::LogCollect,
        "agent.restart" => MessageType::AgentRestart,
        "helper.restart" => MessageType::HelperRestart,
        "agent.update" => MessageType::AgentUpdate,
        "agent.rollback" => MessageType::AgentRollback,
        "agent.uninstall" => MessageType::AgentUninstall,
        "android.apk_update" => MessageType::AndroidApkUpdate,
        "device.reboot" => MessageType::DeviceReboot,
        "device.wake" => MessageType::DeviceWake,
        "device.screen_off" => MessageType::DeviceScreenOff,
        _ => return Err(DeviceOpError::Invalid("不支持的运维操作类型")),
    };
    let hours = if msg_type == MessageType::LogCollect {
        if !(1..=168).contains(&raw_hours) {
            return Err(DeviceOpError::Invalid("日志收集时间范围须为 1–168 小时"));
        }
        raw_hours
    } else if raw_hours != 0 {
        return Err(DeviceOpError::Invalid("该操作不接受 hours 参数"));
    } else {
        0
    };

    // 读取设备平台、架构、能力哈希与在线态以做前置校验与更新包准备。
    let dev_check = device_id.to_owned();
    let dev_info: Option<(String, String, String, String, i64)> = main
        .read(move |conn| {
            conn.query_row(
                "SELECT d.platform, d.arch, COALESCE(d.caps_hash, ''), d.conn_state, d.conn_gen
                 FROM devices d
                 JOIN device_credentials c ON c.device_id = d.id
                 WHERE d.id = ?1 AND d.is_demo=0 AND c.revoked_at IS NULL",
                params![dev_check],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()
        })
        .await?;
    let Some((platform_s, arch, caps_hash, conn_state, generation)) = dev_info else {
        return Err(DeviceOpError::NotFound);
    };
    let platform = match platform_s.as_str() {
        "windows" => Platform::Windows,
        "android" => Platform::Android,
        "linux" => Platform::Linux,
        _ => Platform::Unknown,
    };

    // 校验平台与能力约束（对齐旧版 Go `operations.go` 与 `core_update.go`）。
    match msg_type {
        MessageType::HelperRestart if !matches!(platform, Platform::Windows | Platform::Android) => {
            return Err(DeviceOpError::Invalid("当前平台不支持重启辅助进程"));
        }
        MessageType::AgentRollback if platform != Platform::Windows => {
            return Err(DeviceOpError::Invalid("仅 Windows 节点支持回滚"));
        }
        MessageType::DeviceReboot | MessageType::DeviceWake | MessageType::DeviceScreenOff
            if platform != Platform::Android =>
        {
            return Err(DeviceOpError::Invalid("仅 Android 节点支持该电源指令"));
        }
        MessageType::AgentUninstall
            if !matches!(platform, Platform::Windows | Platform::Linux | Platform::Android)
                || !supports_uninstall(&caps_hash) =>
        {
            return Err(DeviceOpError::Invalid("该设备不支持远程卸载"));
        }
        MessageType::AgentUpdate | MessageType::AndroidApkUpdate => {
            if !supports_core_update(&platform, &caps_hash) {
                return Err(DeviceOpError::Invalid("该设备当前版本不支持远程 Core 更新"));
            }
            if conn_state != "online" {
                return Err(DeviceOpError::Invalid("节点必须在线才能发起远程更新"));
            }
            if msg_type == MessageType::AndroidApkUpdate
                && (platform != Platform::Android || arch != "arm64")
            {
                return Err(DeviceOpError::Invalid("仅 Android arm64 节点支持 APK 远程更新"));
            }
        }
        _ => {}
    }

    // 远程更新操作：从隔离安装目录读取安装包、计算 SHA-256、写入 `core-updates/{sha256}` 并使用 Ed25519 签名。
    let staged_release: Option<Release> = match msg_type {
        MessageType::AgentUpdate => {
            let src_path = match platform {
                Platform::Windows => keys.windows_install_dir().join("ghosthand-core.exe"),
                Platform::Linux => keys.linux_install_dir().join("ghosthand-core"),
                Platform::Android => keys.android_install_dir().join("ghosthand-core"),
                Platform::Unknown => {
                    return Err(DeviceOpError::Invalid("不支持的更新目标平台"));
                }
            };
            Some(stage_signed_release(
                keys,
                &src_path,
                platform.clone(),
                &arch,
                CORE_UPDATE_COMPONENT,
            )?)
        }
        MessageType::AndroidApkUpdate => {
            let src_path = keys.android_install_dir().join("GhostHand.apk");
            Some(stage_signed_release(
                keys,
                &src_path,
                Platform::Android,
                "arm64",
                ANDROID_APK_UPDATE_COMPONENT,
            )?)
        }
        _ => None,
    };

    // 对齐旧版 Go 契约：使用纯 26 字符 ULID 作为运维操作 ID，并在同一事务写入 `agent_releases`、`outbox`、`device_operations`、`audit_logs` 与 `browser_events`。
    let op_id = new_id();
    let op_ret = op_id.clone();
    let dev = device_id.to_owned();
    let kind_owned = kind.to_owned();
    let now = now_unix_ms();

    let res = main
        .write_result(move |tx| -> Result<String, DeviceOpError> {
            // Package preparation can race credential revocation or a new connection.
            let eligible = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM devices d JOIN device_credentials c ON c.device_id=d.id
                 WHERE d.id=?1 AND d.is_demo=0 AND c.revoked_at IS NULL AND d.conn_gen=?2
                   AND d.platform=?3 AND d.arch=?4 AND COALESCE(d.caps_hash,'')=?5
                   AND (?6=0 OR d.conn_state='online'))",
                params![dev,generation,platform_s,arch,caps_hash,staged_release.is_some()],
                |r| r.get::<_,bool>(0),
            ).map_err(DbError::Sqlite)?;
            if !eligible { return Err(DeviceOpError::Invalid("设备连接、授权或能力已变更，请刷新后重试")); }
            let busy: bool = tx
                .query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM device_operations
                        WHERE device_id = ?1 AND state = 'queued'
                          AND (
                              kind IN (?2, 'agent.uninstall')
                              OR ?2 = 'agent.uninstall'
                              OR (
                                  kind IN ('agent.update','android.apk_update','agent.rollback','agent.restart','device.reboot')
                                  AND ?2 IN ('agent.update','android.apk_update','agent.rollback','agent.restart','device.reboot')
                              )
                          )
                     )",
                    params![dev, kind_owned],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(DbError::Sqlite)?
                != 0;
            if busy {
                return Err(DeviceOpError::Conflict);
            }

            let mut final_release = staged_release;
            if let Some(ref mut rel) = final_release {
                tx.execute(
                    "INSERT INTO agent_releases(id, version, platform, arch, component, size, sha256, signature, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                     ON CONFLICT(platform, arch, component, version) DO NOTHING",
                    params![
                        rel.id,
                        rel.version,
                        rel.platform.as_str(),
                        rel.arch,
                        rel.component,
                        rel.size,
                        rel.sha256,
                        rel.signature,
                        now,
                    ],
                )
                .map_err(DbError::Sqlite)?;
                let (canonical_id, canonical_sig): (String, String) = tx
                    .query_row(
                        "SELECT id, signature FROM agent_releases
                         WHERE platform = ?1 AND arch = ?2 AND component = ?3 AND version = ?4
                           AND sha256 = ?5 AND size = ?6",
                        params![rel.platform.as_str(), rel.arch, rel.component, rel.version, rel.sha256, rel.size],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .map_err(DbError::Sqlite)?;
                rel.id = canonical_id;
                rel.signature = canonical_sig;
            }

            let release_id = final_release.as_ref().map(|r| r.id.clone());
            let wire_op = Operation {
                id: op_id.clone(),
                hours,
                release: final_release.clone(),
            };
            enqueue_outbox_in_tx(tx, &dev, msg_type, &wire_op).map_err(DbError::Sqlite)?;

            tx.execute(
                "INSERT INTO device_operations(id, device_id, kind, state, detail, release_id, created_at)
                 VALUES (?1, ?2, ?3, 'queued', '', ?4, ?5)",
                params![op_id, dev, kind_owned, release_id, now],
            )
            .map_err(DbError::Sqlite)?;

            let audit_detail = if let Some(ref rel) = final_release {
                serde_json::json!({
                    "operation_id": op_id,
                    "kind": kind_owned,
                    "release_id": rel.id,
                    "sha256": rel.sha256
                })
                .to_string()
            } else {
                serde_json::json!({
                    "operation_id": op_id,
                    "kind": kind_owned,
                    "hours": hours
                })
                .to_string()
            };
            tx.execute(
                "INSERT INTO audit_logs(user_id, device_id, action, detail_json, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![user_id, dev, kind_owned, audit_detail, now],
            )
            .map_err(DbError::Sqlite)?;
            crate::workbench::events::record_change_in_tx(tx, &dev)
                .map_err(DbError::Sqlite)?;
            Ok(op_ret)
        })
        .await?;

    res
}

/// 从隔离安装目录读取待下发更新文件，原子落盘至 `agents/core-updates/{sha256}` 并生成 Ed25519 签名清单。
fn stage_signed_release(
    keys: &AgentKeys,
    src_path: &PathBuf,
    platform: Platform,
    arch: &str,
    component: &str,
) -> Result<Release, DeviceOpError> {
    if src_path.ancestors().any(std::path::Path::is_symlink)
        || !fs::metadata(src_path).is_ok_and(|meta| meta.is_file() && meta.len() <= MAX_CORE_UPDATE_SIZE as u64) {
        return Err(DeviceOpError::Invalid("安装包路径、文件类型或大小无效"));
    }
    let bytes = fs::read(src_path).map_err(|_| {
        DeviceOpError::Invalid("请先在配对页上传对应平台的安装包（ghosthand-core 或 GhostHand.apk）")
    })?;
    if bytes.is_empty() || bytes.len() > MAX_CORE_UPDATE_SIZE {
        return Err(DeviceOpError::Invalid("安装包大小无效或超过 256 MiB 上限"));
    }
    let validator = match (&platform, component) {
        (Platform::Windows, _) => crate::agents::install_models::InstallFileValidator::WindowsAmd64Pe,
        (Platform::Linux, _) => crate::agents::install_models::InstallFileValidator::LinuxElf64Any,
        (Platform::Android, "android-apk") => {
            crate::agents::install_models::InstallFileValidator::AndroidApk
        }
        (Platform::Android, _) => {
            crate::agents::install_models::InstallFileValidator::AndroidElf64Arm64
        }
        _ => return Err(DeviceOpError::Invalid("不支持的更新目标平台")),
    };
    if crate::agents::install::validate_installer_bytes(validator, &bytes).is_err() {
        return Err(DeviceOpError::Invalid(
            "更新包二进制格式校验失败，请重新上传合法平台安装包",
        ));
    }
    if platform == Platform::Linux && crate::agents::install::validate_linux_elf64(&bytes).ok() != Some(arch) {
        return Err(DeviceOpError::Invalid("Linux Core 安装包与节点 CPU 架构不匹配"));
    }
    let digest = sha256_hex(&bytes);
    let dest_dir = keys.core_updates_dir();
    fs::create_dir_all(&dest_dir).map_err(|_| DeviceOpError::Invalid("无法创建更新包暂存目录"))?;
    let dest = dest_dir.join(&digest);
    if dest.ancestors().any(std::path::Path::is_symlink) {
        return Err(DeviceOpError::Invalid("更新包缓存路径无效"));
    }
    if !dest.is_file() {
        let tmp = dest_dir.join(format!(".{digest}.{}.tmp", new_id()));
        fs::write(&tmp, &bytes).map_err(|_| DeviceOpError::Invalid("写入更新包缓存失败"))?;
        if fs::rename(&tmp, &dest).is_err() {
            let _ = fs::remove_file(&tmp);
            if !dest.is_file() {
                return Err(DeviceOpError::Invalid("原子发布更新包缓存失败"));
            }
        }
    }
    if !fs::metadata(&dest).is_ok_and(|meta| meta.len()==bytes.len() as u64)
        || !gh_protocol::file_sha256_hex(&dest).is_ok_and(|sha| sha==digest) {
        return Err(DeviceOpError::Invalid("更新包缓存校验失败，已停止签发"));
    }
    let mut release = Release {
        id: new_id(),
        version: digest.clone(),
        platform,
        arch: arch.to_owned(),
        component: component.to_owned(),
        size: bytes.len() as i64,
        sha256: digest,
        signature: String::new(),
    };
    sign_release(keys, &mut release);
    Ok(release)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::AgentKeys;
    use crate::db::DbStores;
    use tempfile::TempDir;

    /// 验证清除运维记录仅删除已结束的操作及其诊断日志，保留进行中的操作，并对不存在的设备返回 NotFound。
    #[tokio::test]
    async fn clear_device_operations_deletes_terminal_records_and_logs_only() {
        let dir = TempDir::new().unwrap();
        let stores = DbStores::open(dir.path()).unwrap();
        let keys = AgentKeys::load_or_create(dir.path(), None).unwrap();

        stores
            .main
            .write(|tx| {
                tx.execute(
                    "INSERT INTO users(id, username, password_hash, created_at)
                     VALUES (1, 'admin', 'hash', 1)",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO devices(id, name, platform, arch, os_version, group_name, conn_state, helper_state, desktop_state, last_seen_at, is_demo)
                     VALUES ('dev_ops_1', '测试节点', 'windows', 'amd64', 'Windows 11', '', 'offline', 'none', 'unlocked', 1000, 0)",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO device_operations(id, device_id, kind, state, detail, created_at, finished_at, uploaded_at)
                     VALUES
                       ('op_done_log', 'dev_ops_1', 'log.collect', 'succeeded', '', 1001, 1002, 1002),
                       ('op_unknown', 'dev_ops_1', 'agent.update', 'unknown', '待核实', 1003, 1004, NULL),
                       ('op_queued', 'dev_ops_1', 'log.collect', 'queued', '', 1005, NULL, 1006)",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();

        let logs_dir = keys.logs_dir();
        fs::create_dir_all(&logs_dir).unwrap();
        let done_log = logs_dir.join("op_done_log.jsonl.gz");
        let queued_log = logs_dir.join("op_queued.jsonl.gz");
        fs::write(&done_log, b"done").unwrap();
        fs::write(&queued_log, b"queued").unwrap();

        let deleted = clear_device_operations(&stores.main, &keys, "dev_ops_1", 1)
            .await
            .unwrap();
        assert_eq!(deleted, 2);
        assert!(!done_log.exists(), "已结束操作的诊断日志应被删除");
        assert!(queued_log.exists(), "进行中操作的诊断日志应被保留");

        let history = get_connection_history(&stores.main, "dev_ops_1")
            .await
            .unwrap();
        assert_eq!(history.operations.len(), 1);
        assert_eq!(history.operations[0].id, "op_queued");

        let missing = clear_device_operations(&stores.main, &keys, "dev_missing", 1).await;
        assert!(matches!(missing, Err(DeviceOpError::NotFound)));
    }
}
