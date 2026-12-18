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
    pub fn from_wire(s: &str) -> Option<Self> {
        match s {
            "128k" => Some(Self::K128),
            "192k" => Some(Self::K192),
            "320k" => Some(Self::K320),
            "flac" => Some(Self::Flac),
            "hires" => Some(Self::Hires),
            "atmos" => Some(Self::Atmos),
            "atmos_plus" => Some(Self::AtmosPlus),
            "master" => Some(Self::Master),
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
