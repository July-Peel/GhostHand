//! LX verification uses a bounded audio prefix. Never persist URLs, response
//! bodies, headers or script output in verification reports.
use crate::{
    verify_audio_integrity, MediaError, MusicPlatform, QualityEvidence, QualityTier,
    RustMediaEngine,
};
use gh_js_host::{
    init_dynamic_lx_source_with_env, run_dynamic_lx_request_with_env, JsExecutionLimits,
    LxUrlRequest,
};
use gh_protocol::{now_unix_ms, MusicPlatformCaps};
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use tokio::time::{sleep, timeout};

impl RustMediaEngine {
    pub async fn verify_script(
        &self,
        script: &str,
        requested: &[String],
        lossless: bool,
        environment: &str,
    ) -> Result<Value, MediaError> {
        let limits = JsExecutionLimits::default();
        let init = init_dynamic_lx_source_with_env(script, &self.policy, &limits, environment)
            .await
            .map_err(|_| MediaError::SourceInvalid)?;
        let mut report = json!({
            "engine":"gh-boa-lx-v2","stage":2,"environment":environment,
            "init_ms":init.init_ms,"metadata":init.metadata,"sources":init.sources,
            "declared_caps":init.sources,"update_alert":init.update_alert,"checked_at":now_unix_ms(),
            "status":"failed","summary":"音源未注册请求处理器","platforms":{}
        });
        if init.sources.is_empty() {
            if init.update_alert.is_some() {
                report["status"] = json!("deprecated");
                report["summary"] = json!("音源要求更新");
            } else {
                report["summary"] = json!("音源没有声明可用平台");
            }
            return Ok(report);
        }
        if !init.has_handler {
            return Ok(report);
        }
        report["stage"] = json!(3);
        let eligible = init
            .sources
            .iter()
            .filter(|(name, caps)| {
                name.as_str() != "local"
                    && (MusicPlatform::from_wire(name).is_some()
                        || caps.actions.iter().any(|a| a == "musicSearch"))
            })
            .count();
        let mut skipped = 0;
        let mut selected = 0;
        let mut passed = Vec::new();
        let mut direct = 0;
        for (name, caps) in &init.sources {
            if !requested.is_empty() && !requested.contains(name) {
                continue;
            }
            let Some(platform) = MusicPlatform::from_wire(name) else {
                skipped += 1;
                report["platforms"][name.as_str()] = json!({"skipped":true,"skip_reason":
                    if name=="local" {"本地文件平台无需联网探活"} else {"当前系统暂未内置该平台目录"}});
                continue;
            };
            selected += 1;
            let started = Instant::now();
            let mut result = timeout(
                Duration::from_secs(18),
                self.verify_platform(script, platform, caps, lossless, environment),
            )
            .await
            .unwrap_or_else(
                |_| json!({"ok":false,"error":"平台验证超时","failure_kind":"timeout"}),
            );
            result["elapsed_ms"] = json!(started.elapsed().as_millis() as u64);
            if result["ok"] == true {
                if result["catalog_ok"] == false {
                    direct += 1;
                } else {
                    passed.push(name.as_str());
                }
            }
            report["platforms"][name.as_str()] = result;
        }
        report["status"] = json!(if eligible > 0 && passed.len() == eligible {
            "verified"
        } else if !passed.is_empty() || direct > 0 {
            "partial"
        } else {
            "failed"
        });
        let mut summary = if selected == 0 && skipped == 0 {
            "音源未声明所选平台".to_owned()
        } else if selected == 0 {
            "没有可探活的平台".to_owned()
        } else {
            format!("{}/{selected} 平台可用", passed.len())
        };
        if !passed.is_empty() {
            summary.push_str(&format!(" ({})", passed.join(", ")));
        }
        if direct > 0 {
            summary.push_str(&format!(" · {direct} 个平台仅通过解析"));
        }
        if skipped > 0 {
            summary.push_str(&format!(" · {skipped} 个平台已跳过"));
        }
        report["summary"] = json!(summary);
        Ok(report)
    }

    async fn verify_platform(
        &self,
        script: &str,
        platform: MusicPlatform,
        caps: &MusicPlatformCaps,
        lossless: bool,
        environment: &str,
    ) -> Value {
        if !caps.actions.iter().any(|a| a == "musicUrl") {
            return json!({"ok":false,"error":"音源未提供 musicUrl","failure_kind":"script"});
        }
        let started = Instant::now();
        let mut qualities: Vec<_> = caps
            .qualitys
            .iter()
            .filter_map(|s| QualityTier::from_wire(s).map(|q| (q, s.as_str())))
            .collect();
        if caps.qualitys.is_empty() {
            qualities = vec![
                (QualityTier::K320, "320k"),
                (QualityTier::K128, "128k"),
                (QualityTier::Flac, "flac"),
            ];
        }
        let mut playback: Vec<_> = [QualityTier::K320, QualityTier::K128]
            .into_iter()
            .filter_map(|q| qualities.iter().copied().find(|(t, _)| *t == q))
            .collect();
        if playback.is_empty() {
            let Some(first) = qualities.first() else {
                return json!({"ok":false,"error":"没有可用音质","failure_kind":"script"});
            };
            playback.push(*first);
        }
        let (query, id, fixed, duration) = reference_recording(platform);
        let identity = crate::PlatformMusicInfo {
            platform,
            song_id: id.into(),
            duration_ms: Some(duration),
            title: fixed["name"].as_str().unwrap_or_default().into(),
            artist: fixed["singer"].as_str().unwrap_or_default().into(),
            album: fixed["albumName"].as_str().unwrap_or_default().into(),
            extra: fixed,
        }
        .to_lx_music_info();
        let mut rows = vec![(id.to_owned(), identity, Some(duration), "fixed")];
        let catalog = timeout(
            Duration::from_secs(3),
            self.search_single_platform(platform, query, 1, 5),
        )
        .await;
        let catalog_ok = matches!(&catalog,Ok(Ok(found)) if !found.is_empty());
        if let Ok(Ok(found)) = catalog {
            if let Some((track, info)) = found.into_iter().find(|(t, _)| t.song_id == id) {
                let extra = info.to_lx_music_info();
                if let Some(data) = extra.as_object() {
                    for (key, value) in data {
                        if rows[0].1[key.as_str()].is_null() && !value.is_null() {
                            rows[0].1[key.as_str()] = value.clone();
                        }
                    }
                }
                rows[0].2 = track.duration_ms.or(Some(duration));
            }
        }
        let mut failure = json!({"ok":false,"error":"音源解析失败","failure_kind":"script"});
        let mut retried = false;
        for attempt in 0..2 {
            if attempt == 1 {
                let found = timeout(
                    Duration::from_secs(3),
                    self.search_single_platform(platform, "贝多芬 致爱丽丝", 1, 3),
                )
                .await;
                let Ok(Ok(found)) = found else {
                    break;
                };
                let Some((track, info)) = found.into_iter().next() else {
                    break;
                };
                rows.push((
                    track.song_id,
                    info.to_lx_music_info(),
                    track.duration_ms,
                    "catalog",
                ));
            }
            let (track, info, expected, origin) = &rows[attempt];
            for &(tier, quality) in &playback {
                let mut result = loop {
                    sleep(Duration::from_millis(if retried { 700 } else { 250 })).await;
                    let result = self
                        .probe_recording(
                            script,
                            platform,
                            info,
                            *expected,
                            tier,
                            quality,
                            environment,
                        )
                        .await;
                    if result["http_status"] != 429 || retried {
                        break result;
                    }
                    retried = true;
                    sleep(Duration::from_millis(1500)).await;
                };
                result["probe_origin"] = json!(origin);
                result["probe_track"] = json!(track);
                result["catalog_ok"] = json!(catalog_ok || attempt == 1);
                result["rate_limited"] = json!(retried);
                if result["ok"] != true {
                    if result["http_status"] == 429 {
                        return result;
                    }
                    failure = result;
                    continue;
                }
                if lossless && result["lossless"] != true {
                    if let Some(&(q, label)) = qualities
                        .iter()
                        .filter(|(q, _)| q.is_lossless_or_above())
                        .min_by_key(|(q, _)| *q)
                    {
                        // Optional probing must never discard a successful playback result.
                        let budget = Duration::from_millis(17500).saturating_sub(started.elapsed());
                        let check = timeout(budget, async {
                            sleep(Duration::from_millis(250)).await;
                            self.probe_recording(
                                script,
                                platform,
                                info,
                                *expected,
                                q,
                                label,
                                environment,
                            )
                            .await
                        })
                        .await;
                        if check.is_err() {
                            result["lossless_error"] = json!("无损音质验证超时");
                        } else if check.is_ok_and(|v| v["ok"] == true && v["lossless"] == true) {
                            result["lossless"] = json!(true);
                        } else {
                            result["lossless_error"] = json!("未验证到可用的无损音频");
                        }
                    } else {
                        result["lossless_error"] = json!("音源未声明无损音质");
                    }
                }
                return result;
            }
        }
        failure
    }

    async fn probe_recording(
        &self,
        script: &str,
        platform: MusicPlatform,
        info: &Value,
        duration: Option<u64>,
        tier: QualityTier,
        quality: &str,
        environment: &str,
    ) -> Value {
        let request = LxUrlRequest {
            platform: platform.as_str().into(),
            action: "musicUrl".into(),
            quality: quality.into(),
            music_info: info.clone(),
        };
        let probe = async {
            let value = run_dynamic_lx_request_with_env(
                script,
                &request,
                &self.policy,
                &JsExecutionLimits::default(),
                Default::default(),
                environment,
            )
            .await
            .map_err(|_| "script")?;
            let url = value
                .as_str()
                .or_else(|| value["url"].as_str())
                .ok_or("script")?;
            let extra_headers = gh_js_host::extract_headers_from_json(&value);
            let mut current = self.policy.validate_url(url).map_err(|_| "upstream")?;
            let initial_origin = current.origin();
            for _ in 0..=self.policy.max_redirects.min(10) {
                if gh_js_host::is_trial_audio_url(current.as_str()) {
                    return Err("trial");
                }
                let client = self
                    .policy
                    .client_for_url(&current)
                    .await
                    .map_err(|_| "upstream")?;
                let mut req = client
                    .get(current.clone())
                    .header("Accept-Encoding", "identity")
                    .header("Range", "bytes=0-65535");
                for (k, v) in &extra_headers {
                    if current.origin() != initial_origin
                        && !matches!(k.to_ascii_lowercase().as_str(), "user-agent" | "accept")
                    {
                        continue;
                    }
                    req = req.header(k.as_str(), v.as_str());
                }
                let mut response = req.send().await.map_err(|_| "upstream")?;
                if response.status().is_redirection() {
                    let next = response
                        .headers()
                        .get("location")
                        .and_then(|v| v.to_str().ok())
                        .ok_or("upstream")?;
                    let target = current.join(next).map_err(|_| "upstream")?;
                    current = self
                        .policy
                        .validate_url(target.as_str())
                        .map_err(|_| "upstream")?;
                    continue;
                }
                let status = response.status().as_u16();
                let total = match status {
                    206 => {
                        let (start, end, total) = response
                            .headers()
                            .get("content-range")
                            .and_then(|v| v.to_str().ok())
                            .and_then(crate::engine::parse_content_range_hdr)
                            .ok_or("upstream")?;
                        if start != 0
                            || end > 65535
                            || response.content_length().is_some_and(|len| len != end + 1)
                        {
                            return Err("upstream");
                        }
                        Some(total)
                    }
                    200 => response.content_length(),
                    _ => {
                        return Ok(
                            json!({"ok":false,"http_status":status,"failure_kind":if status==429 {"rate_limit"}else{"upstream"},"error":"音频请求失败"}),
                        )
                    }
                };
                if total.is_some_and(|n| n > 512 << 20) {
                    return Err("upstream");
                }
                const PROBE_HEAD_CAP: usize = 16 * 1024;
                let mut head = Vec::with_capacity(1024);
                let mut count = 0u64;
                let limit = if total.is_some() { 65536 } else { 8 << 20 };
                while count < limit {
                    let Some(chunk) = response.chunk().await.map_err(|_| "upstream")? else {
                        break;
                    };
                    count += chunk.len() as u64;
                    if head.len() < PROBE_HEAD_CAP {
                        head.extend_from_slice(
                            &chunk[..chunk.len().min(PROBE_HEAD_CAP - head.len())],
                        );
                    }
                }
                if count < 1024 || total.is_some_and(|n| count < n.min(65536)) {
                    return Err("upstream");
                }
                let size = total.unwrap_or(count);
                let check = verify_audio_integrity(&head, size, duration, None, tier);
                if !check.valid {
                    return Err(
                        if check.quality_evidence == QualityEvidence::SuspectedPreview {
                            "trial"
                        } else {
                            "upstream"
                        },
                    );
                }
                return Ok(
                    json!({"ok":true,"quality":check.actual_quality.unwrap_or_else(||quality.to_owned()),
                    "format":check.format.extension(),"size_bytes":size,"bitrate_kbps":check.bitrate_kbps,"http_status":status,
                    "lossless":check.quality_evidence==QualityEvidence::VerifiedLossless}),
                );
            }
            Err("upstream")
        };
        match timeout(Duration::from_secs(10), probe).await {
            Ok(Ok(report)) => report,
            Ok(Err(kind)) => {
                json!({"ok":false,"error":match kind {"script"=>"脚本未返回可用音频地址","trial"=>"音频为试听片段",_=>"上游音频校验失败"},"failure_kind":kind})
            }
            Err(_) => json!({"ok":false,"error":"音频请求超时","failure_kind":"timeout"}),
        }
    }
}

fn reference_recording(platform: MusicPlatform) -> (&'static str, &'static str, Value, u64) {
    let (id, mut info) = match platform {
        MusicPlatform::Wy => {
            return (
                "陈奕迅 十年",
                "66842",
                json!({"songmid":"66842","songId":"66842","id":"66842","albumId":"6548","name":"十年","singer":"陈奕迅","albumName":"黑白灰","interval":205}),
                205423,
            )
        }
        MusicPlatform::Tx => (
            "0039MnYb0qxYhV",
            json!({"mid":"0039MnYb0qxYhV","songId":"97773","strMediaMid":"003Qui1q2u1Zho","albumId":"8220","albumMid":"000MkMni19ClKG"}),
        ),
        MusicPlatform::Kg => (
            "B3A52A7A958BF0AED0EBFBA2E9A818B7",
            json!({"hash":"B3A52A7A958BF0AED0EBFBA2E9A818B7","albumId":"966846","audioId":"20505418","albumAudioId":"20505418"}),
        ),
        MusicPlatform::Kw => ("228908", json!({"rid":"228908"})),
        MusicPlatform::Mg => (
            "60054701923",
            json!({"copyrightId":"60054701923","songId":"3790007","albumId":"8592"}),
        ),
    };
    info["songmid"] = json!(id);
    info["name"] = json!("晴天");
    info["singer"] = json!("周杰伦");
    info["albumName"] = json!("叶惠美");
    info["interval"] = json!(269);
    ("周杰伦 晴天", id, info, 269000)
}
