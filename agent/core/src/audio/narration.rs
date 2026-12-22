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
use super::tts_prep::prepare_tts_speak_input;
use super::CoreAudioRuntime;
use super::TtsSpeakInput;
use crate::config::CoreConfig;
use crate::ipc::NativeHelperBridge;

const FAILED: &str = "E_TTS_SYNTH_FAILED";
const PLAYER: &str = "E_PLAYER_UNAVAILABLE";
const INVALID: &str = "E_TOOL_ARGUMENTS";
type Result<T> = std::result::Result<T, &'static str>;

/// Immutable per-session settings. Only an explicit export retains synthesized MP3s.
struct SpeechPlan {
    cfg: CoreConfig,
    settings: TtsConfigSyncPayload,
    input: TtsSpeakInput,
    cache: Vec<tokio::sync::OnceCell<Arc<[u8]>>>,
    bytes: std::sync::atomic::AtomicUsize,
}

impl SpeechPlan {
    async fn synthesize(&self, index: usize) -> Result<Arc<[u8]>> {
        let input = SpeechInput {
            text: self.input.chunks.get(index).ok_or(INVALID)?.clone(),
            style: self.input.style_preset.clone(),
            voice: self.input.voice.clone(),
            rate: self.input.rate.clone(),
            pitch: self.input.pitch.clone(),
        };
        let audio =
            super::helper_backend::synthesize_chunk(&self.cfg, self.settings.clone(), input)
                .await
                .map_err(|_| FAILED)?
                .audio;
        if audio.len() > 8 << 20
            || !(audio.starts_with(b"ID3")
                || (audio.len() > 2 && audio[0] == 255 && audio[1] & 224 == 224))
        {
            return Err(FAILED);
        }
        if self.input.save_audio_path.is_some()
            && self
                .bytes
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                    n.checked_add(audio.len()).filter(|v| *v <= 128 << 20)
                })
                .is_err()
        {
            return Err(FAILED);
        }
        Ok(audio.into())
    }

    async fn chunk(&self, index: usize) -> Result<Arc<[u8]>> {
        if self.input.save_audio_path.is_none() {
            return self.synthesize(index).await;
        }
        let cell = self.cache.get(index).ok_or(INVALID)?;
        cell.get_or_try_init(|| self.synthesize(index))
            .await
            .cloned()
    }

    async fn prepare(&self, index: usize) -> Result<ActivePlayer> {
        let bytes = self.chunk(index).await?;
        tokio::task::spawn_blocking(move || ActivePlayer::prepare(&bytes, "audio/mpeg"))
            .await
            .map_err(|_| PLAYER)?
            .map_err(|_| PLAYER)
    }
}

/// Keep just the current WinRT player. A staged replacement owns no callbacks until accepted.
pub(super) struct SpeechQueue {
    id: String,
    title: String,
    plan: Arc<SpeechPlan>,
    active: ActivePlayer,
    revision: u64,
    events: tokio::sync::watch::Sender<(u64, bool)>,
    detach: Option<Box<dyn FnOnce() + Send>>,
    index: usize,
    volume: i32,
    marquee_mode: String,
    restore: Option<(String, i32, Option<f64>)>,
}

impl Drop for SpeechQueue {
    fn drop(&mut self) {
        if let Some(detach) = self.detach.take() {
            detach();
        }
    }
}

impl SpeechQueue {
    fn start_current(&mut self) -> Result<()> {
        if let Some(detach) = self.detach.take() {
            detach();
        }
        self.revision += 1;
        let revision = self.revision;
        let player = &self.active.player;
        let _ = player
            .PlaybackSession()
            .and_then(|s| s.SetPosition(TimeSpan { Duration: 0 }));
        let tx = self.events.clone();
        let done = tx.clone();
        let ended = player
            .MediaEnded(&TypedEventHandler::<MediaPlayer, IInspectable>::new(
                move |_, _| {
                    done.send_if_modified(|event| {
                        if event.0 >= revision {
                            return false;
                        }
                        *event = (revision, true);
                        true
                    });
                    Ok(())
                },
            ))
            .map_err(|_| PLAYER)?;
        let failed = player
            .MediaFailed(
                &TypedEventHandler::<MediaPlayer, MediaPlayerFailedEventArgs>::new(move |_, _| {
                    tx.send_if_modified(|event| {
                        if event.0 >= revision {
                            return false;
                        }
                        *event = (revision, false);
                        true
                    });
                    Ok(())
                }),
            )
            .map_err(|_| {
                let _ = player.RemoveMediaEnded(ended);
                PLAYER
            })?;
        let previous = player.clone();
        self.detach = Some(Box::new(move || {
            let _ = previous.RemoveMediaEnded(ended);
            let _ = previous.RemoveMediaFailed(failed);
        }));
        player
            .SetVolume(self.volume as f64 / 100.0)
            .map_err(|_| PLAYER)?;
        player.Play().map_err(|_| PLAYER)?;
        Ok(())
    }

    fn switch_to(&mut self, index: usize, active: ActivePlayer) -> Result<()> {
        if let Some(detach) = self.detach.take() {
            detach();
        }
        self.active = active;
        self.index = index;
        self.start_current()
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
        let settings = self.tts.settings();
        let mut prep = prepare_tts_speak_input(args, &settings, native).await?;
        let generation = self.speech_generation.fetch_add(1, Ordering::SeqCst) + 1;
        prep.voice = if prep.voice.trim().is_empty() {
            settings.voice.clone()
        } else {
            gh_tts::voice_id(&prep.voice)
        };
        if prep.rate.trim().is_empty() {
            prep.rate = if prep.style_preset == "poetry" {
                "-8%".into()
            } else {
                settings.rate.clone()
            };
        }
        if prep.pitch.trim().is_empty() {
            prep.pitch.clone_from(&settings.pitch);
        }
        let count = prep.chunks.len();
        let plan = Arc::new(SpeechPlan {
            cfg: cfg.clone(),
            settings,
            input: prep,
            cache: (0..count).map(|_| tokio::sync::OnceCell::new()).collect(),
            bytes: Default::default(),
        });
        let prep = &plan.input;
        let active = plan.prepare(0).await?;
        let mut slot = self.speech.lock().map_err(|_| PLAYER)?;
        if self.speech_generation.load(Ordering::SeqCst) != generation {
            return Err("E_CANCELLED");
        }
        let id = format!("tts_{}", gh_protocol::new_id());
        let (events, mut rx) = tokio::sync::watch::channel((0u64, false));
        let mut queue = SpeechQueue {
            events,
            revision: 0,
            detach: None,
            id: id.clone(),
            title: prep.title.clone(),
            active,
            plan: Arc::clone(&plan),
            index: 0,
            volume: prep.volume_pct,
            marquee_mode: prep.marquee_mode.clone(),
            restore: None,
        };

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

        if let Err(e) = queue.start_current() {
            queue.restore_music(self);
            return Err(e);
        }
        self.speech_outcome.lock().expect("speech outcome").take();
        *slot = Some(queue);
        drop(slot);

        let weak = Arc::downgrade(self);
        let current = id.clone();
        let work = self.work.acquire();
        tokio::spawn(async move {
            let _work = work;
            loop {
                if rx.changed().await.is_err() {
                    break;
                }
                let (revision, ended) = *rx.borrow_and_update();
                let Some(audio) = weak.upgrade() else { break };
                let (plan, index) = {
                    let Ok(guard) = audio.speech.lock() else {
                        break;
                    };
                    let Some(q) = guard.as_ref().filter(|q| q.id == current) else {
                        break;
                    };
                    if q.revision != revision {
                        continue;
                    }
                    (Arc::clone(&q.plan), q.index)
                };
                let finished = ended && index + 1 == plan.input.chunks.len();
                let next = if ended && !finished {
                    tokio::select! {
                        biased;
                        changed = rx.changed() => {
                            if changed.is_err() { break; }
                            // The user switched chunks and the new one has already ended.
                            rx.mark_changed();
                            continue;
                        }
                        player = plan.prepare(index + 1) => Some(player),
                    }
                } else {
                    None
                };
                let save = {
                    let Ok(mut guard) = audio.speech.lock() else {
                        break;
                    };
                    let Some(q) = guard.as_mut().filter(|q| q.id == current) else {
                        break;
                    };
                    if q.revision != revision {
                        continue;
                    }
                    let failure = match next {
                        Some(Ok(player)) => match q.switch_to(index + 1, player) {
                            Ok(()) => continue,
                            Err(e) => Some(e),
                        },
                        Some(Err(e)) => Some(e),
                        None if !ended => Some("E_PLAYBACK_DECODE_FAILED"),
                        None => None,
                    };
                    let save = finished && plan.input.save_audio_path.is_some();
                    let status = if finished { "ended" } else { "error" };
                    let mut outcome = json!({
                        "session_id":current, "title":q.title, "status":status, "state":status,
                        "chunk_index":q.index, "total_chunks":plan.input.chunks.len()
                    });
                    if let Some(code) = failure {
                        outcome["error_code"] = json!(code);
                    }
                    if save {
                        outcome["save_state"] = json!("pending");
                    }
                    *audio.speech_outcome.lock().expect("speech outcome") = Some(outcome);
                    if let Some(q) = guard.take() {
                        q.restore_music(&audio);
                    }
                    save
                };
                if save {
                    let result = audio.save_speech(&current, &plan).await;
                    let mut outcome = audio.speech_outcome.lock().expect("speech outcome");
                    if let Some(row) = outcome
                        .as_mut()
                        .filter(|v| v["session_id"].as_str() == Some(current.as_str()))
                    {
                        match result {
                            Ok(()) => {
                                row["save_state"] = json!("completed");
                                row["saved_audio_path"] = json!(plan.input.save_audio_path);
                            }
                            Err(code) => {
                                row["save_state"] = json!("failed");
                                row["error_code"] = json!(code);
                            }
                        }
                    }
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
            "save_audio_path": prep.save_audio_path,
            "voice": prep.voice, "pitch": prep.pitch, "rate": prep.rate,
            "total_chars": prep.cleaned_text.chars().count(),
            "music_policy_applied": prep.music_policy,
        }))
    }

    async fn save_speech(self: &Arc<Self>, id: &str, plan: &SpeechPlan) -> Result<()> {
        let path = plan.input.save_audio_path.clone().ok_or(INVALID)?;
        let mut chunks = Vec::with_capacity(plan.input.chunks.len());
        for i in 0..plan.input.chunks.len() {
            if !self
                .speech_outcome
                .lock()
                .expect("speech outcome")
                .as_ref()
                .is_some_and(|v| v["session_id"].as_str() == Some(id))
            {
                return Err("E_CANCELLED");
            }
            chunks.push(plan.chunk(i).await?);
        }
        self.publish_speech(id, path, chunks).await
    }

    pub(crate) async fn speech_control(&self, args: &Value) -> Result<Value> {
        let action = args["action"].as_str().ok_or(INVALID)?;
        let target = if matches!(action, "next_chunk" | "prev_chunk") {
            let slot = self.speech.lock().map_err(|_| PLAYER)?;
            let q = slot.as_ref().ok_or(PLAYER)?;
            let index = if action == "next_chunk" {
                (q.index + 1).min(q.plan.input.chunks.len() - 1)
            } else {
                q.index.saturating_sub(1)
            };
            (index != q.index).then(|| (Arc::clone(&q.plan), q.revision, index))
        } else {
            None
        };
        let prepared = if let Some((plan, revision, index)) = target {
            let player = plan.prepare(index).await?;
            Some((plan, revision, index, player))
        } else {
            None
        };
        let mut slot = self.speech.lock().map_err(|_| PLAYER)?;
        if action == "stop" {
            self.speech_generation.fetch_add(1, Ordering::SeqCst);
            self.speech_outcome.lock().expect("speech outcome").take();
            if let Some(old) = slot.take() {
                old.restore_music(self);
            }
            return Ok(json!({ "status": "stopped" }));
        }
        let Some(q) = slot.as_mut() else {
            return if action == "status" {
                Ok(self
                    .speech_outcome
                    .lock()
                    .expect("speech outcome")
                    .clone()
                    .unwrap_or_else(|| json!({ "status": "stopped" })))
            } else {
                Err(PLAYER)
            };
        };

        match action {
            "next_chunk" | "prev_chunk" => {
                if let Some((plan, revision, index, player)) = prepared {
                    if !Arc::ptr_eq(&plan, &q.plan) || revision != q.revision {
                        return Err("E_CANCELLED");
                    }
                    if let Err(e) = q.switch_to(index, player) {
                        if let Some(old) = slot.take() {
                            old.restore_music(self);
                        }
                        return Err(e);
                    }
                }
            }
            "marquee" => {
                let mode = args["marquee_mode"]
                    .as_str()
                    .filter(|m| {
                        matches!(*m, "flash_then_banner" | "full" | "banner_only" | "silent")
                    })
                    .ok_or(INVALID)?;
                q.marquee_mode = mode.to_owned();
            }
            _ => {
                let player = &q.active.player;
                let session = player.PlaybackSession().map_err(|_| PLAYER)?;
                match action {
                    "pause" => player.Pause(),
                    "resume" => player.Play(),
                    "volume" => {
                        let v = args["volume_pct"]
                            .as_i64()
                            .filter(|p| (0..=100).contains(p))
                            .ok_or(INVALID)?;
                        player.SetVolume(v as f64 / 100.).map_err(|_| PLAYER)?;
                        q.volume = v as i32;
                        Ok(())
                    }
                    "seek" => {
                        let duration = args["position_ms"]
                            .as_i64()
                            .filter(|v| (0..=86_400_000).contains(v))
                            .ok_or(INVALID)?;
                        session.SetPosition(TimeSpan {
                            Duration: duration * 10000,
                        })
                    }
                    "status" => Ok(()),
                    _ => return Err(INVALID),
                }
                .map_err(|_| PLAYER)?;
            }
        }

        let player = &q.active.player;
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
            "total_chunks": q.plan.input.chunks.len(),
            "position_ms": session.Position().map_err(|_| PLAYER)?.Duration / 10000,
            "duration_ms": session.NaturalDuration().map_err(|_| PLAYER)?.Duration / 10000,
            "volume_pct": q.volume,
            "marquee_mode": q.marquee_mode,
        }))
    }
}
