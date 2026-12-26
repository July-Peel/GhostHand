//! 全局 TCPing 监测目标库（`probe_target_presets`）管理及节点批量勾选绑定（对齐 monitor-probe 模式）。

use std::collections::HashSet;

use gh_probe::{
    requires_target_retirement, validate_target_input, NormalizedTarget, TargetInput,
    TargetValidationError,
};
use gh_protocol::{new_id, now_unix_ms, ProbeFamily};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::db::{DbError, SqliteStore};
use crate::probe::targets::{
    bump_config_revision, check_destination_policy, family_to_str, parse_family,
    TargetRepoError, MAX_ACTIVE_TARGETS_PER_DEVICE,
};

pub const MAX_GLOBAL_PRESETS: usize = 64;

const DEFAULT_PALETTE: &[&str] = &[
    "#38bdf8", // sky
    "#fb923c", // orange
    "#facc15", // yellow
    "#34d399", // emerald
    "#c084fc", // purple
    "#f472b6", // pink
    "#60a5fa", // blue
    "#a3e635", // lime
];

#[derive(Debug, Error)]
pub enum PresetRepoError {
    #[error("参数校验失败：{0}")]
    Validation(#[from] TargetValidationError),
    #[error("目标地址被安全策略拒绝（禁止云元数据、未指定地址、广播或多播；内网地址需明确许可）。")]
    DestinationPolicyDenied,
    #[error("全局 TCPing 地址库最多保存 {MAX_GLOBAL_PRESETS} 条。")]
    TooManyPresets,
    #[error("全局 TCPing 地址库中已存在相同的端点（地址、端口与地址族重复）。")]
    DuplicateEndpoint,
    #[error("指定的全局 TCPing 目标不存在。")]
    NotFound,
    #[error("数据库错误：{0}")]
    Db(#[from] DbError),
}

impl From<TargetRepoError> for PresetRepoError {
    fn from(value: TargetRepoError) -> Self {
        match value {
            TargetRepoError::Validation(e) => Self::Validation(e),
            TargetRepoError::DestinationPolicyDenied => Self::DestinationPolicyDenied,
            TargetRepoError::DuplicateEndpoint => Self::DuplicateEndpoint,
            TargetRepoError::NotFound => Self::NotFound,
            TargetRepoError::Db(d) => Self::Db(d),
            TargetRepoError::TooManyTargets => Self::TooManyPresets,
            TargetRepoError::RevisionConflict => Self::Db(DbError::Sqlite(rusqlite::Error::InvalidQuery)),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeTargetPresetDto {
    pub preset_id: String,
    pub label: String,
    pub host: String,
    pub port: u16,
    pub family: ProbeFamily,
    pub interval_ms: u32,
    pub timeout_ms: u32,
    pub color: String,
    pub sort_order: i32,
    pub bound_devices: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ProbeTargetPresetInput {
    pub label: String,
    pub host: String,
    pub port: u16,
    #[serde(default = "default_family")]
    pub family: ProbeFamily,
    #[serde(default = "default_interval_ms")]
    pub interval_ms: u32,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u32,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub sort_order: Option<i32>,
}

fn default_family() -> ProbeFamily {
    ProbeFamily::Auto
}

fn default_interval_ms() -> u32 {
    15_000
}

fn default_timeout_ms() -> u32 {
    2_000
}

pub fn sanitize_hex_color(raw: Option<&str>, fallback_idx: usize) -> String {
    if let Some(candidate) = raw.map(str::trim) {
        let valid = candidate.starts_with('#')
            && (candidate.len() == 7 || candidate.len() == 4)
            && candidate[1..].bytes().all(|b| b.is_ascii_hexdigit());
        if valid {
            return candidate.to_ascii_lowercase();
        }
    }
    DEFAULT_PALETTE[fallback_idx % DEFAULT_PALETTE.len()].to_owned()
}

pub async fn list_probe_presets(
    main: &SqliteStore,
) -> Result<Vec<ProbeTargetPresetDto>, DbError> {
    main.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT p.preset_id, p.label, p.host, p.port, p.family,
                    p.interval_ms, p.timeout_ms, p.color, p.sort_order,
                    p.created_at, p.updated_at,
                    (SELECT COUNT(DISTINCT t.device_id)
                     FROM probe_targets t
                     WHERE t.preset_id = p.preset_id AND t.retired_at IS NULL AND t.enabled = 1)
             FROM probe_target_presets p
             ORDER BY p.sort_order ASC, p.created_at ASC, p.preset_id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(ProbeTargetPresetDto {
                preset_id: r.get(0)?,
                label: r.get(1)?,
                host: r.get(2)?,
                port: r.get::<_, i64>(3)? as u16,
                family: parse_family(&r.get::<_, String>(4)?),
                interval_ms: r.get::<_, i64>(5)? as u32,
                timeout_ms: r.get::<_, i64>(6)? as u32,
                color: r.get(7)?,
                sort_order: r.get::<_, i64>(8)? as i32,
                created_at: r.get(9)?,
                updated_at: r.get(10)?,
                bound_devices: r.get(11)?,
            })
        })?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    })
    .await
}

pub async fn create_probe_preset(
    main: &SqliteStore,
    user_id: i64,
    input: &ProbeTargetPresetInput,
    allow_private: bool,
) -> Result<ProbeTargetPresetDto, PresetRepoError> {
    let target_input = TargetInput {
        label: input.label.clone(),
        host: input.host.clone(),
        port: input.port,
        family: input.family,
        interval_ms: input.interval_ms,
        timeout_ms: input.timeout_ms,
        enabled: true,
    };
    let norm = validate_target_input(&target_input)?;
    check_destination_policy(&norm.host, allow_private)?;

    let preset_id = format!("ptp_{}", new_id());
    let now = now_unix_ms();
    let req_color = input.color.clone();
    let req_sort = input.sort_order;

    let res = main
        .write_result(move |tx| -> Result<ProbeTargetPresetDto, PresetRepoError> {
            let count: i64 = tx
                .query_row("SELECT COUNT(*) FROM probe_target_presets", [], |r| r.get(0))
                .map_err(DbError::Sqlite)?;
            if count as usize >= MAX_GLOBAL_PRESETS {
                return Err(PresetRepoError::TooManyPresets);
            }
            let fam = family_to_str(norm.family);
            let dup: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM probe_target_presets
                      WHERE host = ?1 AND port = ?2 AND family = ?3)",
                    params![norm.host, norm.port as i64, fam],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(DbError::Sqlite)?
                != 0;
            if dup {
                return Err(PresetRepoError::DuplicateEndpoint);
            }

            let color = sanitize_hex_color(req_color.as_deref(), count as usize);
            let sort_order = req_sort.unwrap_or(count as i32);

            tx.execute(
                "INSERT INTO probe_target_presets(
                    preset_id, label, host, port, family,
                    interval_ms, timeout_ms, color, sort_order,
                    created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
                params![
                    preset_id,
                    norm.label,
                    norm.host,
                    norm.port as i64,
                    fam,
                    norm.interval_ms as i64,
                    norm.timeout_ms as i64,
                    color,
                    sort_order as i64,
                    now
                ],
            )
            .map_err(DbError::Sqlite)?;

            let detail = serde_json::json!({
                "preset_id": preset_id,
                "label": norm.label,
                "host": norm.host,
                "port": norm.port
            })
            .to_string();
            tx.execute(
                "INSERT INTO audit_logs(user_id, device_id, action, detail_json, created_at)
                 VALUES (?1, NULL, 'probe.preset_create', ?2, ?3)",
                params![user_id, detail, now],
            )
            .map_err(DbError::Sqlite)?;

            Ok(ProbeTargetPresetDto {
                preset_id,
                label: norm.label,
                host: norm.host,
                port: norm.port,
                family: norm.family,
                interval_ms: norm.interval_ms,
                timeout_ms: norm.timeout_ms,
                color,
                sort_order,
                bound_devices: 0,
                created_at: now,
                updated_at: now,
            })
        })
        .await?;
    res
}

/// 更新全局 TCPing 目标模板，并将变更自动同步到所有已绑定该模板的设备（端点变更时遵循退役重建原则）。
/// 返回更新后的模板及受影响的 `device_id` 列表，供调用方下发新配置。
pub async fn update_probe_preset(
    main: &SqliteStore,
    preset_id: &str,
    user_id: i64,
    input: &ProbeTargetPresetInput,
    allow_private: bool,
) -> Result<(ProbeTargetPresetDto, Vec<String>), PresetRepoError> {
    let target_input = TargetInput {
        label: input.label.clone(),
        host: input.host.clone(),
        port: input.port,
        family: input.family,
        interval_ms: input.interval_ms,
        timeout_ms: input.timeout_ms,
        enabled: true,
    };
    let norm = validate_target_input(&target_input)?;
    check_destination_policy(&norm.host, allow_private)?;

    let pid = preset_id.to_owned();
    let req_color = input.color.clone();
    let req_sort = input.sort_order;
    let now = now_unix_ms();

    let res = main
        .write_result(move |tx| -> Result<(ProbeTargetPresetDto, Vec<String>), PresetRepoError> {
            let existing: Option<(String, String, i64, String, i64, i64, String, i64, i64)> = tx
                .query_row(
                    "SELECT label, host, port, family, interval_ms, timeout_ms, color, sort_order, created_at
                     FROM probe_target_presets WHERE preset_id = ?1",
                    params![pid],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                            r.get(7)?,
                            r.get(8)?,
                        ))
                    },
                )
                .optional()
                .map_err(DbError::Sqlite)?;
            let Some((cur_label, cur_host, cur_port, cur_fam_str, cur_interval, cur_timeout, cur_color, cur_sort, created_at)) = existing else {
                return Err(PresetRepoError::NotFound);
            };

            let fam = family_to_str(norm.family);
            let dup: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM probe_target_presets
                      WHERE preset_id <> ?1 AND host = ?2 AND port = ?3 AND family = ?4)",
                    params![pid, norm.host, norm.port as i64, fam],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(DbError::Sqlite)?
                != 0;
            if dup {
                return Err(PresetRepoError::DuplicateEndpoint);
            }

            let color = match req_color.as_deref() {
                Some(c) if !c.trim().is_empty() => sanitize_hex_color(Some(c), 0),
                _ => cur_color,
            };
            let sort_order = req_sort.unwrap_or(cur_sort as i32);

            tx.execute(
                "UPDATE probe_target_presets
                 SET label = ?1, host = ?2, port = ?3, family = ?4,
                     interval_ms = ?5, timeout_ms = ?6, color = ?7, sort_order = ?8, updated_at = ?9
                 WHERE preset_id = ?10",
                params![
                    norm.label,
                    norm.host,
                    norm.port as i64,
                    fam,
                    norm.interval_ms as i64,
                    norm.timeout_ms as i64,
                    color,
                    sort_order as i64,
                    now,
                    pid
                ],
            )
            .map_err(DbError::Sqlite)?;

            let cur_norm = NormalizedTarget {
                label: cur_label,
                host: cur_host,
                port: cur_port as u16,
                family: parse_family(&cur_fam_str),
                interval_ms: cur_interval as u32,
                timeout_ms: cur_timeout as u32,
                enabled: true,
            };
            let need_retire = requires_target_retirement(&cur_norm, &norm);

            // 查找所有绑定了该模板的活跃设备目标并同步更新。
            let mut stmt = tx
                .prepare(
                    "SELECT target_id, device_id, enabled, sort_order
                     FROM probe_targets
                     WHERE preset_id = ?1 AND retired_at IS NULL",
                )
                .map_err(DbError::Sqlite)?;
            let bound_rows: Vec<(String, String, bool, i64)> = stmt
                .query_map(params![pid], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? != 0, r.get(3)?))
                })
                .map_err(DbError::Sqlite)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(DbError::Sqlite)?;
            drop(stmt);

            let mut affected_devices = Vec::new();
            for (tid, dev, was_enabled, cur_sort_order) in bound_rows {
                if need_retire {
                    tx.execute(
                        "UPDATE probe_targets SET enabled = 0, retired_at = ?1, updated_at = ?1
                         WHERE target_id = ?2 AND device_id = ?3",
                        params![now, tid, dev],
                    )
                    .map_err(DbError::Sqlite)?;
                    // 避免设备上已存在完全相同的自定义端点导致唯一约束冲突。
                    let endpoint_exists: bool = tx
                        .query_row(
                            "SELECT EXISTS(SELECT 1 FROM probe_targets
                              WHERE device_id = ?1 AND host = ?2 AND port = ?3 AND family = ?4 AND retired_at IS NULL)",
                            params![dev, norm.host, norm.port as i64, fam],
                            |r| r.get::<_, i64>(0),
                        )
                        .map_err(DbError::Sqlite)?
                        != 0;
                    if !endpoint_exists {
                        let new_tid = format!("t_{}", new_id());
                        tx.execute(
                            "INSERT INTO probe_targets(
                                target_id, device_id, label, host, port, family,
                                interval_ms, timeout_ms, enabled, created_at, updated_at,
                                preset_id, color, sort_order
                             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10, ?11, ?12, ?13)",
                            params![
                                new_tid,
                                dev,
                                norm.label,
                                norm.host,
                                norm.port as i64,
                                fam,
                                norm.interval_ms as i64,
                                norm.timeout_ms as i64,
                                was_enabled as i64,
                                now,
                                pid,
                                color,
                                cur_sort_order
                            ],
                        )
                        .map_err(DbError::Sqlite)?;
                    }
                } else {
                    tx.execute(
                        "UPDATE probe_targets
                         SET label = ?1, interval_ms = ?2, color = ?3, updated_at = ?4
                         WHERE target_id = ?5 AND device_id = ?6",
                        params![norm.label, norm.interval_ms as i64, color, now, tid, dev],
                    )
                    .map_err(DbError::Sqlite)?;
                }
                tx.execute(
                    "UPDATE device_probe_config
                     SET revision = revision + 1, updated_by = ?1, updated_at = ?2
                     WHERE device_id = ?3",
                    params![user_id, now, dev],
                )
                .map_err(DbError::Sqlite)?;
                if !affected_devices.contains(&dev) {
                    affected_devices.push(dev);
                }
            }

            let bound_devices: i64 = tx
                .query_row(
                    "SELECT COUNT(DISTINCT device_id)
                     FROM probe_targets
                     WHERE preset_id = ?1 AND retired_at IS NULL AND enabled = 1",
                    params![pid],
                    |r| r.get(0),
                )
                .map_err(DbError::Sqlite)?;

            Ok((
                ProbeTargetPresetDto {
                    preset_id: pid,
                    label: norm.label,
                    host: norm.host,
                    port: norm.port,
                    family: norm.family,
                    interval_ms: norm.interval_ms,
                    timeout_ms: norm.timeout_ms,
                    color,
                    sort_order,
                    bound_devices,
                    created_at,
                    updated_at: now,
                },
                affected_devices,
            ))
        })
        .await?;
    res
}

/// 删除全局 TCPing 目标模板，同时退役所有绑定了该模板的设备目标并推进其 revision。
pub async fn delete_probe_preset(
    main: &SqliteStore,
    preset_id: &str,
    user_id: i64,
) -> Result<Vec<String>, PresetRepoError> {
    let pid = preset_id.to_owned();
    let now = now_unix_ms();
    let res = main
        .write_result(move |tx| -> Result<Vec<String>, PresetRepoError> {
            let mut stmt = tx
                .prepare(
                    "SELECT DISTINCT device_id FROM probe_targets
                     WHERE preset_id = ?1 AND retired_at IS NULL",
                )
                .map_err(DbError::Sqlite)?;
            let devices: Vec<String> = stmt
                .query_map(params![pid], |r| r.get(0))
                .map_err(DbError::Sqlite)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(DbError::Sqlite)?;
            drop(stmt);

            let deleted = tx
                .execute(
                    "DELETE FROM probe_target_presets WHERE preset_id = ?1",
                    params![pid],
                )
                .map_err(DbError::Sqlite)?;
            if deleted == 0 {
                return Err(PresetRepoError::NotFound);
            }

            tx.execute(
                "UPDATE probe_targets
                 SET enabled = 0, retired_at = ?1, updated_at = ?1
                 WHERE preset_id = ?2 AND retired_at IS NULL",
                params![now, pid],
            )
            .map_err(DbError::Sqlite)?;

            for dev in &devices {
                tx.execute(
                    "UPDATE device_probe_config
                     SET revision = revision + 1, updated_by = ?1, updated_at = ?2
                     WHERE device_id = ?3",
                    params![user_id, now, dev],
                )
                .map_err(DbError::Sqlite)?;
            }

            let detail = serde_json::json!({ "preset_id": pid, "affected_devices": devices.len() }).to_string();
            tx.execute(
                "INSERT INTO audit_logs(user_id, device_id, action, detail_json, created_at)
                 VALUES (?1, NULL, 'probe.preset_delete', ?2, ?3)",
                params![user_id, detail, now],
            )
            .map_err(DbError::Sqlite)?;

            Ok(devices)
        })
        .await?;
    res
}

/// 批量同步指定设备所勾选的全局 TCPing 目标集合（保留设备上的自定义目标 `preset_id IS NULL`）。
pub async fn sync_device_preset_bindings(
    main: &SqliteStore,
    device_id: &str,
    user_id: i64,
    expected_revision: u64,
    preset_ids: &[String],
    allow_private: bool,
) -> Result<u64, TargetRepoError> {
    let dev = device_id.to_owned();
    let desired: Vec<String> = {
        let mut seen = HashSet::new();
        preset_ids
            .iter()
            .filter(|id| !id.trim().is_empty() && seen.insert((*id).clone()))
            .cloned()
            .collect()
    };
    let now = now_unix_ms();

    let res = main
        .write_result(move |tx| -> Result<u64, TargetRepoError> {
            let next_rev = bump_config_revision(tx, &dev, user_id, expected_revision, now)?;

            // 查询当前设备上所有未退役的 preset 绑定目标及自定义目标数。
            let mut stmt = tx
                .prepare(
                    "SELECT target_id, preset_id, host, port, family
                     FROM probe_targets
                     WHERE device_id = ?1 AND retired_at IS NULL",
                )
                .map_err(DbError::Sqlite)?;
            let existing: Vec<(String, Option<String>, String, u16, String)> = stmt
                .query_map(params![dev], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get::<_, i64>(3)? as u16,
                        r.get(4)?,
                    ))
                })
                .map_err(DbError::Sqlite)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(DbError::Sqlite)?;
            drop(stmt);

            let desired_set: HashSet<&str> = desired.iter().map(String::as_str).collect();
            let mut custom_count = 0usize;
            let mut kept_preset_ids: HashSet<String> = HashSet::new();
            let mut active_endpoints: HashSet<(String, u16, String)> = HashSet::new();

            for (tid, maybe_pid, host, port, fam) in existing {
                match maybe_pid {
                    Some(pid) => {
                        if desired_set.contains(pid.as_str()) {
                            kept_preset_ids.insert(pid);
                            active_endpoints.insert((host, port, fam));
                            // 确保勾选中的模板处于启用状态。
                            tx.execute(
                                "UPDATE probe_targets SET enabled = 1, updated_at = ?1
                                 WHERE target_id = ?2 AND device_id = ?3 AND enabled = 0",
                                params![now, tid, dev],
                            )
                            .map_err(DbError::Sqlite)?;
                        } else {
                            // 取消勾选 -> 标记退役，随后立即清理其历史记录并删除该目标行。
                            tx.execute(
                                "UPDATE probe_targets SET enabled = 0, retired_at = ?1, updated_at = ?1
                                 WHERE target_id = ?2 AND device_id = ?3",
                                params![now, tid, dev],
                            )
                            .map_err(DbError::Sqlite)?;
                        }
                    }
                    None => {
                        custom_count += 1;
                        active_endpoints.insert((host, port, fam));
                    }
                }
            }

            let mut next_sort: i64 = tx
                .query_row(
                    "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM probe_targets WHERE device_id = ?1 AND retired_at IS NULL",
                    params![dev],
                    |r| r.get(0),
                )
                .map_err(DbError::Sqlite)?;

            let mut total_active = custom_count + kept_preset_ids.len();
            for pid in &desired {
                if kept_preset_ids.contains(pid) {
                    continue;
                }
                let preset: Option<(String, String, i64, String, i64, i64, String)> = tx
                    .query_row(
                        "SELECT label, host, port, family, interval_ms, timeout_ms, color
                         FROM probe_target_presets WHERE preset_id = ?1",
                        params![pid],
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
                    .map_err(DbError::Sqlite)?;
                let Some((label, host, port_i64, fam, interval_ms, timeout_ms, color)) = preset else {
                    return Err(TargetRepoError::NotFound);
                };
                check_destination_policy(&host, allow_private)?;
                let ep = (host.clone(), port_i64 as u16, fam.clone());
                if active_endpoints.contains(&ep) {
                    return Err(TargetRepoError::DuplicateEndpoint);
                }
                if total_active >= MAX_ACTIVE_TARGETS_PER_DEVICE {
                    return Err(TargetRepoError::TooManyTargets);
                }
                let new_tid = format!("t_{}", new_id());
                tx.execute(
                    "INSERT INTO probe_targets(
                        target_id, device_id, label, host, port, family,
                        interval_ms, timeout_ms, enabled, created_at, updated_at,
                        preset_id, color, sort_order
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1, ?9, ?9, ?10, ?11, ?12)",
                    params![
                        new_tid,
                        dev,
                        label,
                        host,
                        port_i64,
                        fam,
                        interval_ms,
                        timeout_ms,
                        now,
                        pid,
                        color,
                        next_sort
                    ],
                )
                .map_err(DbError::Sqlite)?;
                next_sort += 1;
                active_endpoints.insert(ep);
                total_active += 1;
            }

            let detail = serde_json::json!({
                "preset_ids": desired,
                "revision": next_rev
            })
            .to_string();
            tx.execute(
                "INSERT INTO audit_logs(user_id, device_id, action, detail_json, created_at)
                 VALUES (?1, ?2, 'probe.preset_bind', ?3, ?4)",
                params![user_id, dev, detail, now],
            )
            .map_err(DbError::Sqlite)?;

            Ok(next_rev)
        })
        .await?;
    res
}
