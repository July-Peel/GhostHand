//! Windows 交互会话渐进式播放器实现：通过本机回环代理边缓存边播放，仅首包验证通过后即起播，切歌或停止立即清理代理与缓存（对齐 H02.5）。

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Duration;

use gh_music::{RustMediaEngine, StreamToFileOptions, VerifiedAudioHead};
use gh_protocol::AudioState;
use serde_json::{json, Value};
use tokio::sync::oneshot;
use windows::{
    core::HSTRING,
    Foundation::{TimeSpan, Uri},
    Media::{
        Core::MediaSource,
        Playback::{MediaPlaybackState, MediaPlayer},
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
    stream_task: Option<tokio::task::JoinHandle<()>>,
    cache_file: Option<PathBuf>,
}

impl Drop for ActivePlayer {
    fn drop(&mut self) {
        if let Some(handle) = self.stream_task.take() {
            handle.abort();
        }
        let _ = self.player.Close();
        let _ = self.source.Close();
        if let Some(stream) = self.stream.take() {
            let _ = stream.Close();
        }
        if let Some(proxy) = self.proxy.take() {
            proxy.stop();
        }
        if let Some(path) = self.cache_file.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl ActivePlayer {
    /// 以短音频内存块初始化 WinRT 播放器（适用于短 TTS 语音分段）。
    pub(super) fn prepare(chunks: Vec<Vec<u8>>, mime: &str) -> windows::core::Result<Self> {
        let stream = InMemoryRandomAccessStream::new()?;
        let writer = DataWriter::CreateDataWriter(&stream.GetOutputStreamAt(0)?)?;
        for chunk in chunks {
            writer.WriteBytes(&chunk)?;
            writer.StoreAsync()?.get()?;
        }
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
            stream_task: None,
            cache_file: None,
        })
    }

    /// 以 Core 本机回环随机令牌代理 URL 初始化渐进式 WinRT 播放器（不向平台暴露上游直链与脚本）。
    pub(super) fn prepare_progressive_uri(
        proxy_url: &str,
        proxy: RunningAudioProxy,
        stream_task: tokio::task::JoinHandle<()>,
        cache_file: PathBuf,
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
            stream_task: Some(stream_task),
            cache_file: Some(cache_file),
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
    pub(super) async fn play(&self, scope: &str, args: &Value) -> Result<Value> {
        let volume = match args.get("volume_pct") {
            Some(v) => v
                .as_i64()
                .filter(|v| (0..=100).contains(v))
                .ok_or("E_TOOL_ARGUMENTS")? as i32,
            None => 85,
        };
        let ticket = self.play_generation.fetch_add(1, Ordering::SeqCst) + 1;
        let rec = self.recording(scope, args)?;
        let snapshot = self.registry.snapshot();
        if snapshot.sources.is_empty() {
            return Err("E_MUSIC_NO_SOURCE");
        }
        let generation = snapshot.generation;
        let quality = args["quality"].as_str().unwrap_or("flac");
        let requested_quality =
            gh_music::QualityTier::from_wire(quality).ok_or("E_TOOL_ARGUMENTS")?;
        let platform_str = rec["platform"].as_str().unwrap_or("wy");
        let music_info = rec.get("identity").cloned().unwrap_or_else(|| rec.clone());
        let expected_duration_ms = rec["duration_ms"].as_u64().filter(|n| *n > 0);

        let source_items: Vec<gh_protocol::MusicSourceItem> = snapshot
            .sources
            .iter()
            .map(|s| gh_protocol::MusicSourceItem {
                id: s.id.clone(),
                name: s.name.clone(),
                version: s.version.clone(),
                priority: s.priority,
                sha256: s.sha256.clone(),
                script: s.script.clone(),
                fetch_url: String::new(),
                verified_platforms: Default::default(),
                failed_platforms: Default::default(),
            })
            .collect();
        let engine = RustMediaEngine::from_env();
        let resolved = engine
            .resolve_track_url(&source_items, platform_str, quality, &music_info)
            .await
            .map_err(|e| e.as_code())?;

        let proxy = RunningAudioProxy::start().await.map_err(|_| UNAVAILABLE)?;
        let cache_dir = self.config_store.root().join("cache");
        let _ = std::fs::create_dir_all(&cache_dir);
        let cache_file = cache_dir.join(format!("stream_{ticket}_{}.bin", gh_protocol::new_id()));

        let (head_tx, head_rx) =
            oneshot::channel::<std::result::Result<(String, VerifiedAudioHead), &'static str>>();
        let proxy_state = proxy.state.clone();
        let cache_for_task = cache_file.clone();
        let opts = StreamToFileOptions {
            target_path: cache_for_task.clone(),
            resume_offset: 0,
            expected_etag: None,
            expected_total: None,
            quality: resolved.quality,
            expected_duration_ms,
        };
        let resolved_url = resolved.url.clone();
        let resolved_headers = resolved.headers.clone();

        let stream_task = tokio::spawn(async move {
            let mut head_sender = Some(head_tx);
            let active_token = std::sync::Mutex::new(Option::<String>::None);
            let outcome = engine
                .stream_audio_to_file(
                    &resolved_url,
                    &resolved_headers,
                    &opts,
                    |head| {
                        let expected_total = head.total_bytes.unwrap_or(0);
                        match proxy_state.register_progressive_file(
                            cache_for_task.clone(),
                            head.mime_type.clone(),
                            expected_total,
                            30 * 60 * 1000,
                        ) {
                            Ok((tok, _)) => {
                                *active_token.lock().expect("token lock") = Some(tok.clone());
                                if let Some(tx) = head_sender.take() {
                                    let _ = tx.send(Ok((tok, head)));
                                }
                            }
                            Err(_) => {
                                if let Some(tx) = head_sender.take() {
                                    let _ = tx.send(Err(UNAVAILABLE));
                                }
                            }
                        }
                    },
                    |written, _total| {
                        let tok = active_token.lock().expect("token lock").clone();
                        if let Some(tok) = tok.as_deref() {
                            proxy_state.publish_progress(tok, written);
                        }
                    },
                )
                .await;

            let tok = active_token.lock().expect("token lock").clone();
            match outcome {
                Ok(done) => {
                    if let Some(tok) = tok.as_deref() {
                        proxy_state.mark_stream_ended(tok, done.total_written, true);
                    }
                }
                Err(err) => {
                    if let Some(tok) = tok.as_deref() {
                        proxy_state.mark_stream_ended(tok, 0, false);
                    }
                    if let Some(tx) = head_sender.take() {
                        let _ = tx.send(Err(err.as_code()));
                    }
                }
            }
        });

        // 仅等待首包通过容器魔数校验（绝不阻塞等待整首歌曲下载完毕）。
        let (token, head) = match tokio::time::timeout(Duration::from_secs(20), head_rx).await {
            Ok(Ok(Ok(pair))) => pair,
            Ok(Ok(Err(code))) => {
                stream_task.abort();
                proxy.stop();
                let _ = std::fs::remove_file(&cache_file);
                return Err(code);
            }
            _ => {
                stream_task.abort();
                proxy.stop();
                let _ = std::fs::remove_file(&cache_file);
                return Err(UNAVAILABLE);
            }
        };

        let proxy_url = proxy.stream_url(&token);
        let prepared = tokio::task::spawn_blocking(move || {
            ActivePlayer::prepare_progressive_uri(&proxy_url, proxy, stream_task, cache_file)
        })
        .await
        .map_err(|_| UNAVAILABLE)?
        .map_err(|_| UNAVAILABLE)?;

        let _guard = self.sync_lock.lock().await;
        let mut active = self.native.lock().map_err(|_| UNAVAILABLE)?;
        if self.play_generation.load(Ordering::SeqCst) != ticket
            || self.registry.snapshot().generation != generation
        {
            return Err("E_MUSIC_SOURCE_CHANGED");
        }
        prepared
            .player
            .SetVolume(volume as f64 / 100.0)
            .map_err(|_| UNAVAILABLE)?;
        prepared.player.Play().map_err(|_| UNAVAILABLE)?;
        *active = Some(prepared);

        let (session, _) = self.player.start_session(
            ticket,
            rec["track_id"].as_str().unwrap_or_default().into(),
            rec["title"].as_str().unwrap_or_default().into(),
            rec["artist"].as_str().unwrap_or_default().into(),
            String::new(),
            head.mime_type.clone(),
            rec["duration_ms"].as_i64().unwrap_or(0),
            volume,
            "silent".into(),
            vec![],
            None,
        );
        Ok(json!({
            "session_id": session.session_id,
            "status": "buffering",
            "playback": session,
            "requested_quality": requested_quality.as_str(),
            "actual_quality": resolved.quality.as_str(),
            "format": head.format,
            "progressive": true,
        }))
    }

    /// 执行本地播放控制指令（播放、暂停、停止、进度跳转、音量调节与状态查询）。
    pub(super) fn native_control(
        &self,
        action: &str,
        pos: Option<i64>,
        vol: Option<i32>,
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
