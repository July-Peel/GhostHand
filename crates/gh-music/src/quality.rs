//! Canonical audio quality tiers and ordering.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QualityTier {
    K128,
    K192,
    K320,
    Flac,
    Hires,
    Atmos,
    AtmosPlus,
    Master,
}

impl QualityTier {
    /// 解析标准协议音质标识及 Go 1.0 全部别名（`standard`/`hq`/`sq`/`flac24bit`/`24bit`/`hr`/`jymaster`）。
    pub fn from_wire(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "128k" | "standard" => Some(Self::K128),
            "192k" => Some(Self::K192),
            "320k" | "hq" => Some(Self::K320),
            "flac" | "sq" => Some(Self::Flac),
            "hires" | "flac24bit" | "24bit" | "hr" => Some(Self::Hires),
            "atmos" => Some(Self::Atmos),
            "atmos_plus" => Some(Self::AtmosPlus),
            "master" | "jymaster" => Some(Self::Master),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::K128 => "128k",
            Self::K192 => "192k",
            Self::K320 => "320k",
            Self::Flac => "flac",
            Self::Hires => "hires",
            Self::Atmos => "atmos",
            Self::AtmosPlus => "atmos_plus",
            Self::Master => "master",
        }
    }

    pub fn is_lossless_or_above(self) -> bool {
        self >= Self::Flac
    }
}
