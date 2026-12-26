//! TCPing target CRUD (`probe_targets`), destination safety policy, endpoint deduplication,
//! and change-retirement rules (Stage 3 D06.3).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use gh_probe::{
    requires_target_retirement, validate_target_input, NormalizedTarget, TargetInput,
    TargetValidationError,
};
use gh_protocol::{new_id, now_unix_ms, ProbeFamily, ProbeTargetSpec};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::db::{DbError, SqliteStore};

pub const MAX_ACTIVE_TARGETS_PER_DEVICE: usize = 8;

#[derive(Debug, Error)]
pub enum TargetRepoError {
    #[error("参数校验失败：{0}")]
    Validation(#[from] TargetValidationError),
    #[error(
        "目标地址被安全策略拒绝（禁止云元数据、未指定地址、广播或多播；内网地址需明确许可）。"
    )]
    DestinationPolicyDenied,
    #[error("每台设备最多配置 {MAX_ACTIVE_TARGETS_PER_DEVICE} 个未退役监测目标。")]
    TooManyTargets,
    #[error("同一设备上已存在相同的监测端点（地址、端口与地址族重复）。")]
    DuplicateEndpoint,
    #[error("配置版本冲突（409），请刷新核对后再提交。")]
    RevisionConflict,
    #[error("监测目标不存在或已退役。")]
    NotFound,
    #[error("数据库错误：{0}")]
    Db(#[from] DbError),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredProbeTarget {
    pub target_id: String,
    pub device_id: String,
    pub label: String,
    pub host: String,
    pub port: u16,
    pub family: ProbeFamily,
    pub interval_ms: u32,
    pub timeout_ms: u32,
    pub enabled: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub retired_at: Option<i64>,
    #[serde(default)]
    pub preset_id: Option<String>,
    #[serde(default)]
    pub color: String,
    #[serde(default)]
    pub sort_order: i32,
}

impl StoredProbeTarget {
    pub fn to_wire_spec(&self) -> ProbeTargetSpec {
        ProbeTargetSpec {
            target_id: self.target_id.clone(),
            host: self.host.clone(),
            port: self.port,
            family: self.family,
            interval_ms: self.interval_ms,
            timeout_ms: self.timeout_ms,
        }
    }

    pub fn to_normalized(&self) -> NormalizedTarget {
        NormalizedTarget {
            label: self.label.clone(),
            host: self.host.clone(),
            port: self.port,
            family: self.family,
            interval_ms: self.interval_ms,
            timeout_ms: self.timeout_ms,
            enabled: self.enabled,
        }
    }
}

/// Auditable destination allowlist check (Stage 3 D06.3):
/// Always blocks cloud metadata (169.254.169.254 / fd00:ec2::254), unspecified, broadcast, multicast.
/// Private/loopback IP literals require `allow_private = true`.
pub fn check_destination_policy(host: &str, allow_private: bool) -> Result<(), TargetRepoError> {
    if host.eq_ignore_ascii_case("metadata.google.internal")
        || host.eq_ignore_ascii_case("metadata")
    {
        return Err(TargetRepoError::DestinationPolicyDenied);
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        match ip {
            IpAddr::V4(v4) => {
                if v4.is_unspecified()
                    || v4.is_broadcast()
                    || v4.is_multicast()
                    || v4.is_link_local()
                // blocks 169.254.169.254 cloud metadata
                {
                    return Err(TargetRepoError::DestinationPolicyDenied);
                }
                if !allow_private
                    && (v4.is_private() || v4.is_loopback() || v4 == Ipv4Addr::new(100, 64, 0, 1))
                {
                    return Err(TargetRepoError::DestinationPolicyDenied);
                }
            }
            IpAddr::V6(v6) => {
                if v6.is_unspecified()
                    || v6.is_multicast()
                    || is_ipv6_link_local(v6)
                    || v6 == "fd00:ec2::254".parse::<Ipv6Addr>().unwrap()
                {
                    return Err(TargetRepoError::DestinationPolicyDenied);
                }
                if !allow_private && (v6.is_loopback() || is_ipv6_unique_local(v6)) {
                    return Err(TargetRepoError::DestinationPolicyDenied);
                }
            }
        }
    }
    Ok(())
}

fn is_ipv6_link_local(v6: Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xffc0) == 0xfe80
}

fn is_ipv6_unique_local(v6: Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xfe00) == 0xfc00
}

pub fn family_to_str(f: ProbeFamily) -> &'static str {
    match f {
        ProbeFamily::Auto => "auto",
        ProbeFamily::Ipv4 => "ipv4",
        ProbeFamily::Ipv6 => "ipv6",
    }
}

pub fn parse_family(s: &str) -> ProbeFamily {
    match s {
        "ipv4" => ProbeFamily::Ipv4,
        "ipv6" => ProbeFamily::Ipv6,
        _ => ProbeFamily::Auto,
    }
}

pub async fn list_device_targets(
    main: &SqliteStore,
    device_id: &str,
    include_retired: bool,
) -> Result<Vec<StoredProbeTarget>, DbError> {
    let dev = device_id.to_owned();
    main.read(move |conn| read_device_targets(conn, &dev, include_retired))
        .await
}

pub(super) fn read_device_targets(
    conn: &rusqlite::Connection,
    dev: &str,
    include_retired: bool,
) -> rusqlite::Result<Vec<StoredProbeTarget>> {
    let sql = if include_retired {
        "SELECT target_id, device_id, label, host, port, family, interval_ms, timeout_ms,
                    enabled, created_at, updated_at, retired_at, preset_id, color, sort_order
             FROM probe_targets WHERE device_id = ?1
             ORDER BY retired_at IS NOT NULL ASC, sort_order ASC, created_at ASC, target_id ASC"
    } else {
        "SELECT target_id, device_id, label, host, port, family, interval_ms, timeout_ms,
                    enabled, created_at, updated_at, retired_at, preset_id, color, sort_order
             FROM probe_targets WHERE device_id = ?1 AND retired_at IS NULL
             ORDER BY sort_order ASC, created_at ASC, target_id ASC"
    };
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params![dev], |r| {
        Ok(StoredProbeTarget {
            target_id: r.get(0)?,
            device_id: r.get(1)?,
            label: r.get(2)?,
            host: r.get(3)?,
            port: r.get::<_, i64>(4)? as u16,
            family: parse_family(&r.get::<_, String>(5)?),
            interval_ms: r.get::<_, i64>(6)? as u32,
            timeout_ms: r.get::<_, i64>(7)? as u32,
            enabled: r.get::<_, i64>(8)? != 0,
            created_at: r.get(9)?,
            updated_at: r.get(10)?,
            retired_at: r.get(11)?,
            preset_id: r.get(12)?,
            color: r.get::<_, Option<String>>(13)?.unwrap_or_default(),
            sort_order: r.get::<_, i64>(14)? as i32,
        })
    })?;
    let mut list = Vec::new();
    for item in rows {
        list.push(item?);
    }
    Ok(list)
}

pub async fn create_probe_target(
    main: &SqliteStore,
    device_id: &str,
    user_id: i64,
    expected_revision: u64,
    input: &TargetInput,
    allow_private: bool,
) -> Result<(String, u64), TargetRepoError> {
    let norm = validate_target_input(input)?;
    check_destination_policy(&norm.host, allow_private)?;

    let dev = device_id.to_owned();
    let target_id = format!("t_{}", new_id());
    let target_id_ret = target_id.clone();
    let now = now_unix_ms();

    let res = main
        .write_result(move |tx| -> Result<(String, u64), TargetRepoError> {
            let next_rev = bump_config_revision(tx, &dev, user_id, expected_revision, now)?;

            let active_count: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM probe_targets WHERE device_id = ?1 AND retired_at IS NULL",
                    params![dev],
                    |r| r.get(0),
                )
                .map_err(DbError::Sqlite)?;
            if active_count as usize >= MAX_ACTIVE_TARGETS_PER_DEVICE {
                return Err(TargetRepoError::TooManyTargets);
            }

            let fam = family_to_str(norm.family);
            let dup: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM probe_targets
                      WHERE device_id = ?1 AND host = ?2 AND port = ?3 AND family = ?4 AND retired_at IS NULL)",
                    params![dev, norm.host, norm.port as i64, fam],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(DbError::Sqlite)?
                != 0;
            if dup {
                return Err(TargetRepoError::DuplicateEndpoint);
            }

            let next_sort: i64 = tx
                .query_row(
                    "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM probe_targets WHERE device_id = ?1 AND retired_at IS NULL",
                    params![dev],
                    |r| r.get(0),
                )
                .map_err(DbError::Sqlite)?;

            tx.execute(
                "INSERT INTO probe_targets(
                    target_id, device_id, label, host, port, family,
                    interval_ms, timeout_ms, enabled, created_at, updated_at, sort_order
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10, ?11)",
                params![
                    target_id,
                    dev,
                    norm.label,
                    norm.host,
                    norm.port as i64,
                    fam,
                    norm.interval_ms as i64,
                    norm.timeout_ms as i64,
                    norm.enabled as i64,
                    now,
                    next_sort
                ],
            )
            .map_err(DbError::Sqlite)?;

            let detail = serde_json::json!({
                "target_id": target_id,
                "host": norm.host,
                "port": norm.port,
                "revision": next_rev
            })
            .to_string();
            tx.execute(
                "INSERT INTO audit_logs(user_id, device_id, action, detail_json, created_at)
                 VALUES (?1, ?2, 'probe.target_create', ?3, ?4)",
                params![user_id, dev, detail, now],
            )
            .map_err(DbError::Sqlite)?;

            Ok((target_id_ret, next_rev))
        })
        .await?;

    res
}

#[derive(Debug, Clone, Deserialize)]
pub struct TargetPatch {
    pub expected_revision: u64,
    pub label: Option<String>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub family: Option<ProbeFamily>,
    pub interval_ms: Option<u32>,
    pub timeout_ms: Option<u32>,
    pub enabled: Option<bool>,
}

/// Update an active target. Retires old ID and inserts a new target ID in the same transaction
/// whenever `host`, `port`, `family`, or `timeout_ms` changes (Stage 3 D06.3).
pub async fn update_probe_target(
    main: &SqliteStore,
    device_id: &str,
    target_id: &str,
    user_id: i64,
    patch: TargetPatch,
    allow_private: bool,
) -> Result<(String, u64), TargetRepoError> {
    let dev = device_id.to_owned();
    let tid = target_id.to_owned();
    let now = now_unix_ms();

    let res = main
        .write_result(move |tx| -> Result<(String, u64), TargetRepoError> {
            let existing: Option<StoredProbeTarget> = tx
                .query_row(
                    "SELECT target_id, device_id, label, host, port, family, interval_ms, timeout_ms,
                            enabled, created_at, updated_at, retired_at, preset_id, color, sort_order
                     FROM probe_targets
                     WHERE device_id = ?1 AND target_id = ?2 AND retired_at IS NULL",
                    params![dev, tid],
                    |r| {
                        Ok(StoredProbeTarget {
                            target_id: r.get(0)?,
                            device_id: r.get(1)?,
                            label: r.get(2)?,
                            host: r.get(3)?,
                            port: r.get::<_, i64>(4)? as u16,
                            family: parse_family(&r.get::<_, String>(5)?),
                            interval_ms: r.get::<_, i64>(6)? as u32,
                            timeout_ms: r.get::<_, i64>(7)? as u32,
                            enabled: r.get::<_, i64>(8)? != 0,
                            created_at: r.get(9)?,
                            updated_at: r.get(10)?,
                            retired_at: r.get(11)?,
                            preset_id: r.get(12)?,
                            color: r.get::<_, Option<String>>(13)?.unwrap_or_default(),
                            sort_order: r.get::<_, i64>(14)? as i32,
                        })
                    },
                )
                .optional()
                .map_err(DbError::Sqlite)?;

            let Some(cur) = existing else {
                return Err(TargetRepoError::NotFound);
            };

            let merged = TargetInput {
                label: patch.label.unwrap_or_else(|| cur.label.clone()),
                host: patch.host.unwrap_or_else(|| cur.host.clone()),
                port: patch.port.unwrap_or(cur.port),
                family: patch.family.unwrap_or(cur.family),
                interval_ms: patch.interval_ms.unwrap_or(cur.interval_ms),
                timeout_ms: patch.timeout_ms.unwrap_or(cur.timeout_ms),
                enabled: patch.enabled.unwrap_or(cur.enabled),
            };
            let norm = validate_target_input(&merged)?;
            check_destination_policy(&norm.host, allow_private)?;

            let next_rev = bump_config_revision(tx, &dev, user_id, patch.expected_revision, now)?;

            if requires_target_retirement(&cur.to_normalized(), &norm) {
                // Retire old target first so the unique endpoint index permits replacement cleanly.
                tx.execute(
                    "UPDATE probe_targets SET enabled = 0, retired_at = ?1, updated_at = ?1
                     WHERE target_id = ?2 AND device_id = ?3",
                    params![now, cur.target_id, dev],
                )
                .map_err(DbError::Sqlite)?;

                let fam = family_to_str(norm.family);
                let dup: bool = tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM probe_targets
                          WHERE device_id = ?1 AND host = ?2 AND port = ?3 AND family = ?4 AND retired_at IS NULL)",
                        params![dev, norm.host, norm.port as i64, fam],
                        |r| r.get::<_, i64>(0),
                    )
                    .map_err(DbError::Sqlite)?
                    != 0;
                if dup {
                    return Err(TargetRepoError::DuplicateEndpoint);
                }

                let new_tid = format!("t_{}", new_id());
                tx.execute(
                    "INSERT INTO probe_targets(
                        target_id, device_id, label, host, port, family,
                        interval_ms, timeout_ms, enabled, created_at, updated_at, color, sort_order
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10, ?11, ?12)",
                    params![
                        new_tid,
                        dev,
                        norm.label,
                        norm.host,
                        norm.port as i64,
                        fam,
                        norm.interval_ms as i64,
                        norm.timeout_ms as i64,
                        norm.enabled as i64,
                        now,
                        cur.color,
                        cur.sort_order as i64
                    ],
                )
                .map_err(DbError::Sqlite)?;

                Ok((new_tid, next_rev))
            } else {
                tx.execute(
                    "UPDATE probe_targets
                     SET label = ?1, interval_ms = ?2, enabled = ?3, updated_at = ?4
                     WHERE target_id = ?5 AND device_id = ?6",
                    params![
                        norm.label,
                        norm.interval_ms as i64,
                        norm.enabled as i64,
                        now,
                        cur.target_id,
                        dev
                    ],
                )
                .map_err(DbError::Sqlite)?;

                Ok((cur.target_id, next_rev))
            }
        })
        .await?;

    res
}

/// Mark a target as retired (`enabled = 0, retired_at = now`) so its history and row can be purged immediately.
pub async fn retire_probe_target(
    main: &SqliteStore,
    device_id: &str,
    target_id: &str,
    user_id: i64,
    expected_revision: u64,
) -> Result<u64, TargetRepoError> {
    let dev = device_id.to_owned();
    let tid = target_id.to_owned();
    let now = now_unix_ms();

    let res = main
        .write_result(move |tx| -> Result<u64, TargetRepoError> {
            let next_rev = bump_config_revision(tx, &dev, user_id, expected_revision, now)?;
            let changed = tx
                .execute(
                    "UPDATE probe_targets SET enabled = 0, retired_at = ?1, updated_at = ?1
                     WHERE device_id = ?2 AND target_id = ?3 AND retired_at IS NULL",
                    params![now, dev, tid],
                )
                .map_err(DbError::Sqlite)?;
            if changed == 0 {
                return Err(TargetRepoError::NotFound);
            }
            let detail = serde_json::json!({ "target_id": tid, "revision": next_rev }).to_string();
            tx.execute(
                "INSERT INTO audit_logs(user_id, device_id, action, detail_json, created_at)
                 VALUES (?1, ?2, 'probe.target_retire', ?3, ?4)",
                params![user_id, dev, detail, now],
            )
            .map_err(DbError::Sqlite)?;
            Ok(next_rev)
        })
        .await?;

    res
}

/// Update display ordering (`sort_order`) for a device's active probe targets.
pub async fn reorder_probe_targets(
    main: &SqliteStore,
    device_id: &str,
    target_ids: &[String],
) -> Result<(), DbError> {
    let dev = device_id.to_owned();
    let requested = target_ids.to_vec();
    let now = now_unix_ms();

    main.write(move |tx| {
        let mut stmt = tx.prepare(
            "SELECT target_id FROM probe_targets
             WHERE device_id = ?1 AND retired_at IS NULL
             ORDER BY sort_order ASC, created_at ASC, target_id ASC",
        )?;
        let current: Vec<String> = stmt
            .query_map(params![dev], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);

        if current.is_empty() {
            return Ok(());
        }

        let current_set: std::collections::HashSet<&str> =
            current.iter().map(String::as_str).collect();
        let mut seen = std::collections::HashSet::new();
        let mut ordered = Vec::with_capacity(current.len());

        for tid in &requested {
            if current_set.contains(tid.as_str()) && seen.insert(tid.as_str()) {
                ordered.push(tid.as_str());
            }
        }
        for tid in &current {
            if seen.insert(tid.as_str()) {
                ordered.push(tid.as_str());
            }
        }

        for (idx, tid) in ordered.into_iter().enumerate() {
            tx.execute(
                "UPDATE probe_targets SET sort_order = ?1, updated_at = ?2
                 WHERE device_id = ?3 AND target_id = ?4 AND retired_at IS NULL",
                params![idx as i64, now, dev, tid],
            )?;
        }
        Ok(())
    })
    .await
}

pub(super) fn bump_config_revision(
    tx: &rusqlite::Transaction<'_>,
    device_id: &str,
    user_id: i64,
    expected_revision: u64,
    now: i64,
) -> Result<u64, TargetRepoError> {
    let cur: Option<i64> = tx
        .query_row(
            "SELECT revision FROM device_probe_config WHERE device_id = ?1",
            params![device_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(DbError::Sqlite)?;

    match cur {
        None => {
            if expected_revision != 0 {
                return Err(TargetRepoError::RevisionConflict);
            }
            tx.execute(
                "INSERT INTO device_probe_config(
                    device_id, enabled, host_enabled, period_ms, revision,
                    protocol_version, fields_json, updated_by, updated_at
                 ) VALUES (?1, 0, 0, 15000, 1, 0, '[]', ?2, ?3)",
                params![device_id, user_id, now],
            )
            .map_err(DbError::Sqlite)?;
            Ok(1)
        }
        Some(rev) => {
            if rev as u64 != expected_revision {
                return Err(TargetRepoError::RevisionConflict);
            }
            let next = rev + 1;
            tx.execute(
                "UPDATE device_probe_config
                 SET revision = ?1, updated_by = ?2, updated_at = ?3
                 WHERE device_id = ?4 AND revision = ?5",
                params![next, user_id, now, device_id, rev],
            )
            .map_err(DbError::Sqlite)?;
            Ok(next as u64)
        }
    }
}
