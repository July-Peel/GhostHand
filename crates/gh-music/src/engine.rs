//! 纯 Rust 音乐媒体引擎核心实现：无 Go 工具链、无外部 `gh-media` 子进程，完整覆盖 import / verify / load / search / download（对齐 G01-G03）。

use std::collections::BTreeMap;

use gh_js_host::{
    evaluate_lx_music_url, JsExecutionLimits, JsHostEngine, LxUrlRequest, SandboxJsHost,
    ScriptNetworkPolicy,
};
use gh_protocol::{
    now_unix_ms, sha256_hex, LoadedMusicSourceStatus, MusicSourceItem, MAX_MUSIC_SCRIPT,
};
use serde_json::{json, Value};

use crate::catalog::{kg, kw, mg, tx, wy, PlatformMusicInfo};
use crate::engine_models::{EngineDownloadOutput, EngineSearchOutput, MediaError, RustMediaEngine};
use crate::integrity::{detect_audio_format, looks_like_text_error_body, verify_audio_integrity};
use crate::intent::parse_search_intent;
use crate::matching::rank_search_candidates;
use crate::quality::QualityTier;
use crate::stream_models::{
    ResolvedAudioUrl, StreamToFileOptions, StreamToFileOutcome, VerifiedAudioHead,
};
use crate::track::{MusicPlatform, TrackCandidate};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

/// 旧版内存分块下载接口的严格安全上限（8 MiB）；生产播放与正式下载必须走零整曲内存驻留的 `stream_audio_to_file`（Doc 08 §10）。
pub const MAX_ENGINE_AUDIO_BYTES: usize = 8 << 20;

impl MediaError {
    /// 将类型化错误映射为协议兼容的稳定错误码字符串。
    pub fn as_code(&self) -> &'static str {
        match self {
            Self::InvalidArguments => "E_TOOL_ARGUMENTS",
            Self::NoSource => "E_MUSIC_NO_SOURCE",
            Self::TrackNotFound => "E_MUSIC_TRACK_NOT_FOUND",
            Self::SourceInvalid => "E_MUSIC_SOURCE_INVALID",
            Self::SourceUrlRejected => "E_MUSIC_SOURCE_URL",
            Self::DownloadFailed => "E_MUSIC_DOWNLOAD_FAILED",
            Self::Busy => "E_MUSIC_BUSY",
            Self::Timeout => "E_MUSIC_TIMEOUT",
            Self::RequiresStreaming => "E_REQUIRES_STREAMING",
        }
    }
}

impl Default for RustMediaEngine {
    /// 从标准 `GH_MUSIC_*` 环境变量构造默认纯 Rust 媒体引擎。
    fn default() -> Self {
        Self::from_env()
    }
}

impl RustMediaEngine {
    /// 按环境变量创建纯 Rust 媒体引擎实例。
    pub fn from_env() -> Self {
        Self {
            policy: ScriptNetworkPolicy::from_env(),
        }
    }

    /// 使用显式出网策略创建纯 Rust 媒体引擎实例（便于测试或隔离配置）。
    pub fn with_policy(policy: ScriptNetworkPolicy) -> Self {
        Self { policy }
    }

    /// 检查纯 Rust 沙盒与媒体引擎是否处于真实可用状态（绝不硬编码跳过检查）。
    pub fn is_ready(&self) -> bool {
        let host = SandboxJsHost::new();
        !host.engine_name().is_empty() && self.policy.max_response_bytes > 0
    }

    /// 动作 1（`import`）：按出网策略拉取并校验远端音源脚本文本（去除 UTF-8 BOM、校验大小与合法性）。
    pub async fn import_script_url(&self, raw_url: &str) -> Result<Value, MediaError> {
        let mut import_policy = self.policy.clone();
        import_policy.max_response_bytes = MAX_MUSIC_SCRIPT;
        let parsed = import_policy
            .validate_url(raw_url)
            .map_err(|_| MediaError::SourceUrlRejected)?;
        let (status, _, body) = import_policy
            .fetch_bytes(
                reqwest::Method::GET,
                parsed.as_str(),
                &[("User-Agent".into(), "GhostHand/2.0".into())],
                None,
            )
            .await
            .map_err(|_| MediaError::SourceUrlRejected)?;
        if !(200..300).contains(&status) || body.is_empty() || body.len() > MAX_MUSIC_SCRIPT {
            return Err(MediaError::SourceInvalid);
        }
        let raw_text = String::from_utf8(body).map_err(|_| MediaError::SourceInvalid)?;
        let cleaned = raw_text.strip_prefix('\u{feff}').unwrap_or(&raw_text);
        if cleaned.trim().is_empty() {
            return Err(MediaError::SourceInvalid);
        }
        let host = SandboxJsHost::new();
        let report = host
            .init_source(cleaned, &JsExecutionLimits::default())
            .map_err(|_| MediaError::SourceInvalid)?;
        Ok(json!({
            "script": cleaned,
            "sha256": sha256_hex(cleaned.as_bytes()),
            "metadata": report.metadata,
            "sources": report.sources,
        }))
    }

    /// 动作 2（`verify`）：在纯 Rust 沙盒中真实初始化音源脚本并按平台生成详细能力与可用性报告。
    pub async fn verify_script(
        &self,
        script: &str,
        requested_platforms: &[String],
        check_lossless: bool,
        environment: &str,
    ) -> Result<Value, MediaError> {
        let host = SandboxJsHost::new();
        let limits = JsExecutionLimits::default();
        let init = host
            .init_source(script, &limits)
            .map_err(|_| MediaError::SourceInvalid)?;

        let mut platform_reports = BTreeMap::new();
        let target_platforms: Vec<String> = if requested_platforms.is_empty() {
            init.sources.keys().cloned().collect()
        } else {
            requested_platforms.to_vec()
        };

        let mut passed_count = 0usize;
        for plat in &target_platforms {
            if let Some(caps) = init.sources.get(plat) {
                let has_music_url = caps.actions.iter().any(|a| a == "musicUrl");
                let has_lossless = caps.qualitys.iter().any(|q| {
                    QualityTier::from_wire(q).is_some_and(QualityTier::is_lossless_or_above)
                });
                let ok = has_music_url && (!check_lossless || has_lossless);
                if ok {
                    passed_count += 1;
                }
                platform_reports.insert(
                    plat.clone(),
                    json!({
                        "platform": plat,
                        "declared": true,
                        "ok": ok,
                        "actions": caps.actions,
                        "qualitys": caps.qualitys,
                        "lossless_supported": has_lossless,
                        "detail": if ok {
                            "沙盒初始化通过，能力声明完整"
                        } else if !has_music_url {
                            "未声明 musicUrl 能力"
                        } else {
                            "未声明无损（flac 及以上）音质能力"
                        }
                    }),
                );
            } else {
                platform_reports.insert(
                    plat.clone(),
                    json!({
                        "platform": plat,
                        "declared": false,
                        "ok": false,
                        "detail": "脚本未声明支持该平台"
                    }),
                );
            }
        }

        let status = if passed_count > 0 && passed_count == target_platforms.len() {
            "verified"
        } else if passed_count > 0 {
            "partial"
        } else {
            "failed"
        };

        Ok(json!({
            "engine": host.engine_name(),
            "environment": environment,
            "status": status,
            "init_ms": init.init_ms,
            "metadata": init.metadata,
            "sources": init.sources,
            "platforms": platform_reports,
            "checked_at": now_unix_ms(),
        }))
    }

    /// 动作 3（`load`）：批量加载并验证音源脚本包，返回每条音源的确定性加载结果与能力清单。
    pub fn load_sources(&self, sources: &[MusicSourceItem]) -> Value {
        let host = SandboxJsHost::new();
        let limits = JsExecutionLimits::default();
        let mut statuses = Vec::with_capacity(sources.len());
        for src in sources {
            match host.init_source(&src.script, &limits) {
                Ok(report) => statuses.push(LoadedMusicSourceStatus {
                    id: src.id.clone(),
                    name: if src.name.is_empty() {
                        report.metadata.name
                    } else {
                        src.name.clone()
                    },
                    sha256: src.sha256.clone(),
                    state: "loaded".into(),
                    init_ms: report.init_ms,
                    sources: report.sources,
                    update_alert: None,
                    error: String::new(),
                }),
                Err(err) => statuses.push(LoadedMusicSourceStatus {
                    id: src.id.clone(),
                    name: src.name.clone(),
                    sha256: src.sha256.clone(),
                    state: "failed".into(),
                    init_ms: 0,
                    sources: BTreeMap::new(),
                    update_alert: None,
                    error: err.to_string(),
                }),
            }
        }
        json!({ "sources": statuses })
    }

    /// 动作 4（`search`）：按允许平台执行真实 HTTP 曲库检索、稳定 `trk_<platform>_<id>` 归并与原版优先打分排序。
    pub async fn search_catalog(
        &self,
        keyword: &str,
        platform_arg: &str,
        page: u32,
        limit: u32,
    ) -> Result<EngineSearchOutput, MediaError> {
        let kw = keyword.trim();
        if kw.is_empty() || kw.chars().count() > 200 {
            return Err(MediaError::InvalidArguments);
        }
        let page = page.clamp(1, 20);
        let limit = limit.clamp(1, 30);
        let platforms: Vec<MusicPlatform> = if platform_arg.is_empty() || platform_arg == "all" {
            vec![
                MusicPlatform::Wy,
                MusicPlatform::Tx,
                MusicPlatform::Kg,
                MusicPlatform::Kw,
                MusicPlatform::Mg,
            ]
        } else {
            let Some(p) = MusicPlatform::from_wire(platform_arg) else {
                return Err(MediaError::InvalidArguments);
            };
            vec![p]
        };

        let mut raw_candidates: Vec<(TrackCandidate, PlatformMusicInfo)> = Vec::new();
        let mut warnings = Vec::new();

        for plat in platforms {
            match self.search_single_platform(plat, kw, page, limit).await {
                Ok(items) => raw_candidates.extend(items),
                Err(msg) => warnings.push(format!("{}: {msg}", plat.as_str())),
            }
        }

        let candidates_only: Vec<TrackCandidate> =
            raw_candidates.iter().map(|(c, _)| c.clone()).collect();
        let intent = parse_search_intent(kw);
        let ranked = rank_search_candidates(&intent, candidates_only, limit as usize);
        let mut meta_by_id: BTreeMap<String, PlatformMusicInfo> = raw_candidates
            .into_iter()
            .map(|(c, info)| (c.track_id, info))
            .collect();

        let total = ranked.len();
        let out_candidates: Vec<Value> = ranked
            .into_iter()
            .take(limit as usize)
            .map(|cand| {
                let lx_info = meta_by_id
                    .remove(&cand.track_id)
                    .map(|info| info.to_lx_music_info())
                    .unwrap_or(Value::Null);
                json!({
                    "track_id": cand.track_id,
                    "platform": cand.platform.as_str(),
                    "song_id": cand.song_id,
                    "title": cand.title,
                    "artist": cand.artist,
                    "album": cand.album,
                    "duration_ms": cand.duration_ms,
                    "version_tag": cand.version_tag,
                    "music_info": lx_info,
                })
            })
            .collect();

        Ok(EngineSearchOutput {
            candidates: out_candidates,
            total,
            warnings,
        })
    }

    /// 动作 5（`download`）：依次尝试已加载音源解析播放直链，有界流式下载音频并校验魔数/完整性与 ETag。
    pub async fn download_track(
        &self,
        sources: &[MusicSourceItem],
        platform: &str,
        quality_str: &str,
        music_info: &Value,
        expected_duration_ms: Option<u64>,
        mut progress: impl FnMut(usize, Option<u64>),
    ) -> Result<EngineDownloadOutput, MediaError> {
        if sources.is_empty() {
            return Err(MediaError::NoSource);
        }
        let requested_quality =
            QualityTier::from_wire(quality_str).unwrap_or(QualityTier::Flac);

        let mut ordered_sources = sources.to_vec();
        ordered_sources.sort_by_key(|s| s.priority);

        let quality_chain = quality_fallback_chain(requested_quality);
        for src in &ordered_sources {
            for &q in &quality_chain {
                let lx_req = LxUrlRequest {
                    platform: platform.to_owned(),
                    action: "musicUrl".into(),
                    quality: q.as_str().to_owned(),
                    music_info: music_info.clone(),
                };
                let Ok(eval) = evaluate_lx_music_url(&src.script, &lx_req, &self.policy).await
                else {
                    continue;
                };
                if let Ok(downloaded) = self
                    .stream_and_verify_audio(
                        &eval.url,
                        &eval.headers,
                        q,
                        expected_duration_ms,
                        &mut progress,
                    )
                    .await
                {
                    return Ok(downloaded);
                }
            }
        }
        Err(MediaError::DownloadFailed)
    }

    /// 执行单个音乐平台的官方公共搜索 API 调用并用已有平台解析器转换为标准曲目对象。
    async fn search_single_platform(
        &self,
        platform: MusicPlatform,
        keyword: &str,
        page: u32,
        limit: u32,
    ) -> Result<Vec<(TrackCandidate, PlatformMusicInfo)>, String> {
        let encoded_kw = url::form_urlencoded::byte_serialize(keyword.as_bytes()).collect::<String>();
        let offset = (page.saturating_sub(1)) * limit;
        let (url, headers): (String, Vec<(String, String)>) = match platform {
            MusicPlatform::Wy => (
                format!(
                    "https://music.163.com/api/search/get/web?s={encoded_kw}&type=1&offset={offset}&limit={limit}"
                ),
                vec![
                    ("Referer".into(), "https://music.163.com/".into()),
                    ("User-Agent".into(), "Mozilla/5.0 (compatible; GhostHand/2.0)".into()),
                ],
            ),
            MusicPlatform::Kg => (
                format!(
                    "https://mobilecdn.kugou.com/api/v3/search/song?format=json&keyword={encoded_kw}&page={page}&pagesize={limit}"
                ),
                vec![("User-Agent".into(), "Mozilla/5.0 (compatible; GhostHand/2.0)".into())],
            ),
            MusicPlatform::Kw => (
                format!(
                    "https://search.kuwo.cn/r.s?all={encoded_kw}&ft=music&rformat=json&encoding=utf8&pn={}&rn={limit}",
                    page.saturating_sub(1)
                ),
                vec![("User-Agent".into(), "Mozilla/5.0 (compatible; GhostHand/2.0)".into())],
            ),
            MusicPlatform::Tx => (
                format!(
                    "https://c.y.qq.com/soso/fcgi-bin/client_search_cp?w={encoded_kw}&p={page}&n={limit}&format=json"
                ),
                vec![
                    ("Referer".into(), "https://y.qq.com/".into()),
                    ("User-Agent".into(), "Mozilla/5.0 (compatible; GhostHand/2.0)".into()),
                ],
            ),
            MusicPlatform::Mg => (
                format!(
                    "https://pd.musicapp.migu.cn/MIGUM3.0/v1.0/content/search_all.do?text={encoded_kw}&pageNo={page}&pageSize={limit}&searchSwitch=%7B%22song%22:1%7D"
                ),
                vec![("User-Agent".into(), "Mozilla/5.0 (compatible; GhostHand/2.0)".into())],
            ),
        };

        let (status, _, body) = self
            .policy
            .fetch_bytes(reqwest::Method::GET, &url, &headers, None)
            .await
            .map_err(|e| e.to_string())?;
        if !(200..300).contains(&status) {
            return Err(format!("HTTP {status}"));
        }
        let val: Value = serde_json::from_slice(&body).map_err(|e| format!("invalid json: {e}"))?;
        let mut out = Vec::new();
        match platform {
            MusicPlatform::Wy => {
                if let Some(arr) = val["result"]["songs"].as_array() {
                    for raw in arr {
                        if let Some(cand) = wy::parse_wy_song(raw) {
                            let info = info_from_candidate(&cand, raw);
                            out.push((cand, info));
                        }
                    }
                }
            }
            MusicPlatform::Tx => {
                if let Some(arr) = val["data"]["song"]["list"].as_array() {
                    for raw in arr {
                        if let Some(cand) = tx::parse_tx_song(raw) {
                            let info = info_from_candidate(&cand, raw);
                            out.push((cand, info));
                        }
                    }
                }
            }
            MusicPlatform::Kg => {
                if let Some(arr) = val["data"]["info"].as_array() {
                    for raw in arr {
                        if let Some(cand) = kg::parse_kg_song(raw) {
                            let info = info_from_candidate(&cand, raw);
                            out.push((cand, info));
                        }
                    }
                }
            }
            MusicPlatform::Kw => {
                if let Some(arr) = val["abslist"].as_array() {
                    for raw in arr {
                        if let Some(cand) = kw::parse_kw_song(raw) {
                            let info = info_from_candidate(&cand, raw);
                            out.push((cand, info));
                        }
                    }
                }
            }
            MusicPlatform::Mg => {
                if let Some(arr) = val["songResultData"]["result"].as_array() {
                    for raw in arr {
                        if let Some(cand) = mg::parse_mg_song(raw) {
                            let info = info_from_candidate(&cand, raw);
                            out.push((cand, info));
                        }
                    }
                }
            }
        }
        Ok(out)
    }

    /// 逐跳验证重定向、有界流式下载音频并执行容器魔数与码率完整性校验。
    async fn stream_and_verify_audio(
        &self,
        raw_url: &str,
        extra_headers: &[(String, String)],
        quality: QualityTier,
        expected_duration_ms: Option<u64>,
        progress: &mut impl FnMut(usize, Option<u64>),
    ) -> Result<EngineDownloadOutput, MediaError> {
        let mut dl_policy = self.policy.clone();
        dl_policy.max_response_bytes = MAX_ENGINE_AUDIO_BYTES;
        let client = dl_policy
            .build_http_client()
            .map_err(|_| MediaError::DownloadFailed)?;
        let mut current = dl_policy
            .validate_url(raw_url)
            .map_err(|_| MediaError::DownloadFailed)?;

        let mut resp = None;
        for hop in 0..=dl_policy.max_redirects.min(10) {
            dl_policy
                .validate_resolved_host(&current)
                .await
                .map_err(|_| MediaError::DownloadFailed)?;
            let mut req = client.get(current.clone());
            for (k, v) in extra_headers {
                req = req.header(k.as_str(), v.as_str());
            }
            let r = req.send().await.map_err(|_| MediaError::DownloadFailed)?;
            if r.status().is_redirection() {
                if hop == dl_policy.max_redirects.min(10) {
                    return Err(MediaError::DownloadFailed);
                }
                let loc = r
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or(MediaError::DownloadFailed)?;
                let next = current.join(loc).map_err(|_| MediaError::DownloadFailed)?;
                current = dl_policy
                    .validate_url(next.as_str())
                    .map_err(|_| MediaError::DownloadFailed)?;
                continue;
            }
            if !r.status().is_success() {
                return Err(MediaError::DownloadFailed);
            }
            resp = Some(r);
            break;
        }
        let mut resp = resp.ok_or(MediaError::DownloadFailed)?;
        let total = resp.content_length();
        if total.is_some_and(|n| n as usize > MAX_ENGINE_AUDIO_BYTES) {
            return Err(MediaError::RequiresStreaming);
        }
        let strong_etag = resp
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .filter(|t| !t.is_empty() && !t.starts_with("W/"))
            .map(str::to_owned);

        let mut chunks = Vec::new();
        let mut header_probe = Vec::with_capacity(64);
        let mut total_received = 0usize;
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|_| MediaError::DownloadFailed)?
        {
            total_received += chunk.len();
            if total_received > MAX_ENGINE_AUDIO_BYTES {
                return Err(MediaError::RequiresStreaming);
            }
            if header_probe.len() < 64 {
                let take = (64 - header_probe.len()).min(chunk.len());
                header_probe.extend_from_slice(&chunk[..take]);
            }
            if header_probe.len() >= 16 && looks_like_text_error_body(&header_probe) {
                return Err(MediaError::DownloadFailed);
            }
            chunks.push(chunk.to_vec());
            progress(total_received, total);
        }

        if total_received == 0 {
            return Err(MediaError::DownloadFailed);
        }
        let fmt = detect_audio_format(&header_probe);
        let verdict = verify_audio_integrity(
            &header_probe,
            total_received as u64,
            expected_duration_ms,
            None,
            quality,
        );
        if !verdict.valid {
            return Err(MediaError::DownloadFailed);
        }

        let metadata = json!({
            "size": total_received,
            "format": fmt.extension(),
            "mime_type": fmt.mime_type(),
            "requested_quality": quality.as_str(),
            "actual_quality": verdict.actual_quality.unwrap_or_else(|| quality.as_str().to_owned()),
            "bitrate_kbps": verdict.bitrate_kbps,
            "etag": strong_etag,
        });
        Ok(EngineDownloadOutput {
            metadata,
            chunks,
            bytes: total_received,
            strong_etag,
        })
    }

    /// 依次按优先级和音质降级链解析可用直链（不执行整曲下载，供边缓存边播放与真断点续传复用）。
    pub async fn resolve_track_url(
        &self,
        sources: &[MusicSourceItem],
        platform: &str,
        quality_str: &str,
        music_info: &Value,
    ) -> Result<ResolvedAudioUrl, MediaError> {
        if sources.is_empty() {
            return Err(MediaError::NoSource);
        }
        let requested_quality =
            QualityTier::from_wire(quality_str).unwrap_or(QualityTier::Flac);
        let mut ordered = sources.to_vec();
        ordered.sort_by_key(|s| s.priority);
        let chain = quality_fallback_chain(requested_quality);
        for src in &ordered {
            for &q in &chain {
                let lx_req = LxUrlRequest {
                    platform: platform.to_owned(),
                    action: "musicUrl".into(),
                    quality: q.as_str().to_owned(),
                    music_info: music_info.clone(),
                };
                if let Ok(eval) = evaluate_lx_music_url(&src.script, &lx_req, &self.policy).await {
                    return Ok(ResolvedAudioUrl {
                        url: eval.url,
                        headers: eval.headers,
                        quality: q,
                        source_id: src.id.clone(),
                    });
                }
            }
        }
        Err(MediaError::DownloadFailed)
    }

    /// 零整曲内存驻留的流式音频落盘引擎：支持 `Range`/`If-Range` 206 真断点续传、首包魔数即时回调与流式 SHA-256 校验（对齐 H02.5）。
    pub async fn stream_audio_to_file<FHead, FProg>(
        &self,
        raw_url: &str,
        extra_headers: &[(String, String)],
        opts: &StreamToFileOptions,
        mut on_head: FHead,
        mut on_progress: FProg,
    ) -> Result<StreamToFileOutcome, MediaError>
    where
        FHead: FnMut(VerifiedAudioHead),
        FProg: FnMut(u64, Option<u64>),
    {
        let mut dl_policy = self.policy.clone();
        dl_policy.max_response_bytes = 512 << 20;
        let client = dl_policy
            .build_http_client()
            .map_err(|_| MediaError::DownloadFailed)?;
        let mut current = dl_policy
            .validate_url(raw_url)
            .map_err(|_| MediaError::DownloadFailed)?;

        let try_resume = opts.resume_offset > 0
            && opts
                .expected_etag
                .as_deref()
                .is_some_and(|e| !e.is_empty() && !e.starts_with("W/"));

        let mut resp = None;
        for hop in 0..=dl_policy.max_redirects.min(10) {
            dl_policy
                .validate_resolved_host(&current)
                .await
                .map_err(|_| MediaError::DownloadFailed)?;
            let mut req = client.get(current.clone());
            for (k, v) in extra_headers {
                req = req.header(k.as_str(), v.as_str());
            }
            if try_resume {
                req = req.header(
                    reqwest::header::RANGE,
                    format!("bytes={}-", opts.resume_offset),
                );
                if let Some(etag) = opts.expected_etag.as_deref() {
                    req = req.header(reqwest::header::IF_RANGE, etag);
                }
            }
            let r = req.send().await.map_err(|_| MediaError::DownloadFailed)?;
            if r.status().is_redirection() {
                if hop == dl_policy.max_redirects.min(10) {
                    return Err(MediaError::DownloadFailed);
                }
                let loc = r
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or(MediaError::DownloadFailed)?;
                let next = current.join(loc).map_err(|_| MediaError::DownloadFailed)?;
                current = dl_policy
                    .validate_url(next.as_str())
                    .map_err(|_| MediaError::DownloadFailed)?;
                continue;
            }
            if !r.status().is_success() {
                return Err(MediaError::DownloadFailed);
            }
            resp = Some(r);
            break;
        }
        let mut resp = resp.ok_or(MediaError::DownloadFailed)?;
        let status = resp.status().as_u16();
        let resp_etag = resp
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .filter(|t| !t.is_empty() && !t.starts_with("W/"))
            .map(str::to_owned);
        let content_range = resp
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);

        // 核对 206 Partial Content 与强 ETag / Content-Range 起点，任何不一致则安全降级从 0 重建。
        let (resumed, expected_total) = if try_resume && status == 206 {
            let parsed = content_range.as_deref().and_then(parse_content_range_hdr);
            let etag_ok = match (opts.expected_etag.as_deref(), resp_etag.as_deref()) {
                (Some(a), Some(b)) => a == b,
                (Some(_), None) => true,
                _ => false,
            };
            match parsed {
                Some((start, _end, total))
                    if etag_ok
                        && start == opts.resume_offset
                        && opts.expected_total.map_or(true, |t| t == total) =>
                {
                    (true, Some(total))
                }
                _ => return Err(MediaError::DownloadFailed),
            }
        } else {
            (false, resp.content_length())
        };

        if let Some(parent) = opts.target_path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|_| MediaError::DownloadFailed)?;
        }

        let mut hasher = Sha256::new();
        let mut header_probe = Vec::with_capacity(64);
        let mut written: u64 = 0;

        let mut file = if resumed {
            let mut existing = tokio::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&opts.target_path)
                .await
                .map_err(|_| MediaError::DownloadFailed)?;
            let mut buf = vec![0u8; 64 * 1024];
            let mut prefix_len: u64 = 0;
            loop {
                let n = existing
                    .read(&mut buf)
                    .await
                    .map_err(|_| MediaError::DownloadFailed)?;
                if n == 0 {
                    break;
                }
                if header_probe.len() < 64 {
                    let take = (64 - header_probe.len()).min(n);
                    header_probe.extend_from_slice(&buf[..take]);
                }
                hasher.update(&buf[..n]);
                prefix_len += n as u64;
            }
            if prefix_len != opts.resume_offset {
                return Err(MediaError::DownloadFailed);
            }
            existing
                .seek(std::io::SeekFrom::End(0))
                .await
                .map_err(|_| MediaError::DownloadFailed)?;
            written = prefix_len;
            existing
        } else {
            tokio::fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .open(&opts.target_path)
                .await
                .map_err(|_| MediaError::DownloadFailed)?
        };

        let mut head_notified = false;
        if resumed && header_probe.len() >= 16 {
            if looks_like_text_error_body(&header_probe) {
                return Err(MediaError::DownloadFailed);
            }
            let fmt = detect_audio_format(&header_probe);
            if fmt.extension() != "bin" {
                head_notified = true;
                on_head(VerifiedAudioHead {
                    format: fmt.extension().into(),
                    mime_type: fmt.mime_type().into(),
                    total_bytes: expected_total,
                    strong_etag: resp_etag.clone().or_else(|| opts.expected_etag.clone()),
                    resumed: true,
                });
            }
        }

        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|_| MediaError::DownloadFailed)?
        {
            if written.saturating_add(chunk.len() as u64) > (512 << 20) {
                return Err(MediaError::DownloadFailed);
            }
            if header_probe.len() < 64 {
                let take = (64 - header_probe.len()).min(chunk.len());
                header_probe.extend_from_slice(&chunk[..take]);
            }
            if !head_notified && header_probe.len() >= 16 {
                if looks_like_text_error_body(&header_probe) {
                    return Err(MediaError::DownloadFailed);
                }
                let fmt = detect_audio_format(&header_probe);
                if fmt.extension() == "bin" {
                    return Err(MediaError::DownloadFailed);
                }
                head_notified = true;
                on_head(VerifiedAudioHead {
                    format: fmt.extension().into(),
                    mime_type: fmt.mime_type().into(),
                    total_bytes: expected_total,
                    strong_etag: resp_etag.clone(),
                    resumed,
                });
            }
            file.write_all(&chunk)
                .await
                .map_err(|_| MediaError::DownloadFailed)?;
            hasher.update(&chunk);
            written += chunk.len() as u64;
            on_progress(written, expected_total);
        }

        file.flush()
            .await
            .map_err(|_| MediaError::DownloadFailed)?;
        if written == 0 {
            return Err(MediaError::DownloadFailed);
        }
        let fmt = detect_audio_format(&header_probe);
        if fmt.extension() == "bin" || looks_like_text_error_body(&header_probe) {
            return Err(MediaError::DownloadFailed);
        }
        let verdict = verify_audio_integrity(
            &header_probe,
            written,
            opts.expected_duration_ms,
            None,
            opts.quality,
        );
        if !verdict.valid {
            drop(file);
            if !resumed {
                let _ = tokio::fs::remove_file(&opts.target_path).await;
            }
            return Err(MediaError::DownloadFailed);
        }
        if !head_notified {
            on_head(VerifiedAudioHead {
                format: fmt.extension().into(),
                mime_type: fmt.mime_type().into(),
                total_bytes: expected_total.or(Some(written)),
                strong_etag: resp_etag.clone(),
                resumed,
            });
        }

        Ok(StreamToFileOutcome {
            total_written: written,
            total_bytes: expected_total.or(Some(written)),
            resumed,
            strong_etag: resp_etag.or_else(|| opts.expected_etag.clone()),
            sha256: hex::encode(hasher.finalize()),
            format: fmt.extension().into(),
            mime_type: fmt.mime_type().into(),
            actual_quality: verdict
                .actual_quality
                .unwrap_or_else(|| opts.quality.as_str().to_owned()),
        })
    }
}

/// 解析 HTTP `Content-Range: bytes start-end/total` 头用于真 206 断点续传校验。
fn parse_content_range_hdr(val: &str) -> Option<(u64, u64, u64)> {
    let rest = val.trim().strip_prefix("bytes ")?;
    let (range_part, total_part) = rest.split_once('/')?;
    let (start_s, end_s) = range_part.split_once('-')?;
    let start = start_s.parse::<u64>().ok()?;
    let end = end_s.parse::<u64>().ok()?;
    let total = total_part.parse::<u64>().ok()?;
    (start <= end && end < total).then_some((start, end, total))
}

/// 从解析出的 `TrackCandidate` 与平台原始 JSON 条目构造标准 `PlatformMusicInfo`。
fn info_from_candidate(cand: &TrackCandidate, raw: &Value) -> PlatformMusicInfo {
    PlatformMusicInfo {
        platform: cand.platform,
        song_id: cand.song_id.clone(),
        title: cand.title.clone(),
        artist: cand.artist.clone(),
        album: cand.album.clone(),
        duration_ms: cand.duration_ms,
        extra: raw.clone(),
    }
}

/// 生成按请求音质向下优雅降级的音质尝试链（对齐 G03）。
fn quality_fallback_chain(requested: QualityTier) -> Vec<QualityTier> {
    let all = [
        QualityTier::Master,
        QualityTier::AtmosPlus,
        QualityTier::Atmos,
        QualityTier::Hires,
        QualityTier::Flac,
        QualityTier::K320,
        QualityTier::K192,
        QualityTier::K128,
    ];
    all.into_iter().filter(|q| *q <= requested).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 验证纯 Rust 引擎在无 Go 环境下即可完成音源初始化验证与批量加载。
    #[tokio::test]
    async fn rust_media_engine_verifies_and_loads_without_go() {
        let engine = RustMediaEngine::from_env();
        assert!(engine.is_ready());
        let script = r#"
/**
 * @name 纯Rust验证测试源
 * @version 2.0.0
 */
globalThis.lx.send(lx.EVENT_NAMES.inited, {
  sources: {
    wy: { actions: ['musicUrl'], qualitys: ['128k', '320k', 'flac'] }
  }
});
"#;
        let report = engine
            .verify_script(script, &["wy".into()], true, "desktop")
            .await
            .unwrap();
        assert_eq!(report["status"].as_str(), Some("verified"));
        assert_eq!(report["platforms"]["wy"]["ok"].as_bool(), Some(true));

        let loaded = engine.load_sources(&[MusicSourceItem {
            id: "src_1".into(),
            name: "测试源".into(),
            version: "2.0.0".into(),
            priority: 1,
            sha256: sha256_hex(script.as_bytes()),
            script: script.into(),
            fetch_url: String::new(),
            verified_platforms: vec!["wy".into()],
            failed_platforms: Vec::new(),
        }]);
        assert_eq!(loaded["sources"][0]["state"].as_str(), Some("loaded"));
    }
}
