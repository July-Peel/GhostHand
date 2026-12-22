//! Bounded speech synthesis for Web preview and authenticated device relay.
use std::time::{Duration, SystemTime};

use futures_util::{SinkExt, StreamExt};
use gh_protocol::{AudioSubtitle, TtsConfigSyncPayload};
use reqwest::StatusCode;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::{
    client::IntoClientRequest, protocol::WebSocketConfig, Message,
};
use url::Url;

#[derive(Debug, thiserror::Error)]
pub enum SpeechError {
    #[error("{0}")]
    Invalid(String),
    #[error("语音服务繁忙。")]
    Busy,
    #[error("语音服务超时。")]
    Timeout,
    #[error("语音服务未返回有效音频，请核对服务配置。")]
    Upstream,
}

#[derive(Default, serde::Serialize)]
pub struct SpeechInput {
    pub text: String,
    pub style: String,
    pub voice: String,
    pub rate: String,
    pub pitch: String,
}

const MAX_AUDIO: usize = 8 << 20;
static SYNTHESIS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

pub struct Speech {
    pub audio: Vec<u8>,
    pub subtitles: Vec<AudioSubtitle>,
    pub duration_ms: i64,
    pub voice: String,
}

pub(super) fn upstream_error() -> SpeechError {
    SpeechError::Upstream
}

pub async fn synthesize(
    mut cfg: TtsConfigSyncPayload,
    input: SpeechInput,
) -> Result<Speech, SpeechError> {
    let text = input.text.trim();
    if text.is_empty() || text.chars().count() > 300 {
        return Err(SpeechError::Invalid("单段朗读文本须为 1–300 字。".into()));
    }
    let original = text.to_owned();
    let text = match input.style.as_str() {
        "document" => text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        "poetry" => text.to_owned(),
        "news" | "" | "default" => text.lines().collect::<Vec<_>>().join(" "),
        _ => return Err(SpeechError::Invalid("无效的朗读样式。".into())),
    };
    for (field, value) in [
        (&mut cfg.voice, input.voice),
        (&mut cfg.rate, input.rate),
        (&mut cfg.pitch, input.pitch),
    ] {
        if !value.trim().is_empty() {
            *field = value.trim().to_owned();
        }
    }
    cfg.voice = crate::voice_id(&cfg.voice);
    crate::validate_config(&cfg).map_err(SpeechError::Invalid)?;
    let _permit = SYNTHESIS.try_acquire().map_err(|_| SpeechError::Busy)?;
    let (audio, mut subtitles) = tokio::time::timeout(Duration::from_secs(30), async {
        if cfg.edge_endpoint.starts_with("wss://") {
            let mut denied = false;
            let response = edge(&cfg, &text, &mut denied).await;
            if !denied
                && matches!(input.style.as_str(), "document" | "poetry")
                && text.contains('\n')
                && (response.is_err() || response.as_ref().is_ok_and(|(audio, _)| audio.is_empty()))
            {
                edge(&cfg, &text.replace('\n', " "), &mut denied).await
            } else {
                response
            }
        } else {
            proxy(&cfg, &original)
                .await
                .map(|audio| (audio, Vec::new()))
        }
    })
    .await
    .map_err(|_| SpeechError::Timeout)??;
    if audio.is_empty() {
        return Err(upstream_error());
    }
    // 48 kbps MP3 includes trailing silence after the last subtitle.
    let duration_ms = audio.len() as i64 / 6;
    if subtitles.is_empty() {
        subtitles.push(AudioSubtitle {
            start_ms: 0,
            end_ms: duration_ms,
            text: original,
        });
    }
    Ok(Speech {
        audio,
        subtitles,
        duration_ms,
        voice: cfg.voice,
    })
}

async fn proxy(cfg: &TtsConfigSyncPayload, text: &str) -> Result<Vec<u8>, SpeechError> {
    let mut client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
    if !cfg.proxy_url.is_empty() {
        client = client.proxy(reqwest::Proxy::all(&cfg.proxy_url).map_err(|_| upstream_error())?);
    }
    let mut body = json!({"model":"tts-1","input":text,"voice":cfg.voice,"response_format":"mp3"});
    if cfg.provider == "openai_compatible" {
        let rate = cfg.rate.trim_end_matches('%').parse::<f64>().unwrap_or(0.0);
        body["speed"] = json!((1.0 + rate / 100.0).clamp(0.25, 4.0));
    } else {
        body["rate"] = json!(cfg.rate);
        body["pitch"] = json!(cfg.pitch);
    }
    let mut request = client
        .build()
        .map_err(|_| upstream_error())?
        .post(&cfg.edge_endpoint)
        .json(&body);
    if !cfg.edge_client_token.is_empty()
        && cfg.edge_client_token != super::default_tts_config().edge_client_token
    {
        request = request.bearer_auth(&cfg.edge_client_token);
    }
    let mut response = request.send().await.map_err(|_| upstream_error())?;
    if response.status() != StatusCode::OK
        || response
            .content_length()
            .is_some_and(|size| size > MAX_AUDIO as u64)
    {
        return Err(upstream_error());
    }
    let mut audio = Vec::new();
    while let Some(bytes) = response.chunk().await.map_err(|_| upstream_error())? {
        if audio.len() + bytes.len() > MAX_AUDIO {
            return Err(upstream_error());
        }
        audio.extend_from_slice(&bytes);
    }
    let mp3 = audio.starts_with(b"ID3")
        || (audio.len() >= 2 && audio[0] == 0xff && audio[1] & 0xe0 == 0xe0);
    if !mp3 {
        return Err(upstream_error());
    }
    Ok(audio)
}

async fn edge(
    cfg: &TtsConfigSyncPayload,
    text: &str,
    denied: &mut bool,
) -> Result<(Vec<u8>, Vec<AudioSubtitle>), SpeechError> {
    let id = || {
        let mut bytes = rand::random::<[u8; 16]>();
        bytes[6] = (bytes[6] & 15) | 64;
        bytes[8] = (bytes[8] & 63) | 128;
        hex::encode(bytes)
    };
    let mut now = endpoint_time(cfg, None);
    let mut corrected = false;
    let mut socket = loop {
        let mut url = signed_url(cfg, now, false)?;
        url.query_pairs_mut().append_pair("ConnectionId", &id());
        let request = url
            .as_str()
            .into_client_request()
            .map_err(|_| upstream_error())?;
        let limits = WebSocketConfig {
            max_frame_size: Some(1 << 20),
            max_message_size: Some(1 << 20),
            ..Default::default()
        };
        let transport = super::speech_transport::open(&url, &cfg.proxy_url).await?;
        match tokio_tungstenite::client_async_tls_with_config(
            request,
            transport,
            Some(limits),
            None,
        )
        .await
        {
            Ok((socket, _)) => break socket,
            Err(tokio_tungstenite::tungstenite::Error::Http(res))
                if res.status() == StatusCode::FORBIDDEN =>
            {
                *denied = true;
                if corrected {
                    return Err(upstream_error());
                }
                now = endpoint_time(
                    cfg,
                    Some(server_time(res.headers()).ok_or_else(upstream_error)?),
                );
                corrected = true;
            }
            Err(_) => return Err(upstream_error()),
        }
    };
    let utc = time::OffsetDateTime::from(now);
    let timestamp = format!(
        "{:.3} {:.3} {:02} {:04} {:02}:{:02}:{:02} GMT+0000 (Coordinated Universal Time)",
        utc.weekday().to_string(),
        utc.month().to_string(),
        utc.day(),
        utc.year(),
        utc.hour(),
        utc.minute(),
        utc.second()
    );
    let config = json!({"context":{"synthesis":{"audio":{
        "metadataoptions":{"sentenceBoundaryEnabled":"true","wordBoundaryEnabled":"true"},
        "outputFormat":"audio-24khz-48kbitrate-mono-mp3"
    }}}});
    let ssml = crate::build_ssml(cfg, text);
    for msg in [
        format!("X-Timestamp:{timestamp}\r\nContent-Type:application/json; charset=utf-8\r\nPath:speech.config\r\n\r\n{config}"),
        format!("X-Timestamp:{timestamp}\r\nX-RequestId:{}\r\nContent-Type:application/ssml+xml\r\nPath:ssml\r\n\r\n{ssml}", id()),
    ] {
        socket.send(Message::Text(msg)).await.map_err(|_| upstream_error())?;
    }
    let mut audio = Vec::new();
    let mut subtitles = Vec::new();
    let mut words: Vec<AudioSubtitle> = Vec::new();
    while let Some(msg) = socket.next().await {
        match msg.map_err(|_| upstream_error())? {
            Message::Binary(bytes) if bytes.len() >= 2 => {
                let end = 2 + u16::from_be_bytes([bytes[0], bytes[1]]) as usize;
                let Some(header) = bytes.get(2..end) else {
                    continue;
                };
                if String::from_utf8_lossy(header)
                    .lines()
                    .any(|h| h.eq_ignore_ascii_case("Path:audio"))
                {
                    if audio.len() + bytes.len() - end > MAX_AUDIO {
                        return Err(upstream_error());
                    }
                    audio.extend_from_slice(&bytes[end..]);
                }
            }
            Message::Text(frame) => {
                let (header, body) = frame.split_once("\r\n\r\n").unwrap_or((&frame, ""));
                if header.lines().any(|h| h == "Path:turn.end") {
                    if subtitles.is_empty() {
                        for group in words.chunks(12) {
                            let mut text = String::new();
                            for cue in group {
                                if !text.is_empty()
                                    && cue.text.starts_with(|c: char| c.is_ascii_alphanumeric())
                                {
                                    text.push(' ')
                                }
                                text.push_str(&cue.text);
                            }
                            subtitles.push(AudioSubtitle {
                                start_ms: group[0].start_ms,
                                end_ms: group[group.len() - 1].end_ms,
                                text,
                            });
                        }
                    }
                    return Ok((audio, subtitles));
                }
                if !header.contains("Path:audio.metadata") {
                    continue;
                }
                let Ok(obj) = serde_json::from_str::<Value>(body) else {
                    continue;
                };
                for item in obj["Metadata"].as_array().into_iter().flatten() {
                    if item["Type"] != "SentenceBoundary" && item["Type"] != "WordBoundary" {
                        continue;
                    }
                    let data = &item["Data"];
                    if let (Some(t), Some(start), Some(length)) = (
                        data["text"]["Text"].as_str(),
                        data["Offset"].as_i64(),
                        data["Duration"].as_i64(),
                    ) {
                        if t.is_empty() || start < 0 || length < 0 {
                            continue;
                        }
                        if t.len() > 2048 || subtitles.len() + words.len() >= 1024 {
                            return Err(upstream_error());
                        }
                        let cues = if item["Type"] == "SentenceBoundary" {
                            &mut subtitles
                        } else {
                            &mut words
                        };
                        cues.push(AudioSubtitle {
                            start_ms: start / 10000,
                            end_ms: start.saturating_add(length) / 10000,
                            text: t.to_owned(),
                        });
                    }
                }
            }
            _ => {}
        }
    }
    Err(upstream_error())
}

// A Date correction is local to one endpoint. Advance it with a monotonic
// clock so successive chunks need not each fail a handshake before retrying.
fn endpoint_time(cfg: &TtsConfigSyncPayload, correction: Option<SystemTime>) -> SystemTime {
    use std::{
        collections::HashMap,
        sync::{Mutex, OnceLock},
        time::Instant,
    };
    static CLOCKS: OnceLock<Mutex<HashMap<String, (Instant, SystemTime)>>> = OnceLock::new();
    let key = gh_protocol::sha256_hex(cfg.edge_endpoint.as_bytes());
    let mut clocks = CLOCKS
        .get_or_init(Default::default)
        .lock()
        .expect("speech service clocks");
    clocks.retain(|_, (start, _)| start.elapsed() < Duration::from_secs(3600));
    if let Some(server) = correction {
        if clocks.len() >= 32 && !clocks.contains_key(&key) {
            if let Some(oldest) = clocks
                .iter()
                .min_by_key(|(_, v)| v.0)
                .map(|(k, _)| k.clone())
            {
                clocks.remove(&oldest);
            }
        }
        clocks.insert(key, (Instant::now(), server));
        return server;
    }
    clocks
        .get(&key)
        .and_then(|(start, server)| server.checked_add(start.elapsed()))
        .unwrap_or_else(SystemTime::now)
}

fn server_time(h: &reqwest::header::HeaderMap) -> Option<SystemTime> {
    httpdate::parse_http_date(h.get("date")?.to_str().ok()?).ok()
}

fn signed_url(
    cfg: &TtsConfigSyncPayload,
    now: SystemTime,
    voices: bool,
) -> Result<Url, SpeechError> {
    let mut url = Url::parse(&cfg.edge_endpoint).map_err(|_| upstream_error())?;
    if voices {
        url.set_scheme("https").map_err(|_| upstream_error())?;
        url.set_path(&format!(
            "{}/voices/list",
            url.path().trim_end_matches("/edge/v1")
        ));
    }
    let keep = url
        .query_pairs()
        .filter(|(k, _)| {
            !matches!(
                k.to_ascii_lowercase().as_str(),
                "trustedclienttoken" | "connectionid" | "sec-ms-gec" | "sec-ms-gec-version"
            )
        })
        .into_iter()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect::<Vec<_>>();
    let seconds = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|_| upstream_error())?
        .as_secs();
    let signature = crate::speech_signature(seconds, &cfg.edge_client_token, &cfg.edge_sec_gec_ver);
    url.query_pairs_mut()
        .clear()
        .extend_pairs(keep)
        .append_pair(
            if voices {
                "trustedclienttoken"
            } else {
                "TrustedClientToken"
            },
            &cfg.edge_client_token,
        )
        .append_pair("Sec-MS-GEC", &signature)
        .append_pair("Sec-MS-GEC-Version", &cfg.edge_sec_gec_ver);
    Ok(url)
}

pub async fn online_voices(
    cfg: &TtsConfigSyncPayload,
    locale: &str,
) -> Result<Vec<crate::TtsVoiceInfo>, SpeechError> {
    let presets = crate::builtin_voices(locale);
    if cfg.provider != "edge_tts" || !cfg.edge_endpoint.starts_with("wss://") {
        return Ok(presets);
    }
    crate::validate_config(cfg).map_err(SpeechError::Invalid)?;
    let mut client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
    if !cfg.proxy_url.is_empty() {
        client = client.proxy(reqwest::Proxy::all(&cfg.proxy_url).map_err(|_| upstream_error())?)
    }
    let client = client.build().map_err(|_| upstream_error())?;
    let mut now = endpoint_time(cfg, None);
    let mut corrected = false;
    let mut response = loop {
        let response = client
            .get(signed_url(cfg, now, true)?)
            .send()
            .await
            .map_err(|_| upstream_error())?;
        if response.status() == StatusCode::FORBIDDEN && !corrected {
            now = endpoint_time(
                cfg,
                Some(server_time(response.headers()).ok_or_else(upstream_error)?),
            );
            corrected = true;
            continue;
        }
        if response.status() != StatusCode::OK {
            return Err(upstream_error());
        }
        break response;
    };
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| upstream_error())? {
        if data.len() + chunk.len() > 4 << 20 {
            return Err(upstream_error());
        }
        data.extend_from_slice(&chunk);
    }
    let rows: Vec<Value> = serde_json::from_slice(&data).map_err(|_| upstream_error())?;
    let mut voices = Vec::new();
    for row in rows {
        let (Some(id), Some(language)) = (row["ShortName"].as_str(), row["Locale"].as_str()) else {
            continue;
        };
        if !crate::matches_locale(language, locale) {
            continue;
        }
        voices.push(
            presets
                .iter()
                .find(|v| v.id == id)
                .cloned()
                .unwrap_or_else(|| crate::TtsVoiceInfo {
                    id: id.to_owned(),
                    short_name: row["FriendlyName"].as_str().unwrap_or(id).to_owned(),
                    gender: row["Gender"].as_str().unwrap_or_default().to_owned(),
                    locale: language.to_owned(),
                    style: String::new(),
                    recommended_for: vec![],
                }),
        );
    }
    Ok(voices)
}
