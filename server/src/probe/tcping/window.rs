//! In-memory 5-minute sliding window cache per `(device_id, target_id)` with cold-start DB hydration.

use std::collections::{HashMap, VecDeque};
use std::sync::RwLock;

use gh_probe::{compute_window_stats, TcpSample, TcpWindowStats};
use gh_protocol::{now_unix_ms, ProbeActualFamily, TcpOutcome};
use rusqlite::params;

use crate::db::{DbError, SqliteStore};

pub const WINDOW_5M_MS: i64 = 5 * 60 * 1000;
const MAX_WINDOW_SAMPLES: usize = 128;

/// 每 `(device_id, target_id)` 的 5 分钟滑动窗口缓存及独立最后观测时间表（T4 修复：超 5 分钟断流仍可判 stale）。
#[derive(Default)]
pub struct TcpWindowCache {
    windows: RwLock<HashMap<(String, String), VecDeque<TcpSample>>>,
    last_observed: RwLock<HashMap<(String, String), i64>>,
}

impl TcpWindowCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_sample(&self, sample: TcpSample) {
        let key = (sample.device_id.clone(), sample.target_id.clone());
        let cutoff = sample.received_at - WINDOW_5M_MS;
        self.last_observed
            .write()
            .expect("tcp last_observed lock")
            .entry(key.clone())
            .and_modify(|ts| *ts = (*ts).max(sample.received_at))
            .or_insert(sample.received_at);
        let mut map = self.windows.write().expect("tcp window lock");
        let dq = map.entry(key).or_default();
        dq.push_back(sample);
        while dq.len() > MAX_WINDOW_SAMPLES
            || dq.front().map(|s| s.received_at < cutoff).unwrap_or(false)
        {
            dq.pop_front();
        }
    }

    /// 读取该目标独立保存的最近一次观测时间戳（即使 5 分钟滑动窗口已滑空仍可保留，T4 修复）。
    pub fn last_observed_at(&self, device_id: &str, target_id: &str) -> Option<i64> {
        self.last_observed
            .read()
            .expect("tcp last_observed lock")
            .get(&(device_id.to_owned(), target_id.to_owned()))
            .copied()
    }

    pub fn snapshot_samples(&self, device_id: &str, target_id: &str, now_ms: i64) -> Vec<TcpSample> {
        let cutoff = now_ms - WINDOW_5M_MS;
        let map = self.windows.read().expect("tcp window lock");
        map.get(&(device_id.to_owned(), target_id.to_owned()))
            .map(|dq| {
                dq.iter()
                    .filter(|s| s.received_at >= cutoff)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn stats_5m(&self, device_id: &str, target_id: &str) -> (TcpWindowStats, Vec<Option<f64>>) {
        let samples = self.snapshot_samples(device_id, target_id, now_unix_ms());
        let stats = compute_window_stats(&samples);
        let sparkline: Vec<Option<f64>> = samples
            .iter()
            .rev()
            .take(20)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|s| s.latency_us.map(|us| (us as f64) / 1000.0))
            .collect();
        (stats, sparkline)
    }

    /// 返回该目标最近 `limit` 个采样点的紧凑状态与延迟（供首页设备卡片竖条可视化使用）。
    pub fn recent_bars(
        &self,
        device_id: &str,
        target_id: &str,
        limit: usize,
    ) -> Vec<(i64, TcpOutcome, Option<f64>)> {
        let samples = self.snapshot_samples(device_id, target_id, now_unix_ms());
        samples
            .iter()
            .rev()
            .take(limit)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|s| {
                (
                    s.received_at,
                    s.outcome,
                    s.latency_us.map(|us| (us as f64) / 1000.0),
                )
            })
            .collect()
    }

    pub fn clear_device(&self, device_id: &str) {
        let mut map = self.windows.write().expect("tcp window lock");
        map.retain(|(dev, _), _| dev != device_id);
        self.last_observed
            .write()
            .expect("tcp last_observed lock")
            .retain(|(dev, _), _| dev != device_id);
    }

    pub fn clear_target(&self, device_id: &str, target_id: &str) {
        let key = (device_id.to_owned(), target_id.to_owned());
        self.windows.write().expect("tcp window lock").remove(&key);
        self.last_observed
            .write()
            .expect("tcp last_observed lock")
            .remove(&key);
    }

    /// Rehydrate recent 5-minute windows from `metrics.db` on server startup (Stage 3 §3.4 #5).
    pub async fn hydrate_from_metrics(&self, metrics: &SqliteStore) -> Result<usize, DbError> {
        let cutoff = now_unix_ms() - WINDOW_5M_MS;
        let rows: Vec<TcpSample> = metrics
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT device_id, target_id, conn_gen, revision, sample_no,
                            sampled_at, received_at, family, effective_interval_ms,
                            outcome, latency_us, dns_us
                     FROM tcping_samples
                     WHERE received_at >= ?1
                     ORDER BY received_at ASC, conn_gen ASC, sample_no ASC",
                )?;
                let mapped = stmt.query_map(params![cutoff], |r| {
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
                })?;
                let mut out = Vec::new();
                for item in mapped {
                    out.push(item?);
                }
                Ok(out)
            })
            .await?;

        let count = rows.len();
        for sample in rows {
            self.push_sample(sample);
        }
        Ok(count)
    }
}

pub fn outcome_to_str(o: TcpOutcome) -> &'static str {
    match o {
        TcpOutcome::Ok => "ok",
        TcpOutcome::Timeout => "timeout",
        TcpOutcome::Refused => "refused",
        TcpOutcome::ConnectError => "connect_error",
        TcpOutcome::DnsError => "dns_error",
        TcpOutcome::LocalError => "local_error",
    }
}

pub fn parse_outcome(s: &str) -> TcpOutcome {
    match s {
        "ok" => TcpOutcome::Ok,
        "timeout" => TcpOutcome::Timeout,
        "refused" => TcpOutcome::Refused,
        "connect_error" => TcpOutcome::ConnectError,
        "dns_error" => TcpOutcome::DnsError,
        _ => TcpOutcome::LocalError,
    }
}

pub fn actual_family_to_str(f: ProbeActualFamily) -> &'static str {
    match f {
        ProbeActualFamily::Ipv4 => "ipv4",
        ProbeActualFamily::Ipv6 => "ipv6",
        ProbeActualFamily::Unknown => "unknown",
    }
}

pub fn parse_actual_family(s: &str) -> ProbeActualFamily {
    match s {
        "ipv4" => ProbeActualFamily::Ipv4,
        "ipv6" => ProbeActualFamily::Ipv6,
        _ => ProbeActualFamily::Unknown,
    }
}
