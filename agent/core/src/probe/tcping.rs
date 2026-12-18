//! Pure-Rust asynchronous single-target TCPing measurement (Stage 4 C03.2).
//!
//! - Uses `tokio::net::TcpStream::connect` + `std::time::Instant` monotonic clock.
//! - Immediately drops the socket on establishment (no TLS/HTTP or business data).
//! - Separates `dns_us` from TCP connect `latency_us`.
//! - Never reports `latency_us` on non-OK outcomes (`latency_us = None`).

use std::io::ErrorKind;
use std::time::{Duration, Instant};

use gh_protocol::{
    now_unix_ms, ProbeActualFamily, ProbeTargetSpec, ProbeTcpResultPayload, TcpOutcome,
};
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::probe::resolver::{resolve_target_once, ResolveOutcome};

/// Execute exactly ONE TCPing measurement against `spec` and return the wire `ProbeTcpResultPayload`.
pub async fn measure_tcp_once(
    spec: &ProbeTargetSpec,
    revision: u64,
    sample_no: u64,
    effective_interval_ms: u32,
    allow_private: bool,
) -> ProbeTcpResultPayload {
    let sampled_at = now_unix_ms();

    let (addr, actual_family, dns_us) = match resolve_target_once(
        &spec.host,
        spec.port,
        spec.family,
        allow_private,
    )
    .await
    {
        ResolveOutcome::Resolved {
            addr,
            actual_family,
            dns_us,
        } => (addr, actual_family, dns_us),
        ResolveOutcome::DnsError { dns_us, .. } => {
            return ProbeTcpResultPayload {
                target_id: spec.target_id.clone(),
                revision,
                sample_no,
                sampled_at,
                outcome: TcpOutcome::DnsError,
                latency_us: None,
                dns_us,
                family: ProbeActualFamily::Unknown,
                effective_interval_ms,
            };
        }
        ResolveOutcome::PolicyDenied { dns_us, .. } => {
            return ProbeTcpResultPayload {
                target_id: spec.target_id.clone(),
                revision,
                sample_no,
                sampled_at,
                outcome: TcpOutcome::LocalError,
                latency_us: None,
                dns_us,
                family: ProbeActualFamily::Unknown,
                effective_interval_ms,
            };
        }
    };

    let connect_deadline = Duration::from_millis(spec.timeout_ms as u64);
    let started = Instant::now();
    let conn_res = timeout(connect_deadline, TcpStream::connect(addr)).await;
    let elapsed_us = started.elapsed().as_micros().min(u64::MAX as u128) as u64;

    let (outcome, latency_us) = match conn_res {
        Ok(Ok(stream)) => {
            // Immediately close without exchanging any bytes.
            drop(stream);
            (TcpOutcome::Ok, Some(elapsed_us))
        }
        Err(_) => (TcpOutcome::Timeout, None),
        Ok(Err(err)) => (classify_io_error(&err), None),
    };

    ProbeTcpResultPayload {
        target_id: spec.target_id.clone(),
        revision,
        sample_no,
        sampled_at,
        outcome,
        latency_us,
        dns_us,
        family: actual_family,
        effective_interval_ms,
    }
}

pub fn classify_io_error(err: &std::io::Error) -> TcpOutcome {
    match err.kind() {
        ErrorKind::TimedOut => TcpOutcome::Timeout,
        ErrorKind::ConnectionRefused => TcpOutcome::Refused,
        ErrorKind::PermissionDenied | ErrorKind::InvalidInput => TcpOutcome::LocalError,
        _ => TcpOutcome::ConnectError,
    }
}
