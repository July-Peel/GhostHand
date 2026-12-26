//! Windows 交互会话渐进式播放器实现：通过本机回环代理边缓存边播放，仅首包验证通过后即起播，切歌或停止立即清理代理与缓存（对齐 H02.5）。

use gh_protocol::AudioState;
use serde_json::{json, Value};
use std::sync::{atomic::Ordering, Arc};
use windows::{
    core::{IInspectable, HSTRING},
    Foundation::{TimeSpan, TypedEventHandler, Uri},
    Media::{
        Core::MediaSource,
        Playback::{MediaPlaybackState, MediaPlayer, MediaPlayerFailedEventArgs},
    },
    Storage::Streams::{DataWriter, InMemoryRandomAccessStream},
};

use super::local_proxy::RunningAudioProxy;
use super::{CoreAudioRuntime, PlaybackSession};

const UNAVAILABLE: &str = "E_PLAYER_UNAVAILABLE";
type Result<T> = std::result::Result<T, &'static str>;

/// Windows 原生 WinRT 活跃播放器句柄：支持内存流（短 TTS）与本机回环渐进式代理流（在线音乐）。
pub(super) struct ActivePlayer {
    pub(super) player: MediaPlayer,
    source: MediaSource,
    stream: Option<InMemoryRandomAccessStream>,
    proxy: Option<RunningAudioProxy>,
    detach: Option<Box<dyn FnOnce() + Send>>,
}

impl Drop for ActivePlayer {
    fn drop(&mut self) {
        if let Some(detach) = self.detach.take() {
            detach();
        }
        let _ = self.player.Close();
        let _ = self.source.Close();
        if let Some(stream) = self.stream.take() {
            let _ = stream.Close();
        }
        if let Some(proxy) = self.proxy.take() {
            proxy.stop();
        }
    }
}

impl ActivePlayer {
    /// 以短音频内存块初始化 WinRT 播放器（适用于短 TTS 语音分段）。
    pub(super) fn prepare(audio: &[u8], mime: &str) -> windows::core::Result<Self> {
        let stream = InMemoryRandomAccessStream::new()?;
        let writer = DataWriter::CreateDataWriter(&stream.GetOutputStreamAt(0)?)?;
        writer.WriteBytes(audio)?;
        writer.StoreAsync()?.get()?;
        writer.DetachStream()?;
        stream.Seek(0)?;
        let source = MediaSource::CreateFromStream(&stream, &HSTRING::from(mime))?;
        let player = MediaPlayer::new()?;
        player.SetAutoPlay(false)?;
        player.SetSource(&source)?;
        player.SetVolume(0.85)?;
        Ok(Self {
            stream: Some(stream),
            player,
            source,
            proxy: None,
            detach: None,
        })
    }

    /// 以 Core 本机回环随机令牌代理 URL 初始化渐进式 WinRT 播放器（不向平台暴露上游直链与脚本）。
    pub(super) fn prepare_progressive_uri(
        proxy_url: &str,
        proxy: RunningAudioProxy,
    ) -> windows::core::Result<Self> {
        let uri = Uri::CreateUri(&HSTRING::from(proxy_url))?;
        let source = MediaSource::CreateFromUri(&uri)?;
        let player = MediaPlayer::new()?;
        player.SetAutoPlay(false)?;
        player.SetSource(&source)?;
        player.SetVolume(0.85)?;
        Ok(Self {
            player,
            source,
            stream: None,
            proxy: Some(proxy),
            detach: None,
        })
    }

    /// 采样 WinRT 播放器的实时状态、位置、总时长与音量。
    fn observe(&self, session: &PlaybackSession) -> windows::core::Result<AudioState> {
        let playback = self.player.PlaybackSession()?;
        let state = match playback.PlaybackState()? {
            MediaPlaybackState::Playing => "playing",
            MediaPlaybackState::Paused => "paused",
            MediaPlaybackState::Opening | MediaPlaybackState::Buffering => "buffering",
            _ => "stopped",
        };
        Ok(AudioState {
            channel: "music".into(),
            session_id: session.session_id.clone(),
            chunk_index: 0,
            revision: session.revision,
            state: state.into(),
            reason: String::new(),
            error: String::new(),
            position_ms: playback.Position()?.Duration / 10000,
            duration_ms: playback.NaturalDuration()?.Duration / 10000,
            volume_pct: (self.player.Volume()? * 100.).round() as i32,
        })
    }
}

impl CoreAudioRuntime {
    /// 启动真正的边缓存边播放流程：解析直链 -> 启动本机代理 -> 后台流式落盘 -> 验证通过即起播。
    pub(super) async fn play(
        self: &Arc<Self>,
        scope: &str,
        args: &Value,
        strict_quality: bool,
    ) -> Result<Value> {
        let ticket = self.play_generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.native_play_attempt(scope, args, ticket, strict_quality, Vec::new(), false, None)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    fn native_play_attempt<'a>(
        self: &'a Arc<Self>,
        scope: &'a str,
        args: &'a Value,
        ticket: u64,
        strict_quality: bool,
        excluded: Vec<gh_music::ExcludedChoice>,
        retry: bool,
        resume_position_ms: Option<i64>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + 'a>> {
        Box::pin(async move {
        let (staged, meta) = self
            .stage_track(None, scope, args, ticket, strict_quality, &excluded)
            .await
            .map_err(|e| match e.as_str() {
                "E_TOOL_ARGUMENTS" => "E_TOOL_ARGUMENTS",
                "E_CANCELLED" => "E_CANCELLED",
                "E_MUSIC_TRACK_NOT_FOUND" => "E_MUSIC_TRACK_NOT_FOUND",
                "E_MUSIC_SOURCE_CHANGED" => "E_MUSIC_SOURCE_CHANGED",
                "E_MUSIC_DOWNLOAD_FAILED" => "E_MUSIC_DOWNLOAD_FAILED",
                "E_MUSIC_TIMEOUT" => "E_MUSIC_TIMEOUT",
                "E_MUSIC_NO_SOURCE" => "E_MUSIC_NO_SOURCE",
                "E_MUSIC_RATE_LIMIT" => "E_MUSIC_RATE_LIMIT",
                "E_MUSIC_TRIAL" => "E_MUSIC_TRIAL",
                "E_MUSIC_STRICT_UNAVAILABLE" => "E_MUSIC_STRICT_UNAVAILABLE",
                "E_PLAYBACK_DECODE_FAILED" => "E_PLAYBACK_DECODE_FAILED",
                "E_FS_IO" => "E_FS_IO",
                _ => UNAVAILABLE,
            })?;
        let mime = staged.mime_type.clone();
        let archive = staged.archive;
        let mut prepared = tokio::task::spawn_blocking(move || {
            ActivePlayer::prepare_progressive_uri(&staged.stream_url, staged.proxy)
        })
        .await
        .map_err(|_| UNAVAILABLE)?
        .map_err(|_| UNAVAILABLE)?;
        let (session, mut completed) = {
            let _guard = self.sync_lock.lock().await;
            let mut active = self.native.lock().map_err(|_| UNAVAILABLE)?;
            if self.play_generation.load(Ordering::SeqCst) != ticket {
                return Err("E_CANCELLED");
            }
            prepared
                .player
                .SetVolume(meta.volume as f64 / 100.0)
                .map_err(|_| UNAVAILABLE)?;
            // 0 = active, 1 = ended, 2 = failed
            let (done, completed) = tokio::sync::watch::channel(0u8);
            let ended = done.clone();
            let end = prepared
                .player
                .MediaEnded(&TypedEventHandler::<MediaPlayer, IInspectable>::new(
                    move |_, _| {
                        ended.send_replace(1u8);
                        Ok(())
                    },
                ))
                .map_err(|_| UNAVAILABLE)?;
            let fail = prepared
                .player
                .MediaFailed(
                    &TypedEventHandler::<MediaPlayer, MediaPlayerFailedEventArgs>::new(
                        move |_, _| {
                            done.send_replace(2u8);
                            Ok(())
                        },
                    ),
                )
                .map_err(|_| {
                    let _ = prepared.player.RemoveMediaEnded(end);
                    UNAVAILABLE
                })?;
            let source_player = prepared.player.clone();
            prepared.detach = Some(Box::new(move || {
                let _ = source_player.RemoveMediaEnded(end);
                let _ = source_player.RemoveMediaFailed(fail);
            }));
            prepared.player.Play().map_err(|_| UNAVAILABLE)?;
            if let Some(pos) = resume_position_ms.filter(|p| *p > 2_000) {
                if let Ok(pb) = prepared.player.PlaybackSession() {
                    let _ = pb.SetPosition(TimeSpan {
                        Duration: pos.saturating_mul(10_000),
                    });
                }
            }
            *active = Some(prepared);
            let (session, _) = self.player.start_session(
                ticket,
                meta.track_id.clone(),
                meta.title.clone(),
                meta.artist.clone(),
                String::new(),
                mime,
                meta.duration_ms,
                meta.volume,
                meta.marquee.clone(),
                meta.subtitles.clone(),
                None,
            );
            *self.save_progress.lock().expect("music archive lock") =
                archive.map(|progress| (session.session_id.clone(), progress));
            (session, completed)
        };

        // 短暂等待（最多 1.5s）捕获首帧起播状态或即时解码失败，避免已失败流仍返回 buffering。
        let mut initial_status = "buffering".to_owned();
        let start_deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(1500);
        while tokio::time::Instant::now() < start_deadline {
            if self.play_generation.load(Ordering::SeqCst) != ticket {
                return Err("E_CANCELLED");
            }
            if *completed.borrow() == 2u8 {
                let mut active = self.native.lock().map_err(|_| UNAVAILABLE)?;
                if self
                    .player
                    .snapshot()
                    .is_some_and(|cur| cur.session_id == session.session_id)
                {
                    active.take();
                    self.player.stop();
                }
                return Err("E_PLAYBACK_DECODE_FAILED");
            }
            if let Ok(active) = self.native.lock() {
                if let Some(native) = active.as_ref() {
                    if let Ok(obs) = native.observe(&session) {
                        if obs.state == "playing" || obs.state == "paused" {
                            self.player.apply_native_state(session.helper_instance, &obs);
                            initial_status = obs.state;
                            break;
                        }
                    }
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        }

        let weak = Arc::downgrade(self);
        let owner = session.session_id.clone();
        let owner_inst = session.helper_instance;
        let retry_track_id = meta.track_id.clone();
        let retry_quality = meta.requested_quality.clone();
        let retry_volume = meta.volume;
        let retry_marquee = meta.marquee.clone();
        let retry_scope = scope.to_owned();
        let retry_source_sha = meta.source_sha.clone();
        let retry_platform = meta.platform.clone();
        let retry_song_id = meta.resolved_song_id.clone();
        let retry_resolved_quality = meta.resolved_quality;
        let mut retry_excluded = excluded;
        let work = self.work.acquire();
        tokio::spawn(async move {
            let _work = work;
            let event_kind = loop {
                let current = *completed.borrow_and_update();
                if current != 0 {
                    break current;
                }
                if completed.changed().await.is_err() {
                    return;
                }
            };
            let Some(audio) = weak.upgrade() else { return };
            let last_pos = audio
                .native
                .lock()
                .ok()
                .and_then(|active| {
                    active.as_ref().and_then(|n| {
                        n.player
                            .PlaybackSession()
                            .ok()
                            .and_then(|pb| pb.Position().ok())
                            .map(|ts| ts.Duration / 10_000)
                    })
                })
                .unwrap_or(0);
            if event_kind == 2
                && !retry
                && !retry_track_id.is_empty()
                && audio
                    .play_generation
                    .compare_exchange(ticket, ticket + 1, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
            {
                if !retry_source_sha.is_empty() && !retry_platform.is_empty() {
                    audio
                        .health
                        .record_server_error(&retry_source_sha, &retry_platform);
                    retry_excluded.push(gh_music::ExcludedChoice {
                        source_sha: retry_source_sha,
                        platform: retry_platform,
                        song_id: retry_song_id,
                        quality: retry_resolved_quality,
                    });
                }
                let retry_args = json!({
                    "track_id": retry_track_id,
                    "quality": retry_quality,
                    "volume_pct": retry_volume,
                    "marquee_mode": retry_marquee,
                });
                let resume_pos = (last_pos > 2_000).then_some(last_pos);
                if audio
                    .native_play_attempt(
                        &retry_scope,
                        &retry_args,
                        ticket + 1,
                        strict_quality,
                        retry_excluded,
                        true,
                        resume_pos,
                    )
                    .await
                    .is_ok()
                {
                    return;
                }
            }
            let Ok(mut active) = audio.native.lock() else {
                return;
            };
            if let Some(current) = audio
                .player
                .snapshot()
                .filter(|current| current.session_id == owner)
            {
                let final_state = if event_kind == 1 { "ended" } else { "error" };
                audio.player.apply_native_state(
                    owner_inst,
                    &AudioState {
                        channel: "music".into(),
                        session_id: owner,
                        chunk_index: 0,
                        revision: current.revision + 1,
                        state: final_state.into(),
                        reason: if event_kind == 2 {
                            "decode_error".into()
                        } else {
                            String::new()
                        },
                        error: if event_kind == 2 {
                            "E_PLAYBACK_DECODE_FAILED".into()
                        } else {
                            String::new()
                        },
                        position_ms: last_pos,
                        duration_ms: 0,
                        volume_pct: retry_volume,
                    },
                );
                active.take();
            }
        });
        let latest_session = self.player.snapshot().unwrap_or(session);
        Ok(json!({
            "session_id": latest_session.session_id, "status": initial_status, "playback": latest_session,
            "track_id":meta.track_id, "title":meta.title, "artist":meta.artist, "platform":meta.platform,
            "volume_pct":meta.volume, "duration_ms":meta.duration_ms,
            "requested_quality":args["quality"].as_str().unwrap_or("flac"),
            "actual_quality":meta.actual_quality,"resolved_by_source":meta.resolved_by_source,
            "bitrate_kbps":meta.bitrate_kbps, "quality_evidence":meta.quality_evidence,
            "failover_reason": meta.failover_reason,
            "format":meta.format,"size_bytes":meta.size_bytes, "progressive":args["path"].as_str().is_none(),
            "saved_path":meta.local_path.unwrap_or_default(), "has_lyric":!meta.subtitles.is_empty(),
        }))
        })
    }

    /// 执行本地播放控制指令（播放、暂停、停止、进度跳转、音量调节与状态查询）。
    pub(super) fn native_control(
        &self,
        action: &str,
        pos: Option<i64>,
        vol: Option<i32>,
        mode: Option<&str>,
    ) -> Result<Option<PlaybackSession>> {
        let mut active = self.native.lock().map_err(|_| UNAVAILABLE)?;
        if action == "stop" {
            self.play_generation.fetch_add(1, Ordering::SeqCst);
            active.take();
            self.player.stop();
            return Ok(None);
        }
        let Some(native) = active.as_ref() else {
            return if action == "status" {
                Ok(None)
            } else {
                Err(UNAVAILABLE)
            };
        };
        let player = &native.player;
        match action {
            "pause" => player.Pause(),
            "resume" => player.Play(),
            "volume" => player.SetVolume(
                vol.filter(|v| (0..=100).contains(v))
                    .ok_or("E_TOOL_ARGUMENTS")? as f64
                    / 100.,
            ),
            "seek" => {
                let duration = pos
                    .filter(|p| *p >= 0)
                    .and_then(|p| p.checked_mul(10000))
                    .ok_or("E_TOOL_ARGUMENTS")?;
                player
                    .PlaybackSession()
                    .map_err(|_| UNAVAILABLE)?
                    .SetPosition(TimeSpan { Duration: duration })
            }
            "marquee" => return self.player.set_marquee(mode.ok_or("E_TOOL_ARGUMENTS")?),
            "status" => Ok(()),
            _ => return Err("E_TOOL_ARGUMENTS"),
        }
        .map_err(|_| UNAVAILABLE)?;
        let session = self
            .player
            .control_action(action, pos, vol)?
            .ok_or(UNAVAILABLE)?;
        let event = native.observe(&session).map_err(|_| UNAVAILABLE)?;
        self.player
            .apply_native_state(session.helper_instance, &event);
        Ok(self.player.snapshot())
    }
}
