//! Data structures and errors for pluggable GhostHand UI theme packs.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use thiserror::Error;

pub const BUILTIN_DEFAULT_SHORT: &str = "default";
pub const MAX_THEME_ARCHIVE_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_THEME_EXTRACTED_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_THEME_SINGLE_FILE_BYTES: u64 = 20 * 1024 * 1024;
pub const MAX_THEME_FILE_COUNT: usize = 2000;
pub const MAX_THEME_CONFIG_JSON_BYTES: usize = 32 * 1024;

fn default_api_version() -> String {
    "1".to_owned()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThemeConfigOption {
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThemeConfigField {
    pub key: String,
    pub label: String,
    #[serde(rename = "type")]
    pub field_type: String,
    #[serde(default)]
    pub default: Value,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub options: Vec<ThemeConfigOption>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThemeManifest {
    pub name: String,
    pub short: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub url: String,
    #[serde(default = "default_api_version")]
    pub api_version: String,
    #[serde(default)]
    pub config: Vec<ThemeConfigField>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ThemeSummary {
    pub short: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: String,
    pub url: String,
    pub api_version: String,
    pub builtin: bool,
    pub active: bool,
    pub has_preview: bool,
    pub config_schema: Vec<ThemeConfigField>,
    pub config: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ThemeRuntimeInfo {
    pub active_theme: String,
    pub effective_theme: String,
    pub fallback_active: bool,
    pub override_active: bool,
    pub manifest: ThemeManifest,
    pub config: Map<String, Value>,
}

#[derive(Debug, Error)]
pub enum ThemeError {
    #[error("{0}")]
    Invalid(String),
    #[error("主题不存在：{0}")]
    NotFound(String),
    #[error("内置默认主题不允许删除或覆盖。")]
    BuiltinProtected,
    #[error("数据库错误：{0}")]
    Db(#[from] crate::db::DbError),
    #[error("文件读写错误：{0}")]
    Io(#[from] std::io::Error),
}
