//! 纯 Rust 音乐媒体引擎核心实现：无 Go 工具链、无外部 `gh-media` 子进程，完整覆盖 import / verify / load / search / download（对齐 G01-G03）。

use std::collections::BTreeMap;

use gh_js_host::{
    evaluate_lx_music_url, JsExecutionLimits, JsHostEngine, LxUrlRequest, SandboxJsHost,
    ScriptNetworkPolicy,
};
use gh_protocol::{sha256_hex, LoadedMusicSourceStatus, MusicSourceItem, MAX_MUSIC_SCRIPT};
use serde_json::{json, Value};

use crate::catalog::{decode_catalog, PlatformMusicInfo};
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
            Self::LocalIo(_) => "E_MUSIC_LOCAL_IO",
            Self::Trial => "E_MUSIC_TRIAL",
            Self::RateLimited => "E_MUSIC_RATE_LIMIT",
            Self::Busy => "E_MUSIC_BUSY",
            Self::Timeout => "E_MUSIC_TIMEOUT",
            Self::StrictLosslessUnavailable => "E_MUSIC_STRICT_UNAVAILABLE",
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
        let report = gh_js_host::init_dynamic_lx_source(
            cleaned,
            &self.policy,
            &JsExecutionLimits::default(),
        )
        .await
        .map_err(|_| MediaError::SourceInvalid)?;
        if report.sources.is_empty() && report.update_alert.is_none() {
            return Err(MediaError::SourceInvalid);
        }
        Ok(json!({
            "script": cleaned,
            "sha256": sha256_hex(cleaned.as_bytes()),
            "metadata": report.metadata,
            "sources": report.sources,
        }))
    }

    /// 动作 3（`load`）：批量加载并验证音源脚本包（使用当前平台默认 `lx.env`）。
    pub async fn load_sources(&self, sources: &[MusicSourceItem]) -> Value {
        self.load_sources_with_env(sources, gh_js_host::default_lx_environment())
            .await
    }

    /// 动作 3（`load`）：按指定 `lx.env`（`"mobile"` / `"desktop"`）批量加载并验证音源脚本包，返回每条音源的确定性加载结果与能力清单。
    pub async fn load_sources_with_env(
        &self,
        sources: &[MusicSourceItem],
        environment: &str,
    ) -> Value {
        // Four at a time leaves room for all 16 sources inside the load deadline.
        // Borrow scripts so cancelling a batch drops the outstanding VM futures.
        let mut statuses = Vec::with_capacity(sources.len());
        for group in sources.chunks(4) {
            let init = |index: usize| async move {
                let src = group.get(index)?;
                let limits = JsExecutionLimits::default();
                Some(
                    gh_js_host::init_dynamic_lx_source_with_env(
                        &src.script,
                        &self.policy,
                        &limits,
                        environment,
                    )
                    .await,
                )
            };
            let (a, b, c, d) = tokio::join!(init(0), init(1), init(2), init(3));
            for (src, result) in group.iter().zip([a, b, c, d].into_iter().flatten()) {
                match result {
                    Ok(report) if report.sources.is_empty() || !report.has_handler => {
                        let deprecated = report.sources.is_empty() && report.update_alert.is_some();
                        statuses.push(LoadedMusicSourceStatus {
                            id: src.id.clone(),
                            name: src.name.clone(),
                            sha256: src.sha256.clone(),
                            init_ms: report.init_ms,
                            sources: report.sources,
                            update_alert: report.update_alert,
                            state: if deprecated { "deprecated" } else { "failed" }.into(),
                            error: if deprecated {
                                "音源要求更新"
                            } else {
                                "音源未声明可用平台或未注册请求处理器"
                            }
                            .into(),
                        });
                    }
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
                        update_alert: report.update_alert,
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
                        error: match err {
                            gh_js_host::JsHostError::Interrupted => {
                                "音源初始化超时或被中断".into()
                            }
                            other => {
                                let detail: String = other.to_string().chars().take(160).collect();
                                format!("音源初始化失败：{detail}")
                            }
                        },
                    }),
                }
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
        self.search_available(keyword, platform_arg, page, limit, None, None)
            .await
    }

    pub(crate) async fn search_available(
        &self,
        keyword: &str,
        platform_arg: &str,
        page: u32,
        limit: u32,
        available: Option<&Value>,
        registry: Option<std::sync::Arc<crate::RegistrySnapshot>>,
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

        let mut queries = tokio::task::JoinSet::new();
        let mut order = 0usize;
        let script_slots = std::sync::Arc::new(tokio::sync::Semaphore::new(3));
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(8);
        for plat in platforms {
            if let Some(list) = available.and_then(Value::as_array) {
                if !list.iter().any(|key| key.as_str() == Some(plat.as_str())) {
                    continue;
                }
            }
            // Share the active registry, including scripts, across the workers.
            let mut catalogs = vec![None];
            if let Some(snapshot) = &registry {
                for (idx, source) in snapshot.sources.iter().enumerate() {
                    if source
                        .capabilities
                        .get(plat.as_str())
                        .is_some_and(|c| c.actions.iter().any(|a| a == "musicSearch"))
                    {
                        catalogs.push(Some((snapshot.clone(), idx)));
                    }
                }
            }
            for catalog in catalogs {
                let engine = self.clone();
                let query = kw.to_owned();
                let slots = script_slots.clone();
                order += 1;
                queries.spawn(async move {
                    let scripted = catalog.is_some();
                    let ms = if scripted {
                        8000
                    } else if plat == MusicPlatform::Tx {
                        3500
                    } else {
                        7000
                    };
                    let until = deadline
                        .min(tokio::time::Instant::now() + std::time::Duration::from_millis(ms));
                    let result = tokio::time::timeout_at(until, async {
                        if let Some((snapshot, idx)) = catalog {
                            let _permit = slots.acquire().await.map_err(|_| "busy".to_string())?;
                            engine
                                .search_script(
                                    &snapshot.sources[idx].script,
                                    plat,
                                    &query,
                                    page,
                                    limit,
                                )
                                .await
                        } else {
                            engine.search_public(plat, &query, page, limit).await
                        }
                    })
                    .await;
                    (order, plat, scripted, result)
                });
            }
        }
        if queries.is_empty() {
            return Err(MediaError::NoSource);
        }
        let mut total = 0usize;
        let mut groups = BTreeMap::new();
        while let Some(joined) = queries.join_next().await {
            match joined {
                Ok((idx, _, _, Ok(Ok((items, count))))) => {
                    total = total.saturating_add(count);
                    groups.insert(idx, items);
                }
                Ok((_, plat, scripted, err)) => {
                    let label = if scripted {
                        "音源搜索"
                    } else {
                        "曲库查询"
                    };
                    let cause = if err.is_err() { "超时" } else { "失败" };
                    warnings.push(format!("{}: {label}{cause}", plat.as_str()));
                }
                Err(_) => warnings.push("all: 曲库查询中断".into()),
            }
        }
        // Keep the display row and its native IDs from the same first matching catalog.
        let mut seen = std::collections::HashSet::new();
        for group in groups.into_values() {
            raw_candidates.extend(
                group
                    .into_iter()
                    .filter(|(track, _)| seen.insert(track.track_id.clone())),
            );
        }
        warnings.sort();
        warnings.dedup();
        let candidates_only: Vec<TrackCandidate> =
            raw_candidates.iter().map(|(c, _)| c.clone()).collect();
        let intent = parse_search_intent(kw);
        let ranked = rank_search_candidates(&intent, candidates_only, limit as usize);
        let mut meta_by_id: BTreeMap<String, PlatformMusicInfo> = raw_candidates
            .into_iter()
            .map(|(c, info)| (c.track_id, info))
            .collect();

        let total = total.max(meta_by_id.len());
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
                    "available_qualities": cand.qualities,
                    "pic": cand.pic,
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
    #[deprecated(note = "legacy bounded memory download; use stream_audio_to_file for production paths")]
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
        let requested_quality = QualityTier::from_wire(quality_str).unwrap_or(QualityTier::Flac);

        let ordered_sources = ordered_for_platform(sources, platform);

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
    pub(crate) async fn search_single_platform(
        &self,
        platform: MusicPlatform,
        keyword: &str,
        page: u32,
        limit: u32,
    ) -> Result<Vec<(TrackCandidate, PlatformMusicInfo)>, String> {
        self.search_public(platform, keyword, page, limit)
            .await
            .map(|(items, _)| items)
    }

    pub(crate) async fn search_script(
        &self,
        script: &str,
        platform: MusicPlatform,
        keyword: &str,
        page: u32,
        limit: u32,
    ) -> Result<(crate::catalog::CatalogRows, usize), String> {
        let req = LxUrlRequest {
            platform: platform.as_str().into(),
            action: "musicSearch".into(),
            quality: String::new(),
            music_info: json!({"keyword":keyword,"page":page,"limit":limit,"pagesize":limit}),
        };
        let body = gh_js_host::run_dynamic_lx_request(
            script,
            &req,
            &self.policy,
            &JsExecutionLimits::default(),
            Default::default(),
        )
        .await
        .map_err(|_| "音源搜索失败".to_owned())?;
        Ok(decode_catalog(platform, &body, limit as usize))
    }

    async fn search_public(
        &self,
        platform: MusicPlatform,
        keyword: &str,
        page: u32,
        limit: u32,
    ) -> Result<(crate::catalog::CatalogRows, usize), String> {
        let encoded_kw =
            url::form_urlencoded::byte_serialize(keyword.as_bytes()).collect::<String>();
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
                    "https://songsearch.kugou.com/song_search_v2?platform=AndroidFilter&iscorrection=1&keyword={encoded_kw}&hifiquality=0&pagesize={limit}&PrivilegeFilter=0&page={page}"
                ),
                vec![("User-Agent".into(), "Mozilla/5.0 (compatible; GhostHand/2.0)".into())],
            ),
            MusicPlatform::Kw => (
                format!(
                    "https://search.kuwo.cn/r.s?all={encoded_kw}&pn={}&rn={limit}&ft=music&client=kt&encoding=utf8&rformat=json&mobi=1&show_copyright_off=1&newver=1&vermerge=1&vipver=1&ver=kwplayer_ar_9.2.2.1&uid=794762570&cluster=0&strategy=2012&issubtitle=1",
                    page.saturating_sub(1)
                ),
                vec![
                    ("User-Agent".into(), "Mozilla/5.0".into()),
                    ("Referer".into(), "https://www.kuwo.cn/".into()),
                ],
            ),
            MusicPlatform::Tx => (
                format!(
                    "https://c.y.qq.com/soso/fcgi-bin/client_search_cp?w={encoded_kw}&p={page}&n={limit}&format=json&new_json=1"
                ),
                vec![
                    ("Referer".into(), "https://y.qq.com/".into()),
                    ("User-Agent".into(), "Mozilla/5.0".into()),
                ],
            ),
            MusicPlatform::Mg => {
                const APP: &str = "yyapp2d16148780a1dcc7408e06336b98cfd50";
                const DEVICE: &str = "963B7AA0D21511ED807EE5846EC87D20";
                const SIGN_KEY: &str = "6cdc72a439cef99a3418d2a78aa28c73";
                let stamp = gh_protocol::now_unix_ms().to_string();
                let sign_input = format!("{keyword}{SIGN_KEY}{APP}{DEVICE}{stamp}");
                let sign = gh_js_host::md5_hex(sign_input.as_bytes());
                let switch_encoded = url::form_urlencoded::byte_serialize(
                    br#"{"song":1,"album":0,"singer":0,"tagSong":1,"mvSong":0,"bestShow":1,"songlist":0,"lyricSong":0}"#,
                )
                .collect::<String>();
                (
                    format!(
                        "https://jadeite.migu.cn/music_search/v3/search/searchAll?isCorrect=0&isCopyright=1&searchSwitch={switch_encoded}&pageSize={limit}&text={encoded_kw}&pageNo={page}&sort=0&sid=USS"
                    ),
                    vec![
                        ("uiVersion".into(), "A_music_3.6.1".into()),
                        ("deviceId".into(), DEVICE.into()),
                        ("timestamp".into(), stamp),
                        ("sign".into(), sign),
                        ("channel".into(), "0146921".into()),
                        (
                            "User-Agent".into(),
                            "Mozilla/5.0 (Linux; Android 11) AppleWebKit/534.30 Mobile Safari/534.30"
                                .into(),
                        ),
                    ],
                )
            }
        };

        let fetched = match self
            .policy
            .fetch_bytes(reqwest::Method::GET, &url, &headers, None)
            .await
        {
            Ok(resp) => Ok(resp),
            Err(gh_js_host::ScriptNetworkError::Transport(_)) => {
                // Retry once on transient network/EOF errors (aligned with Go `retryCatalogRead`).
                self.policy
                    .fetch_bytes(reqwest::Method::GET, &url, &headers, None)
                    .await
            }
            Err(err) => Err(err),
        };
        let (status, _, body) = fetched.map_err(|e| e.to_string())?;
        if !(200..300).contains(&status) {
            return Err(format!("HTTP {status}"));
        }
        let val: Value = serde_json::from_slice(&body).map_err(|e| format!("invalid json: {e}"))?;
        if platform == MusicPlatform::Tx && val.get("code").is_some_and(|v| v != 0 && v != "0") {
            return Err("QQ 音乐曲库请求失败".into());
        }
        Ok(decode_catalog(platform, &val, limit as usize))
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
        let mut current = dl_policy
            .validate_url(raw_url)
            .map_err(|_| MediaError::DownloadFailed)?;

        let origin = current.origin();
        let mut resp = None;
        for hop in 0..=dl_policy.max_redirects.min(10) {
            let client = dl_policy
                .client_for_url(&current)
                .await
                .map_err(|_| MediaError::DownloadFailed)?;
            let mut req = client.get(current.clone());
            for (k, v) in extra_headers {
                if current.origin() != origin
                    || matches!(
                        k.to_ascii_lowercase().as_str(),
                        "host"
                            | "range"
                            | "if-range"
                            | "proxy-authorization"
                            | "content-length"
                            | "transfer-encoding"
                    )
                {
                    continue;
                }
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
        while let Some(chunk) = resp.chunk().await.map_err(|_| MediaError::DownloadFailed)? {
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
        let requested_quality = QualityTier::from_wire(quality_str).unwrap_or(QualityTier::Flac);
        let ordered = ordered_for_platform(sources, platform);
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

    /// Only use the selected source's lyric action, under the same network policy as playback.
    pub async fn track_lyric(
        &self,
        source: &MusicSourceItem,
        platform: &str,
        quality: QualityTier,
        music_info: &Value,
    ) -> Option<String> {
        self.lyric_from_script(&source.script, platform, quality, music_info)
            .await
    }

    pub async fn choice_lyric(&self, choice: &crate::AudioChoice<'_>) -> Option<String> {
        let caps = choice.source.capabilities.get(choice.platform)?;
        if !caps.actions.iter().any(|action| action == "lyric") {
            return None;
        }
        self.lyric_from_script(
            &choice.source.script,
            choice.platform,
            choice.resolved.quality,
            &choice.music_info,
        )
        .await
    }

    async fn lyric_from_script(
        &self,
        script: &str,
        platform: &str,
        quality: QualityTier,
        music_info: &Value,
    ) -> Option<String> {
        let request = LxUrlRequest {
            platform: platform.into(),
            action: "lyric".into(),
            quality: quality.as_str().into(),
            music_info: music_info.clone(),
        };
        let limits = JsExecutionLimits::default();
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let value = gh_js_host::run_dynamic_lx_request(
                script,
                &request,
                &self.policy,
                &limits,
                Default::default(),
            )
            .await
            .ok()?;
            let text = value["lyric"]
                .as_str()
                .or_else(|| value["lrc"].as_str())
                .or_else(|| value["url"].as_str())
                .or_else(|| value.as_str())?
                .trim();
            let text = if text.starts_with("https://") || text.starts_with("http://") {
                let mut policy = self.policy.clone();
                policy.max_response_bytes = 256 << 10;
                let (status, _, body) = policy
                    .fetch_bytes(reqwest::Method::GET, text, &[], None)
                    .await
                    .ok()?;
                if status != 200 {
                    return None;
                }
                String::from_utf8(body).ok()?
            } else {
                text.to_owned()
            };
            (text.len() <= 256 << 10 && !crate::parse_lrc(&text).is_empty()).then_some(text)
        })
        .await;
        result.ok().flatten()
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
        dl_policy.timeout_ms = dl_policy.timeout_ms.max(300_000);
        let mut current = dl_policy
            .validate_url(raw_url)
            .map_err(|_| MediaError::DownloadFailed)?;

        let original_origin = current.origin();
        let mut resume = opts.resume_offset > 0
            && opts
                .expected_total
                .is_some_and(|n| opts.resume_offset < n && n <= 512 << 20)
            && opts.expected_etag.as_deref().is_some_and(is_strong_etag);
        let mut redirects = 0;
        // A bad range response is discarded. Retry exactly once without conditional headers.
        let (mut resp, resumed, expected_total, resp_etag) = loop {
            if gh_js_host::is_trial_audio_url(current.as_str()) {
                return Err(MediaError::Trial);
            }
            let client = dl_policy
                .client_for_url(&current)
                .await
                .map_err(|_| MediaError::DownloadFailed)?;
            let mut req = client
                .get(current.clone())
                .header(reqwest::header::ACCEPT_ENCODING, "identity");
            for (k, v) in extra_headers {
                let key = k.to_ascii_lowercase();
                if matches!(
                    key.as_str(),
                    "range"
                        | "if-range"
                        | "host"
                        | "accept-encoding"
                        | "content-length"
                        | "transfer-encoding"
                        | "proxy-authorization"
                ) || (current.origin() != original_origin
                    && !matches!(key.as_str(), "user-agent" | "accept"))
                {
                    continue;
                }
                req = req.header(k.as_str(), v.as_str());
            }
            if resume {
                req = req
                    .header(
                        reqwest::header::RANGE,
                        format!("bytes={}-", opts.resume_offset),
                    )
                    .header(
                        reqwest::header::IF_RANGE,
                        opts.expected_etag.as_deref().unwrap_or_default(),
                    );
            }
            let r = tokio::time::timeout(std::time::Duration::from_secs(15), req.send())
                .await
                .map_err(|_| MediaError::Timeout)?
                .map_err(|_| MediaError::DownloadFailed)?;
            if r.status().is_redirection() {
                if redirects >= dl_policy.max_redirects.min(10) {
                    return Err(MediaError::DownloadFailed);
                }
                redirects += 1;
                let location = r
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or(MediaError::DownloadFailed)?;
                let next = current
                    .join(location)
                    .map_err(|_| MediaError::DownloadFailed)?;
                current = dl_policy
                    .validate_url(next.as_str())
                    .map_err(|_| MediaError::DownloadFailed)?;
                continue;
            }
            let etag = r
                .headers()
                .get(reqwest::header::ETAG)
                .and_then(|v| v.to_str().ok())
                .filter(|v| is_strong_etag(v))
                .map(str::to_owned);
            let len = r.content_length();
            match r.status().as_u16() {
                200 if !r.headers().contains_key(reqwest::header::CONTENT_RANGE)
                    && !len.is_some_and(|n| n == 0 || n > 512 << 20) =>
                {
                    break (r, false, len, etag)
                }
                429 => return Err(MediaError::RateLimited),
                206 | 416 if resume => {
                    let range = r
                        .headers()
                        .get(reqwest::header::CONTENT_RANGE)
                        .and_then(|v| v.to_str().ok())
                        .and_then(parse_content_range_hdr);
                    if r.status().as_u16() == 206
                        && etag == opts.expected_etag
                        && range.is_some_and(|(start, end, total)| {
                            start == opts.resume_offset
                                && end + 1 == total
                                && Some(total) == opts.expected_total
                                && len.map_or(true, |n| n == total - start)
                        })
                    {
                        break (r, true, opts.expected_total, etag);
                    }
                    resume = false;
                }
                _ => return Err(MediaError::DownloadFailed),
            }
        };

        if let Some(parent) = opts.target_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }

        let mut hasher = Sha256::new();
        // Capture up to 16 KiB of header bytes so FLAC STREAMINFO / WAV fmt+data / MP3 frame / fast-start M4A mvhd duration can be parsed.
        const HEADER_PROBE_CAP: usize = 16 * 1024;
        let mut header_probe = Vec::with_capacity(1024);
        let mut written: u64 = 0;

        if opts
            .target_path
            .ancestors()
            .any(std::path::Path::is_symlink)
        {
            return Err(MediaError::LocalIo(std::io::Error::other(
                "invalid local audio cache",
            )));
        }
        let mut file = if resumed {
            let mut existing = tokio::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&opts.target_path)
                .await?;
            let mut buf = vec![0u8; 64 * 1024];
            let mut prefix_len: u64 = 0;
            loop {
                let n = existing.read(&mut buf).await?;
                if n == 0 {
                    break;
                }
                if header_probe.len() < HEADER_PROBE_CAP {
                    let take = (HEADER_PROBE_CAP - header_probe.len()).min(n);
                    header_probe.extend_from_slice(&buf[..take]);
                }
                hasher.update(&buf[..n]);
                prefix_len += n as u64;
            }
            if prefix_len != opts.resume_offset {
                return Err(MediaError::LocalIo(std::io::Error::other(
                    "invalid local audio cache",
                )));
            }
            existing.seek(std::io::SeekFrom::End(0)).await?;
            written = prefix_len;
            existing
        } else {
            if opts.target_path.exists() {
                if opts.resume_offset == 0 || !opts.target_path.is_file() {
                    return Err(MediaError::LocalIo(std::io::Error::other(
                        "invalid local audio cache",
                    )));
                }
                tokio::fs::remove_file(&opts.target_path).await?;
            }
            tokio::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&opts.target_path)
                .await?
        };

        let check_head = |header: &[u8]| -> Result<Option<crate::AudioIntegrityVerdict>, MediaError> {
            if let Some(size) = expected_total {
                let verdict = verify_audio_integrity(
                    header,
                    size,
                    opts.expected_duration_ms,
                    None,
                    opts.quality,
                );
                if !verdict.valid {
                    return Err(
                        if verdict.quality_evidence == crate::QualityEvidence::SuspectedPreview {
                            MediaError::Trial
                        } else {
                            MediaError::DownloadFailed
                        },
                    );
                }
                return Ok(Some(verdict));
            }
            Ok(None)
        };
        let mut head_notified = false;
        if resumed && header_probe.len() >= 16 {
            if looks_like_text_error_body(&header_probe) {
                return Err(MediaError::DownloadFailed);
            }
            let fmt = detect_audio_format(&header_probe);
            if fmt.extension() != "bin" {
                let estimate=check_head(&header_probe)?;
                head_notified = true;
                on_head(VerifiedAudioHead {
                    estimate,
                    format: fmt.extension().into(),
                    mime_type: fmt.mime_type().into(),
                    total_bytes: expected_total,
                    strong_etag: resp_etag.clone(),
                    resumed: true,
                });
            }
        }

        while let Some(chunk) =
            tokio::time::timeout(std::time::Duration::from_secs(20), resp.chunk())
                .await
                .map_err(|_| MediaError::Timeout)?
                .map_err(|_| MediaError::DownloadFailed)?
        {
            if written.saturating_add(chunk.len() as u64) > expected_total.unwrap_or(512 << 20) {
                return Err(MediaError::DownloadFailed);
            }
            if header_probe.len() < HEADER_PROBE_CAP {
                let take = (HEADER_PROBE_CAP - header_probe.len()).min(chunk.len());
                header_probe.extend_from_slice(&chunk[..take]);
            }
            // Known-length streams verify head immediately and stream progressively.
            // Unknown-length (chunked) streams MUST buffer and pass full integrity verification
            // before notifying `on_head`, preventing chunked preview clips from starting playback (M04/M05/M-T03).
            if !head_notified && expected_total.is_some() && header_probe.len() >= 16 {
                if looks_like_text_error_body(&header_probe) {
                    return Err(MediaError::DownloadFailed);
                }
                let fmt = detect_audio_format(&header_probe);
                if fmt.extension() == "bin" {
                    return Err(MediaError::DownloadFailed);
                }
                let estimate = check_head(&header_probe)?;
                head_notified = true;
                on_head(VerifiedAudioHead {
                    estimate,
                    format: fmt.extension().into(),
                    mime_type: fmt.mime_type().into(),
                    total_bytes: expected_total,
                    strong_etag: resp_etag.clone(),
                    resumed,
                });
            } else if !head_notified && expected_total.is_none() && header_probe.len() >= 16 {
                if looks_like_text_error_body(&header_probe)
                    || detect_audio_format(&header_probe).extension() == "bin"
                {
                    return Err(MediaError::DownloadFailed);
                }
            }
            file.write_all(&chunk).await?;
            hasher.update(&chunk);
            written += chunk.len() as u64;
            on_progress(written, expected_total);
        }

        file.flush().await?;
        if written == 0 || expected_total.is_some_and(|total| total != written) {
            return Err(MediaError::DownloadFailed);
        }
        file.sync_all().await?;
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
            return Err(
                if verdict.quality_evidence == crate::QualityEvidence::SuspectedPreview {
                    MediaError::Trial
                } else {
                    MediaError::DownloadFailed
                },
            );
        }
        if !head_notified {
            on_head(VerifiedAudioHead {
                estimate:Some(verdict.clone()),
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
            strong_etag: resp_etag,
            sha256: hex::encode(hasher.finalize()),
            format: fmt.extension().into(),
            mime_type: fmt.mime_type().into(),
            actual_quality: verdict
                .actual_quality
                .unwrap_or_else(|| opts.quality.as_str().to_owned()),
        })
    }
}

/// Only a quoted HTTP entity tag can identify a byte-for-byte representation.
pub fn is_strong_etag(tag: &str) -> bool {
    let bytes = tag.as_bytes();
    bytes.len() >= 2
        && bytes.len() <= 1024
        && bytes[0] == b'"'
        && bytes[bytes.len() - 1] == b'"'
        && bytes[1..bytes.len() - 1]
            .iter()
            .all(|&b| b == 0x21 || (0x23..=0x7e).contains(&b))
}

/// 解析 HTTP `Content-Range: bytes start-end/total` 头用于真 206 断点续传校验。
pub(crate) fn parse_content_range_hdr(val: &str) -> Option<(u64, u64, u64)> {
    let rest = val.trim().strip_prefix("bytes ")?;
    let (range_part, total_part) = rest.split_once('/')?;
    let (start_s, end_s) = range_part.split_once('-')?;
    let start = start_s.parse::<u64>().ok()?;
    let end = end_s.parse::<u64>().ok()?;
    let total = total_part.parse::<u64>().ok()?;
    (start <= end && end < total).then_some((start, end, total))
}

fn ordered_for_platform<'a>(
    sources: &'a [MusicSourceItem],
    platform: &str,
) -> Vec<&'a MusicSourceItem> {
    let mut ordered: Vec<_> = sources.iter().collect();
    ordered.sort_by_key(|s| {
        let rank = if s.failed_platforms.iter().any(|p| p == platform) {
            2
        } else if s.verified_platforms.iter().any(|p| p == platform) {
            0
        } else {
            1
        };
        (rank, s.priority)
    });
    ordered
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

    /// 仅声明平台、没有请求处理器的脚本不能被当成已验证音源。
    #[tokio::test]
    async fn declaration_without_handler_is_not_playable() {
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
        assert_eq!(report["status"].as_str(), Some("failed"));
        assert_eq!(report["declared_caps"]["wy"]["actions"][0], "musicUrl");

        let loaded = engine
            .load_sources(&[MusicSourceItem {
                id: "src_1".into(),
                name: "测试源".into(),
                version: "2.0.0".into(),
                priority: 1,
                sha256: sha256_hex(script.as_bytes()),
                script: script.into(),
                fetch_url: String::new(),
                verified_platforms: vec!["wy".into()],
                failed_platforms: Vec::new(),
            }])
            .await;
        assert_eq!(loaded["sources"][0]["state"].as_str(), Some("failed"));
    }
}
