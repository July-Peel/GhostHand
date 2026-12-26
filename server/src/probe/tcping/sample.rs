//! TCPing sample ingestion validation and atomic `tcping_samples` + minute `tcping_buckets` write
//! (Stage 3 §3.4 #1–3).

use gh_probe::TcpSample;
use gh_protocol::{now_unix_ms, ProbeTcpResultPayload, TcpOutcome};
use rusqlite::params;
use thiserror::Error;

use crate::db::{DbError, SqliteStore};
use crate::probe::dispatch::ProbeRuntimeRegistry;
use crate::probe::tcping::rollup::upsert_minute_bucket_in_tx;
use crate::probe::tcping::window::{actual_family_to_str, outcome_to_str, TcpWindowCache};

#[derive(Debug, Error)]
pub enum TcpIngestError {
    #[error("probe is not active or lease expired for device")]
    NotActive,
    #[error("stale connection generation or revision")]
    StaleGenerationOrRevision,
    #[error("target_id does not belong to active enabled targets of this device")]
    UnknownOrDisabledTarget,
    #[error("invalid sample payload: {0}")]
    InvalidPayload(&'static str),
    #[error("reported ok latency exceeds configured target timeout")]
    LatencyExceedsTimeout,
    #[error("database error: {0}")]
    Db(#[from] DbError),
}

/// Validate and persist a single `probe.tcp_result` frame from an authenticated peer.
/// Returns `Ok(Some(sample))` ONLY when a genuinely new row was inserted (deduplicated via PK).
pub async fn ingest_tcp_result(
    metrics: &SqliteStore,
    runtime: &ProbeRuntimeRegistry,
    windows: &TcpWindowCache,
    device_id: &str,
    conn_gen: u64,
    payload: &ProbeTcpResultPayload,
) -> Result<Option<TcpSample>, TcpIngestError> {
    payload
        .validate()
        .map_err(TcpIngestError::InvalidPayload)?;

    let now = now_unix_ms();
    let state = runtime.get(device_id).ok_or(TcpIngestError::NotActive)?;
    // 严格校验当前连接代与精确配置版本，同时拦截过旧与超前的 revision（T3 修复）。
    if !state.enabled || state.conn_gen != conn_gen || payload.revision != state.revision {
        return Err(TcpIngestError::StaleGenerationOrRevision);
    }
    if now > state.lease_expires_at {
        return Err(TcpIngestError::NotActive);
    }

    let target = state
        .allowed_targets
        .get(&payload.target_id)
        .ok_or(TcpIngestError::UnknownOrDisabledTarget)?;

    use gh_protocol::{ProbeActualFamily, ProbeFamily};
    if matches!((target.family, payload.family),
        (ProbeFamily::Ipv4, ProbeActualFamily::Ipv6) | (ProbeFamily::Ipv6, ProbeActualFamily::Ipv4))
        || (payload.family == ProbeActualFamily::Unknown && payload.outcome == TcpOutcome::Ok)
        || state.target_errors.contains_key(&payload.target_id)
        || payload.sample_no > i64::MAX as u64
        || payload.dns_us.is_some_and(|v| v > i64::MAX as u64)
    {
        return Err(TcpIngestError::InvalidPayload("invalid target family, state or numeric range"));
    }

    // Stage 3 §3.4 #1: ok latency must not exceed configured timeout_ms * 1000.
    if payload.outcome == TcpOutcome::Ok {
        let max_us = (target.timeout_ms as u64) * 1000;
        if let Some(lat) = payload.latency_us {
            if lat > max_us {
                return Err(TcpIngestError::LatencyExceedsTimeout);
            }
        }
    }

    let sample = TcpSample {
        device_id: device_id.to_owned(),
        target_id: payload.target_id.clone(),
        conn_gen,
        revision: payload.revision,
        sample_no: payload.sample_no,
        sampled_at: payload.sampled_at,
        received_at: now,
        family: payload.family,
        effective_interval_ms: payload.effective_interval_ms,
        outcome: payload.outcome,
        latency_us: payload.latency_us,
        dns_us: payload.dns_us,
    };

    let sample_for_db = sample.clone();
    let inserted = metrics
        .write(move |tx| {
            let changed = tx.execute(
                "INSERT INTO tcping_samples(
                    device_id, target_id, conn_gen, revision, sample_no,
                    sampled_at, received_at, family, effective_interval_ms,
                    outcome, latency_us, dns_us
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT(device_id, target_id, conn_gen, sample_no) DO NOTHING",
                params![
                    sample_for_db.device_id,
                    sample_for_db.target_id,
                    sample_for_db.conn_gen as i64,
                    sample_for_db.revision as i64,
                    sample_for_db.sample_no as i64,
                    sample_for_db.sampled_at,
                    sample_for_db.received_at,
                    actual_family_to_str(sample_for_db.family),
                    sample_for_db.effective_interval_ms as i64,
                    outcome_to_str(sample_for_db.outcome),
                    sample_for_db.latency_us.map(|v| v as i64),
                    sample_for_db.dns_us.map(|v| v as i64),
                ],
            )?;
            // Only genuinely inserted rows increment minute buckets (Stage 3 §3.4 #2).
            if changed > 0 {
                upsert_minute_bucket_in_tx(tx, &sample_for_db)?;
            }
            Ok(changed > 0)
        })
        .await?;

    if inserted {
        let still_allowed = runtime.get(device_id).is_some_and(|s| {
            s.enabled
                && s.conn_gen == conn_gen
                && s.revision == payload.revision
                && s.allowed_targets.contains_key(&payload.target_id)
        });
        if still_allowed {
            windows.push_sample(sample.clone());
        }
        Ok(Some(sample))
    } else {
        Ok(None)
    }
}
