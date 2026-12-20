//! Shared `/api/probes/live` SSE broadcaster (Stage 3 D06.2).
//! Emits `snapshot`, `probe.delta`, and `probe.reset` events cleanly separated from `/api/events`.

use std::collections::BTreeMap;

use gh_protocol::{ProbeActualFamily, TcpOutcome};
use serde::Serialize;
use tokio::sync::broadcast;

use crate::probe::tcping::DeviceProbeSummaryDto;
use crate::probe::host::HostSnapshotDto;

#[derive(Debug, Clone, Serialize)]
pub struct ProbeTcpDeltaDto {
    pub device_id: String,
    pub target_id: String,
    pub conn_gen: u64,
    pub revision: u64,
    pub sample_no: u64,
    pub sampled_at: i64,
    pub received_at: i64,
    pub outcome: TcpOutcome,
    pub latency_us: Option<u64>,
    pub dns_us: Option<u64>,
    pub family: ProbeActualFamily,
    pub effective_interval_ms: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<DeviceProbeSummaryDto>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProbeHostDeltaDto {
    pub device_id: String,
    pub conn_gen: u64,
    pub sample: HostSnapshotDto,
}

#[derive(Debug, Clone)]
pub enum ProbeLiveEvent {
    Snapshot {
        devices: BTreeMap<String, DeviceProbeSummaryDto>,
    },
    TcpDelta {
        kind: &'static str,
        tcp: ProbeTcpDeltaDto,
    },
    HostDelta {
        kind: &'static str,
        host: ProbeHostDeltaDto,
    },
    Reset {
        device_id: String,
    },
}

#[derive(Clone)]
pub struct ProbeLiveHub {
    tx: broadcast::Sender<ProbeLiveEvent>,
}

impl Default for ProbeLiveHub {
    fn default() -> Self {
        Self::new()
    }
}

impl ProbeLiveHub {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(1024);
        Self { tx }
    }

    pub fn publish_tcp_delta(&self, tcp: ProbeTcpDeltaDto) {
        let _ = self.tx.send(ProbeLiveEvent::TcpDelta { kind: "tcp", tcp });
    }

    pub fn publish_host_delta(&self, host: ProbeHostDeltaDto) {
        let _ = self.tx.send(ProbeLiveEvent::HostDelta { kind: "host", host });
    }

    pub fn publish_reset(&self, device_id: impl Into<String>) {
        let _ = self.tx.send(ProbeLiveEvent::Reset {
            device_id: device_id.into(),
        });
    }

    pub(crate) async fn refresh_windows(&self, state: &crate::http::AppState) {
        if self.tx.receiver_count() == 0 { return; }
        if let Ok(devices) = crate::fleet::list_devices_with_probes(
            &state.stores.main, &state.hub, &state.probe_runtime,
            &state.probe_windows, &state.probe_host_cache,
            state.config.demo_devices,
        ).await {
            let devices = devices.into_iter()
                .filter(|d| !d.ssh_managed && !d.is_demo && !d.revoked)
                .map(|d| (d.id, d.probe)).collect();
            let _ = self.tx.send(ProbeLiveEvent::Snapshot { devices });
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ProbeLiveEvent> {
        self.tx.subscribe()
    }
}
