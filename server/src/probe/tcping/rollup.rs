//! Minute incremental bucket UPSERT and idempotent hourly bucket recomputation (Stage 3 §3.4 #3).

use gh_probe::TcpSample;
use gh_protocol::TcpOutcome;
use rusqlite::{params, Transaction};

use crate::db::{DbError, SqliteStore};

pub const STEP_1M_MS: i64 = 60_000;
pub const STEP_1H_MS: i64 = 3_600_000;

pub fn align_bucket(ts_ms: i64, step_ms: i64) -> i64 {
    ts_ms.div_euclid(step_ms) * step_ms
}

/// Keep the entire range within the chart budget, even for 90 days of hours.
/// All groups are aligned to the same epoch as their underlying buckets.
pub(crate) fn history_step_ms(from: i64, to: i64, base: i64) -> i64 {
    let count = (to.saturating_sub(1) / base - from / base + 1).max(1);
    let mut width = base * ((count + 1439) / 1440);
    while to.saturating_sub(1) / width - from / width >= 1440 {
        width += base;
    }
    width
}

/// Update the 1-minute bucket inside the same `metrics.db` transaction as the raw sample insert.
pub fn upsert_minute_bucket_in_tx(
    tx: &Transaction<'_>,
    sample: &TcpSample,
) -> Result<(), rusqlite::Error> {
    let bucket_ms = align_bucket(sample.received_at, STEP_1M_MS);
    let ok_inc = (sample.outcome == TcpOutcome::Ok) as i64;
    let timeout_inc = (sample.outcome == TcpOutcome::Timeout) as i64;
    let refused_inc = (sample.outcome == TcpOutcome::Refused) as i64;
    let connect_inc = (sample.outcome == TcpOutcome::ConnectError) as i64;
    let dns_inc = (sample.outcome == TcpOutcome::DnsError) as i64;
    let local_inc = (sample.outcome == TcpOutcome::LocalError) as i64;
    let lat_sum = if sample.outcome == TcpOutcome::Ok {
        sample.latency_us.unwrap_or(0) as i64
    } else {
        0
    };
    let lat_opt = if sample.outcome == TcpOutcome::Ok {
        sample.latency_us.map(|v| v as i64)
    } else {
        None
    };

    tx.execute(
        "INSERT INTO tcping_buckets(
            device_id, target_id, step_ms, bucket_ms,
            ok_n, timeout_n, refused_n, connect_error_n, dns_error_n, local_error_n,
            latency_sum_us, latency_min_us, latency_max_us
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12)
         ON CONFLICT(device_id, target_id, step_ms, bucket_ms) DO UPDATE SET
            ok_n = ok_n + excluded.ok_n,
            timeout_n = timeout_n + excluded.timeout_n,
            refused_n = refused_n + excluded.refused_n,
            connect_error_n = connect_error_n + excluded.connect_error_n,
            dns_error_n = dns_error_n + excluded.dns_error_n,
            local_error_n = local_error_n + excluded.local_error_n,
            latency_sum_us = latency_sum_us + excluded.latency_sum_us,
            latency_min_us = CASE
                WHEN latency_min_us IS NULL THEN excluded.latency_min_us
                WHEN excluded.latency_min_us IS NULL THEN latency_min_us
                ELSE MIN(latency_min_us, excluded.latency_min_us)
            END,
            latency_max_us = CASE
                WHEN latency_max_us IS NULL THEN excluded.latency_max_us
                WHEN excluded.latency_max_us IS NULL THEN latency_max_us
                ELSE MAX(latency_max_us, excluded.latency_max_us)
            END",
        params![
            sample.device_id,
            sample.target_id,
            STEP_1M_MS,
            bucket_ms,
            ok_inc,
            timeout_inc,
            refused_inc,
            connect_inc,
            dns_inc,
            local_inc,
            lat_sum,
            lat_opt
        ],
    )?;
    Ok(())
}

/// Idempotently recompute all closed hourly buckets (`step_ms = 3600000`) covering `[from_hour_ms, to_hour_ms)`
/// purely from 1-minute buckets (`step_ms = 60000`). Rerunning produces identical rows.
pub async fn recompute_closed_tcping_hours(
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
                "INSERT INTO tcping_buckets(
                    device_id, target_id, step_ms, bucket_ms,
                    ok_n, timeout_n, refused_n, connect_error_n, dns_error_n, local_error_n,
                    latency_sum_us, latency_min_us, latency_max_us
                 )
                 SELECT
                    device_id,
                    target_id,
                    ?1 AS step_ms,
                    (bucket_ms / ?1) * ?1 AS hour_bucket_ms,
                    SUM(ok_n),
                    SUM(timeout_n),
                    SUM(refused_n),
                    SUM(connect_error_n),
                    SUM(dns_error_n),
                    SUM(local_error_n),
                    SUM(latency_sum_us),
                    MIN(latency_min_us),
                    MAX(latency_max_us)
                 FROM tcping_buckets
                 WHERE step_ms = ?2 AND bucket_ms >= ?3 AND bucket_ms < ?4
                 GROUP BY device_id, target_id, hour_bucket_ms
                 ON CONFLICT(device_id, target_id, step_ms, bucket_ms) DO UPDATE SET
                    ok_n = excluded.ok_n,
                    timeout_n = excluded.timeout_n,
                    refused_n = excluded.refused_n,
                    connect_error_n = excluded.connect_error_n,
                    dns_error_n = excluded.dns_error_n,
                    local_error_n = excluded.local_error_n,
                    latency_sum_us = excluded.latency_sum_us,
                    latency_min_us = excluded.latency_min_us,
                    latency_max_us = excluded.latency_max_us",
                params![STEP_1H_MS, STEP_1M_MS, start, end],
            )?;
            Ok(changed)
        })
        .await
}
