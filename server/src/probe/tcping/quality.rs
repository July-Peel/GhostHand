//! TCPing history queries and HTTP DTO builders (`DeviceProbeSummaryDto`, `DeviceProbeDetailDto`,
//! `TcpTargetHistoryDto`) matching Stage 2 Web frontend contracts.

use gh_probe::{compute_window_stats, derive_probe_status, format_endpoint, ProbeEligibility, TcpSample, TcpWindowStats};
use gh_protocol::{now_unix_ms, ProbeActualFamily, ProbeFamily, ProbeStatus, TcpOutcome};
use rusqlite::params;
use serde::Serialize;

use crate::db::{DbError, SqliteStore};
use crate::probe::access::AuthorizedProbeDevice;
use crate::probe::dispatch::ProbeRuntimeRegistry;
use crate::probe::host::HostSnapshotDto;
use crate::probe::targets::{list_device_targets, StoredProbeTarget};
use crate::probe::retention::{MINUTE_RETENTION_MS, RAW_RETENTION_MS};
use crate::probe::tcping::rollup::{align_bucket, history_step_ms, STEP_1H_MS, STEP_1M_MS};
use crate::probe::tcping::window::{parse_actual_family, parse_outcome, TcpWindowCache};

pub const MAX_HISTORY_POINTS: usize = 1_440;

#[derive(Debug, Clone, Serialize)]
pub struct DeviceTcpSummaryDto {
    pub enabled_target_count: usize,
    pub abnormal_target_count: usize,
    pub representative_target_id: Option<String>,
    pub representative_label: Option<String>,
    pub representative_endpoint: Option<String>,
    pub latest_outcome: Option<TcpOutcome>,
    pub current_latency_us: Option<u64>,
    pub last_ok_at: Option<i64>,
    pub last_ok_latency_us: Option<u64>,
    pub timeout_rate_pct: Option<f64>,
    pub failure_rate_pct: Option<f64>,
    pub timeout_n: u64,
    pub connection_n: u64,
    pub window_ms: i64,
    pub sparkline_ms: Vec<Option<f64>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CardBarPointDto {
    pub ts: i64,
    pub outcome: TcpOutcome,
    pub latency_ms: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceCardTargetDto {
    pub target_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset_id: Option<String>,
    pub label: String,
    pub endpoint: String,
    pub color: String,
    pub latest_outcome: Option<TcpOutcome>,
    pub current_latency_us: Option<u64>,
    pub last_ok_latency_us: Option<u64>,
    pub timeout_rate_pct: Option<f64>,
    pub failure_rate_pct: Option<f64>,
    pub recent_bars: Vec<CardBarPointDto>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceProbeSummaryDto {
    pub supported: bool,
    pub host_supported: bool,
    pub enabled: bool,
    pub host_enabled: bool,
    pub status: ProbeStatus,
    pub reason: Option<String>,
    pub revision: u64,
    pub applied_revision: Option<u64>,
    pub last_sample_at: Option<i64>,
    pub tcp_summary: Option<DeviceTcpSummaryDto>,
    pub targets: Vec<DeviceCardTargetDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_host: Option<HostSnapshotDto>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProbeTargetDto {
    pub target_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset_id: Option<String>,
    pub label: String,
    pub host: String,
    pub port: u16,
    pub family: ProbeFamily,
    pub interval_ms: u32,
    pub timeout_ms: u32,
    pub color: String,
    pub sort_order: i32,
    pub enabled: bool,
    pub retired_at: Option<i64>,
    pub effective_interval_ms: Option<u32>,
    pub apply_error_code: Option<String>,
    pub stats_5m: TcpWindowStats,
    pub sparkline_ms: Vec<Option<f64>>,
    pub recent_bars: Vec<CardBarPointDto>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceTcpSeriesItemDto {
    pub target_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset_id: Option<String>,
    pub label: String,
    pub endpoint: String,
    pub color: String,
    pub sort_order: i32,
    pub enabled: bool,
    pub retired_at: Option<i64>,
    pub step: &'static str,
    pub step_ms: Option<i64>,
    pub summary: TcpWindowStats,
    pub points: Vec<TcpHistoryPointDto>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceTcpSeriesDto {
    pub device_id: String,
    pub from: i64,
    pub to: i64,
    pub series: Vec<DeviceTcpSeriesItemDto>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceProbeDetailDto {
    pub device_id: String,
    pub supported: bool,
    pub host_supported: bool,
    pub enabled: bool,
    pub host_enabled: bool,
    pub period_ms: u32,
    pub status: ProbeStatus,
    pub reason: Option<String>,
    pub revision: u64,
    pub applied_revision: Option<u64>,
    pub running: bool,
    pub host_running: bool,
    pub last_sample_at: Option<i64>,
    pub sync_stage: &'static str,
    pub targets: Vec<ProbeTargetDto>,
    pub latest_host: Option<HostSnapshotDto>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TcpHistoryPointDto {
    pub ts: i64,
    pub ok_n: u64,
    pub timeout_n: u64,
    pub refused_n: u64,
    pub connect_error_n: u64,
    pub dns_error_n: u64,
    pub local_error_n: u64,
    pub connection_n: u64,
    pub avg_latency_us: Option<f64>,
    pub min_latency_us: Option<u64>,
    pub max_latency_us: Option<u64>,
    pub timeout_rate_pct: Option<f64>,
    pub failure_rate_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<TcpOutcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub family: Option<ProbeActualFamily>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_interval_ms: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TcpTargetHistoryDto {
    pub device_id: String,
    pub target_id: String,
    pub from: i64,
    pub to: i64,
    pub step: &'static str,
    pub step_ms: Option<i64>,
    pub full_raw_window: bool,
    pub unavailable_reason: Option<&'static str>,
    pub summary: TcpWindowStats,
    pub points: Vec<TcpHistoryPointDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Build the full `GET /api/devices/:device/probe` detail payload.
pub async fn build_device_probe_detail(
    main: &SqliteStore,
    runtime: &ProbeRuntimeRegistry,
    windows: &TcpWindowCache,
    auth_dev: &AuthorizedProbeDevice,
    latest_host: Option<HostSnapshotDto>,
) -> Result<DeviceProbeDetailDto, DbError> {
    let targets = list_device_targets(main, &auth_dev.device_id, false).await?;
    let rt = runtime.get(&auth_dev.device_id)
        .filter(|rt| rt.conn_gen == auth_dev.conn_gen && rt.revision == auth_dev.revision);
    let now = now_unix_ms();

    let mut target_dtos = Vec::with_capacity(targets.len());
    let mut last_sample_at: Option<i64> = None;
    let mut any_stale = false;

    for (idx, t) in targets.iter().enumerate() {
        let (mut stats, sparkline) = windows.stats_5m(&auth_dev.device_id, &t.target_id);
        let recent_bars = windows
            .recent_bars(&auth_dev.device_id, &t.target_id, 28)
            .into_iter()
            .map(|(ts, outcome, latency_ms)| CardBarPointDto {
                ts,
                outcome,
                latency_ms,
            })
            .collect();
        let observed_ts = stats
            .latest_at
            .or_else(|| windows.last_observed_at(&auth_dev.device_id, &t.target_id));
        if let Some(ts) = observed_ts {
            if t.enabled && t.retired_at.is_none() {
                last_sample_at = Some(last_sample_at.map_or(ts, |prev| prev.max(ts)));
            }
        }
        let eff_interval = rt
            .as_ref()
            .and_then(|r| r.target_effective_intervals.get(&t.target_id).copied())
            .or(stats.effective_interval_ms)
            .unwrap_or(t.interval_ms);
        let active = auth_dev.enabled && t.enabled && t.retired_at.is_none();
        let stale_after = i64::from(eff_interval) * 2 + 15_000;
        let stale = active && rt.as_ref().is_some_and(|r| {
            let since = observed_ts.unwrap_or(r.configured_at).max(r.configured_at);
            r.enabled && (now > r.lease_expires_at || now - since > stale_after)
        });
        any_stale |= stale;
        // A previous connection still contributes to the historical window,
        // but cannot supply the current latency on a new lease.
        if !active || stale || !rt.as_ref().is_some_and(|r| {
            r.running && !r.target_errors.contains_key(&t.target_id)
                && observed_ts.is_some_and(|ts| ts >= r.configured_at)
        }) {
            stats.current_latency_us = None;
        }
        let err_code = rt
            .as_ref()
            .and_then(|r| r.target_errors.get(&t.target_id).cloned());
        let color = crate::probe::presets::sanitize_hex_color(
            (!t.color.is_empty()).then_some(t.color.as_str()),
            idx,
        );
        target_dtos.push(ProbeTargetDto {
            target_id: t.target_id.clone(),
            preset_id: t.preset_id.clone(),
            label: t.label.clone(),
            host: t.host.clone(),
            port: t.port,
            family: t.family,
            interval_ms: t.interval_ms,
            timeout_ms: t.timeout_ms,
            color,
            sort_order: t.sort_order,
            enabled: t.enabled,
            retired_at: t.retired_at,
            effective_interval_ms: Some(eff_interval),
            apply_error_code: err_code,
            stats_5m: stats,
            sparkline_ms: sparkline,
            recent_bars,
        });
    }

    let has_enabled_targets = targets.iter().any(|t| t.enabled && t.retired_at.is_none());
    let running = rt.as_ref().map(|r| r.running).unwrap_or(false);
    let host_running = rt.as_ref().map(|r| r.host_running).unwrap_or(false);
    let err_code = rt.as_ref().and_then(|r| {
        if r.degraded { Some("metrics_unavailable") } else {
            r.error_code.as_deref().or_else(|| r.target_errors.values().next().map(String::as_str))
        }
    });
    let latest_host = latest_host.filter(|h| {
        host_running && h.revision == auth_dev.revision
            && now_unix_ms().saturating_sub(h.received_at) <= (i64::from(h.period_ms) * 3).max(15_000)
    });

    let supported = auth_dev.protocol_version >= 1
        && auth_dev.fields.iter().any(|f| f == "tcping_v1");
    let eligibility = if supported {
        ProbeEligibility::Eligible {
            host_supported: auth_dev.host_supported,
        }
    } else {
        ProbeEligibility::Denied(gh_probe::EligibilityDeniedReason::LegacyAgent)
    };

    let (status, reason) = derive_probe_status(
        eligibility,
        auth_dev.enabled,
        has_enabled_targets,
        auth_dev.host_enabled,
        running,
        any_stale,
        err_code,
    );

    let sync_stage = if !auth_dev.enabled {
        "disabled"
    } else if err_code.is_some() {
        "error"
    } else if any_stale {
        "stale"
    } else if auth_dev.applied_revision != Some(auth_dev.revision) || !rt.as_ref().is_some_and(|r| r.acknowledged) {
        "awaiting_apply"
    } else if (last_sample_at.is_none() && has_enabled_targets)
        || (host_running && latest_host.is_none()) {
        "awaiting_first_sample"
    } else if running {
        "measuring"
    } else {
        "saved"
    };

    Ok(DeviceProbeDetailDto {
        device_id: auth_dev.device_id.clone(),
        supported,
        host_supported: auth_dev.host_supported,
        enabled: auth_dev.enabled,
        host_enabled: auth_dev.host_enabled,
        period_ms: auth_dev.period_ms,
        status,
        reason: reason.map(str::to_owned),
        revision: auth_dev.revision,
        applied_revision: auth_dev.applied_revision,
        running,
        host_running,
        last_sample_at,
        sync_stage,
        targets: target_dtos,
        latest_host,
    })
}

/// Build compact `DeviceProbeSummaryDto` embedded inside `GET /api/devices` and `/api/probes/live`.
pub fn summarize_probe_detail(detail: &DeviceProbeDetailDto) -> DeviceProbeSummaryDto {
    // Preserve user-defined target order (`sort_order ASC, created_at ASC, target_id ASC`).
    let active: Vec<&ProbeTargetDto> = detail
        .targets
        .iter()
        .filter(|t| t.enabled && t.retired_at.is_none())
        .collect();

    let abnormal_count = active
        .iter()
        .filter(|t| matches!(t.stats_5m.latest_outcome, Some(o) if o != TcpOutcome::Ok))
        .count();

    let representative = active
        .iter()
        .find(|t| matches!(t.stats_5m.latest_outcome, Some(o) if o != TcpOutcome::Ok))
        .or_else(|| active.first())
        .copied();

    let tcp_summary = representative.map(|rep| DeviceTcpSummaryDto {
        enabled_target_count: active.len(),
        abnormal_target_count: abnormal_count,
        representative_target_id: Some(rep.target_id.clone()),
        representative_label: Some(rep.label.clone()),
        representative_endpoint: Some(format_endpoint(&rep.host, rep.port)),
        latest_outcome: rep.stats_5m.latest_outcome,
        current_latency_us: rep.stats_5m.current_latency_us,
        last_ok_at: rep.stats_5m.last_ok_at,
        last_ok_latency_us: rep.stats_5m.last_ok_latency_us,
        timeout_rate_pct: rep.stats_5m.timeout_rate_pct,
        failure_rate_pct: rep.stats_5m.failure_rate_pct,
        timeout_n: rep.stats_5m.timeout_n,
        connection_n: rep.stats_5m.connection_n,
        window_ms: crate::probe::tcping::window::WINDOW_5M_MS,
        sparkline_ms: rep.sparkline_ms.clone(),
    });

    let card_targets: Vec<DeviceCardTargetDto> = active
        .iter()
        .map(|t| DeviceCardTargetDto {
            target_id: t.target_id.clone(),
            preset_id: t.preset_id.clone(),
            label: t.label.clone(),
            endpoint: format_endpoint(&t.host, t.port),
            color: t.color.clone(),
            latest_outcome: t.stats_5m.latest_outcome,
            current_latency_us: t.stats_5m.current_latency_us,
            last_ok_latency_us: t.stats_5m.last_ok_latency_us,
            timeout_rate_pct: t.stats_5m.timeout_rate_pct,
            failure_rate_pct: t.stats_5m.failure_rate_pct,
            recent_bars: t.recent_bars.clone(),
        })
        .collect();

    DeviceProbeSummaryDto {
        supported: detail.supported,
        host_supported: detail.host_supported,
        enabled: detail.enabled,
        host_enabled: detail.host_enabled,
        status: detail.status,
        reason: detail.reason.clone(),
        revision: detail.revision,
        applied_revision: detail.applied_revision,
        last_sample_at: detail.last_sample_at,
        tcp_summary,
        targets: card_targets,
        latest_host: detail.latest_host.clone(),
    }
}

pub(crate) fn parse_raw_cursor(raw: &str) -> Option<(i64, i64, i64)> {
    let mut fields = raw.split(':');
    let ts = fields.next()?.parse().ok()?;
    let generation = fields.next()?.parse().ok()?;
    let number = fields.next()?.parse().ok()?;
    (ts >= 0 && generation >= 0 && number > 0 && fields.next().is_none())
        .then_some((ts, generation, number))
}

/// 查询 `[from, to)` 区间内的 TCPing 原始样本或聚合桶历史；支持游标翻页（T4 修复）。
pub async fn query_target_history(
    metrics: &SqliteStore,
    device_id: &str,
    target_id: &str,
    from: i64,
    to: i64,
    requested_step: &str,
    cursor: Option<&str>,
) -> Result<TcpTargetHistoryDto, DbError> {
    let span = to.saturating_sub(from);
    let now = now_unix_ms();
    let raw_cutoff = now - RAW_RETENTION_MS;
    let minute_cutoff = align_bucket(now - MINUTE_RETENTION_MS, STEP_1H_MS);
    let step = match requested_step {
        "raw" => "raw",
        "1h" => "1h",
        _ if from < minute_cutoff => "1h",
        "1m" => "1m",
        _ if span <= STEP_1H_MS && from >= raw_cutoff => "raw",
        _ if span <= RAW_RETENTION_MS => "1m",
        _ => "1h",
    };
    let dev = device_id.to_owned();
    let tid = target_id.to_owned();
    if step == "raw" {
        let (ts, generation, number) = match cursor {
            Some(raw) => parse_raw_cursor(raw).ok_or(rusqlite::Error::InvalidQuery)?,
            None => (-1, -1, -1),
        };
        let samples: Vec<TcpSample> = metrics
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT device_id, target_id, conn_gen, revision, sample_no,
                            sampled_at, received_at, family, effective_interval_ms,
                            outcome, latency_us, dns_us
                     FROM tcping_samples
                     WHERE device_id = ?1 AND target_id = ?2
                       AND received_at >= ?3 AND received_at < ?4
                       AND (received_at, conn_gen, sample_no) > (?5, ?6, ?7)
                     ORDER BY received_at, conn_gen, sample_no LIMIT ?8",
                )?;
                let rows = stmt.query_map(
                    params![dev, tid, from, to, ts, generation, number, (MAX_HISTORY_POINTS + 1) as i64],
                    map_raw_sample_row,
                )?;
                rows.collect()
            })
            .await?;

        let truncated = samples.len() > MAX_HISTORY_POINTS;
        let trimmed = if truncated {
            &samples[..MAX_HISTORY_POINTS]
        } else {
            &samples[..]
        };
        let next_cursor = if truncated {
            trimmed.last().map(|s| format!("{}:{}:{}", s.received_at, s.conn_gen, s.sample_no))
        } else {
            None
        };

        let mut summary = compute_window_stats(trimmed);
        let full_raw_window = !truncated && cursor.is_none() && from >= raw_cutoff;
        if !full_raw_window {
            summary.p95_latency_us = None;
            summary.jitter_us = None;
            summary.jitter_pair_n = 0;
        }
        let points: Vec<TcpHistoryPointDto> = trimmed
            .iter()
            .map(|s| {
                let conn_n = s.outcome.counts_in_connection_n() as u64;
                let ok_n = (s.outcome == TcpOutcome::Ok) as u64;
                let timeout_n = (s.outcome == TcpOutcome::Timeout) as u64;
                let refused_n = (s.outcome == TcpOutcome::Refused) as u64;
                let connect_n = (s.outcome == TcpOutcome::ConnectError) as u64;
                let dns_n = (s.outcome == TcpOutcome::DnsError) as u64;
                let local_n = (s.outcome == TcpOutcome::LocalError) as u64;
                TcpHistoryPointDto {
                    ts: s.received_at,
                    ok_n,
                    timeout_n,
                    refused_n,
                    connect_error_n: connect_n,
                    dns_error_n: dns_n,
                    local_error_n: local_n,
                    connection_n: conn_n,
                    avg_latency_us: s.latency_us.map(|v| v as f64),
                    min_latency_us: s.latency_us,
                    max_latency_us: s.latency_us,
                    timeout_rate_pct: if conn_n > 0 { Some((timeout_n * 100) as f64) } else { None },
                    failure_rate_pct: if conn_n > 0 { Some(((conn_n - ok_n) * 100) as f64) } else { None },
                    outcome: Some(s.outcome),
                    family: Some(s.family),
                    effective_interval_ms: Some(s.effective_interval_ms),
                }
            })
            .collect();

        return Ok(TcpTargetHistoryDto {
            device_id: device_id.to_owned(),
            target_id: target_id.to_owned(),
            from,
            to,
            step: "raw",
            step_ms: None,
            full_raw_window,
            unavailable_reason: if from < raw_cutoff {
                Some("raw_retention")
            } else if !full_raw_window {
                Some("paginated")
            } else {
                None
            },
            summary,
            points,
            next_cursor,
        });
    }

    let base = if step == "1m" { STEP_1M_MS } else { STEP_1H_MS };
    let step_ms = history_step_ms(from, to, base);
    // Whole minutes use the transactional aggregates. For partial minutes
    // inside raw retention, take only the actual samples within [from, to).
    let left = if from >= raw_cutoff && from % STEP_1M_MS != 0 {
        align_bucket(from, STEP_1M_MS).saturating_add(STEP_1M_MS)
    } else {
        from
    };
    let right = if align_bucket(to, STEP_1M_MS) >= raw_cutoff {
        align_bucket(to, STEP_1M_MS)
    } else {
        to
    };
    let points: Vec<TcpHistoryPointDto> = metrics
        .read(move |conn| {
            let mut stmt = conn.prepare(
                "WITH source AS (
                    SELECT bucket_ms, ok_n, timeout_n, refused_n, connect_error_n,
                           dns_error_n, local_error_n, latency_sum_us, latency_min_us, latency_max_us
                    FROM tcping_buckets
                    WHERE device_id = ?1 AND target_id = ?2 AND bucket_ms >= ?4 AND bucket_ms < ?5
                      AND ((step_ms = 3600000 AND bucket_ms < ?6)
                        OR (step_ms = 60000 AND bucket_ms >= ?6))
                    UNION ALL
                    SELECT received_at, outcome='ok', outcome='timeout', outcome='refused',
                           outcome='connect_error', outcome='dns_error', outcome='local_error',
                           COALESCE(latency_us, 0), latency_us, latency_us
                    FROM tcping_samples
                    WHERE device_id = ?1 AND target_id = ?2 AND received_at >= ?7 AND received_at < ?8
                      AND (received_at < ?4 OR received_at >= ?5)
                 )
                 SELECT (bucket_ms / ?3) * ?3 AS ts, SUM(ok_n), SUM(timeout_n), SUM(refused_n),
                        SUM(connect_error_n), SUM(dns_error_n), SUM(local_error_n),
                        SUM(latency_sum_us), MIN(latency_min_us), MAX(latency_max_us)
                 FROM source GROUP BY ts ORDER BY ts",
            )?;
            let rows = stmt.query_map(
                params![dev, tid, step_ms, left, right, minute_cutoff, from, to],
                |r| {
                    let ts: i64 = r.get(0)?;
                    let ok_n = r.get::<_, i64>(1)? as u64;
                    let timeout_n = r.get::<_, i64>(2)? as u64;
                    let refused_n = r.get::<_, i64>(3)? as u64;
                    let connect_n = r.get::<_, i64>(4)? as u64;
                    let dns_n = r.get::<_, i64>(5)? as u64;
                    let local_n = r.get::<_, i64>(6)? as u64;
                    let lat_sum = r.get::<_, i64>(7)? as u64;
                    let lat_min = r.get::<_, Option<i64>>(8)?.map(|v| v as u64);
                    let lat_max = r.get::<_, Option<i64>>(9)?.map(|v| v as u64);
                    let conn_n = ok_n + timeout_n + refused_n + connect_n;
                    Ok(TcpHistoryPointDto {
                        ts,
                        ok_n,
                        timeout_n,
                        refused_n,
                        connect_error_n: connect_n,
                        dns_error_n: dns_n,
                        local_error_n: local_n,
                        connection_n: conn_n,
                        avg_latency_us: if ok_n > 0 { Some((lat_sum as f64) / (ok_n as f64)) } else { None },
                        min_latency_us: lat_min,
                        max_latency_us: lat_max,
                        timeout_rate_pct: if conn_n > 0 { Some(100.0 * (timeout_n as f64) / (conn_n as f64)) } else { None },
                        failure_rate_pct: if conn_n > 0 { Some(100.0 * ((conn_n - ok_n) as f64) / (conn_n as f64)) } else { None },
                        outcome: None,
                        family: None,
                        effective_interval_ms: None,
                    })
                },
            )?;
            let mut list = Vec::new();
            for row in rows {
                list.push(row?);
            }
            Ok(list)
        })
        .await?;

    // Merge bucket counters before dividing for range-level summary (Stage 1 §4.4 & Stage 3 §3.4 #3).
    let mut ok_n = 0u64;
    let mut timeout_n = 0u64;
    let mut refused_n = 0u64;
    let mut connect_n = 0u64;
    let mut dns_n = 0u64;
    let mut local_n = 0u64;
    let mut lat_sum = 0.0f64;
    let mut min_lat: Option<u64> = None;
    let mut max_lat: Option<u64> = None;

    for p in &points {
        ok_n += p.ok_n;
        timeout_n += p.timeout_n;
        refused_n += p.refused_n;
        connect_n += p.connect_error_n;
        dns_n += p.dns_error_n;
        local_n += p.local_error_n;
        if let Some(avg) = p.avg_latency_us {
            lat_sum += avg * (p.ok_n as f64);
        }
        if let Some(m) = p.min_latency_us {
            min_lat = Some(min_lat.map_or(m, |cur| cur.min(m)));
        }
        if let Some(m) = p.max_latency_us {
            max_lat = Some(max_lat.map_or(m, |cur| cur.max(m)));
        }
    }
    let conn_n = ok_n + timeout_n + refused_n + connect_n;

    let summary = TcpWindowStats {
        ok_n,
        timeout_n,
        refused_n,
        connect_error_n: connect_n,
        dns_error_n: dns_n,
        local_error_n: local_n,
        connection_n: conn_n,
        timeout_rate_pct: if conn_n > 0 { Some(100.0 * (timeout_n as f64) / (conn_n as f64)) } else { None },
        failure_rate_pct: if conn_n > 0 { Some(100.0 * ((conn_n - ok_n) as f64) / (conn_n as f64)) } else { None },
        success_rate_pct: if conn_n > 0 { Some(100.0 * (ok_n as f64) / (conn_n as f64)) } else { None },
        latest_outcome: None,
        latest_at: points.last().map(|p| p.ts),
        current_latency_us: None,
        last_ok_at: None,
        last_ok_latency_us: None,
        min_latency_us: min_lat,
        avg_latency_us: if ok_n > 0 { Some(lat_sum / (ok_n as f64)) } else { None },
        max_latency_us: max_lat,
        // P95 and jitter are intentionally None for bucketed queries (Stage 3 §3.4 #4).
        p95_latency_us: None,
        jitter_us: None,
        jitter_pair_n: 0,
        effective_interval_ms: None,
    };

    Ok(TcpTargetHistoryDto {
        device_id: device_id.to_owned(),
        target_id: target_id.to_owned(),
        from,
        to,
        step,
        step_ms: Some(step_ms),
        full_raw_window: false,
        unavailable_reason: Some("aggregated"),
        summary,
        points,
        next_cursor: None,
    })
}

/// 将 `tcping_samples` 查询行映射为 `TcpSample`。
fn map_raw_sample_row(r: &rusqlite::Row<'_>) -> Result<TcpSample, rusqlite::Error> {
    Ok(TcpSample {
        device_id: r.get(0)?,
        target_id: r.get(1)?,
        conn_gen: r.get::<_, i64>(2)? as u64,
        revision: r.get::<_, i64>(3)? as u64,
        sample_no: r.get::<_, i64>(4)? as u64,
        sampled_at: r.get(5)?,
        received_at: r.get(6)?,
        family: parse_actual_family(&r.get::<_, String>(7)?),
        effective_interval_ms: r.get::<_, i64>(8)? as u32,
        outcome: parse_outcome(&r.get::<_, String>(9)?),
        latency_us: r.get::<_, Option<i64>>(10)?.map(|v| v as u64),
        dns_us: r.get::<_, Option<i64>>(11)?.map(|v| v as u64),
    })
}

/// Ensure an active (non-retired) target belongs to `device_id`.
pub async fn target_belongs_to_device(
    main: &SqliteStore,
    device_id: &str,
    target_id: &str,
) -> Result<Option<StoredProbeTarget>, DbError> {
    let all = list_device_targets(main, device_id, false).await?;
    Ok(all.into_iter().find(|t| t.target_id == target_id))
}

/// 批量查询设备下全部活跃 TCPing 目标在统一 `[from, to)` 区间内的延迟序列（供多曲线同图叠加渲染）。
pub async fn query_device_tcping_series(
    main: &SqliteStore,
    metrics: &SqliteStore,
    device_id: &str,
    from: i64,
    to: i64,
    requested_step: &str,
) -> Result<DeviceTcpSeriesDto, DbError> {
    let targets = list_device_targets(main, device_id, false).await?;
    let mut series = Vec::with_capacity(targets.len());
    for (idx, t) in targets.into_iter().enumerate() {
        let mut hist = query_target_history(
            metrics,
            device_id,
            &t.target_id,
            from,
            to,
            requested_step,
            None,
        )
        .await?;
        // 若原始采样页被截断，自动回退 1m 桶以覆盖完整区间。
        if requested_step == "auto" && hist.next_cursor.is_some() {
            hist = query_target_history(metrics, device_id, &t.target_id, from, to, "1m", None)
                .await?;
        }
        let color = crate::probe::presets::sanitize_hex_color(
            (!t.color.is_empty()).then_some(t.color.as_str()),
            idx,
        );
        series.push(DeviceTcpSeriesItemDto {
            target_id: t.target_id,
            preset_id: t.preset_id,
            label: t.label,
            endpoint: format_endpoint(&t.host, t.port),
            color,
            sort_order: t.sort_order,
            enabled: t.enabled,
            retired_at: t.retired_at,
            step: hist.step,
            step_ms: hist.step_ms,
            summary: hist.summary,
            points: hist.points,
        });
    }
    Ok(DeviceTcpSeriesDto {
        device_id: device_id.to_owned(),
        from,
        to,
        series,
    })
}
