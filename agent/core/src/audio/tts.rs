//! Edge-TTS runtime isolated from music playback sessions with pause/duck/keep policy coordination
//! (Stage 4 M01 & M-T04).

use std::sync::RwLock;

use gh_protocol::{new_id, TtsConfigSyncPayload};
use gh_tts::{build_ssml, builtin_voices, split_speech_chunks, TtsVoiceInfo};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct TtsSpeechPlan {
    pub session_id: String,
    pub voice: String,
    pub music_policy: String,
    pub marquee_mode: String,
    pub chunks: Vec<String>,
    pub ssml_chunks: Vec<String>,
}

pub struct TtsRuntime {
    config: RwLock<TtsConfigSyncPayload>,
    active_session: RwLock<Option<String>>,
}

impl Default for TtsRuntime {
    fn default() -> Self {
        Self::new(None)
    }
}

impl TtsRuntime {
    pub fn new(initial: Option<TtsConfigSyncPayload>) -> Self {
        let mut cfg = initial.unwrap_or_else(|| TtsConfigSyncPayload {
            config_sha256: String::new(),
            provider: "edge_tts".into(),
            voice: "zh-CN-YunxiNeural".into(),
            rate: "+0%".into(),
            pitch: "+0Hz".into(),
            volume_pct: 90,
            music_policy: "pause".into(),
            marquee_mode: "flash_then_banner".into(),
            edge_endpoint: "wss://speech.platform.bing.com/consumer/speech/synthesize/readaloud/edge/v1".into(),
            edge_client_token: "6A5AA1D4EAFF4E9FB37E23D68491D6F4".into(),
            edge_chromium_ver: "143.0.3650.75".into(),
            edge_sec_gec_ver: "2-143.0.3650.75".into(),
            proxy_url: String::new(),
        });
        if cfg.config_sha256.is_empty() {
            cfg.config_sha256 = cfg.compute_hash();
        }
        Self {
            config: RwLock::new(cfg),
            active_session: RwLock::new(None),
        }
    }

    pub fn update_config(&self, cfg: TtsConfigSyncPayload) {
        *self.config.write().expect("tts config lock") = cfg;
    }

    pub fn config_hash(&self) -> String {
        self.config.read().expect("tts config lock").config_sha256.clone()
    }

    pub fn list_voices(&self, locale: &str) -> Vec<TtsVoiceInfo> {
        builtin_voices(locale)
    }

    pub fn plan_speech(
        &self,
        text: &str,
        voice_override: Option<&str>,
        policy_override: Option<&str>,
    ) -> Result<TtsSpeechPlan, &'static str> {
        let chunks = split_speech_chunks(text, 240);
        if chunks.is_empty() {
            return Err("speech text is empty");
        }
        let mut cfg = self.config.read().expect("tts config lock").clone();
        if let Some(v) = voice_override {
            if !v.trim().is_empty() {
                cfg.voice = v.trim().to_owned();
            }
        }
        if let Some(p) = policy_override {
            if matches!(p, "pause" | "duck" | "keep") {
                cfg.music_policy = p.to_owned();
            }
        }
        let ssml_chunks = chunks.iter().map(|c| build_ssml(&cfg, c)).collect();
        let session_id = format!("tts_{}", new_id());
        *self.active_session.write().expect("tts session lock") = Some(session_id.clone());
        Ok(TtsSpeechPlan {
            session_id,
            voice: cfg.voice,
            music_policy: cfg.music_policy,
            marquee_mode: cfg.marquee_mode,
            chunks,
            ssml_chunks,
        })
    }

    pub fn stop_session(&self) -> Option<String> {
        self.active_session.write().expect("tts session lock").take()
    }
}
