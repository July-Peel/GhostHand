//! Windows 交互式分段语音朗读实现：完整兼容 Go 1.0 全参数（50000 字/文件/剪贴板/Markdown 清理/音频导出/前后分段跳转/跑马灯，对齐 Doc 08 §9）。

use std::sync::{atomic::Ordering, Arc};

use gh_protocol::TtsConfigSyncPayload;
use gh_tts::speech::SpeechInput;
use serde_json::{json, Value};
use windows::{
    core::IInspectable,
    Foundation::{TimeSpan, TypedEventHandler},
    Media::Playback::{MediaPlaybackState, MediaPlayer, MediaPlayerFailedEventArgs},
};

use super::native::ActivePlayer;
use super::tts_prep::{atomic_save_audio_file, prepare_tts_speak_input};
use super::CoreAudioRuntime;
use crate::config::CoreConfig;
use crate::ipc::NativeHelperBridge;

const FAILED: &str = "E_TTS_SYNTHESIS";
const PLAYER: &str = "E_PLAYER_UNAVAILABLE";
const INVALID: &str = "E_TOOL_ARGUMENTS";
type Result<T> = std::result::Result<T, &'static str>;

/// 合成单段语音 MP3 载荷（支持控制端代理与本地 Edge 协议直连）。
async fn synthesize(
    cfg: &CoreConfig,
    settings: TtsConfigSyncPayload,
    input: SpeechInput,
) -> Result<Vec<u8>> {
    if settings.provider == "server_proxy" && settings.edge_endpoint.starts_with("wss://") {
        use base64::Engine;
        let mut response = crate::transport::connect::build_controller_http_client(cfg)
            .map_err(|_| FAILED)?
            .post(format!(
                "{}/api/agent/tts/synthesize",
                cfg.server.trim_end_matches('/')
            ))
            .header("X-GhostHand-Device", &cfg.device_id)
            .bearer_auth(&cfg.token)
            .json(&input)
            .send()
            .await
            .map_err(|_| FAILED)?;
        if !response.status().is_success() {
            return Err(FAILED);
        }
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| FAILED)? {
            if data.len() + chunk.len() > 12 << 20 {
                return Err(FAILED);
            }
            data.extend_from_slice(&chunk);
        }
        let result: Value = serde_json::from_slice(&data).map_err(|_| FAILED)?;
        base64::engine::general_purpose::STANDARD
            .decode(result["audio"].as_str().ok_or(FAILED)?)
            .map_err(|_| FAILED)
    } else {
        gh_tts::speech::synthesize(settings, input)
            .await
            .map(|s| s.audio)
            .map_err(|_| FAILED)
    }
}

/// 保留全部分段播放器的分段朗读队列，支持 `next_chunk`/`prev_chunk` 随机切段、音量与跑马灯状态控制。
pub(super) struct SpeechQueue {
    id: String,
    title: String,
    players: Vec<ActivePlayer>,
    index: usize,
    volume: i32,
    marquee_mode: String,
    restore: Option<(String, i32, Option<f64>)>,
}

impl SpeechQueue {
    /// 启动当前索引分段的播放并返回播放结束通知通道。
    fn start_current(&self) -> Result<tokio::sync::mpsc::Receiver<bool>> {
        let player = &self.players.get(self.index).ok_or(PLAYER)?.player;
        let _ = player
            .PlaybackSession()
            .and_then(|s| s.SetPosition(TimeSpan { Duration: 0 }));
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        let done = tx.clone();
        player
            .MediaEnded(&TypedEventHandler::<MediaPlayer, IInspectable>::new(
                move |_, _| {
                    let _ = done.try_send(true);
                    Ok(())
                },
            ))
            .map_err(|_| PLAYER)?;
        player
            .MediaFailed(
                &TypedEventHandler::<MediaPlayer, MediaPlayerFailedEventArgs>::new(move |_, _| {
                    let _ = tx.try_send(false);
                    Ok(())
                }),
            )
            .map_err(|_| PLAYER)?;
        player
            .SetVolume(self.volume as f64 / 100.0)
            .map_err(|_| PLAYER)?;
        player.Play().map_err(|_| PLAYER)?;
        Ok(rx)
    }

    /// 暂停当前正在播放的分段，供切换前后段时使用。
    fn pause_current(&self) {
        if let Some(p) = self.players.get(self.index) {
            let _ = p.player.Pause();
        }
    }

    /// 朗读结束或取消后按原始会话代恢复背景音乐音量或播放状态。
    fn restore_music(&self, audio: &CoreAudioRuntime) {
        let Some((id, revision, volume)) = &self.restore else {
            return;
        };
        let Ok(active) = audio.native.lock() else {
            return;
        };
        let Some(native) = active.as_ref() else {
            return;
        };
        if !audio
            .player
            .snapshot()
            .is_some_and(|s| s.session_id == *id && s.revision == *revision)
        {
            return;
        }
        if let Some(v) = volume {
            let _ = native.player.SetVolume(*v);
        } else {
            let _ = native.player.Play();
        }
    }
}

impl CoreAudioRuntime {
    /// 执行全参数兼容的 `tts.speak`：支持文本/文件/剪贴板、50000 字、Markdown 清理、音频落盘与分段朗读。
    pub(crate) async fn speak(
        self: &Arc<Self>,
        cfg: &CoreConfig,
        native: &Arc<NativeHelperBridge>,
        args: &Value,
    ) -> Result<Value> {
        use futures_util::{stream, StreamExt, TryStreamExt};
        let settings = self.tts.settings();
        let prep = prepare_tts_speak_input(args, &settings, native).await?;

        let generation = self.speech_generation.fetch_add(1, Ordering::SeqCst) + 1;
        let save_needed = prep.save_audio_path.is_some();

        let voice = prep.voice.clone();
        let rate = prep.rate.clone();
        let pitch = prep.pitch.clone();
        let style_preset = prep.style_preset.clone();
        let build = |chunk_text: String| {
            let settings = settings.clone();
            let input = SpeechInput {
                text: chunk_text,
                style: style_preset.clone(),
                voice: voice.clone(),
                rate: rate.clone(),
                pitch: pitch.clone(),
            };
            async move {
                let audio = synthesize(cfg, settings, input).await?;
                if audio.len() > 8 << 20
                    || !(audio.starts_with(b"ID3")
                        || (audio.len() > 2 && audio[0] == 255 && audio[1] & 224 == 224))
                {
                    return Err(FAILED);
                }
                let raw_copy = if save_needed { Some(audio.clone()) } else { None };
                let player = tokio::task::spawn_blocking(move || {
                    ActivePlayer::prepare(vec![audio], "audio/mpeg")
                })
                .await
                .map_err(|_| PLAYER)?
                .map_err(|_| PLAYER)?;
                Ok::<_, &'static str>((player, raw_copy))
            }
        };

        let built: Vec<(ActivePlayer, Option<Vec<u8>>)> = stream::iter(prep.chunks)
            .map(build)
            .buffered(2)
            .try_collect()
            .await?;

        let mut players = Vec::with_capacity(built.len());
        let mut raw_chunks = Vec::new();
        for (p, raw) in built {
            players.push(p);
            if let Some(bytes) = raw {
                raw_chunks.push(bytes);
            }
        }

        let saved_audio_path = if let Some(ref save_path) = prep.save_audio_path {
            let _ = atomic_save_audio_file(save_path, &raw_chunks)?;
            Some(save_path.to_string_lossy().into_owned())
        } else {
            None
        };

        let id = format!("tts_{}", gh_protocol::new_id());
        let count = players.len();
        let mut queue = SpeechQueue {
            id: id.clone(),
            title: prep.title.clone(),
            players,
            index: 0,
            volume: prep.volume_pct,
            marquee_mode: prep.marquee_mode.clone(),
            restore: None,
        };

        let mut slot = self.speech.lock().map_err(|_| PLAYER)?;
        if self.speech_generation.load(Ordering::SeqCst) != generation {
            return Err("E_CANCELLED");
        }
        if let Some(old) = slot.take() {
            old.restore_music(self);
        }
        if prep.music_policy != "keep" {
            let active = self.native.lock().map_err(|_| PLAYER)?;
            if let (Some(native_player), Some(session)) = (active.as_ref(), self.player.snapshot())
            {
                if native_player
                    .player
                    .PlaybackSession()
                    .and_then(|p| p.PlaybackState())
                    .ok()
                    == Some(MediaPlaybackState::Playing)
                {
                    let prior = if prep.music_policy == "duck" {
                        let vol = native_player.player.Volume().map_err(|_| PLAYER)?;
                        native_player
                            .player
                            .SetVolume(vol * 0.25)
                            .map_err(|_| PLAYER)?;
                        Some(vol)
                    } else {
                        native_player.player.Pause().map_err(|_| PLAYER)?;
                        None
                    };
                    queue.restore = Some((session.session_id, session.revision, prior));
                }
            }
        }

        let mut rx = match queue.start_current() {
            Ok(rx) => rx,
            Err(e) => {
                queue.restore_music(self);
                return Err(e);
            }
        };
        *slot = Some(queue);
        drop(slot);

        let weak = Arc::downgrade(self);
        let current = id.clone();
        tokio::spawn(async move {
            loop {
                let ended = rx.recv().await;
                let Some(audio) = weak.upgrade() else { break };
                let Ok(mut guard) = audio.speech.lock() else {
                    break;
                };
                let Some(q) = guard.as_mut().filter(|q| q.id == current) else {
                    break;
                };
                if ended == Some(true) && q.index + 1 < q.players.len() {
                    q.index += 1;
                    if let Ok(next) = q.start_current() {
                        rx = next;
                        continue;
                    }
                }
                if let Some(q) = guard.take() {
                    q.restore_music(&audio);
                }
                break;
            }
        });

        Ok(json!({
            "session_id": id,
            "status": "buffering",
            "source": prep.source_kind,
            "title": prep.title,
            "chunk_index": 0,
            "total_chunks": count,
            "music_policy": prep.music_policy,
            "volume_pct": prep.volume_pct,
            "marquee_mode": prep.marquee_mode,
            "saved_audio_path": saved_audio_path,
        }))
    }

    /// 执行全量 `tts.control` 指令：覆盖 `status` / `pause` / `resume` / `stop` / `next_chunk`(`next`) / `prev_chunk`(`prev`) / `seek` / `volume` / `marquee`。
    pub(crate) fn speech_control(&self, args: &Value) -> Result<Value> {
        let action = args["action"].as_str().ok_or(INVALID)?;
        let mut slot = self.speech.lock().map_err(|_| PLAYER)?;
        if action == "stop" {
            self.speech_generation.fetch_add(1, Ordering::SeqCst);
            if let Some(old) = slot.take() {
                old.restore_music(self);
            }
            return Ok(json!({ "status": "stopped" }));
        }
        let Some(q) = slot.as_mut() else {
            return if action == "status" {
                Ok(json!({ "status": "stopped" }))
            } else {
                Err(PLAYER)
            };
        };

        match action {
            "next" | "next_chunk" => {
                if q.index + 1 >= q.players.len() {
                    return Err("E_TTS_CHUNK_BOUNDARY");
                }
                q.pause_current();
                q.index += 1;
                let _ = q.start_current()?;
            }
            "prev" | "prev_chunk" => {
                if q.index == 0 {
                    return Err("E_TTS_CHUNK_BOUNDARY");
                }
                q.pause_current();
                q.index -= 1;
                let _ = q.start_current()?;
            }
            "marquee" => {
                let mode = args["marquee_mode"]
                    .as_str()
                    .filter(|m| {
                        matches!(
                            *m,
                            "flash_then_banner" | "full" | "banner_only" | "silent"
                        )
                    })
                    .ok_or(INVALID)?;
                q.marquee_mode = mode.to_owned();
            }
            _ => {
                let player = &q.players.get(q.index).ok_or(PLAYER)?.player;
                let session = player.PlaybackSession().map_err(|_| PLAYER)?;
                match action {
                    "pause" => player.Pause(),
                    "resume" => player.Play(),
                    "seek" => session.SetPosition(TimeSpan {
                        Duration: args["position_ms"]
                            .as_i64()
                            .filter(|p| *p >= 0)
                            .and_then(|p| p.checked_mul(10000))
                            .ok_or(INVALID)?,
                    }),
                    "volume" => {
                        let v = args["volume_pct"]
                            .as_i64()
                            .filter(|p| (0..=100).contains(p))
                            .ok_or(INVALID)?;
                        player.SetVolume(v as f64 / 100.).map_err(|_| PLAYER)?;
                        q.volume = v as i32;
                        Ok(())
                    }
                    "status" => Ok(()),
                    _ => return Err(INVALID),
                }
                .map_err(|_| PLAYER)?;
            }
        }

        let player = &q.players.get(q.index).ok_or(PLAYER)?.player;
        let session = player.PlaybackSession().map_err(|_| PLAYER)?;
        let status = match session.PlaybackState().map_err(|_| PLAYER)? {
            MediaPlaybackState::Playing => "playing",
            MediaPlaybackState::Paused => "paused",
            _ => "buffering",
        };
        Ok(json!({
            "status": status,
            "session_id": q.id,
            "title": q.title,
            "chunk_index": q.index,
            "total_chunks": q.players.len(),
            "position_ms": session.Position().map_err(|_| PLAYER)?.Duration / 10000,
            "duration_ms": session.NaturalDuration().map_err(|_| PLAYER)?.Duration / 10000,
            "volume_pct": q.volume,
            "marquee_mode": q.marquee_mode,
        }))
    }
}
