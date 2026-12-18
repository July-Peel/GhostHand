//! Connected Agent peer handle with bounded outbound channel and negotiated capabilities.

use gh_protocol::{Envelope, MessageType};
use serde::Serialize;
use tokio::sync::mpsc;

#[derive(Clone)]
pub struct ConnectedPeer {
    pub device_id: String,
    pub conn_gen: u64,
    pub heartbeat_sec: i32,
    pub probe_v1: bool,
    pub host_v1: bool,
    pub music_jobs_v1: bool,
    pub music_download_manage: bool,
    tx: mpsc::Sender<String>,
}

impl ConnectedPeer {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        device_id: String,
        conn_gen: u64,
        heartbeat_sec: i32,
        probe_v1: bool,
        host_v1: bool,
        music_jobs_v1: bool,
        music_download_manage: bool,
        tx: mpsc::Sender<String>,
    ) -> Self {
        Self {
            device_id,
            conn_gen,
            heartbeat_sec,
            probe_v1,
            host_v1,
            music_jobs_v1,
            music_download_manage,
            tx,
        }
    }

    pub async fn send_envelope(&self, env: &Envelope) -> Result<(), String> {
        let raw = serde_json::to_string(env).map_err(|e| e.to_string())?;
        self.tx.send(raw).await.map_err(|_| "peer disconnected".to_owned())
    }

    pub async fn send_zero_seq<T: Serialize>(&self, msg_type: MessageType, payload: &T) -> Result<(), String> {
        let env = Envelope::new(msg_type, payload).map_err(|e| e.to_string())?;
        self.send_envelope(&env).await
    }
}
