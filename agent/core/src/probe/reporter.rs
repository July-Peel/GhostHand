//! Probe telemetry reporter forwarding `probe.applied`, `probe.tcp_result`, `probe.facts`,
//! and `probe.sample` envelopes into the single-writer prioritized outbound queue.

use std::sync::Arc;

use gh_protocol::{
    Envelope, MessageType, ProbeAppliedPayload, ProbeFactsPayload, ProbeHostSamplePayload,
    ProbeTcpResultPayload,
};

use crate::transport::queue::PriorityOutboundQueue;

#[derive(Clone)]
pub struct ProbeReporter {
    queue: Arc<PriorityOutboundQueue>,
}

impl ProbeReporter {
    pub fn new(queue: Arc<PriorityOutboundQueue>) -> Self {
        Self { queue }
    }

    pub async fn send_applied(&self, payload: &ProbeAppliedPayload) -> Result<(), String> {
        let env = Envelope::new(MessageType::ProbeApplied, payload).map_err(|e| e.to_string())?;
        let text = serde_json::to_string(&env).map_err(|e| e.to_string())?;
        self.queue.send_control(text).await
    }

    pub async fn send_tcp_result(&self, payload: &ProbeTcpResultPayload) -> Result<bool, String> {
        let env = Envelope::new(MessageType::ProbeTcpResult, payload).map_err(|e| e.to_string())?;
        let text = serde_json::to_string(&env).map_err(|e| e.to_string())?;
        Ok(self.queue.enqueue_tcp_result(&payload.target_id, text).await)
    }

    pub async fn send_host_facts(&self, payload: &ProbeFactsPayload) -> Result<(), String> {
        let env = Envelope::new(MessageType::ProbeFacts, payload).map_err(|e| e.to_string())?;
        let text = serde_json::to_string(&env).map_err(|e| e.to_string())?;
        self.queue.send_control(text).await
    }

    pub async fn send_host_sample(&self, payload: &ProbeHostSamplePayload) -> Result<(), String> {
        let env = Envelope::new(MessageType::ProbeSample, payload).map_err(|e| e.to_string())?;
        let text = serde_json::to_string(&env).map_err(|e| e.to_string())?;
        self.queue.set_host_snapshot(text).await;
        Ok(())
    }

    pub async fn clear_queues(&self) {
        self.queue.clear_probe_queues().await;
    }
}
