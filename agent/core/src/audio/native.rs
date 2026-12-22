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
    /// 启动真正的边缓存边播放流程：解析直链 -> 启动本机代理 -> 后台流式落盘 -> 仅首包验证通过即起播。
    pub(super) async fn play(self: &Arc<Self>, scope: &str, args: &Value) -> Result<Value> {
        let ticket = self.play_generation.fetch_add(1, Ordering::SeqCst) + 1;
        let (staged, meta) =
            self.stage_track(None, scope, args, ticket)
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
        let _guard = self.sync_lock.lock().await;
        let mut active = self.native.lock().map_err(|_| UNAVAILABLE)?;
        if self.play_generation.load(Ordering::SeqCst) != ticket {
            return Err("E_CANCELLED");
        }
        prepared
            .player
            .SetVolume(meta.volume as f64 / 100.0)
            .map_err(|_| UNAVAILABLE)?;
        let (done, mut completed) = tokio::sync::watch::channel(false);
        let ended = done.clone();
        let end = prepared
            .player
            .MediaEnded(&TypedEventHandler::<MediaPlayer, IInspectable>::new(
                move |_, _| {
                    ended.send_replace(true);
                    Ok(())
                },
            ))
            .map_err(|_| UNAVAILABLE)?;
        let fail = prepared
            .player
            .MediaFailed(
                &TypedEventHandler::<MediaPlayer, MediaPlayerFailedEventArgs>::new(move |_, _| {
                    done.send_replace(true);
                    Ok(())
                }),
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
            vec![],
            None,
        );
        *self.save_progress.lock().expect("music archive lock") =
            archive.map(|progress| (session.session_id.clone(), progress));
        let weak = Arc::downgrade(self);
        let owner = session.session_id.clone();
        let work = self.work.acquire();
        tokio::spawn(async move {
            let _work = work;
            if completed.changed().await.is_err() {
                return;
            }
            let Some(audio) = weak.upgrade() else { return };
            let Ok(mut active) = audio.native.lock() else {
                return;
            };
            if audio
                .player
                .snapshot()
                .is_some_and(|current| current.session_id == owner)
            {
                active.take();
                audio.player.stop();
            }
        });
        Ok(json!({
            "session_id": session.session_id, "status": "buffering", "playback": session,
            "track_id":meta.track_id, "title":meta.title, "artist":meta.artist, "platform":meta.platform,
            "volume_pct":meta.volume, "duration_ms":meta.duration_ms,
            "requested_quality":args["quality"].as_str().unwrap_or("flac"),
            "actual_quality":meta.actual_quality,"resolved_by_source":meta.resolved_by_source,
            "bitrate_kbps":meta.bitrate_kbps, "quality_evidence":meta.quality_evidence,
            "format":meta.format,"size_bytes":meta.size_bytes, "progressive":args["path"].as_str().is_none(),
            "saved_path":meta.local_path.unwrap_or_default(), "has_lyric":!meta.subtitles.is_empty(),
        }))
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
