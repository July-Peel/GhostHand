//! Pluggable UI theme pack registry, safe archive installer (.zip / .tar.gz),
//! and SQLite-backed theme state/config manager.

pub mod models;

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Cursor, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, RwLock};

use flate2::read::GzDecoder;
use gh_protocol::now_unix_ms;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Map, Value};
use tar::Archive;
use zip::ZipArchive;

use crate::db::SqliteStore;
pub use models::*;

const DEFAULT_PREVIEW_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 640 360">
  <rect width="640" height="360" fill="#f4f6f9"/>
  <rect x="0" y="0" width="136" height="360" fill="#ffffff"/>
  <line x1="136" y1="0" x2="136" y2="360" stroke="#e6eaf0" stroke-width="1"/>
  <text x="20" y="34" font-family="system-ui, sans-serif" font-size="16" font-weight="800" fill="#1f2328">GhostHand</text>
  <circle cx="114" cy="24" r="9" fill="#f6f8fa" stroke="#e6eaf0"/>
  <rect x="14" y="54" width="108" height="28" rx="8" fill="#2c2f34"/>
  <rect x="14" y="90" width="108" height="26" rx="8" fill="#f6f8fa"/>
  <rect x="14" y="122" width="108" height="26" rx="8" fill="#f6f8fa"/>
  <rect x="14" y="318" width="54" height="22" rx="11" fill="#f6f8fa" stroke="#e6eaf0"/>
  <rect x="160" y="20" width="460" height="34" rx="10" fill="#e7f8ee"/>
  <circle cx="178" cy="37" r="4" fill="#25b865"/>
  <rect x="192" y="33" width="150" height="8" rx="4" fill="#1d8f4c" opacity="0.6"/>
  <rect x="160" y="68" width="106" height="68" rx="14" fill="#ffffff" stroke="#e6eaf0"/>
  <rect x="278" y="68" width="106" height="68" rx="14" fill="#ffffff" stroke="#e6eaf0"/>
  <rect x="396" y="68" width="106" height="68" rx="14" fill="#ffffff" stroke="#e6eaf0"/>
  <rect x="514" y="68" width="106" height="68" rx="14" fill="#ffffff" stroke="#e6eaf0"/>
  <rect x="174" y="98" width="46" height="16" rx="4" fill="#18a3ba" opacity="0.85"/>
  <rect x="292" y="98" width="46" height="16" rx="4" fill="#e67e22" opacity="0.85"/>
  <rect x="410" y="98" width="46" height="16" rx="4" fill="#1d8f4c" opacity="0.85"/>
  <rect x="528" y="98" width="46" height="16" rx="4" fill="#2c2f34" opacity="0.85"/>
  <rect x="160" y="150" width="290" height="190" rx="16" fill="#ffffff" stroke="#e6eaf0"/>
  <rect x="464" y="150" width="156" height="190" rx="16" fill="#ffffff" stroke="#e6eaf0"/>
  <path d="M180 296 Q230 232 280 264 T380 220 T430 242" fill="none" stroke="#18a3ba" stroke-width="2.5"/>
  <path d="M180 310 Q235 270 290 288 T380 256 T430 278" fill="none" stroke="#e67e22" stroke-width="2.5"/>
</svg>"##;

pub fn builtin_default_manifest() -> ThemeManifest {
    ThemeManifest {
        name: "Maofan 猫点饭".to_owned(),
        short: BUILTIN_DEFAULT_SHORT.to_owned(),
        version: "1.0.0".to_owned(),
        description: "现代极简仪表盘与毛玻璃登录风格（参考 luci-theme-maofan），内置可折叠 68px 侧边栏、双导航布局与多层次深浅色模式。".to_owned(),
        author: "GhostHand".to_owned(),
        url: "https://github.com/huladabang/luci-theme-maofan".to_owned(),
        api_version: "1".to_owned(),
        config: vec![
            ThemeConfigField {
                key: "brand_title".to_owned(),
                label: "品牌标题".to_owned(),
                field_type: "text".to_owned(),
                default: json!("GhostHand"),
                description: "显示在侧边栏顶部与登录页卡片中的主品牌字标。".to_owned(),
                options: vec![],
            },
            ThemeConfigField {
                key: "nav_layout".to_owned(),
                label: "桌面端导航布局".to_owned(),
                field_type: "select".to_owned(),
                default: json!("side"),
                description: "支持左侧可折叠导航栏或顶部水平导航栏。".to_owned(),
                options: vec![
                    ThemeConfigOption {
                        label: "左侧导航栏（支持折叠至 68px）".to_owned(),
                        value: "side".to_owned(),
                    },
                    ThemeConfigOption {
                        label: "顶部水平导航栏".to_owned(),
                        value: "top".to_owned(),
                    },
                ],
            },
            ThemeConfigField {
                key: "login_gradient".to_owned(),
                label: "登录页流体渐变背景".to_owned(),
                field_type: "select".to_owned(),
                default: json!("0"),
                description: "零体积内置环境光渐变方案，深浅模式自动联动。".to_owned(),
                options: vec![
                    ThemeConfigOption {
                        label: "海风青绿（默认）".to_owned(),
                        value: "0".to_owned(),
                    },
                    ThemeConfigOption {
                        label: "暖阳琥珀".to_owned(),
                        value: "1".to_owned(),
                    },
                    ThemeConfigOption {
                        label: "暮光靛蓝".to_owned(),
                        value: "2".to_owned(),
                    },
                    ThemeConfigOption {
                        label: "森野薄荷".to_owned(),
                        value: "3".to_owned(),
                    },
                ],
            },
            ThemeConfigField {
                key: "compact_density".to_owned(),
                label: "紧凑密度模式".to_owned(),
                field_type: "boolean".to_owned(),
                default: json!(false),
                description: "收紧卡片内边距与表格行高，适合高信息密度展示。".to_owned(),
                options: vec![],
            },
            ThemeConfigField {
                key: "show_footer".to_owned(),
                label: "显示底部状态页脚".to_owned(),
                field_type: "boolean".to_owned(),
                default: json!(true),
                description: "在页面底部展示精简版本与主题信息栏。".to_owned(),
                options: vec![],
            },
        ],
    }
}

pub fn is_valid_theme_short(short: &str) -> bool {
    let bytes = short.as_bytes();
    if bytes.is_empty() || bytes.len() > 48 {
        return false;
    }
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_')
}

pub struct ThemeManager {
    themes_dir: PathBuf,
    force_default: bool,
    active_theme: RwLock<String>,
}

impl ThemeManager {
    pub async fn load_or_init(
        db: &SqliteStore,
        themes_dir: PathBuf,
        force_default: bool,
    ) -> Result<Arc<Self>, ThemeError> {
        fs::create_dir_all(&themes_dir)?;
        let active: String = db
            .read(|conn| {
                let row: Option<String> = conn
                    .query_row(
                        "SELECT active_theme FROM ui_theme_state WHERE singleton = 1",
                        [],
                        |r| r.get(0),
                    )
                    .optional()?;
                Ok(row.unwrap_or_else(|| BUILTIN_DEFAULT_SHORT.to_owned()))
            })
            .await?;
        let normalized = if is_valid_theme_short(&active) {
            active
        } else {
            BUILTIN_DEFAULT_SHORT.to_owned()
        };
        Ok(Arc::new(Self {
            themes_dir,
            force_default,
            active_theme: RwLock::new(normalized),
        }))
    }

    pub fn themes_dir(&self) -> &Path {
        &self.themes_dir
    }

    pub fn force_default(&self) -> bool {
        self.force_default
    }

    pub fn active_short(&self) -> String {
        self.active_theme
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| BUILTIN_DEFAULT_SHORT.to_owned())
    }

    /// Returns `<themes_dir>/<short>/dist` if `<short>` is a valid installed theme with `dist/index.html`.
    pub fn theme_dist_dir(&self, short: &str) -> Option<PathBuf> {
        if short == BUILTIN_DEFAULT_SHORT || !is_valid_theme_short(short) {
            return None;
        }
        let dist = self.themes_dir.join(short).join("dist");
        if dist.join("index.html").is_file() {
            Some(dist)
        } else {
            None
        }
    }

    fn read_disk_manifest(&self, short: &str) -> Option<ThemeManifest> {
        if short == BUILTIN_DEFAULT_SHORT || !is_valid_theme_short(short) {
            return None;
        }
        let root = self.themes_dir.join(short);
        if !root.join("dist").join("index.html").is_file() {
            return None;
        }
        let raw = fs::read_to_string(root.join("theme.json")).ok()?;
        let manifest: ThemeManifest = serde_json::from_str(&raw).ok()?;
        if manifest.short != short || manifest.name.trim().is_empty() {
            return None;
        }
        Some(manifest)
    }

    fn find_preview_file(&self, short: &str) -> Option<(PathBuf, &'static str)> {
        if !is_valid_theme_short(short) || short == BUILTIN_DEFAULT_SHORT {
            return None;
        }
        let root = self.themes_dir.join(short);
        for (file, mime) in [
            ("preview.png", "image/png"),
            ("preview.webp", "image/webp"),
            ("preview.jpg", "image/jpeg"),
            ("preview.jpeg", "image/jpeg"),
            ("preview.svg", "image/svg+xml"),
        ] {
            let p = root.join(file);
            if p.is_file() {
                return Some((p, mime));
            }
        }
        None
    }

    pub fn read_preview(&self, short: &str) -> Option<(Vec<u8>, &'static str)> {
        if short == BUILTIN_DEFAULT_SHORT {
            return Some((DEFAULT_PREVIEW_SVG.to_vec(), "image/svg+xml"));
        }
        let (path, mime) = self.find_preview_file(short)?;
        let bytes = fs::read(path).ok()?;
        Some((bytes, mime))
    }

    fn merge_config(schema: &[ThemeConfigField], stored: &Map<String, Value>) -> Map<String, Value> {
        let mut out = Map::new();
        for field in schema {
            out.insert(field.key.clone(), field.default.clone());
        }
        for (k, v) in stored {
            out.insert(k.clone(), v.clone());
        }
        out
    }

    async fn load_all_configs(
        &self,
        db: &SqliteStore,
    ) -> Result<BTreeMap<String, Map<String, Value>>, ThemeError> {
        let rows = db
            .read(|conn| {
                let mut stmt =
                    conn.prepare("SELECT theme_short, config_json FROM ui_theme_configs")?;
                let iter = stmt.query_map([], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?;
                let mut list = Vec::new();
                for item in iter {
                    list.push(item?);
                }
                Ok(list)
            })
            .await?;
        let mut map = BTreeMap::new();
        for (short, raw) in rows {
            if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&raw) {
                map.insert(short, obj);
            }
        }
        Ok(map)
    }

    pub async fn list_themes(&self, db: &SqliteStore) -> Result<Vec<ThemeSummary>, ThemeError> {
        let active = self.active_short();
        let configs = self.load_all_configs(db).await?;
        let mut result = Vec::new();

        let default_manifest = builtin_default_manifest();
        let default_cfg = Self::merge_config(
            &default_manifest.config,
            configs
                .get(BUILTIN_DEFAULT_SHORT)
                .unwrap_or(&Map::new()),
        );
        result.push(ThemeSummary {
            short: default_manifest.short,
            name: default_manifest.name,
            version: default_manifest.version,
            description: default_manifest.description,
            author: default_manifest.author,
            url: default_manifest.url,
            api_version: default_manifest.api_version,
            builtin: true,
            active: active == BUILTIN_DEFAULT_SHORT,
            has_preview: true,
            config_schema: default_manifest.config,
            config: default_cfg,
        });

        let mut shorts = Vec::new();
        if let Ok(entries) = fs::read_dir(&self.themes_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if name.starts_with('.') || name == BUILTIN_DEFAULT_SHORT {
                    continue;
                }
                if is_valid_theme_short(&name) {
                    shorts.push(name);
                }
            }
        }
        shorts.sort();

        for short in shorts {
            let Some(manifest) = self.read_disk_manifest(&short) else {
                continue;
            };
            let cfg = Self::merge_config(
                &manifest.config,
                configs.get(&short).unwrap_or(&Map::new()),
            );
            let has_preview = self.find_preview_file(&short).is_some();
            result.push(ThemeSummary {
                short: manifest.short,
                name: manifest.name,
                version: manifest.version,
                description: manifest.description,
                author: manifest.author,
                url: manifest.url,
                api_version: manifest.api_version,
                builtin: false,
                active: active == short,
                has_preview,
                config_schema: manifest.config,
                config: cfg,
            });
        }

        Ok(result)
    }

    pub async fn runtime_info(
        &self,
        db: &SqliteStore,
        override_default: bool,
    ) -> Result<ThemeRuntimeInfo, ThemeError> {
        let active_theme = self.active_short();
        let override_active = override_default || self.force_default;
        let (effective_theme, fallback_active, manifest) = if override_active
            || active_theme == BUILTIN_DEFAULT_SHORT
        {
            (
                BUILTIN_DEFAULT_SHORT.to_owned(),
                false,
                builtin_default_manifest(),
            )
        } else if let Some(m) = self.read_disk_manifest(&active_theme) {
            (active_theme.clone(), false, m)
        } else {
            (
                BUILTIN_DEFAULT_SHORT.to_owned(),
                true,
                builtin_default_manifest(),
            )
        };

        let stored = self.load_single_config(db, &effective_theme).await?;
        let config = Self::merge_config(&manifest.config, &stored);
        Ok(ThemeRuntimeInfo {
            active_theme,
            effective_theme,
            fallback_active,
            override_active,
            manifest,
            config,
        })
    }

    async fn load_single_config(
        &self,
        db: &SqliteStore,
        short: &str,
    ) -> Result<Map<String, Value>, ThemeError> {
        let target = short.to_owned();
        let raw: Option<String> = db
            .read(move |conn| {
                conn.query_row(
                    "SELECT config_json FROM ui_theme_configs WHERE theme_short = ?1",
                    params![target],
                    |r| r.get(0),
                )
                .optional()
            })
            .await?;
        if let Some(json_str) = raw {
            if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&json_str) {
                return Ok(obj);
            }
        }
        Ok(Map::new())
    }

    pub async fn set_active(
        &self,
        db: &SqliteStore,
        short: &str,
    ) -> Result<ThemeRuntimeInfo, ThemeError> {
        let target = short.trim();
        if !is_valid_theme_short(target) {
            return Err(ThemeError::Invalid("无效的主题标识符。".to_owned()));
        }
        if target != BUILTIN_DEFAULT_SHORT && self.read_disk_manifest(target).is_none() {
            return Err(ThemeError::NotFound(target.to_owned()));
        }
        let target_owned = target.to_owned();
        let now = now_unix_ms();
        db.write(move |tx| {
            tx.execute(
                "INSERT INTO ui_theme_state(singleton, active_theme, updated_at)
                 VALUES(1, ?1, ?2)
                 ON CONFLICT(singleton) DO UPDATE SET active_theme = excluded.active_theme, updated_at = excluded.updated_at",
                params![target_owned, now],
            )?;
            Ok(())
        })
        .await?;
        if let Ok(mut guard) = self.active_theme.write() {
            *guard = target.to_owned();
        }
        self.runtime_info(db, false).await
    }

    pub async fn get_config(
        &self,
        db: &SqliteStore,
        short: &str,
    ) -> Result<Map<String, Value>, ThemeError> {
        let manifest = self.manifest_for(short)?;
        let stored = self.load_single_config(db, short).await?;
        Ok(Self::merge_config(&manifest.config, &stored))
    }

    pub async fn save_config(
        &self,
        db: &SqliteStore,
        short: &str,
        values: Map<String, Value>,
    ) -> Result<Map<String, Value>, ThemeError> {
        let manifest = self.manifest_for(short)?;
        let merged = Self::merge_config(&manifest.config, &values);
        let serialized = serde_json::to_string(&merged)
            .map_err(|e| ThemeError::Invalid(format!("主题配置序列化失败：{e}")))?;
        if serialized.len() > MAX_THEME_CONFIG_JSON_BYTES {
            return Err(ThemeError::Invalid("主题配置内容超出大小限制。".to_owned()));
        }
        let target = short.to_owned();
        let now = now_unix_ms();
        db.write(move |tx| {
            tx.execute(
                "INSERT INTO ui_theme_configs(theme_short, config_json, updated_at)
                 VALUES(?1, ?2, ?3)
                 ON CONFLICT(theme_short) DO UPDATE SET config_json = excluded.config_json, updated_at = excluded.updated_at",
                params![target, serialized, now],
            )?;
            Ok(())
        })
        .await?;
        Ok(merged)
    }

    fn manifest_for(&self, short: &str) -> Result<ThemeManifest, ThemeError> {
        if short == BUILTIN_DEFAULT_SHORT {
            return Ok(builtin_default_manifest());
        }
        if !is_valid_theme_short(short) {
            return Err(ThemeError::Invalid("无效的主题标识符。".to_owned()));
        }
        self.read_disk_manifest(short)
            .ok_or_else(|| ThemeError::NotFound(short.to_owned()))
    }

    pub async fn delete_theme(&self, db: &SqliteStore, short: &str) -> Result<(), ThemeError> {
        if short == BUILTIN_DEFAULT_SHORT {
            return Err(ThemeError::BuiltinProtected);
        }
        if !is_valid_theme_short(short) {
            return Err(ThemeError::Invalid("无效的主题标识符。".to_owned()));
        }
        let dir = self.themes_dir.join(short);
        if !dir.is_dir() {
            return Err(ThemeError::NotFound(short.to_owned()));
        }
        if self.active_short() == short {
            let _ = self.set_active(db, BUILTIN_DEFAULT_SHORT).await?;
        }
        fs::remove_dir_all(&dir)?;
        let target = short.to_owned();
        db.write(move |tx| {
            tx.execute(
                "DELETE FROM ui_theme_configs WHERE theme_short = ?1",
                params![target],
            )?;
            Ok(())
        })
        .await?;
        Ok(())
    }

    pub async fn install_archive(
        &self,
        db: &SqliteStore,
        filename: &str,
        bytes: &[u8],
    ) -> Result<ThemeSummary, ThemeError> {
        if bytes.is_empty() {
            return Err(ThemeError::Invalid("上传的主题包为空。".to_owned()));
        }
        if bytes.len() > MAX_THEME_ARCHIVE_BYTES {
            return Err(ThemeError::Invalid("主题包大小不能超过 32 MB。".to_owned()));
        }

        fs::create_dir_all(&self.themes_dir)?;
        let staging_name = format!(".staging-{}", gh_protocol::new_id());
        let staging_dir = self.themes_dir.join(staging_name);
        fs::create_dir_all(&staging_dir)?;

        let unpack_result = (|| -> Result<PathBuf, ThemeError> {
            let lower = filename.to_ascii_lowercase();
            let is_zip = lower.ends_with(".zip") || bytes.starts_with(&[0x50, 0x4b, 0x03, 0x04]);
            let is_tgz = lower.ends_with(".tar.gz")
                || lower.ends_with(".tgz")
                || bytes.starts_with(&[0x1f, 0x8b]);

            if is_zip {
                extract_zip_safely(bytes, &staging_dir)?;
            } else if is_tgz {
                extract_tar_gz_safely(bytes, &staging_dir)?;
            } else {
                return Err(ThemeError::Invalid(
                    "仅支持 .zip、.tar.gz 或 .tgz 格式的主题压缩包。".to_owned(),
                ));
            }
            resolve_theme_root(&staging_dir)
        })();

        let theme_root = match unpack_result {
            Ok(root) => root,
            Err(err) => {
                let _ = fs::remove_dir_all(&staging_dir);
                return Err(err);
            }
        };

        let manifest_path = theme_root.join("theme.json");
        let manifest_raw = fs::read_to_string(&manifest_path).map_err(|_| {
            let _ = fs::remove_dir_all(&staging_dir);
            ThemeError::Invalid("主题包缺少 theme.json 清单文件。".to_owned())
        })?;
        let manifest: ThemeManifest = serde_json::from_str(&manifest_raw).map_err(|e| {
            let _ = fs::remove_dir_all(&staging_dir);
            ThemeError::Invalid(format!("theme.json 格式无效：{e}"))
        })?;

        if manifest.name.trim().is_empty() {
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(ThemeError::Invalid("theme.json 缺少有效的 name 字段。".to_owned()));
        }
        if manifest.short == BUILTIN_DEFAULT_SHORT {
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(ThemeError::BuiltinProtected);
        }
        if !is_valid_theme_short(&manifest.short) {
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(ThemeError::Invalid(
                "theme.json 的 short 字段仅允许小写字母、数字、- 与 _（1–48 位）。".to_owned(),
            ));
        }
        if !theme_root.join("dist").join("index.html").is_file() {
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(ThemeError::Invalid("主题包缺少 dist/index.html 入口文件。".to_owned()));
        }

        let final_dir = self.themes_dir.join(&manifest.short);
        let backup_dir = if final_dir.exists() {
            let bk = self
                .themes_dir
                .join(format!(".backup-{}-{}", manifest.short, gh_protocol::new_id()));
            if let Err(e) = fs::rename(&final_dir, &bk) {
                let _ = fs::remove_dir_all(&staging_dir);
                return Err(ThemeError::Io(e));
            }
            Some(bk)
        } else {
            None
        };

        if let Err(e) = fs::rename(&theme_root, &final_dir) {
            if let Some(bk) = backup_dir {
                let _ = fs::rename(&bk, &final_dir);
            }
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(ThemeError::Io(e));
        }

        if let Some(bk) = backup_dir {
            let _ = fs::remove_dir_all(bk);
        }
        let _ = fs::remove_dir_all(&staging_dir);

        let list = self.list_themes(db).await?;
        list.into_iter()
            .find(|t| t.short == manifest.short)
            .ok_or_else(|| ThemeError::Invalid("主题安装完成后校验失败。".to_owned()))
    }
}

fn sanitize_archive_rel_path(raw: &str) -> Result<Option<PathBuf>, ThemeError> {
    let normalized = raw.replace('\\', "/");
    if normalized.is_empty() || normalized.contains('\0') {
        return Ok(None);
    }
    let path = Path::new(&normalized);
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s.starts_with("__MACOSX") || s == ".DS_Store" {
                    return Ok(None);
                }
                out.push(seg);
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ThemeError::Invalid("主题包包含非法路径穿越条目。".to_owned()));
            }
        }
    }
    if out.as_os_str().is_empty() {
        Ok(None)
    } else {
        Ok(Some(out))
    }
}

fn extract_zip_safely(bytes: &[u8], dest: &Path) -> Result<(), ThemeError> {
    let cursor = Cursor::new(bytes);
    let mut archive = ZipArchive::new(cursor)
        .map_err(|e| ThemeError::Invalid(format!("无法解析 ZIP 压缩包：{e}")))?;

    let mut total_bytes: u64 = 0;
    let mut file_count: usize = 0;

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| ThemeError::Invalid(format!("读取 ZIP 条目失败：{e}")))?;
        if entry.unix_mode().is_some_and(|m| (m & 0o170000) == 0o120000) {
            return Err(ThemeError::Invalid("安全限制：主题包不允许包含符号链接。".to_owned()));
        }
        let Some(rel) = sanitize_archive_rel_path(entry.name())? else {
            continue;
        };
        let out_path = dest.join(&rel);
        if entry.is_dir() {
            fs::create_dir_all(&out_path)?;
            continue;
        }
        file_count += 1;
        if file_count > MAX_THEME_FILE_COUNT {
            return Err(ThemeError::Invalid("主题包文件数量超出安全上限。".to_owned()));
        }
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out_file = File::create(&out_path)?;
        let mut written: u64 = 0;
        let mut buf = [0u8; 8192];
        loop {
            let n = entry.read(&mut buf)?;
            if n == 0 {
                break;
            }
            written += n as u64;
            total_bytes += n as u64;
            if written > MAX_THEME_SINGLE_FILE_BYTES || total_bytes > MAX_THEME_EXTRACTED_BYTES {
                return Err(ThemeError::Invalid("主题包解压体积超出安全上限。".to_owned()));
            }
            out_file.write_all(&buf[..n])?;
        }
    }
    Ok(())
}

fn extract_tar_gz_safely(bytes: &[u8], dest: &Path) -> Result<(), ThemeError> {
    let decoder = GzDecoder::new(Cursor::new(bytes));
    let mut archive = Archive::new(decoder);
    let entries = archive
        .entries()
        .map_err(|e| ThemeError::Invalid(format!("无法解析 tar.gz 压缩包：{e}")))?;

    let mut total_bytes: u64 = 0;
    let mut file_count: usize = 0;

    for item in entries {
        let mut entry =
            item.map_err(|e| ThemeError::Invalid(format!("读取 tar.gz 条目失败：{e}")))?;
        let entry_type = entry.header().entry_type();
        if entry_type.is_symlink() || entry_type.is_hard_link() {
            return Err(ThemeError::Invalid("安全限制：主题包不允许包含链接文件。".to_owned()));
        }
        let path_str = entry
            .path()
            .map_err(|e| ThemeError::Invalid(format!("无效的归档路径：{e}")))?
            .to_string_lossy()
            .into_owned();
        let Some(rel) = sanitize_archive_rel_path(&path_str)? else {
            continue;
        };
        let out_path = dest.join(&rel);
        if entry_type.is_dir() {
            fs::create_dir_all(&out_path)?;
            continue;
        }
        if !entry_type.is_file() {
            continue;
        }
        file_count += 1;
        if file_count > MAX_THEME_FILE_COUNT {
            return Err(ThemeError::Invalid("主题包文件数量超出安全上限。".to_owned()));
        }
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out_file = File::create(&out_path)?;
        let mut written: u64 = 0;
        let mut buf = [0u8; 8192];
        loop {
            let n = entry.read(&mut buf)?;
            if n == 0 {
                break;
            }
            written += n as u64;
            total_bytes += n as u64;
            if written > MAX_THEME_SINGLE_FILE_BYTES || total_bytes > MAX_THEME_EXTRACTED_BYTES {
                return Err(ThemeError::Invalid("主题包解压体积超出安全上限。".to_owned()));
            }
            out_file.write_all(&buf[..n])?;
        }
    }
    Ok(())
}

/// Supports both flat archives (`theme.json` + `dist/`) and single-folder wrapped archives (`my-theme/theme.json`).
fn resolve_theme_root(staging: &Path) -> Result<PathBuf, ThemeError> {
    if staging.join("theme.json").is_file() {
        return Ok(staging.to_path_buf());
    }
    let mut subdirs = Vec::new();
    for entry in fs::read_dir(staging)?.flatten() {
        let p = entry.path();
        if p.is_dir() {
            subdirs.push(p);
        }
    }
    if subdirs.len() == 1 && subdirs[0].join("theme.json").is_file() {
        return Ok(subdirs.remove(0));
    }
    Err(ThemeError::Invalid(
        "主题包根目录（或唯一子目录）必须包含 theme.json 与 dist/index.html。".to_owned(),
    ))
}
