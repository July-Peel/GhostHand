//! Time-weighted host resource bucket splitting (`metric_buckets`), hourly rollups, and history API
//! (Stage 3 §3.5).

use gh_protocol::{now_unix_ms, ProbeHostSamplePayload};
use rusqlite::{params, OptionalExtension};
use serde::Serialize;

use crate::db::{DbError, SqliteStore};
use crate::probe::host::cursor::{
    bounded_counter_delta, HostCursorState, HostSnapshotDto, HostStateCache,
};
use crate::probe::host::traffic::{
    add_daily_traffic_in_tx, read_device_traffic_totals_in_tx, MAX_GAP_TRAFFIC_DELTA_BYTES,
};
use crate::probe::tcping::rollup::{align_bucket, history_step_ms, STEP_1H_MS, STEP_1M_MS};

#[derive(Debug, Clone, Serialize)]
pub struct HostHistoryPointDto {
    pub ts: i64,
    pub cpu_pct: Option<f64>,
    pub mem_used_pct: Option<f64>,
    pub disk_used_pct: Option<f64>,
    pub rx_bps: Option<u64>,
    pub tx_bps: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HostMetricsHistoryDto {
    pub device_id: String,
    pub from: i64,
    pub to: i64,
    pub step: &'static str,
    pub step_ms: i64,
    pub points: Vec<HostHistoryPointDto>,
}

/// Split an interval `[t0, t1)` across 1-minute bucket boundaries into `(bucket_ms, duration_ms)`.
pub fn split_interval_by_minute(t0: i64, t1: i64) -> Vec<(i64, i64)> {
    if t1 <= t0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut cur = t0;
    while cur < t1 {
        let bucket = align_bucket(cur, STEP_1M_MS);
        let next_edge = bucket.saturating_add(STEP_1M_MS);
        let seg_end = t1.min(next_edge);
        out.push((bucket, seg_end - cur));
        cur = seg_end;
    }
    out
}

/// Ingest a validated `probe.sample` frame, update time-weighted `metric_buckets` + `metric_cursor`.
pub async fn ingest_host_sample(
    metrics: &SqliteStore,
    cache: &HostStateCache,
    device_id: &str,
    conn_gen: u64,
    payload: &ProbeHostSamplePayload,
) -> Result<Option<HostSnapshotDto>, DbError> {
    // Reject invalid ranges (Stage 3 §3.5 #1).
    if payload.sample_no == 0 || payload.sample_no > i64::MAX as u64
        || !(1000..=3_600_000).contains(&payload.period_ms)
        || payload.revision > i64::MAX as u64 || conn_gen > i64::MAX as u64
        || payload.counter_epoch.len() > 128 || payload.counter_epoch.chars().any(char::is_control)
        || payload.disk_total_bytes.is_some_and(|v| v > i64::MAX as u64)
    {
        return Ok(None);
    }
    if let Some(cpu) = payload.cpu_pct {
        if !cpu.is_finite() || !(0.0..=100.0).contains(&cpu) {
            return Ok(None);
        }
    }
    if let (Some(used), Some(total)) = (payload.mem_used_bytes, payload.mem_total_bytes) {
        if used > total {
            return Ok(None);
        }
    }
    if let (Some(used), Some(total)) = (payload.disk_used_bytes, payload.disk_total_bytes) {
        if used > total {
            return Ok(None);
        }
    }

    let now = now_unix_ms();
    let prev = cache.previous(device_id);
    if let Some((p, _)) = &prev {
        if conn_gen < p.conn_gen {
            return Ok(None);
        }
        if conn_gen == p.conn_gen && (payload.revision < p.revision || payload.sample_no <= p.sample_no) {
            return Ok(None);
        }
    }

    let mem_pct = match (payload.mem_used_bytes, payload.mem_total_bytes) {
        (Some(u), Some(t)) if t > 0 => Some(((u as f64) / (t as f64)) * 100.0),
        _ => None,
    };

    let mut snapshot = HostSnapshotDto {
        revision: payload.revision,
        sample_no: payload.sample_no,
        sampled_at: payload.sampled_at,
        received_at: now,
        period_ms: payload.period_ms,
        counter_epoch: payload.counter_epoch.clone(),
        cpu_pct: payload.cpu_pct,
        mem_used_bytes: payload.mem_used_bytes.map(|v| v.to_string()),
        mem_total_bytes: payload.mem_total_bytes.map(|v| v.to_string()),
        disk_used_bytes: payload.disk_used_bytes.map(|v| v.to_string()),
        disk_total_bytes: payload.disk_total_bytes.map(|v| v.to_string()),
        rx_total_bytes: payload.rx_total_bytes.map(|v| v.to_string()),
        tx_total_bytes: payload.tx_total_bytes.map(|v| v.to_string()),
        rx_bps: payload.rx_bps,
        tx_bps: payload.tx_bps,
        uptime_s: payload.uptime_s,
        today_rx_bytes: None,
        today_tx_bytes: None,
        month_rx_bytes: None,
        month_tx_bytes: None,
        traffic_total_rx_bytes: None,
        traffic_total_tx_bytes: None,
    };

    let mut segments: Vec<(i64, i64, f64, i64, Option<f64>, f64, i64, i64, i64, i64)> = Vec::new();
    if let Some((p, prior)) = &prev {
        let same_stream = p.conn_gen == conn_gen && p.revision == payload.revision
            && p.period_ms == payload.period_ms && p.sample_no.checked_add(1) == Some(payload.sample_no)
            && p.counter_epoch == payload.counter_epoch;
        let max_gap = ((payload.period_ms.max(1000) as i64) * 3).max(15_000);
        let dt = now - p.seen_at;
        let sample_dt = payload.sampled_at.saturating_sub(prior.sampled_at);
        if same_stream && dt > 0 && dt <= max_gap && sample_dt > 0 && sample_dt <= max_gap {
            // Reject implausibly large deltas before converting to signed SQLite
            // integers. Even a full hour of accepted samples must fit in i64.
            let same_epoch = !p.counter_epoch.is_empty();
            let max_bytes = ((i64::MAX as u128 * dt as u128) / STEP_1H_MS as u128).min(i64::MAX as u128) as u64;
            let drx = bounded_counter_delta(same_epoch, p.rx_total_bytes, payload.rx_total_bytes).filter(|v| *v <= max_bytes);
            let dtx = bounded_counter_delta(same_epoch, p.tx_total_bytes, payload.tx_total_bytes).filter(|v| *v <= max_bytes);
            let parts = split_interval_by_minute(p.seen_at, now);
            let total_ms = dt as u128;
            let mut rx_rem = drx.unwrap_or(0);
            let mut tx_rem = dtx.unwrap_or(0);

            for (idx, (bucket_ms, seg_ms)) in parts.iter().enumerate() {
                let is_last = idx + 1 == parts.len();
                let (rx_seg, tx_seg, net_valid) = if drx.is_some() && dtx.is_some() {
                    let r = if is_last {
                        rx_rem
                    } else {
                        let part = ((drx.unwrap_or(0) as u128 * (*seg_ms as u128)) / total_ms) as u64;
                        rx_rem = rx_rem.saturating_sub(part);
                        part
                    };
                    let t = if is_last {
                        tx_rem
                    } else {
                        let part = ((dtx.unwrap_or(0) as u128 * (*seg_ms as u128)) / total_ms) as u64;
                        tx_rem = tx_rem.saturating_sub(part);
                        part
                    };
                    (r as i64, t as i64, *seg_ms)
                } else {
                    (0, 0, 0)
                };

                let (cpu_ms, cpu_valid, cpu_peak) = match p.cpu_pct {
                    Some(v) => (v * (*seg_ms as f64), *seg_ms, Some(v)),
                    None => (0.0, 0, None),
                };
                let (mem_ms, mem_valid) = match p.mem_pct {
                    Some(v) => (v * (*seg_ms as f64), *seg_ms),
                    None => (0.0, 0),
                };
                segments.push((
                    *bucket_ms,
                    *seg_ms,
                    cpu_ms,
                    cpu_valid,
                    cpu_peak,
                    mem_ms,
                    mem_valid,
                    rx_seg,
                    tx_seg,
                    net_valid,
                ));
            }
        }
    }

    let dev = device_id.to_owned();
    let epoch = payload.counter_epoch.clone();
    let curr_rx = payload.rx_total_bytes;
    let curr_tx = payload.tx_total_bytes;
    let rx_str = curr_rx.map(|v| v.to_string());
    let tx_str = curr_tx.map(|v| v.to_string());
    let (disk_u, disk_t) = match (payload.disk_used_bytes, payload.disk_total_bytes) {
        (Some(u), Some(t)) if t > 0 => (Some(u as i64), Some(t as i64)),
        _ => (None, None),
    };
    let rev = payload.revision as i64;
    let sno = payload.sample_no as i64;

    let inserted_totals = metrics
        .write(move |tx| {
            let stale: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM metric_cursor WHERE device_id = ?1
                 AND (conn_gen > ?2 OR (conn_gen = ?2 AND (sample_no >= ?3 OR revision > ?4))))",
                params![dev, conn_gen as i64, sno, rev], |r| r.get(0),
            )?;
            if stale {
                return Ok(None);
            }
            let prev_db_cursor: Option<(Option<String>, Option<String>, Option<String>)> = tx
                .query_row(
                    "SELECT counter_epoch, rx_counter, tx_counter FROM metric_cursor WHERE device_id = ?1",
                    params![dev],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;

            let mut recorded_daily_from_segments = false;
            for (bms, cov, cpu_ms, cpu_v, cpu_pk, mem_ms, mem_v, rxb, txb, net_v) in segments {
                tx.execute(
                    "INSERT INTO metric_buckets(
                        device_id, step_ms, bucket_ms, samples, covered_ms,
                        cpu_pct_ms, cpu_valid_ms, cpu_peak_pct,
                        mem_pct_ms, mem_valid_ms,
                        disk_used_bytes, disk_total_bytes, disk_seen_ms,
                        rx_bytes, tx_bytes, net_valid_ms
                     ) VALUES (?1, ?2, ?3, 1, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
                     ON CONFLICT(device_id, step_ms, bucket_ms) DO UPDATE SET
                        samples = samples + 1,
                        covered_ms = MIN(step_ms, covered_ms + excluded.covered_ms),
                        cpu_pct_ms = cpu_pct_ms + excluded.cpu_pct_ms,
                        cpu_valid_ms = MIN(step_ms, cpu_valid_ms + excluded.cpu_valid_ms),
                        cpu_peak_pct = CASE
                            WHEN cpu_peak_pct IS NULL THEN excluded.cpu_peak_pct
                            WHEN excluded.cpu_peak_pct IS NULL THEN cpu_peak_pct
                            ELSE MAX(cpu_peak_pct, excluded.cpu_peak_pct)
                        END,
                        mem_pct_ms = mem_pct_ms + excluded.mem_pct_ms,
                        mem_valid_ms = MIN(step_ms, mem_valid_ms + excluded.mem_valid_ms),
                        disk_used_bytes = COALESCE(excluded.disk_used_bytes, disk_used_bytes),
                        disk_total_bytes = COALESCE(excluded.disk_total_bytes, disk_total_bytes),
                        disk_seen_ms = COALESCE(excluded.disk_seen_ms, disk_seen_ms),
                        rx_bytes = rx_bytes + excluded.rx_bytes,
                        tx_bytes = tx_bytes + excluded.tx_bytes,
                        net_valid_ms = MIN(step_ms, net_valid_ms + excluded.net_valid_ms)",
                    params![
                        dev,
                        STEP_1M_MS,
                        bms,
                        cov.min(STEP_1M_MS),
                        cpu_ms,
                        cpu_v.min(STEP_1M_MS),
                        cpu_pk,
                        mem_ms,
                        mem_v.min(STEP_1M_MS),
                        disk_u,
                        disk_t,
                        disk_u.map(|_| now),
                        rxb,
                        txb,
                        net_v.min(STEP_1M_MS),
                    ],
                )?;
                if net_v > 0 {
                    recorded_daily_from_segments = true;
                    add_daily_traffic_in_tx(tx, &dev, bms, rxb, txb, now)?;
                }
            }

            // Reconnect / server-restart catch-up: when the continuous minute-bucket stream had a
            // gap but the host OS kept the same `counter_epoch`, still credit the counter delta so
            // persistent daily/monthly traffic never drops bytes across brief outages or restarts.
            if !recorded_daily_from_segments && !epoch.is_empty() {
                if let Some((Some(prev_epoch), prev_rx_s, prev_tx_s)) = prev_db_cursor {
                    if prev_epoch == epoch {
                        let prev_rx = prev_rx_s.as_deref().and_then(|s| s.parse::<u64>().ok());
                        let prev_tx = prev_tx_s.as_deref().and_then(|s| s.parse::<u64>().ok());
                        let gap_rx = bounded_counter_delta(true, prev_rx, curr_rx)
                            .filter(|v| *v <= MAX_GAP_TRAFFIC_DELTA_BYTES);
                        let gap_tx = bounded_counter_delta(true, prev_tx, curr_tx)
                            .filter(|v| *v <= MAX_GAP_TRAFFIC_DELTA_BYTES);
                        if let (Some(drx), Some(dtx)) = (gap_rx, gap_tx) {
                            add_daily_traffic_in_tx(tx, &dev, now, drx as i64, dtx as i64, now)?;
                        }
                    }
                }
            }

            tx.execute(
                "INSERT INTO metric_cursor(
                    device_id, conn_gen, revision, sample_no,
                    counter_epoch, rx_counter, tx_counter, seen_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(device_id) DO UPDATE SET
                    conn_gen = excluded.conn_gen,
                    revision = excluded.revision,
                    sample_no = excluded.sample_no,
                    counter_epoch = excluded.counter_epoch,
                    rx_counter = excluded.rx_counter,
                    tx_counter = excluded.tx_counter,
                    seen_at = excluded.seen_at",
                params![dev, conn_gen as i64, rev, sno, epoch, rx_str, tx_str, now],
            )?;

            let totals = read_device_traffic_totals_in_tx(tx, &dev, now)?;
            Ok(Some(totals))
        })
        .await?;
    let Some(totals) = inserted_totals else {
        return Ok(None);
    };

    snapshot.today_rx_bytes = Some(totals.today_rx_bytes.to_string());
    snapshot.today_tx_bytes = Some(totals.today_tx_bytes.to_string());
    snapshot.month_rx_bytes = Some(totals.month_rx_bytes.to_string());
    snapshot.month_tx_bytes = Some(totals.month_tx_bytes.to_string());
    snapshot.traffic_total_rx_bytes = Some(totals.total_rx_bytes.to_string());
    snapshot.traffic_total_tx_bytes = Some(totals.total_tx_bytes.to_string());

    if !cache.set_cursor_and_latest(
        device_id,
        HostCursorState {
            conn_gen,
            revision: payload.revision,
            sample_no: payload.sample_no,
            counter_epoch: payload.counter_epoch.clone(),
            rx_total_bytes: payload.rx_total_bytes,
            tx_total_bytes: payload.tx_total_bytes,
            cpu_pct: payload.cpu_pct,
            mem_pct,
            seen_at: now,
            period_ms: payload.period_ms,
        },
        snapshot.clone(),
    ) { return Ok(None); }
    Ok(Some(snapshot))
}

pub async fn query_host_history(
    metrics: &SqliteStore,
    device_id: &str,
    from: i64,
    to: i64,
    requested_step: &str,
) -> Result<HostMetricsHistoryDto, DbError> {
    let cutoff = align_bucket(now_unix_ms() - crate::probe::MINUTE_RETENTION_MS, STEP_1H_MS);
    let step = match requested_step {
        "1h" => "1h",
        _ if from < cutoff => "1h",
        "1m" | "raw" => "1m",
        _ if to.saturating_sub(from) <= 24 * STEP_1H_MS => "1m",
        _ => "1h",
    };
    let base = if step == "1h" { STEP_1H_MS } else { STEP_1M_MS };
    let step_ms = history_step_ms(from, to, base);
    let dev = device_id.to_owned();

    let points: Vec<HostHistoryPointDto> = metrics
        .read(move |conn| {
            let mut stmt = conn.prepare(
                "WITH source AS (
                    SELECT *, (bucket_ms / ?2) * ?2 AS ts,
                           ROW_NUMBER() OVER (PARTITION BY bucket_ms / ?2
                               ORDER BY disk_seen_ms DESC, bucket_ms DESC) AS disk_rank
                    FROM metric_buckets
                    WHERE device_id = ?1 AND bucket_ms >= ?3 AND bucket_ms < ?4
                      AND ((step_ms = 3600000 AND bucket_ms < ?5)
                        OR (step_ms = 60000 AND bucket_ms >= ?5))
                 )
                 SELECT ts, SUM(cpu_pct_ms), SUM(cpu_valid_ms), SUM(mem_pct_ms), SUM(mem_valid_ms),
                        MAX(CASE WHEN disk_rank=1 THEN disk_used_bytes END),
                        MAX(CASE WHEN disk_rank=1 THEN disk_total_bytes END),
                        SUM(rx_bytes), SUM(tx_bytes), SUM(net_valid_ms)
                 FROM source GROUP BY ts ORDER BY ts",
            )?;
            let rows = stmt.query_map(params![dev, step_ms, from, to, cutoff], |r| {
                let ts: i64 = r.get(0)?;
                let cpu_ms: f64 = r.get(1)?;
                let cpu_v: i64 = r.get(2)?;
                let mem_ms: f64 = r.get(3)?;
                let mem_v: i64 = r.get(4)?;
                let disk_u: Option<i64> = r.get(5)?;
                let disk_t: Option<i64> = r.get(6)?;
                let rx_b: i64 = r.get(7)?;
                let tx_b: i64 = r.get(8)?;
                let net_v: i64 = r.get(9)?;

                let cpu_pct = if cpu_v > 0 { Some(cpu_ms / (cpu_v as f64)) } else { None };
                let mem_used_pct = if mem_v > 0 { Some(mem_ms / (mem_v as f64)) } else { None };
                let disk_used_pct = match (disk_u, disk_t) {
                    (Some(u), Some(t)) if t > 0 => Some((u as f64 / t as f64) * 100.0),
                    _ => None,
                };
                let (rx_bps, tx_bps) = if net_v > 0 {
                    (
                        Some(((rx_b as u128 * 8_000) / (net_v as u128)) as u64),
                        Some(((tx_b as u128 * 8_000) / (net_v as u128)) as u64),
                    )
                } else {
                    (None, None)
                };
                Ok(HostHistoryPointDto {
                    ts,
                    cpu_pct,
                    mem_used_pct,
                    disk_used_pct,
                    rx_bps,
                    tx_bps,
                })
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .await?;

    Ok(HostMetricsHistoryDto {
        device_id: device_id.to_owned(),
        from,
        to,
        step,
        step_ms,
        points,
    })
}

/// 幂等重算 `[from_hour_ms, to_hour_ms)` 区间内所有已关闭小时的主机资源小时桶（`step_ms = 3600000`，T4 修复）。
pub async fn recompute_closed_host_hours(
    metrics: &SqliteStore,
    from_hour_ms: i64,
    to_hour_ms: i64,
) -> Result<usize, DbError> {
    let start = align_bucket(from_hour_ms, STEP_1H_MS);
    let end = align_bucket(to_hour_ms, STEP_1H_MS);
    if end <= start {
        return Ok(0);
    }
    metrics
        .write(move |tx| {
            let changed = tx.execute(
                "INSERT INTO metric_buckets(
                    device_id, step_ms, bucket_ms, samples, covered_ms,
                    cpu_pct_ms, cpu_valid_ms, cpu_peak_pct,
                    mem_pct_ms, mem_valid_ms,
                    disk_used_bytes, disk_total_bytes, disk_seen_ms,
                    rx_bytes, tx_bytes, net_valid_ms
                 )
                 SELECT
                    device_id,
                    ?1 AS step_ms,
                    (bucket_ms / ?1) * ?1 AS hour_bucket_ms,
                    SUM(samples),
                    MIN(?1, SUM(covered_ms)),
                    SUM(cpu_pct_ms),
                    MIN(?1, SUM(cpu_valid_ms)),
                    MAX(cpu_peak_pct),
                    SUM(mem_pct_ms),
                    MIN(?1, SUM(mem_valid_ms)),
                    MAX(CASE WHEN disk_rank=1 THEN disk_used_bytes END),
                    MAX(CASE WHEN disk_rank=1 THEN disk_total_bytes END),
                    MAX(disk_seen_ms),
                    SUM(rx_bytes),
                    SUM(tx_bytes),
                    MIN(?1, SUM(net_valid_ms))
                 FROM (
                    SELECT *, ROW_NUMBER() OVER (
                        PARTITION BY device_id, bucket_ms / ?1
                        ORDER BY disk_seen_ms DESC, bucket_ms DESC
                    ) AS disk_rank
                    FROM metric_buckets
                    WHERE step_ms = ?2 AND bucket_ms >= ?3 AND bucket_ms < ?4
                 )
                 GROUP BY device_id, hour_bucket_ms
                 ON CONFLICT(device_id, step_ms, bucket_ms) DO UPDATE SET
                    samples = excluded.samples,
                    covered_ms = excluded.covered_ms,
                    cpu_pct_ms = excluded.cpu_pct_ms,
                    cpu_valid_ms = excluded.cpu_valid_ms,
                    cpu_peak_pct = excluded.cpu_peak_pct,
                    mem_pct_ms = excluded.mem_pct_ms,
                    mem_valid_ms = excluded.mem_valid_ms,
                    disk_used_bytes = excluded.disk_used_bytes,
                    disk_total_bytes = excluded.disk_total_bytes,
                    disk_seen_ms = excluded.disk_seen_ms,
                    rx_bytes = excluded.rx_bytes,
                    tx_bytes = excluded.tx_bytes,
                    net_valid_ms = excluded.net_valid_ms",
                params![STEP_1H_MS, STEP_1M_MS, start, end],
            )?;
            Ok(changed)
        })
        .await
}

#[cfg(test)]
mod tests {

    #[test]
    fn stage3_hand_check_time_weighted_cpu() {
        // 10s at 90% + 50s at 30% => (90*10000 + 30*50000)/60000 = 40.0%, peak = 90.0%
        let cpu_pct_ms = 90.0 * 10_000.0 + 30.0 * 50_000.0;
        let cpu_valid_ms = 60_000.0;
        let avg = cpu_pct_ms / cpu_valid_ms;
        assert!((avg - 40.0_f64).abs() < 1e-9);

    }
}
