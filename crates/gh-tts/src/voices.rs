//! Built-in Edge-TTS voice catalog (Stage 4 M01 / M08).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TtsVoiceInfo {
    pub id: String,
    pub short_name: String,
    pub locale: String,
    pub gender: String,
    #[serde(default)]
    pub style: String,
    #[serde(default)]
    pub recommended_for: Vec<String>,
}

pub fn builtin_voices(locale_filter: &str) -> Vec<TtsVoiceInfo> {
    let mut all = Vec::new();
    for (id, short_name, gender, locale, style, recommended) in [
        (
            "zh-CN-YunxiNeural",
            "云希",
            "Male",
            "zh-CN",
            "阳光自然",
            vec!["日常对话", "文档朗读"],
        ),
        (
            "zh-CN-YunjianNeural",
            "云健",
            "Male",
            "zh-CN",
            "沉稳浑厚",
            vec!["古诗", "史书", "新闻"],
        ),
        (
            "zh-CN-XiaoxiaoNeural",
            "晓晓",
            "Female",
            "zh-CN",
            "温暖自然",
            vec!["文档朗读", "日常播报"],
        ),
        (
            "zh-CN-XiaoyiNeural",
            "晓伊",
            "Female",
            "zh-CN",
            "清脆活泼",
            vec!["故事"],
        ),
        (
            "zh-CN-YunyangNeural",
            "云扬",
            "Male",
            "zh-CN",
            "专业播音",
            vec!["正式文档", "报告"],
        ),
        (
            "zh-CN-liaoning-XiaobeiNeural",
            "晓北",
            "Female",
            "zh-CN-liaoning",
            "东北方言",
            vec![],
        ),
        (
            "zh-CN-shaanxi-XiaoniNeural",
            "晓妮",
            "Female",
            "zh-CN-shaanxi",
            "陕西方言",
            vec![],
        ),
        (
            "zh-HK-HiuGaaiNeural",
            "晓佳",
            "Female",
            "zh-HK",
            "粤语",
            vec![],
        ),
    ] {
        all.push(TtsVoiceInfo {
            id: id.into(),
            short_name: short_name.into(),
            locale: locale.into(),
            gender: gender.into(),
            style: style.into(),
            recommended_for: recommended.into_iter().map(String::from).collect(),
        });
    }
    all.retain(|v| matches_locale(&v.locale, locale_filter));
    all
}

pub fn matches_locale(locale: &str, filter: &str) -> bool {
    let filter = filter.trim().to_ascii_lowercase();
    filter.is_empty()
        || filter == "all"
        || locale.eq_ignore_ascii_case(&filter)
        || locale
            .to_ascii_lowercase()
            .starts_with(&format!("{filter}-"))
}

pub fn voice_id(name: &str) -> String {
    builtin_voices("")
        .into_iter()
        .find(|v| v.short_name == name || v.id.eq_ignore_ascii_case(name))
        .map(|v| v.id)
        .unwrap_or_else(|| name.to_owned())
}
