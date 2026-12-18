//! Event broadcast hub for `/api/events` (core events) and `/api/probes/live` (separate probe SSE).

use serde::Serialize;
use tokio::sync::broadcast;

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "event", content = "data")]
pub enum CoreSseEvent {
    #[serde(rename = "refresh")]
    Refresh {},
    #[serde(rename = "device.changed")]
    DeviceChanged { device_id: String },
    #[serde(rename = "music.source.verified")]
    MusicSourceVerified { source_id: String },
    #[serde(rename = "music.device.sync")]
    MusicDeviceSync { device_id: String },
    #[serde(rename = "tts.device.sync")]
    TtsDeviceSync { device_id: String },
    #[serde(rename = "music.request")]
    MusicRequest {
        request_id: String,
        device_id: String,
        state: String,
        version: u64,
    },
}

#[derive(Clone)]
pub struct CoreEventBus {
    tx: broadcast::Sender<CoreSseEvent>,
}

impl Default for CoreEventBus {
    fn default() -> Self {
        Self::new()
    }
}

impl CoreEventBus {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(512);
        Self { tx }
    }

    pub fn emit(&self, event: CoreSseEvent) {
        let _ = self.tx.send(event);
    }

    pub fn device_changed(&self, device_id: impl Into<String>) {
        self.emit(CoreSseEvent::DeviceChanged {
            device_id: device_id.into(),
        });
    }

    pub fn music_request_changed(
        &self,
        request_id: impl Into<String>,
        device_id: impl Into<String>,
        state: impl Into<String>,
        version: u64,
    ) {
        self.emit(CoreSseEvent::MusicRequest {
            request_id: request_id.into(),
            device_id: device_id.into(),
            state: state.into(),
            version,
        });
    }

    pub fn subscribe(&self) -> broadcast::Receiver<CoreSseEvent> {
        self.tx.subscribe()
    }
}
