//! Probe device-level configuration persistence (`device_probe_config`) with revision CAS and audit.

use gh_probe::{MAX_HOST_PERIOD_MS, MIN_HOST_PERIOD_MS};
use gh_protocol::now_unix_ms;
use rusqlite::{params, OptionalExtension};
use thiserror::Error;

use crate::db::{DbError, SqliteStore};

#[derive(Debug, Error)]
pub enum ProbeConfigError {
    #[error("配置版本冲突（409），请刷新核对后再提交。")]
    RevisionConflict,
    #[error("主机采样周期必须在 1000–3600000 毫秒之间。")]
    InvalidPeriod,
    #[error("设备不支持探针功能，禁止开启。")]
    Unsupported,
    #[error("数据库错误：{0}")]
    Db(#[from] DbError),
}

/// Record negotiated probe capability from a real Agent `hello` frame.
/// Never auto-enables probing; initializes `revision = 0` on first sight.
pub async fn record_agent_probe_capability(
    main: &SqliteStore,
    device_id: &str,
    protocol_version: u32,
    fields: &[String],
) -> Result<(), DbError> {
    let dev = device_id.to_owned();
    let fields = fields.to_vec();
    main.write(move |tx| record_capability_in_tx(tx, &dev, protocol_version, &fields))
        .await
}

pub(crate) fn record_capability_in_tx(
    tx: &rusqlite::Transaction<'_>,
    dev: &str,
    protocol_version: u32,
    fields: &[String],
) -> rusqlite::Result<()> {
    let fields_json = serde_json::to_string(fields).unwrap_or_else(|_| "[]".to_owned());
    let now = now_unix_ms();
    tx.execute(
        "INSERT INTO device_probe_config(
                device_id, enabled, host_enabled, period_ms, revision,
                protocol_version, fields_json, capability_seen_at, updated_at
             ) VALUES (?1, 0, 0, 15000, 0, ?2, ?3, ?4, ?4)
             ON CONFLICT(device_id) DO UPDATE SET
                protocol_version = excluded.protocol_version,
                fields_json = excluded.fields_json,
                capability_seen_at = excluded.capability_seen_at,
                updated_at = excluded.updated_at",
        params![dev, protocol_version as i64, fields_json, now],
    )?;
    Ok(())
}

/// Update device probe master toggle (`enabled`), optional `host_enabled`, and `period_ms`.
/// Enforces optimistic `expected_revision` CAS and writes `audit_logs` in the same transaction.
pub async fn update_device_probe_config(
    main: &SqliteStore,
    device_id: &str,
    user_id: i64,
    expected_revision: u64,
    enabled: bool,
    host_enabled: Option<bool>,
    period_ms: Option<u32>,
    capability_supported: bool,
) -> Result<u64, ProbeConfigError> {
    if enabled && !capability_supported {
        return Err(ProbeConfigError::Unsupported);
    }
    if let Some(p) = period_ms {
        if !(MIN_HOST_PERIOD_MS..=MAX_HOST_PERIOD_MS).contains(&p) {
            return Err(ProbeConfigError::InvalidPeriod);
        }
    }

    let dev = device_id.to_owned();
    let now = now_unix_ms();
    let res = main
        .write_result(move |tx| -> Result<u64, ProbeConfigError> {
            let current: Option<(i64, i64, i64, i64)> = tx
                .query_row(
                    "SELECT enabled, host_enabled, period_ms, revision
                     FROM device_probe_config WHERE device_id = ?1",
                    params![dev],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()
                .map_err(DbError::Sqlite)?;

            match current {
                None => {
                    if expected_revision != 0 {
                        return Err(ProbeConfigError::RevisionConflict);
                    }
                    let next_rev = 1i64;
                    let hen = host_enabled.unwrap_or(false) as i64;
                    let pms = period_ms.unwrap_or(15_000) as i64;
                    tx.execute(
                        "INSERT INTO device_probe_config(
                            device_id, enabled, host_enabled, period_ms, revision,
                            protocol_version, fields_json, updated_by, updated_at
                         ) VALUES (?1, ?2, ?3, ?4, ?5, 0, '[]', ?6, ?7)",
                        params![dev, enabled as i64, hen, pms, next_rev, user_id, now],
                    )
                    .map_err(DbError::Sqlite)?;
                    write_probe_audit(
                        tx,
                        user_id,
                        &dev,
                        "probe.config_update",
                        next_rev,
                        enabled,
                        now,
                    )?;
                    Ok(next_rev as u64)
                }
                Some((cur_en, cur_hen, cur_pms, cur_rev)) => {
                    if cur_rev as u64 != expected_revision {
                        return Err(ProbeConfigError::RevisionConflict);
                    }
                    let next_en = enabled as i64;
                    let next_hen = host_enabled.map(|v| v as i64).unwrap_or(cur_hen);
                    let next_pms = period_ms.map(|v| v as i64).unwrap_or(cur_pms);
                    // Idempotent no-op returns current revision without bumping.
                    if next_en == cur_en && next_hen == cur_hen && next_pms == cur_pms {
                        return Ok(cur_rev as u64);
                    }
                    let next_rev = cur_rev + 1;
                    tx.execute(
                        "UPDATE device_probe_config
                         SET enabled = ?1, host_enabled = ?2, period_ms = ?3,
                             revision = ?4, updated_by = ?5, updated_at = ?6
                         WHERE device_id = ?7 AND revision = ?8",
                        params![next_en, next_hen, next_pms, next_rev, user_id, now, dev, cur_rev],
                    )
                    .map_err(DbError::Sqlite)?;
                    write_probe_audit(
                        tx,
                        user_id,
                        &dev,
                        "probe.config_update",
                        next_rev,
                        enabled,
                        now,
                    )?;
                    Ok(next_rev as u64)
                }
            }
        })
        .await?;

    res
}

/// Record `probe.applied` acknowledgement revision in main DB.
pub async fn record_probe_applied_revision(
    main: &SqliteStore,
    device_id: &str,
    applied_revision: u64,
    conn_gen: u64,
) -> Result<(), DbError> {
    let dev = device_id.to_owned();
    let now = now_unix_ms();
    main.write(move |tx| {
        tx.execute(
            "UPDATE device_probe_config
             SET applied_revision = ?1, applied_at = ?2
             WHERE device_id = ?3 AND revision = ?1
                 AND EXISTS(SELECT 1 FROM devices WHERE id = ?3 AND conn_gen = ?4)",
            params![applied_revision as i64, now, dev, conn_gen],
        )?;
        Ok(())
    })
    .await
}

/// Reset probe switches when a device credential is revoked (Stage 1 §4.2).
pub async fn disable_probe_on_revoke(main: &SqliteStore, device_id: &str) -> Result<(), DbError> {
    let dev = device_id.to_owned();
    let now = now_unix_ms();
    main.write(move |tx| {
        tx.execute(
            "UPDATE device_probe_config
             SET enabled = 0, host_enabled = 0, revision = revision + 1, updated_at = ?1
             WHERE device_id = ?2 AND (enabled = 1 OR host_enabled = 1)",
            params![now, dev],
        )?;
        Ok(())
    })
    .await
}

fn write_probe_audit(
    tx: &rusqlite::Transaction<'_>,
    user_id: i64,
    device_id: &str,
    action: &str,
    revision: i64,
    enabled: bool,
    now: i64,
) -> Result<(), ProbeConfigError> {
    let detail = serde_json::json!({ "revision": revision, "enabled": enabled }).to_string();
    tx.execute(
        "INSERT INTO audit_logs(user_id, device_id, action, detail_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![user_id, device_id, action, detail, now],
    )
    .map_err(DbError::Sqlite)?;
    Ok(())
}
