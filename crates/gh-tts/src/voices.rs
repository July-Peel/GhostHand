//! Built-in Edge-TTS voice catalog (Stage 4 M01 / M08).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TtsVoiceInfo {
    pub id: String,
    pub short_name: String,
    pub locale: String,
    pub gender: String,
}

pub fn builtin_voices(locale_filter: &str) -> Vec<TtsVoiceInfo> {
    let all = vec![
        TtsVoiceInfo {
            id: "zh-CN-XiaoxiaoNeural".into(),
            short_name: "晓晓 (女声)".into(),
            locale: "zh-CN".into(),
            gender: "Female".into(),
        },
        TtsVoiceInfo {
            id: "zh-CN-YunxiNeural".into(),
            short_name: "云希 (男声)".into(),
            locale: "zh-CN".into(),
            gender: "Male".into(),
        },
        TtsVoiceInfo {
            id: "zh-CN-YunjianNeural".into(),
            short_name: "云健 (男声)".into(),
            locale: "zh-CN".into(),
            gender: "Male".into(),
        },
        TtsVoiceInfo {
            id: "zh-CN-XiaoyiNeural".into(),
            short_name: "晓伊 (女声)".into(),
            locale: "zh-CN".into(),
            gender: "Female".into(),
        },
        TtsVoiceInfo {
            id: "en-US-AriaNeural".into(),
            short_name: "Aria (Female)".into(),
            locale: "en-US".into(),
            gender: "Female".into(),
        },
    ];
    let filter = locale_filter.trim().to_ascii_lowercase();
    if filter.is_empty() || filter == "all" {
        return all;
    }
    all.into_iter()
        .filter(|v| v.locale.to_ascii_lowercase().starts_with(&filter))
        .collect()
}
