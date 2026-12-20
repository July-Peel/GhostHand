//! Retention pruning (raw 24h, 1m 7d, 1h 90d) and idempotent cross-DB device purge queue
//! (Stage 3 §3.4 #6 & §3.5 #7).

use gh_protocol::now_unix_ms;
use rusqlite::params;

use crate::db::{DbError, DbStores, SqliteStore};
use crate::probe::dispatch::ProbeRuntimeRegistry;
use crate::probe::host::{recompute_closed_host_hours, HostStateCache};
use crate::probe::live::ProbeLiveHub;
use crate::probe::tcping::rollup::{recompute_closed_tcping_hours, STEP_1H_MS, STEP_1M_MS};
use crate::probe::tcping::window::TcpWindowCache;

pub const RAW_RETENTION_MS: i64 = 24 * 3600 * 1000;
pub const MINUTE_RETENTION_MS: i64 = 7 * 24 * 3600 * 1000;
pub const HOUR_RETENTION_MS: i64 = 90 * 24 * 3600 * 1000;

/// Enqueue a deleted device in `probe_purge_queue` (same tx as device deletion or immediately after).
pub fn enqueue_device_purge_in_tx(
    tx: &rusqlite::Transaction<'_>,
    device_id: &str,
    now: i64,
) -> Result<(), rusqlite::Error> {
    tx.execute(
        "INSERT INTO probe_purge_queue(device_id, requested_at, attempts, next_attempt_at)
         VALUES (?1, ?2, 0, ?2)
         ON CONFLICT(device_id) DO UPDATE SET next_attempt_at = MIN(next_attempt_at, excluded.next_attempt_at)",
        params![device_id, now],
    )?;
    Ok(())
}

/// Process due entries in `probe_purge_queue` idempotently across both databases.
pub async fn process_purge_queue(
    stores: &DbStores,
    runtime: &ProbeRuntimeRegistry,
    windows: &TcpWindowCache,
    host_cache: &HostStateCache,
    live: &ProbeLiveHub,
) -> Result<usize, DbError> {
    let Some(metrics) = &stores.metrics else {
        return Ok(0);
    };
    let now = now_unix_ms();
    let due: Vec<String> = stores
        .main
        .read(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT device_id FROM probe_purge_queue WHERE next_attempt_at <= ?1 LIMIT 32",
            )?;
            let rows = stmt.query_map(params![now], |r| r.get::<_, String>(0))?;
            let mut list = Vec::new();
            for item in rows {
                list.push(item?);
            }
            Ok(list)
        })
        .await?;

    let mut purged = 0usize;
    for device_id in due {
        runtime.invalidate(&device_id);
        windows.clear_device(&device_id);
        host_cache.clear_device(&device_id);
        live.publish_reset(&device_id);

        let dev = device_id.clone();
        match metrics
            .write(move |tx| {
                tx.execute("DELETE FROM tcping_samples WHERE device_id = ?1", params![dev])?;
                tx.execute("DELETE FROM tcping_buckets WHERE device_id = ?1", params![dev])?;
                tx.execute("DELETE FROM metric_buckets WHERE device_id = ?1", params![dev])?;
                tx.execute("DELETE FROM metric_cursor WHERE device_id = ?1", params![dev])?;
                Ok(())
            })
            .await
        {
            Ok(()) => {
                let dev_done = device_id.clone();
                stores
                    .main
                    .write(move |tx| {
                        tx.execute(
                            "DELETE FROM probe_purge_queue WHERE device_id = ?1",
                            params![dev_done],
                        )?;
                        Ok(())
                    })
                    .await?;
                purged += 1;
            }
            Err(err) => {
                let dev_fail = device_id.clone();
                let msg = err.to_string();
                let retry_at = now_unix_ms() + 60_000;
                let _ = stores
                    .main
                    .write(move |tx| {
                        tx.execute(
                            "UPDATE probe_purge_queue
                             SET attempts = attempts + 1, next_attempt_at = ?1, last_error = ?2
                             WHERE device_id = ?3",
                            params![retry_at, msg, dev_fail],
                        )?;
                        Ok(())
                    })
                    .await;
            }
        }
    }
    Ok(purged)
}

/// Keep the entire hour at the retention boundary. Never recompute an hour
/// from the remaining fraction of its minutes after pruning.
pub async fn run_retention_sweep(metrics: &SqliteStore) -> Result<(), DbError> {
    let now = now_unix_ms();
    let to_hour = now / STEP_1H_MS * STEP_1H_MS;
    let min_cutoff = to_hour - MINUTE_RETENTION_MS;
    let hour_cutoff = to_hour - HOUR_RETENTION_MS;
    let raw_cutoff = now - RAW_RETENTION_MS;
    // Catch up after long outages before deleting the source rows. Normally
    // this range contains just the hour about to expire, or no rows at all.
    for (start, end) in [(hour_cutoff, min_cutoff), (to_hour - 4 * STEP_1H_MS, to_hour)] {
        recompute_closed_tcping_hours(metrics, start, end).await?;
        recompute_closed_host_hours(metrics, start, end).await?;
    }

    metrics
        .write(move |tx| {
            tx.execute(
                "DELETE FROM tcping_samples WHERE received_at < ?1",
                params![raw_cutoff],
            )?;
            tx.execute(
                "DELETE FROM tcping_buckets WHERE step_ms = ?1 AND bucket_ms < ?2",
                params![STEP_1M_MS, min_cutoff],
            )?;
            tx.execute(
                "DELETE FROM tcping_buckets WHERE step_ms = ?1 AND bucket_ms < ?2",
                params![STEP_1H_MS, hour_cutoff],
            )?;
            tx.execute(
                "DELETE FROM metric_buckets WHERE step_ms = ?1 AND bucket_ms < ?2",
                params![STEP_1M_MS, min_cutoff],
            )?;
            tx.execute(
                "DELETE FROM metric_buckets WHERE step_ms = ?1 AND bucket_ms < ?2",
                params![STEP_1H_MS, hour_cutoff],
            )?;
            Ok(())
        })
        .await
}

/// Retired identifiers remain queryable until their final possible hour expires.
pub async fn prune_retired_targets(main: &SqliteStore) -> Result<(), DbError> {
    let cutoff = now_unix_ms() / STEP_1H_MS * STEP_1H_MS - HOUR_RETENTION_MS;
    main.write(move |tx| {
        tx.execute("DELETE FROM probe_targets WHERE enabled=0 AND retired_at < ?1", [cutoff])?;
        Ok(())
    }).await
}
