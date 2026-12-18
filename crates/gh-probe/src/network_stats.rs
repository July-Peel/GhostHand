//! Canonical TCPing network quality statistics (Stage 1 §4.4).
//!
//! Both server rollups/queries and verification harnesses share these exact formulas.

use gh_protocol::{ProbeActualFamily, TcpOutcome};
use serde::{Deserialize, Serialize};

/// Single persisted or in-memory TCPing observation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TcpSample {
    pub device_id: String,
    pub target_id: String,
    pub conn_gen: u64,
    pub revision: u64,
    pub sample_no: u64,
    pub sampled_at: i64,
    pub received_at: i64,
    pub family: ProbeActualFamily,
    pub effective_interval_ms: u32,
    pub outcome: TcpOutcome,
    pub latency_us: Option<u64>,
    pub dns_us: Option<u64>,
}

/// Aggregated statistics for a window of raw TCPing samples (e.g. latest 5 minutes).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TcpWindowStats {
    pub ok_n: u64,
    pub timeout_n: u64,
    pub refused_n: u64,
    pub connect_error_n: u64,
    pub dns_error_n: u64,
    pub local_error_n: u64,
    /// Connection sample denominator `N = ok + timeout + refused + connect_error`.
    pub connection_n: u64,
    /// `100 * timeout_n / connection_n`, or `None` when `connection_n == 0`.
    pub timeout_rate_pct: Option<f64>,
    /// `100 * (connection_n - ok_n) / connection_n`, or `None` when `connection_n == 0`.
    pub failure_rate_pct: Option<f64>,
    /// `100 * ok_n / connection_n`, or `None` when `connection_n == 0`.
    pub success_rate_pct: Option<f64>,
    /// Latest sample outcome in the window (by chronological order).
    pub latest_outcome: Option<TcpOutcome>,
    /// Latest sample `received_at` timestamp (ms).
    pub latest_at: Option<i64>,
    /// Current latency (us): `Some` ONLY when the latest sample is `Ok`; otherwise `None`.
    pub current_latency_us: Option<u64>,
    /// Timestamp (ms) of the most recent `Ok` sample in this window.
    pub last_ok_at: Option<i64>,
    /// Latency (us) of the most recent `Ok` sample in this window (for display alongside current failure).
    pub last_ok_latency_us: Option<u64>,
    pub min_latency_us: Option<u64>,
    pub avg_latency_us: Option<f64>,
    pub max_latency_us: Option<u64>,
    pub p95_latency_us: Option<u64>,
    /// Mean absolute difference between consecutive valid `Ok` pairs; `None` if 0 valid pairs.
    pub jitter_us: Option<f64>,
    pub jitter_pair_n: u64,
    /// Most recent `effective_interval_ms` reported.
    pub effective_interval_ms: Option<u32>,
}

/// Time-bucket rollup row matching `metrics.db`'s `tcping_buckets`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TcpBucket {
    pub device_id: String,
    pub target_id: String,
    pub step_ms: i64,
    pub bucket_ms: i64,
    pub ok_n: u64,
    pub timeout_n: u64,
    pub refused_n: u64,
    pub connect_error_n: u64,
    pub dns_error_n: u64,
    pub local_error_n: u64,
    pub latency_sum_us: u64,
    pub latency_min_us: Option<u64>,
    pub latency_max_us: Option<u64>,
}

impl TcpBucket {
    pub fn empty(device_id: String, target_id: String, step_ms: i64, bucket_ms: i64) -> Self {
        Self {
            device_id,
            target_id,
            step_ms,
            bucket_ms,
            ok_n: 0,
            timeout_n: 0,
            refused_n: 0,
            connect_error_n: 0,
            dns_error_n: 0,
            local_error_n: 0,
            latency_sum_us: 0,
            latency_min_us: None,
            latency_max_us: None,
        }
    }

    pub fn add_sample(&mut self, sample: &TcpSample) {
        match sample.outcome {
            TcpOutcome::Ok => {
                self.ok_n += 1;
                if let Some(lat) = sample.latency_us {
                    self.latency_sum_us = self.latency_sum_us.saturating_add(lat);
                    self.latency_min_us = Some(self.latency_min_us.map_or(lat, |m| m.min(lat)));
                    self.latency_max_us = Some(self.latency_max_us.map_or(lat, |m| m.max(lat)));
                }
            }
            TcpOutcome::Timeout => self.timeout_n += 1,
            TcpOutcome::Refused => self.refused_n += 1,
            TcpOutcome::ConnectError => self.connect_error_n += 1,
            TcpOutcome::DnsError => self.dns_error_n += 1,
            TcpOutcome::LocalError => self.local_error_n += 1,
        }
    }

    pub fn connection_n(&self) -> u64 {
        self.ok_n + self.timeout_n + self.refused_n + self.connect_error_n
    }

    pub fn timeout_rate_pct(&self) -> Option<f64> {
        let n = self.connection_n();
        if n == 0 {
            None
        } else {
            Some(100.0 * (self.timeout_n as f64) / (n as f64))
        }
    }

    pub fn failure_rate_pct(&self) -> Option<f64> {
        let n = self.connection_n();
        if n == 0 {
            None
        } else {
            Some(100.0 * ((n - self.ok_n) as f64) / (n as f64))
        }
    }

    pub fn avg_latency_us(&self) -> Option<f64> {
        if self.ok_n == 0 {
            None
        } else {
            Some((self.latency_sum_us as f64) / (self.ok_n as f64))
        }
    }

    /// Merge another bucket's counters into `self` (for range aggregation).
    pub fn merge_from(&mut self, other: &TcpBucket) {
        self.ok_n += other.ok_n;
        self.timeout_n += other.timeout_n;
        self.refused_n += other.refused_n;
        self.connect_error_n += other.connect_error_n;
        self.dns_error_n += other.dns_error_n;
        self.local_error_n += other.local_error_n;
        self.latency_sum_us = self.latency_sum_us.saturating_add(other.latency_sum_us);
        if let Some(omin) = other.latency_min_us {
            self.latency_min_us = Some(self.latency_min_us.map_or(omin, |m| m.min(omin)));
        }
        if let Some(omax) = other.latency_max_us {
            self.latency_max_us = Some(self.latency_max_us.map_or(omax, |m| m.max(omax)));
        }
    }
}

/// Compute exact Stage 1 §4.4 window statistics from a slice of raw samples.
///
/// Samples are sorted internally by `(received_at, conn_gen, sample_no)` so callers do not need
/// to pre-sort. Jitter requires strict continuity: same `conn_gen`, `target_id`, `revision`,
/// actual `family`, `sample_no == prev.sample_no + 1`, and both outcomes `Ok`.
pub fn compute_window_stats(samples: &[TcpSample]) -> TcpWindowStats {
    if samples.is_empty() {
        return TcpWindowStats {
            ok_n: 0,
            timeout_n: 0,
            refused_n: 0,
            connect_error_n: 0,
            dns_error_n: 0,
            local_error_n: 0,
            connection_n: 0,
            timeout_rate_pct: None,
            failure_rate_pct: None,
            success_rate_pct: None,
            latest_outcome: None,
            latest_at: None,
            current_latency_us: None,
            last_ok_at: None,
            last_ok_latency_us: None,
            min_latency_us: None,
            avg_latency_us: None,
            max_latency_us: None,
            p95_latency_us: None,
            jitter_us: None,
            jitter_pair_n: 0,
            effective_interval_ms: None,
        };
    }

    let mut ordered: Vec<&TcpSample> = samples.iter().collect();
    ordered.sort_by_key(|s| (s.received_at, s.conn_gen, s.sample_no));

    let mut ok_n = 0u64;
    let mut timeout_n = 0u64;
    let mut refused_n = 0u64;
    let mut connect_error_n = 0u64;
    let mut dns_error_n = 0u64;
    let mut local_error_n = 0u64;

    let mut ok_latencies: Vec<u64> = Vec::new();
    let mut latency_sum_us = 0u128;
    let mut last_ok_at = None;
    let mut last_ok_latency_us = None;

    let mut jitter_diff_sum_us = 0u128;
    let mut jitter_pair_n = 0u64;
    let mut prev_sample: Option<&TcpSample> = None;

    for sample in &ordered {
        match sample.outcome {
            TcpOutcome::Ok => {
                ok_n += 1;
                if let Some(lat) = sample.latency_us {
                    ok_latencies.push(lat);
                    latency_sum_us += lat as u128;
                    last_ok_at = Some(sample.received_at);
                    last_ok_latency_us = Some(lat);

                    if let Some(prev) = prev_sample {
                        if prev.outcome == TcpOutcome::Ok
                            && prev.conn_gen == sample.conn_gen
                            && prev.target_id == sample.target_id
                            && prev.revision == sample.revision
                            && prev.family == sample.family
                            && sample.sample_no == prev.sample_no.saturating_add(1)
                        {
                            if let Some(prev_lat) = prev.latency_us {
                                jitter_diff_sum_us += lat.abs_diff(prev_lat) as u128;
                                jitter_pair_n += 1;
                            }
                        }
                    }
                }
            }
            TcpOutcome::Timeout => timeout_n += 1,
            TcpOutcome::Refused => refused_n += 1,
            TcpOutcome::ConnectError => connect_error_n += 1,
            TcpOutcome::DnsError => dns_error_n += 1,
            TcpOutcome::LocalError => local_error_n += 1,
        }
        prev_sample = Some(sample);
    }

    let connection_n = ok_n + timeout_n + refused_n + connect_error_n;
    let (timeout_rate_pct, failure_rate_pct, success_rate_pct) = if connection_n > 0 {
        let denom = connection_n as f64;
        (
            Some(100.0 * (timeout_n as f64) / denom),
            Some(100.0 * ((connection_n - ok_n) as f64) / denom),
            Some(100.0 * (ok_n as f64) / denom),
        )
    } else {
        (None, None, None)
    };

    let latest = ordered.last().copied();
    let latest_outcome = latest.map(|s| s.outcome);
    let latest_at = latest.map(|s| s.received_at);
    let current_latency_us = latest.and_then(|s| {
        if s.outcome == TcpOutcome::Ok {
            s.latency_us
        } else {
            None
        }
    });
    let effective_interval_ms = latest.map(|s| s.effective_interval_ms);

    ok_latencies.sort_unstable();
    let min_latency_us = ok_latencies.first().copied();
    let max_latency_us = ok_latencies.last().copied();
    let avg_latency_us = if !ok_latencies.is_empty() {
        Some((latency_sum_us as f64) / (ok_latencies.len() as f64))
    } else {
        None
    };
    let p95_latency_us = if !ok_latencies.is_empty() {
        // 1-indexed ceil(0.95 * ok) -> 0-indexed (ceil(95 * ok / 100) - 1)
        let rank_1 = (95 * ok_latencies.len()).div_ceil(100);
        let idx = rank_1.saturating_sub(1).min(ok_latencies.len() - 1);
        Some(ok_latencies[idx])
    } else {
        None
    };

    let jitter_us = if jitter_pair_n > 0 {
        Some((jitter_diff_sum_us as f64) / (jitter_pair_n as f64))
    } else {
        None
    };

    TcpWindowStats {
        ok_n,
        timeout_n,
        refused_n,
        connect_error_n,
        dns_error_n,
        local_error_n,
        connection_n,
        timeout_rate_pct,
        failure_rate_pct,
        success_rate_pct,
        latest_outcome,
        latest_at,
        current_latency_us,
        last_ok_at,
        last_ok_latency_us,
        min_latency_us,
        avg_latency_us,
        max_latency_us,
        p95_latency_us,
        jitter_us,
        jitter_pair_n,
        effective_interval_ms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(sample_no: u64, ts_offset_ms: i64, outcome: TcpOutcome, latency_us: Option<u64>) -> TcpSample {
        TcpSample {
            device_id: "dev_a".into(),
            target_id: "t1".into(),
            conn_gen: 3,
            revision: 7,
            sample_no,
            sampled_at: 1_800_000_000_000 + ts_offset_ms,
            received_at: 1_800_000_000_000 + ts_offset_ms,
            family: ProbeActualFamily::Ipv4,
            effective_interval_ms: 15_000,
            outcome,
            latency_us,
            dns_us: Some(2_000),
        }
    }

    /// Exact Stage 1 §4.4 fixed worked example:
    /// ok 20ms, ok 40ms, timeout, refused, dns_error (followed by sleep gap)
    /// -> N=4, timeout_rate=25%, failure_rate=50%, avg=30ms, p95=40ms, jitter=20ms,
    ///    dns_error=1, latest=dns_error, current=None, last_ok=40ms.
    #[test]
    fn stage1_fixed_worked_example_exact_assertions() {
        let samples = vec![
            mk(1, 0, TcpOutcome::Ok, Some(20_000)),
            mk(2, 15_000, TcpOutcome::Ok, Some(40_000)),
            mk(3, 30_000, TcpOutcome::Timeout, None),
            mk(4, 45_000, TcpOutcome::Refused, None),
            mk(5, 60_000, TcpOutcome::DnsError, None),
        ];
        let stats = compute_window_stats(&samples);
        assert_eq!(stats.connection_n, 4);
        assert_eq!(stats.ok_n, 2);
        assert_eq!(stats.timeout_n, 1);
        assert_eq!(stats.refused_n, 1);
        assert_eq!(stats.dns_error_n, 1);
        assert_eq!(stats.timeout_rate_pct, Some(25.0));
        assert_eq!(stats.failure_rate_pct, Some(50.0));
        assert_eq!(stats.success_rate_pct, Some(50.0));
        assert_eq!(stats.min_latency_us, Some(20_000));
        assert_eq!(stats.avg_latency_us, Some(30_000.0));
        assert_eq!(stats.max_latency_us, Some(40_000));
        assert_eq!(stats.p95_latency_us, Some(40_000));
        assert_eq!(stats.jitter_us, Some(20_000.0));
        assert_eq!(stats.jitter_pair_n, 1);
        assert_eq!(stats.latest_outcome, Some(TcpOutcome::DnsError));
        assert_eq!(stats.current_latency_us, None);
        assert_eq!(stats.last_ok_latency_us, Some(40_000));
    }

    #[test]
    fn dns_only_window_returns_none_for_rates_and_latency() {
        let samples = vec![mk(1, 0, TcpOutcome::DnsError, None)];
        let stats = compute_window_stats(&samples);
        assert_eq!(stats.connection_n, 0);
        assert_eq!(stats.dns_error_n, 1);
        assert_eq!(stats.timeout_rate_pct, None);
        assert_eq!(stats.failure_rate_pct, None);
        assert_eq!(stats.avg_latency_us, None);
        assert_eq!(stats.p95_latency_us, None);
        assert_eq!(stats.jitter_us, None);
    }

    #[test]
    fn jitter_breaks_on_sample_gap_or_family_change() {
        let mut s2 = mk(3, 30_000, TcpOutcome::Ok, Some(50_000)); // sample_no gap (1 -> 3)
        let s1 = mk(1, 0, TcpOutcome::Ok, Some(20_000));
        let stats_gap = compute_window_stats(&[s1.clone(), s2.clone()]);
        assert_eq!(stats_gap.jitter_us, None);

        s2.sample_no = 2;
        s2.family = ProbeActualFamily::Ipv6; // family changed
        let stats_family = compute_window_stats(&[s1, s2]);
        assert_eq!(stats_family.jitter_us, None);
    }
}
