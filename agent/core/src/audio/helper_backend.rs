//! 跨平台 Helper/APK 音频后端（D025/D029）：Core 完成搜索、解析、下载与分段 TTS 合成，
//! 播放与控制经原生 `audio.play`/`audio.enqueue`/`audio.control`/`audio.overlay` RPC 执行，
//! 与 Go 1.0 `music_tools.go`/`tts_tools.go`/`tts_queue.go` 的路由和结果形状一一对应。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gh_protocol::AudioPlay;
use serde_json::{json, Value};
use tokio::sync::oneshot;

use super::local_proxy::RunningAudioProxy;
use super::tts_prep::prepare_tts_speak_input;
use super::CoreAudioRuntime;
use crate::config::CoreConfig;
use crate::ipc::NativeHelperBridge;

const UNAVAILABLE: &str = "E_PLAYER_UNAVAILABLE";
const DECODE_FAILED: &str = "E_PLAYBACK_DECODE_FAILED";
const SYNTH_FAILED: &str = "E_TTS_SYNTH_FAILED";
const INVALID: &str = "E_TOOL_ARGUMENTS";

type Result<T> = std::result::Result<T, String>;

/// 活跃 Helper 音乐会话：持有回环代理与后台流式落盘任务，替换或停止时立即回收。
pub(super) struct HelperMusicSession {
    pub session_id: String,
    pub helper_instance: u64,
    pub track_id: String,
    requested_quality: String,
    strict_quality: bool,
    source_sha: String,
    platform: String,
    song_id: String,
    resolved_quality: Option<gh_music::QualityTier>,
    excluded: Vec<gh_music::ExcludedChoice>,
    last_position_ms: i64,
    pub volume_pct: i32,
    pub marquee_mode: String,
    pub retrying: bool,
    pub ticket: u64,
    pub scope: String,
    pub _proxy: RunningAudioProxy,
    _work: crate::tasks::WorkGuard,
}

pub(super) type SaveProgress = tokio::sync::watch::Receiver<Option<PathBuf>>;

struct Archive {
    dir: PathBuf,
    artist: String,
    title: String,
    scanner: Option<Arc<NativeHelperBridge>>,
}

impl Archive {
    fn destination(&self, format: &str) -> Option<PathBuf> {
        let name = super::catalog::track_filename("", &self.title, &self.artist, format).ok()?;
        Some(self.dir.join(name))
    }
}

/// 活跃 Helper 朗读会话：Core 保存全部分段文本并按需合成，队列推进由 Core 驱动（对齐
/// Go 非原生队列路径：`audio.play` 播放当前段，`ended` 事件触发下一段）。
pub(super) struct HelperSpeechSession {
    pub id: String,
    pub helper_instance: u64,
    pub cfg: CoreConfig,
    settings: gh_protocol::TtsConfigSyncPayload,
    pub title: String,
    pub chunks: Vec<String>,
    pub raw_chunks: Mutex<Vec<Option<Vec<u8>>>>,
    pub index: AtomicI32,
    pub revision: AtomicI32,
    pub volume_pct: AtomicI32,
    pub marquee_mode: Mutex<String>,
    pub music_policy: String,
    pub voice: String,
    pub rate: String,
    pub pitch: String,
    pub style_preset: String,
    pub save_audio_path: Option<PathBuf>,
    pub proxy: Mutex<Option<RunningAudioProxy>>,
    pub driver: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl HelperSpeechSession {
    fn abort_driver(&self) {
        if let Some(handle) = self.driver.lock().expect("speech driver lock").take() {
            handle.abort();
        }
    }
}

impl Drop for HelperSpeechSession {
    fn drop(&mut self) {
        if let Ok(driver) = self.driver.get_mut() {
            if let Some(handle) = driver.take() {
                handle.abort();
            }
        }
        if let Ok(proxy) = self.proxy.get_mut() {
            if let Some(proxy) = proxy.take() {
                proxy.stop();
            }
        }
    }
}

fn helper_err(message: String) -> String {
    // Native errors may contain local paths, stream URLs or provider diagnostics.
    [
        DECODE_FAILED,
        "E_AUDIO_QUEUE_STALE",
        INVALID,
        "E_CANCELLED",
        "E_CAP_UNSUPPORTED",
    ]
    .into_iter()
    .find(|code| {
        message
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .any(|part| part == *code)
    })
    .unwrap_or(UNAVAILABLE)
    .to_owned()
}

/// 校验 Helper 已注册且声明音频能力（对齐 Go `link == nil || !link.audio`）。
fn require_audio_helper(native: &NativeHelperBridge) -> Result<u64> {
    let snap = native.snapshot();
    if snap.helper_state != "ready" || !snap.audio_ready {
        return Err(UNAVAILABLE.into());
    }
    Ok(snap.instance_id)
}

pub(super) async fn audio_rpc(
    native: &NativeHelperBridge,
    method: &str,
    params: Value,
    timeout_sec: u64,
) -> Result<Value> {
    let reply = native
        .call_method(method, params, Duration::from_secs(timeout_sec))
        .await
        .map_err(helper_err)?;
    // Helper 的 JSON-RPC result 是 Go `captureReply` 同形的 `{data, error}` 封装：
    // 非空 `error` 转为错误，存在 `data` 时返回其内容（对齐 Go `audioRPCOn` 返回 `reply.Data`）。
    if let Some(err) = reply.get("error").and_then(Value::as_str) {
        if !err.is_empty() {
            return Err(helper_err(err.to_owned()));
        }
    }
    Ok(reply.get("data").cloned().unwrap_or(reply))
}

/// 等待播放启动状态（对齐 Go `waitAudioStart`：最多 2 秒等待非 buffering 事件）。
async fn wait_audio_start(
    native: &Arc<NativeHelperBridge>,
    instance: u64,
    channel: &str,
    session_id: &str,
    reply: &Value,
) -> String {
    if let Some(state) = reply.get("state").and_then(Value::as_str) {
        if !state.is_empty() && state != "buffering" {
            return state.to_owned();
        }
    }
    let mut events = native.audio_events(channel);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if native.snapshot().instance_id != instance {
            return "error".into();
        }
        let latest = events.borrow_and_update().clone();
        if let Some((inst, event)) = latest {
            if inst == instance && event.channel == channel && event.session_id == session_id {
                match event.state.as_str() {
                    "playing" | "paused" | "ended" | "stopped" | "error" | "speaking" => {
                        return event.state.clone();
                    }
                    _ => {}
                }
            }
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return "buffering".into();
        }
        if !matches!(
            tokio::time::timeout(remaining, events.changed()).await,
            Ok(Ok(()))
        ) {
            return "buffering".into();
        }
    }
}

/// 将本地代理流会话与流式下载任务组装为 `AudioPlay` 载荷所需的公共流式管线。
pub(super) struct ProgressiveStream {
    pub(super) proxy: RunningAudioProxy,
    pub(super) stream_url: String,
    pub(super) mime_type: String,
    format: String,
    estimate:Option<gh_music::AudioIntegrityVerdict>,
    total_bytes: Option<u64>,
    pub(super) archive: Option<SaveProgress>,
}

impl CoreAudioRuntime {
    /// 启动"解析直链 -> 回环代理 -> 后台流式落盘 -> 首包验证即起播"的 Helper 播放管线。
    async fn stage_progressive_stream(
        &self,
        resolved: gh_music::ResolvedAudioUrl,
        expected_duration_ms: Option<u64>,
        ticket: u64,
        archive: Option<Arc<Archive>>,
    ) -> std::result::Result<ProgressiveStream, &'static str> {
        let mut proxy = RunningAudioProxy::start().await.map_err(|_| UNAVAILABLE)?;
        let cache_dir = self.config_store.root().join("cache");
        if cache_dir.ancestors().any(Path::is_symlink) {
            return Err(UNAVAILABLE);
        }
        std::fs::create_dir_all(&cache_dir).map_err(|_| UNAVAILABLE)?;
        let cache_file = cache_dir.join(format!("stream_{ticket}_{}.bin", gh_protocol::new_id()));

        let (head_tx, head_rx) = oneshot::channel::<
            std::result::Result<(String, gh_music::VerifiedAudioHead), &'static str>,
        >();
        let proxy_state = proxy.state.clone();
        let cache_for_task = cache_file.clone();
        let opts = gh_music::StreamToFileOptions {
            target_path: cache_for_task.clone(),
            resume_offset: 0,
            expected_etag: None,
            expected_total: None,
            quality: resolved.quality,
            expected_duration_ms,
        };
        let resolved_url = resolved.url.clone();
        let resolved_headers = resolved.headers.clone();
        let engine = gh_music::RustMediaEngine::from_env();
        let (saved, progress) = tokio::sync::watch::channel(None);
        let archive_task = archive.clone();
        let work = self.work.acquire();
        let stream_task = tokio::spawn(async move {
            let _work = work;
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
                    if let Some(target) = archive_task {
                        if let Some(path) = target.destination(&done.format) {
                            let dest = path.clone();
                            let copied = tokio::task::spawn_blocking(move || {
                                super::downloads::archive_cache(
                                    &cache_for_task,
                                    &dest,
                                    done.total_written,
                                )
                            })
                            .await;
                            if matches!(copied, Ok(Ok(()))) {
                                saved.send_replace(Some(path.clone()));
                                if let Some(native) = &target.scanner {
                                    let _ = native
                                        .call_method(
                                            "audio.scan",
                                            json!({"path":path}),
                                            Duration::from_secs(2),
                                        )
                                        .await;
                                }
                            } else {
                                tracing::warn!("could not save verified music cache");
                            }
                        }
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

        proxy.own_cache(cache_file.clone(), Some(stream_task.abort_handle()));
        // 已知长度流在首包后即触发 `head_rx`；未知长度（chunked）流需先完整落盘并通过校验（M05 25s 保护）。
        let (token, head) = match tokio::time::timeout(Duration::from_secs(25), head_rx).await {
            Ok(Ok(Ok(pair))) => pair,
            Ok(Ok(Err(code))) => {
                stream_task.abort();
                proxy.stop();
                let _ = std::fs::remove_file(&cache_file);
                return Err(code);
            }
            failed => {
                stream_task.abort();
                proxy.stop();
                let _ = std::fs::remove_file(&cache_file);
                return Err(if failed.is_err() {
                    "E_MUSIC_TIMEOUT"
                } else {
                    UNAVAILABLE
                });
            }
        };
        let stream_url = proxy.stream_url(&token);
        Ok(ProgressiveStream {
            proxy,
            archive: archive.map(|_| progress),
            stream_url,
            mime_type: head.mime_type,
            estimate:head.estimate,
            format: head.format,
            total_bytes: head.total_bytes,
        })
    }

    /// Helper 路径 `music.play`：track_id/平台身份/本地路径三种输入（对齐 Go `playMusic`）。
    pub(super) async fn helper_play(
        &self,
        native: &Arc<NativeHelperBridge>,
        scope: &str,
        args: &Value,
        strict_quality: bool,
    ) -> Result<Value> {
        let ticket = self.play_generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.helper_play_attempt(native, scope, args, ticket, strict_quality, Vec::new(), false, None)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn helper_play_attempt(
        &self,
        native: &Arc<NativeHelperBridge>,
        scope: &str,
        args: &Value,
        ticket: u64,
        strict_quality: bool,
        excluded: Vec<gh_music::ExcludedChoice>,
        retry: bool,
        resume_position_ms: Option<i64>,
    ) -> Result<Value> {
        let instance = require_audio_helper(native)?;
        let (staged, meta) = self
            .stage_track(Some(native), scope, args, ticket, strict_quality, &excluded)
            .await?;
        let res = self
            .start_helper_music(
                native,
                instance,
                ticket,
                scope,
                strict_quality,
                excluded,
                retry,
                gh_protocol::new_id(),
                staged,
                meta,
            )
            .await?;
        if let Some(pos) = resume_position_ms.filter(|p| *p > 2_000) {
            // M05: 切源恢复后按原进度尽量 seek 续播（失败不阻断正常播放）。
            let _ = native
                .call_method(
                    "audio.control",
                    json!({"channel":"music","action":"seek","position_ms":pos}),
                    Duration::from_secs(3),
                )
                .await;
        }
        Ok(res)
    }

    pub(super) async fn stage_track(
        &self,
        native: Option<&Arc<NativeHelperBridge>>,
        scope: &str,
        args: &Value,
        ticket: u64,
        strict_quality: bool,
        excluded: &[gh_music::ExcludedChoice],
    ) -> Result<(ProgressiveStream, HelperMusicMeta)> {
        let volume = match args.get("volume_pct") {
            Some(v) => v
                .as_i64()
                .filter(|v| (0..=100).contains(v))
                .ok_or_else(|| INVALID.to_owned())? as i32,
            None => 80,
        };
        let marquee = args
            .get("marquee_mode")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("flash_then_banner")
            .to_owned();

        if let Some(raw_path) = args
            .get("path")
            .and_then(Value::as_str)
            .filter(|p| !p.is_empty())
        {
            // 本地授权路径播放：魔数校验容器格式，同名 .lrc 提供歌词字幕（对齐 Go）。
            let path = Path::new(raw_path);
            if !path.is_absolute() || path.ancestors().any(Path::is_symlink) {
                return Err(INVALID.into());
            }
            let meta = std::fs::metadata(path).map_err(|_| "E_FS_IO".to_owned())?;
            if !meta.is_file() {
                return Err("E_FS_IO".into());
            }
            let mut header = [0u8; 64];
            let read = {
                use std::io::Read;
                let mut file = std::fs::File::open(path).map_err(|_| "E_FS_IO".to_owned())?;
                file.read(&mut header).unwrap_or(0)
            };
            let detected = gh_music::detect_audio_format(&header[..read]);
            if detected == gh_music::AudioFormat::Unknown {
                return Err(DECODE_FAILED.into());
            }
            let format = detected.extension().to_owned();
            let size_bytes = meta.len();
            let title = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_owned();
            let mut subtitles = vec![];
            if args
                .get("show_lyric")
                .and_then(Value::as_bool)
                .unwrap_or(true)
            {
                let lrc_path = path.with_extension("lrc");
                if !lrc_path.is_symlink() && lrc_path.is_file() {
                    use std::io::Read;
                    let mut raw = Vec::new();
                    if std::fs::File::open(&lrc_path)
                        .and_then(|f| f.take(128 << 10).read_to_end(&mut raw))
                        .is_ok()
                    {
                        subtitles = gh_music::parse_lrc(&String::from_utf8_lossy(&raw));
                    }
                }
            }
            let proxy = RunningAudioProxy::start()
                .await
                .map_err(|_| UNAVAILABLE.to_owned())?;
            let token = proxy
                .state
                .register_file(
                    path.to_path_buf(),
                    detected.mime_type(),
                    size_bytes,
                    30 * 60 * 1000,
                )
                .map_err(|_| UNAVAILABLE.to_owned())?;
            let stream_url = proxy.stream_url(&token);
            let staged = ProgressiveStream {
                proxy,
                archive: None,
                stream_url,
                mime_type: detected.mime_type().to_owned(),
                format: format.clone(),
                estimate:None,
                total_bytes: Some(size_bytes),
            };
            return Ok((
                staged,
                HelperMusicMeta {
                    track_id: String::new(),
                    title,
                    artist: String::new(),
                    platform: String::new(),
                    duration_ms: 0,
                    volume,
                    marquee,
                    subtitles,
                    requested_quality: String::new(),
                    actual_quality: String::new(),
                    bitrate_kbps:None,
                    quality_evidence:"unknown",
                    resolved_by_source: String::new(),
                    source_sha: String::new(),
                    resolved_song_id: String::new(),
                    resolved_quality: None,
                    failover_reason: None,
                    format,
                    size_bytes,
                    local_path: Some(raw_path.to_owned()),
                },
            ));
        }

        // 在线曲目：解析身份（keyword 最多保留 3 条候选） -> 音源脚本解析直链 -> 首包/整曲验证。
        if self.registry.snapshot().sources.is_empty() {
            return Err("E_MUSIC_NO_SOURCE".into());
        }
        let candidates = self.recordings(scope, args).await.map_err(str::to_owned)?;
        let quality = args
            .get("quality")
            .and_then(Value::as_str)
            .unwrap_or("flac");
        let snapshot = self.registry.snapshot();
        let requested = gh_music::QualityTier::from_wire(quality)
            .ok_or_else(|| "E_TOOL_ARGUMENTS".to_owned())?;
        let engine = gh_music::RustMediaEngine::from_env();
        let save_folder = if args["save_local"] == true {
            let folder = if let Some(helper) = native {
                let folder = audio_rpc(helper, "audio.folder", json!({}), 3).await?;
                folder
                    .as_str()
                    .ok_or_else(|| UNAVAILABLE.to_owned())?
                    .to_owned()
            } else {
                String::new()
            };
            Some(super::catalog::folder(&self.platform, &folder).map_err(str::to_owned)?)
        } else {
            None
        };
        let interrupted = async {
            loop {
                if ticket != self.play_generation.load(Ordering::SeqCst) {
                    return "E_CANCELLED";
                }
                if self.registry.snapshot().generation != snapshot.generation {
                    return "E_MUSIC_SOURCE_CHANGED";
                }
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
        };
        tokio::pin!(interrupted);

        let mut last_err = "E_MUSIC_DOWNLOAD_FAILED".to_owned();
        let mut chosen_result = None;
        for (cand_idx, rec) in candidates.iter().enumerate() {
            let title = rec["title"].as_str().unwrap_or_default().to_owned();
            let artist = rec["artist"].as_str().unwrap_or_default().to_owned();
            let duration_ms = rec["duration_ms"].as_i64().unwrap_or(0);
            let archive = save_folder.as_ref().map(|dir| {
                Arc::new(Archive {
                    dir: dir.clone(),
                    title: title.clone(),
                    artist: artist.clone(),
                    scanner: native
                        .cloned()
                        .filter(|_| self.platform == gh_protocol::Platform::Android),
                })
            });
            let mut selection = match gh_music::AudioSelection::new_with_options(
                &snapshot,
                &self.health,
                rec,
                requested,
                strict_quality,
                excluded,
            ) {
                Ok(sel) => sel,
                Err(e) => {
                    last_err = e.as_code().to_owned();
                    continue;
                }
            };
            let expected_duration_ms = (duration_ms > 0).then_some(duration_ms as u64);
            let mut remaining = 3;
            let resolved_pair = loop {
                let choice = tokio::select! {
                    biased;
                    code=&mut interrupted=>return Err(code.into()),
                    result=selection.next(&engine,&self.health)=>match result {
                        Ok(c) => c,
                        Err(e) => {
                            last_err = e.as_code().to_owned();
                            break None;
                        }
                    },
                };
                let prepare = async {
                    let lyrics = async {
                        if args["show_lyric"] == false {
                            return Vec::new();
                        }
                        engine
                            .choice_lyric(&choice)
                            .await
                            .map(|text| gh_music::parse_lrc(&text))
                            .unwrap_or_default()
                    };
                    tokio::join!(
                        self.stage_progressive_stream(
                            choice.resolved.clone(),
                            expected_duration_ms,
                            ticket,
                            archive.clone()
                        ),
                        tokio::time::timeout(Duration::from_secs(2), lyrics)
                    )
                };
                let (staged, subtitles) = tokio::select! {
                    biased;
                    code=&mut interrupted=>return Err(code.into()),
                    result=prepare=>result,
                };
                if ticket != self.play_generation.load(Ordering::SeqCst) {
                    return Err("E_CANCELLED".into());
                }
                if self.registry.snapshot().generation != snapshot.generation {
                    return Err("E_MUSIC_SOURCE_CHANGED".into());
                }
                match staged {
                    Ok(stream) => {
                        choice.success(&self.health);
                        break Some((stream, subtitles.unwrap_or_default(), choice));
                    }
                    Err("E_MUSIC_LOCAL_IO") | Err(UNAVAILABLE) => return Err(UNAVAILABLE.into()),
                    Err(code) => {
                        choice.failure(&self.health, code);
                        last_err = code.to_owned();
                        if remaining == 0 || !selection.has_more() {
                            break None;
                        }
                        remaining -= 1;
                    }
                }
            };
            if let Some((stream, subtitles, choice)) = resolved_pair {
                chosen_result = Some((rec.clone(), cand_idx, stream, subtitles, choice));
                break;
            }
        }
        let Some((rec, cand_idx, staged, subtitles, choice)) = chosen_result else {
            return Err(last_err);
        };
        let track_id = rec["track_id"].as_str().unwrap_or_default().to_owned();
        let title = rec["title"].as_str().unwrap_or_default().to_owned();
        let artist = rec["artist"].as_str().unwrap_or_default().to_owned();
        let platform = choice.platform.to_owned();
        let duration_ms = rec["duration_ms"].as_i64().unwrap_or(0);
        let actual_quality = staged
            .estimate
            .as_ref()
            .and_then(|v| v.actual_quality.clone())
            .unwrap_or_else(|| choice.resolved.quality.as_str().to_owned());
        let bitrate_kbps = staged.estimate.as_ref().and_then(|v| v.bitrate_kbps);
        let quality_evidence = match staged.estimate.as_ref().map(|v| v.quality_evidence) {
            Some(gh_music::QualityEvidence::VerifiedLossless) => "verified",
            Some(_) => "estimated",
            None => "unknown",
        };
        let resolved_by_source = choice.source.name.clone();
        let source_sha = choice.source.sha256.clone();
        let resolved_song_id = choice.song_id.clone();
        let resolved_quality = Some(choice.resolved.quality);
        let failover_reason = match (cand_idx > 0, choice.failover_reason) {
            (true, Some(r)) => Some(format!("已自动切换至第 {} 候选曲目；{r}", cand_idx + 1)),
            (true, None) => Some(format!("已自动切换至第 {} 候选曲目", cand_idx + 1)),
            (false, r) => r,
        };
        let format = staged.format.clone();
        let size_bytes = staged.total_bytes.unwrap_or(0);

        Ok((
            staged,
            HelperMusicMeta {
                track_id,
                title,
                artist,
                platform,
                duration_ms,
                volume,
                marquee,
                subtitles,
                requested_quality: quality.to_owned(),
                actual_quality,
                bitrate_kbps,
                quality_evidence,
                resolved_by_source,
                source_sha,
                resolved_song_id,
                resolved_quality,
                failover_reason,
                format,
                size_bytes,
                local_path: None,
            },
        ))
    }

    #[allow(clippy::too_many_arguments)]
    async fn start_helper_music(
        &self,
        native: &Arc<NativeHelperBridge>,
        instance: u64,
        ticket: u64,
        scope: &str,
        strict_quality: bool,
        excluded: Vec<gh_music::ExcludedChoice>,
        retry: bool,
        session_id: String,
        staged: ProgressiveStream,
        meta: HelperMusicMeta,
    ) -> Result<Value> {
        let _guard = self.sync_lock.lock().await;
        if self.play_generation.load(Ordering::SeqCst) != ticket
            || native.snapshot().instance_id != instance
        {
            return Err("E_CANCELLED".into());
        }
        let mut subtitle_parts = vec![];
        if !meta.artist.is_empty() {
            subtitle_parts.push(meta.artist.clone());
        }
        if !meta.actual_quality.is_empty() {
            subtitle_parts.push(meta.actual_quality.to_ascii_uppercase());
        }
        let play = AudioPlay {
            channel: "music".into(),
            session_id: session_id.clone(),
            chunk_index: 0,
            revision: 1,
            total_chunks: 1,
            stream_url: staged.stream_url.clone(),
            mime_type: staged.mime_type.clone(),
            title: meta.title.clone(),
            artist: meta.artist.clone(),
            subtitle: subtitle_parts.join(" · "),
            badge_label: "♪ 正在播放".into(),
            voice: String::new(),
            volume_pct: meta.volume,
            duration_ms: meta.duration_ms,
            music_policy: String::new(),
            marquee_mode: meta.marquee.clone(),
            subtitles: meta.subtitles.clone(),
        };
        let reply = match audio_rpc(
            native,
            "audio.play",
            serde_json::to_value(&play).map_err(|_| UNAVAILABLE.to_owned())?,
            25,
        )
        .await
        {
            Ok(reply) => reply,
            Err(err) => {
                return Err(err);
            }
        };
        // audio.play replaces the native channel. An additional stop would target the new track.
        if self.play_generation.load(Ordering::SeqCst) != ticket
            || native.snapshot().instance_id != instance
        {
            if native.snapshot().instance_id == instance {
                let _ = native.call_method("audio.control",
                    json!({"channel":"music","action":"stop","session_id":session_id,"revision":1}),
                    Duration::from_secs(2)).await;
            }
            return Err("E_CANCELLED".into());
        }
        self.player.start_named_session(
            session_id.clone(),
            instance,
            meta.track_id.clone(),
            meta.title.clone(),
            meta.artist.clone(),
            staged.stream_url.clone(),
            staged.mime_type.clone(),
            meta.duration_ms,
            meta.volume,
            if meta.marquee.is_empty() {
                "flash_then_banner".into()
            } else {
                meta.marquee.clone()
            },
            meta.subtitles.clone(),
            None,
        );
        *self.save_progress.lock().expect("music archive lock") = staged
            .archive
            .map(|progress| (session_id.clone(), progress));
        *self.helper_music.lock().expect("helper music lock") = Some(HelperMusicSession {
            session_id: session_id.clone(),
            helper_instance: instance,
            track_id: meta.track_id.clone(),
            requested_quality: meta.requested_quality.clone(),
            strict_quality,
            source_sha: meta.source_sha.clone(),
            platform: meta.platform.clone(),
            song_id: meta.resolved_song_id.clone(),
            resolved_quality: meta.resolved_quality,
            excluded,
            last_position_ms: 0,
            volume_pct: meta.volume,
            marquee_mode: meta.marquee.clone(),
            retrying: retry,
            ticket,
            scope: scope.to_owned(),
            _proxy: staged.proxy,
            _work: self.work.acquire(),
        });
        drop(_guard);
        let status = wait_audio_start(native, instance, "music", &session_id, &reply).await;
        if self.play_generation.load(Ordering::SeqCst) != ticket
            || native.snapshot().instance_id != instance
        {
            return Err("E_CANCELLED".into());
        }
        if status == "error" {
            let _guard = self.sync_lock.lock().await;
            if self.play_generation.load(Ordering::SeqCst) != ticket {
                return Err("E_CANCELLED".into());
            }
            self.stop_helper_music(native).await;
            return Err(DECODE_FAILED.into());
        }
        Ok(json!({
            "status": status,
            "engine": self.player.engine_name(),
            "marquee_mode": meta.marquee,
            "track_id": meta.track_id,
            "title": meta.title,
            "artist": meta.artist,
            "platform": meta.platform,
            "resolved_by_source": meta.resolved_by_source,
            "requested_quality": meta.requested_quality,
            "actual_quality": meta.actual_quality,
            "bitrate_kbps":meta.bitrate_kbps, "quality_evidence":meta.quality_evidence,
            "failover_reason": meta.failover_reason,
            "duration_ms": meta.duration_ms,
            "volume_pct": meta.volume,
            "has_lyric": !meta.subtitles.is_empty(),
            "saved_path": meta.local_path.unwrap_or_default(),
            "format": meta.format,
            "size_bytes": meta.size_bytes,
            "session_id": session_id,
        }))
    }

    async fn stop_helper_music(&self, native: &Arc<NativeHelperBridge>) {
        self.play_generation.fetch_add(1, Ordering::SeqCst);
        let old_session = self.helper_music.lock().expect("helper music lock").take();
        if let Some(old) = old_session {
            let stop =
                json!({"channel":"music","action":"stop","session_id":old.session_id,"revision":1});
            let _ = native
                .call_method("audio.control", stop, Duration::from_secs(2))
                .await;
        }
        self.player.stop();
    }

    /// Helper 路径 `music.control`：直接透传 `audio.control`/`audio.overlay`（对齐 Go `controlAudio`）。
    pub(super) async fn helper_music_control(
        &self,
        native: &Arc<NativeHelperBridge>,
        args: &Value,
    ) -> Result<Value> {
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("status");
        let _guard = self.sync_lock.lock().await;
        let snap = native.snapshot();
        if action == "status" && (snap.helper_state != "ready" || !snap.audio_ready) {
            return Ok(json!({"state":"idle"}));
        }
        require_audio_helper(native)?;
        if action == "stop" {
            self.play_generation.fetch_add(1, Ordering::SeqCst);
        }
        let method = if action == "marquee" {
            "audio.overlay"
        } else {
            "audio.control"
        };
        let params = json!({
            "channel": "music",
            "action": action,
            "position_ms": args.get("position_ms").cloned().unwrap_or(Value::Null),
            "volume_pct": args.get("volume_pct").cloned().unwrap_or(Value::Null),
            "marquee_mode": args.get("marquee_mode").cloned().unwrap_or(Value::Null),
        });
        let mut data = audio_rpc(native, method, params, 10).await?;
        if native.snapshot().instance_id != snap.instance_id {
            return Err("E_CANCELLED".into());
        }
        let mut music = self.helper_music.lock().expect("helper music lock");
        if action == "stop" {
            music.take();
            self.player.stop();
        } else if let Some(active) = music
            .as_mut()
            .filter(|s| s.helper_instance == snap.instance_id)
        {
            if data["session_id"]
                .as_str()
                .is_some_and(|id| id != active.session_id)
            {
                return Err("E_AUDIO_QUEUE_STALE".into());
            }
            if data.is_object() && !matches!(data["state"].as_str(), Some("idle" | "stopped")) {
                data["session_id"] = json!(active.session_id);
                data["track_id"] = json!(active.track_id);
                data["requested_quality"] = json!(active.requested_quality);
            }
            if action == "volume" {
                if let Some(volume) = args["volume_pct"].as_i64() {
                    active.volume_pct = volume as i32;
                }
            } else if action == "marquee" {
                if let Some(mode) = args["marquee_mode"].as_str() {
                    active.marquee_mode = mode.to_owned();
                }
            }
        }
        Ok(data)
    }

    /// 消费原生 `audio.state_changed` 事件：按（实例、会话、revision）隔离更新音乐播放状态，
    /// 终态回收代理与缓存；解码失败按 Go 语义原地重试一次（对齐 `applyMusicStateLocked`）。
    pub(crate) async fn apply_helper_audio_event(
        self: &Arc<Self>,
        native: &Arc<NativeHelperBridge>,
        instance: u64,
        event: &gh_protocol::AudioState,
    ) {
        if event.channel != "music" {
            return;
        }
        if native.snapshot().instance_id != instance {
            return;
        }
        let mut guard = self.helper_music.lock().expect("helper music lock");
        let Some(session) = guard.as_mut() else {
            return;
        };
        if session.helper_instance != instance
            || session.session_id != event.session_id
            || !self.player.apply_native_state(instance, event)
        {
            return;
        }
        if event.position_ms > 0 {
            session.last_position_ms = event.position_ms;
        }
        if !matches!(event.state.as_str(), "error" | "stopped" | "ended") {
            return;
        }
        let retry = event.state == "error"
            && !session.retrying
            && !session.track_id.is_empty()
            && (event.reason == "decode_error" || event.error.contains(DECODE_FAILED));
        let ticket = session.ticket;
        if retry
            && self
                .play_generation
                .compare_exchange(ticket, ticket + 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        {
            session.retrying = true;
            // 标记本次失败的音源与组合，防止重试再次选中同一个坏源/坏直链（对齐 Go `musicSelection.reject`）。
            if !session.source_sha.is_empty() && !session.platform.is_empty() {
                self.health
                    .record_server_error(&session.source_sha, &session.platform);
                session.excluded.push(gh_music::ExcludedChoice {
                    source_sha: session.source_sha.clone(),
                    platform: session.platform.clone(),
                    song_id: session.song_id.clone(),
                    quality: session.resolved_quality,
                });
            }
            let scope = session.scope.clone();
            let id = session.session_id.clone();
            let strict_quality = session.strict_quality;
            let excluded = session.excluded.clone();
            let resume_pos = (session.last_position_ms > 2_000).then_some(session.last_position_ms);
            let args = json!({"track_id": session.track_id, "quality":session.requested_quality, "volume_pct":session.volume_pct,
                              "marquee_mode":session.marquee_mode});
            let audio = Arc::clone(self);
            let native = Arc::clone(native);
            tokio::spawn(async move {
                if native.snapshot().instance_id == instance
                    && audio
                        .helper_play_attempt(
                            &native,
                            &scope,
                            &args,
                            ticket + 1,
                            strict_quality,
                            excluded,
                            true,
                            resume_pos,
                        )
                        .await
                        .is_ok()
                {
                    return;
                }
                let mut guard = audio.helper_music.lock().expect("helper music lock");
                if guard
                    .as_ref()
                    .is_some_and(|s| s.session_id == id && s.helper_instance == instance)
                {
                    guard.take();
                    audio.player.stop();
                }
            });
        } else {
            guard.take();
            self.player.stop();
        }
    }

    pub(crate) fn release_stale_audio(&self, native: &NativeHelperBridge) {
        let snapshot = native.snapshot();
        let stale = |id| {
            snapshot.helper_state != "ready" || !snapshot.audio_ready || snapshot.instance_id != id
        };
        {
            let mut outcome = self.speech_outcome.lock().expect("speech outcome");
            if outcome
                .as_ref()
                .and_then(|v| v["_helper_instance"].as_u64())
                .is_some_and(stale)
            {
                outcome.take();
            }
        }
        let mut music = self.helper_music.lock().expect("helper music lock");
        if music.as_ref().is_some_and(|s| stale(s.helper_instance)) {
            music.take();
            self.player.stop();
        }
        let mut speech = self.helper_speech.lock().expect("helper speech lock");
        if speech.as_ref().is_some_and(|s| stale(s.helper_instance)) {
            if let Some(previous) = speech.take() {
                previous.abort_driver();
            }
        }
    }

    /// Helper 路径 `tts.speak`：Core 分段合成首段并经 `audio.play` 起播，后续段由事件驱动。
    pub(crate) async fn helper_speak(
        self: &Arc<Self>,
        cfg: &CoreConfig,
        native: &Arc<NativeHelperBridge>,
        args: &Value,
    ) -> Result<Value> {
        let instance = require_audio_helper(native)?;
        let settings = self.tts.settings();
        let prep = prepare_tts_speak_input(args, &settings, native)
            .await
            .map_err(str::to_owned)?;
        let generation = self.speech_generation.fetch_add(1, Ordering::SeqCst) + 1;
        let voice = if prep.voice.trim().is_empty() {
            settings.voice.clone()
        } else {
            gh_tts::voice_id(&prep.voice)
        };
        let rate = if prep.rate.trim().is_empty() {
            if prep.style_preset == "poetry" {
                "-8%".to_owned()
            } else {
                settings.rate.clone()
            }
        } else {
            prep.rate.clone()
        };
        let pitch = if prep.pitch.trim().is_empty() {
            settings.pitch.clone()
        } else {
            prep.pitch.clone()
        };
        let save_audio_path = match &prep.save_audio_path {
            Some(path) => {
                if !path.is_absolute()
                    || !path
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("mp3"))
                {
                    return Err("save_audio_path 必须是 .mp3 绝对路径".into());
                }
                Some(path.clone())
            }
            None => None,
        };
        let total_chunks = prep.chunks.len() as i32;
        let total_chars = prep.cleaned_text.chars().count();
        let id = format!("tts_{}", gh_protocol::new_id());
        let session = Arc::new(HelperSpeechSession {
            id: id.clone(),
            helper_instance: instance,
            cfg: cfg.clone(),
            settings,
            title: prep.title.clone(),
            chunks: prep.chunks.clone(),
            raw_chunks: Mutex::new(vec![None; prep.chunks.len()]),
            index: AtomicI32::new(0),
            revision: AtomicI32::new(0),
            volume_pct: AtomicI32::new(prep.volume_pct),
            marquee_mode: Mutex::new(prep.marquee_mode.clone()),
            music_policy: prep.music_policy.clone(),
            voice: voice.clone(),
            rate: rate.clone(),
            pitch: pitch.clone(),
            style_preset: prep.style_preset.clone(),
            save_audio_path,
            proxy: Mutex::new(None),
            driver: Mutex::new(None),
        });
        let first = self.synthesize_speech_chunk(cfg, &session, 0).await?;
        {
            let _guard = self.sync_lock.lock().await;
            if self.speech_generation.load(Ordering::SeqCst) != generation
                || native.snapshot().instance_id != instance
            {
                return Err("E_CANCELLED".into());
            }
            // Keep the current channel usable until the helper accepts its replacement.
            self.play_speech_chunk(native, &session, 0, &first).await?;
            let old = self
                .helper_speech
                .lock()
                .expect("helper speech lock")
                .replace(Arc::clone(&session));
            if let Some(old) = old {
                old.abort_driver();
            }
            self.speech_outcome.lock().expect("speech outcome").take();
            self.spawn_speech_driver(native, &session);
        }
        let reply = wait_audio_start(native, instance, "tts", &id, &json!({})).await;
        if self.speech_generation.load(Ordering::SeqCst) != generation
            || native.snapshot().instance_id != instance
        {
            return Err("E_CANCELLED".into());
        }
        let status = match reply.as_str() {
            "error" => return Err(DECODE_FAILED.into()),
            "playing" | "speaking" => "speaking",
            other => other,
        };
        let voice_label = gh_tts::builtin_voices("")
            .into_iter()
            .find(|v| v.id == voice)
            .map(|v| v.short_name)
            .unwrap_or_else(|| voice.clone());
        Ok(json!({
            "status": status,
            "title": prep.title,
            "session_id": id,
            "source": prep.source_kind,
            "volume_pct": prep.volume_pct,
            "marquee_mode": prep.marquee_mode,
            "pitch": pitch,
            "voice": voice,
            "voice_label": voice_label,
            "rate": rate,
            "total_chars": total_chars,
            "total_chunks": total_chunks,
            "estimated_duration_ms": first.duration_ms.saturating_mul(total_chunks as i64),
            "music_policy_applied": prep.music_policy,
            "save_audio_path": session.save_audio_path.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
        }))
    }

    /// 合成指定分段并缓存原始 MP3（供保存音频与前后段跳转复用）。
    async fn synthesize_speech_chunk(
        &self,
        cfg: &CoreConfig,
        session: &HelperSpeechSession,
        index: usize,
    ) -> Result<gh_tts::speech::Speech> {
        let text = session
            .chunks
            .get(index)
            .ok_or_else(|| SYNTH_FAILED.to_owned())?
            .clone();
        let settings = session.settings.clone();
        let input = gh_tts::speech::SpeechInput {
            text,
            style: session.style_preset.clone(),
            voice: session.voice.clone(),
            rate: session.rate.clone(),
            pitch: session.pitch.clone(),
        };
        let speech = synthesize_chunk(cfg, settings, input).await?;
        if speech.audio.len() > 8 << 20
            || !(speech.audio.starts_with(b"ID3")
                || (speech.audio.len() > 2
                    && speech.audio[0] == 255
                    && speech.audio[1] & 224 == 224))
        {
            return Err(SYNTH_FAILED.into());
        }
        if session.save_audio_path.is_none() {
            return Ok(speech);
        }
        if let Ok(mut raw) = session.raw_chunks.lock() {
            let cached: usize = raw.iter().flatten().map(Vec::len).sum();
            let replacing = raw
                .get(index)
                .ok_or("E_CANCELLED")?
                .as_ref()
                .map_or(0, Vec::len);
            if cached - replacing + speech.audio.len() > 128 << 20 {
                return Err(SYNTH_FAILED.into());
            }
            if let Some(slot) = raw.get_mut(index) {
                *slot = Some(speech.audio.clone());
            }
        }
        Ok(speech)
    }

    /// 将一段已合成语音注册到回环代理并经 `audio.play` 交给 Helper 播放。
    async fn play_speech_chunk(
        &self,
        native: &Arc<NativeHelperBridge>,
        session: &Arc<HelperSpeechSession>,
        index: usize,
        speech: &gh_tts::speech::Speech,
    ) -> Result<()> {
        if require_audio_helper(native)? != session.helper_instance {
            return Err("E_CANCELLED".into());
        }
        let cache_dir = self.config_store.root().join("cache");
        if cache_dir.ancestors().any(Path::is_symlink) {
            return Err(UNAVAILABLE.into());
        }
        std::fs::create_dir_all(&cache_dir).map_err(|_| UNAVAILABLE.to_owned())?;
        let cache_file = cache_dir.join(format!(
            "speech_{}_{}.mp3",
            session.id,
            gh_protocol::new_id()
        ));
        let mut proxy = RunningAudioProxy::start()
            .await
            .map_err(|_| UNAVAILABLE.to_owned())?;
        {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&cache_file)
                .map_err(|_| UNAVAILABLE.to_owned())?;
            proxy.own_cache(cache_file.clone(), None);
            file.write_all(&speech.audio)
                .map_err(|_| UNAVAILABLE.to_owned())?;
        }
        let token = proxy
            .state
            .register_file(
                cache_file.clone(),
                "audio/mpeg",
                speech.audio.len() as u64,
                10 * 60 * 1000,
            )
            .map_err(|_| UNAVAILABLE.to_owned())?;
        let stream_url = proxy.stream_url(&token);
        let revision = session.revision.load(Ordering::SeqCst) + 1;
        let total = session.chunks.len() as i32;
        let voice_label = gh_tts::builtin_voices("")
            .into_iter()
            .find(|v| v.id == speech.voice)
            .map(|v| v.short_name)
            .unwrap_or_else(|| speech.voice.clone());
        let play = AudioPlay {
            channel: "tts".into(),
            session_id: session.id.clone(),
            chunk_index: index as i32,
            revision,
            total_chunks: total,
            stream_url,
            mime_type: "audio/mpeg".into(),
            title: session.title.clone(),
            artist: String::new(),
            subtitle: format!("{} · 第 {}/{} 段", voice_label, index + 1, total),
            badge_label: format!("正在朗读 · {}", voice_label),
            voice: speech.voice.clone(),
            volume_pct: session.volume_pct.load(Ordering::SeqCst),
            duration_ms: speech.duration_ms,
            music_policy: session.music_policy.clone(),
            marquee_mode: session
                .marquee_mode
                .lock()
                .map(|mode| mode.clone())
                .unwrap_or_else(|_| "flash_then_banner".into()),
            subtitles: speech.subtitles.clone(),
        };
        let result = audio_rpc(
            native,
            "audio.play",
            serde_json::to_value(&play).map_err(|_| UNAVAILABLE.to_owned())?,
            10,
        )
        .await;
        let reply = result?;
        if require_audio_helper(native)? != session.helper_instance {
            return Err("E_CANCELLED".into());
        }
        if reply["state"] == "error" {
            return Err(DECODE_FAILED.into());
        }
        session.index.store(index as i32, Ordering::SeqCst);
        session.revision.store(revision, Ordering::SeqCst);
        *session.proxy.lock().expect("speech proxy lock") = Some(proxy);
        Ok(())
    }

    fn current_speech(&self, session: &HelperSpeechSession, revision: i32) -> bool {
        self.helper_speech
            .lock()
            .expect("helper speech lock")
            .as_ref()
            .is_some_and(|active| {
                active.id == session.id && active.revision.load(Ordering::SeqCst) == revision
            })
    }

    fn spawn_speech_driver(
        self: &Arc<Self>,
        native: &Arc<NativeHelperBridge>,
        session: &Arc<HelperSpeechSession>,
    ) {
        let weak = Arc::downgrade(self);
        let native = Arc::clone(native);
        let driver_session = Arc::clone(session);
        let session = Arc::clone(session);
        let mut events = native.audio_events("tts");
        let work = self.work.acquire();
        let handle = tokio::spawn(async move {
            let _work = work;
            loop {
                let latest = events.borrow_and_update().clone();
                let Some(audio) = weak.upgrade() else { break };
                if require_audio_helper(&native).ok() != Some(session.helper_instance) {
                    audio.release_stale_audio(&native);
                    break;
                }
                let terminal = latest.filter(|(instance, event)| {
                    *instance == session.helper_instance
                        && event.channel == "tts"
                        && event.session_id == session.id
                        && event.chunk_index == session.index.load(Ordering::SeqCst)
                        && event.revision == session.revision.load(Ordering::SeqCst)
                        && matches!(event.state.as_str(), "ended" | "stopped" | "error")
                });
                if let Some((_, event)) = terminal {
                    let next = event.chunk_index as usize + 1;
                    let ended = event.state == "ended";
                    let speech = if ended && next < session.chunks.len() {
                        Some(
                            audio
                                .synthesize_speech_chunk(&session.cfg, &session, next)
                                .await,
                        )
                    } else {
                        None
                    };
                    let guard = audio.sync_lock.lock().await;
                    if audio.current_speech(&session, event.revision) {
                        let synthesis_failed = matches!(&speech, Some(Err(_)));
                        if let Some(Ok(speech)) = speech {
                            if audio
                                .play_speech_chunk(&native, &session, next, &speech)
                                .await
                                .is_ok()
                            {
                                continue;
                            }
                        }
                        // A helper waiting for the next chunk holds audio focus until explicitly stopped.
                        if ended
                            && next < session.chunks.len()
                            && native.snapshot().instance_id == session.helper_instance
                        {
                            let _ = audio_rpc(
                                &native,
                                "audio.control",
                                json!({
                                    "channel":"tts","action":"stop","session_id":session.id,
                                    "revision":event.revision
                                }),
                                2,
                            )
                            .await;
                        }
                        audio
                            .helper_speech
                            .lock()
                            .expect("helper speech lock")
                            .take();
                        session.proxy.lock().expect("speech proxy lock").take();
                        let finished = ended && next == session.chunks.len();
                        let saving = finished && session.save_audio_path.is_some();
                        let status = if finished {
                            "ended"
                        } else if event.state == "stopped" {
                            "stopped"
                        } else {
                            "error"
                        };
                        let mut outcome = json!({
                            "session_id":session.id, "status":status, "state":status,
                            "_helper_instance":session.helper_instance,
                            "chunk_index":event.chunk_index, "total_chunks":session.chunks.len()
                        });
                        if status == "error" {
                            outcome["error_code"] = json!(if synthesis_failed {
                                SYNTH_FAILED
                            } else {
                                DECODE_FAILED
                            });
                        }
                        if saving {
                            outcome["save_state"] = json!("pending");
                        }
                        *audio.speech_outcome.lock().expect("speech outcome") = Some(outcome);
                        drop(guard);
                        if saving {
                            let saved = audio.save_helper_speech(&native, &session).await;
                            let mut result = audio.speech_outcome.lock().expect("speech outcome");
                            if let Some(row) = result
                                .as_mut()
                                .filter(|v| v["session_id"].as_str() == Some(session.id.as_str()))
                            {
                                if let Err(code) = saved {
                                    row["save_state"] = json!("failed");
                                    row["error_code"] = json!(code);
                                } else {
                                    row["save_state"] = json!("completed");
                                    row["saved_audio_path"] = json!(session.save_audio_path);
                                }
                            }
                        }
                        break;
                    }
                }
                drop(audio);
                if events.changed().await.is_err() {
                    break;
                }
            }
        });
        *driver_session.driver.lock().expect("speech driver lock") = Some(handle);
    }

    async fn save_helper_speech(
        self: &Arc<Self>,
        native: &NativeHelperBridge,
        session: &HelperSpeechSession,
    ) -> Result<()> {
        let Some(path) = session.save_audio_path.clone() else {
            return Err("E_FS_IO".into());
        };
        // Fill only segments skipped manually, using the same validation and aggregate limit.
        let still_current = || {
            self.speech_outcome
                .lock()
                .expect("speech outcome")
                .as_ref()
                .is_some_and(|v| v["session_id"].as_str() == Some(session.id.as_str()))
        };
        for index in 0..session.chunks.len() {
            if !still_current() {
                return Err("E_CANCELLED".into());
            }
            let missing = session
                .raw_chunks
                .lock()
                .expect("speech cache lock")
                .get(index)
                .ok_or("E_CANCELLED")?
                .is_none();
            if missing {
                self.synthesize_speech_chunk(&session.cfg, session, index)
                    .await
                    .map_err(|_| SYNTH_FAILED.to_owned())?;
            }
        }
        let Some(chunks) =
            std::mem::take(&mut *session.raw_chunks.lock().expect("speech cache lock"))
                .into_iter()
                .collect::<Option<Vec<_>>>()
        else {
            return Err("E_FS_IO".into());
        };
        self.publish_speech(&session.id, path.clone(), chunks)
            .await?;
        if self.platform == gh_protocol::Platform::Android
            && native.snapshot().instance_id == session.helper_instance
        {
            let _ = audio_rpc(native, "audio.scan", json!({"path":path}), 2).await;
        }
        Ok(())
    }

    /// Helper 路径 `tts.control`：status/pause/resume/stop/volume/marquee 透传，
    /// next_chunk/prev_chunk 由 Core 合成目标段后重新 `audio.play`（对齐 Go `controlSpeech`）。
    pub(crate) async fn helper_speech_control(
        self: &Arc<Self>,
        native: &Arc<NativeHelperBridge>,
        args: &Value,
    ) -> Result<Value> {
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| INVALID.to_owned())?;
        if action == "status" {
            let snap = native.snapshot();
            if let Some(mut outcome) = self.speech_outcome.lock().expect("speech outcome").clone() {
                if outcome["_helper_instance"].as_u64() == Some(snap.instance_id) {
                    if let Some(fields) = outcome.as_object_mut() {
                        fields.remove("_helper_instance");
                    }
                    return Ok(outcome);
                }
            }
            if snap.helper_state != "ready" || !snap.audio_ready {
                return Ok(json!({"state":"idle"}));
            }
            return audio_rpc(
                native,
                "audio.control",
                json!({"channel":"tts","action":"status"}),
                10,
            )
            .await;
        }
        let _guard = self.sync_lock.lock().await;
        if action == "next_chunk" || action == "prev_chunk" {
            let session = self
                .helper_speech
                .lock()
                .expect("helper speech lock")
                .clone();
            let Some(session) = session else {
                return Ok(json!({"state":"idle"}));
            };
            let current = session.index.load(Ordering::SeqCst);
            let target = if action == "next_chunk" {
                (current + 1).min(session.chunks.len() as i32 - 1)
            } else {
                (current - 1).max(0)
            };
            if target == current {
                return audio_rpc(
                    native,
                    "audio.control",
                    json!({"channel":"tts","action":"status"}),
                    10,
                )
                .await;
            }
            let revision = session.revision.load(Ordering::SeqCst);
            drop(_guard);
            let speech = self
                .synthesize_speech_chunk(&session.cfg, &session, target as usize)
                .await?;
            let _guard = self.sync_lock.lock().await;
            if !self.current_speech(&session, revision) {
                return Err("E_CANCELLED".into());
            }
            self.play_speech_chunk(native, &session, target as usize, &speech)
                .await?;
            return audio_rpc(
                native,
                "audio.control",
                json!({"channel":"tts","action":"status"}),
                10,
            )
            .await;
        }
        require_audio_helper(native)?;
        if action == "stop" {
            self.speech_generation.fetch_add(1, Ordering::SeqCst);
            self.speech_outcome.lock().expect("speech outcome").take();
            let previous = self
                .helper_speech
                .lock()
                .expect("helper speech lock")
                .take();
            if let Some(old) = previous {
                old.abort_driver();
                let stop = json!({"channel":"tts","action":"stop","session_id":old.id,"revision":old.revision.load(Ordering::SeqCst)});
                audio_rpc(native, "audio.control", stop, 2).await?;
                return Ok(json!({"state":"stopped"}));
            }
        }
        let method = if action == "marquee" {
            "audio.overlay"
        } else {
            "audio.control"
        };
        let response = audio_rpc(
            native,
            method,
            json!({
                "channel": "tts",
                "action": action,
                "position_ms": args["position_ms"],
                "volume_pct": args.get("volume_pct").cloned().unwrap_or(Value::Null),
                "marquee_mode": args.get("marquee_mode").cloned().unwrap_or(Value::Null),
            }),
            10,
        )
        .await?;
        if action == "volume" {
            if let Some(volume) = args.get("volume_pct").and_then(Value::as_i64) {
                if let Some(current) = self
                    .helper_speech
                    .lock()
                    .expect("helper speech lock")
                    .as_ref()
                {
                    current.volume_pct.store(volume as i32, Ordering::SeqCst);
                }
            }
        }
        if action == "marquee" {
            if let Some(mode) = args.get("marquee_mode").and_then(Value::as_str) {
                if let Some(current) = self
                    .helper_speech
                    .lock()
                    .expect("helper speech lock")
                    .as_ref()
                {
                    if let Ok(mut marquee) = current.marquee_mode.lock() {
                        *marquee = mode.to_owned();
                    }
                }
            }
        }
        Ok(response)
    }
}

pub(super) struct HelperMusicMeta {
    pub(super) track_id: String,
    pub(super) title: String,
    pub(super) artist: String,
    pub(super) platform: String,
    pub(super) duration_ms: i64,
    pub(super) volume: i32,
    pub(super) marquee: String,
    pub(super) subtitles: Vec<gh_protocol::AudioSubtitle>,
    pub(super) requested_quality: String,
    pub(super) actual_quality: String,
    pub(super) bitrate_kbps: Option<u32>,
    pub(super) quality_evidence:&'static str,
    pub(super) resolved_by_source: String,
    pub(super) source_sha: String,
    pub(super) resolved_song_id: String,
    pub(super) resolved_quality: Option<gh_music::QualityTier>,
    pub(super) failover_reason: Option<String>,
    pub(super) format: String,
    pub(super) size_bytes: u64,
    pub(super) local_path: Option<String>,
}

/// 合成单段语音（server_proxy 经控制端中转，否则直连 Edge 协议），与 Windows 本地路径共用逻辑。
pub(super) async fn synthesize_chunk(
    cfg: &CoreConfig,
    settings: gh_protocol::TtsConfigSyncPayload,
    input: gh_tts::speech::SpeechInput,
) -> Result<gh_tts::speech::Speech> {
    if settings.provider == "server_proxy" && settings.edge_endpoint.starts_with("wss://") {
        use base64::Engine;
        let mut response = crate::transport::connect::build_controller_http_client(cfg)
            .map_err(|_| SYNTH_FAILED.to_owned())?
            .post(format!(
                "{}/api/agent/tts/synthesize",
                cfg.server.trim_end_matches('/')
            ))
            .header("X-GhostHand-Device", &cfg.device_id)
            .bearer_auth(&cfg.token)
            .timeout(std::time::Duration::from_secs(35))
            .json(&input)
            .send()
            .await
            .map_err(|_| SYNTH_FAILED.to_owned())?;
        if !response.status().is_success() {
            return Err(SYNTH_FAILED.into());
        }
        let mut data = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| SYNTH_FAILED.to_owned())?
        {
            if data.len() + chunk.len() > 12 << 20 {
                return Err(SYNTH_FAILED.into());
            }
            data.extend_from_slice(&chunk);
        }
        let result: Value = serde_json::from_slice(&data).map_err(|_| SYNTH_FAILED.to_owned())?;
        let audio = base64::engine::general_purpose::STANDARD
            .decode(
                result["audio"]
                    .as_str()
                    .ok_or_else(|| SYNTH_FAILED.to_owned())?,
            )
            .map_err(|_| SYNTH_FAILED.to_owned())?;
        if audio.is_empty() || audio.len() > 8 << 20 {
            return Err(SYNTH_FAILED.into());
        }
        let duration_ms = result["duration_ms"]
            .as_i64()
            .unwrap_or(audio.len() as i64 / 6);
        let voice = result["voice"]
            .as_str()
            .filter(|v| !v.is_empty())
            .unwrap_or(&settings.voice)
            .to_owned();
        let subtitles = serde_json::from_value(result["subtitles"].clone()).unwrap_or_default();
        Ok(gh_tts::speech::Speech {
            audio,
            subtitles,
            duration_ms,
            voice,
        })
    } else {
        gh_tts::speech::synthesize(settings, input)
            .await
            .map_err(|_| SYNTH_FAILED.to_owned())
    }
}
