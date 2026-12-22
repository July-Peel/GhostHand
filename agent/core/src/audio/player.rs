//! Playback session coordinator enforcing `(helper_instance, channel, generation, session_id, revision)`
//! isolation, max-3 transport failover retries, and TTS interruption/resume (Stage 4 M05 & M-T04).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::RwLock;

use gh_protocol::{new_id, AudioPlay, AudioState, AudioSubtitle, Platform};
use serde::Serialize;

pub const MAX_TRANSPORT_RETRIES: u32 = 3;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlaybackSession {
    pub helper_instance: u64,
    pub channel: String,
    pub generation: u64,
    pub session_id: String,
    pub revision: i32,
    pub track_id: String,
    pub title: String,
    pub artist: String,
    pub state: String,
    pub position_ms: i64,
    pub duration_ms: i64,
    pub volume_pct: i32,
    pub engine: &'static str,
    pub proxy_token: Option<String>,
    pub transport_retries: u32,
    pub paused_by_tts: bool,
    pub marquee_mode: String,
}

pub struct AudioPlayerCoordinator {
    platform: Platform,
    gen_counter: AtomicU64,
    current: RwLock<Option<PlaybackSession>>,
}

impl AudioPlayerCoordinator {
    pub fn new(platform: Platform) -> Self {
        Self {
            platform,
            gen_counter: AtomicU64::new(1),
            current: RwLock::new(None),
        }
    }

    pub fn engine_name(&self) -> &'static str {
        match self.platform {
            Platform::Windows => "winrt_mediaplayer",
            Platform::Android => "media3_exoplayer",
            _ => "unsupported",
        }
    }

    /// Begin a new playback generation, invalidating any prior track's in-flight callbacks/retries
    /// (Stage 4 M05: clicking Track B immediately invalidates Track A).
    #[allow(clippy::too_many_arguments)]
    pub fn start_session(
        &self,
        helper_instance: u64,
        track_id: String,
        title: String,
        artist: String,
        stream_url: String,
        mime_type: String,
        duration_ms: i64,
        volume_pct: i32,
        marquee_mode: String,
        subtitles: Vec<AudioSubtitle>,
        proxy_token: Option<String>,
    ) -> (PlaybackSession, AudioPlay) {
        self.start_named_session(
            format!("play_{}", new_id()),
            helper_instance,
            track_id,
            title,
            artist,
            stream_url,
            mime_type,
            duration_ms,
            volume_pct,
            marquee_mode,
            subtitles,
            proxy_token,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn start_named_session(
        &self,
        session_id: String,
        helper_instance: u64,
        track_id: String,
        title: String,
        artist: String,
        stream_url: String,
        mime_type: String,
        duration_ms: i64,
        volume_pct: i32,
        marquee_mode: String,
        subtitles: Vec<AudioSubtitle>,
        proxy_token: Option<String>,
    ) -> (PlaybackSession, AudioPlay) {
        let generation = self.gen_counter.fetch_add(1, Ordering::SeqCst);
        let session = PlaybackSession {
            helper_instance,
            channel: "music".into(),
            generation,
            session_id: session_id.clone(),
            revision: 1,
            track_id,
            title: title.clone(),
            artist: artist.clone(),
            state: "buffering".into(),
            position_ms: 0,
            duration_ms,
            volume_pct: volume_pct.clamp(0, 100),
            engine: self.engine_name(),
            proxy_token,
            transport_retries: 0,
            paused_by_tts: false,
            marquee_mode: marquee_mode.clone(),
        };
        *self.current.write().expect("player lock") = Some(session.clone());

        let ipc_play = AudioPlay {
            channel: "music".into(),
            session_id,
            chunk_index: 0,
            revision: 1,
            total_chunks: 1,
            stream_url,
            mime_type,
            title,
            artist,
            subtitle: String::new(),
            badge_label: "音乐".into(),
            voice: String::new(),
            volume_pct: session.volume_pct,
            duration_ms,
            music_policy: "pause".into(),
            marquee_mode,
            subtitles,
        };
        (session, ipc_play)
    }

    /// Apply a native `audio.state_changed` callback ONLY if `(helper_instance, channel, session_id, revision)`
    /// matches the current active generation (Stage 4 M05 & M-T04: stale callbacks NEVER revive old tracks).
    pub fn apply_native_state(&self, helper_instance: u64, event: &AudioState) -> bool {
        let mut guard = self.current.write().expect("player lock");
        let Some(cur) = guard.as_mut() else {
            return false;
        };
        if cur.helper_instance != helper_instance
            || cur.channel != event.channel
            || cur.session_id != event.session_id
            || event.revision < cur.revision
        {
            return false;
        }
        cur.revision = event.revision;
        cur.state = event.state.clone();
        cur.position_ms = event.position_ms;
        if event.duration_ms > 0 {
            cur.duration_ms = event.duration_ms;
        }
        cur.volume_pct = event.volume_pct.clamp(0, 100);
        true
    }

    /// 停止当前播放会话并递增代号，使所有在途异步回调失效。
    pub fn stop(&self) -> Option<PlaybackSession> {
        self.gen_counter.fetch_add(1, Ordering::SeqCst);
        self.current.write().expect("player lock").take()
    }

    /// 执行真实播放控制动作（status/pause/resume/stop/seek/volume），无活跃会话时返回明确错误（M1 修复）。
    pub fn control_action(
        &self,
        action: &str,
        position_ms: Option<i64>,
        volume_pct: Option<i32>,
    ) -> Result<Option<PlaybackSession>, &'static str> {
        match action {
            "status" => Ok(self.snapshot()),
            "stop" => Ok(self.stop()),
            "pause" => {
                let mut guard = self.current.write().expect("player lock");
                let cur = guard.as_mut().ok_or("no active playback session")?;
                cur.state = "paused".into();
                cur.paused_by_tts = false;
                cur.revision += 1;
                Ok(Some(cur.clone()))
            }
            "resume" => {
                let mut guard = self.current.write().expect("player lock");
                let cur = guard.as_mut().ok_or("no active playback session")?;
                cur.state = "playing".into();
                cur.paused_by_tts = false;
                cur.revision += 1;
                Ok(Some(cur.clone()))
            }
            "seek" => {
                let pos = position_ms.ok_or("seek requires position_ms")?;
                if pos < 0 {
                    return Err("position_ms must be >= 0");
                }
                let mut guard = self.current.write().expect("player lock");
                let cur = guard.as_mut().ok_or("no active playback session")?;
                cur.position_ms = pos;
                cur.revision += 1;
                Ok(Some(cur.clone()))
            }
            "volume" => {
                let vol = volume_pct.ok_or("volume requires volume_pct")?;
                let mut guard = self.current.write().expect("player lock");
                let cur = guard.as_mut().ok_or("no active playback session")?;
                cur.volume_pct = vol.clamp(0, 100);
                cur.revision += 1;
                Ok(Some(cur.clone()))
            }
            _ => Err("unsupported music.control action"),
        }
    }

    #[cfg(windows)]
    pub(super) fn set_marquee(&self, mode: &str) -> Result<Option<PlaybackSession>, &'static str> {
        if !matches!(
            mode,
            "flash_then_banner" | "full" | "banner_only" | "silent"
        ) {
            return Err("E_TOOL_ARGUMENTS");
        }
        let mut current = self.current.write().expect("player lock");
        let session = current.as_mut().ok_or("E_PLAYER_UNAVAILABLE")?;
        session.marquee_mode = mode.to_owned();
        Ok(Some(session.clone()))
    }

    pub fn snapshot(&self) -> Option<PlaybackSession> {
        self.current.read().expect("player lock").clone()
    }

    /// Attempt to claim a transport failover retry for `generation` (max 3 retries).
    pub fn try_claim_retry(&self, generation: u64) -> bool {
        let mut guard = self.current.write().expect("player lock");
        let Some(cur) = guard.as_mut() else {
            return false;
        };
        if cur.generation != generation || cur.transport_retries >= MAX_TRANSPORT_RETRIES {
            return false;
        }
        cur.transport_retries += 1;
        cur.revision += 1;
        true
    }

    /// Apply TTS interruption policy (`pause` / `duck` / `keep`).
    pub fn on_tts_start(&self, music_policy: &str) {
        let mut guard = self.current.write().expect("player lock");
        if let Some(cur) = guard.as_mut() {
            if cur.state == "playing" && music_policy == "pause" {
                cur.state = "paused".into();
                cur.paused_by_tts = true;
            }
        }
    }

    pub fn on_tts_finish(&self) {
        let mut guard = self.current.write().expect("player lock");
        if let Some(cur) = guard.as_mut() {
            if cur.paused_by_tts && cur.state == "paused" {
                cur.state = "playing".into();
                cur.paused_by_tts = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage4_mt04_track_switch_and_stop_ignore_stale_callbacks() {
        let coord = AudioPlayerCoordinator::new(Platform::Windows);
        let (a, _) = coord.start_session(
            1,
            "trk_wy_1".into(),
            "曲目A".into(),
            "歌手A".into(),
            "http://127.0.0.1:9999/stream/a".into(),
            "audio/flac".into(),
            240_000,
            60,
            "flash_then_banner".into(),
            vec![],
            None,
        );
        let (b, _) = coord.start_session(
            1,
            "trk_wy_2".into(),
            "曲目B".into(),
            "歌手B".into(),
            "http://127.0.0.1:9999/stream/b".into(),
            "audio/flac".into(),
            200_000,
            60,
            "flash_then_banner".into(),
            vec![],
            None,
        );
        assert_ne!(a.generation, b.generation);

        // Late callback from Track A must be rejected
        let stale_ev = AudioState {
            channel: "music".into(),
            session_id: a.session_id.clone(),
            chunk_index: 0,
            revision: 2,
            state: "playing".into(),
            reason: String::new(),
            position_ms: 5000,
            duration_ms: 240_000,
            volume_pct: 60,
            error: String::new(),
        };
        assert!(!coord.apply_native_state(1, &stale_ev));
        assert_eq!(coord.snapshot().unwrap().session_id, b.session_id);

        // Track B callback succeeds
        let ok_ev = AudioState {
            channel: "music".into(),
            session_id: b.session_id.clone(),
            chunk_index: 0,
            revision: 1,
            state: "playing".into(),
            reason: String::new(),
            position_ms: 1000,
            duration_ms: 200_000,
            volume_pct: 60,
            error: String::new(),
        };
        assert!(coord.apply_native_state(1, &ok_ev));

        // TTS pause + resume restores music cleanly
        coord.on_tts_start("pause");
        assert_eq!(coord.snapshot().unwrap().state, "paused");
        coord.on_tts_finish();
        assert_eq!(coord.snapshot().unwrap().state, "playing");
    }
}
