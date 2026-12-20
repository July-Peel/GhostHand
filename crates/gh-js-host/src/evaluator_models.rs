//! 纯 Rust 沙盒 LX 音源脚本执行器的数据模型定义（零外部 Go/C 依赖）。

use serde_json::Value;

/// 单次受限脚本动态 HTTP 解析出的播放直链结果模型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvaluatedMediaUrl {
    /// 经过出网策略与非试听链接校验的可播放音频 URL。
    pub url: String,
    /// 可选附加请求头（如受限 Referer / User-Agent）。
    pub headers: Vec<(String, String)>,
    /// 解析来源摘要（静态模板或动态 HTTP 响应）。
    pub resolved_via: String,
    /// 原始响应中附带的可选元数据。
    pub raw: Value,
}
