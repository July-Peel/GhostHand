//! Device list builder (`GET /api/devices`) including optional 2.0 `probe` summaries.

use gh_protocol::ProbeStatus;
use rusqlite::params;
use serde::Serialize;

use crate::agents::inventory::FREE_CHAT_DEVICE_ID;
use crate::agents::AgentHub;
use crate::db::{DbError, SqliteStore};
use crate::probe::{
    build_device_probe_detail, check_probe_access, summarize_probe_detail, DeviceProbeSummaryDto,
    HostStateCache, ProbeAccessError, ProbeRuntimeRegistry, TcpWindowCache,
};

#[derive(Debug, Clone, Serialize)]
pub struct DeviceDto {
    pub id: String,
    pub name: String,
    pub platform: String,
    pub arch: String,
    pub os_version: String,
    pub group: String,
    pub conn_state: String,
    pub helper_state: String,
    pub desktop_state: String,
    pub task_state: String,
    pub battery_pct: Option<i32>,
    pub charging: Option<bool>,
    pub last_seen_at: i64,
    pub task_protocol: bool,
    pub is_demo: bool,
    pub auto_approve: bool,
    pub ssh_managed: bool,
    pub revoked: bool,
    pub music_download_manage: bool,
    pub sort_order: i32,
    pub probe: DeviceProbeSummaryDto,
}

#[derive(Debug, Clone, Serialize)]
pub struct CommandDto {
    pub slash: &'static str,
    pub title: &'static str,
    pub capability: &'static str,
}

pub fn builtin_commands() -> Vec<CommandDto> {
    crate::workbench::commands::builtin_quick_commands()
}

pub async fn list_devices_with_probes(
    main: &SqliteStore,
    hub: &AgentHub,
    runtime: &ProbeRuntimeRegistry,
    windows: &TcpWindowCache,
    host_cache: &HostStateCache,
    include_demo: bool,
) -> Result<Vec<DeviceDto>, DbError> {
    let demo_flag: i64 = if include_demo { 1 } else { 0 };
    let raw_rows = main
        .read(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT d.id, d.name, d.platform, d.arch, d.os_version, d.group_name,
                        d.conn_state, d.helper_state, d.desktop_state,
                        d.battery_pct, d.charging, d.last_seen_at, d.is_demo,
                        COALESCE(d.auto_approve, 0), COALESCE(d.caps_hash, ''),
                        EXISTS(SELECT 1 FROM device_ssh_credentials s WHERE s.device_id = d.id) AS is_ssh,
                        EXISTS(SELECT 1 FROM device_credentials c WHERE c.device_id = d.id AND c.revoked_at IS NOT NULL) AS is_revoked,
                        EXISTS(SELECT 1 FROM tasks t WHERE t.device_id = d.id AND t.state = 'waiting_user') AS has_waiting_user,
                        EXISTS(SELECT 1 FROM tasks t WHERE t.device_id = d.id AND t.state IN ('queued','dispatched','running','paused','cancelling')) AS has_running_task,
                        d.task_protocol, COALESCE(d.caps_json, '[]'), d.sort_order
                 FROM devices d
                 WHERE d.id <> ?1 AND (d.is_demo = 0 OR ?2 = 1)
                 ORDER BY d.sort_order ASC, d.group_name ASC, d.name ASC, d.id ASC",
            )?;
            let rows = stmt.query_map(params![FREE_CHAT_DEVICE_ID, demo_flag], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, String>(8)?,
                    r.get::<_, Option<i32>>(9)?,
                    r.get::<_, Option<i64>>(10)?.map(|v| v != 0),
                    r.get::<_, i64>(11)?,
                    r.get::<_, i64>(12)? != 0,
                    r.get::<_, i64>(13)? != 0,
                    r.get::<_, String>(14)?,
                    r.get::<_, i64>(15)? != 0,
                    r.get::<_, i64>(16)? != 0,
                    r.get::<_, i64>(17)? != 0,
                    r.get::<_, i64>(18)? != 0,
                    r.get::<_, i64>(19)? > 0,
                    r.get::<_, String>(20)?,
                    r.get::<_, i64>(21)? as i32,
                ))
            })?;
            let mut list = Vec::new();
            for row in rows {
                list.push(row?);
            }
            Ok(list)
        })
        .await?;

    let mut out = Vec::with_capacity(raw_rows.len());
    for (
        id,
        name,
        platform,
        arch,
        os_version,
        group,
        conn_state,
        helper_state,
        desktop_state,
        battery_pct,
        charging,
        last_seen_at,
        is_demo,
        auto_approve,
        caps_hash,
        ssh_managed,
        revoked,
        has_waiting_user,
        has_running_task,
        negotiated_tasks,
        caps_json,
        sort_order,
    ) in raw_rows
    {
        let probe = match check_probe_access(main, &id, false).await {
            Ok(auth_dev) => match build_device_probe_detail(
                main,
                runtime,
                windows,
                &auth_dev,
                host_cache.latest_snapshot(&id),
            )
            .await
            {
                Ok(detail) => summarize_probe_detail(&detail),
                Err(_) => unsupported_probe_summary("error"),
            },
            Err(ProbeAccessError::SshUnsupported) => unsupported_probe_summary("ssh_unsupported"),
            Err(ProbeAccessError::Ineligible(r)) => unsupported_probe_summary(r),
            Err(ProbeAccessError::UnsupportedCapability) => {
                unsupported_probe_summary("capability_unknown")
            }
            Err(_) => unsupported_probe_summary("unsupported"),
        };

        let music_download_manage = hub
            .get_peer(&id)
            .map(|p| p.music_download_manage)
            .unwrap_or(false);

        let task_protocol = !revoked
            && (negotiated_tasks
                || ssh_managed
                || crate::workbench::commands::supports_status_query(&caps_hash, &caps_json, None));

        out.push(DeviceDto {
            id,
            name,
            platform,
            arch,
            os_version,
            group,
            conn_state,
            helper_state,
            desktop_state,
            task_state: if has_waiting_user {
                "waiting_user"
            } else if has_running_task {
                "running"
            } else {
                "idle"
            }
            .to_owned(),
            battery_pct,
            charging,
            last_seen_at,
            task_protocol,
            is_demo,
            auto_approve,
            ssh_managed,
            revoked,
            music_download_manage,
            sort_order,
            probe,
        });
    }

    Ok(out)
}

/// Update `devices.sort_order` according to `device_ids` (supports both full-list and
/// group/search subset reordering by permuting only the slots occupied by `device_ids`).
pub async fn reorder_devices(main: &SqliteStore, device_ids: &[String]) -> Result<(), DbError> {
    let requested = device_ids.to_vec();
    main.write(move |tx| {
        let mut stmt = tx.prepare(
            "SELECT id FROM devices
             WHERE id <> ?1
             ORDER BY sort_order ASC, group_name ASC, name ASC, id ASC",
        )?;
        let current: Vec<String> = stmt
            .query_map(params![FREE_CHAT_DEVICE_ID], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);

        if current.is_empty() {
            return Ok(());
        }

        let current_set: std::collections::HashSet<&str> =
            current.iter().map(String::as_str).collect();
        let mut seen = std::collections::HashSet::new();
        let valid_req: Vec<&str> = requested
            .iter()
            .map(String::as_str)
            .filter(|id| current_set.contains(id) && seen.insert(*id))
            .collect();

        if valid_req.is_empty() {
            return Ok(());
        }

        let req_set: std::collections::HashSet<&str> = valid_req.iter().copied().collect();
        let mut req_iter = valid_req.into_iter();
        let mut merged = Vec::with_capacity(current.len());
        for id in &current {
            if req_set.contains(id.as_str()) {
                if let Some(next_id) = req_iter.next() {
                    merged.push(next_id);
                }
            } else {
                merged.push(id.as_str());
            }
        }

        for (idx, id) in merged.into_iter().enumerate() {
            tx.execute(
                "UPDATE devices SET sort_order = ?1 WHERE id = ?2",
                params![idx as i64, id],
            )?;
        }
        Ok(())
    })
    .await
}

fn unsupported_probe_summary(reason: &str) -> DeviceProbeSummaryDto {
    DeviceProbeSummaryDto {
        supported: false,
        host_supported: false,
        enabled: false,
        host_enabled: false,
        status: ProbeStatus::Unsupported,
        reason: Some(reason.to_owned()),
        revision: 0,
        applied_revision: None,
        last_sample_at: None,
        tcp_summary: None,
        targets: Vec::new(),
        latest_host: None,
    }
}
